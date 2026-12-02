#!/usr/bin/env python3
"""End-to-end audit of Maps, Map Diorama 3D Printing, and Map Builder across all 7 Unreal games."""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path
import shutil
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from e2e.common import (  # noqa: E402
    ALL_GAMES,
    DEFAULT_CLI,
    REPO_ROOT,
    UT4_PAK,
    apply_tier,
    find_ci_subdir,
    game_roots,
    list_ut4_pak,
    run_blender_batch,
    run_cli,
    safe_slug,
    validate_3mf,
    validate_gltf,
    write_suite_report,
)


@dataclass
class MapTarget:
    id: str
    game: str
    source: str
    name: str
    pak_game: str | None = None


def discover_maps(cli: Path, games: set[str], tier: str) -> tuple[list[MapTarget], list[str]]:
    roots = game_roots()
    targets: list[MapTarget] = []
    notes: list[str] = []

    def add_list(game: str, paths: list[tuple[str, str | None]]):
        chosen = apply_tier(paths, tier, smoke_n=2, standard_n=8)
        for src, pak in chosen:
            nm = Path(src).stem
            targets.append(
                MapTarget(
                    id=f"{game}__{len(targets):04d}__{safe_slug(nm)}",
                    game=game,
                    source=src,
                    name=nm,
                    pak_game=pak,
                )
            )

    glob_specs = [
        ("unreal_gold", find_ci_subdir(roots["unreal_gold"], "Maps"), "*.unr"),
        ("ut99", find_ci_subdir(roots["ut99"], "Maps"), "*.unr"),
        ("unreal2", find_ci_subdir(roots["unreal2"], "Maps"), "*.un2"),
        ("ut2004", find_ci_subdir(roots["ut2004"], "Maps"), "*.ut2"),
        ("uc2", find_ci_subdir(roots["uc2"], "Maps"), "*.unr"),
    ]
    for g, mdir, pat in glob_specs:
        if g not in games:
            continue
        if not mdir.exists():
            notes.append(f"{g}: missing {mdir}")
            continue
        found = sorted(
            {(str(p), None) for p in list(mdir.glob(pat)) + list(mdir.glob(pat.upper()))}
        )
        add_list(g, found)

    if "ut3" in games:
        u3 = roots["ut3"]
        if u3.exists():
            found = sorted(
                {
                    (str(p), None)
                    for p in list(u3.rglob("*.ut3")) + list(u3.rglob("*.UT3"))
                    if "_loc_" not in p.name.lower()
                }
            )
            add_list("ut3", found)
        else:
            notes.append(f"ut3: missing {u3}")

    if "ut4" in games:
        if UT4_PAK.exists():
            pak_entries = [
                (p, str(UT4_PAK))
                for p in sorted(list_ut4_pak(cli))
                if p.lower().endswith(".umap")
            ]
            add_list("ut4", pak_entries)
        else:
            notes.append(f"ut4: missing {UT4_PAK}")

    return targets, notes


def convert_one_map(cli: Path, target: MapTarget, chunk_root: Path) -> dict:
    out_dir = chunk_root / target.id
    out_dir.mkdir(parents=True, exist_ok=True)
    args = []
    if target.pak_game:
        args.extend(["--game", target.pak_game])
    args.extend(["convert", target.source, "--to", "gltf", "-o", str(out_dir)])

    low = target.name.lower()
    is_entry = any(k in low for k in ("entry", "logo", "credits", "unsaved", "ut2-intro"))

    t0 = time.monotonic()
    rec = {
        "id": target.id,
        "game": target.game,
        "name": target.name,
        "source": target.source,
        "convert_ok": False,
        "empty_stub": False,
        "gltf_path": None,
        "gltf_check": None,
        "blender_check": None,
        "error": None,
        "elapsed_s": 0.0,
    }
    try:
        r = run_cli(cli, args, timeout=120)
        if r.returncode != 0:
            err = (r.stderr or r.stdout).strip()[-400:]
            if is_entry or "no placed meshes" in err.lower() or "no geometry" in err.lower():
                rec["empty_stub"] = True
            rec["error"] = err
            rec["elapsed_s"] = round(time.monotonic() - t0, 2)
            return rec
        gltfs = sorted(out_dir.glob("*.gltf"))
        if not gltfs:
            rec["error"] = "exit 0 but no .gltf output written"
            rec["elapsed_s"] = round(time.monotonic() - t0, 2)
            return rec
        gpath = gltfs[0]
        gcheck = validate_gltf(gpath, allow_empty_scene=is_entry)
        rec["convert_ok"] = True
        rec["gltf_path"] = str(gpath)
        rec["gltf_check"] = gcheck
        if gcheck["vertices"] == 0 and is_entry:
            rec["empty_stub"] = True
        elif not gcheck["valid"]:
            rec["error"] = "; ".join(gcheck["errors"])
    except Exception as exc:  # noqa: BLE001
        rec["error"] = str(exc)
    rec["elapsed_s"] = round(time.monotonic() - t0, 2)
    return rec


