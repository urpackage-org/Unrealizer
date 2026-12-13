#!/usr/bin/env python3
"""Render 360-degree 12-angle sheets, 12-animation sheets, and a full 360-degree
Unrealizer movie across all 36 compiled Unreal II ports in a sandbox.

Usage:
  python3 scripts/u2_360_inspect.py --sandbox /tmp/u2-360-sb --work /tmp/u2-360-out --art <artifact_dir>
"""
from __future__ import annotations

import argparse
import json
import math
import pathlib
import subprocess
import sys

from PIL import Image, ImageDraw

REPO = pathlib.Path(__file__).resolve().parent.parent
DEFAULT_BIN = REPO / "target/release/unrealizer"

ANGLES: list[tuple[str, float, float]] = [
    ("0 Front", 0.0, 0.0),
    ("45 FR", 45.0, 0.0),
    ("90 Right", 90.0, 0.0),
    ("135 BR", 135.0, 0.0),
    ("180 Back", 180.0, 0.0),
    ("225 BL", 225.0, 0.0),
    ("270 Left", 270.0, 0.0),
    ("315 FL", 315.0, 0.0),
    ("+45 HiFr", 0.0, 45.0),
    ("+45 HiBk", 180.0, 45.0),
    ("-25 LoFr", 0.0, -25.0),
    ("-25 LoBk", 180.0, -25.0),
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


def run(cmd: list[str]) -> None:
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
    if r.returncode != 0:
        print("FAILED:", " ".join(cmd), file=sys.stderr)
        print(r.stderr[-800:], file=sys.stderr)
        raise SystemExit(r.returncode)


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
    rows: list[tuple[str, list[pathlib.Path]]],
    col_labels: list[str],
    tile_w: int,
    tile_h: int,
    out_png: pathlib.Path,
) -> None:
    cols = len(col_labels)
    hdr_h = 26
    left_w = 150
    sheet = Image.new("RGB", (left_w + cols * tile_w, hdr_h + len(rows) * tile_h), (22, 24, 30))
    dr = ImageDraw.Draw(sheet)
    for c, lab in enumerate(col_labels):
        dr.text((left_w + c * tile_w + 8, 6), lab, fill=(220, 230, 245))
    for r_idx, (char_name, frames) in enumerate(rows):
        y = hdr_h + r_idx * tile_h
        dr.text((8, y + tile_h // 2 - 6), char_name, fill=(235, 240, 250))
        for c, f in enumerate(frames):
            im = Image.open(f).convert("RGB")
            if im.size != (tile_w, tile_h):
                im = im.resize((tile_w, tile_h))
            sheet.paste(im, (left_w + c * tile_w, y))
    sheet.save(out_png)
    print("SHEET:", out_png, flush=True)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--sandbox", type=pathlib.Path, required=True)
    ap.add_argument("--work", type=pathlib.Path, required=True)
    ap.add_argument("--art", type=pathlib.Path, required=True)
    ap.add_argument("--bin", type=pathlib.Path, default=DEFAULT_BIN)
    args = ap.parse_args()

    args.work.mkdir(parents=True, exist_ok=True)
    args.art.mkdir(parents=True, exist_ok=True)

    pkgs = sorted(
        p for p in (args.sandbox / "System").glob("U2*SB.u")
    )
    if not pkgs:
        raise SystemExit(f"expected compiled U2*SB.u packages in {args.sandbox / 'System'}")

    angle_rows: list[tuple[str, list[pathlib.Path]]] = []
    anim_rows: list[tuple[str, list[pathlib.Path]]] = []
    clips: list[pathlib.Path] = []

    for idx, pkg in enumerate(pkgs, 1):
        name = pkg.stem
        short = name.removesuffix("SB")
        mesh = f"{name}Mesh"
        cdir = args.work / "360" / name
        cdir.mkdir(parents=True, exist_ok=True)

        # Let Unrealizer compute exact fitted center and distance for this character.
        preset_json = cdir / "preset.movie.json"
        run([
            str(args.bin), "movie", "preset", "orbit", str(pkg),
            "--asset", mesh, "--anim", "Idle_Rest", "-o", str(preset_json),
        ])
        preset = json.loads(preset_json.read_text())
        k0 = preset["cameras"][0]["keys"][0]
        center = k0["look_at"]
        dist = math.hypot(k0["pos"][0] - center[0], k0["pos"][1] - center[1])

        # A. 12-angle 360-degree sheet (cut: true per frame, Idle_Rest)
        ang_movie = {
            "version": 1,
            "title": f"{short} 360 angles",
            "fps": 1.0,
            "width": 320,
            "height": 384,
            "supersample": 1,
            "duration": float(len(ANGLES)),
            "style": "showcase",
            "actors": [{
                "id": short,
                "source": str(pkg),
                "asset": mesh,
                "position": [0.0, 0.0, 0.0],
                "yaw": 0.0,
                "scale": 1.0,
                "anims": [{"start": 0.0, "name": "Idle_Rest", "rate": 1.0, "loop": True, "offset": 0.0}],
                "footsteps": False,
            }],
            "cameras": [{
                "id": "angles",
                "interp": "linear",
                "keys": [
                    {
                        "t": float(i),
                        "pos": cam_pos(center, dist, yaw, pitch),
                        "look_at": center,
                        "focal_mm": 50.0,
                        "cut": True,
                    }
                    for i, (_, yaw, pitch) in enumerate(ANGLES)
                ],
            }],
        }
        ang_json = cdir / "angles.movie.json"
        ang_json.write_text(json.dumps(ang_movie))
        ang_frames_dir = cdir / "ang_frames"
        run([str(args.bin), "movie", "render", str(ang_json), "--draft", "-o", str(ang_frames_dir)])
        ang_frames = [ang_frames_dir / f"frame_{i + 1:05d}.png" for i in range(len(ANGLES))]
        angle_rows.append((short, ang_frames))

        # B. 12-animation sheet (fps=2, sample odd frame at +0.5s after 0.15s blend)
        anim_movie = {
            "version": 1,
            "title": f"{short} animations",
            "fps": 2.0,
            "width": 320,
            "height": 384,
            "supersample": 1,
            "duration": float(len(ANIMS)),
            "style": "showcase",
            "actors": [{
                "id": short,
                "source": str(pkg),
                "asset": mesh,
                "position": [0.0, 0.0, 0.0],
                "yaw": 0.0,
                "scale": 1.0,
                "anims": [
                    {
                        "start": float(i),
                        "end": float(i + 1),
                        "name": anim_name,
                        "rate": 1.0,
                        "loop": True,
                        "hold": True,
                        "offset": off,
                    }
                    for i, (_, anim_name, off) in enumerate(ANIMS)
                ],
                "footsteps": False,
            }],
            "cameras": [{
                "id": "three_quarter",
                "interp": "linear",
                "keys": [{
                    "t": 0.0,
                    "pos": cam_pos(center, dist, 28.0, 8.0),
                    "look_at": center,
                    "focal_mm": 50.0,
                }],
            }],
        }
        anim_json = cdir / "anims.movie.json"
        anim_json.write_text(json.dumps(anim_movie))
        anim_frames_dir = cdir / "anim_frames"
        run([str(args.bin), "movie", "render", str(anim_json), "--draft", "-o", str(anim_frames_dir)])
        anim_frames = [anim_frames_dir / f"frame_{2 * i + 2:05d}.png" for i in range(len(ANIMS))]
        anim_rows.append((short, anim_frames))

        # C. Full 360-degree + pitch sweep MP4 clip (90 frames @ 30fps = 3s)
        n_keys = 24
        dur = 3.0
        orb_movie = {
            "version": 1,
            "title": f"{short} 360",
            "fps": 30.0,
            "width": 960,
            "height": 720,
            "supersample": 1,
            "duration": dur,
            "style": "showcase",
            "actors": [{
                "id": short,
                "source": str(pkg),
                "asset": mesh,
                "position": [0.0, 0.0, 0.0],
                "yaw": 0.0,
                "scale": 1.0,
                "anims": [{"start": 0.0, "name": "Idle_Rifle", "rate": 1.0, "loop": True, "offset": 0.0}],
                "footsteps": False,
            }],
            "cameras": [{
                "id": "orbit360",
                "interp": "smooth",
                "keys": [
                    {
                        "t": dur * (k / n_keys),
                        "pos": cam_pos(
                            center,
                            dist,
                            360.0 * (k / n_keys),
                            22.0 * math.sin(2.0 * math.pi * (k / n_keys)),
                        ),
                        "look_at": center,
                        "focal_mm": 50.0,
                    }
                    for k in range(n_keys + 1)
                ],
            }],
            "titles": [{
                "start": 0.0,
                "end": dur,
                "text": short,
                "subtitle": "Unreal II -> UT2004 (360 check)",
                "fade": 0.1,
                "anchor": "bottom-left",
                "size": 0.06,
            }],
        }
        orb_json = cdir / "orbit360.movie.json"
        orb_json.write_text(json.dumps(orb_movie))
        clip_mp4 = cdir / f"{short}.mp4"
        run([str(args.bin), "movie", "render", str(orb_json), "--draft", "-o", str(clip_mp4)])
        clips.append(clip_mp4)
        print(f"[{idx:2d}/{len(pkgs)}] {short} rendered (angles + anims + 360 clip)", flush=True)

    for s_idx, lo in enumerate(range(0, len(pkgs), 6)):
        hi = lo + 6
        stitch_sheet(
            angle_rows[lo:hi],
            [lab for lab, _, _ in ANGLES],
            320, 384,
            args.art / f"u2_360_sheet_{s_idx + 1}.png",
        )
        stitch_sheet(
            anim_rows[lo:hi],
            [lab for lab, _, _ in ANIMS],
            320, 384,
            args.art / f"u2_anims_sheet_{s_idx + 1}.png",
        )

    concat_txt = args.work / "360" / "concat.txt"
    lines = []
    for c in clips:
        escaped = str(c).replace("'", r"'\''")
        lines.append(f"file '{escaped}'\n")
    concat_txt.write_text("".join(lines))
    master_mp4 = args.art / "u2_360_all36.mp4"
    run(["ffmpeg", "-y", "-f", "concat", "-safe", "0", "-i", str(concat_txt), "-c", "copy", str(master_mp4)])
    print("MOVIE:", master_mp4, flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
