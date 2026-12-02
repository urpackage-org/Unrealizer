#!/usr/bin/env python3
"""End-to-end audit of Static Meshes (`convert --to gltf`, `export-mesh` FBX/glTF, `print`, `render`, Blender)."""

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
    DEFAULT_CLI,
    REPO_ROOT,
    UT4_PAK,
    apply_tier,
    game_roots,
    list_pkg_exports,
    list_ut4_pak,
    run_blender_batch,
    run_cli,
    safe_slug,
    validate_3mf,
    validate_fbx,
    validate_gltf,
    write_suite_report,
)

STATIC_GAMES = ("unreal2", "ut2004", "uc2", "ut3", "ut4")


@dataclass
class StaticTarget:
    id: str
    game: str
    source: str
    asset: str | None
    pkg_name: str
    pak_game: str | None = None


def discover_static_meshes(
    cli: Path, games: set[str], tier: str, workers: int
) -> tuple[list[StaticTarget], list[str]]:
    roots = game_roots()
    targets: list[StaticTarget] = []
    notes: list[str] = []

    def add_target(game: str, source: str, asset: str | None, pkg_name: str, pak_game: str | None = None):
        targets.append(
            StaticTarget(
                id=f"{game}__{len(targets):04d}__{safe_slug(pkg_name)}_{safe_slug(asset or 'first')}",
                game=game,
                source=source,
                asset=asset,
                pkg_name=pkg_name,
                pak_game=pak_game,
            )
        )

    for g, sdir in [
        ("unreal2", roots["unreal2"] / "StaticMeshes"),
        ("ut2004", roots["ut2004"] / "StaticMeshes"),
        ("uc2", roots["uc2"] / "StaticMeshes"),
    ]:
        if g not in games:
            continue
        if not sdir.exists():
            notes.append(f"{g}: missing {sdir}")
            continue
        pkgs = sorted({p for p in list(sdir.glob("*.usx")) + list(sdir.glob("*.USX"))})
        chosen = apply_tier(pkgs, tier, smoke_n=2, standard_n=12)

        def list_one(p: Path):
            return p, list_pkg_exports(cli, str(p))

        with ThreadPoolExecutor(max_workers=workers) as ex:
            for p, (rc, rows, err) in ex.map(list_one, chosen):
                if rc != 0:
                    notes.append(f"{g}/{p.name}: {err}")
                    continue
                sms = [obj for cls, obj in rows if cls == "StaticMesh"]
                if not sms:
                    notes.append(f"{g}/{p.name}: 0 StaticMesh exports (stub package)")
                    continue
                add_target(g, str(p), sms[0], p.stem)

    if "ut3" in games:
        u3 = roots["ut3"]
        if u3.exists():
            upks = sorted(
                {
                    p
                    for sub in ("Environments", "Pickups")
                    if (u3 / sub).exists()
                    for p in list((u3 / sub).glob("*.upk")) + list((u3 / sub).glob("*.UPK"))
                    if "_loc_" not in p.name.lower()
                }
            )
            chosen = apply_tier(upks, tier, smoke_n=2, standard_n=10)

            def list_u3(p: Path):
                return p, list_pkg_exports(cli, str(p))

            with ThreadPoolExecutor(max_workers=workers) as ex:
                for p, (rc, rows, err) in ex.map(list_u3, chosen):
                    if rc != 0:
                        continue
                    sms = [obj for cls, obj in rows if cls == "StaticMesh"]
                    if sms:
                        add_target("ut3", str(p), sms[0], p.stem)
        else:
            notes.append(f"ut3: missing {u3}")

    if "ut4" in games:
        if UT4_PAK.exists():
            cands = [
                p
                for p in sorted(list_ut4_pak(cli))
                if p.lower().endswith(".uasset")
                and ("/sm_" in p.lower() or "/staticmesh" in p.lower())
                and not any(x in p.lower() for x in ("material", "/m_", "/mi_", "/t_", "physics", "collision"))
            ]
            # Limit probing before verification
            probe_pool = apply_tier(cands, tier, smoke_n=3, standard_n=15) if tier != "full" else apply_tier(cands, "standard", standard_n=40)

            def list_u4(upath: str):
                return upath, list_pkg_exports(cli, upath, pak_game=str(UT4_PAK))

            with ThreadPoolExecutor(max_workers=workers) as ex:
                for upath, (rc, rows, _) in ex.map(list_u4, probe_pool):
                    if rc != 0:
                        continue
                    sms = [obj for cls, obj in rows if cls == "StaticMesh"]
                    if sms:
                        add_target("ut4", upath, sms[0], Path(upath).stem, pak_game=str(UT4_PAK))
        else:
            notes.append(f"ut4: missing {UT4_PAK}")

    return targets, notes


