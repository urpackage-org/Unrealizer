// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! MCP tools bridging to a live `unrealizer-viewer` window.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};
use unrealizer_viewer::bridge::{self, BridgeCommand, BridgeInfo};

use super::runner::{next_seq, resolve_output_path};
use super::tools::{
    err_text, fresh_dir, ok_text, req_str, ro_annotations, tool_def, write_annotations,
    ToolDispatchError,
};
use super::McpConfig;

const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;
const VIEWER_LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);

static LAUNCHED_VIEWER: Mutex<Option<Child>> = Mutex::new(None);

pub fn list_viewer_tools() -> Vec<Value> {
    vec![
        tool_def(
            "unrealizer_viewer_status",
            "Inspect the running `unrealizer-viewer` window (loaded mesh, material slots, animations, camera pose, render settings, and recent logs). Returns `{ \"running\": false }` cleanly when no viewer is open.",
            json!({}),
            &[],
            ro_annotations(),
        ),
        tool_def(
            "unrealizer_viewer_open",
            "Load any Unreal package, export object, archive entry, .recipe.json mix, .gltf/.glb, .3d, .gem, texture, audio, or script into a live `unrealizer-viewer` window (auto-launching the viewer if closed).",
            json!({
                "path": { "type": "string", "description": "Path to file, package, .recipe.json, or .pak/.utoc archive." },
                "object": { "type": "string", "description": "Optional export object name inside the package." },
                "class": { "type": "string", "description": "Optional export class filter (e.g. 'SkeletalMesh', 'StaticMesh', 'Texture2D')." },
                "archive_entry": { "type": "string", "description": "Optional virtual asset path inside a .pak/.utoc container." },
                "ue": { "type": "string", "description": "Engine version override for this open (e.g. 'ut4', '4.27', '5.1')." },
                "usmap": { "type": "string", "description": "Path to .usmap mappings for unversioned UE4/UE5 packages." },
                "aes_key": { "type": "string", "description": "AES-256 hex or base64 key for an encrypted .pak/.utoc archive." },
                "launch": { "type": "boolean", "description": "Auto-launch `unrealizer-viewer` if not already running (default true)." }
            }),
            &["path"],
            write_annotations(true),
        ),
        tool_def(
            "unrealizer_viewer_camera",
            "Orbit, frame, reset, or position the camera in the live `unrealizer-viewer` viewport.",
            json!({
                "action": { "type": "string", "enum": ["frame", "reset"], "description": "Optional camera action (`frame` fits loaded bounds; `reset` restores default camera and frames)." },
                "preset": { "type": "string", "enum": ["three_quarter", "front", "back", "left", "right", "top"], "description": "Optional named viewpoint preset (frames the scene first)." },
                "yaw_deg": { "type": "number", "description": "Absolute camera yaw around Z in degrees." },
                "pitch_deg": { "type": "number", "description": "Absolute camera pitch in degrees (-88.8 to 88.8)." },
                "distance": { "type": "number", "minimum": 1, "description": "Camera orbit distance from target." },
                "fov_deg": { "type": "number", "minimum": 10, "maximum": 120, "description": "Vertical field of view in degrees." },
                "target": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3, "description": "Camera look-at target `[x, y, z]` in Unreal units." },
                "orbit_deg": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2, "description": "Relative yaw/pitch delta `[dyaw_deg, dpitch_deg]`." }
            }),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_viewer_view",
            "Change live `unrealizer-viewer` display options (shading mode, backdrop, lighting rig, exposure, grid, bones, right-hand tool tab, or clear viewport).",
            json!({
                "shading": { "type": "string", "enum": ["lit", "clay", "unlit", "wireframe", "lit_wireframe", "normals"], "description": "Viewport shading mode." },
                "backdrop": { "type": "string", "enum": ["studio_grey", "light_studio", "warm_studio", "slate_blue", "charcoal", "midnight"], "description": "Viewport backdrop preset." },
                "lighting": { "type": "string", "enum": ["studio_bright", "soft_even", "dramatic_rim", "classic_editor"], "description": "Viewport lighting rig." },
                "exposure": { "type": "number", "minimum": 0.5, "maximum": 2.5, "description": "Viewport brightness multiplier (0.5 to 2.5)." },
                "show_grid": { "type": "boolean", "description": "Show or hide the floor grid." },
                "show_bones": { "type": "boolean", "description": "Show or hide skeleton bone lines." },
                "tab": { "type": "string", "enum": ["details", "character_builder", "map_builder", "photo_mode", "weapon_builder"], "description": "Switch the right-side tool panel." },
                "clear": { "type": "boolean", "description": "Clear the active scene in the viewport." }
            }),
            &[],
            write_annotations(true),
        ),
        tool_def(
            "unrealizer_viewer_set_material",
            "Swap a texture, shader, or material on one slot of the loaded model in the live `unrealizer-viewer`, tune PBR/blend properties, or reset the slot to its original material.",
            json!({
                "slot": { "type": "integer", "minimum": 0, "description": "Zero-based material slot index." },
                "path": { "type": "string", "description": "Optional package (.utx/.upk/.uasset), .pak/.utoc, or image file (.png/.tga/.jpg) to load onto the slot." },
                "object": { "type": "string", "description": "Optional texture/material export name inside `path`." },
                "class": { "type": "string", "description": "Optional export class filter when picking `object`." },
                "archive_entry": { "type": "string", "description": "Optional virtual asset path inside a .pak/.utoc archive." },
                "reset": { "type": "boolean", "description": "Restore the slot's original loaded material." },
                "base_color": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "Linear RGBA tint `[r, g, b, a]`." },
                "blend_mode": { "type": "string", "enum": ["opaque", "masked", "translucent", "additive", "modulate"], "description": "Material blend mode." },
                "alpha_cutoff": { "type": "number", "minimum": 0, "maximum": 1, "description": "Alpha test cutoff for masked materials." },
                "unlit": { "type": "boolean", "description": "Render slot unlit / self-illuminated." },
                "roughness": { "type": "number", "minimum": 0, "maximum": 1, "description": "PBR surface roughness." },
                "metallic": { "type": "number", "minimum": 0, "maximum": 1, "description": "PBR surface metallic factor." },
                "emissive": { "type": "array", "items": { "type": "number" }, "minItems": 3, "maxItems": 3, "description": "Linear emissive color `[r, g, b]`." }
            }),
            &["slot"],
            write_annotations(true),
        ),
        tool_def(
            "unrealizer_viewer_animation",
            "Play, pause, stop, or scrub skeletal animations on the loaded model in the live `unrealizer-viewer`.",
            json!({
                "animation": { "type": "string", "description": "Animation sequence name (case-insensitive)." },
                "index": { "type": "integer", "minimum": 0, "description": "Zero-based animation index." },
                "stop": { "type": "boolean", "description": "Stop playback and return to bind pose." },
                "time": { "type": "number", "minimum": 0, "description": "Seek to playback time in seconds (pauses by default unless `playing` is set)." },
                "frame": { "type": "number", "minimum": 0, "description": "Seek to keyframe index (pauses by default unless `playing` is set)." },
                "playing": { "type": "boolean", "description": "Explicitly play (`true`) or pause (`false`)." },
                "speed": { "type": "number", "minimum": 0.05, "maximum": 4, "description": "Playback speed multiplier (0.05 to 4.0)." },
                "looping": { "type": "boolean", "description": "Loop animation playback." }
            }),
            &[],
            write_annotations(true),
        ),
        tool_def(
            "unrealizer_viewer_screenshot",
            "Capture the live `unrealizer-viewer` 3D viewport as a PNG and return an inline `image/png` block for visual inspection (plus optionally save inside `--output-dir`). Note: the live viewer window must be open/visible so the UI thread renders frames.",
            json!({
                "width": { "type": "integer", "minimum": 64, "maximum": 4096, "description": "Image width in pixels (default 1024; width*height capped at 4,194,304 pixels)." },
                "height": { "type": "integer", "minimum": 64, "maximum": 4096, "description": "Image height in pixels (default 768; width*height capped at 4,194,304 pixels)." },
                "transparent": { "type": "boolean", "description": "Capture with transparent background (default false)." },
                "output": { "type": "string", "description": "Optional `.png` output path inside `--output-dir`." },
                "overwrite": { "type": "boolean", "description": "Permit overwriting an existing PNG at `output` (default false)." }
            }),
            &[],
            write_annotations(false),
        ),
        tool_def(
            "unrealizer_viewer_export",
            "Export the currently loaded 3D scene from the live `unrealizer-viewer` to a glTF 2.0 folder (preserving all texture/material edits and active pose).",
            json!({
                "output": { "type": "string", "description": "Optional output folder inside `--output-dir`." },
                "name": { "type": "string", "description": "Optional base filename stem for the exported .gltf/.bin." },
                "overwrite": { "type": "boolean", "description": "Permit overwriting files inside an existing non-empty `output` folder (default false)." }
            }),
            &[],
            write_annotations(false),
        ),
    ]
}

