#!/usr/bin/env bash
# Run a heavy test job (UT2004 test client, wine UCC builds, ffmpeg) so it
# can never freeze the PC: one job at a time (lock), refuses to start when
# free memory is low, runs in its own memory/CPU-capped scope at low
# priority, and is killed (whole process tree) after a time limit.
# Usage: safe_run.sh [--mem 6G] [--cpu 400%] [--time 1800] [--wait S] -- CMD ARGS...
# (--wait: queue up to S seconds for the running job instead of giving up)
set -euo pipefail
mem=6G cpu=400% tlimit=1800 minfree_mb=6000 wait=0
while [ $# -gt 0 ]; do
  case "$1" in
    --mem) mem=$2; shift 2 ;;
    --cpu) cpu=$2; shift 2 ;;
    --time) tlimit=$2; shift 2 ;;
    --wait) wait=$2; shift 2 ;;
    --) shift; break ;;
    *) break ;;
  esac
done
[ $# -gt 0 ] || { echo "usage: safe_run.sh [--mem 6G] [--cpu 400%] [--time S] -- CMD..." >&2; exit 2; }
avail=$(awk '/MemAvailable/ {print int($2/1024)}' /proc/meminfo)
if [ "$avail" -lt "$minfree_mb" ]; then
  echo "safe_run: only ${avail} MB free (need ${minfree_mb}); not starting" >&2; exit 75
fi
if pgrep -x ut2004-bin >/dev/null || pgrep -xi "ut2004.exe" >/dev/null; then
  echo "safe_run: a UT2004 game is already running; not starting a second" >&2; exit 75
fi
lock="${XDG_RUNTIME_DIR:-/tmp}/unrealizer-safe-run.lock"
exec 9>"$lock"
flock -w "$wait" 9 || { echo "safe_run: another heavy test job is running" >&2; exit 75; }
unit="unrealizer-test-$$"
rc=0
systemd-run --user --scope --quiet --unit="$unit" \
  -p MemoryMax="$mem" -p MemorySwapMax=512M -p CPUQuota="$cpu" \
  nice -n 15 ionice -c3 timeout --kill-after=20 "$tlimit" "$@" 9>&- || rc=$?
# Leave nothing behind: stop anything still in the scope, plus stray test
# clients, Xvfb servers and wine servers this job started.
systemctl --user stop "$unit.scope" 2>/dev/null || true
[ "$rc" -eq 124 ] && echo "safe_run: killed after ${tlimit}s time limit" >&2
exit "$rc"
