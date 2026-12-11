#!/usr/bin/env python3
"""Check that a ragdoll's knees and elbows bend the same way as a reference.

Both ragdolls must be fitted to the same .psk skeleton (e.g. the port's own
ragdoll and UT2004's Human.ka Male2 fitted with `unrealizer ragdoll`). Each
knee / elbow hinge is turned to the middle of its limits; the foot or hand
moves back or forward (forward = foot-to-toe). A port joint that moves the
other way from the reference bends backwards in game; one whose limits are
even both ways has no wrong way (null).

  check_ragdoll_bends.py --psk X.psk --ka port.ka --asset A --ref-ka ref.ka --ref-asset B

Prints JSON; exit 1 when a joint disagrees.
"""

from __future__ import annotations

import argparse
import json
import re
import struct
import sys
from pathlib import Path

import numpy as np

JOINTS = [("l calf", "l foot"), ("r calf", "r foot"), ("l forearm", "l hand"), ("r forearm", "r hand")]


def psk_bones(path: Path):
    d = path.read_bytes()
    i, out = 0, []
    while i < len(d):
        cid = d[i:i + 20].split(b"\0")[0].decode(errors="replace")
        sz, cnt = struct.unpack_from("<ii", d, i + 24)
        i += 32
        if cid.startswith("REFSKELT"):
            for k in range(cnt):
                o = i + k * sz
                name = d[o:o + 64].split(b"\0")[0].decode(errors="replace").strip()
                par = struct.unpack_from("<i", d, o + 72)[0]
                q = struct.unpack_from("<4f", d, o + 76)
                p = struct.unpack_from("<3f", d, o + 92)
                out.append((name, par, q, p))
        i += sz * cnt
    return out


def qmat(q):
    x, y, z, w = q
    return np.array([[1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
                     [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
                     [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)]])


def rot(a, t):
    a = a / np.linalg.norm(a)
    k = np.array([[0, -a[2], a[1]], [a[2], 0, -a[0]], [-a[1], a[0], 0]])
    return np.eye(3) + np.sin(t) * k + (1 - np.cos(t)) * k @ k


def directions(psk: Path, ka: Path, asset: str) -> dict[str, float | None]:
    bones = psk_bones(psk)
    names = [b[0].lower() for b in bones]
    s = np.diag([1, -1, 1.0])  # ActorX is Y-mirrored against the engine (ragdoll space)
    w, pos = [], []
    for i, (_, par, q, p) in enumerate(bones):
        r = s @ qmat(q).T @ s
        pp = s @ np.array(p)
        if i == 0:
            w.append(r)
            pos.append(pp)
        else:
            w.append(w[par] @ r)
            pos.append(pos[par] + w[par] @ pp)

    def idx(suffix):
        hits = [i for i, n in enumerate(names) if n.split(" ", 1)[-1] == suffix]
        return hits[0] if hits else None

    toe, foot = idx("l toe0"), idx("l foot")
    if toe is None or foot is None:
        raise SystemExit(f"{psk}: no L Foot / L Toe0 to tell forward")
    fwd = pos[toe] - pos[foot]
    fwd[2] = 0
    fwd /= np.linalg.norm(fwd)
    text = ka.read_text(errors="replace")
    m = re.search(r'<ASSET id="%s".*?</ASSET>' % re.escape(asset), text, re.S | re.I)
    if not m:
        raise SystemExit(f"{ka}: no asset {asset}")
    a = m.group(0)
    out: dict[str, float | None] = {}
    for part, tip in JOINTS:
        j = re.search(r'<JOINT[^>]*part1="[^"]* %s"[^>]*type="hinge">(.*?)</JOINT>' % part, a, re.S | re.I)
        c, t = idx(part), idx(tip)
        if not j or c is None or t is None:
            out[part] = None
            continue
        body = j.group(1)
        g = lambda k: float(re.search(f"<{k}>([^<]+)<", body).group(1))
        axis = np.array([float(v) for v in re.search("<PRIMARY_AXIS1>([^<]+)<", body).group(1).split(",")])
        mid = (g("HIGH_LIMIT") + g("LOW_LIMIT")) / 2
        if abs(mid) < 1e-3:
            # Limits even both ways (U2 heavy armor elbows): no wrong way.
            out[part] = None
            continue
        f = pos[t] - pos[c]
        d = rot(w[c] @ axis, mid) @ f - f
        out[part] = round(float(d @ fwd), 2)
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--psk", type=Path, required=True)
    ap.add_argument("--ka", type=Path, required=True)
    ap.add_argument("--asset", required=True)
    ap.add_argument("--ref-ka", type=Path, required=True)
    ap.add_argument("--ref-asset", required=True)
    a = ap.parse_args()
    mine = directions(a.psk, a.ka, a.asset)
    ref = directions(a.psk, a.ref_ka, a.ref_asset)
    report, ok = {}, True
    for part, _ in JOINTS:
        m, r = mine[part], ref[part]
        same = None if m is None or r is None else (m > 0) == (r > 0)
        ok = ok and same is not False
        report[part] = {"moves": m, "reference_moves": r, "same_way": same}
    print(json.dumps({"asset": a.asset, "ok": ok, "joints": report}))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
