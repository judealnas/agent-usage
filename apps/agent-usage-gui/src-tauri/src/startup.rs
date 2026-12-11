//! Current-user Windows sign-in registration.

use serde::Serialize;

pub(crate) const LOGIN_ARG: &str = "--start-on-login";
pub(crate) const MINIMIZED_ARG: &str = "--start-minimized";

#[derive(Default, Serialize)]
pub(crate) struct StartupSettings {
    enabled: bool,
    minimized: bool,
}

#[cfg(windows)]
mod platform {
    use super::{StartupSettings, LOGIN_ARG, MINIMIZED_ARG};
    use std::ffi::OsString;
    use std::io::{self, ErrorKind};
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use winreg::{enums::*, RegKey};

    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "com.judealnas.agentusagegui";

    fn login_command(exe: &Path, minimized: bool) -> io::Result<OsString> {
        let mut command = OsString::from("\"");
        command.push(exe);
        command.push("\" ");
        command.push(if minimized { MINIMIZED_ARG } else { LOGIN_ARG });
        if command.encode_wide().count() > 260 {
            return Err(io::Error::other(
                "The application path is too long for Windows startup.",
            ));
        }
        Ok(command)
    }

    pub(super) fn settings() -> io::Result<StartupSettings> {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let command = user
            .open_subkey(RUN_KEY)
            .and_then(|key| key.get_value::<OsString, _>(VALUE));
        match command {
            Ok(command) => Ok(StartupSettings {
                enabled: true,
                minimized: command.to_string_lossy().ends_with(MINIMIZED_ARG),
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(StartupSettings::default()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn set(enabled: bool, minimized: bool) -> io::Result<StartupSettings> {
        if !enabled {
            unregister()?;
            return Ok(StartupSettings::default());
        }
        let command = login_command(&std::env::current_exe()?, minimized)?;
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = user.create_subkey(RUN_KEY)?;
        key.set_value(VALUE, &command)?;
        Ok(StartupSettings { enabled, minimized })
    }

    fn unregister() -> io::Result<()> {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        match user
            .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
            .and_then(|key| key.delete_value(VALUE))
        {
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn login_commands_quote_paths_and_select_the_requested_launch_mode() {
            let exe = Path::new(r"C:\Program Files\Agent Usage\agent-usage-gui.exe");
            for (minimized, arg) in [(false, LOGIN_ARG), (true, MINIMIZED_ARG)] {
                assert_eq!(
                    login_command(exe, minimized).unwrap(),
                    OsString::from(format!("\"{}\" {arg}", exe.display())),
                );
            }
            assert!(login_command(Path::new(&"a".repeat(260)), false).is_err());
        }
    }
}

#[tauri::command]
pub(crate) fn get_startup_settings() -> Result<StartupSettings, String> {
    #[cfg(windows)]
    {
        platform::settings().map_err(|error| format!("Could not read startup settings: {error}"))
    }
    #[cfg(not(windows))]
    Ok(StartupSettings::default())
}

#[tauri::command]
pub(crate) fn set_startup_settings(
    enabled: bool,
    minimized: bool,
) -> Result<StartupSettings, String> {
    #[cfg(windows)]
    {
        platform::set(enabled, minimized)
            .map_err(|error| format!("Could not save startup settings: {error}"))
    }
    #[cfg(not(windows))]
    {
        let _ = (enabled, minimized);
        Err("Startup settings are available on Windows.".into())
    }
}
