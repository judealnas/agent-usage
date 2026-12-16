use std::{io, path::PathBuf};

use agent_usage_snapshot::{AttemptStatus, Entry, QuotaGroup, Snapshot, Source};
use chrono::{DateTime, Utc};

use crate::{Configuration, EntryReport, Settings};

pub struct UsageCache {
    path: PathBuf,
    snapshot: Snapshot,
    closed: bool,
}

impl UsageCache {
    pub fn load(path: PathBuf, settings: &Settings) -> Self {
        let mut cache = Self {
            snapshot: match agent_usage_snapshot::read(&path) {
                Ok(snapshot) => snapshot,
                Err(error) => {
                    if error.kind() != io::ErrorKind::NotFound {
                        eprintln!("Could not load the usage snapshot: {error}");
                    }
                    Snapshot::default()
                }
            },
            path,
            closed: false,
        };
        for entry in &mut cache.snapshot.entries {
            entry.next_update_at = None;
        }
        cache.sync_settings(settings);
        cache
    }

    pub fn sync_settings(&mut self, settings: &Settings) {
        let mut previous = std::mem::take(&mut self.snapshot.entries);
        self.snapshot.entries = settings
            .providers
            .iter()
            .map(|entry| {
                let source = match entry.config {
                    Configuration::CodexInference { .. } => Source::CodexInference,
                    Configuration::CodexAccount { .. } => Source::CodexAccount,
                    Configuration::Claude { .. } => Source::Claude,
                };
                let mut cached = previous
                    .iter()
                    .position(|old| old.entry_id == entry.id && old.generation == entry.generation)
                    .map(|index| previous.swap_remove(index))
                    .unwrap_or_else(|| Entry {
                        entry_id: entry.id.clone(),
                        generation: entry.generation,
                        label: String::new(),
                        source,
                        auto_refresh: false,
                        interval_seconds: 0,
                        last_updated_at: None,
                        next_update_at: None,
                        last_attempt_at: None,
                        last_attempt_status: None,
                        usage: None,
                    });
                let scheduled = entry.auto_refresh && (entry.shown || entry.tray_enabled);
                if !scheduled || entry.interval_seconds != cached.interval_seconds {
                    cached.next_update_at = None;
                }
                cached.auto_refresh = entry.auto_refresh;
                cached.interval_seconds = entry.interval_seconds;
                cached.label = entry
                    .name
                    .clone()
                    .unwrap_or_else(|| entry.config.label().into());
                cached.source = source;
                cached
            })
            .collect();
        self.persist();
    }

    pub fn set_deadline(&mut self, id: &str, due: Option<DateTime<Utc>>) {
        if self.closed {
            return;
        }
        if let Some(entry) = self
            .snapshot
            .entries
            .iter_mut()
            .find(|entry| entry.entry_id == id)
        {
            entry.next_update_at = due;
            self.persist();
        }
    }

    pub fn record(&mut self, payload: &EntryReport, completed_at: DateTime<Utc>) {
        if self.closed {
            return;
        }
        let Some(entry) = self.snapshot.entries.iter_mut().find(|entry| {
            entry.entry_id == payload.entry_id && entry.generation == payload.generation
        }) else {
            return;
        };
        entry.last_attempt_at = Some(completed_at);
        let usage = if let Some(report) = payload.report.as_ref().filter(|report| report.is_ok()) {
            Some(vec![QuotaGroup {
                label: None,
                plan: report.plan.clone(),
                metrics: report
                    .metrics
                    .iter()
                    .filter_map(|m| serde_json::to_value(m).ok())
                    .collect(),
                limit_reached: report.limit_reached,
                ordinary_usage_allowed: None,
                rate_limit_reached_type: None,
            }])
        } else {
            payload
                .source_report
                .as_ref()
                .filter(|report| report.is_ok())
                .map(|report| {
                    report
                        .groups
                        .iter()
                        .map(|group| QuotaGroup {
                            label: group.limit_name.clone().or_else(|| group.limit_id.clone()),
                            plan: group.plan.clone(),
                            metrics: group
                                .metrics
                                .iter()
                                .filter_map(|m| serde_json::to_value(m).ok())
                                .collect(),
                            limit_reached: group.ordinary_usage_allowed == Some(false)
                                || group.rate_limit_reached_type.is_some(),
                            ordinary_usage_allowed: group.ordinary_usage_allowed,
                            rate_limit_reached_type: group.rate_limit_reached_type.clone(),
                        })
                        .collect()
                })
        };
        if let Some(usage) = usage {
            entry.usage = Some(usage);
            entry.last_updated_at = Some(completed_at);
            entry.last_attempt_status = Some(AttemptStatus::Success);
        } else {
            entry.last_attempt_status = Some(AttemptStatus::Failed);
        }
        self.persist();
    }

    pub fn close(&mut self) {
        self.closed = true;
        for entry in &mut self.snapshot.entries {
            entry.next_update_at = None;
        }
        self.persist();
    }

