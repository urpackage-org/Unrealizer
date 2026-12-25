// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `unrealizer mcp setup`: print or safely install MCP configuration for
//! Claude Desktop, Claude Code, Cursor, VS Code, Antigravity, opencode, Qoder or Jan.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use clap::{Args, ValueEnum};
use serde_json::{json, Map, Value};
use unrealizer_viewer::ai_setup::{self, AiClient};

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpClient {
    All,
    ClaudeDesktop,
    ClaudeCode,
    Cursor,
    Vscode,
    Antigravity,
    Opencode,
    Qoder,
    Jan,
}

impl McpClient {
    fn to_ai_clients(self) -> Vec<AiClient> {
        match self {
            McpClient::All => AiClient::ALL.to_vec(),
            McpClient::ClaudeDesktop => vec![AiClient::ClaudeDesktop],
            McpClient::ClaudeCode => vec![AiClient::ClaudeCode],
            McpClient::Cursor => vec![AiClient::Cursor],
            McpClient::Vscode => vec![AiClient::VsCode],
            McpClient::Antigravity => vec![AiClient::Antigravity],
            McpClient::Opencode => vec![AiClient::OpenCode],
            McpClient::Qoder => vec![AiClient::Qoder],
            McpClient::Jan => vec![AiClient::Jan],
        }
    }

    fn slug(client: AiClient) -> &'static str {
        match client {
            AiClient::ClaudeDesktop => "claude-desktop",
            AiClient::Antigravity => "antigravity",
            AiClient::Cursor => "cursor",
            AiClient::VsCode => "vscode",
            AiClient::ClaudeCode => "claude-code",
            AiClient::OpenCode => "opencode",
            AiClient::Qoder => "qoder",
            AiClient::Jan => "jan",
        }
    }
}

#[derive(Args, Debug, Clone)]
pub struct McpSetupArgs {
    /// Which AI assistant to configure (default: all)
    #[arg(long, value_enum, default_value_t = McpClient::All)]
    pub client: McpClient,

    /// Directory where MCP tools save exports, renders, and mixes
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Include `--allow-install` in the generated MCP server args
    #[arg(long)]
    pub allow_install: bool,

    /// Include `--allow-write-anywhere` in the generated MCP server args
    #[arg(long)]
    pub allow_write_anywhere: bool,

    /// Write/merge the Unrealizer entry into the client's config file (creates a `.bak` backup first)
    #[arg(long)]
    pub write: bool,

    /// Override the target JSON config file path when using `--write`
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,
}

fn current_command_path() -> String {
    if let Ok(cur) = std::env::current_exe() {
        if cur.is_file() {
            return cur.display().to_string();
        }
    }
    "unrealizer".to_string()
}

fn default_output_dir() -> PathBuf {
    unrealizer_viewer::prefs::user_output_dir("mcp")
}

pub fn run(args: &McpSetupArgs, json_mode: bool) -> anyhow::Result<()> {
    let command = current_command_path();
    let raw_output_dir = args
        .output_dir
        .clone()
        .unwrap_or_else(default_output_dir)
        .display()
        .to_string();
    let output_dir = ai_setup::absolutize_output_dir(&raw_output_dir);

    if args.write {
        return run_write(args, &command, &output_dir, json_mode);
    }

    let clients = args.client.to_ai_clients();
    if json_mode {
        let entries: Vec<Value> = clients
            .iter()
            .map(|&c| {
                json!({
                    "client": McpClient::slug(c),
                    "label": c.label(),
                    "config_path": c.write_path().map(|p| p.display().to_string()),
                    "snippet": ai_setup::build_snippet(
                        c,
                        &command,
                        &output_dir,
                        args.allow_install,
                        args.allow_write_anywhere,
                    ),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "command": command,
                "output_dir": output_dir,
                "clients": entries,
            }))?
        );
        return Ok(());
    }

    println!("Unrealizer MCP setup");
    println!("  Executable:    {command}");
    println!("  Output folder: {output_dir}");
    println!();
    for c in clients {
        println!("== {} ==", c.label());
        println!("Target: {}", c.config_hint());
        println!(
            "{}",
            ai_setup::build_snippet(
                c,
                &command,
                &output_dir,
                args.allow_install,
                args.allow_write_anywhere,
            )
        );
        println!();
    }
    println!(
        "Tip: pass `--client <name> --write` (e.g. `unrealizer mcp setup --client cursor --write`) \
         to merge this entry automatically with a .bak backup."
    );
    Ok(())
}

