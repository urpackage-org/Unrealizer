// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Ready-to-copy MCP configuration snippets and config paths for AI assistants.

use std::path::PathBuf;
use std::time::Instant;

use serde_json::{json, Value};

use crate::prefs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AiClient {
    #[default]
    ClaudeDesktop,
    Antigravity,
    Cursor,
    VsCode,
    ClaudeCode,
    OpenCode,
    Qoder,
    Jan,
}

impl AiClient {
    pub const ALL: [AiClient; 8] = [
        AiClient::ClaudeDesktop,
        AiClient::Antigravity,
        AiClient::Cursor,
        AiClient::VsCode,
        AiClient::ClaudeCode,
        AiClient::OpenCode,
        AiClient::Qoder,
        AiClient::Jan,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AiClient::ClaudeDesktop => "Claude Desktop",
            AiClient::Antigravity => "Antigravity / Gemini",
            AiClient::Cursor => "Cursor",
            AiClient::VsCode => "VS Code",
            AiClient::ClaudeCode => "Claude Code (CLI)",
            AiClient::OpenCode => "opencode",
            AiClient::Qoder => "Qoder",
            AiClient::Jan => "Jan",
        }
    }

    pub fn config_path(self) -> Option<PathBuf> {
        let home = prefs::home_dir()?;
        match self {
            AiClient::ClaudeDesktop => {
                if cfg!(windows) {
                    std::env::var_os("APPDATA")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| Some(home.join("AppData").join("Roaming")))
                        .map(|d| d.join("Claude").join("claude_desktop_config.json"))
                } else if cfg!(target_os = "macos") {
                    Some(
                        home.join("Library")
                            .join("Application Support")
                            .join("Claude")
                            .join("claude_desktop_config.json"),
                    )
                } else {
                    let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| home.join(".config"));
                    Some(cfg_home.join("Claude").join("claude_desktop_config.json"))
                }
            }
            AiClient::Antigravity => {
                Some(home.join(".gemini").join("config").join("mcp_config.json"))
            }
            AiClient::Cursor => Some(home.join(".cursor").join("mcp.json")),
            AiClient::VsCode => {
                if cfg!(windows) {
                    std::env::var_os("APPDATA")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                        .or_else(|| Some(home.join("AppData").join("Roaming")))
                        .map(|d| d.join("Code").join("User").join("mcp.json"))
                } else if cfg!(target_os = "macos") {
                    Some(
                        home.join("Library")
                            .join("Application Support")
                            .join("Code")
                            .join("User")
                            .join("mcp.json"),
                    )
                } else {
                    let cfg_home = std::env::var_os("XDG_CONFIG_HOME")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| home.join(".config"));
                    Some(cfg_home.join("Code").join("User").join("mcp.json"))
                }
            }
            AiClient::OpenCode => {
                // opencode reads ~/.config/opencode on every OS.
                let dir = xdg_config_home(&home).join("opencode");
                let json = dir.join("opencode.json");
                let jsonc = dir.join("opencode.jsonc");
                Some(if !json.exists() && jsonc.exists() {
                    jsonc
                } else {
                    json
                })
            }
            // These take the snippet inside the app (see `config_hint`).
            AiClient::ClaudeCode | AiClient::Qoder | AiClient::Jan => None,
        }
    }

    /// The file `unrealizer mcp setup --write` edits. Same as
    /// [`Self::config_path`], plus Jan's `mcp_config.json` in its data folder
    /// (the snippet shown for Jan is the shape its Add dialog takes, not the file's).
    pub fn write_path(self) -> Option<PathBuf> {
        match self {
            AiClient::Jan => jan_data_folder().map(|d| d.join("mcp_config.json")),
            _ => self.config_path(),
        }
    }

    pub fn config_hint(self) -> String {
        match self {
            AiClient::ClaudeCode => {
                "Run this command in your terminal (registers Unrealizer in ~/.claude.json)".into()
            }
            AiClient::Qoder => "Qoder Settings › MCP › My Servers › + Add, paste this, then Save".into(),
            AiClient::Jan => {
                "Jan Settings › MCP Servers › + › </> (Add server by JSON), paste this, then turn it on"
                    .into()
            }
            _ => self
                .config_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
        }
    }
}

fn xdg_config_home(home: &std::path::Path) -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"))
}

/// Jan's default data folder (Settings › General › Jan Data Folder can move it).
fn jan_data_folder() -> Option<PathBuf> {
    let home = prefs::home_dir()?;
    Some(if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Jan")
            .join("data")
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Jan/data")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"))
            .join("Jan")
            .join("data")
    })
}

/// The `"unrealizer"` entry and the key it goes under in `client`'s config file.
pub fn config_entry(client: AiClient, command: &str, args: &[String]) -> (&'static str, Value) {
    match client {
        AiClient::VsCode => (
            "servers",
            json!({ "type": "stdio", "command": command, "args": args }),
        ),
        AiClient::OpenCode => {
            let mut cmd = vec![command.to_string()];
            cmd.extend(args.iter().cloned());
            (
                "mcp",
                json!({ "type": "local", "command": cmd, "enabled": true }),
            )
        }
        AiClient::Jan => (
            "mcpServers",
            json!({ "command": command, "args": args, "env": {}, "active": true }),
        ),
        _ => ("mcpServers", json!({ "command": command, "args": args })),
    }
}

/// Locate the `unrealizer` CLI binary beside this viewer executable when
/// installed together, falling back to `"unrealizer"` on `PATH`.
pub fn cli_command_path() -> String {
    let exe_name = if cfg!(windows) {
        "unrealizer.exe"
    } else {
        "unrealizer"
    };
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join(exe_name);
            if sibling.is_file() {
                return sibling.display().to_string();
            }
        }
    }
    "unrealizer".to_string()
}

