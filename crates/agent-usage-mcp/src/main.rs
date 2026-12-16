use std::{io, path::PathBuf};

use chrono::Utc;
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router,
    transport::stdio, ServiceExt,
};
use serde_json::json;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct Query {
    /// Filter by the stable ID of a configured GUI entry.
    entry_id: Option<String>,
}

#[derive(Clone)]
struct UsageServer {
    snapshot_path: PathBuf,
}

#[tool_router(server_handler)]
impl UsageServer {
    #[tool(
        description = "Read the latest usage saved by Agent Usage. Never contacts providers or starts a refresh. Timestamps are UTC.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    fn get_usage_snapshot(&self, Parameters(query): Parameters<Query>) -> CallToolResult {
        let response = match agent_usage_snapshot::read(&self.snapshot_path) {
            Ok(snapshot) => {
                let now = Utc::now();
                let entries: Vec<_> = snapshot
                    .entries
                    .into_iter()
                    .filter(|entry| {
                        query
                            .entry_id
                            .as_ref()
                            .is_none_or(|id| id == &entry.entry_id)
                    })
                    .map(|entry| {
                        let age_seconds = entry
                            .last_updated_at
                            .map(|updated| (now - updated).num_seconds().max(0));
                        let overdue = entry.next_update_at.is_some_and(|due| due < now);
                        json!({
                            "entry": entry,
                            "age_seconds": age_seconds,
                            "overdue": overdue,
                        })
                    })
                    .collect();
                let status = if query.entry_id.is_some() && entries.is_empty() {
                    "entry_not_found"
                } else {
                    "ok"
                };
                json!({"status": status, "schema_version": snapshot.schema_version, "entries": entries})
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => json!({
                "status": "snapshot_missing",
                "message": "Open Agent Usage to populate the snapshot."
            }),
            Err(_) => json!({
                "status": "snapshot_unreadable",
                "message": "Agent Usage could not read this snapshot or its schema is incompatible."
            }),
        };
        CallToolResult::structured(response)
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let snapshot_path = agent_usage_snapshot::default_path()
        .ok_or_else(|| io::Error::other("Could not locate the user configuration directory"))?;
    UsageServer { snapshot_path }
        .serve(stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_see_new_snapshots_without_restarting() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join(agent_usage_snapshot::FILE_NAME);
        let reader = UsageServer {
            snapshot_path: path.clone(),
        };
        let another = reader.clone();
        let call = |server: &UsageServer| {
            server
                .get_usage_snapshot(Parameters(Query {
                    entry_id: Some("entry-1".into()),
                }))
                .structured_content
                .unwrap()
        };
        assert_eq!(call(&reader)["status"], "snapshot_missing");
        for (used_percent, timestamp) in
            [(10, "2026-01-01T01:00:00Z"), (20, "2026-01-01T02:00:00Z")]
        {
            let fixture = json!({"schema_version": 1, "entries": [{
                "entry_id": "entry-1",
                "generation": 0,
                "label": "Example",
                "source": "claude",
                "auto_refresh": false,
                "interval_seconds": 300,
                "last_updated_at": timestamp,
                "next_update_at": null,
                "last_attempt_at": timestamp,
                "last_attempt_status": "success",
                "usage": [{
                    "metrics": [{"kind": "window", "used_percent": used_percent}],
                    "limit_reached": false,
                }]
            }]});
            std::fs::write(&path, fixture.to_string()).unwrap();
            for server in [&reader, &another] {
                let output = call(server);
                assert_eq!(output["status"], "ok");
                let entry = &output["entries"][0]["entry"];
                assert_eq!(entry["last_updated_at"], timestamp);
                assert!(entry["next_update_at"].is_null());
                assert_eq!(
                    entry["usage"][0]["metrics"][0]["used_percent"],
                    used_percent
                );
            }
        }
        std::fs::write(path, r#"{"schema_version":999}"#).unwrap();
        assert_eq!(call(&reader)["status"], "snapshot_unreadable");
    }
}
