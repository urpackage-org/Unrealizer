// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::PathBuf;

use eframe::egui;
use unrealizer_viewer::gpu_guard;

fn main() -> eframe::Result<()> {
    unrealizer_viewer::diagnostics::init_logging();
    unrealizer_viewer::diagnostics::install_panic_hook();
    // Optional argument: a folder to browse or a file to open.
    let start = std::env::args_os().nth(1).map(PathBuf::from);

    let run = std::panic::catch_unwind(move || run_viewer(start));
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

fn run_viewer(start: Option<PathBuf>) -> eframe::Result<()> {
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
        Box::new(move |cc| Ok(Box::new(unrealizer_viewer::ViewerApp::new(cc, start)))),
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