pub fn call_viewer_tool(
    name: &str,
    args: Value,
    cfg: &McpConfig,
) -> Result<Value, ToolDispatchError> {
    match name {
        "unrealizer_viewer_status" => Ok(handle_status()),
        "unrealizer_viewer_open" => handle_open(&args, cfg),
        "unrealizer_viewer_camera" => handle_camera(&args, cfg),
        "unrealizer_viewer_view" => handle_view(&args, cfg),
        "unrealizer_viewer_set_material" => handle_set_material(&args, cfg),
        "unrealizer_viewer_animation" => handle_animation(&args, cfg),
        "unrealizer_viewer_screenshot" => handle_screenshot(&args, cfg),
        "unrealizer_viewer_export" => handle_export(&args, cfg),
        other => Err(ToolDispatchError::UnknownTool(other.to_string())),
    }
}

pub fn read_viewer_state_json() -> String {
    let state = match bridge::probe_live(None) {
        Some(info) => live_state(bridge::send_command(
            &info,
            BridgeCommand::Status,
            Duration::from_secs(5),
        )),
        None => json!({
            "running": false,
            "bridge_file": bridge::default_bridge_file().map(|p| p.display().to_string()),
            "hint": "Launch unrealizer-viewer or call unrealizer_viewer_open to start the live 3D viewer."
        }),
    };
    serde_json::to_string_pretty(&state).unwrap_or_else(|_| state.to_string())
}

