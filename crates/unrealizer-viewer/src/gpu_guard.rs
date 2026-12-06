// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! GPU failure handling and the startup smoke test.
//!
//! When the graphics driver loses the wgpu device, wgpu and egui-wgpu panic on
//! the next buffer they touch. The panic hook records that the panic came from
//! the GPU stack, and `main` restarts the viewer once on OpenGL instead of
//! leaving the user with a crash.
//!
//! `UNREALIZER_SMOKE_FRAMES=<n>` makes the viewer close itself after the 3D
//! viewport has rendered `n` frames, so CI can prove it starts on each
//! platform and backend. `UNREALIZER_SMOKE_LOSE_DEVICE=1` (only honoured during
//! a smoke test) destroys the device after a few frames to exercise the
//! OpenGL restart.

use std::sync::atomic::{AtomicBool, Ordering};

/// Set in the restarted process so it does not restart again.
pub const FALLBACK_ENV: &str = "UNREALIZER_GPU_FALLBACK";
/// Frames to render before a smoke-test run closes itself.
pub const SMOKE_FRAMES_ENV: &str = "UNREALIZER_SMOKE_FRAMES";
/// Smoke-test only: destroy the GPU device to test the OpenGL restart.
pub const SMOKE_LOSE_DEVICE_ENV: &str = "UNREALIZER_SMOKE_LOSE_DEVICE";

static GPU_FAILURE: AtomicBool = AtomicBool::new(false);

/// Record that the GPU device is gone (device-lost callback or a GPU panic).
pub fn mark_gpu_failure() {
    GPU_FAILURE.store(true, Ordering::SeqCst);
}

/// Whether this process saw the GPU device fail.
pub fn gpu_failed() -> bool {
    GPU_FAILURE.load(Ordering::SeqCst)
}

/// Whether a panic came from the GPU stack rather than from our own logic.
pub fn is_gpu_panic(location: &str, message: &str) -> bool {
    let location = location.replace('\\', "/");
    location.contains("/wgpu-")
        || location.contains("/egui-wgpu-")
        || message.contains("Validation Error")
        || message.to_ascii_lowercase().contains("device lost")
        || message.contains("Parent device is lost")
}

/// Whether to restart on OpenGL: once only, and not when already on OpenGL.
pub fn should_fall_back(backend_env: Option<&str>, already_fell_back: bool) -> bool {
    if already_fell_back {
        return false;
    }
    !backend_env
        .map(|b| {
            b.split(',').any(|part| {
                matches!(
                    part.trim().to_ascii_lowercase().as_str(),
                    "gl" | "opengl" | "gles"
                )
            })
        })
        .unwrap_or(false)
}

/// Whether this process is the OpenGL restart of a failed session.
pub fn is_fallback_session() -> bool {
    std::env::var_os(FALLBACK_ENV).is_some()
}

/// Frames to render before closing, when a smoke test was requested.
pub fn smoke_frames() -> Option<u64> {
    parse_smoke_frames(std::env::var(SMOKE_FRAMES_ENV).ok().as_deref())
}

fn parse_smoke_frames(v: Option<&str>) -> Option<u64> {
    v.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

/// Smoke-test only: whether to destroy the device on purpose (never in the restart).
pub fn smoke_lose_device() -> bool {
    smoke_frames().is_some()
        && !is_fallback_session()
        && std::env::var_os(SMOKE_LOSE_DEVICE_ENV).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_panics_are_recognised() {
        assert!(is_gpu_panic(
            "/home/u/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/wgpu-30.0.2/src/util/device.rs:72",
            "Failed to get mapped range for buffer created with mapped_at_creation",
        ));
        assert!(is_gpu_panic(
            r"C:\Users\u\.cargo\registry\src\x\egui-wgpu-0.37.0\src\renderer.rs:1033",
            "Failed to create staging buffer",
        ));
        assert!(is_gpu_panic(
            "src/render.rs:10",
            "Validation Error\n\nCaused by: ..."
        ));
        assert!(!is_gpu_panic(
            "crates/unrealizer-viewer/src/app.rs:10",
            "index out of bounds"
        ));
    }

    #[test]
    fn falls_back_once_and_never_from_gl() {
        assert!(should_fall_back(None, false));
        assert!(should_fall_back(Some("vulkan"), false));
        assert!(should_fall_back(Some("dx12"), false));
        assert!(!should_fall_back(None, true));
        assert!(!should_fall_back(Some("gl"), false));
        assert!(!should_fall_back(Some(" OpenGL "), false));
        assert!(!should_fall_back(Some("vulkan,gl"), false));
    }

    #[test]
    fn smoke_frames_parse() {
        assert_eq!(parse_smoke_frames(Some("30")), Some(30));
        assert_eq!(parse_smoke_frames(Some(" 5 ")), Some(5));
        assert_eq!(parse_smoke_frames(Some("0")), None);
        assert_eq!(parse_smoke_frames(Some("x")), None);
        assert_eq!(parse_smoke_frames(None), None);
    }
}
