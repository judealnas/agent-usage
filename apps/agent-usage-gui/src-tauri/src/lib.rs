pub mod cli_integration;
mod entry_settings;
mod mcp_setup;
mod migration;
mod requests;
#[allow(dead_code)] // Legacy schema retained for migration and its regression tests.
mod settings;
mod startup;
mod tray;
mod usage_cache;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use agent_usage_core::options::CODEX_EFFORTS;
use agent_usage_core::{Provider, UsageReport};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use entry_settings::{Configuration, Entry, EntryDraft, Preferences, Settings};

/// Event carrying one finished `UsageReport` to the frontend.
const REPORT_EVENT: &str = "usage-report";

struct AppState {
    settings_path: PathBuf,
    settings: Mutex<Settings>,
    /// Providers with a fetch running. At most one fetch per provider.
    in_flight: Mutex<requests::Requests>,
    /// Bumped whenever a provider's timer is restarted, so that the timer
    /// task from before the restart notices and stops.
    timer_generations: Mutex<HashMap<String, u64>>,
    reports: Mutex<HashMap<String, EntryReport>>,
    usage_cache: Mutex<usage_cache::UsageCache>,
    tray: Mutex<tray::TrayState>,
}

impl AppState {
    fn snapshot(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Apply a change, save it to disk, and return the new settings. The
    /// change is installed in memory only after saving succeeds.
    fn update(
        &self,
        change: impl FnOnce(&mut Settings) -> Result<(), String>,
    ) -> Result<Settings, String> {
        let mut settings = self.settings.lock().unwrap();
        let mut next = settings.clone();
        change(&mut next)?;
        next.save(&self.settings_path)?;
        self.usage_cache.lock().unwrap().sync_settings(&next);
        *settings = next.clone();
        Ok(next)
    }

    fn timer_is_current(&self, entry: &Entry, generation: u64, interval: Duration) -> bool {
        entry.auto_refresh
            && (entry.shown || entry.tray_enabled)
            && entry.interval_seconds.max(1) == interval.as_secs()
            && self.timer_generations.lock().unwrap().get(&entry.id) == Some(&generation)
    }
}

#[derive(Clone, Serialize)]
struct EntryReport {
    entry_id: String,
    generation: u64,
    report: Option<UsageReport>,
    source_report: Option<agent_usage_core::sources::SourceReport>,
}

fn spawn_fetch(app: AppHandle, provider: String) {
    tauri::async_runtime::spawn(fetch_now(app, provider, None));
}

async fn fetch_now(app: AppHandle, provider: String, timer: Option<(u64, Duration)>) {
    let state = app.state::<AppState>();
    let (generation, config) = {
        let settings = state.settings.lock().unwrap();
        let Some(entry) = settings.provider(&provider) else {
            return;
        };
        if timer.is_some_and(|(generation, interval)| {
            !state.timer_is_current(entry, generation, interval)
        }) || !state
            .in_flight
            .lock()
            .unwrap()
            .begin(&provider, entry.generation)
        {
            return;
        }
        (entry.generation, entry.config.clone())
    };
    let result = tauri::async_runtime::spawn_blocking(move || {
        use agent_usage_core::{
            codex_account::AccountOptions,
            sources::{self, CodexSource},
            CodexOptions,
        };
        match config {
            Configuration::Claude { options } => {
                let report = agent_usage_core::claude::fetch(&options)
                    .unwrap_or_else(|e| UsageReport::failed(Provider::Claude, e));
                (Some(report), None)
            }
            Configuration::CodexInference { options } => (
                None,
                Some(sources::fetch(
                    CodexSource::Inference,
                    &options,
                    &AccountOptions::default(),
                )),
            ),
            Configuration::CodexAccount { options } => (
                None,
                Some(sources::fetch(
                    CodexSource::Account,
                    &CodexOptions::default(),
                    &options,
                )),
            ),
        }
    })
    .await;
    let completed_at = chrono::Utc::now();
    let retry = state.in_flight.lock().unwrap().finish(&provider);
    if retry {
        spawn_fetch(app.clone(), provider.clone());
    }
    // Hold settings through emit so an edit/removal cannot publish an obsolete generation.
    let settings = state.settings.lock().unwrap();
    if !settings
        .provider(&provider)
        .is_some_and(|p| p.generation == generation)
    {
        return;
    }
    let (report, source_report) = result.unwrap_or_else(|_| {
        (
            Some(UsageReport::failed(
                Provider::Codex,
                "The query crashed unexpectedly.",
            )),
            None,
        )
    });
    let payload = EntryReport {
        entry_id: provider,
        generation,
        report,
        source_report,
    };
    state
        .reports
        .lock()
        .unwrap()
        .insert(payload.entry_id.clone(), payload.clone());
    state
        .usage_cache
        .lock()
        .unwrap()
        .record(&payload, completed_at);
    let _ = app.emit(REPORT_EVENT, payload);
    drop(settings);
    tray::schedule(&app);
}

/// Stop the provider's current timer, and start a new one if the provider
/// is shown in the window or tray and set to refresh automatically.
fn restart_timer(app: &AppHandle, provider: String) {
    let state = app.state::<AppState>();
    let settings = state.settings.lock().unwrap();
    let generation = {
        let mut generations = state.timer_generations.lock().unwrap();
        let generation = generations.entry(provider.clone()).or_insert(0);
        *generation += 1;
        *generation
    };

    let Some(config) = settings.provider(&provider) else {
        return;
    };
    if !(config.shown || config.tray_enabled) || !config.auto_refresh {
        state
            .usage_cache
            .lock()
            .unwrap()
            .set_deadline(&provider, None);
        return;
    }
    let interval = Duration::from_secs(config.interval_seconds.max(1));
    let Ok(wall_interval) = chrono::Duration::from_std(interval) else {
        return;
    };
    let mut wake_at = tokio::time::Instant::now() + interval;
    state.usage_cache.lock().unwrap().set_deadline(
        &provider,
        chrono::Utc::now().checked_add_signed(wall_interval),
    );
    drop(settings);

    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep_until(wake_at).await;
            fetch_now(app.clone(), provider.clone(), Some((generation, interval))).await;
            let state = app.state::<AppState>();
            let settings = state.settings.lock().unwrap();
            if !settings
                .provider(&provider)
                .is_some_and(|entry| state.timer_is_current(entry, generation, interval))
            {
                break;
            }
            wake_at = tokio::time::Instant::now() + interval;
            state.usage_cache.lock().unwrap().set_deadline(
                &provider,
                chrono::Utc::now().checked_add_signed(wall_interval),
            );
        }
    });
}

