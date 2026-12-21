#!/usr/bin/env python3
"""Compare a port's moves with the stock UT2004 body's moves, by motion alone.

    motion_check.py match  <port.psa> <stock.psa>   closest stock clip per slot
    motion_check.py smooth <port.psa> <stock.psa>   joints that jerk more than stock's

Each PSA needs its PSK beside it. `match` ignores clip names: it compares the
paths of knees, ankles, chest and head about the hips, sized by leg length, at
the best phase. `smooth` takes the change in every joint's turning speed from
one frame to the next, loop seam included, in degrees per (1/30 s) squared.
"""
import math
import struct
import sys
from pathlib import Path

import numpy as np

LOOPS = ("Run", "Walk", "Swim", "Idle", "Crouch", "Turn", "Rifle", "Biggun")
ONE_SHOT = ("Crouch_Aimed", "Rifle_Aimed", "Biggun_Aimed")
JOINTS = ["L Calf", "R Calf", "L Foot", "R Foot", "Spine2", "Head"]
WATCHED = ["Pelvis", "Spine1", "Spine2", "Neck", "Head"] + [
    f"{s} {b}" for s in "LR" for b in ("Clavicle", "UpperArm", "Forearm", "Hand", "Thigh", "Calf", "Foot")
]


def chunks(path):
    data, at, out = Path(path).read_bytes(), 0, {}
    while at + 32 <= len(data):
        name = data[at : at + 20].split(b"\0")[0].decode()
        size, count = struct.unpack_from("<ii", data, at + 24)
        at += 32
        out[name] = (size, count, data[at : at + size * count])
        at += size * count
    return out


def text(raw):
    return raw.split(b"\0")[0].decode("latin1").strip()


def qmul(a, b):
    ax, ay, az, aw = np.moveaxis(a, -1, 0)
    bx, by, bz, bw = np.moveaxis(b, -1, 0)
    return np.stack(
        [
            aw * bx + ax * bw + ay * bz - az * by,
            aw * by - ax * bz + ay * bw + az * bx,
            aw * bz + ax * by - ay * bx + az * bw,
            aw * bw - ax * bx - ay * by - az * bz,
        ],
        -1,
    )


def conj(q):
    return q * np.array([-1, -1, -1, 1])


def rotate(q, v):
    u, w = q[..., :3], q[..., 3:]
    t = 2 * np.cross(u, v)
    return v + w * t + np.cross(u, t)


class Body:
    def __init__(self, psa):
        psa = Path(psa)
        size, count, raw = chunks(psa.with_suffix(".psk"))["REFSKELT"]
        rows = [raw[i * size : (i + 1) * size] for i in range(count)]
        self.names = [text(r[:64]).lower() for r in rows]
        self.parents = [struct.unpack_from("<i", r, 72)[0] for r in rows]
        bind = np.array([struct.unpack_from("<7f", r, 76) for r in rows])
        q, p = self.fk(bind[None, :, 4:7], bind[None, :, :4])
        self.leg = sum(
            np.linalg.norm(p[0, self.bone(a)] - p[0, self.bone(b)])
            for a, b in (("L Thigh", "L Calf"), ("L Calf", "L Foot"))
        )
        # Right and up from the bind pose, so either game's axes will do.
        up = p[0, self.bone("Neck")] - (p[0, self.bone("L Foot")] + p[0, self.bone("R Foot")]) / 2
        up = np.eye(3)[np.argmax(abs(up))] * np.sign(up[np.argmax(abs(up))])
        right = p[0, self.bone("R Thigh")] - p[0, self.bone("L Thigh")]
        right -= up * right.dot(up)
        right = np.eye(3)[np.argmax(abs(right))] * np.sign(right[np.argmax(abs(right))])
        self.axes = np.stack([np.cross(up, right), right, up])
        c = chunks(psa)
        order = [text(c["BONENAMES"][2][i * c["BONENAMES"][0] :][:64]).lower() for i in range(c["BONENAMES"][1])]
        assert order == self.names, "PSA and PSK bones differ"
        size, count, raw = c["ANIMINFO"]
        _, _, keys = c["ANIMKEYS"]
        keys = np.frombuffer(keys, "<f4").reshape(-1, count and 8)
        self.clips, n = {}, len(order)
        for i in range(count):
            row = raw[i * size : (i + 1) * size]
            rate = struct.unpack_from("<f", row, size - 16)[0]
            first, frames = struct.unpack_from("<ii", row, size - 8)
            if frames > 0:
                k = keys[first * n : (first + frames) * n].reshape(frames, n, 8)
                self.clips[text(row[:64])] = (k, rate)

    def bone(self, name):
        return self.names.index("bip01 " + name.lower())

    def fk(self, t, q):
        q, t = q.astype(float), t.astype(float)
        gq, gt = np.zeros_like(q), np.zeros_like(t)
        for i, parent in enumerate(self.parents):
            if i == 0:
                gq[:, 0], gt[:, 0] = q[:, 0], t[:, 0]
                continue
            gq[:, i] = qmul(gq[:, parent], conj(q[:, i]))
            gt[:, i] = gt[:, parent] + rotate(gq[:, parent], t[:, i])
        return gq, gt

    def pose(self, clip):
        k, rate = self.clips[clip]
        q, p = self.fk(k[:, :, :3], k[:, :, 3:7])
        return q, p, rate


