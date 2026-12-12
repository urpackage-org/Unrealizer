#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Side-by-side sheet: UT3 source animation (port glTF) vs compiled UT2004 animation.
usage: compare_ut3_port_anims.py <unrealizer-bin> <ref.gltf> <compiled.u> <mesh-name> <out.png>

<ref.gltf> comes from `unrealizer convert <port>/Models/<Name>.psk --to gltf` (UT3 sequences on
the untouched UT3 weights); <compiled.u> is the `port-ut2004 --compile` output."""
import subprocess, sys
from pathlib import Path
from PIL import Image, ImageDraw

bin_, ref, pkg, mesh, out = sys.argv[1:6]
PAIRS = [  # (UT2004 slot, UT3 source sequence, frame)
    ("Idle_Rifle", "Idle_Ready_Rif", 0), ("RunF", "Run_Fwd_Rif", 4), ("RunB", "Run_Bwd_Rif", 4),
    ("RunL", "Run_Lt_Rif", 4), ("RunR", "Run_Rt_Rif", 4), ("CrouchF", "crouch_fwd_rif", 4),
    ("Jump_Takeoff", "Jump_Idle_Up_Rif", 2), ("Jump_Land", "Jump_Idle_Land_Rif", 2),
    ("SwimF", "swim_fwd_rif", 4), ("Vehicle_Driving", None, 0),
]
W, H = 240, 300
tmp = Path(out).with_suffix("")
tmp.mkdir(exist_ok=True)

def render(src, anim, frame, png, asset=None):
    cmd = [bin_, "render", src, "--anim", anim, "--frame", str(frame), "--shot", "three-quarter",
           "--width", str(W), "--height", str(H), "--no-dof", "-o", str(png)]
    if asset:
        cmd[3:3] = ["--asset", asset]
    r = subprocess.run(cmd, capture_output=True, text=True)
    return png.is_file(), r.stderr.strip().splitlines()[-1:] if r.returncode else []

sheet = Image.new("RGB", (W * len(PAIRS), H * 2 + 40), (20, 22, 28))
d = ImageDraw.Draw(sheet)
for i, (slot, src_seq, fr) in enumerate(PAIRS):
    d.text((i * W + 6, 4), f"UT3 {src_seq or '(none: IK seat)'}", fill=(200, 200, 200))
    d.text((i * W + 6, H + 22), f"UT2004 {slot}", fill=(200, 200, 200))
    if src_seq:
        p = tmp / f"ref_{src_seq}.png"
        ok, err = render(ref, src_seq, fr, p)
        if ok:
            sheet.paste(Image.open(p).convert("RGB"), (i * W, 18))
        else:
            print("ref fail", src_seq, err)
    p = tmp / f"ut2004_{slot}.png"
    ok, err = render(pkg, slot, fr, p, asset=mesh)
    if ok:
        sheet.paste(Image.open(p).convert("RGB"), (i * W, H + 36))
    else:
        print("ut2004 fail", slot, err)
sheet.save(out)
print("saved", out)