/// Fetch a provider now and restart its timer, unless it is already being
/// fetched, in which case nothing happens.
fn refresh_provider(app: &AppHandle, provider: String) {
    restart_timer(app, provider.clone());
    spawn_fetch(app.clone(), provider);
}

#[derive(Serialize)]
struct ProviderInfo {
    id: Provider,
    name: &'static str,
}

#[derive(Serialize)]
struct Meta {
    author: &'static str,
    version: &'static str,
    repository: &'static str,
    providers: Vec<ProviderInfo>,
    codex_efforts: Vec<&'static str>,
}

#[tauri::command]
fn get_meta() -> Meta {
    Meta {
        author: env!("CARGO_PKG_AUTHORS"),
        version: env!("CARGO_PKG_VERSION"),
        repository: env!("CARGO_PKG_REPOSITORY"),
        providers: Provider::ALL
            .into_iter()
            .map(|id| ProviderInfo {
                id,
                name: id.display_name(),
            })
            .collect(),
        codex_efforts: CODEX_EFFORTS.to_vec(),
    }
}

#[tauri::command]
fn get_settings(state: State<AppState>) -> Settings {
    state.snapshot()
}

/// Open only this application's repository, never a frontend-supplied command or URL.
#[tauri::command]
fn open_repository() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut command = {
        use std::os::windows::process::CommandExt;
        let mut command = std::process::Command::new("explorer.exe");
        command.creation_flags(0x08000000);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    let mut child = command
        .arg(env!("CARGO_PKG_REPOSITORY"))
        .spawn()
        .map_err(|error| format!("Could not open the repository: {error}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Called by the frontend once it is listening: fetch every monitored provider
/// and start the timers.
#[tauri::command]
fn start(app: AppHandle, state: State<AppState>) {
    for provider in state.snapshot().monitored() {
        refresh_provider(&app, provider);
    }
}

#[tauri::command]
fn refresh(app: AppHandle, provider: String) {
    refresh_provider(&app, provider);
}

#[tauri::command]
fn refresh_all(app: AppHandle, state: State<AppState>) {
    for provider in state.snapshot().monitored() {
        refresh_provider(&app, provider);
    }
}

#[tauri::command]
fn set_auto_refresh(
    app: AppHandle,
    state: State<AppState>,
    provider: String,
    auto_refresh: bool,
    interval_seconds: u64,
) -> Result<Settings, String> {
    let result = state.update(|s| s.set_auto_refresh(&provider, auto_refresh, interval_seconds));
    restart_timer(&app, provider);
    tray::schedule(&app);
    result
}

#[tauri::command]
fn set_order(state: State<AppState>, order: Vec<String>) -> Result<Settings, String> {
    state.update(|s| {
        s.set_order(&order);
        Ok(())
    })
}

#[tauri::command]
fn set_shown(
    app: AppHandle,
    state: State<AppState>,
    provider: String,
    shown: bool,
) -> Result<Settings, String> {
    let result = state.update(|s| s.set_shown(&provider, shown));
    if shown {
        refresh_provider(&app, provider);
    } else {
        restart_timer(&app, provider);
    }
    result
}

#[tauri::command]
fn set_pinned(app: AppHandle, state: State<AppState>, pinned: bool) -> Result<Settings, String> {
    if let Some(window) = app.get_webview_window("main") {
        window
            .set_always_on_top(pinned)
            .map_err(|err| err.to_string())?;
    }
    state.update(|s| {
        s.pinned = pinned;
        Ok(())
    })
}

#[tauri::command]
fn save_preferences(
    app: AppHandle,
    state: State<AppState>,
    preferences: Preferences,
) -> Result<Settings, String> {
    let settings = state.update(|s| s.apply_preferences(preferences))?;
    tray::schedule(&app);
    Ok(settings)
}

#[derive(serde::Deserialize)]
struct TrayPreferences {
    enabled: bool,
    group: Option<String>,
}

#[tauri::command]
fn save_entry(
    app: AppHandle,
    state: State<AppState>,
    entry: EntryDraft,
    tray: Option<TrayPreferences>,
) -> Result<Settings, String> {
    let before = entry
        .id
        .as_ref()
        .and_then(|id| state.snapshot().provider(id).cloned());
    let mut saved_id = String::new();
    let settings = state.update(|s| {
        saved_id = s.upsert(entry)?;
        if let Some(tray) = tray {
            let saved = s.providers.iter_mut().find(|p| p.id == saved_id).unwrap();
            saved.tray_enabled = tray.enabled;
            saved.tray_group = tray.group;
        }
        Ok(())
    })?;
    let saved = settings.provider(&saved_id).unwrap();
    if before
        .as_ref()
        .is_none_or(|old| old.config != saved.config || old.tray_enabled != saved.tray_enabled)
    {
        restart_timer(&app, saved_id.clone());
    }
    tray::schedule(&app);
    if before.as_ref().is_some_and(|old| {
        !old.tray_enabled && saved.tray_enabled && !saved.shown && old.config == saved.config
    }) {
        spawn_fetch(app, saved_id);
    }
    Ok(settings)
}

#[tauri::command]
fn remove_entry(app: AppHandle, state: State<AppState>, id: String) -> Result<Settings, String> {
    let settings = state.update(|s| s.remove(&id))?;
    restart_timer(&app, id);
    state
        .reports
        .lock()
        .unwrap()
        .retain(|id, _| settings.provider(id).is_some());
    tray::schedule(&app);
    Ok(settings)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let mut context = tauri::generate_context!();
    let start_minimized = cfg!(windows)
        && std::env::args_os().nth(1).as_deref() == Some(startup::MINIMIZED_ARG.as_ref());
    if start_minimized {
        for window in &mut context.config_mut().app.windows {
            if window.label == "main" {
                window.visible = false;
                window.focus = false;
            }
        }
    }
    migration::migrate(&context.config().identifier)
        .expect("Could not migrate existing Agent Usage settings; original files were preserved");
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if !matches!(
                args.get(1).map(String::as_str),
                Some(startup::LOGIN_ARG | startup::MINIMIZED_ARG)
            ) {
                tray::show_window(app);
            }
        }))
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        & !tauri_plugin_window_state::StateFlags::VISIBLE,
                )
                .build(),
        )
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray-open" => tray::show_window(app),
            "tray-quit" => app.exit(0),
            id if id.starts_with("tray-refresh:") => refresh_provider(app, id[13..].to_string()),
            _ => {}
        })
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let state = window.state::<AppState>();
                if state.snapshot().close_to_tray && state.tray.lock().unwrap().available() {
                    api.prevent_close();
                    if let Err(error) = window.hide() {
                        eprintln!("Could not hide window: {error}");
                    }
                }
            }
        })
        .setup(move |app| {
            let settings_path = Settings::default_path();
            let settings = Settings::load(&settings_path).map_err(std::io::Error::other)?;
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.set_always_on_top(settings.pinned);
                #[cfg(windows)]
                if start_minimized {
                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                        ShowWindow, SW_SHOWMINNOACTIVE,
                    };
                    // Show directly in the taskbar without displaying or focusing the window first.
                    unsafe { ShowWindow(window.hwnd()?.0.cast(), SW_SHOWMINNOACTIVE) };
                }
            }
            let usage_cache = usage_cache::UsageCache::load(
                settings_path.with_file_name(agent_usage_snapshot::FILE_NAME),
                &settings,
            );
            app.manage(AppState {
                settings_path,
                settings: Mutex::new(settings),
                in_flight: Mutex::new(requests::Requests::default()),
                timer_generations: Mutex::new(HashMap::new()),
                reports: Mutex::new(HashMap::new()),
                usage_cache: Mutex::new(usage_cache),
                tray: Mutex::new(tray::TrayState::default()),
            });
            tray::sync(app.handle());
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    tray::schedule(&handle);
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_meta,
            get_cli_status,
            set_cli_enabled,
            mcp_setup::get_mcp_setup,
            mcp_setup::configure_mcp,
            startup::get_startup_settings,
            startup::set_startup_settings,
            open_repository,
            get_settings,
            start,
            refresh,
            refresh_all,
            set_auto_refresh,
            set_order,
            set_shown,
            set_pinned,
            save_preferences,
            save_entry,
            remove_entry,
        ])
        .build(context)
        .expect("error while building the application")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<AppState>().usage_cache.lock().unwrap().close();
            }
        });
}

#[tauri::command]
fn get_cli_status() -> Result<cli_integration::CliStatus, String> {
    cli_integration::status()
}

#[tauri::command]
fn set_cli_enabled(enabled: bool) -> Result<cli_integration::CliStatus, String> {
    cli_integration::set_enabled(enabled, false)
}