fn live_state(status: anyhow::Result<bridge::BridgeResponse>) -> Value {
    let error = match status {
        Ok(resp) if resp.ok => {
            if let Some(data) = resp.data.filter(|v| !v.is_null()) {
                return data;
            }
            "viewer returned no status data".into()
        }
        Ok(resp) => resp
            .error
            .unwrap_or_else(|| "viewer rejected status request".into()),
        Err(e) => format!("{e:#}"),
    };
    json!({ "running": true, "error": error })
}

fn handle_status() -> Value {
    let Some(info) = bridge::probe_live(None) else {
        return ok_text(
            serde_json::to_string_pretty(&json!({
                "running": false,
                "bridge_file": bridge::default_bridge_file().map(|p| p.display().to_string()),
                "hint": "No live unrealizer-viewer is running. Launch it or call `unrealizer_viewer_open` with `launch: true`."
            }))
            .unwrap_or_else(|_| r#"{"running":false}"#.to_string()),
        );
    };
    send_and_format(&info, BridgeCommand::Status, Duration::from_secs(5))
}

fn viewer_path(path: &str) -> Result<String, ToolDispatchError> {
    std::path::absolute(path)
        .map(|p| p.display().to_string())
        .map_err(|e| ToolDispatchError::InvalidParams(format!("cannot resolve `{path}`: {e}")))
}

fn handle_open(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let path = viewer_path(req_str(args, "path")?)?;
    let launch = strict_opt_bool(args, "launch")?.unwrap_or(true);
    let object = strict_opt_str(args, "object")?;
    let class = strict_opt_str(args, "class")?;
    let archive_entry = strict_opt_str(args, "archive_entry")?;
    let ue = strict_opt_str(args, "ue")?;
    let usmap = strict_opt_str(args, "usmap")?
        .as_deref()
        .map(viewer_path)
        .transpose()?;
    let aes_key = strict_opt_str(args, "aes_key")?;

    let info = match ensure_live_viewer(launch) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };
    let cmd = BridgeCommand::Open {
        path,
        object,
        class,
        archive_entry,
        ue,
        usmap,
        aes_key,
    };
    Ok(send_and_format(&info, cmd, cfg.timeout))
}