pub fn absolutize_output_dir(output_dir: &str) -> String {
    let trimmed = output_dir.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let p = std::path::Path::new(trimmed);
    if p.is_absolute() {
        trimmed.to_string()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(p).display().to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn build_mcp_args(
    output_dir: &str,
    allow_install: bool,
    allow_write_anywhere: bool,
) -> Vec<String> {
    let mut args = vec!["mcp".to_string()];
    let abs_out = absolutize_output_dir(output_dir);
    if !abs_out.is_empty() {
        args.push("--output-dir".to_string());
        args.push(abs_out);
    }
    if allow_install {
        args.push("--allow-install".to_string());
    }
    if allow_write_anywhere {
        args.push("--allow-write-anywhere".to_string());
    }
    args
}

pub fn build_snippet(
    client: AiClient,
    command: &str,
    output_dir: &str,
    allow_install: bool,
    allow_write_anywhere: bool,
) -> String {
    let args = build_mcp_args(output_dir, allow_install, allow_write_anywhere);
    match client {
        AiClient::ClaudeCode => {
            let mut parts = Vec::with_capacity(4 + args.len());
            parts.push("claude".to_string());
            parts.push("mcp".to_string());
            parts.push("add".to_string());
            parts.push("unrealizer".to_string());
            parts.push("--".to_string());
            parts.push(shell_quote(command));
            for a in args {
                parts.push(shell_quote(&a));
            }
            parts.join(" ")
        }
        // Jan's "Add server by JSON" box takes the entry without a wrapper.
        AiClient::Jan => {
            let val = json!({ "unrealizer": { "command": command, "args": args, "env": {} } });
            serde_json::to_string_pretty(&val).unwrap_or_default()
        }
        _ => {
            let (key, entry) = config_entry(client, command, &args);
            let mut val = json!({ key: { "unrealizer": entry } });
            if client == AiClient::OpenCode {
                val["$schema"] = json!("https://opencode.ai/config.json");
            }
            serde_json::to_string_pretty(&val).unwrap_or_default()
        }
    }
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':'))
    {
        return s.to_string();
    }
    if cfg!(windows) {
        format!("\"{}\"", s.replace('"', "\\\""))
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

pub struct AiSetupState {
    pub open: bool,
    pub client: AiClient,
    pub output_dir: String,
    pub allow_install: bool,
    pub allow_write_anywhere: bool,
    pub copied_at: Option<Instant>,
}

impl Default for AiSetupState {
    fn default() -> Self {
        Self {
            open: false,
            client: AiClient::ClaudeDesktop,
            output_dir: prefs::user_output_dir("mcp").display().to_string(),
            allow_install: false,
            allow_write_anywhere: false,
            copied_at: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_valid_json_for_all_json_clients() {
        for client in [
            AiClient::ClaudeDesktop,
            AiClient::Antigravity,
            AiClient::Cursor,
            AiClient::VsCode,
            AiClient::Qoder,
        ] {
            let text = build_snippet(client, "unrealizer", "/tmp/mcp out", true, false);
            let parsed: Value = serde_json::from_str(&text).expect("valid JSON");
            if client == AiClient::VsCode {
                assert_eq!(parsed["servers"]["unrealizer"]["type"], "stdio");
                assert_eq!(parsed["servers"]["unrealizer"]["command"], "unrealizer");
                let args = parsed["servers"]["unrealizer"]["args"].as_array().unwrap();
                assert!(args.iter().any(|v| v == "--allow-install"));
            } else {
                assert_eq!(parsed["mcpServers"]["unrealizer"]["command"], "unrealizer");
                let args = parsed["mcpServers"]["unrealizer"]["args"]
                    .as_array()
                    .unwrap();
                assert!(args.iter().any(|v| v == "--allow-install"));
            }
        }
    }

    #[test]
    fn opencode_and_jan_use_their_own_shapes() {
        let text = build_snippet(AiClient::OpenCode, "unrealizer", "/tmp/out", false, false);
        let v: Value = serde_json::from_str(&text).unwrap();
        let e = &v["mcp"]["unrealizer"];
        assert_eq!(e["type"], "local");
        assert_eq!(e["enabled"], true);
        assert_eq!(e["command"][0], "unrealizer");
        assert_eq!(e["command"][1], "mcp");

        // Jan's Add dialog wants {"name": {...}}, with no mcpServers wrapper.
        let text = build_snippet(AiClient::Jan, "unrealizer", "/tmp/out", false, false);
        let v: Value = serde_json::from_str(&text).unwrap();
        assert!(v.get("mcpServers").is_none());
        assert_eq!(v["unrealizer"]["command"], "unrealizer");
        assert!(v["unrealizer"]["env"].is_object());
        // ...while its mcp_config.json file needs "active" to connect.
        let (key, entry) = config_entry(AiClient::Jan, "unrealizer", &["mcp".into()]);
        assert_eq!(key, "mcpServers");
        assert_eq!(entry["active"], true);
        assert!(AiClient::Jan.config_path().is_none());
    }

    #[test]
    fn generates_claude_code_cli_command() {
        let out_dir = std::env::temp_dir().join("my out");
        let out_str = out_dir.display().to_string();
        let cmd = build_snippet(AiClient::ClaudeCode, "unrealizer", &out_str, false, true);
        assert!(cmd.starts_with("claude mcp add unrealizer -- unrealizer mcp "));
        assert!(cmd.contains(&out_str));
        assert!(cmd.contains("--allow-write-anywhere"));
    }
}