def run_downstream(
    cli: Path, targets: list[MapTarget], results: list[dict], edir: Path, skip_blender: bool
) -> dict:
    e2e: dict[str, list[dict]] = {"map_print": [], "build_map": []}
    by_id = {t.id: t for t in targets}
    good_ids = {
        r["id"]
        for r in results
        if r["convert_ok"] and r["gltf_check"] and r["gltf_check"]["valid"] and r["gltf_check"]["vertices"] > 100
    }
    seen: set[str] = set()
    ordered = sorted(
        (by_id[tid] for tid in good_ids if tid in by_id),
        key=lambda t: (
            0 if any(k in t.name.lower() for k in ("dm-", "ctf-", "nyleve", "aida", "deck")) else 1,
            t.game,
            t.name,
        ),
    )
    edir.mkdir(parents=True, exist_ok=True)
    for t in ordered:
        if t.game in seen:
            continue
        seen.add(t.game)
        p_out = edir / f"{t.game}_{safe_slug(t.name)}.3mf"
        args = []
        if t.pak_game:
            args.extend(["--game", t.pak_game])
        args.extend(["print", t.source, "--longest", "150", "--base", "none", "-o", str(p_out)])
        r = run_cli(cli, args, timeout=120)
        ok, detail = validate_3mf(p_out) if r.returncode == 0 else (False, (r.stderr or r.stdout).strip()[-250:])
        e2e["map_print"].append({"game": t.game, "map": t.name, "ok": ok, "detail": detail})

    # Starter map builder E2E + Blender verification
    bdir = edir / "build_map_starter"
    rb = run_cli(cli, ["build-map", "--starter", "DM-AuditArena", "-o", str(bdir)], timeout=90)
    t3d_ok = (bdir / "DM-AuditArena.t3d").exists() and (bdir / "DM-AuditArena.t3d").stat().st_size > 200
    mjson_ok = (bdir / "DM-AuditArena.map.json").exists()
    gltfs = sorted(bdir.rglob("*.gltf")) if bdir.exists() else []
    gcheck = validate_gltf(gltfs[0]) if gltfs else None
    bok = True
    if not skip_blender and gltfs and gcheck and gcheck["valid"]:
        bres = run_blender_batch(
            [{"id": "build_map", "gltf": str(gltfs[0]), "expect_skin": False, "expect_anim": False}],
            edir / "_blender_build_map",
            blender_workers=1,
        )
        bok = bool(bres.get("build_map", {}).get("ok"))
    ok = rb.returncode == 0 and t3d_ok and mjson_ok and bool(gcheck and gcheck["valid"]) and bok
    e2e["build_map"].append({
        "map": "DM-AuditArena",
        "ok": ok,
        "detail": f"verts={gcheck['vertices'] if gcheck else 0}, blender={bok}"
        if ok
        else (rb.stderr or rb.stdout).strip()[-250:],
    })
    return e2e


