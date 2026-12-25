#!/usr/bin/env bash
# Film Unreal II itself, offscreen, as the reference for the UT2004 ports.
# Runs the game from a sandbox copy (scripts/make_ut2004_sandbox.sh works on
# the Unreal II folder too) under wine in its own prefix, on a private Xvfb
# screen, types console commands with xdotool and takes screenshots.
# The Steam copy carries Steam's launch check, so by default it runs under
# Proton (talking to the Steam client already running) in a prefix of its
# own under ~/.cache, never the owner's game prefix. UNREAL2_WINE=1 uses
# plain wine instead (a copy without the Steam check).
#
#   unreal2_shots.sh <sandbox> <map.un2> <commands.txt> <out-dir>
#
# commands.txt: one per line. "shot NAME" saves <out>/NAME.png, "wait S"
# sleeps, "key K" presses an X key (e.g. F1), anything else is typed into the
# console (opened with the ` key) and entered. Always run through
# scripts/safe_run.sh (one game at a time, memory and time caps).
set -euo pipefail
SB=$1 MAP=$2 CMDS=$3 OUT=$4
mkdir -p "$OUT"
PRIVATE_PREFIX=
export WINEDEBUG=-all
# UNREAL2_STEAM=1 (owner's OK needed: it opens a window on their screen):
# Steam launches the game itself, so its launch check passes; shots are
# taken of the game window on the desktop and the game is closed after.
STEAM_RUN=${UNREAL2_STEAM:-0}
XPID=
if [ "$STEAM_RUN" != 1 ]; then
    DISP=:97
    Xvfb $DISP -screen 0 1280x720x24 -nolisten tcp >/dev/null 2>&1 &
    XPID=$!
    export DISPLAY=$DISP
fi
GPID=
WIN=
declare -A existing=()
steam_started=0
cleanup() {
    [ -n "$GPID" ] && kill "$GPID" 2>/dev/null || true
    if [ "$steam_started" = 1 ]; then
        for sig in TERM KILL; do
            for pid in $(pgrep -f 'Unreal2\.exe' || true); do
                [ -n "${existing[$pid]:-}" ] || kill "-$sig" "$pid" 2>/dev/null || true
            done
            if [ "$sig" = TERM ]; then sleep 3; fi
        done
    elif [ -n "$PRIVATE_PREFIX" ]; then
        WINEPREFIX=$PRIVATE_PREFIX wineserver -k 2>/dev/null || true
    fi
    [ -n "$XPID" ] && kill "$XPID" 2>/dev/null || true
}
trap cleanup EXIT
sleep 2
cd "$SB/System"
if [ "$STEAM_RUN" = 1 ]; then
    # Always windowed (owner 2026-12-12: never full screen on their desktop).
    for pid in $(pgrep -f 'Unreal2\.exe' || true); do existing[$pid]=1; done
    steam -applaunch 13200 "$MAP" -windowed >"$OUT/wine.log" 2>&1 &
    steam_started=1
    for _ in $(seq 1 90); do
        WIN=$(xdotool search --name '^Unreal2$' 2>/dev/null | head -1 || true)
        [ -n "$WIN" ] && break
        sleep 2
    done
    [ -n "$WIN" ] || { echo "no Unreal II window" >&2; exit 3; }
    sleep 3
    W_PX=$(xdotool getwindowgeometry "$WIN" | sed -n 's/.*Geometry: \([0-9]*\)x.*/\1/p')
    echo "window $WIN width ${W_PX:-?}" >&2
    if [ "${W_PX:-99999}" -gt 1600 ]; then
        echo "Unreal II opened full screen; closing it" >&2
        exit 4
    fi
elif [ "${UNREAL2_WINE:-0}" = 1 ]; then
    if [ -z "${WINEPREFIX:-}" ]; then
        export WINEPREFIX=$HOME/.cache/unrealizer-u2-wine
        PRIVATE_PREFIX=$WINEPREFIX
    fi
    wine Unreal2.exe "$MAP" -windowed -nosound >"$OUT/wine.log" 2>&1 &
else
    export STEAM_COMPAT_DATA_PATH=$HOME/.cache/unrealizer-u2-proton
    PRIVATE_PREFIX=$STEAM_COMPAT_DATA_PATH/pfx
    export STEAM_COMPAT_CLIENT_INSTALL_PATH=$HOME/.local/share/Steam
    export SteamAppId=13200 SteamGameId=13200
    mkdir -p "$STEAM_COMPAT_DATA_PATH"
    "$HOME/.local/share/Steam/steamapps/common/Proton - Experimental/proton" run \
        Unreal2.exe "$MAP" -windowed -nosound >"$OUT/wine.log" 2>&1 &
fi
GPID=$!
shoot() {
    if [ -n "$WIN" ]; then import -window "$WIN" "$1"; else import -window root "$1"; fi
}
console() {
    local t=()
    if [ -n "$WIN" ]; then
        xdotool windowactivate --sync "$WIN" 2>/dev/null || xdotool windowfocus "$WIN" 2>/dev/null || true
        t=(--window "$WIN")
    fi
    xdotool key "${t[@]}" grave
    sleep 0.4
    # Spaces and dots typed as text get lost on the owner's XWayland
    # desktop (the game saw "behindview1"): press them as keys.
    local i ch
    for ((i = 0; i < ${#1}; i++)); do
        ch=${1:i:1}
        case "$ch" in
            ' ') xdotool key "${t[@]}" space ;;
            '.') xdotool key "${t[@]}" period ;;
            *) xdotool type "${t[@]}" --delay 20 "$ch" ;;
        esac
    done
    xdotool key "${t[@]}" Return
    sleep 0.6
}
while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in
        ''|'#'*) ;;
        wait\ *) sleep "${line#wait }" ;;
        shot\ *) shoot "$OUT/${line#shot }.png" ;;
        key\ *) xdotool key ${WIN:+--window "$WIN"} "${line#key }" ;;
        *) console "$line" ;;
    esac
done <"$CMDS"
cp -f "$SB/System/Unreal2.log" "$OUT/" 2>/dev/null || true
if [ "$STEAM_RUN" = 1 ]; then
    cp -f "$HOME/.local/share/Steam/steamapps/common/Unreal II The Awakening/System/Unreal2.log" "$OUT/" 2>/dev/null || true
fi
