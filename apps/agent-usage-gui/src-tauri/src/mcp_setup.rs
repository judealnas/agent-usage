use std::{
    fs, io,
    io::Write,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use toml_edit::{value, DocumentMut, Item, Table};

const SERVER: &str = "agent_usage";
const CONFLICT: &str =
    "The existing agent_usage entry has a different configuration. Review it before running setup again.";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Client {
    Codex,
    Claude,
}

impl Client {
    fn config_path(self) -> Result<PathBuf, String> {
        let override_var = match self {
            Self::Codex => "CODEX_HOME",
            Self::Claude => "CLAUDE_CONFIG_DIR",
        };
        let override_directory = std::env::var_os(override_var)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let path = match (self, override_directory) {
            (Self::Codex, Some(dir)) => dir.join("config.toml"),
            (Self::Claude, Some(dir)) => dir.join(".claude.json"),
            (client, None) => {
                let home = dirs::home_dir().ok_or("Could not find the user home directory.")?;
                match client {
                    Self::Codex => home.join(".codex").join("config.toml"),
                    Self::Claude => home.join(".claude.json"),
                }
            }
        };
        if !path.is_absolute() {
            return Err(format!(
                "{override_var} must use an absolute directory for setup."
            ));
        }
        Ok(path)
    }
}

#[derive(Serialize)]
pub struct Setup {
    executable: PathBuf,
    codex_config: Result<PathBuf, String>,
    claude_config: Result<PathBuf, String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Registration {
    Added,
    AlreadyConfigured,
}

#[tauri::command]
pub fn get_mcp_setup() -> Result<Setup, String> {
    Ok(Setup {
        executable: bundled_executable()?,
        codex_config: Client::Codex.config_path(),
        claude_config: Client::Claude.config_path(),
    })
}

#[tauri::command]
pub fn configure_mcp(client: Client) -> Result<Registration, String> {
    let executable = bundled_executable()?;
    let path = client.config_path()?;
    register(client, &path, &executable).map_err(|error| format!("{}: {error}", path.display()))
}

fn bundled_executable() -> Result<PathBuf, String> {
    let gui = std::env::current_exe().map_err(|error| error.to_string())?;
    let path = gui.with_file_name(format!("agent-usage-mcp{}", std::env::consts::EXE_SUFFIX));
    path.is_file()
        .then_some(path)
        .ok_or_else(|| "The bundled MCP executable was not found in this installation.".into())
}

fn register(
    client: Client,
    requested_path: &Path,
    executable: &Path,
) -> Result<Registration, String> {
    let command = executable
        .to_str()
        .ok_or("The bundled MCP executable path could not be represented as text.")?;
    let path = match fs::symlink_metadata(requested_path) {
        Ok(metadata) if metadata.is_symlink() => fs::canonicalize(requested_path)
            .map_err(|error| format!("Could not resolve the config link: {error}"))?,
        Ok(_) => requested_path.to_owned(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => requested_path.to_owned(),
        Err(error) => return Err(format!("Could not inspect the configuration: {error}")),
    };
    let existing = read_document(&path)?;
    let input = existing.as_deref().unwrap_or(match client {
        Client::Codex => "",
        Client::Claude => "{}",
    });
    let (input, bom) = input
        .strip_prefix('\u{feff}')
        .map_or((input, ""), |text| (text, "\u{feff}"));
    let output = match client {
        Client::Codex => configure_codex(input, command)?,
        Client::Claude => configure_claude(input, command)?,
    };
    let Some(output) = output else {
        return Ok(Registration::AlreadyConfigured);
    };

    let parent = path
        .parent()
        .ok_or("The configuration has no parent directory.")?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create the configuration directory: {error}"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Could not prepare a temporary configuration file: {error}"))?;
    file.write_all(bom.as_bytes())
        .and_then(|()| file.write_all(output.as_bytes()))
        .and_then(|()| file.as_file().sync_all())
        .map_err(|error| format!("Could not write the temporary configuration: {error}"))?;
    if read_document(&path)? != existing {
        return Err("The configuration changed during setup. Try again.".into());
    }
    let result = if existing.is_some() {
        file.persist(&path)
    } else {
        file.persist_noclobber(&path)
    };
    result.map_err(|error| format!("Could not save the configuration: {}", error.error))?;
    Ok(Registration::Added)
}

fn read_document(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Could not read the configuration: {error}")),
    }
}

fn configure_codex(input: &str, command: &str) -> Result<Option<String>, String> {
    let mut document: DocumentMut = input
        .parse()
        .map_err(|_| "Could not parse the Codex configuration as TOML.")?;
    if !document.contains_key("mcp_servers") {
        let mut table = Table::new();
        table.set_implicit(true);
        document["mcp_servers"] = Item::Table(table);
    }
    let servers = document["mcp_servers"]
        .as_table_like_mut()
        .ok_or("Codex mcp_servers must be a table.")?;
    if let Some(entry) = servers.get(SERVER) {
        let matched = entry.as_table_like().is_some_and(|entry| {
            entry
                .get("command")
                .and_then(Item::as_str)
                .is_some_and(|path| same_command(path, command))
                && entry.get("url").is_none()
                && entry
                    .get("enabled")
                    .is_none_or(|enabled| enabled.as_bool() == Some(true))
                && entry
                    .get("args")
                    .is_none_or(|args| args.as_array().is_some_and(|args| args.is_empty()))
        });
        return if matched {
            Ok(None)
        } else {
            Err(CONFLICT.into())
        };
    }
    let mut entry = Table::new();
    entry.insert("command", value(command));
    servers.insert(SERVER, Item::Table(entry));
    Ok(Some(document.to_string()))
}

