// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Built-in MCP (Model Context Protocol) stdio server (`unrealizer mcp`).

use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Duration;

use clap::{Args, Subcommand};
use serde_json::{json, Value};

pub mod prompts;
pub mod resources;
pub mod runner;
pub mod setup;
pub mod tools;
pub mod viewer_tools;

const LATEST_PROTOCOL_VERSION: &str = "2025-03-26";
const FALLBACK_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Args, Debug, Clone)]
pub struct McpArgs {
    #[arg(from_global)]
    ue_version: Option<String>,
    #[arg(from_global)]
    game: Option<PathBuf>,
    #[arg(from_global)]
    usmap: Option<PathBuf>,
    #[arg(from_global)]
    aes_key: Option<String>,

    #[command(subcommand)]
    pub action: Option<McpAction>,

    /// Directory where MCP tools write exported files, renders, and builds
    /// (defaults to `UNREALIZER_MCP_OUTPUT_DIR` or `<temp_dir>/unrealizer-mcp`).
    #[arg(long, value_name = "DIR")]
    pub output_dir: Option<PathBuf>,

    /// Allow MCP tools to write outputs outside `--output-dir`.
    #[arg(long)]
    pub allow_write_anywhere: bool,

    /// Allow `unrealizer_mix` to install or compile into game / UE5 folders.
    #[arg(long)]
    pub allow_install: bool,

    /// Maximum seconds to wait for any single tool call before killing it.
    #[arg(long, default_value_t = 120, value_name = "SECS")]
    pub timeout: u64,
}

#[derive(Subcommand, Debug, Clone)]
pub enum McpAction {
    /// Print or safely install MCP configuration for Claude Desktop, Claude Code, Cursor, VS Code, Antigravity, opencode, Qoder or Jan
    Setup(setup::McpSetupArgs),
}

#[derive(Debug, Clone)]
pub struct McpConfig {
    ue: runner::UeGlobalOpts,
    pub output_dir: PathBuf,
    pub allow_write_anywhere: bool,
    pub allow_install: bool,
    pub timeout: Duration,
}

impl From<&McpArgs> for McpConfig {
    fn from(args: &McpArgs) -> Self {
        let output_dir = args
            .output_dir
            .clone()
            .or_else(|| {
                std::env::var_os("UNREALIZER_MCP_OUTPUT_DIR")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| std::env::temp_dir().join("unrealizer-mcp"));
        Self {
            output_dir: std::path::absolute(&output_dir).unwrap_or(output_dir),
            ue: runner::UeGlobalOpts {
                ue: args.ue_version.clone(),
                game: args.game.as_ref().map(|p| p.display().to_string()),
                usmap: args.usmap.as_ref().map(|p| p.display().to_string()),
                aes_key: args.aes_key.clone(),
            },
            allow_write_anywhere: args.allow_write_anywhere,
            allow_install: args.allow_install,
            timeout: Duration::from_secs(args.timeout.clamp(1, 86_400)),
        }
    }
}

pub fn run(args: &McpArgs, json_mode: bool) -> anyhow::Result<()> {
    if let Some(McpAction::Setup(setup_args)) = &args.action {
        return setup::run(setup_args, json_mode);
    }
    let cfg = McpConfig::from(args);
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve(stdin.lock(), stdout.lock(), &cfg)
}

/// Serve newline-delimited JSON-RPC 2.0 MCP messages until EOF.
pub fn serve<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    cfg: &McpConfig,
) -> anyhow::Result<()> {
    let mut raw_buf = Vec::new();
    loop {
        raw_buf.clear();
        let n = reader.read_until(b'\n', &mut raw_buf)?;
        if n == 0 {
            break;
        }
        let line = match std::str::from_utf8(&raw_buf) {
            Ok(s) => s.trim(),
            Err(e) => {
                let err = json_rpc_error(
                    Value::Null,
                    -32700,
                    format!("Parse error: invalid UTF-8 ({e})"),
                );
                write_frame(&mut writer, &err)?;
                continue;
            }
        };
        if line.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => {
                let err = json_rpc_error(Value::Null, -32700, format!("Parse error: {e}"));
                write_frame(&mut writer, &err)?;
                continue;
            }
        };
        match msg {
            Value::Array(items) => {
                if items.is_empty() {
                    let err = json_rpc_error(Value::Null, -32600, "Invalid Request: empty batch");
                    write_frame(&mut writer, &err)?;
                    continue;
                }
                let mut replies = Vec::new();
                for item in items {
                    if let Some(reply) = handle_message(item, cfg) {
                        replies.push(reply);
                    }
                }
                if !replies.is_empty() {
                    write_frame(&mut writer, &Value::Array(replies))?;
                }
            }
            other => {
                if let Some(reply) = handle_message(other, cfg) {
                    write_frame(&mut writer, &reply)?;
                }
            }
        }
    }
    Ok(())
}