fn handle_camera(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let action = strict_opt_str(args, "action")?;
    let preset = strict_opt_str(args, "preset")?;
    let yaw_deg = strict_opt_f32(args, "yaw_deg")?;
    let pitch_deg = strict_opt_f32(args, "pitch_deg")?;
    let distance = strict_opt_f32(args, "distance")?;
    let fov_deg = strict_opt_f32(args, "fov_deg")?;
    let target = opt_f32_array3(args, "target")?;
    let orbit_deg = opt_f32_array2(args, "orbit_deg")?;

    let info = match ensure_live_viewer(false) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };
    let cmd = BridgeCommand::Camera {
        action,
        preset,
        yaw_deg,
        pitch_deg,
        distance,
        fov_deg,
        target,
        orbit_deg,
    };
    Ok(send_and_format(&info, cmd, cfg.timeout))
}

fn handle_view(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let shading = strict_opt_str(args, "shading")?;
    let backdrop = strict_opt_str(args, "backdrop")?;
    let lighting = strict_opt_str(args, "lighting")?;
    let exposure = strict_opt_f32(args, "exposure")?;
    let show_grid = strict_opt_bool(args, "show_grid")?;
    let show_bones = strict_opt_bool(args, "show_bones")?;
    let tab = strict_opt_str(args, "tab")?;
    let clear = strict_opt_bool(args, "clear")?;

    let info = match ensure_live_viewer(false) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };
    let cmd = BridgeCommand::View {
        shading,
        backdrop,
        lighting,
        exposure,
        show_grid,
        show_bones,
        tab,
        clear,
    };
    Ok(send_and_format(&info, cmd, cfg.timeout))
}

fn handle_set_material(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let slot = strict_req_usize(args, "slot")?;
    let path = strict_opt_str(args, "path")?
        .as_deref()
        .map(viewer_path)
        .transpose()?;
    let object = strict_opt_str(args, "object")?;
    let class = strict_opt_str(args, "class")?;
    let archive_entry = strict_opt_str(args, "archive_entry")?;
    let reset = strict_opt_bool(args, "reset")?;
    let base_color = opt_f32_array4(args, "base_color")?;
    let blend_mode = strict_opt_str(args, "blend_mode")?;
    let alpha_cutoff = strict_opt_f32(args, "alpha_cutoff")?;
    let unlit = strict_opt_bool(args, "unlit")?;
    let roughness = strict_opt_f32(args, "roughness")?;
    let metallic = strict_opt_f32(args, "metallic")?;
    let emissive = opt_f32_array3(args, "emissive")?;

    let info = match ensure_live_viewer(false) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };
    let cmd = BridgeCommand::SetMaterial {
        slot,
        path,
        object,
        class,
        archive_entry,
        reset,
        base_color,
        blend_mode,
        alpha_cutoff,
        unlit,
        roughness,
        metallic,
        emissive,
    };
    Ok(send_and_format(&info, cmd, cfg.timeout))
}

fn handle_animation(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let animation = strict_opt_str(args, "animation")?;
    let index = strict_opt_usize(args, "index")?;
    let stop = strict_opt_bool(args, "stop")?;
    let time = strict_opt_f32(args, "time")?;
    let frame = strict_opt_f32(args, "frame")?;
    let playing = strict_opt_bool(args, "playing")?;
    let speed = strict_opt_f32(args, "speed")?;
    let looping = strict_opt_bool(args, "looping")?;

    let info = match ensure_live_viewer(false) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };
    let cmd = BridgeCommand::Animation {
        animation,
        index,
        stop,
        time,
        frame,
        playing,
        speed,
        looping,
    };
    Ok(send_and_format(&info, cmd, cfg.timeout))
}

