#!/usr/bin/env python3
"""Compare the animations Unreal imported with the FBX animation files.

    fbx_anim_compare.py <character_dir> <ue_dump.json>

`character_dir` is a `convert --to fbx` folder (`<Stem>.fbx` plus
`<Stem>_Anims/*.fbx`); `ue_dump.json` comes from scripts/ue_fbx_skin_dump.py.
Each animation FBX is evaluated here (linear keys, Lcl Translation and Euler
XYZ Lcl Rotation, chained down the bone tree) at the frames Unreal sampled, and
every bone's position is compared with Unreal's component-space pose. The
axis change file -> Unreal comes from the character's bind-pose bone heads.
Also checks each take's length and frame count. Prints a JSON report; exit 0
when every animation imported and every bone is within POS_TOL.

The FBX SDK behind Unreal's importer snaps a bone's local rotation whose
Euler XYZ Y angle is within ~0.08 degrees of +-90 (1 - |sin Y| < 1e-6) to
exactly 90, whatever the file's rotation order or pre-rotation. A sample off
by more than POS_TOL is re-evaluated with that snap (SDK_GIMBAL_EPS); if it
then matches,
it is reported under `fbx_sdk_gimbal_snap` instead of as a failure.
"""
import bisect
import json
import math
import os
import sys

from fbx_skin_compare import best_frame, child, fbx_skin, fold, read_fbx

POS_TOL = 0.01  # cm
KTIME = 46186158000
SDK_GIMBAL_EPS = 1e-6  # 1 - |sin(Y)| below which the FBX SDK snaps Y to +-90


def p70(node):
    """Properties70 of a node as {name: values}."""
    props = child(node, "Properties70")
    return {p[1][0].decode(): p[1][4:] for p in (props[2] if props else [])}


def obj_name(o):
    return o[1][1].split(b"\x00\x01")[0].decode()


# FBX RotationOrder enum -> axes in the order they apply (first applies first).
ORDERS = {0: (0, 1, 2), 1: (0, 2, 1), 2: (1, 2, 0), 3: (1, 0, 2), 4: (2, 0, 1), 5: (2, 1, 0)}


def axis_rot(axis, deg):
    c, s = math.cos(math.radians(deg)), math.sin(math.radians(deg))
    m = [[1.0 if i == j else 0.0 for j in range(3)] for i in range(3)]
    a, b = (axis + 1) % 3, (axis + 2) % 3
    m[a][a], m[a][b], m[b][a], m[b][b] = c, -s, s, c
    return m


def mat_trs(t, r_deg, order=0):
    """4x4 (row-major) for translate * rotation; rotation order ABC applies
    A first: R = Rc * Rb * Ra (eEulerXYZ: Rz * Ry * Rx)."""
    a, b, c = ORDERS[order]
    m3 = lambda p, q: [[sum(p[i][k] * q[k][j] for k in range(3)) for j in range(3)] for i in range(3)]
    r = m3(axis_rot(c, r_deg[c]), m3(axis_rot(b, r_deg[b]), axis_rot(a, r_deg[a])))
    return [[r[0][0], r[0][1], r[0][2], t[0]],
            [r[1][0], r[1][1], r[1][2], t[1]],
            [r[2][0], r[2][1], r[2][2], t[2]],
            [0.0, 0.0, 0.0, 1.0]]


def mul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(4)) for j in range(4)] for i in range(4)]


def interp(times, values, t):
    if t <= times[0]:
        return values[0]
    if t >= times[-1]:
        return values[-1]
    hi = bisect.bisect_right(times, t)
    lo = hi - 1
    a = (t - times[lo]) / (times[hi] - times[lo])
    return values[lo] + (values[hi] - values[lo]) * a


def load_take(path):
    """Bone tree, bind locals, curves and frame rate of one animation FBX."""
    top = read_fbx(path)
    root = ("", [], top)
    objects = {o[1][0]: o for o in child(root, "Objects")[2]}
    conns = [c[1] for c in child(root, "Connections")[2]]
    fps = p70(child(root, "GlobalSettings")).get("CustomFrameRate", [30.0])[0]
    bones = {i: o for i, o in objects.items() if o[0] == "Model"}
    parent = {}
    for c in conns:
        if c[0] == b"OO" and c[1] in bones and c[2] in bones:
            parent[c[1]] = c[2]
    bind = {}
    for i, o in bones.items():
        props = p70(o)
        bind[i] = {"T": list(props.get("Lcl Translation", [0, 0, 0])),
                   "R": list(props.get("Lcl Rotation", [0, 0, 0])),
                   "order": props.get("RotationOrder", [0])[0]}
    # curve node -> (bone, "T"/"R"); curve -> (node, axis)
    node_target = {c[1]: (c[2], c[3].decode()) for c in conns
                   if c[0] == b"OP" and objects.get(c[1], ("",))[0] == "AnimationCurveNode"}
    curves = {}
    for c in conns:
        if c[0] == b"OP" and objects.get(c[1], ("",))[0] == "AnimationCurve" and c[2] in node_target:
            bone, prop = node_target[c[2]]
            curve = objects[c[1]]
            times = [k / KTIME for k in child(curve, "KeyTime")[1][0]]
            values = child(curve, "KeyValueFloat")[1][0]
            axis = "XYZ".index(c[3].decode()[-1])
            kind = "T" if prop == "Lcl Translation" else "R"
            curves.setdefault(bone, {}).setdefault(kind, [None, None, None])[axis] = (times, values)
    stack = next(o for o in objects.values() if o[0] == "AnimationStack")
    stop = p70(stack)["LocalStop"][0] / KTIME
    return bones, parent, bind, curves, fps, stop


