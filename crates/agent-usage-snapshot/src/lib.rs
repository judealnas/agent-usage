use std::{
    fs, io,
    path::{Path, PathBuf},
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const FILE_NAME: &str = "usage-snapshot.json";

pub fn default_path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("agent-usage-gui").join(FILE_NAME))
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub schema_version: u32,
    pub entries: Vec<Entry>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub entry_id: String,
    pub generation: u64,
    pub label: String,
    pub source: Source,
    pub auto_refresh: bool,
    pub interval_seconds: u64,
    pub last_updated_at: Option<DateTime<Utc>>,
    pub next_update_at: Option<DateTime<Utc>>,
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub last_attempt_status: Option<AttemptStatus>,
    pub usage: Option<Vec<QuotaGroup>>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    CodexInference,
    CodexAccount,
    Claude,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptStatus {
    Success,
    Failed,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct QuotaGroup {
    pub label: Option<String>,
    pub plan: Option<String>,
    pub metrics: Vec<serde_json::Value>,
    pub limit_reached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ordinary_usage_allowed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limit_reached_type: Option<String>,
}

pub fn read(path: &Path) -> io::Result<Snapshot> {
    let raw: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if raw
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        != Some(SCHEMA_VERSION.into())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported snapshot schema",
        ));
    }
    let snapshot = serde_json::from_value(raw)?;
    Ok(snapshot)
}