fn configure_claude(input: &str, command: &str) -> Result<Option<String>, String> {
    let mut document: Value = serde_json::from_str(input)
        .map_err(|_| "Could not parse the Claude Code configuration as JSON.")?;
    let root = document
        .as_object_mut()
        .ok_or("The Claude Code configuration must be an object.")?;
    let servers = root
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Claude Code mcpServers must be an object.")?;
    if let Some(entry) = servers.get(SERVER) {
        let matched = entry
            .get("command")
            .and_then(Value::as_str)
            .is_some_and(|path| same_command(path, command))
            && entry
                .get("type")
                .is_none_or(|transport| transport.as_str() == Some("stdio"))
            && entry.get("url").is_none()
            && entry
                .get("args")
                .is_none_or(|args| args.as_array().is_some_and(Vec::is_empty));
        return if matched {
            Ok(None)
        } else {
            Err(CONFLICT.into())
        };
    }
    servers.insert(
        SERVER.into(),
        json!({"type": "stdio", "command": command, "args": []}),
    );
    let mut output = serde_json::to_string_pretty(&document)
        .map_err(|_| "Could not serialize the Claude Code configuration.")?;
    output.push('\n');
    if input.contains("\r\n") {
        output = output.replace('\n', "\r\n");
    }
    Ok(Some(output))
}

fn same_command(existing: &str, expected: &str) -> bool {
    existing == expected
        || (Path::new(existing).is_absolute()
            && fs::canonicalize(existing).ok().is_some_and(|resolved| {
                fs::canonicalize(expected).is_ok_and(|expected| resolved == expected)
            }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_preserves_unrelated_settings_comments_and_servers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let executable = dir.path().join("Agent Usage").join("agent-usage-mcp.exe");
        let original = "# Personal settings\nmodel = \"example\"\n\n[mcp_servers.other]\nurl = \"https://example.com/mcp\"\n";
        fs::write(&path, original).unwrap();

        assert_eq!(
            register(Client::Codex, &path, &executable),
            Ok(Registration::Added)
        );
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains(original));
        let config: DocumentMut = saved.parse().unwrap();
        assert_eq!(
            config["mcp_servers"][SERVER]["command"].as_str(),
            executable.to_str()
        );

        assert_eq!(
            register(Client::Codex, &path, &executable),
            Ok(Registration::AlreadyConfigured)
        );
        assert!(register(Client::Codex, &path, &dir.path().join("other.exe")).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), saved);
    }

    #[test]
    fn claude_registers_at_user_scope_and_keeps_project_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude.json");
        let executable = dir.path().join("Agent Usage").join("agent-usage-mcp.exe");
        let original = r#"{"projects":{"/example":{"mcpServers":{"agent_usage":{"command":"project-server"}}}},"mcpServers":{"other":{"type":"stdio","command":"another"}},"large":123456789012345678901234567890}"#;
        fs::write(&path, original).unwrap();
        assert_eq!(
            register(Client::Claude, &path, &executable),
            Ok(Registration::Added)
        );

        let saved = fs::read_to_string(&path).unwrap();
        let mut config: Value = serde_json::from_str(&saved).unwrap();
        let added = config["mcpServers"]
            .as_object_mut()
            .unwrap()
            .shift_remove(SERVER)
            .unwrap();
        assert_eq!(
            added,
            json!({"type":"stdio","command":executable.to_str().unwrap(),"args":[]})
        );
        assert_eq!(config, serde_json::from_str::<Value>(original).unwrap());

        assert_eq!(
            register(Client::Claude, &path, &executable),
            Ok(Registration::AlreadyConfigured)
        );
        assert!(register(Client::Claude, &path, &dir.path().join("other.exe")).is_err());
        assert_eq!(fs::read_to_string(path).unwrap(), saved);
    }

    #[test]
    fn creates_missing_configs_and_leaves_bad_configs_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("agent-usage-mcp.exe");
        for (client, name, malformed) in [
            (Client::Codex, "config.toml", "[broken"),
            (Client::Claude, ".claude.json", "{broken"),
        ] {
            let path = dir.path().join("new").join(name);
            assert_eq!(
                register(client, &path, &executable),
                Ok(Registration::Added)
            );
            assert_eq!(
                register(client, &path, &executable),
                Ok(Registration::AlreadyConfigured)
            );
            fs::write(&path, malformed).unwrap();
            assert!(register(client, &path, &executable).is_err());
            assert_eq!(fs::read_to_string(path).unwrap(), malformed);
        }
    }
}
