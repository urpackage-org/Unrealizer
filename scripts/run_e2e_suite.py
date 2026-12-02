#!/usr/bin/env python3
"""Master end-to-end test runner across ALL Unrealizer pipelines and games.

Tiers:
  --tier smoke     Fast ~30-60s gate (2 samples/game per suite + all workflows)
  --tier standard  Balanced ~3-4m regression pass (~12 samples/game + workflows)
  --tier full      Exhaustive pass across every discovered asset across all 7 games

Examples:
  python3 -u scripts/run_e2e_suite.py --tier smoke --include-rust-tests
  python3 -u scripts/run_e2e_suite.py --tier standard
  python3 -u scripts/run_e2e_suite.py --tier full --suites maps,static_meshes,textures,audio,workflows
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))

from e2e import audit_audio, audit_maps, audit_static_meshes, audit_textures, audit_workflows  # noqa: E402
from e2e.common import ALL_GAMES, DEFAULT_CLI, REPO_ROOT  # noqa: E402

ALL_SUITES = ("chars_weapons", "maps", "static_meshes", "textures", "audio", "workflows")


def run_chars_weapons_subprocess(
    cli: Path, tier: str, games_arg: str | None, workers: int, blender_workers: int, skip_blender: bool
) -> dict:
    cmd = [
        sys.executable,
        "-u",
        str(REPO_ROOT / "scripts/audit_chars_weapons.py"),
        "--cli",
        str(cli),
        "--tier",
        tier,
        "--workers",
        str(workers),
        "--blender-workers",
        str(blender_workers),
    ]
    if games_arg:
        cmd.extend(["--games", games_arg])
    if skip_blender:
        cmd.append("--skip-blender")
    t0 = time.monotonic()
    r = subprocess.run(cmd, timeout=1800)
    rep_p = REPO_ROOT / "work/audit-chars-weapons-report.json"
    if r.returncode != 0 or not rep_p.exists():
        return {
            "suite": "chars_weapons",
            "tier": tier,
            "elapsed_s": round(time.monotonic() - t0, 1),
            "total": 0,
            "passed": 0,
            "unexpected_failures": 1,
            "report": str(rep_p),
        }
    data = json.loads(rep_p.read_text())
    results = data.get("results", [])
    e2e = data.get("e2e", {})
    e2e_fails = sum(1 for lst in e2e.values() for x in lst if not x.get("ok"))
    asset_fails = sum(
        1
        for res in results
        if res.get("game") != "uc2_xbox"
        and (
            not res.get("convert_ok")
            or not (res.get("gltf_check") or {}).get("valid")
            or (res.get("blender_check") is not None and not res["blender_check"].get("ok"))
        )
    )
    return {
        "suite": "chars_weapons",
        "tier": tier,
        "elapsed_s": data.get("summary", {}).get("elapsed_s", round(time.monotonic() - t0, 1)),
        "total": len(results),
        "passed": len(results) - asset_fails,
        "unexpected_failures": asset_fails + e2e_fails,
        "report": "work/audit-chars-weapons-report.md",
    }


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="standard")
    ap.add_argument("--suites", default="all", help="Comma list or 'all': " + ",".join(ALL_SUITES))
    ap.add_argument("--games", default=",".join(ALL_GAMES))
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--blender-workers", type=int, default=4)
    ap.add_argument("--skip-blender", action="store_true")
    ap.add_argument("--include-rust-tests", action="store_true")
    args = ap.parse_args()

    t0 = time.monotonic()
    suites = list(ALL_SUITES) if args.suites.strip().lower() == "all" else [
        s.strip().lower() for s in args.suites.split(",") if s.strip()
    ]
    unknown = [s for s in suites if s not in ALL_SUITES]
    if unknown:
        print(f"Unknown suite(s): {unknown}. Valid: {ALL_SUITES}", file=sys.stderr)
        return 2

    games = {g.strip().lower() for g in args.games.split(",") if g.strip()}
    summaries: list[dict] = []

    if args.include_rust_tests:
        print("[rust_python_tests] Running cargo test --workspace + blender/tests...", flush=True)
        rt0 = time.monotonic()
        rc1 = subprocess.run(["cargo", "test", "--workspace"], cwd=REPO_ROOT)
        rc2 = subprocess.run([sys.executable, "-m", "unittest", "discover", "-v", "blender/tests"], cwd=REPO_ROOT)
        ok_rt = rc1.returncode == 0 and rc2.returncode == 0
        summaries.append({
            "suite": "rust_and_python_unit",
            "tier": args.tier,
            "elapsed_s": round(time.monotonic() - rt0, 1),
            "total": 2,
            "passed": int(rc1.returncode == 0) + int(rc2.returncode == 0),
            "unexpected_failures": 0 if ok_rt else 1,
            "report": "cargo test --workspace && unittest blender/tests",
        })

    for sname in suites:
        if sname == "chars_weapons":
            s = run_chars_weapons_subprocess(
                args.cli, args.tier, args.games, args.workers, args.blender_workers, args.skip_blender
            )
            summaries.append(s)
        elif sname == "maps":
            s = audit_maps.run_suite(
                cli=args.cli,
                tier=args.tier,
                games=games,
                workers=args.workers,
                blender_workers=args.blender_workers,
                skip_blender=args.skip_blender,
            )
            s["report"] = "work/e2e-maps-report.md"
            summaries.append(s)
        elif sname == "static_meshes":
            sm_games = games & set(audit_static_meshes.STATIC_GAMES)
            s = audit_static_meshes.run_suite(
                cli=args.cli,
                tier=args.tier,
                games=sm_games or set(audit_static_meshes.STATIC_GAMES),
                workers=args.workers,
                blender_workers=args.blender_workers,
                skip_blender=args.skip_blender,
            )
            s["report"] = "work/e2e-static-meshes-report.md"
            summaries.append(s)
        elif sname == "textures":
            s = audit_textures.run_suite(
                cli=args.cli, tier=args.tier, games=games, workers=args.workers
            )
            s["report"] = "work/e2e-textures-report.md"
            summaries.append(s)
        elif sname == "audio":
            s = audit_audio.run_suite(
                cli=args.cli, tier=args.tier, games=games, workers=args.workers
            )
            s["report"] = "work/e2e-audio-report.md"
            summaries.append(s)
        elif sname == "workflows":
            s = audit_workflows.run_suite(
                cli=args.cli, tier=args.tier, skip_blender=args.skip_blender
            )
            s["report"] = "work/e2e-workflows-report.md"
            summaries.append(s)

    total_unexp = sum(s["unexpected_failures"] for s in summaries)
    total_elapsed = round(time.monotonic() - t0, 1)

    lines = [
        f"# Unrealizer Master E2E Suite Dashboard (`{args.tier}`)",
        "",
        f"Generated: `{time.strftime('%Y-%m-%d %H:%M:%S')}`  |  Total Elapsed: `{total_elapsed}s`  |  Unexpected Failures: `{total_unexp}`",
        "",
        "| Suite | Passed | Total | Unexpected Failures | Elapsed | Report |",
        "| --- | ---: | ---: | ---: | ---: | --- |",
    ]
    for s in summaries:
        lines.append(
            f"| `{s['suite']}` | {s['passed']} | {s['total']} | {s['unexpected_failures']} | {s['elapsed_s']}s | `{s.get('report', '')}` |"
        )
    md = "\n".join(lines) + "\n"

    work_dir = REPO_ROOT / "work"
    work_dir.mkdir(parents=True, exist_ok=True)
    (work_dir / "e2e-suite-report.md").write_text(md)
    (work_dir / "e2e-suite-report.json").write_text(json.dumps({"tier": args.tier, "elapsed_s": total_elapsed, "unexpected_failures": total_unexp, "suites": summaries}, indent=2))

    print("\n" + md, flush=True)
    return 0 if total_unexp == 0 else 1


if __name__ == "__main__":
    raise SystemExit(main())
