#!/usr/bin/env python3
"""End-to-end audit of Texture extraction (`.utx`, `.upk`, `.uasset`, PNG/TGA/EXR, mips)."""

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
    run_cli,
    safe_slug,
    validate_image_file,
    write_suite_report,
)


@dataclass
class TexTarget:
    id: str
    game: str
    source: str
    pkg_name: str
    pak_game: str | None = None


def discover_texture_packages(
    cli: Path, games: set[str], tier: str, all_ut2004: bool = False
) -> tuple[list[TexTarget], list[str]]:
    roots = game_roots()
    targets: list[TexTarget] = []
    notes: list[str] = []

    def add_pkgs(game: str, paths: list[tuple[str, str | None]], std_n: int, full_cap: int | None = None):
        if tier == "full" and full_cap is not None:
            chosen = apply_tier(paths, "standard", standard_n=full_cap)
        else:
            chosen = apply_tier(paths, tier, smoke_n=2, standard_n=std_n)
        for src, pak in chosen:
            nm = Path(src).stem
            targets.append(
                TexTarget(
                    id=f"{game}__{len(targets):04d}__{safe_slug(nm)}",
                    game=game,
                    source=src,
                    pkg_name=nm,
                    pak_game=pak,
                )
            )

    for g, tdir, pat, cap in [
        ("unreal_gold", find_ci_subdir(roots["unreal_gold"], "Textures"), "*.utx", None),
        ("ut99", find_ci_subdir(roots["ut99"], "Textures"), "*.utx", None),
        ("unreal2", find_ci_subdir(roots["unreal2"], "Textures"), "*.utx", None),
        ("ut2004", find_ci_subdir(roots["ut2004"], "Textures"), "*.utx", None if all_ut2004 else 60),
        ("uc2", find_ci_subdir(roots["uc2"], "Textures"), "*.utx", None),
    ]:
        if g not in games:
            continue
        if not tdir.exists():
            notes.append(f"{g}: missing {tdir}")
            continue
        found = sorted({(str(p), None) for p in list(tdir.glob(pat)) + list(tdir.glob(pat.upper()))})
        add_pkgs(g, found, std_n=10, full_cap=cap)

    if "ut3" in games:
        u3 = roots["ut3"]
        if u3.exists():
            upks = sorted(
                {
                    (str(p), None)
                    for sub in ("Textures", "Characters", "Weapons")
                    if (u3 / sub).exists()
                    for p in list((u3 / sub).glob("*.upk")) + list((u3 / sub).glob("*.UPK"))
                    if "_loc_" not in p.name.lower() and not p.name.endswith(("_SF.upk", "_FaceFX.upk"))
                }
            )
            add_pkgs("ut3", upks, std_n=8, full_cap=25)
        else:
            notes.append(f"ut3: missing {u3}")

    if "ut4" in games:
        if UT4_PAK.exists():
            tex_uassets = [
                (p, str(UT4_PAK))
                for p in sorted(list_ut4_pak(cli))
                if p.lower().endswith(".uasset") and "/t_" in p.lower()
            ]
            add_pkgs("ut4", tex_uassets, std_n=10, full_cap=50)
        else:
            notes.append(f"ut4: missing {UT4_PAK}")

    return targets, notes


def export_pkg_textures(cli: Path, target: TexTarget, work_root: Path) -> dict:
    out_dir = work_root / target.id
    out_dir.mkdir(parents=True, exist_ok=True)
    args = (["--game", target.pak_game] if target.pak_game else []) + [
        "export-texture",
        "--all",
        target.source,
        "-o",
        str(out_dir),
    ]
    rec = {
        "id": target.id,
        "game": target.game,
        "pkg": target.pkg_name,
        "ok": False,
        "no_bitmaps": False,
        "exported": 0,
        "valid_images": 0,
        "sample_file": None,
        "error": None,
    }
    try:
        r = run_cli(cli, args, timeout=60)
        if r.returncode != 0:
            err = (r.stderr or r.stdout).strip()[-300:]
            low_err = err.lower()
            if any(
                k in low_err
                for k in (
                    "no texture",
                    "material-only",
                    "runtime effect textures",
                    "no stored pixel data",
                    "only material wrappers",
                )
            ):
                rec["no_bitmaps"] = True
                rec["ok"] = True
            else:
                rec["error"] = err
            return rec
        imgs = sorted(p for p in out_dir.iterdir() if p.is_file() and p.suffix.lower() == ".png")
        rec["exported"] = len(imgs)
        if not imgs:
            rec["no_bitmaps"] = True
            rec["ok"] = True
            return rec
        bad = []
        for ip in imgs:
            vok, det = validate_image_file(ip)
            if vok:
                rec["valid_images"] += 1
            else:
                bad.append(f"{ip.name}: {det}")
        rec["sample_file"] = imgs[0].stem
        rec["ok"] = len(bad) == 0
        if bad:
            rec["error"] = "; ".join(bad[:3])
    except Exception as exc:  # noqa: BLE001
        rec["error"] = str(exc)
    return rec