fn run_write(
    args: &McpSetupArgs,
    command: &str,
    output_dir: &str,
    json_mode: bool,
) -> anyhow::Result<()> {
    let target_client = match args.client {
        McpClient::All => {
            bail!("pass a specific `--client` (claude-desktop, antigravity, cursor, vscode, opencode, jan) with `--write`");
        }
        McpClient::ClaudeCode => {
            let cmd = ai_setup::build_snippet(
                AiClient::ClaudeCode,
                command,
                output_dir,
                args.allow_install,
                args.allow_write_anywhere,
            );
            bail!("Claude Code manages its own config; run this command instead:\n  {cmd}");
        }
        McpClient::ClaudeDesktop => AiClient::ClaudeDesktop,
        McpClient::Cursor => AiClient::Cursor,
        McpClient::Vscode => AiClient::VsCode,
        McpClient::Antigravity => AiClient::Antigravity,
        McpClient::Opencode => AiClient::OpenCode,
        McpClient::Jan => AiClient::Jan,
        McpClient::Qoder => {
            let snippet = ai_setup::build_snippet(
                AiClient::Qoder,
                command,
                output_dir,
                args.allow_install,
                args.allow_write_anywhere,
            );
            bail!(
                "Qoder keeps MCP servers in its own settings. In Qoder: {}\n{snippet}",
                AiClient::Qoder.config_hint()
            );
        }
    };

    let config_path = match &args.config {
        Some(p) => p.clone(),
        None => target_client.write_path().with_context(|| {
            format!(
                "could not determine default config path for {}; pass `--config <FILE>`",
                target_client.label()
            )
        })?,
    };

    let server_args =
        ai_setup::build_mcp_args(output_dir, args.allow_install, args.allow_write_anywhere);
    let backup = install_mcp_entry(&config_path, target_client, command, &server_args)?;

    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "client": McpClient::slug(target_client),
                "config_path": config_path.display().to_string(),
                "backup_path": backup.as_ref().map(|p| p.display().to_string()),
                "output_dir": output_dir,
            }))?
        );
    } else {
        println!(
            "Updated {} for {}",
            config_path.display(),
            target_client.label()
        );
        if let Some(bak) = backup {
            println!("Backup saved: {}", bak.display());
        }
        println!(
            "Restart {} to pick up Unrealizer's MCP tools.",
            target_client.label()
        );
        if target_client == AiClient::Jan {
            println!("If you moved Jan's data folder, pass `--config <folder>/mcp_config.json`.");
        }
    }
    Ok(())
}

/// The options in an existing entry's argument list that setup does not write
/// itself (`--game`, `--ue`, `--timeout`, ...), in order.
fn added_options(existing: &[Value]) -> Vec<Value> {
    let words: Vec<&str> = existing.iter().filter_map(Value::as_str).collect();
    // Cargo and similar launchers put their own options before the separator.
    let start = words.iter().position(|&w| w == "--").map_or(0, |i| i + 1);
    let mut words = words[start..].iter();
    let mut kept = Vec::new();
    loop {
        match words.next().copied() {
            Some("mcp") => break,
            Some("--json") => kept.push(Value::from("--json")),
            Some(arg)
                if matches!(
                    arg.split('=').next(),
                    Some("--game" | "--ue" | "--usmap" | "--aes-key")
                ) =>
            {
                kept.push(Value::from(arg));
                if !arg.contains('=') {
                    let Some(&value) = words.next() else {
                        return Vec::new();
                    };
                    kept.push(Value::from(value));
                }
            }
            Some(_) => {}
            None => return Vec::new(),
        }
    }
    while let Some(&word) = words.next() {
        match word {
            "--output-dir" => {
                words.next();
            }
            "--allow-install" | "--allow-write-anywhere" => {}
            _ if word.starts_with("--output-dir=") => {}
            _ => kept.push(Value::from(word)),
        }
    }
    kept
}