def gimbal_snap(m):
    """The FBX SDK's view of a local matrix whose XYZ Y is near +-90: Y
    exactly +-90, Z 0, X carrying the rest."""
    sy = -m[2][0]
    if 1 - abs(sy) >= SDK_GIMBAL_EPS:
        return m
    x = math.degrees(math.atan2(sy * m[0][1], m[1][1]))
    return mat_trs([m[0][3], m[1][3], m[2][3]], [x, math.copysign(90.0, sy), 0.0])


def pose(take, t, sdk_snap=False):
    """Global position of every bone at time t, by bone name."""
    bones, parent, bind, curves, _, _ = take
    local = {}
    for i in bones:
        trs = {"T": list(bind[i]["T"]), "R": list(bind[i]["R"])}
        for kind, axes in curves.get(i, {}).items():
            for a, c in enumerate(axes):
                if c:
                    trs[kind][a] = interp(c[0], c[1], t)
        local[i] = mat_trs(trs["T"], trs["R"], bind[i]["order"])
        if sdk_snap:
            local[i] = gimbal_snap(local[i])
    glob = {}

    def g(i):
        if i not in glob:
            glob[i] = mul(g(parent[i]), local[i]) if i in parent else local[i]
        return glob[i]

    return {obj_name(bones[i]): (g(i)[0][3], g(i)[1][3], g(i)[2][3]) for i in bones}


def main():
    char_dir, dump_path = sys.argv[1:3]
    mesh = sorted(f for f in os.listdir(char_dir) if f.endswith(".fbx"))[0]
    anim_dir = os.path.join(char_dir, mesh[:-4] + "_Anims")
    with open(dump_path) as f:
        dump = json.load(f)
    _, _, heads = fbx_skin(os.path.join(char_dir, mesh))
    ue_heads = {fold(b): p for b, p in dump["bone_heads"].items()}
    names = [n for n in heads if fold(n) in ue_heads]
    to_ue, perm, signs = best_frame([heads[n] for n in names], [ue_heads[fold(n)] for n in names])

    files = sorted(f[:-4] for f in os.listdir(anim_dir) if f.endswith(".fbx")) if os.path.isdir(anim_dir) else []
    ue_anims = dump.get("anims", {})
    worst, worst_name, bad, missing, timing, gimbal = 0.0, None, [], [], [], []
    for stem in files:
        ue = ue_anims.get(stem)
        if not ue or "error" in ue:
            missing.append(stem)
            continue
        take = load_take(os.path.join(anim_dir, stem + ".fbx"))
        fps, stop = take[4], take[5]
        if abs(ue["length"] - stop) > 1e-3 or ue["frames"] != round(stop * fps):
            timing.append({"anim": stem, "ue_length": ue["length"], "fbx_length": stop,
                           "ue_frames": ue["frames"], "fbx_frames": round(stop * fps)})
        def error(snap):
            err = 0.0
            for t, ue_pos in ue["samples"]:
                ue_fold = {fold(k): v for k, v in ue_pos.items()}
                for name, p in pose(take, t, snap).items():
                    u = ue_fold.get(fold(name))
                    if u is not None:
                        err = max(err, max(abs(a - b) for a, b in zip(to_ue(p), u)))
            return err

        err = error(False)
        if err > POS_TOL:
            snapped = error(True)
            if snapped <= POS_TOL:
                gimbal.append([stem, round(err, 4)])
                err = snapped
            else:
                bad.append([stem, round(err, 4)])
        if err > worst:
            worst, worst_name = err, stem
    report = {
        "dir": char_dir,
        "anim_files": len(files),
        "imported": len(files) - len(missing),
        "not_imported": missing,
        "timing_mismatch": timing,
        "axis_map": {"perm": perm, "signs": signs},
        "max_bone_error_cm": round(worst, 5),
        "worst_anim": worst_name,
        "over_tolerance": sorted(bad, key=lambda x: -x[1])[:20],
        "fbx_sdk_gimbal_snap": sorted(gimbal, key=lambda x: -x[1]),
    }
    report["ok"] = not missing and not timing and not bad
    print(json.dumps(report))
    sys.exit(0 if report["ok"] else 1)


if __name__ == "__main__":
    main()
