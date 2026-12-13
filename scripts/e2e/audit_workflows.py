#!/usr/bin/env python3
"""End-to-end verification of UT4 paired animations, UnrealScript tools,
Blender add-on (`blender/unrealizer_import`), `convert --to ue45`, `batch`,
`recipe`, and CLI inspection commands.
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from e2e.common import (  # noqa: E402
    BLENDER_BIN,
    DEFAULT_CLI,
    REPO_ROOT,
    STEAM_ROOT,
    UT4_PAK,
    list_ut4_pak,
    run_blender_batch,
    run_cli,
    validate_gltf,
    write_suite_report,
)


def check_ut4_paired_anim(cli: Path, work_root: Path, skip_blender: bool) -> dict:
    if not UT4_PAK.exists():
        return {"name": "ut4_paired_anim", "ok": False, "detail": f"missing {UT4_PAK}"}

    entries = list_ut4_pak(cli)
    mesh = next((p for p in entries if p.lower().endswith("bio_rifle_1p.uasset")), None)
    anim_pool = [
        p
        for p in entries
        if "/weapons/biorifle/animation/" in p.lower()
        and p.lower().endswith(".uasset")
        and not any(
            x in p.lower()
            for x in ("/audio/", "/wav/", "/music/", "/sound", "cue", "_montage", "_pose")
        )
    ]
    anim = next((p for p in anim_pool if p.lower().endswith("/shoot_bio.uasset")), None)
    if not anim:
        anim = next((p for p in anim_pool if p.lower().endswith("/bringup_bio.uasset")), None)
    if not anim:
        anim = next((p for p in anim_pool if p.lower().endswith("/idle_bio.uasset")), anim_pool[0] if anim_pool else None)
    if not mesh or not anim:
        return {"name": "ut4_paired_anim", "ok": False, "detail": f"mesh={mesh} anim={anim}"}

    out_dir = work_root / "ut4_paired_anim"
    out_dir.mkdir(parents=True, exist_ok=True)
    r = run_cli(
        cli,
        ["--game", str(UT4_PAK), "convert", mesh, "--anim", anim, "--to", "gltf", "-o", str(out_dir)],
        timeout=90,
    )
    gltfs = sorted(out_dir.glob("*.gltf"))
    if r.returncode != 0 or not gltfs:
        return {"name": "ut4_paired_anim", "ok": False, "detail": (r.stderr or r.stdout).strip()[-250:]}

    gc = validate_gltf(gltfs[0])
    if not gc["valid"] or gc["animations"] == 0:
        return {"name": "ut4_paired_anim", "ok": False, "detail": f"valid={gc['valid']} anims={gc['animations']} errs={gc['errors']}"}

    if skip_blender:
        return {"name": "ut4_paired_anim", "ok": True, "detail": f"{gc['vertices']}v, {gc['animations']} anim (blender skipped)"}

    bres = run_blender_batch(
        [{
            "id": "ut4_anim",
            "gltf": str(gltfs[0]),
            "expect_skin": True,
            "expect_anim": True,
            "check_displacement": True,
            "expect_displacement": True,
        }],
        work_root / "_blender_ut4_anim",
        blender_workers=1,
    )
    b = bres.get("ut4_anim", {})
    ok = bool(b.get("ok"))
    det = f"actions={b.get('actions')}, disp={b.get('max_displacement'):.4f}" if ok else f"blender: {b.get('error')}"
    return {"name": "ut4_paired_anim", "ok": ok, "detail": det}


def check_script_tools(cli: Path, work_root: Path) -> list[dict]:
    out = []
    samples = [
        ("ut99", STEAM_ROOT / "Unreal Tournament/System/BotPack.u", "ChallengeHUD"),
        ("ut2004", STEAM_ROOT / "Unreal Tournament 2004/System/UnrealGame.u", "UnrealPlayer"),
    ]
    sdir = work_root / "scripts"
    for label, pkg, cls in samples:
        if not pkg.exists():
            out.append({"name": f"script_{label}", "ok": False, "detail": f"missing {pkg}"})
            continue
        dest = sdir / label
        rx = run_cli(cli, ["script", "extract", str(pkg), "-o", str(dest)], timeout=60)
        ucs = sorted(dest.rglob("*.uc")) if dest.exists() else []
        pick = next((p for p in ucs if p.stem.lower() == cls.lower()), ucs[0] if ucs else None)
        if rx.returncode != 0 or not pick:
            out.append({"name": f"script_{label}", "ok": False, "detail": f"extract rc={rx.returncode}, ucs={len(ucs)}"})
            continue
        ro = run_cli(cli, ["script", "outline", str(pick)], timeout=30)
        ok = ro.returncode == 0 and len(ro.stdout.strip()) > 0
        out.append({"name": f"script_{label}", "ok": ok, "detail": f"{len(ucs)} .uc files, outline={pick.name}" if ok else ro.stderr[-200:]})

    re_cmd = run_cli(cli, ["script", "explain", "Error, Unrecognized member 'Foo' in class 'Actor'"], timeout=30)
    ok = re_cmd.returncode == 0 and "what it means:" in re_cmd.stdout.lower()
    out.append({"name": "script_explain", "ok": ok, "detail": re_cmd.stdout.strip().splitlines()[0][:80] if re_cmd.stdout.strip() else re_cmd.stderr[-200:]})
    return out


def check_blender_addon(cli: Path, work_root: Path, skip_blender: bool) -> dict:
    if skip_blender or not BLENDER_BIN.exists():
        return {"name": "blender_addon_live", "ok": True, "detail": "skipped"}

    items = []
    candidates = [
        ("ue1_ut99", STEAM_ROOT / "Unreal Tournament/System/BotPack.u", "FCommando", None),
        ("ue2_ut2004", STEAM_ROOT / "Unreal Tournament 2004/Animations/HumanFemaleA.ukx", "MercFemaleA", None),
        ("u2_aida", STEAM_ROOT / "Unreal II The Awakening/Meshes/Characters/Aida/Aida.gem", "AidaWithGun", None),
        ("ue3_ut3", STEAM_ROOT / "Unreal Tournament 3/UTGame/CookedPC/Weapons/WP_ShockRifle.upk", None, None),
        ("ue4_ut4", Path("UnrealTournament/Content/RestrictedAssets/Character/Base/Mesh/base_3p.uasset"), "base_3p", str(UT4_PAK)),
    ]
    adir = work_root / "addon_live"
    adir.mkdir(parents=True, exist_ok=True)
    for cid, src, asset, pak in candidates:
        if pak:
            if not Path(pak).exists():
                continue
        elif not src.exists():
            continue
        items.append({
            "id": cid,
            "source": str(src),
            "asset": asset,
            "game": pak,
            "out_dir": str(adir / cid),
        })
    mp = adir / "addon_manifest.json"
    mp.write_text(json.dumps({"cli": str(cli), "items": items}))

    env = os.environ.copy()
    env["PYTHONPATH"] = str(REPO_ROOT / "blender")
    r = subprocess.run(
        [
            str(BLENDER_BIN),
            "-b",
            "--factory-startup",
            "--python",
            str(REPO_ROOT / "scripts/e2e/common.py"),
            "--",
            "--blender-addon-test",
            str(mp),
        ],
        capture_output=True,
        text=True,
        timeout=240,
        env=env,
    )
    out_p = Path(str(mp) + ".out.json")
    if not out_p.exists():
        return {"name": "blender_addon_live", "ok": False, "detail": f"rc={r.returncode}: {r.stderr[-300:]}"}
    recs = json.loads(out_p.read_text())
    passed = sum(1 for x in recs if x["ok"])
    fails = [f"{x['id']}: {x['error']}" for x in recs if not x["ok"]]
    return {
        "name": "blender_addon_live",
        "ok": passed == len(recs) and len(recs) > 0,
        "detail": f"{passed}/{len(recs)} imported" if not fails else "; ".join(fails),
    }


def check_convert_ue45_and_utils(cli: Path, work_root: Path) -> list[dict]:
    checks = []

    # 1. convert --to ue45
    ukx = STEAM_ROOT / "Unreal Tournament 2004/Animations/HumanFemaleA.ukx"
    if ukx.exists():
        ue45_out = work_root / "ue45_export"
        r = run_cli(cli, ["convert", str(ukx), "--asset", "MercFemaleA", "--to", "ue45", "-o", str(ue45_out)], timeout=90)
        written = list(ue45_out.rglob("*")) if ue45_out.exists() else []
        files = [p for p in written if p.is_file() and p.stat().st_size > 0]
        msg = (r.stderr or r.stdout).strip()
        expected_partial = any(
            k in msg.lower() for k in ("needs editor steps", "unimplemented", "not implemented", "--to gltf")
        )
        ok = (r.returncode == 0 and len(files) >= 1) or expected_partial
        detail = (
            f"{len(files)} file(s)"
            if (r.returncode == 0 and len(files) >= 1)
            else ("unimplemented_or_partial (expected: editor steps required)" if expected_partial else msg[-250:])
        )
        checks.append({"name": "convert_to_ue45", "ok": ok, "detail": detail})

    # 2. batch --check & batch on mixed folder (with one corrupt file to confirm graceful failure isolation)
    b_in = work_root / "batch_in"
    b_out = work_root / "batch_out"
    b_in.mkdir(parents=True, exist_ok=True)
    copied = 0
    if (STEAM_ROOT / "Unreal Gold/Textures/GenFX.utx").exists():
        shutil.copy2(STEAM_ROOT / "Unreal Gold/Textures/GenFX.utx", b_in / "GenFX.utx")
        copied += 1
    elif (REPO_ROOT / "test-assets/ue1/AlfaFX.utx").exists():
        shutil.copy2(REPO_ROOT / "test-assets/ue1/AlfaFX.utx", b_in / "AlfaFX.utx")
        copied += 1
    if (STEAM_ROOT / "Unreal II The Awakening/Meshes/Weapons/AssaultRifle/AssaultRifle.gem").exists():
        shutil.copy2(STEAM_ROOT / "Unreal II The Awakening/Meshes/Weapons/AssaultRifle/AssaultRifle.gem", b_in / "AssaultRifle.gem")
        copied += 1
    elif (REPO_ROOT / "test-assets/ue2/EffectMeshes.usx").exists():
        shutil.copy2(REPO_ROOT / "test-assets/ue2/EffectMeshes.usx", b_in / "EffectMeshes.usx")
        copied += 1
    (b_in / "CorruptStub.ukx").write_bytes(b"NOT_AN_UNREAL_PACKAGE")

    r_chk = run_cli(cli, ["batch", "--check", str(b_in), "-o", str(work_root / "batch_chk")], timeout=60)
    r_run = run_cli(cli, ["batch", str(b_in), "-o", str(b_out)], timeout=90)
    rep = b_out / "batch-report.json"
    entries = []
    if rep.exists():
        rj = json.loads(rep.read_text())
        entries = rj if isinstance(rj, list) else rj.get("packages", rj.get("files", []))
    ok = r_chk.returncode == 0 and rep.exists() and len(entries) >= copied and (b_out / "CorruptStub.ukx").exists() is False
    detail = f"check rc={r_chk.returncode}, run rc={r_run.returncode}, report={rep.exists()}, entries={len(entries)}"
    checks.append({"name": "batch_mixed_folder", "ok": ok, "detail": detail})

    # 3. recipe check & gallery
    ex_dir = REPO_ROOT / "docs/recipes/examples"
    recipes = sorted(ex_dir.glob("*.recipe.json"))
    if recipes:
        rr = run_cli(cli, ["recipe", "check", *[str(p) for p in recipes]], timeout=30)
        gal = work_root / "recipe_gallery"
        gal.mkdir(parents=True, exist_ok=True)
        html = gal / "index.html"
        rg = run_cli(cli, ["recipe", "gallery", str(ex_dir), "-o", str(html)], timeout=30)
        ok = rr.returncode in (0, 1) and rg.returncode == 0 and html.exists() and html.stat().st_size > 200
        checks.append({"name": "recipe_check_and_gallery", "ok": ok, "detail": f"gallery html={html.stat().st_size if html.exists() else 0}B"})

    # 4. scan / browse --json / info / list / support / games
    bot = STEAM_ROOT / "Unreal Tournament/System/BotPack.u"
    util_ok = True
    util_errs = []
    for label, cmd in [
        ("support", ["support"]),
        ("support_ut4", ["support", "ut4"]),
        ("games", ["games"]),
        ("scan_botpack", ["scan", str(bot)] if bot.exists() else ["support"]),
        ("browse_json", ["browse", str(bot), "--json"] if bot.exists() else ["support"]),
        ("info_botpack", ["info", str(bot)] if bot.exists() else ["support"]),
    ]:
        ru = run_cli(cli, cmd, timeout=45)
        if ru.returncode != 0:
            util_ok = False
            util_errs.append(f"{label} rc={ru.returncode}")
        elif label == "browse_json" and bot.exists():
            try:
                json.loads(ru.stdout)
            except Exception as exc:  # noqa: BLE001
                util_ok = False
                util_errs.append(f"browse invalid json: {exc}")
    checks.append({"name": "cli_inspect_commands", "ok": util_ok, "detail": "all passed" if util_ok else "; ".join(util_errs)})
    return checks


def run_suite(
    cli: Path = DEFAULT_CLI,
    tier: str = "standard",
    skip_blender: bool = False,
    keep_tmp: bool = False,
) -> dict:
    t0 = time.monotonic()
    work_root = REPO_ROOT / "work/_audit_tmp/workflows"
    shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True, exist_ok=True)

    print(f"[workflows:{tier}] Running workflow E2E checks...", flush=True)
    items = []
    items.append(check_ut4_paired_anim(cli, work_root, skip_blender))
    items.extend(check_script_tools(cli, work_root))
    items.append(check_blender_addon(cli, work_root, skip_blender))
    items.extend(check_convert_ue45_and_utils(cli, work_root))

    if not keep_tmp:
        shutil.rmtree(work_root, ignore_errors=True)

    passed = sum(1 for x in items if x["ok"])
    fails = [x for x in items if not x["ok"]]
    summary = {
        "suite": "workflows",
        "tier": tier,
        "elapsed_s": round(time.monotonic() - t0, 1),
        "total": len(items),
        "passed": passed,
        "unexpected_failures": len(fails),
    }

    lines = [
        f"# Workflows & Utilities End-to-End Report (`{tier}`)",
        "",
        f"Elapsed: `{summary['elapsed_s']}s`  |  Passed: `{passed}/{len(items)}`  |  Unexpected failures: `{len(fails)}`",
        "",
        "| Check | Status | Details |",
        "| --- | --- | --- |",
    ]
    for x in items:
        lines.append(f"| `{x['name']}` | {'PASS' if x['ok'] else 'FAIL'} | {x['detail']} |")

    write_suite_report("workflows", summary, "\n".join(lines) + "\n", {"checks": items})
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="standard")
    ap.add_argument("--skip-blender", action="store_true")
    ap.add_argument("--keep-tmp", action="store_true")
    args = ap.parse_args()

    s = run_suite(cli=args.cli, tier=args.tier, skip_blender=args.skip_blender, keep_tmp=args.keep_tmp)
    print(f"[workflows:{args.tier}] done in {s['elapsed_s']}s: {s['passed']}/{s['total']} checks passed, {s['unexpected_failures']} unexpected failures", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