def convert_one_sm(cli: Path, target: StaticTarget, chunk_root: Path) -> dict:
    out_dir = chunk_root / target.id
    out_dir.mkdir(parents=True, exist_ok=True)
    args = []
    if target.pak_game:
        args.extend(["--game", target.pak_game])
    args.extend(["convert", target.source])
    if target.asset:
        args.extend(["--asset", target.asset])
    args.extend(["--to", "gltf", "-o", str(out_dir)])

    t0 = time.monotonic()
    rec = {
        "id": target.id,
        "game": target.game,
        "pkg": target.pkg_name,
        "asset": target.asset,
        "convert_ok": False,
        "gltf_path": None,
        "gltf_check": None,
        "blender_check": None,
        "error": None,
        "elapsed_s": 0.0,
    }
    try:
        r = run_cli(cli, args, timeout=60)
        if r.returncode != 0:
            rec["error"] = (r.stderr or r.stdout).strip()[-400:]
            rec["elapsed_s"] = round(time.monotonic() - t0, 2)
            return rec
        gltfs = sorted(out_dir.glob("*.gltf"))
        if not gltfs:
            rec["error"] = "exit 0 but no .gltf"
            rec["elapsed_s"] = round(time.monotonic() - t0, 2)
            return rec
        gcheck = validate_gltf(gltfs[0])
        rec["convert_ok"] = True
        rec["gltf_path"] = str(gltfs[0])
        rec["gltf_check"] = gcheck
        if not gcheck["valid"]:
            rec["error"] = "; ".join(gcheck["errors"])
    except Exception as exc:  # noqa: BLE001
        rec["error"] = str(exc)
    rec["elapsed_s"] = round(time.monotonic() - t0, 2)
    return rec


def run_downstream(
    cli: Path, targets: list[StaticTarget], results: list[dict], edir: Path, skip_blender: bool
) -> dict:
    e2e = {"export_mesh_fbx": [], "export_mesh_gltf": [], "print": [], "render": []}
    good_ids = {r["id"] for r in results if r["convert_ok"] and r["gltf_check"] and r["gltf_check"]["valid"]}
    by_id = {t.id: t for t in targets}
    seen: set[str] = set()
    edir.mkdir(parents=True, exist_ok=True)

    for tid in sorted(good_ids):
        t = by_id[tid]
        if t.game in seen:
            continue
        seen.add(t.game)
        tag = f"{t.game}_{safe_slug(t.pkg_name)}"

        # export-mesh gltf & ascii fbx (validated structurally; Blender 5.3 only imports binary FBX)
        if t.game in ("unreal2", "ut2004", "uc2"):
            fbx_out = edir / f"{tag}.fbx"
            rf = run_cli(cli, ["export-mesh", t.source, "-o", str(fbx_out)], timeout=60)
            fok, fdet = validate_fbx(fbx_out) if rf.returncode == 0 else (False, (rf.stderr or rf.stdout).strip()[-250:])
            e2e["export_mesh_fbx"].append({"id": tag, "game": t.game, "ok": fok, "detail": fdet, "path": str(fbx_out)})

            gltf_out = edir / f"{tag}_direct.gltf"
            rg = run_cli(cli, ["export-mesh", t.source, "-o", str(gltf_out)], timeout=60)
            gok = rg.returncode == 0 and validate_gltf(gltf_out)["valid"]
            e2e["export_mesh_gltf"].append({"game": t.game, "ok": gok, "detail": "ok" if gok else (rg.stderr or rg.stdout).strip()[-200:]})

        # print & render
        p_out = edir / f"{tag}.3mf"
        pargs = (["--game", t.pak_game] if t.pak_game else []) + ["print", t.source] + (["--asset", t.asset] if t.asset else []) + ["--longest", "100", "--base", "none", "-o", str(p_out)]
        rp = run_cli(cli, pargs, timeout=90)
        pok, pdet = validate_3mf(p_out) if rp.returncode == 0 else (False, (rp.stderr or rp.stdout).strip()[-250:])
        e2e["print"].append({"game": t.game, "asset": t.asset or t.pkg_name, "ok": pok, "detail": pdet})

        r_out = edir / f"{tag}.png"
        rargs = (["--game", t.pak_game] if t.pak_game else []) + ["render", t.source] + (["--asset", t.asset] if t.asset else []) + ["-o", str(r_out)]
        rr = run_cli(cli, rargs, timeout=90)
        rok = rr.returncode == 0 and r_out.exists() and r_out.stat().st_size > 1000
        e2e["render"].append({"game": t.game, "asset": t.asset or t.pkg_name, "ok": rok, "detail": "ok" if rok else (rr.stderr or rr.stdout).strip()[-250:]})

    return e2e