def run_format_matrix(cli: Path, targets: list[TexTarget], results: list[dict], edir: Path) -> list[dict]:
    edir.mkdir(parents=True, exist_ok=True)
    by_id = {t.id: t for t in targets}
    seen_gens = set()
    checks = []
    # Pick 1 UE1 (ut99/unreal_gold), 1 UE2 (ut2004), 1 UT3, 1 UT4
    wanted_order = ("ut99", "ut2004", "ut3", "ut4")
    for g in wanted_order:
        hit = next((r for r in results if r["game"] == g and r["valid_images"] > 0 and r["sample_file"]), None)
        if not hit:
            continue
        t = by_id[hit["id"]]
        seen_gens.add(g)
        for ext in ("png", "tga", "exr"):
            out_p = edir / f"{g}_{safe_slug(hit['sample_file'])}.{ext}"
            args = (["--game", t.pak_game] if t.pak_game else []) + [
                "export-texture",
                t.source,
                hit["sample_file"],
                "-o",
                str(out_p),
            ]
            r = run_cli(cli, args, timeout=30)
            ok, det = validate_image_file(out_p) if r.returncode == 0 else (False, (r.stderr or r.stdout).strip()[-200:])
            checks.append({"game": g, "format": ext, "ok": ok, "detail": det})
        # Also mip 1 test
        mip_p = edir / f"{g}_{safe_slug(hit['sample_file'])}_mip1.png"
        margs = (["--game", t.pak_game] if t.pak_game else []) + [
            "export-texture",
            "--mip",
            "1",
            t.source,
            hit["sample_file"],
            "-o",
            str(mip_p),
        ]
        rm = run_cli(cli, margs, timeout=30)
        mok, mdet = validate_image_file(mip_p) if rm.returncode == 0 else (False, (rm.stderr or rm.stdout).strip()[-200:])
        checks.append({"game": g, "format": "png_mip1", "ok": mok, "detail": mdet})
    return checks


def run_suite(
    cli: Path = DEFAULT_CLI,
    tier: str = "standard",
    games: set[str] | None = None,
    workers: int = 8,
    all_ut2004: bool = False,
    keep_tmp: bool = False,
) -> dict:
    t0 = time.monotonic()
    games = games or set(ALL_GAMES)
    work_root = REPO_ROOT / "work/_audit_tmp/textures"
    shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True, exist_ok=True)

    print(f"[textures:{tier}] Discovering texture packages across {sorted(games)}...", flush=True)
    targets, notes = discover_texture_packages(cli, games, tier, all_ut2004=all_ut2004)
    print(f"[textures:{tier}] Discovered {len(targets)} texture packages.", flush=True)

    results: list[dict] = []
    with ThreadPoolExecutor(max_workers=workers) as ex:
        futs = [ex.submit(export_pkg_textures, cli, t, work_root) for t in targets]
        for i, fut in enumerate(as_completed(futs), 1):
            results.append(fut.result())
            if i % 40 == 0 or i == len(targets):
                print(f"[textures:{tier}] processed {i}/{len(targets)} ({time.monotonic()-t0:.1f}s)", flush=True)

    results.sort(key=lambda r: r["id"])
    fmt_checks = run_format_matrix(cli, targets, results, work_root / "_formats")
    if not keep_tmp:
        shutil.rmtree(work_root, ignore_errors=True)

    by_game: dict[str, list[dict]] = {}
    for r in results:
        by_game.setdefault(r["game"], []).append(r)

    table = []
    for g, grp in sorted(by_game.items()):
        table.append({
            "game": g,
            "packages": len(grp),
            "ok": sum(1 for r in grp if r["ok"]),
            "images": sum(r["valid_images"] for r in grp),
            "material_only": sum(1 for r in grp if r["no_bitmaps"]),
        })

    failures = [r for r in results if not r["ok"]]
    fmt_fails = [c for c in fmt_checks if not c["ok"]]
    summary = {
        "suite": "textures",
        "tier": tier,
        "elapsed_s": round(time.monotonic() - t0, 1),
        "total": len(results),
        "total_images": sum(r["valid_images"] for r in results),
        "passed": len(results) - len(failures),
        "unexpected_failures": len(failures) + len(fmt_fails),
        "table": table,
    }

    lines = [
        f"# Textures End-to-End Audit Report (`{tier}`)",
        "",
        f"Elapsed: `{summary['elapsed_s']}s`  |  Total validated PNGs: `{summary['total_images']}`  |  Unexpected failures: `{summary['unexpected_failures']}`",
        "",
        "| Game | Packages | Passed | Valid PNGs | Material-Only Stubs |",
        "| --- | ---: | ---: | ---: | ---: |",
    ]
    for row in table:
        lines.append(f"| {row['game']} | {row['packages']} | {row['ok']} | {row['images']} | {row['material_only']} |")
    lines.extend(["", f"## Format & Mip Matrix ({sum(1 for c in fmt_checks if c['ok'])}/{len(fmt_checks)} passed)"])
    for c in fmt_checks:
        lines.append(f"- **{c['game']} / {c['format']}**: {'PASS' if c['ok'] else 'FAIL'} ({c['detail']})")
    lines.extend(["", f"## Failures ({len(failures)})"])
    for f in failures[:80]:
        lines.append(f"- `{f['game']}` `{f['pkg']}`: {f['error']}")
    if notes:
        lines.extend(["", "## Notes", *[f"- {n}" for n in notes]])

    write_suite_report("textures", summary, "\n".join(lines) + "\n", {"format_matrix": fmt_checks, "results": results, "notes": notes})
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="standard")
    ap.add_argument("--games", default=",".join(ALL_GAMES))
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--all-ut2004", action="store_true")
    ap.add_argument("--keep-tmp", action="store_true")
    args = ap.parse_args()

    games = {g.strip().lower() for g in args.games.split(",") if g.strip()}
    s = run_suite(
        cli=args.cli,
        tier=args.tier,
        games=games,
        workers=args.workers,
        all_ut2004=args.all_ut2004,
        keep_tmp=args.keep_tmp,
    )
    print(f"[textures:{args.tier}] done in {s['elapsed_s']}s: {s['passed']}/{s['total']} pkgs ({s['total_images']} images), {s['unexpected_failures']} unexpected failures", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