def loops(name):
    name = name.removeprefix("U2_")
    return name.startswith(LOOPS) and not name.startswith(ONE_SHOT)


def path(body, clip, samples=16):
    """Joint paths about the hips in leg lengths: forward, right, up."""
    _, p, _ = body.pose(clip)
    hips = (p[:, body.bone("L Thigh")] + p[:, body.bone("R Thigh")]) / 2
    x = np.stack([p[:, body.bone(j)] - hips for j in JOINTS], 1) @ body.axes.T / body.leg
    n = len(x)
    at = np.arange(samples) / samples * n if loops(clip) else np.linspace(0, n - 1, samples)
    a = np.floor(at).astype(int)
    f = (at - a)[:, None, None]
    return x[a % n] * (1 - f) + x[(a + 1) % n if loops(clip) else np.minimum(a + 1, n - 1)] * f


def gap(a, b, cyclic):
    shifts = range(len(a)) if cyclic else [0]
    return min(math.sqrt(((np.roll(a, s, 0) - b) ** 2).sum(-1).mean()) for s in shifts)


def match(port, stock):
    skip = ("Vehicle", "Weapon_Switch", "Gesture", "PThrust", "AssSmack", "ThroatCut", "Specific")
    theirs = {n: path(stock, n) for n in stock.clips if not n.startswith(skip)}
    have = {n.lower() for n in port.clips}
    print("stock moves the port lacks:", ", ".join(n for n in stock.clips if n.lower() not in have) or "none")
    print(f"{'slot':20}{'same name':>10}   closest by motion")
    for name in sorted(port.clips):
        if name.lower() not in {n.lower() for n in theirs}:
            continue  # U2's own helper clips fill no UT2004 slot
        ours = path(port, name)
        score = sorted(
            (gap(ours, t, loops(name)), n) for n, t in theirs.items() if loops(n) == loops(name)
        )
        own = next((s for s, n in score if n.lower() == name.lower()), float("nan"))
        flag = "" if name.lower() in [n.lower() for _, n in score[:3]] else "  <-- check"
        print(f"{name:20}{own:10.2f}   " + ", ".join(f"{n} {s:.2f}" for s, n in score[:3]) + flag)


def jerk(body, clip):
    q, _, rate = body.pose(clip)
    if len(q) < 4:
        return {}
    if loops(clip):
        q = np.concatenate([q, q[:2]])
    step = qmul(q[1:], conj(q[:-1]))
    step *= np.sign(step[..., 3:] + 1e-12)
    half = np.arctan2(np.linalg.norm(step[..., :3], axis=-1), step[..., 3])
    speed = step[..., :3] / np.maximum(np.linalg.norm(step[..., :3], axis=-1, keepdims=True), 1e-9)
    speed = speed * np.degrees(2 * half)[..., None] * rate / 30
    change = np.linalg.norm(np.diff(speed, axis=0), axis=-1) * rate / 30
    return {b: (change[:, body.bone(b)].max(), int(change[:, body.bone(b)].argmax()) + 1) for b in WATCHED}


def smooth(port, stock, floor=12.0, factor=1.5):
    bad = 0
    for name in sorted(port.clips):
        base = name.removeprefix("U2_")
        model = next((s for s in stock.clips if s.lower() == base.lower()), "RunF")
        ours, theirs = jerk(port, name), jerk(stock, model)
        rough = {
            b: v for b, v in ours.items() if v[0] > max(floor, factor * theirs.get(b, (0, 0))[0])
        }
        if rough:
            bad += 1
            worst = sorted(rough, key=lambda b: -rough[b][0])[:4]
            print(f"{name:20}" + ", ".join(
                f"{b} {rough[b][0]:.0f}@{rough[b][1]} (stock {theirs.get(b, (0, 0))[0]:.0f})" for b in worst))
    print(f"{bad} of {len(port.clips)} clips jerk more than stock")


if __name__ == "__main__":
    if len(sys.argv) != 4 or sys.argv[1] not in ("match", "smooth"):
        sys.exit(__doc__)
    {"match": match, "smooth": smooth}[sys.argv[1]](Body(sys.argv[2]), Body(sys.argv[3]))