def run_suite(
    cli: Path = DEFAULT_CLI,
    tier: str = "standard",
    games: set[str] | None = None,
    workers: int = 8,
    blender_workers: int = 4,
    skip_blender: bool = False,
    keep_tmp: bool = False,
) -> dict:
    t0 = time.monotonic()
    games = games or set(STATIC_GAMES)
    work_root = REPO_ROOT / "work/_audit_tmp/static_meshes"
    shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True, exist_ok=True)

    print(f"[static_meshes:{tier}] Discovering static meshes across {sorted(games)}...", flush=True)
    targets, notes = discover_static_meshes(cli, games, tier, workers)
    print(f"[static_meshes:{tier}] Discovered {len(targets)} static meshes.", flush=True)

    results: list[dict] = []
    batch_size = 50
    for bi in range(0, len(targets), batch_size):
        chunk = targets[bi : bi + batch_size]
        chunk_root = work_root / f"chunk_{bi // batch_size:03d}"
        chunk_results: list[dict] = []
        with ThreadPoolExecutor(max_workers=workers) as ex:
            futs = [ex.submit(convert_one_sm, cli, t, chunk_root) for t in chunk]
            for fut in as_completed(futs):
                chunk_results.append(fut.result())
        if not skip_blender:
            b_queue = [
                {"id": r["id"], "gltf": r["gltf_path"], "expect_skin": False, "expect_anim": False}
                for r in chunk_results
                if r["convert_ok"] and r["gltf_path"] and r["gltf_check"] and r["gltf_check"]["valid"]
            ]
            bres = run_blender_batch(b_queue, chunk_root / "_blender", blender_workers=blender_workers)
            by_id = {r["id"]: r for r in chunk_results}
            for bid, brec in bres.items():
                by_id[bid]["blender_check"] = brec
        results.extend(chunk_results)
        if not keep_tmp:
            shutil.rmtree(chunk_root, ignore_errors=True)
        print(f"[static_meshes:{tier}] processed {min(bi + batch_size, len(targets))}/{len(targets)} ({time.monotonic()-t0:.1f}s)", flush=True)

    results.sort(key=lambda r: r["id"])
    e2e = run_downstream(cli, targets, results, work_root / "_downstream", skip_blender)

    by_game: dict[str, list[dict]] = {}
    for r in results:
        by_game.setdefault(r["game"], []).append(r)

    table = []
    for g, grp in sorted(by_game.items()):
        table.append({
            "game": g,
            "total": len(grp),
            "convert_ok": sum(1 for r in grp if r["convert_ok"]),
            "gltf_ok": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["valid"]),
            "blender_ok": "skipped" if skip_blender else sum(1 for r in grp if r["blender_check"] and r["blender_check"]["ok"]),
            "textured": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["images"] > 0),
        })

    failures = [
        r for r in results
        if not r["convert_ok"]
        or not (r["gltf_check"] and r["gltf_check"]["valid"])
        or (r["blender_check"] is not None and not r["blender_check"]["ok"])
    ]
    e2e_fails = [x for k in e2e.values() for x in k if not x["ok"]]

    summary = {
        "suite": "static_meshes",
        "tier": tier,
        "elapsed_s": round(time.monotonic() - t0, 1),
        "total": len(results),
        "passed": len(results) - len(failures),
        "unexpected_failures": len(failures) + len(e2e_fails),
        "table": table,
    }

    lines = [
        f"# Static Meshes End-to-End Audit Report (`{tier}`)",
        "",
        f"Elapsed: `{summary['elapsed_s']}s`  |  Unexpected failures: `{summary['unexpected_failures']}`",
        "",
        "| Game | Discovered | Convert OK | glTF Valid | Blender OK | Textured |",
        "| --- | ---: | ---: | ---: | ---: | ---: |",
    ]
    for row in table:
        lines.append(f"| {row['game']} | {row['total']} | {row['convert_ok']} | {row['gltf_ok']} | {row['blender_ok']} | {row['textured']} |")
    lines.extend(["", "## Downstream E2E"])
    for k, items in e2e.items():
        lines.append(f"### `{k}` ({sum(1 for x in items if x['ok'])}/{len(items)} passed)")
        for x in items:
            lines.append(f"- **{x['game']}**: {'PASS' if x['ok'] else 'FAIL: ' + str(x['detail'])}")
    lines.extend(["", f"## Failures ({len(failures)})"])
    for f in failures[:80]:
        lines.append(f"- `{f['game']}` `{f['pkg']}` / `{f['asset']}`: {f['error'] or f['blender_check']}")
    if notes:
        lines.extend(["", "## Discovery Notes", *[f"- {n}" for n in notes[:40]]])

    write_suite_report("static-meshes", summary, "\n".join(lines) + "\n", {"e2e": e2e, "results": results, "notes": notes})
    if not keep_tmp:
        shutil.rmtree(work_root, ignore_errors=True)
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="standard")
    ap.add_argument("--games", default=",".join(STATIC_GAMES))
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--blender-workers", type=int, default=4)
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
        keep_tmp=args.keep_tmp,
    )
    print(f"[static_meshes:{args.tier}] done in {s['elapsed_s']}s: {s['passed']}/{s['total']} passed, {s['unexpected_failures']} unexpected failures", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