/// Merge `"unrealizer"` into `config_path`'s MCP server map (`"servers"` for
/// VS Code, `"mcp"` for opencode, `"mcpServers"` for the rest), writing a `<file>.bak` backup if the
/// file already existed and no `.bak` exists yet. Preserves symlinks and file
/// permissions. Returns `Some(backup_path)` when a new backup was written.
pub fn install_mcp_entry(
    config_path: &Path,
    client: AiClient,
    command: &str,
    server_args: &[String],
) -> anyhow::Result<Option<PathBuf>> {
    let existed = config_path.exists();
    if !existed && std::fs::symlink_metadata(config_path).is_ok() {
        bail!("cannot resolve config link {}", config_path.display());
    }
    let target_path = if existed {
        std::fs::canonicalize(config_path).unwrap_or_else(|_| config_path.to_path_buf())
    } else {
        config_path.to_path_buf()
    };
    let existing_perms = if existed {
        Some(
            std::fs::metadata(&target_path)
                .with_context(|| format!("stat existing config {}", target_path.display()))?
                .permissions(),
        )
    } else {
        None
    };

    let mut root: Value = if existed {
        let raw = std::fs::read_to_string(&target_path)
            .with_context(|| format!("read existing config {}", target_path.display()))?;
        let trimmed = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw).trim();
        if trimmed.is_empty() {
            Value::Object(Map::new())
        } else {
            serde_json::from_str(trimmed).with_context(|| {
                format!(
                    "existing config {} is not strict JSON (if it uses comments or trailing commas, paste the snippet manually); refusing to overwrite",
                    target_path.display()
                )
            })?
        }
    } else {
        Value::Object(Map::new())
    };

    let root_obj = root
        .as_object_mut()
        .context("config root must be a JSON object")?;

    let (section_key, entry) = ai_setup::config_entry(client, command, server_args);

    let servers_val = root_obj
        .entry(section_key.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_obj = servers_val
        .as_object_mut()
        .with_context(|| format!("`{section_key}` in config must be a JSON object"))?;
    if let Some(Value::Object(existing)) = servers_obj.get_mut("unrealizer") {
        for (key, value) in entry.as_object().context("invalid server entry")? {
            let mut value = value.clone();
            // opencode keeps the program and its arguments in one list.
            if let (Some(new), Some(Value::Array(old))) = (value.as_array_mut(), existing.get(key))
            {
                let args = if key == "command" {
                    old.get(1..).unwrap_or_default()
                } else {
                    old
                };
                new.extend(added_options(args));
            }
            // Jan and opencode supply defaults for new servers.
            if !matches!(key.as_str(), "env" | "active" | "enabled") || !existing.contains_key(key)
            {
                existing.insert(key.clone(), value);
            }
        }
    } else {
        servers_obj.insert("unrealizer".to_string(), entry);
    }

    let backup = if existed {
        let bak_name = format!(
            "{}.bak",
            config_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("mcp.json")
        );
        let bak_path = config_path.with_file_name(bak_name);
        if !bak_path.exists() {
            std::fs::copy(&target_path, &bak_path)
                .with_context(|| format!("create backup {}", bak_path.display()))?;
            if let Some(perms) = &existing_perms {
                let _ = std::fs::set_permissions(&bak_path, perms.clone());
            }
            Some(bak_path)
        } else {
            None
        }
    } else {
        None
    };

    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create config folder {}", parent.display()))?;
    }
    let formatted = format!("{}\n", serde_json::to_string_pretty(&root)?);
    let tmp = target_path.with_file_name(format!(
        ".{}.{}.tmp",
        target_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mcp"),
        std::process::id()
    ));
    std::fs::write(&tmp, formatted.as_bytes())
        .with_context(|| format!("write temp config {}", tmp.display()))?;
    if let Some(perms) = existing_perms {
        if let Err(e) = std::fs::set_permissions(&tmp, perms) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e)
                .with_context(|| format!("preserve permissions on {}", target_path.display()));
        }
    }
    if let Err(e) = std::fs::rename(&tmp, &target_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("replace config {}", target_path.display()));
    }
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "unrealizer_mcp_setup_{tag}_{}_{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn install_preserves_custom_server_settings() {
        let dir = TempDir::new("custom");
        for client in [AiClient::Cursor, AiClient::Jan] {
            let cfg = dir.0.join("mcp.json");
            std::fs::write(
                &cfg,
                r#"{"mcpServers":{"unrealizer":{"command":"old","env":{"LANG":"C"},"timeout":60,"active":false}}}"#,
            )
            .unwrap();
            install_mcp_entry(&cfg, client, "new", &["mcp".into()]).unwrap();
            let data: Value = serde_json::from_slice(&std::fs::read(cfg).unwrap()).unwrap();
            let entry = &data["mcpServers"]["unrealizer"];
            assert_eq!(entry["command"], "new");
            assert_eq!(entry["args"], json!(["mcp"]));
            assert_eq!(entry["env"]["LANG"], "C");
            assert_eq!(entry["timeout"], 60);
            assert_eq!(entry["active"], false);
        }
    }

    #[test]
    fn setup_distinguishes_game_value_from_subcommand() {
        let args = json!(["--game", "mcp", "--ue", "4.27", "mcp", "--timeout", "600"]);
        assert_eq!(
            added_options(args.as_array().unwrap()),
            ["--game", "mcp", "--ue", "4.27", "--timeout", "600"]
        );
    }

    #[test]
    fn setup_drops_cargo_wrapper() {
        let args = json!(["run", "--release", "--", "mcp", "--timeout", "600"]);
        assert_eq!(
            added_options(args.as_array().unwrap()),
            ["--timeout", "600"]
        );
    }

    #[test]
    fn install_keeps_options_the_user_added() {
        let dir = TempDir::new("options");
        let cfg = dir.0.join("mcp.json");
        let new = ["mcp", "--output-dir", "/new"].map(String::from);
        for (client, section, key, first) in [
            (AiClient::Cursor, "mcpServers", "args", None),
            (AiClient::OpenCode, "mcp", "command", Some("unrealizer")),
        ] {
            let mut old: Vec<&str> = first.map(|_| "old").into_iter().collect();
            old.extend([
                "--ue",
                "4.15",
                "mcp",
                "--output-dir",
                "/old",
                "--allow-install",
            ]);
            old.extend(["--game", "/Games/UT4", "--timeout", "600"]);
            let data = json!({section: {"unrealizer": {key: old}}});
            std::fs::write(&cfg, data.to_string()).unwrap();
            let mut want: Vec<&str> = first.into_iter().collect();
            want.extend(["mcp", "--output-dir", "/new", "--ue", "4.15"]);
            want.extend(["--game", "/Games/UT4", "--timeout", "600"]);
            for _ in 0..2 {
                install_mcp_entry(&cfg, client, "unrealizer", &new).unwrap();
                let data: Value = serde_json::from_slice(&std::fs::read(&cfg).unwrap()).unwrap();
                assert_eq!(data[section]["unrealizer"][key], json!(want));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn install_refuses_dangling_config_link() {
        let dir = TempDir::new("dangling");
        let cfg = dir.0.join("mcp.json");
        let target = dir.0.join("missing.json");
        std::os::unix::fs::symlink(&target, &cfg).unwrap();
        assert!(install_mcp_entry(&cfg, AiClient::Cursor, "unrealizer", &[]).is_err());
        assert_eq!(std::fs::read_link(cfg).unwrap(), target);
        assert!(!target.exists());
    }

    #[test]
    fn install_creates_new_and_preserves_existing_servers_with_backup() {
        let dir = TempDir::new("merge");
        let cfg = dir.0.join("nested").join("mcp.json");
        let args = vec![
            "mcp".into(),
            "--output-dir".into(),
            "/tmp/unrealizer-out".into(),
        ];

        // Fresh creation.
        let bak = install_mcp_entry(&cfg, AiClient::Cursor, "unrealizer", &args).unwrap();
        assert!(bak.is_none());
        let first: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(first["mcpServers"]["unrealizer"]["command"], "unrealizer");

        // Existing config with another server & custom top-level field.
        std::fs::write(
            &cfg,
            r#"{"theme":"dark","mcpServers":{"other":{"command":"foo","args":["bar"]}}}"#,
        )
        .unwrap();
        let bak = install_mcp_entry(&cfg, AiClient::Cursor, "/bin/unrealizer", &args).unwrap();
        let bak_path = bak.expect("backup written");
        assert!(bak_path.is_file());
        assert!(std::fs::read_to_string(&bak_path)
            .unwrap()
            .contains("\"other\""));

        let merged: Value = serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(merged["theme"], "dark");
        assert_eq!(merged["mcpServers"]["other"]["command"], "foo");
        assert_eq!(
            merged["mcpServers"]["unrealizer"]["command"],
            "/bin/unrealizer"
        );
    }

    #[test]
    fn install_uses_servers_key_for_vscode_and_rejects_bad_json() {
        let dir = TempDir::new("vscode_err");
        let vscode = dir.0.join("vscode-mcp.json");
        let args = vec!["mcp".into()];
        install_mcp_entry(&vscode, AiClient::VsCode, "unrealizer", &args).unwrap();
        let parsed: Value =
            serde_json::from_str(&std::fs::read_to_string(&vscode).unwrap()).unwrap();
        assert_eq!(parsed["servers"]["unrealizer"]["type"], "stdio");
        assert!(parsed.get("mcpServers").is_none());

        let broken = dir.0.join("broken.json");
        std::fs::write(&broken, "{not valid json").unwrap();
        assert!(install_mcp_entry(&broken, AiClient::Antigravity, "unrealizer", &args).is_err());

        // UTF-8 BOM parses cleanly and second run preserves original .bak.
        let bom_cfg = dir.0.join("bom.json");
        std::fs::write(
            &bom_cfg,
            "\u{FEFF}{\"mcpServers\":{\"orig\":{\"command\":\"x\"}}}",
        )
        .unwrap();
        let first_bak = install_mcp_entry(&bom_cfg, AiClient::Cursor, "unrealizer", &args)
            .unwrap()
            .expect("first backup");
        let second_bak =
            install_mcp_entry(&bom_cfg, AiClient::Cursor, "unrealizer2", &args).unwrap();
        assert!(second_bak.is_none());
        let bak_text = std::fs::read_to_string(first_bak).unwrap();
        assert!(!bak_text.contains("unrealizer"));
    }

    #[test]
    fn install_writes_opencode_and_jan_shapes() {
        let dir = TempDir::new("oc_jan");
        let args = vec!["mcp".into()];
        let oc = dir.0.join("opencode.json");
        std::fs::write(
            &oc,
            r#"{"theme":"opencode","mcp":{"other":{"type":"local","command":["x"]}}}"#,
        )
        .unwrap();
        install_mcp_entry(&oc, AiClient::OpenCode, "unrealizer", &args).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&oc).unwrap()).unwrap();
        assert_eq!(v["theme"], "opencode");
        assert_eq!(v["mcp"]["other"]["command"][0], "x");
        assert_eq!(v["mcp"]["unrealizer"]["type"], "local");
        assert_eq!(v["mcp"]["unrealizer"]["command"][1], "mcp");

        let jan = dir.0.join("mcp_config.json");
        std::fs::write(
            &jan,
            r#"{"mcpServers":{},"mcpSettings":{"toolCallTimeoutSeconds":30}}"#,
        )
        .unwrap();
        install_mcp_entry(&jan, AiClient::Jan, "unrealizer", &args).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&jan).unwrap()).unwrap();
        assert_eq!(v["mcpSettings"]["toolCallTimeoutSeconds"], 30);
        assert_eq!(v["mcpServers"]["unrealizer"]["active"], true);
    }

    #[test]
    fn added_options_skips_launcher_command_before_mcp() {
        let existing = vec![
            Value::from("/usr/bin/unrealizer"),
            Value::from("mcp"),
            Value::from("--timeout"),
            Value::from("600"),
        ];
        assert_eq!(
            added_options(&existing),
            vec![Value::from("--timeout"), Value::from("600")]
        );
        let missing = vec![Value::from("/usr/bin/unrealizer"), Value::from("serve")];
        assert!(added_options(&missing).is_empty());
    }
}