fn handle_screenshot(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let width = strict_opt_u32(args, "width")?.map(|v| v.clamp(64, 4096));
    let height = strict_opt_u32(args, "height")?.map(|v| v.clamp(64, 4096));
    let transparent = strict_opt_bool(args, "transparent")?;
    let overwrite = strict_opt_bool(args, "overwrite")?.unwrap_or(false);

    let out_file = match strict_opt_str(args, "output")? {
        Some(raw) => {
            let fallback = format!("viewer/screenshot-{}.png", next_seq());
            let resolved = match resolve_output_path(cfg, Some(&raw), &fallback) {
                Ok(p) => p,
                Err(e) => return Ok(err_text(format!("{e:#}"))),
            };
            if resolved
                .extension()
                .and_then(|e| e.to_str())
                .is_none_or(|e| !e.eq_ignore_ascii_case("png"))
            {
                return Ok(err_text(format!(
                    "screenshot output `{}` must end with `.png`",
                    resolved.display()
                )));
            }
            if !overwrite && std::fs::symlink_metadata(&resolved).is_ok() {
                return Ok(err_text(format!(
                    "screenshot output `{}` already exists (pass `overwrite: true` to replace it)",
                    resolved.display()
                )));
            }
            Some(resolved)
        }
        None => None,
    };

    let info = match ensure_live_viewer(false) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };

    let resp = match bridge::send_command(
        &info,
        BridgeCommand::Screenshot {
            width,
            height,
            transparent,
        },
        cfg.timeout,
    ) {
        Ok(r) => r,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    if !resp.ok {
        return Ok(err_text(
            resp.error
                .unwrap_or_else(|| "live viewer screenshot failed".into()),
        ));
    }
    let Some(data) = resp.data else {
        return Ok(err_text("live viewer returned empty screenshot payload"));
    };
    let Some(b64) = data.get("png_base64").and_then(Value::as_str) else {
        return Ok(err_text(
            "live viewer screenshot payload missing png_base64",
        ));
    };
    if b64.len() > (MAX_PNG_BYTES * 4 / 3) + 16 {
        return Ok(err_text(
            "viewer screenshot base64 payload exceeded 16 MiB cap",
        ));
    }

    let mut saved_path: Option<String> = None;
    if let Some(dest) = out_file {
        let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
            Ok(b) => b,
            Err(e) => return Ok(err_text(format!("invalid screenshot base64 payload: {e}"))),
        };
        if bytes.len() > MAX_PNG_BYTES {
            return Ok(err_text(format!(
                "decoded PNG exceeded {MAX_PNG_BYTES} byte cap"
            )));
        }
        if let Some(parent) = dest.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return Ok(err_text(format!(
                    "failed creating directory for {}: {e}",
                    dest.display()
                )));
            }
        }
        if let Err(e) = save_screenshot(&dest, overwrite, &bytes) {
            return Ok(err_text(format!(
                "failed saving screenshot to {}: {e}",
                dest.display()
            )));
        }
        saved_path = Some(dest.display().to_string());
    }

    let meta = json!({
        "width": data.get("width").cloned().unwrap_or(Value::Null),
        "height": data.get("height").cloned().unwrap_or(Value::Null),
        "mesh": data.get("mesh").cloned().unwrap_or(Value::Null),
        "camera": data.get("camera").cloned().unwrap_or(Value::Null),
        "saved_path": saved_path,
    });
    let text = serde_json::to_string_pretty(&meta).unwrap_or_else(|_| meta.to_string());
    Ok(json!({
        "content": [
            { "type": "text", "text": text },
            { "type": "image", "data": b64, "mimeType": "image/png" }
        ],
        "isError": false
    }))
}

fn save_screenshot(dest: &std::path::Path, overwrite: bool, bytes: &[u8]) -> std::io::Result<()> {
    if overwrite {
        return unrealizer_core::files::write_atomic(dest, bytes);
    }
    let mut file = std::fs::File::create_new(dest)?;
    if let Err(e) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(dest);
        return Err(e);
    }
    Ok(())
}

