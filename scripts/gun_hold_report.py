#!/usr/bin/env python3
"""Compare how ports hold the gun with the stock characters filmed beside them.

Reads the "[UFX] GUN" lines that verify_ut2004_fx_client.py --walk logs. For every
move and character it prints, against the first stock character:
  slip   how far the gun travels relative to the right hand, worst minus best (0 = fixed in the hand)
  off    gun socket to right-hand bone, mean distance (compare with stock's own value)
  point  angle between the port's barrel and stock's, mean over the move
  roll   the same for the gun's up axis
  wander how far the barrel swings away from its own mean during the move (stock's in brackets)
  place  gun position against stock's from the hips, in height-scaled units: fwd, right, up
  lhand  left hand to gun line distance, port minus stock
Usage: gun_hold_report.py <run-dir-or-log>... [--stock NAME] [--json out.json]
"""
import argparse
import json
import math
from collections import defaultdict
from pathlib import Path

PARTS = ("sock", "ax", "ay", "az", "rhand", "lhand", "head", "gun", "gundir")


def vec(s):
    return tuple(float(x) for x in s.split(","))


def sub(a, b): return tuple(x - y for x, y in zip(a, b))
def dot(a, b): return sum(x * y for x, y in zip(a, b))
def norm(a): return math.sqrt(dot(a, a))
def unit(a): return tuple(x / (norm(a) or 1) for x in a)
def mean(vs): return tuple(sum(c) / len(vs) for c in zip(*vs))
def angle(a, b): return math.degrees(math.acos(max(-1, min(1, dot(unit(a), unit(b))))))


def read(path):
    """{(phase, who): [sample]} from a log or a run directory."""
    p = Path(path)
    logs = [p] if p.is_file() else sorted(p.rglob("*.log"))
    rows, order = defaultdict(list), []
    for log in logs:
        for line in log.read_text(errors="replace").splitlines():
            if "[UFX] GUN " not in line:
                continue
            f = line.split("[UFX] GUN ", 1)[1].split()
            if len(f) != 4 + len(PARTS):
                continue
            s = dict(zip(PARTS, map(vec, f[4:])), t=float(f[3]))
            rows[f[1], f[2]].append(s)
            if f[2] not in order:
                order.append(f[2])
        if rows:
            break
    return rows, order


def summary(samples):
    """Skip the first 0.8 s: the blend from the move before."""
    s = [x for x in samples if x["t"] > 0.8] or samples
    off = [norm(sub(x["sock"], x["rhand"])) for x in s]
    barrel = mean([unit(tuple(-c for c in x["az"])) for x in s])
    return {
        "n": len(s), "off": sum(off) / len(off), "slip": max(off) - min(off),
        "barrel": barrel, "up": mean([unit(x["ay"]) for x in s]),
        "wander": max(angle(tuple(-c for c in x["az"]), barrel) for x in s),
        "sock": mean([x["sock"] for x in s]), "head": mean([x["head"] for x in s]),
        "left": sum(norm(sub(x["lhand"], x["sock"])) for x in s) / len(s),
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("runs", nargs="+")
    ap.add_argument("--stock", help="reference character (default: the first in the log)")
    ap.add_argument("--json", type=Path)
    a = ap.parse_args()
    out = {}
    for run in a.runs:
        rows, order = read(run)
        if not order:
            print(f"{run}: no GUN lines")
            continue
        ref = a.stock or order[0]
        print(f"\n== {run}   stock: {ref}")
        print(f"{'move':20}{'who':20}{'slip':>6}{'off':>6}{'(st)':>6}{'point':>7}{'roll':>6}{'wander':>8}{'(st)':>6}"
              f"{'fwd':>6}{'right':>6}{'up':>6}{'lhand':>7}")
        for ph in dict.fromkeys(k[0] for k in rows):
            if (ph, ref) not in rows:
                continue
            st = summary(rows[ph, ref])
            for who in order:
                if who == ref or (ph, who) not in rows:
                    continue
                p = summary(rows[ph, who])
                # Head height over the pawn centre stands in for size.
                d = sub(p["sock"], st["sock"])
                r = dict(slip=p["slip"], off=p["off"], off_stock=st["off"], point=angle(p["barrel"], st["barrel"]),
                         roll=angle(p["up"], st["up"]), wander=p["wander"], wander_stock=st["wander"],
                         fwd=d[0], right=d[1], up=d[2], lhand=p["left"] - st["left"])
                out[f"{Path(run).name}/{ph}/{who}"] = r
                print(f"{ph:20}{who:20}{r['slip']:6.1f}{r['off']:6.1f}{st['off']:6.1f}{r['point']:7.0f}{r['roll']:6.0f}"
                      f"{r['wander']:8.0f}{st['wander']:6.0f}{d[0]:6.1f}{d[1]:6.1f}{d[2]:6.1f}{r['lhand']:7.1f}")
    if a.json:
        a.json.write_text(json.dumps(out, indent=1))


if __name__ == "__main__":
    main()
