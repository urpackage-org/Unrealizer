#!/usr/bin/env python3
"""Unified 4-tier opaque-box E2E test runner for Unrealizer."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import asdict
import json
import os
from pathlib import Path
import sys
import threading
import time
import traceback

_SCRIPTS_DIR = Path(__file__).resolve().parent.parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from e2e.catalog_cases import (  # noqa: E402
    FEATURE_TITLES,
    NAS_ARCHIVE_ROOT,
    CaseResult,
    E2ECase,
    RunContext,
    discover_real_assets,
)
from e2e.common import REPO_ROOT, resolve_cli, resolve_work_root, write_suite_report  # noqa: E402
from e2e.fixtures import generate_all_fixtures  # noqa: E402
from e2e.tier1_features import TIER1_CASES  # noqa: E402
from e2e.tier2_boundaries import TIER2_CASES  # noqa: E402
from e2e.tier3_pairwise import TIER3_CASES  # noqa: E402
from e2e.tier4_workloads import TIER4_CASES  # noqa: E402


ALL_CASES: list[E2ECase] = [*TIER1_CASES, *TIER2_CASES, *TIER3_CASES, *TIER4_CASES]
_GPU_BLENDER_LOCK = threading.Lock()


def _parse_tiers(raw: str) -> set[int]:
    if raw.strip().lower() == "all":
        return {1, 2, 3, 4}
    tiers: set[int] = set()
    for part in raw.split(","):
        tok = part.strip()
        if tok not in {"1", "2", "3", "4"}:
            raise ValueError(f"invalid tier {tok!r} (expected 1|2|3|4|all)")
        tiers.add(int(tok))
    return tiers


def _parse_features(raw: str | None) -> set[str] | None:
    if not raw:
        return None
    feats = {p.strip().upper() for p in raw.split(",") if p.strip()}
    unknown = feats - set(FEATURE_TITLES.keys())
    if unknown:
        raise ValueError(f"unknown feature ID(s): {sorted(unknown)}")
    return feats


def select_cases(
    *,
    tiers: set[int],
    mode: str,
    features: set[str] | None = None,
) -> list[E2ECase]:
    selected: list[E2ECase] = []
    for c in ALL_CASES:
        if c.tier not in tiers:
            continue
        if features is not None and c.feature_id not in features and not (set(c.extra_features) & features):
            continue
        if mode == "baseline" and c.status_tag != "baseline":
            continue
        selected.append(c)
    return selected


def _execute_case(case: E2ECase, ctx: RunContext) -> CaseResult:
    t0 = time.monotonic()
    if ctx.mode == "dry-run":
        if case.requires_nas and ctx.require_nas:
            if not NAS_ARCHIVE_ROOT.exists():
                res = case.make_result("FAIL", f"NAS archive root missing under --require-nas: {NAS_ARCHIVE_ROOT}")
            else:
                missing_nas = [k for k, p in ctx.assets.items() if k.startswith("nas_") and not p.exists()]
                if missing_nas:
                    res = case.make_result("FAIL", f"missing NAS asset(s) under --require-nas: {', '.join(missing_nas[:5])}")
                else:
                    res = case.make_result("PASS", "dry-run ready (fixtures, NAS assets, & case spec valid)")
        else:
            res = case.make_result("PASS", "dry-run ready (fixtures & case spec valid)")
        res.duration_s = round(time.monotonic() - t0, 4)
        return res

    if case.requires_nas and ctx.skip_nas:
        res = case.make_result("SKIP", "skipped via --skip-nas")
    elif case.requires_blender and ctx.skip_blender:
        res = case.make_result("SKIP", "skipped via --skip-blender")
    elif case.requires_gpu_render and ctx.skip_render:
        res = case.make_result("SKIP", "skipped via --skip-render")
    else:
        try:
            if case.requires_blender or case.requires_gpu_render:
                with _GPU_BLENDER_LOCK:
                    res = case.runner(ctx)
            else:
                res = case.runner(ctx)
        except Exception as exc:  # noqa: BLE001
            tb = traceback.format_exc(limit=4).strip().replace("\n", " | ")
            res = case.make_result("FAIL", f"unhandled {type(exc).__name__}: {exc} ({tb})")
    res.duration_s = round(time.monotonic() - t0, 4)
    return res


def _build_markdown(summary: dict, results: list[CaseResult]) -> str:
    lines = [
        "# Unrealizer 4-Tier E2E Report",
        "",
        f"- **Mode**: `{summary['mode']}`",
        f"- **Tiers**: `{summary['tiers']}`",
        f"- **CLI**: `{summary['cli']}`",
        f"- **Total**: {summary['total']} | **PASS**: {summary['passed']} | **FAIL**: {summary['failed']} | **SKIP**: {summary['skipped']}",
        "",
        "## Results by Tier",
        "",
        "| Tier | Total | Pass | Fail | Skip |",
        "|---:|---:|---:|---:|---:|",
    ]
    for t in (1, 2, 3, 4):
        sub = [r for r in results if r.tier == t]
        if sub:
            lines.append(
                f"| Tier {t} | {len(sub)} | {sum(r.status == 'PASS' for r in sub)} | "
                f"{sum(r.status == 'FAIL' for r in sub)} | {sum(r.status == 'SKIP' for r in sub)} |"
            )

    fails = [r for r in results if r.status == "FAIL"]
    if fails:
        lines.extend(["", "## Failures", "", "| Case | Tier | Feature | Tag | Detail |", "|---|---:|---|---|---|"])
        for r in fails:
            lines.append(f"| `{r.case_id}` | {r.tier} | {r.feature_id} | {r.status_tag} | {r.detail} |")

    lines.extend(["", "## All Cases", "", "| Case | Tier | Feature | Surface | Tag | Status | Time(s) | Detail |", "|---|---:|---|---|---|---|---:|---|"])
    for r in results:
        detail = r.detail.replace("|", "\\|").replace("\n", " ")[:180]
        lines.append(
            f"| `{r.case_id}` | {r.tier} | {r.feature_id} | {r.surface} | {r.status_tag} | **{r.status}** | {r.duration_s:.2f} | {detail} |"
        )
    lines.append("")
    return "\n".join(lines)


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(description="Run Unrealizer 4-tier opaque-box E2E suite.")
    p.add_argument("--tier", default="all", help="1|2|3|4|all or comma-separated tiers (default: all)")
    p.add_argument("--mode", choices=("full", "baseline", "dry-run"), default="full")
    p.add_argument("--cli", type=Path, default=None, help="Path to unrealizer CLI binary")
    p.add_argument("--out-dir", type=Path, default=None, help="Output directory for work & reports")
    p.add_argument("--feature", default=None, help="Filter by feature ID(s), e.g. E2E-01,E2E-05")
    p.add_argument("--skip-blender", action="store_true")
    p.add_argument("--skip-render", action="store_true")
    nas_group = p.add_mutually_exclusive_group()
    nas_group.add_argument("--skip-nas", action="store_true")
    nas_group.add_argument("--require-nas", action="store_true")
    p.add_argument("--list", action="store_true", help="List matching cases without running")
    p.add_argument("--json", action="store_true", help="Emit JSON summary/listing to stdout")
    p.add_argument("--workers", type=int, default=4, help="Parallel worker threads (default: 4)")
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        tiers = _parse_tiers(args.tier)
        features = _parse_features(args.feature)
    except ValueError as exc:
        print(f"Error: {exc}", file=sys.stderr)
        return 2

    cases = select_cases(tiers=tiers, mode=args.mode, features=features)

    if args.list:
        listing = [
            {
                "case_id": c.case_id,
                "tier": c.tier,
                "feature_id": c.feature_id,
                "title": c.title,
                "surface": c.surface,
                "status_tag": c.status_tag,
                "requires_nas": c.requires_nas,
                "requires_blender": c.requires_blender,
                "requires_gpu_render": c.requires_gpu_render,
            }
            for c in cases
        ]
        if args.json:
            print(json.dumps({"count": len(listing), "cases": listing}, indent=2))
        else:
            for item in listing:
                print(
                    f"[T{item['tier']}] {item['case_id']:12s} {item['feature_id']} "
                    f"({item['status_tag']:8s}, {item['surface']:7s}) - {item['title']}"
                )
            print(f"\nTotal listed cases: {len(listing)}")
        return 0

    if args.mode == "dry-run":
        cli_path = args.cli or Path("dry-run-unresolved")
        if args.cli is None:
            try:
                cli_path = resolve_cli()
            except FileNotFoundError:
                pass
    else:
        try:
            cli_path = resolve_cli(args.cli)
        except FileNotFoundError as exc:
            print(f"Error: {exc}", file=sys.stderr)
            return 2

    if args.out_dir is not None:
        report_dir = Path(args.out_dir)
    else:
        env_out = os.environ.get("UNREALIZER_E2E_OUT", "").strip()
        report_dir = Path(env_out) if env_out else (REPO_ROOT / "work")
    report_dir.mkdir(parents=True, exist_ok=True)
    work_root = resolve_work_root("tiers", report_dir)
    fixtures = generate_all_fixtures(work_root / "_fixtures")
    assets = discover_real_assets()

    ctx = RunContext(
        cli=cli_path,
        work_root=work_root,
        fixtures=fixtures,
        assets=assets,
        mode=args.mode,
        skip_blender=args.skip_blender,
        skip_render=args.skip_render,
        skip_nas=args.skip_nas,
        require_nas=args.require_nas,
    )

    results_by_idx: dict[int, CaseResult] = {}
    max_workers = 1 if args.mode == "dry-run" else max(1, min(args.workers, len(cases) or 1))
    if max_workers == 1:
        for i, c in enumerate(cases):
            results_by_idx[i] = _execute_case(c, ctx)
    else:
        with ThreadPoolExecutor(max_workers=max_workers) as ex:
            fut_map = {ex.submit(_execute_case, c, ctx): i for i, c in enumerate(cases)}
            for fut in as_completed(fut_map):
                results_by_idx[fut_map[fut]] = fut.result()

    results = [results_by_idx[i] for i in range(len(cases))]
    passed = sum(r.status == "PASS" for r in results)
    failed = sum(r.status == "FAIL" for r in results)
    skipped = sum(r.status == "SKIP" for r in results)

    summary = {
        "mode": args.mode,
        "tiers": sorted(tiers),
        "cli": str(cli_path),
        "total": len(results),
        "passed": passed,
        "failed": failed,
        "skipped": skipped,
    }
    md_text = _build_markdown(summary, results)
    json_path, md_path = write_suite_report(
        "tiers",
        summary,
        md_text,
        {"results": [asdict(r) for r in results]},
        out_dir=report_dir,
    )

    if args.json:
        print(json.dumps({"summary": summary, "report_json": str(json_path), "report_md": str(md_path)}, indent=2))
    else:
        print(
            f"E2E tiers ({args.mode}): total={len(results)} pass={passed} fail={failed} skip={skipped}\n"
            f"Reports: {json_path} , {md_path}"
        )
        for r in results:
            if r.status == "FAIL":
                print(f"  FAIL {r.case_id} ({r.feature_id}): {r.detail}")

    if failed > 0:
        return 1
    if args.mode != "dry-run" and passed == 0:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