fn handle_export(args: &Value, cfg: &McpConfig) -> Result<Value, ToolDispatchError> {
    let output = strict_opt_str(args, "output")?;
    let name = strict_opt_str(args, "name")?;
    let overwrite = strict_opt_bool(args, "overwrite")?.unwrap_or(false);
    let out_dir = match fresh_dir(cfg, output.as_deref(), next_seq(), |n| {
        format!("viewer-export-{n}")
    }) {
        Ok(p) => p,
        Err(e) => return Ok(err_text(format!("{e:#}"))),
    };
    if !overwrite && std::fs::read_dir(&out_dir).is_ok_and(|mut entries| entries.next().is_some()) {
        return Ok(err_text(format!(
            "export folder `{}` already exists and is non-empty (pass `overwrite: true` to replace files in it)",
            out_dir.display()
        )));
    }
    let info = match ensure_live_viewer(false) {
        Ok(i) => i,
        Err(e) => return Ok(err_text(e)),
    };
    let cmd = BridgeCommand::ExportGltf {
        output_dir: out_dir.display().to_string(),
        name,
    };
    Ok(send_and_format(&info, cmd, cfg.timeout))
}

fn send_and_format(info: &BridgeInfo, cmd: BridgeCommand, timeout: Duration) -> Value {
    match bridge::send_command(info, cmd, timeout) {
        Ok(resp) if resp.ok => {
            let val = resp.data.unwrap_or_else(|| json!({ "ok": true }));
            let text = serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string());
            ok_text(text)
        }
        Ok(resp) => err_text(
            resp.error
                .unwrap_or_else(|| "live viewer rejected command".into()),
        ),
        Err(e) => err_text(format!("{e:#}")),
    }
}

fn ensure_live_viewer(launch: bool) -> Result<BridgeInfo, String> {
    if let Some(info) = bridge::probe_live(None) {
        return Ok(info);
    }
    if !launch {
        return Err(
            "no live unrealizer-viewer window is running (launch unrealizer-viewer or pass launch=true to unrealizer_viewer_open)"
                .into(),
        );
    }

    let mut guard = LAUNCHED_VIEWER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Reap any previously spawned child if it exited.
    if let Some(prev) = guard.as_mut() {
        if prev.try_wait().ok().flatten().is_some() {
            *guard = None;
        }
    }
    if let Some(info) = bridge::probe_live(None) {
        return Ok(info);
    }

    let exe = find_viewer_exe().ok_or_else(|| {
        "could not locate `unrealizer-viewer` executable alongside `unrealizer` or in PATH"
            .to_string()
    })?;

    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch `{}`: {e}", exe.display()))?;

    let deadline = Instant::now() + VIEWER_LAUNCH_TIMEOUT;
    loop {
        if let Some(info) = bridge::probe_live(None) {
            *guard = Some(child);
            return Ok(info);
        }
        match child.try_wait() {
            Ok(Some(st)) => {
                return Err(format!(
                    "unrealizer-viewer exited immediately with status {st}"
                ));
            }
            Ok(None) => {}
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("error waiting for unrealizer-viewer startup: {e}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(
                "timed out waiting for unrealizer-viewer live bridge to become ready".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn find_viewer_exe() -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        "unrealizer-viewer.exe"
    } else {
        "unrealizer-viewer"
    };
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let sibling = dir.join(bin_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join(bin_name))
            .find(|p| p.is_file())
    })
}

fn strict_opt_str(args: &Value, key: &str) -> Result<Option<String>, ToolDispatchError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(s) = val.as_str() else {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must be a string"
        )));
    };
    let trimmed = s.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

pub(super) fn strict_opt_bool(args: &Value, key: &str) -> Result<Option<bool>, ToolDispatchError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    val.as_bool()
        .map(Some)
        .ok_or_else(|| ToolDispatchError::InvalidParams(format!("`{key}` must be a boolean")))
}

fn strict_req_usize(args: &Value, key: &str) -> Result<usize, ToolDispatchError> {
    strict_opt_usize(args, key)?.ok_or_else(|| {
        ToolDispatchError::InvalidParams(format!("missing required non-negative integer `{key}`"))
    })
}