fn write_frame<W: Write>(writer: &mut W, value: &Value) -> anyhow::Result<()> {
    serde_json::to_writer(&mut *writer, value)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

fn json_rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn json_rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into(),
        },
    })
}

pub(crate) fn handle_message(msg: Value, cfg: &McpConfig) -> Option<Value> {
    let Some(obj) = msg.as_object() else {
        return Some(json_rpc_error(
            Value::Null,
            -32600,
            "Invalid Request: expected JSON object",
        ));
    };

    let has_id = obj.contains_key("id");
    let id = obj.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return has_id.then(|| json_rpc_error(id, -32600, "Invalid Request: missing method"));
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    // JSON-RPC notifications omit `id` and must never receive a response.
    if !has_id {
        match method {
            "notifications/initialized"
            | "notifications/cancelled"
            | "notifications/roots/list_changed" => {}
            _ => tracing::debug!("ignoring notification `{method}`"),
        }
        return None;
    }

    let resp = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(LATEST_PROTOCOL_VERSION);
            let negotiated = if requested == FALLBACK_PROTOCOL_VERSION {
                FALLBACK_PROTOCOL_VERSION
            } else {
                LATEST_PROTOCOL_VERSION
            };
            json_rpc_ok(
                id,
                json!({
                    "protocolVersion": negotiated,
                    "capabilities": {
                        "tools": { "listChanged": false },
                        "resources": { "subscribe": false, "listChanged": false },
                        "prompts": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "unrealizer",
                        "version": env!("CARGO_PKG_VERSION")
                    },
                    "instructions": format!(
                        "Unrealizer MCP server for inspecting, converting, mixing, map-building, 3D-printing, rendering, and driving the live 3D viewer for Unreal Engine 1-5 assets. \
                        Start with `unrealizer_games` or `unrealizer_scan` on a package/install. \
                        Read `unrealizer://recipes/schema` or `unrealizer://map-builder/schema` before writing mixer recipes or map projects. \
                        Use `unrealizer_render` for offline showcase PNGs, or drive a live window with `unrealizer_viewer_open`, `unrealizer_viewer_set_material`, `unrealizer_viewer_camera`, `unrealizer_viewer_animation`, `unrealizer_viewer_screenshot`, and `unrealizer_viewer_export`. Make videos with `unrealizer_movie_import_matinee` (a map's cutscenes), check a moment with `unrealizer_movie_frame`, then film it with `unrealizer_movie_render`. \
                        Outputs default to `{}` unless `--allow-write-anywhere` is enabled.",
                        cfg.output_dir.display()
                    )
                }),
            )
        }
        "ping" => json_rpc_ok(id, json!({})),
        "tools/list" => json_rpc_ok(id, json!({ "tools": tools::list_tools() })),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(json_rpc_error(
                    id,
                    -32602,
                    "Invalid params: missing tool `name`",
                ));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !args.is_object() {
                return Some(json_rpc_error(
                    id,
                    -32602,
                    "Invalid params: `arguments` must be an object",
                ));
            }
            match tools::call_tool(name, args, cfg) {
                Ok(res) => json_rpc_ok(id, res),
                Err(tools::ToolDispatchError::UnknownTool(n)) => {
                    json_rpc_error(id, -32602, format!("Unknown tool `{n}`"))
                }
                Err(tools::ToolDispatchError::InvalidParams(msg)) => {
                    json_rpc_error(id, -32602, msg)
                }
            }
        }
        "resources/list" => json_rpc_ok(id, json!({ "resources": resources::list_resources() })),
        "resources/templates/list" => json_rpc_ok(id, json!({ "resourceTemplates": [] })),
        "resources/read" => {
            let Some(uri) = params.get("uri").and_then(Value::as_str) else {
                return Some(json_rpc_error(id, -32602, "Invalid params: missing `uri`"));
            };
            match resources::read_resource(uri) {
                Ok(contents) => json_rpc_ok(id, json!({ "contents": contents })),
                Err(msg) => json_rpc_error(id, -32602, msg),
            }
        }
        "prompts/list" => json_rpc_ok(id, json!({ "prompts": prompts::list_prompts() })),
        "prompts/get" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(json_rpc_error(
                    id,
                    -32602,
                    "Invalid params: missing prompt `name`",
                ));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            match prompts::get_prompt(name, &args) {
                Ok(prompt) => json_rpc_ok(id, prompt),
                Err(msg) => json_rpc_error(id, -32602, msg),
            }
        }
        other => json_rpc_error(id, -32601, format!("Method not found: `{other}`")),
    };
    Some(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn test_cfg(dir: PathBuf) -> McpConfig {
        McpConfig {
            ue: Default::default(),
            output_dir: dir,
            allow_write_anywhere: false,
            allow_install: false,
            timeout: Duration::from_secs(30),
        }
    }

    #[test]
    fn startup_options_reach_children_and_allow_overrides() {
        use clap::Parser;
        let cli = crate::Cli::try_parse_from([
            "unrealizer",
            "--game",
            "Game",
            "--ue",
            "5.1",
            "mcp",
            "--usmap",
            "base.usmap",
        ])
        .unwrap();
        let Some(crate::Command::Mcp(args)) = cli.command else {
            panic!()
        };
        let cfg = McpConfig::from(&args);
        let flags = |args| {
            let mut cmd = Vec::new();
            cfg.ue.with_overrides(&args).push_cli_args(&mut cmd);
            cmd
        };
        assert_eq!(
            flags(json!({})),
            ["--ue=5.1", "--game=Game", "--usmap=base.usmap"]
        );
        assert_eq!(
            flags(json!({"game":"Other", "ue":"4.27"})),
            ["--ue=4.27", "--game=Other", "--usmap=base.usmap"]
        );
    }

    #[test]
    fn relative_viewer_output_uses_server_directory() {
        use clap::Parser;
        let cli =
            crate::Cli::try_parse_from(["unrealizer", "mcp", "--output-dir", "./mcp-out"]).unwrap();
        let Some(crate::Command::Mcp(args)) = cli.command else {
            panic!()
        };
        assert_eq!(
            McpConfig::from(&args).output_dir,
            std::env::current_dir().unwrap().join("mcp-out")
        );
    }

    #[test]
    fn configured_parent_is_allowed_but_requested_parent_is_blocked() {
        let dir = std::env::temp_dir().join(format!("mcp-parent-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("work")).unwrap();
        let cfg = test_cfg(dir.join("work/../results"));
        assert_eq!(
            runner::resolve_output_path(&cfg, None, "maps/DM-Test").unwrap(),
            cfg.output_dir.join("maps/DM-Test")
        );
        assert!(runner::resolve_output_path(&cfg, Some("../outside"), "").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn json_rpc_handshake_notifications_and_listing() {
        let dir = std::env::temp_dir().join(format!("unrealizer-mcp-unit-{}", std::process::id()));
        let cfg = test_cfg(dir.clone());
        let input = concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":4,"method":"resources/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":5,"method":"resources/read","params":{"uri":"unrealizer://recipes/schema"}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":6,"method":"prompts/list"}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":7,"method":"prompts/get","params":{"name":"kitbash-character","arguments":{"concept":"Merc"}}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":8,"method":"unknown/method"}"#,
            "\n"
        );
        let mut out = Vec::new();
        serve(Cursor::new(input.as_bytes()), &mut out, &cfg).unwrap();
        let text = String::from_utf8(out).unwrap();
        let frames: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        // Notification must emit no frame (9 input lines -> 8 output frames).
        assert_eq!(frames.len(), 8);
        assert_eq!(frames[0]["id"], 1);
        assert_eq!(frames[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(frames[0]["result"]["serverInfo"]["name"], "unrealizer");
        assert_eq!(frames[1]["id"], 2);
        assert_eq!(frames[2]["result"]["tools"].as_array().unwrap().len(), 35);
        assert_eq!(
            frames[3]["result"]["resources"].as_array().unwrap().len(),
            5
        );
        assert!(frames[4]["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("NightMerc"));
        assert_eq!(frames[5]["result"]["prompts"].as_array().unwrap().len(), 5);
        assert!(frames[6]["result"]["messages"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("Merc"));
        assert_eq!(frames[7]["error"]["code"], -32601);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_path_sandbox_blocks_traversal_and_install_requires_flag() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-mcp-sandbox-{}", std::process::id()));
        let cfg = test_cfg(dir.clone());

        let inside = runner::resolve_output_path(&cfg, Some("maps/DM-Box"), "fallback").unwrap();
        assert!(inside.ends_with(std::path::Path::new("maps").join("DM-Box")));

        assert!(runner::resolve_output_path(&cfg, Some("../escape"), "fallback").is_err());
        let external = std::env::temp_dir().join("outside-unrealizer-mcp");
        let external_s = external.to_string_lossy().into_owned();
        assert!(runner::resolve_output_path(&cfg, Some(&external_s), "fallback").is_err());

        let install_res = tools::call_tool(
            "unrealizer_mix",
            json!({
                "recipe_json": { "name": "X" },
                "install": "/some/game",
                "compile": true
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(install_res["isError"], true);

        let print_flag_res = tools::call_tool(
            "unrealizer_print",
            json!({
                "input": "dummy.gltf",
                "skins": ["ok.utx", "--report=/tmp/pwn.json"]
            }),
            &cfg,
        )
        .unwrap();
        assert_eq!(print_flag_res["isError"], true);

        let bad_map_starter = tools::call_tool(
            "unrealizer_build_map",
            json!({ "starter": "../../escape" }),
            &cfg,
        )
        .unwrap();
        assert_eq!(bad_map_starter["isError"], true);

        let bad_map_project = tools::call_tool(
            "unrealizer_build_map",
            json!({ "project_json": { "name": "../../escape", "items": [] } }),
            &cfg,
        )
        .unwrap();
        assert_eq!(bad_map_project["isError"], true);

        #[cfg(unix)]
        {
            let link = dir.join("dangling-out");
            let outside_target = std::env::temp_dir().join("unrealizer-mcp-nonexistent-outside");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&outside_target, &link).unwrap();
            assert!(runner::resolve_output_path(&cfg, Some("dangling-out"), "fallback").is_err());
            assert!(
                runner::resolve_output_path(&cfg, Some("dangling-out/sub/file"), "fallback")
                    .is_err()
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn serve_handles_invalid_utf8_and_json_rpc_batches() {
        let dir = std::env::temp_dir().join(format!("unrealizer-mcp-batch-{}", std::process::id()));
        let cfg = test_cfg(dir.clone());
        let mut input = Vec::new();
        input.extend_from_slice(b"\xff\xfe\n");
        input.extend_from_slice(
            br#"[{"jsonrpc":"2.0","id":10,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"}]"#,
        );
        input.push(b'\n');

        let mut out = Vec::new();
        serve(Cursor::new(input), &mut out, &cfg).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["error"]["code"], -32700);
        let batch_reply = lines[1].as_array().unwrap();
        assert_eq!(batch_reply.len(), 1);
        assert_eq!(batch_reply[0]["id"], 10);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
