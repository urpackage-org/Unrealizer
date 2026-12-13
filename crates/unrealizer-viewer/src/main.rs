// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
use std::path::PathBuf;

use eframe::egui;
use unrealizer_viewer::gpu_guard;

struct CliLaunch {
    start: Option<PathBuf>,
    no_bridge: bool,
    bridge_file: Option<PathBuf>,
    /// `--ui-scale`: `Some(None)` is Auto.
    ui_scale: Option<Option<f32>>,
}

fn parse_launch_args() -> CliLaunch {
    let mut start = None;
    let mut no_bridge = false;
    let mut bridge_file = None;
    let mut ui_scale = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let s = arg.to_string_lossy();
        if s == "--no-bridge" {
            no_bridge = true;
        } else if let Some(rest) = s.strip_prefix("--bridge-file=") {
            if !rest.is_empty() {
                bridge_file = Some(PathBuf::from(rest));
            }
        } else if s == "--bridge-file" {
            if let Some(val) = args.next() {
                bridge_file = Some(PathBuf::from(val));
            }
        } else if s == "--ui-scale" || s.starts_with("--ui-scale=") {
            let val = match s.strip_prefix("--ui-scale=") {
                Some(v) => Some(v.to_string()),
                None => args.next().map(|v| v.to_string_lossy().into_owned()),
            };
            match val
                .as_deref()
                .and_then(unrealizer_viewer::prefs::parse_ui_scale)
            {
                Some(v) => ui_scale = Some(v),
                None => eprintln!(
                    "--ui-scale takes auto or a size from 50 to 300 (percent), like --ui-scale 150"
                ),
            }
        } else if start.is_none() {
            start = Some(PathBuf::from(arg));
        }
    }
    CliLaunch {
        start,
        no_bridge,
        bridge_file,
        ui_scale,
    }
}

fn main() -> eframe::Result<()> {
    unrealizer_viewer::diagnostics::init_logging();
    unrealizer_viewer::diagnostics::install_panic_hook();
    // Optional argument: a folder to browse or a file to open, plus bridge flags.
    let launch = parse_launch_args();
    let launch_retry = CliLaunch {
        start: launch.start.clone(),
        no_bridge: launch.no_bridge,
        bridge_file: launch.bridge_file.clone(),
        ui_scale: launch.ui_scale,
    };

    let run = std::panic::catch_unwind(move || run_viewer(launch_retry));
    match run {
        Ok(result) => result,
        Err(payload) => {
            let backend = std::env::var("WGPU_BACKEND").ok();
            if gpu_guard::gpu_failed()
                && gpu_guard::should_fall_back(backend.as_deref(), gpu_guard::is_fallback_session())
            {
                tracing::error!("The GPU device failed; restarting Unrealizer with OpenGL");
                if let Some(code) = restart_with_gl() {
                    std::process::exit(code);
                }
            }
            std::panic::resume_unwind(payload)
        }
    }
}

fn run_viewer(launch: CliLaunch) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Unrealizer")
            .with_app_id("unrealizer-viewer")
            .with_inner_size([1440.0, 900.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Unrealizer",
        options,
        Box::new(move |cc| {
            let mut app = unrealizer_viewer::ViewerApp::new(cc, launch.start);
            match launch.ui_scale {
                Some(Some(scale)) => app.set_ui_scale(&cc.egui_ctx, scale),
                Some(None) => app.set_ui_scale_auto(&cc.egui_ctx),
                None => {}
            }
            if !launch.no_bridge && !unrealizer_viewer::bridge::bridge_disabled_by_env() {
                if let Err(e) = app.enable_bridge(&cc.egui_ctx, launch.bridge_file) {
                    tracing::warn!("Live viewer bridge could not start: {e}");
                }
            }
            Ok(Box::new(app))
        }),
    )
}

/// Run this binary again on OpenGL with the same arguments; returns its exit code.
fn restart_with_gl() -> Option<i32> {
    let exe = std::env::current_exe().ok()?;
    let status = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("WGPU_BACKEND", "gl")
        .env(gpu_guard::FALLBACK_ENV, "1")
        .status();
    match status {
        Ok(s) => Some(s.code().unwrap_or(1)),
        Err(e) => {
            tracing::error!("Could not restart Unrealizer with OpenGL: {e}");
            None
        }
    }
}
