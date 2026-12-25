#!/usr/bin/env python3
"""Run the Blender audit (scripts/blender_u2_port_audit.py) on every Unreal II
port: the original .gem next to the built UT2004 package, one after another.

  python3 scripts/u2_blender_audit_all.py --ut2004 <sandbox> --out <dir>
      [--only U2AidaSB,..] [--max-clips N]

Run it through scripts/safe_run.sh (Blender is heavy). Writes <dir>/<port>/
audit.{json,md} and <dir>/SUMMARY.md, one line per character.
"""
import argparse
import json
import re
import shutil
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import port_roster as pr  # noqa: E402

SKIP = {"U2NebanSB", "U2ToscSB"}  # owner: skip for now (2026-12-12)


def slots_json(out: Path) -> Path:
    s = (HERE.parent / "crates/unrealizer-core/src/ut2004_port/adapters.rs").read_text()
    body = s[s.index("const U2_SLOTS"):]
    body = body[:body.index("];")]
    slots = {m.group(1): re.findall(r'"([^"]+)"', m.group(2))
             for m in re.finditer(r'\(\s*"([^"]+)",\s*&\[(.*?)\]\s*,?\s*\)', body, re.S)}
    p = out / "slots.json"
    p.write_text(json.dumps(slots))
    return p


def gltf(bin_: Path, src: Path, asset: str | None, out: Path) -> Path | None:
    shutil.rmtree(out, ignore_errors=True)
    cmd = [str(bin_), "convert", str(src), "--to", "gltf", "-o", str(out)]
    if asset:
        cmd += ["--asset", asset]
    subprocess.run(cmd, capture_output=True, timeout=600)
    found = sorted(out.glob("*.gltf"))
    return found[0] if found else None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--ut2004", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--only", default="")
    ap.add_argument("--max-clips", default="0")
    ap.add_argument("--bin", type=Path, default=HERE.parent / "target/release/unrealizer")
    a = ap.parse_args()
    a.out.mkdir(parents=True, exist_ok=True)
    slots = slots_json(a.out)
    only = {n for n in a.only.split(",") if n}
    rows = []
    failed = False
    for port, c in pr.UNREAL2.items():
        if port in SKIP or (only and port not in only) or "source" not in c:
            continue
        name = port.removesuffix("SB")
        d = a.out / name
        orig = gltf(a.bin, pr.U2_CHARS / c["source"], (c["asset"] or "").split("#")[0] or None, d / "orig")
        pkg = a.ut2004 / "System" / f"{name}.u"
        built = gltf(a.bin, pkg, f"{name}Mesh", d / "port")
        if not (orig and built):
            failed = True
            rows.append(f"| {name} | export failed | | | |")
            continue
        aj = d / "audit.json"
        aj.unlink(missing_ok=True)
        (d / "audit.md").unlink(missing_ok=True)
        r = subprocess.run(["blender", "-b", "--factory-startup", "--python",
                            str(HERE / "blender_u2_port_audit.py"), "--", str(orig), str(built), str(d),
                            "--slots", str(slots), "--max-clips", a.max_clips],
                           capture_output=True, text=True, timeout=3600)
        if r.returncode or not aj.is_file():
            failed = True
            rows.append(f"| {name} | blender failed: {r.stderr.strip()[-120:]} | | | |")
            continue
        j = json.loads(aj.read_text())
        w = j["weights"]
        clips = j["clips"]
        bad = [k for k, v in clips.items() if v["max_deg"] > 2]
        rot = j["joint_rotate"]
        weak = [f"{k} {v['overlap']}" for k, v in rot.items() if v["overlap"] < 0.9]
        rows.append(f"| {name} | {w['mean_weight_diff']} ({w['vertices_over_0_2']} verts > 0.2, "
                    f"{w['port_vertices_without_orig_match']} new) | {len(clips) - len(bad)}/{len(clips)} | "
                    f"{', '.join(weak) or 'all joints match'} | {len(j['orig_only_bones'])}/{len(j['port_only_bones'])} |")
        print(rows[-1], flush=True)
    (a.out / "SUMMARY.md").write_text(
        "| Character | Skin weights: mean diff | Own clips matching Unreal II (<2 deg) | Joint rotate test | Bones only in original/port |\n"
        "|---|---|---|---|---|\n" + "\n".join(rows) + "\n")
    return int(failed)


if __name__ == "__main__":
    sys.exit(main())
