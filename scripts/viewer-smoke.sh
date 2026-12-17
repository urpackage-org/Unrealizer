#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
# Start the viewer offscreen on each Linux display/backend pair and check that
# it renders frames and closes cleanly. Needs weston, Xvfb and Mesa (lavapipe,
# llvmpipe). Usage: scripts/viewer-smoke.sh [path/to/unrealizer-viewer]
set -uo pipefail
viewer="$(realpath "${1:-target/debug/unrealizer-viewer}")"
work="$(mktemp -d)"
export XDG_RUNTIME_DIR="$work/run" XDG_STATE_HOME="$work/state" XDG_CONFIG_HOME="$work/config"
export UNREALIZER_SMOKE_FRAMES=30
mkdir -p -m 700 "$XDG_RUNTIME_DIR"

weston --backend=headless --socket=wl-smoke --width=1600 --height=1000 >"$work/weston.log" 2>&1 &
weston_pid=$!
Xvfb :91 -screen 0 1600x1000x24 >"$work/xvfb.log" 2>&1 &
xvfb_pid=$!
trap 'kill $weston_pid $xvfb_pid 2>/dev/null; rm -rf "$work"' EXIT
for _ in $(seq 50); do
  [[ -S "$XDG_RUNTIME_DIR/wl-smoke" && -e /tmp/.X11-unix/X91 ]] && break
  sleep 0.2
done

failed=0
run() {
  local name="$1"; shift
  local log="$work/$name.log"
  if timeout 120 env "$@" "$viewer" >"$log" 2>&1 && grep -q "Smoke test passed" "$log"; then
    echo "ok   $name: $(grep -o 'Smoke test passed.*' "$log" | tail -1)"
  else
    echo "FAIL $name"; sed 's/^/    /' "$log" | tail -40
    failed=1
  fi
}

wl=(-u DISPLAY WAYLAND_DISPLAY=wl-smoke)
x11=(-u WAYLAND_DISPLAY DISPLAY=:91)
run wayland-vulkan "${wl[@]}" WGPU_BACKEND=vulkan
run wayland-gl "${wl[@]}" WGPU_BACKEND=gl
run x11-vulkan "${x11[@]}" WGPU_BACKEND=vulkan
run x11-gl "${x11[@]}" WGPU_BACKEND=gl
# A lost GPU device must restart the viewer on OpenGL, not crash it.
run wayland-device-lost -u WGPU_BACKEND "${wl[@]}" UNREALIZER_SMOKE_LOSE_DEVICE=1
run x11-device-lost -u WGPU_BACKEND "${x11[@]}" UNREALIZER_SMOKE_LOSE_DEVICE=1
exit $failed