    fn persist(&self) {
        if let Err(error) = self.write() {
            eprintln!("Could not save the usage snapshot: {error}");
        }
    }

    fn write(&self) -> io::Result<()> {
        let directory = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("Missing snapshot directory"))?;
        std::fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(file.as_file_mut(), &self.snapshot)?;
        file.persist(&self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_usage_core::{Metric, Provider, UsageReport};

    #[test]
    fn codex_snapshot_distinguishes_included_usage_from_spend_control() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(agent_usage_snapshot::FILE_NAME);
        let mut settings = Settings::default();
        let entry_id = settings
            .upsert(crate::EntryDraft {
                id: None,
                name: None,
                config: Configuration::CodexAccount {
                    options: Default::default(),
                },
            })
            .unwrap();
        let generation = settings.provider(&entry_id).unwrap().generation;
        let mut cache = UsageCache::load(path.clone(), &settings);

        for (allowed, rate_reason, limited) in [
            (Some(true), None, false),
            (None, None, false),
            (Some(false), None, true),
            (Some(true), Some("rate_limit_reached"), true),
        ] {
            let report = agent_usage_core::codex_account::parse(&serde_json::json!({
                "ordinaryUsageAllowed": allowed,
                "rateLimits": {
                    "primary": {"usedPercent": 14},
                    "spendControlReached": true,
                    "rateLimitReachedType": rate_reason,
                }
            }));
            cache.record(
                &EntryReport {
                    entry_id: entry_id.clone(),
                    generation,
                    report: None,
                    source_report: Some(report),
                },
                Utc::now(),
            );

            let text = std::fs::read_to_string(&path).unwrap();
            assert!(!text.contains("spend_control"));
            let saved = agent_usage_snapshot::read(&path).unwrap();
            let group = &saved.entries[0].usage.as_ref().unwrap()[0];
            assert_eq!(group.limit_reached, limited);
            assert_eq!(group.ordinary_usage_allowed, allowed);
            assert_eq!(group.rate_limit_reached_type.as_deref(), rate_reason);
        }
    }

    #[test]
    fn schedule_changes_and_failures_preserve_the_last_measurement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(agent_usage_snapshot::FILE_NAME);
        let mut settings = Settings::default();
        settings
            .upsert(crate::EntryDraft {
                id: None,
                name: None,
                config: Configuration::CodexInference {
                    options: Default::default(),
                },
            })
            .unwrap();
        let entry = &mut settings.providers[0];
        entry.auto_refresh = true;
        let id = entry.id.clone();
        let generation = entry.generation;
        let mut cache = UsageCache::load(path.clone(), &settings);
        let updated = Utc::now();
        let mut report = UsageReport::new(Provider::Codex);
        report
            .metrics
            .push(Metric::window("Five hours", Some(300), 20.0, None));
        cache.record(
            &EntryReport {
                entry_id: id.clone(),
                generation,
                report: Some(report),
                source_report: None,
            },
            updated,
        );

        let due = updated + chrono::Duration::minutes(15);
        settings.set_auto_refresh(&id, true, 900).unwrap();
        cache.sync_settings(&settings);
        cache.set_deadline(&id, Some(due));
        cache.record(
            &EntryReport {
                entry_id: id.clone(),
                generation,
                report: Some(UsageReport::failed(
                    Provider::Codex,
                    "sensitive error detail",
                )),
                source_report: None,
            },
            updated + chrono::Duration::minutes(1),
        );
        let saved = agent_usage_snapshot::read(&path).unwrap();
        let entry = &saved.entries[0];
        assert_eq!(entry.last_updated_at, Some(updated));
        assert_eq!(entry.next_update_at, Some(due));
        assert!(matches!(
            entry.last_attempt_status,
            Some(AttemptStatus::Failed)
        ));
        assert_eq!(
            entry.usage.as_ref().unwrap()[0].metrics[0]["used_percent"],
            20.0
        );
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("sensitive error detail"));

        settings.set_auto_refresh(&id, false, 900).unwrap();
        cache.sync_settings(&settings);
        let saved = agent_usage_snapshot::read(&path).unwrap();
        assert_eq!(saved.entries[0].next_update_at, None);
        assert_eq!(saved.entries[0].last_updated_at, Some(updated));

        settings.set_auto_refresh(&id, true, 900).unwrap();
        cache.sync_settings(&settings);
        cache.set_deadline(&id, Some(due));
        cache.close();
        assert_eq!(
            agent_usage_snapshot::read(&path).unwrap().entries[0].next_update_at,
            None
        );

        settings.providers[0].generation += 1;
        let _cache = UsageCache::load(path.clone(), &settings);
        let saved = agent_usage_snapshot::read(&path).unwrap();
        assert_eq!(saved.entries[0].last_updated_at, None);
        assert!(saved.entries[0].usage.is_none());
    }
}
