#!/usr/bin/env python3
"""Permanent 100% cross-game UT2004 character parity & visual regression gate.

Discovers UT99, UC2, and UT3 character rosters, ports/compiles/verifies every
playable fighter into a clean UT2004 sandbox, verifies `#exec MESH ATTACHNAME`
`ut_righthand` / `righthand` tags, runs `u2_frame_audit` frame-by-frame across
all slots/frames, renders 360-degree and 12-animation contact sheets, and
checks every rendered frame automatically for blanks, explosions, or flat
untextured meshes.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

from PIL import Image, ImageDraw

REPO = Path(__file__).resolve().parent.parent
DEFAULT_BIN = REPO / "target/release/unrealizer"
DEFAULT_SANDBOX = REPO / ".unrealizer-scratch/parity-gate-sb"
DEFAULT_AUDIT_BIN = REPO / "target/release/examples/u2_frame_audit"

DEFAULT_UT2004 = Path.home() / ".local/share/Steam/steamapps/common/Unreal Tournament 2004"
DEFAULT_UT99 = Path.home() / ".local/share/Steam/steamapps/common/Unreal Tournament/System"
DEFAULT_UC2 = Path(os.environ["UNREALIZER_UC2_DIR"]) if os.environ.get("UNREALIZER_UC2_DIR") else None
DEFAULT_UT3 = Path.home() / ".local/share/Steam/steamapps/common/Unreal Tournament 3/UTGame/CookedPC/Characters"

# Non-biped background/placeholder assets present inside character packages:
# tested for clean non-crashing compile, excluded from 50-fighter biped strict gate.
NON_BIPED_PROPS = {"UC2LiandriSB", "UT3MiningBotSB"}

ANGLES: list[tuple[str, float, float]] = [
    ("0 Front", 0.0, 0.0),
    ("45 FR", 45.0, 0.0),
    ("90 Right", 90.0, 0.0),
    ("135 BR", 135.0, 0.0),
    ("180 Back", 180.0, 0.0),
    ("225 BL", 225.0, 0.0),
    ("270 Left", 270.0, 0.0),
    ("315 FL", 315.0, 0.0),
]

ANIMS: list[tuple[str, str, float]] = [
    ("Idle_Rest", "Idle_Rest", 0.0),
    ("Idle_Rifle", "Idle_Rifle", 0.0),
    ("Rifle_Burst", "Rifle_Burst", 0.0),
    ("RunF", "RunF", 0.0),
    ("RunB", "RunB", 0.0),
    ("RunL", "RunL", 0.0),
    ("RunR", "RunR", 0.0),
    ("WalkF", "WalkF", 0.0),
    ("Crouch", "Crouch", 0.0),
    ("Jump_Mid", "Jump_Mid", 0.0),
    ("SwimF", "SwimF", 0.0),
    ("Vehicle", "Vehicle_Driving", 0.0),
]


def safe_ident(s: str) -> str:
    return re.sub(r"[^A-Za-z0-9]", "", s)


def run_cmd(cmd: list[str], timeout: int) -> tuple[int, str, str]:
    try:
        res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        return res.returncode, res.stdout, res.stderr
    except subprocess.TimeoutExpired:
        return 124, "", f"timeout after {timeout}s"


def list_skeletal_meshes(bin_path: Path, pkg: Path) -> list[str]:
    rc, out, err = run_cmd([str(bin_path), "--json", "list", str(pkg)], 120)
    if rc != 0:
        raise RuntimeError(f"list failed on {pkg}: {err.strip()}")
    data = json.loads(out)
    exports = data.get("exports", []) if isinstance(data, dict) else data
    return [
        e["object"]
        for e in exports
        if isinstance(e, dict) and e.get("class") == "SkeletalMesh" and e.get("object")
    ]


def discover_rosters(
    bin_path: Path, ut99_dir: Path, uc2_dir: Path, ut3_dir: Path
) -> tuple[list[dict], list[dict]]:
    cases: list[dict] = []
    skipped: list[dict] = []

    if ut99_dir.is_dir():
        ut99_defs = [
            ("BotPack.u", ["Soldier", "Commando", "SGirl", "FCommando", "Boss"]),
            ("epiccustommodels.u", ["TCowMesh", "tnalimesh", "TSkM"]),
            ("UnrealShare.u", ["Male3", "Female1"]),
            ("UnrealI.u", ["Male1", "Male2", "Female2"]),
        ]
        for pkg_name, meshes in ut99_defs:
            pkg = ut99_dir / pkg_name
            if not pkg.is_file():
                continue
            for mesh in meshes:
                cases.append({
                    "game": "ut99",
                    "from": "ut99",
                    "name": f"UT99{safe_ident(mesh)}SB",
                    "source": str(pkg),
                    "asset": mesh,
                    "anim_pkgs": [],
                })

    if uc2_dir is not None and uc2_dir.is_dir():
        for fname in ("K_Male.ukx", "K_Female.ukx", "K_Liandri.ukx", "K_Nali.ukx", "K_Skaarj.ukx"):
            pkg = uc2_dir / fname
            if not pkg.is_file():
                continue
            for m in list_skeletal_meshes(bin_path, pkg):
                if m.lower().endswith("_body"):
                    base = re.sub(r"_(?:Body|body)$", "", m)
                    cases.append({
                        "game": "uc2",
                        "from": "uc2",
                        "name": f"UC2{safe_ident(base)}SB",
                        "source": str(pkg),
                        "asset": m,
                        "anim_pkgs": [],
                    })
                else:
                    skipped.append({"game": "uc2", "pkg": fname, "mesh": m, "reason": "part/head/effect"})

    if ut3_dir.is_dir():
        skip_pkg = ("_SF", "Arms", "Headshot", "Gibs", "Gore", "Skeletons", "CH_All", "CH_Anim", "FaceFX")
        mod_tokens = (
            "_arms", "_boots", "_head", "_torso", "_thighs", "_helmet",
            "_halfhelmet", "_facemask", "_goggle", "_lshopad", "_rshopad",
            "_neckstump", "_kneepad", "fhelmet",
        )
        for pkg in sorted(ut3_dir.glob("*.upk")):
            if any(s in pkg.name for s in skip_pkg):
                continue
            for m in list_skeletal_meshes(bin_path, pkg):
                ml = m.lower()
                if any(tok in ml for tok in mod_tokens):
                    skipped.append({"game": "ut3", "pkg": pkg.name, "mesh": m, "reason": "modular_piece"})
                    continue
                short = safe_ident(m.removeprefix("SK_CH_"))
                if len(f"UT3{short}SB") > 32:
                    short = short.replace("TwinSouls", "TS").replace("TwinSould", "TS").replace("Cine", "Cin")
                if "krall" in ml or "krall" in pkg.name.lower():
                    anim_pkgs = [str(ut3_dir / "CH_AnimKrall.upk")]
                elif "corrupt" in pkg.name.lower() or "welding" in ml or "miningbot" in ml:
                    anim_pkgs = [str(ut3_dir / "CH_AnimCorrupt.upk"), str(ut3_dir / "CH_AnimHuman.upk")]
                else:
                    anim_pkgs = [str(ut3_dir / "CH_AnimHuman.upk")]
                cases.append({
                    "game": "ut3",
                    "from": "ut3",
                    "name": f"UT3{short}SB",
                    "source": str(pkg),
                    "asset": m,
                    "anim_pkgs": [ap for ap in anim_pkgs if Path(ap).is_file()],
                })

    return cases, skipped


def prepare_sandbox(ut2004_root: Path, sandbox: Path) -> None:
    live, dest = ut2004_root.resolve(), sandbox.resolve()
    if dest.is_relative_to(live) or live.is_relative_to(dest) or sandbox.is_symlink():
        raise SystemExit(f"Refusing unsafe sandbox path: {sandbox}")
    marker = sandbox / ".unrealizer_parity_gate"
    if sandbox.exists():
        if dest != DEFAULT_SANDBOX.resolve() and any(sandbox.iterdir()) and not marker.is_file():
            raise SystemExit(f"Refusing to wipe an unmarked directory: {sandbox}")
        shutil.rmtree(sandbox)
    res = subprocess.run(
        ["bash", str(REPO / "scripts/make_ut2004_sandbox.sh"), str(ut2004_root), str(sandbox)],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
        raise RuntimeError(f"make_ut2004_sandbox.sh failed:\n{res.stdout}\n{res.stderr}")
    marker.touch()


def check_righthand_uc(sandbox: Path, pkg_name: str) -> bool:
    uc = sandbox / pkg_name / "Classes" / f"{pkg_name}.uc"
    if not uc.is_file():
        return False
    text = uc.read_text(errors="replace")
    return (
        "#exec MESH ATTACHNAME" in text
        and 'BONE="ut_righthand"' in text
        and 'TAG="righthand"' in text
    )


def cam_pos(center: list[float], dist: float, yaw_deg: float, pitch_deg: float) -> list[float]:
    y = math.radians(yaw_deg)
    p = math.radians(pitch_deg)
    cp = math.cos(p)
    return [
        center[0] + dist * cp * math.cos(y),
        center[1] + dist * cp * math.sin(y),
        center[2] + dist * math.sin(p),
    ]


def stitch_sheet(
    rows: list[tuple[str, list[Path | None], str | None]],
    col_labels: list[str],
    tile_w: int,
    tile_h: int,
    out_png: Path,
) -> None:
    cols = len(col_labels)
    hdr_h = 26
    left_w = 180
    sheet = Image.new("RGB", (left_w + cols * tile_w, hdr_h + len(rows) * tile_h), (22, 24, 30))
    dr = ImageDraw.Draw(sheet)
    for c, lab in enumerate(col_labels):
        dr.text((left_w + c * tile_w + 8, 6), lab, fill=(220, 230, 245))
    for r_idx, (char_name, frames, err_msg) in enumerate(rows):
        y = hdr_h + r_idx * tile_h
        dr.text(
            (8, y + tile_h // 2 - 6),
            char_name[:24],
            fill=(235, 240, 250) if not err_msg else (255, 120, 120),
        )
        for c, f in enumerate(frames):
            x = left_w + c * tile_w
            if f is not None and f.is_file():
                im = Image.open(f).convert("RGB")
                if im.size != (tile_w, tile_h):
                    im = im.resize((tile_w, tile_h))
                sheet.paste(im, (x, y))
            else:
                dr.rectangle([x + 2, y + 2, x + tile_w - 3, y + tile_h - 3], fill=(70, 22, 24), outline=(180, 60, 60))
                if c == 0 and err_msg:
                    dr.text((x + 8, y + tile_h // 2 - 6), err_msg[:38], fill=(255, 180, 180))
    out_png.parent.mkdir(parents=True, exist_ok=True)
    sheet.save(out_png)


def analyze_frame_image(path: Path) -> tuple[bool, str]:
    """Automated visual check: detect blank/exploded/flat-untextured frames."""
    if not path.is_file():
        return False, "missing rendered frame"
    im = Image.open(path).convert("RGB")
    w, h = im.size
    px = list(getattr(im, "get_flattened_data", im.getdata)())
    # Estimate showcase backdrop from the four corner 8x8 blocks.
    bg_samples = []
    for cy in (2, h - 10):
        for cx in (2, w - 10):
            for dy in range(6):
                for dx in range(6):
                    bg_samples.append(px[(cy + dy) * w + (cx + dx)])
    bg_r = sorted(s[0] for s in bg_samples)[len(bg_samples) // 2]
    bg_g = sorted(s[1] for s in bg_samples)[len(bg_samples) // 2]
    bg_b = sorted(s[2] for s in bg_samples)[len(bg_samples) // 2]

    fg_pixels = []
    lumas = []
    cream = 0
    for r, g, b in px:
        if max(abs(r - bg_r), abs(g - bg_g), abs(b - bg_b)) > 20:
            fg_pixels.append((r, g, b))
            lumas.append(0.299 * r + 0.587 * g + 0.114 * b)
            # Untextured default cream albedo has warm yellow-white cast and flat shading.
            if r > 195 and g > 170 and b > 125 and r >= g >= b and (r - b) <= 85:
                cream += 1

    fg_ratio = len(fg_pixels) / max(1, len(px))
    if fg_ratio < 0.025:
        return False, f"nearly blank frame (fg={fg_ratio:.3f})"
    if fg_ratio > 0.88:
        return False, f"exploded/clipped frame (fg={fg_ratio:.3f})"

    mean_l = sum(lumas) / len(lumas)
    var_l = sum((l - mean_l) ** 2 for l in lumas) / len(lumas)
    std_l = math.sqrt(var_l)
    cream_ratio = cream / len(fg_pixels)
    if cream_ratio > 0.72 and std_l < 38.0:
        return False, f"untextured flat cream mesh (cream={cream_ratio:.2f}, std={std_l:.1f})"
    if std_l < 8.0:
        return False, f"flat monochrome silhouette (std={std_l:.1f})"
    return True, "ok"


def render_and_check_visuals(
    cases: list[dict], bin_path: Path, sandbox: Path, work_dir: Path, out_dir: Path
) -> tuple[list[str], list[str]]:
    render_errors: list[str] = []
    visual_failures: list[str] = []
    for prefix, tag in [("UT99", "ut99"), ("UC2", "uc2"), ("UT3", "ut3")]:
        group = [c for c in cases if c["name"].startswith(prefix)]
        if not group:
            continue
        angle_rows: list[tuple[str, list[Path | None], str | None]] = []
        anim_rows: list[tuple[str, list[Path | None], str | None]] = []
        for idx, c in enumerate(group, 1):
            name = c["name"]
            is_prop = name in NON_BIPED_PROPS
            short = name.removeprefix(prefix).removesuffix("SB")
            pkg = sandbox / "System" / f"{name}.u"
            mesh = f"{name}Mesh"
            cdir = work_dir / "render" / name
            cdir.mkdir(parents=True, exist_ok=True)
            preset_json = cdir / "preset.movie.json"
            prc, _, perr = run_cmd(
                [str(bin_path), "movie", "preset", "orbit", str(pkg), "--asset", mesh, "--anim", "Idle_Rest", "-o", str(preset_json)],
                180,
            )
            if prc != 0:
                msg = f"preset failed (rc={prc}): {perr.strip()[-120:]}"
                if not is_prop:
                    render_errors.append(f"{name}: {msg}")
                angle_rows.append((short, [None] * len(ANGLES), msg))
                anim_rows.append((short, [None] * len(ANIMS), msg))
                continue

            preset = json.loads(preset_json.read_text())
            k0 = preset["cameras"][0]["keys"][0]
            center = k0["look_at"]
            dist = math.hypot(k0["pos"][0] - center[0], k0["pos"][1] - center[1])

            ang_movie = {
                "version": 1, "title": f"{short} 360 angles", "fps": 1.0,
                "width": 320, "height": 384, "supersample": 1,
                "duration": float(len(ANGLES)), "style": "showcase",
                "actors": [{
                    "id": short, "source": str(pkg), "asset": mesh,
                    "position": [0.0, 0.0, 0.0], "yaw": 0.0, "scale": 1.0,
                    "anims": [{"start": 0.0, "name": "Idle_Rest", "rate": 1.0, "loop": True, "offset": 0.0}],
                    "footsteps": False,
                }],
                "cameras": [{
                    "id": "angles", "interp": "linear",
                    "keys": [
                        {"t": float(i), "pos": cam_pos(center, dist, yaw, pitch), "look_at": center, "focal_mm": 50.0, "cut": True}
                        for i, (_, yaw, pitch) in enumerate(ANGLES)
                    ],
                }],
            }
            ang_json = cdir / "angles.movie.json"
            ang_json.write_text(json.dumps(ang_movie))
            ang_dir = cdir / "ang_frames"
            rc1, _, err1 = run_cmd(
                [str(bin_path), "movie", "render", str(ang_json), "--draft", "-o", str(ang_dir)],
                300,
            )
            if rc1 == 0:
                frames1: list[Path | None] = [ang_dir / f"frame_{i + 1:05d}.png" for i in range(len(ANGLES))]
                angle_rows.append((short, frames1, None))
                if not is_prop:
                    for (alab, _, _), fp in zip(ANGLES, frames1):
                        ok, reason = analyze_frame_image(fp)
                        if not ok:
                            visual_failures.append(f"{name} angle {alab}: {reason}")
            else:
                msg = f"angles failed (rc={rc1}): {err1.strip()[-120:]}"
                if not is_prop:
                    render_errors.append(f"{name}: {msg}")
                angle_rows.append((short, [None] * len(ANGLES), msg))

            anim_movie = {
                "version": 1, "title": f"{short} animations", "fps": 2.0,
                "width": 320, "height": 384, "supersample": 1,
                "duration": float(len(ANIMS)), "style": "showcase",
                "actors": [{
                    "id": short, "source": str(pkg), "asset": mesh,
                    "position": [0.0, 0.0, 0.0], "yaw": 0.0, "scale": 1.0,
                    "anims": [
                        {"start": float(i), "end": float(i + 1), "name": an, "rate": 1.0, "loop": True, "hold": True, "offset": off}
                        for i, (_, an, off) in enumerate(ANIMS)
                    ],
                    "footsteps": False,
                }],
                "cameras": [{
                    "id": "three_quarter", "interp": "linear",
                    "keys": [{"t": 0.0, "pos": cam_pos(center, dist, 28.0, 8.0), "look_at": center, "focal_mm": 50.0}],
                }],
            }
            anim_json = cdir / "anims.movie.json"
            anim_json.write_text(json.dumps(anim_movie))
            anim_dir = cdir / "anim_frames"
            rc2, _, err2 = run_cmd(
                [str(bin_path), "movie", "render", str(anim_json), "--draft", "-o", str(anim_dir)],
                300,
            )
            if rc2 == 0:
                frames2: list[Path | None] = [anim_dir / f"frame_{2 * i + 2:05d}.png" for i in range(len(ANIMS))]
                anim_rows.append((short, frames2, None))
                if not is_prop:
                    for (alab, _, _), fp in zip(ANIMS, frames2):
                        ok, reason = analyze_frame_image(fp)
                        if not ok:
                            visual_failures.append(f"{name} anim {alab}: {reason}")
            else:
                msg = f"anims failed (rc={rc2}): {err2.strip()[-120:]}"
                if not is_prop:
                    render_errors.append(f"{name}: {msg}")
                anim_rows.append((short, [None] * len(ANIMS), msg))
            print(f"  [{idx:2d}/{len(group)}] {tag} {short} visual checked", flush=True)

        chunk = 7
        multi = len(group) > chunk
        for s_idx, lo in enumerate(range(0, len(group), chunk)):
            hi = lo + chunk
            suf = f"_{s_idx + 1}" if multi else ""
            stitch_sheet(angle_rows[lo:hi], [a[0] for a in ANGLES], 320, 384, out_dir / f"{tag}_360_sheet{suf}.png")
            stitch_sheet(anim_rows[lo:hi], [a[0] for a in ANIMS], 320, 384, out_dir / f"{tag}_anims_sheet{suf}.png")
    return render_errors, visual_failures


def main() -> int:
    ap = argparse.ArgumentParser(description="Unrealizer 100% UT2004 cross-game parity gate")
    ap.add_argument("--bin", type=Path, default=DEFAULT_BIN)
    ap.add_argument("--audit-bin", type=Path, default=DEFAULT_AUDIT_BIN)
    ap.add_argument("--ut2004", type=Path, default=DEFAULT_UT2004)
    ap.add_argument("--ut99", type=Path, default=DEFAULT_UT99)
    ap.add_argument("--uc2", type=Path, default=DEFAULT_UC2)
    ap.add_argument("--ut3", type=Path, default=DEFAULT_UT3)
    ap.add_argument("--sandbox", type=Path, default=DEFAULT_SANDBOX)
    ap.add_argument("--out-dir", type=Path, default=REPO / ".unrealizer-scratch/parity-gate-out")
    ap.add_argument("--skip-visual", action="store_true")
    ap.add_argument("--reuse-sandbox", action="store_true")
    args = ap.parse_args()

    args.out_dir.mkdir(parents=True, exist_ok=True)
    if not args.bin.is_file():
        print(f"Missing CLI binary: {args.bin}", file=sys.stderr)
        return 2

    cases, skipped = discover_rosters(args.bin, args.ut99, args.uc2, args.ut3)
    playable = [c for c in cases if c["name"] not in NON_BIPED_PROPS]
    props = [c for c in cases if c["name"] in NON_BIPED_PROPS]
    print(f"Discovered {len(playable)} playable bipeds + {len(props)} non-biped props "
          f"(ut99={sum(c['game']=='ut99' for c in playable)}, "
          f"uc2={sum(c['game']=='uc2' for c in playable)}, "
          f"ut3={sum(c['game']=='ut3' for c in playable)})", flush=True)
    if not playable:
        print("No installed rosters found; nothing to gate.", file=sys.stderr)
        return 2

    if not playable:
        print("No playable fighters discovered; nothing to gate.", file=sys.stderr)
        return 2
    for gname, gdir in [("ut99", args.ut99), ("uc2", args.uc2), ("ut3", args.ut3)]:
        if gdir is not None and gdir.is_dir() and not any(c["game"] == gname for c in playable):
            print(f"{gname} install dir exists ({gdir}) but 0 playable fighters discovered.", file=sys.stderr)
            return 2

    if not args.reuse_sandbox:
        prepare_sandbox(args.ut2004, args.sandbox)

    port_failures: list[str] = []
    attach_failures: list[str] = []
    results = []
    for idx, c in enumerate(cases, 1):
        name = c["name"]
        is_prop = name in NON_BIPED_PROPS
        compiled_u = args.sandbox / "System" / f"{name}.u"
        if not args.reuse_sandbox:
            cmd = [
                str(args.bin), "--json", "port-ut2004", c["source"],
                "--from", c["from"], "--asset", c["asset"], "--name", name,
                "--ut2004", str(args.sandbox), "--compile", "--strict",
            ]
            for apkg in c["anim_pkgs"]:
                cmd += ["--anim-pkg", apkg]
            port_rc, _, port_err = run_cmd(cmd, 180)
        else:
            port_rc = 0 if compiled_u.is_file() else 1
            port_err = "missing .u in reused sandbox" if port_rc else ""

        compiled = compiled_u.is_file()
        verify_ok = False
        if compiled:
            vrc, _, _ = run_cmd([str(args.bin), "--json", "verify-ut2004", str(compiled_u), "--strict"], 120)
            verify_ok = vrc == 0
        uc_ok = check_righthand_uc(args.sandbox, name)
        results.append({
            "name": name, "game": c["game"], "prop": is_prop,
            "reused_sandbox": args.reuse_sandbox,
            "port_strict": port_rc == 0, "compiled": compiled,
            "verify_strict": verify_ok, "righthand_uc": uc_ok,
        })
        if not args.reuse_sandbox:
            tag_kind = "PROP" if is_prop else "BIPED"
            print(f"[{idx:2d}/{len(cases)}] {tag_kind:5s} {name:28s} port_rc={port_rc} comp={compiled} ver={verify_ok} rh={uc_ok}", flush=True)
        if not is_prop:
            if not (port_rc == 0 and compiled and verify_ok):
                err_tail = f" ({port_err.strip()[-80:]})" if port_err.strip() else ""
                port_failures.append(f"{name}: port_rc={port_rc} comp={compiled} ver={verify_ok}{err_tail}")
            if not uc_ok:
                attach_failures.append(f"{name}: missing ut_righthand/righthand ATTACHNAME in .uc")
        elif not compiled:
            port_failures.append(f"{name} (prop): expected clean compile, got compiled={compiled}")

    frame_report = args.out_dir / "frame_report.json"
    frame_report.unlink(missing_ok=True)
    if args.audit_bin.is_file():
        audit_cmd = [str(args.audit_bin), str(args.sandbox), str(frame_report), "*"]
    else:
        audit_cmd = [
            "cargo", "run", "--release", "-p", "unrealizer-core",
            "--example", "u2_frame_audit", "--", str(args.sandbox), str(frame_report), "*",
        ]
    arc, aout, aerr = run_cmd(audit_cmd, 600)
    # u2_frame_audit exits 1 when any package (including non-biped props) has critical
    # entries; crashes/timeouts/arg errors exit >= 2 or fail to write a fresh report.
    if arc not in (0, 1) or not frame_report.is_file():
        detail = aerr.strip() or aout.strip()[-400:]
        print(f"u2_frame_audit failed (rc={arc}): {detail}", file=sys.stderr)
        return 1
    fdata = json.loads(frame_report.read_text())
    audited_pkgs = {c["package"]: c for c in fdata["per_character"]}
    for c in playable:
        pc = audited_pkgs.get(c["name"])
        if pc is None:
            port_failures.append(f"{c['name']}: missing from frame_report.json")
        elif pc["ut_slots_checked"] == 0:
            port_failures.append(f"{c['name']}: 0 UT2004 slots audited")
    playable_anoms = [a for a in fdata["anomalies"] if a["character"] not in NON_BIPED_PROPS]
    anom_counts = Counter(a["kind"] for a in playable_anoms)

    render_errors: list[str] = []
    visual_failures: list[str] = []
    if not args.skip_visual:
        work_dir = args.out_dir / "render_work"
        render_errors, visual_failures = render_and_check_visuals(
            cases, args.bin, args.sandbox, work_dir, args.out_dir
        )

    summary = {
        "playable_count": len(playable),
        "prop_count": len(props),
        "clips_audited": sum(
            c["ut_slots_checked"] for c in fdata["per_character"] if c["package"] not in NON_BIPED_PROPS
        ),
        "frames_audited": sum(
            c["total_frames_checked"] for c in fdata["per_character"] if c["package"] not in NON_BIPED_PROPS
        ),
        "port_failures": port_failures,
        "attach_failures": attach_failures,
        "playable_anomalies": len(playable_anoms),
        "anomaly_breakdown": dict(anom_counts),
        "render_errors": render_errors,
        "visual_failures": visual_failures,
        "results": results,
        "skipped": len(skipped),
    }
    (args.out_dir / "parity_summary.json").write_text(json.dumps(summary, indent=2) + "\n")

    print("\n=== PARITY GATE SCORECARD ===", flush=True)
    print(f"Playable fighters : {len(playable)} (props={len(props)})")
    print(f"Strict port/ver   : {len(playable) - len(port_failures)} / {len(playable)}")
    print(f"Righthand ATTACH  : {len(playable) - len(attach_failures)} / {len(playable)}")
    print(f"Frames audited    : {summary['frames_audited']} across {summary['clips_audited']} clips")
    print(f"Playable anomalies: {len(playable_anoms)} {dict(anom_counts)}")
    if not args.skip_visual:
        print(f"Visual check errs : {len(render_errors)} render, {len(visual_failures)} frame checks")

    for err_list, label in [
        (port_failures, "PORT_FAILURES"),
        (attach_failures, "ATTACH_FAILURES"),
        (render_errors, "RENDER_ERRORS"),
        (visual_failures, "VISUAL_FAILURES"),
    ]:
        if err_list:
            print(f"{label} ({len(err_list)}):")
            for item in err_list[:20]:
                print(" ", item)

    if playable_anoms:
        print(f"FRAME_ANOMALIES ({len(playable_anoms)}):")
        for a in playable_anoms[:20]:
            print(" ", a)

    ok = (
        not port_failures
        and not attach_failures
        and not playable_anoms
        and not render_errors
        and not visual_failures
    )
    print("PARITY_GATE:", "PASS (100%)" if ok else "FAIL", flush=True)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
