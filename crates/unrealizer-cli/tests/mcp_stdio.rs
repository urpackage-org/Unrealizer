// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

#[test]
fn mcp_stdio_round_trip_and_build_map() {
    let tmp = std::env::temp_dir().join(format!("unrealizer-mcp-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();

    let exe = env!("CARGO_BIN_EXE_unrealizer");
    let mut child = Command::new(exe)
        .args(["mcp", "--output-dir"])
        .arg(&tmp)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn unrealizer mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());

    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "clientInfo": { "name": "test-client", "version": "1.0" },
                "capabilities": {}
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_support",
                "arguments": { "game": "ut2004" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_build_map",
                "arguments": {
                    "starter": "DM-McpTest",
                    "game": "ut2004",
                    "output": "arena"
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_export_mesh",
                "arguments": { "package": "mesh.uasset", "output": "../escape.gltf" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_convert",
                "arguments": { "source": "mesh.ukx", "to": "fbx", "output": "../escape" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_port_ut2004",
                "arguments": {
                    "source": "Char.uasset",
                    "from": "ue5",
                    "precision": true,
                    "retarget_mode": "rebind",
                    "export_glb": "../escape.glb"
                }
            }
        }),
    ];

    for req in &requests {
        writeln!(stdin, "{req}").unwrap();
    }
    stdin.flush().unwrap();
    drop(stdin);

    let frames: Vec<Value> = stdout
        .lines()
        .map(|l| {
            let line = l.unwrap();
            serde_json::from_str::<Value>(&line)
                .unwrap_or_else(|e| panic!("non-JSON line on stdout `{line}`: {e}"))
        })
        .collect();

    let status = child.wait().unwrap();
    assert!(status.success(), "unrealizer mcp exited with {status}");
    assert_eq!(frames.len(), 7, "expected 7 JSON-RPC replies");

    assert_eq!(frames[0]["result"]["protocolVersion"], "2024-11-05");
    let tools = frames[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 35);
    let schema = |name: &str| &tools.iter().find(|t| t["name"] == name).unwrap()["inputSchema"];
    let mesh = schema("unrealizer_export_mesh");
    assert_eq!(mesh["required"], json!(["package", "output"]));
    for prop in [
        "package", "output", "asset", "ue", "usmap", "aes_key", "game",
    ] {
        assert_eq!(mesh["properties"][prop]["type"], "string");
    }
    assert!(schema("unrealizer_convert")["properties"]["to"]["enum"]
        .as_array()
        .unwrap()
        .contains(&json!("fbx")));
    for prop in ["ue", "usmap", "aes_key"] {
        assert_eq!(
            schema("unrealizer_viewer_open")["properties"][prop]["type"],
            "string"
        );
    }
    assert!(tools
        .iter()
        .any(|t| t["name"] == "unrealizer_verify_ut2004"));
    let port_ut = schema("unrealizer_port_ut2004");
    assert_eq!(port_ut["properties"]["precision"]["type"], "boolean");
    assert_eq!(port_ut["properties"]["retarget_mode"]["type"], "string");
    assert_eq!(port_ut["properties"]["export_glb"]["type"], "string");
    let from_enum = port_ut["properties"]["from"]["enum"].as_array().unwrap();
    assert!(from_enum.contains(&json!("ue4")));
    assert!(from_enum.contains(&json!("ue5")));

    assert_eq!(frames[2]["result"]["isError"], false);
    assert!(frames[2]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("ut2004"));

    assert_eq!(frames[3]["result"]["isError"], false);
    let map_text = frames[3]["result"]["content"][0]["text"].as_str().unwrap();
    let map_json: Value = serde_json::from_str(map_text).unwrap();
    assert_eq!(map_json["map"], "DM-McpTest");
    assert!(tmp.join("arena").join("DM-McpTest.t3d").is_file());
    assert!(tmp
        .join("arena")
        .join("gltf")
        .join("DM-McpTest.gltf")
        .is_file());

    for frame in &frames[4..] {
        assert_eq!(frame["result"]["isError"], true);
        assert!(frame["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cannot contain `..`"));
    }

    // Explicit check on request 7 (`unrealizer_port_ut2004` with escaping `export_glb`).
    assert_eq!(frames[6]["id"], 7);
    assert_eq!(frames[6]["result"]["isError"], true);
    let port_err_text = frames[6]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        port_err_text.contains("cannot contain `..`"),
        "expected path-traversal error on unrealizer_port_ut2004, got: {port_err_text}"
    );

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_stdio_talks_to_live_viewer_bridge() {
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let tmp = std::env::temp_dir().join(format!("unrealizer-mcp-viewer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let bridge_file = tmp.join("viewer-bridge.json");
    let token = "deadbeef".repeat(8);
    let tiny_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let started_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let info_json = json!({
        "version": 1,
        "pid": std::process::id(),
        "addr": addr.to_string(),
        "token": token,
        "started_unix": started_unix,
    });
    std::fs::write(&bridge_file, serde_json::to_vec(&info_json).unwrap()).unwrap();

    let expected_token = token.clone();
    let server_thread = std::thread::spawn(move || {
        // Expect 10 connections:
        // 1) ping from status, 2) status, 3) ping from screenshot, 4) screenshot,
        // 5) ping from resources/read, 6) status from resources/read,
        // 7) ping from export, 8) export_gltf, 9) ping from open, 10) open.
        for _ in 0..10 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["token"], expected_token);
            let op = req["command"]["op"].as_str().unwrap();
            let resp = match op {
                "ping" => json!({ "ok": true, "data": { "pong": true } }),
                "status" => json!({
                    "ok": true,
                    "data": {
                        "running": true,
                        "pid": 4242,
                        "scene": { "name": "TestMesh" }
                    }
                }),
                "screenshot" => json!({
                    "ok": true,
                    "data": {
                        "width": 1,
                        "height": 1,
                        "png_base64": tiny_png_b64,
                        "mesh": "TestMesh",
                        "camera": {
                            "target": [0.0, 0.0, 50.0],
                            "yaw_deg": 135.0,
                            "pitch_deg": 15.0,
                            "distance": 300.0,
                            "fov_deg": 60.0
                        }
                    }
                }),
                "export_gltf" => {
                    let out_dir = req["command"]["output_dir"].as_str().unwrap();
                    assert!(out_dir.contains("exported"));
                    json!({
                        "ok": true,
                        "data": {
                            "dir": out_dir,
                            "gltf": format!("{out_dir}/TestMesh.gltf"),
                            "textures": 1
                        }
                    })
                }
                "open" => {
                    let cmd = &req["command"];
                    let cwd = std::env::current_dir().unwrap();
                    assert_eq!(cmd["path"], json!(cwd.join("game.pak")));
                    assert_eq!(cmd["archive_entry"], "Content/Mesh.uasset");
                    assert_eq!(cmd["ue"], "5.1");
                    assert_eq!(cmd["usmap"], json!(cwd.join("game.usmap")));
                    assert_eq!(cmd["aes_key"], "test-key");
                    json!({ "ok": true, "data": { "running": true } })
                }
                other => panic!("unexpected mock bridge command `{other}`"),
            };
            writeln!(stream, "{resp}").unwrap();
            stream.flush().unwrap();
        }
        // Drain extra bytes if any
        drop(listener);
    });

    let exe = env!("CARGO_BIN_EXE_unrealizer");
    let mut child = Command::new(exe)
        .args(["mcp", "--output-dir"])
        .arg(&tmp)
        .env("UNREALIZER_VIEWER_BRIDGE_FILE", &bridge_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn unrealizer mcp");

    let mut stdin = child.stdin.take().unwrap();
    let stdout = BufReader::new(child.stdout.take().unwrap());

    let requests = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "unrealizer_viewer_status", "arguments": {} }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_screenshot",
                "arguments": { "output": "shots/live.png" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_screenshot",
                "arguments": { "output": "../escape.png" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_screenshot",
                "arguments": { "output": "shots/not_png.json" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_screenshot",
                "arguments": { "output": "shots/live.png" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_view",
                "arguments": { "show_grid": "true" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "resources/read",
            "params": { "uri": "unrealizer://viewer/state" }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_export",
                "arguments": { "output": "exported", "name": "TestMesh" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_export",
                "arguments": { "output": "../escape" }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": {
                "name": "unrealizer_viewer_open",
                "arguments": {
                    "path": "game.pak",
                    "archive_entry": "Content/Mesh.uasset",
                    "launch": false,
                    "ue": "5.1",
                    "usmap": "game.usmap",
                    "aes_key": "test-key"
                }
            }
        }),
    ];

    for req in &requests {
        writeln!(stdin, "{req}").unwrap();
    }
    stdin.flush().unwrap();
    drop(stdin);

    let frames: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str::<Value>(&l.unwrap()).unwrap())
        .collect();

    let status = child.wait().unwrap();
    assert!(status.success(), "unrealizer mcp exited with {status}");
    server_thread.join().unwrap();

    assert_eq!(frames.len(), 11);
    assert_eq!(frames[1]["result"]["isError"], false);
    assert!(frames[1]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("TestMesh"));

    // Screenshot tool returns text metadata + inline image/png AND writes sandboxed file.
    assert_eq!(frames[2]["result"]["isError"], false);
    assert_eq!(frames[2]["result"]["content"][1]["type"], "image");
    assert_eq!(frames[2]["result"]["content"][1]["mimeType"], "image/png");
    let saved = tmp.join("shots").join("live.png");
    assert!(saved.is_file());
    let mut hdr = [0u8; 4];
    std::fs::File::open(&saved)
        .unwrap()
        .read_exact(&mut hdr)
        .unwrap();
    assert_eq!(&hdr, b"\x89PNG");

    // Path traversal, non-.png path, and overwrite-without-flag are all blocked before touching bridge.
    assert_eq!(frames[3]["result"]["isError"], true);
    assert_eq!(frames[4]["result"]["isError"], true);
    assert_eq!(frames[5]["result"]["isError"], true);

    // Wrong JSON type returns JSON-RPC InvalidParams (-32602).
    assert_eq!(frames[6]["error"]["code"], -32602);

    // Resource read returns live viewer snapshot.
    assert!(frames[7]["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("TestMesh"));

    // Viewer export routes cleanly through bridge and blocks traversal.
    assert_eq!(frames[8]["result"]["isError"], false);
    assert!(frames[8]["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("TestMesh.gltf"));
    assert_eq!(frames[9]["result"]["isError"], true);
    assert_eq!(frames[10]["result"]["isError"], false);

    let _ = std::fs::remove_dir_all(&tmp);
}
