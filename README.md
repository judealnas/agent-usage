# agent-usage

A shared Rust library, command-line tool, and Windows desktop window for viewing
Codex and Claude Code subscription usage. The CLI and GUI are independently
installable. The GUI installer also bundles the CLI, which can be enabled from
Settings > General > Command line interface as `agent-usage-cli`.

**Disclosure:** The CLI project was generated using Fable 5.2.

## Projects

- [CLI](crates/agent-usage-cli/README.md): `agent-usage-cli`.
- [GUI](apps/agent-usage-gui/README.md): Tauri desktop window.
- `crates/agent-usage-core`: shared provider queries, credential lookup, and reports.

Codex supports two measurement strategies: the existing inference probe (which
consumes quota) and the official Codex App Server account query (which does not
start an inference turn). Inference and Claude queries use undocumented HTTP
endpoints. See the application READMEs for setup and source selection.

## Cached usage for agents

The GUI bundles `agent-usage-mcp`, a local stdio server with one tool,
`get_usage_snapshot`. In **Settings → General → Agent access**, select
**Set up Codex** or **Set up Claude Code**. The app adds an `agent_usage` entry to
the displayed user configuration file: Codex's `config.toml` or Claude Code's
`.claude.json`. The buttons can be used again to check an existing entry.
If the name is already in use for a different configuration, setup reports the
conflict for you to review. Open a new client session to pick up a new entry.
Pass an optional `entry_id` to the tool to select a single configured entry.

The GUI saves the snapshot beside its settings. Each entry records the time of
the last successful update and the next scheduled attempt in UTC. If automatic
refresh is disabled or the GUI quits cleanly, the next update is empty. If an
attempt fails, the snapshot retains the last successful measurement. The MCP
tool only reads the file, so repeated calls use no provider quota.

## Development

Install Rust and, for the GUI, Node.js, Visual Studio C++ build tools, and WebView2.
From the repository root:

```powershell
cargo test
cargo run -p agent-usage-cli -- --help
cargo install --path crates/agent-usage-cli --locked
cd apps/agent-usage-gui
npm ci
npm run tauri dev
npm run tauri build -- --ci -- --locked
```

The GUI installer is written under the root `target/release/bundle/nsis/`.
`cargo test` defaults to the core and CLI; on Windows, build the frontend with
`npm run prepare:cli` and `npm run build` in the GUI directory, then run
`cargo test --workspace` at the root. Tauri development and installer builds
automatically prepare the bundled CLI.

## Shared releases

All Rust packages inherit the root `[workspace.package].version`. Use
`cargo-release` to bump the shared Rust and GUI npm versions, commit, tag, and push:

```powershell
cargo release patch --workspace                  # preview
cargo release patch --workspace --execute        # release
```

Use `minor` instead of `patch` for a minor release. The checked-in configuration
creates one `vX.Y.Z` tag and disables crates.io publishing. The GUI package's
release configuration synchronizes `package.json` and `package-lock.json`.
Run `python scripts/check-version.py` to verify consistency.

The release workflow tests both applications and publishes one GitHub Release
with separate Windows CLI and GUI installer downloads, whole-workspace ZIP and
TAR.GZ source archives, and a checksum for every asset. Source builders need the
whole workspace because both applications use local library dependencies.

Releases are published from the shared repository: https://github.com/judealnas/agent-usage.

## Imported history

Both original histories are ancestors of `main`, with their commit hashes
preserved. The CLI's local co-author edits are included. The GUI's pending
changes were captured in the merge commit without modifying its original checkout.
Combined releases use plain `vX.Y.Z` tags. Historical application tags
are not retained in this repository.

## License

MIT. Original project licenses are retained in their respective directories.