fn strict_opt_usize(args: &Value, key: &str) -> Result<Option<usize>, ToolDispatchError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(u) = val.as_u64() else {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must be a non-negative integer"
        )));
    };
    usize::try_from(u)
        .map(Some)
        .map_err(|_| ToolDispatchError::InvalidParams(format!("`{key}` is out of range")))
}

fn strict_opt_u32(args: &Value, key: &str) -> Result<Option<u32>, ToolDispatchError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(u) = val.as_u64() else {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must be a non-negative integer"
        )));
    };
    u32::try_from(u)
        .map(Some)
        .map_err(|_| ToolDispatchError::InvalidParams(format!("`{key}` is out of range")))
}

fn strict_opt_f32(args: &Value, key: &str) -> Result<Option<f32>, ToolDispatchError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(num) = val.as_f64() else {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must be a number"
        )));
    };
    let f = num as f32;
    if !f.is_finite() {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must be a finite float"
        )));
    }
    Ok(Some(f))
}

fn opt_f32_array2(args: &Value, key: &str) -> Result<Option<[f32; 2]>, ToolDispatchError> {
    let Some(v) = opt_f32_vec(args, key, 2)? else {
        return Ok(None);
    };
    Ok(Some([v[0], v[1]]))
}

fn opt_f32_array3(args: &Value, key: &str) -> Result<Option<[f32; 3]>, ToolDispatchError> {
    let Some(v) = opt_f32_vec(args, key, 3)? else {
        return Ok(None);
    };
    Ok(Some([v[0], v[1], v[2]]))
}

fn opt_f32_array4(args: &Value, key: &str) -> Result<Option<[f32; 4]>, ToolDispatchError> {
    let Some(v) = opt_f32_vec(args, key, 4)? else {
        return Ok(None);
    };
    Ok(Some([v[0], v[1], v[2], v[3]]))
}

fn opt_f32_vec(
    args: &Value,
    key: &str,
    expected_len: usize,
) -> Result<Option<Vec<f32>>, ToolDispatchError> {
    let Some(val) = args.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(arr) = val.as_array() else {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must be a {expected_len}-element array of numbers"
        )));
    };
    if arr.len() != expected_len {
        return Err(ToolDispatchError::InvalidParams(format!(
            "`{key}` must have exactly {expected_len} numbers"
        )));
    }
    let mut out = Vec::with_capacity(expected_len);
    for item in arr {
        let Some(f) = item.as_f64().map(|x| x as f32).filter(|x| x.is_finite()) else {
            return Err(ToolDispatchError::InvalidParams(format!(
                "`{key}` elements must be finite floats"
            )));
        };
        out.push(f);
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_replaces_only_the_requested_file() {
        let dir = std::env::temp_dir().join(format!("mcp-shot-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dest = dir.join("live.png");
        let previous = dir.join("previous.png");
        save_screenshot(&dest, false, b"old").unwrap();
        std::fs::hard_link(&dest, &previous).unwrap();
        assert!(save_screenshot(&dest, false, b"new").is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        save_screenshot(&dest, true, b"new").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert_eq!(std::fs::read(previous).unwrap(), b"old");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn viewer_files_are_relative_to_server() {
        let cwd = std::env::current_dir().unwrap();
        for path in ["Hero.gltf", "game.usmap", "material.png"] {
            assert_eq!(PathBuf::from(viewer_path(path).unwrap()), cwd.join(path));
        }
    }

    #[test]
    fn failed_status_does_not_hide_live_viewer() {
        for status in [
            Err(anyhow::anyhow!("timeout")),
            Ok(bridge::BridgeResponse::err("busy")),
            Ok(bridge::BridgeResponse {
                ok: true,
                error: None,
                data: None,
            }),
        ] {
            let state = live_state(status);
            assert_eq!(state["running"], true);
            assert!(state["error"].is_string());
        }
    }

    #[test]
    fn relative_camera_orbit_is_not_idempotent() {
        let camera = list_viewer_tools()
            .into_iter()
            .find(|t| t["name"] == "unrealizer_viewer_camera")
            .unwrap();
        assert_eq!(camera["annotations"]["idempotentHint"], false);
    }
}