def run_suite(
    cli: Path = DEFAULT_CLI,
    tier: str = "standard",
    games: set[str] | None = None,
    workers: int = 8,
    blender_workers: int = 4,
    skip_blender: bool = False,
    blender_limit: int = 6,
    keep_tmp: bool = False,
) -> dict:
    t0 = time.monotonic()
    games = games or set(ALL_GAMES)
    work_root = REPO_ROOT / "work/_audit_tmp/maps"
    shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True, exist_ok=True)

    print(f"[maps:{tier}] Discovering maps across {sorted(games)}...", flush=True)
    targets, notes = discover_maps(cli, games, tier)
    print(f"[maps:{tier}] Discovered {len(targets)} maps.", flush=True)

    results: list[dict] = []
    blender_counts: dict[str, int] = {}
    batch_size = 24
    for bi in range(0, len(targets), batch_size):
        chunk = targets[bi : bi + batch_size]
        chunk_root = work_root / f"chunk_{bi // batch_size:03d}"
        chunk_results: list[dict] = []
        with ThreadPoolExecutor(max_workers=workers) as ex:
            futs = [ex.submit(convert_one_map, cli, t, chunk_root) for t in chunk]
            for fut in as_completed(futs):
                chunk_results.append(fut.result())

        if not skip_blender:
            b_queue = []
            for r in sorted(chunk_results, key=lambda x: x["id"]):
                if not (r["convert_ok"] and r["gltf_path"] and r["gltf_check"] and r["gltf_check"]["valid"]):
                    continue
                if r["gltf_check"]["vertices"] == 0:
                    continue
                cnt = blender_counts.get(r["game"], 0)
                if tier != "full" or blender_limit <= 0 or cnt < blender_limit:
                    blender_counts[r["game"]] = cnt + 1
                    b_queue.append({
                        "id": r["id"],
                        "gltf": r["gltf_path"],
                        "expect_skin": False,
                        "expect_anim": False,
                    })
            bres = run_blender_batch(b_queue, chunk_root / "_blender", blender_workers=blender_workers)
            by_id = {r["id"]: r for r in chunk_results}
            for bid, brec in bres.items():
                by_id[bid]["blender_check"] = brec

        results.extend(chunk_results)
        if not keep_tmp:
            shutil.rmtree(chunk_root, ignore_errors=True)
        print(
            f"[maps:{tier}] processed {min(bi + batch_size, len(targets))}/{len(targets)} ({time.monotonic()-t0:.1f}s)",
            flush=True,
        )

    results.sort(key=lambda r: r["id"])
    e2e = run_downstream(cli, targets, results, work_root / "_downstream", skip_blender)

    by_game: dict[str, list[dict]] = {}
    for r in results:
        by_game.setdefault(r["game"], []).append(r)

    table = []
    for g, grp in sorted(by_game.items()):
        b_checked = [r for r in grp if r["blender_check"] is not None]
        table.append({
            "game": g,
            "total": len(grp),
            "convert_ok": sum(1 for r in grp if r["convert_ok"]),
            "gltf_ok": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["valid"]),
            "blender_ok": f"{sum(1 for r in b_checked if r['blender_check']['ok'])}/{len(b_checked)}",
            "textured": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["images"] > 0),
            "lights": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["lights"] > 0),
            "empty_stubs": sum(1 for r in grp if r["empty_stub"]),
        })

    failures = [
        r for r in results
        if not r["empty_stub"]
        and (
            not r["convert_ok"]
            or not (r["gltf_check"] and r["gltf_check"]["valid"])
            or (r["blender_check"] is not None and not r["blender_check"]["ok"])
        )
    ]
    e2e_fails = [
        x for k in ("map_print", "build_map") for x in e2e[k] if not x["ok"]
    ]

    summary = {
        "suite": "maps",
        "tier": tier,
        "elapsed_s": round(time.monotonic() - t0, 1),
        "total": len(results),
        "passed": len(results) - len(failures),
        "unexpected_failures": len(failures) + len(e2e_fails),
        "table": table,
    }

    lines = [
        f"# Maps End-to-End Audit Report (`{tier}`)",
        "",
        f"Elapsed: `{summary['elapsed_s']}s`  |  Unexpected failures: `{summary['unexpected_failures']}`",
        "",
        "| Game | Discovered | Convert OK | glTF Valid | Blender OK | Textured Maps | With Lights | Empty Stubs |",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for row in table:
        lines.append(
            f"| {row['game']} | {row['total']} | {row['convert_ok']} | {row['gltf_ok']} | "
            f"{row['blender_ok']} | {row['textured']} | {row['lights']} | {row['empty_stubs']} |"
        )
    lines.extend(["", "## Downstream E2E"])
    for k in ("map_print", "build_map"):
        items = e2e[k]
        lines.append(f"### `{k}` ({sum(1 for x in items if x['ok'])}/{len(items)} passed)")
        for x in items:
            lbl = x.get("game", "") + " " + x["map"]
            lines.append(f"- **{lbl.strip()}**: {'PASS' if x['ok'] else 'FAIL: ' + str(x['detail'])} ({x['detail'] if x['ok'] else ''})")
    lines.extend(["", f"## Failures ({len(failures)})"])
    for f in failures[:80]:
        lines.append(f"- `{f['game']}` `{f['name']}`: {f['error'] or f['blender_check']}")
    if notes:
        lines.extend(["", "## Discovery Notes", *[f"- {n}" for n in notes]])

    md_text = "\n".join(lines) + "\n"
    write_suite_report("maps", summary, md_text, {"e2e": e2e, "results": results, "notes": notes})
    if not keep_tmp:
        shutil.rmtree(work_root, ignore_errors=True)
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="standard")
    ap.add_argument("--games", default=",".join(ALL_GAMES))
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--blender-workers", type=int, default=4)
    ap.add_argument("--blender-limit", type=int, default=6)
    ap.add_argument("--blender-all", action="store_true")
    ap.add_argument("--skip-blender", action="store_true")
    ap.add_argument("--keep-tmp", action="store_true")
    args = ap.parse_args()

    games = {g.strip().lower() for g in args.games.split(",") if g.strip()}
    s = run_suite(
        cli=args.cli,
        tier=args.tier,
        games=games,
        workers=args.workers,
        blender_workers=args.blender_workers,
        skip_blender=args.skip_blender,
        blender_limit=0 if args.blender_all else args.blender_limit,
        keep_tmp=args.keep_tmp,
    )
    print(f"[maps:{args.tier}] done in {s['elapsed_s']}s: {s['passed']}/{s['total']} maps passed, {s['unexpected_failures']} unexpected failures", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
