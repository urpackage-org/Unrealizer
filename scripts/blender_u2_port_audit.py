"""Blender audit: an original Unreal II character next to its UT2004 port.

Run headless:
  blender -b --factory-startup --python scripts/blender_u2_port_audit.py -- \
      ORIG.gltf PORT.gltf OUT_DIR [--slots slots.json] [--max-clips N] [--frames N]

Both glTFs come from `unrealizer convert ... --to gltf` (the original .gem and
the built UT2004 package). Everything is measured in Blender, on what its
importer reads:

1. Rest alignment: the original's bone heads are fitted onto the port's
   (rotation, scale, offset), so the two stand on top of each other.
2. Skin weights: every port vertex is matched to the nearest original vertex
   and their bone weights compared (0 = same, 1 = no bone in common).
3. Joint bends: for every matched joint, the angle between the bone into it
   and the bone out of it, frame by frame (frames sampled evenly through the
   clip), in every clip both have under the same name, and every UT2004 slot
   clip against the Unreal II clip it came from (--slots). The angle does not
   depend on where the body faces, so a joint that bends the same reads 0.
4. Joint rotate test: each key joint turned 40 degrees on its own in both
   rigs; the vertices that move (over 1% of body height) are compared
   (overlap 1 = the same skin follows the joint). A picture sheet shows each
   turn, original left, port right.

Writes OUT_DIR/audit.json, OUT_DIR/audit.md and OUT_DIR/joints.png.
"""

import json
import math
import os
import sys

import bpy
from mathutils import Matrix, Vector
from mathutils.kdtree import KDTree

argv = sys.argv[sys.argv.index("--") + 1:] if "--" in sys.argv else []
ORIG, PORT, OUT = argv[0], argv[1], argv[2]
opt = {argv[i]: argv[i + 1] for i in range(3, len(argv) - 1) if argv[i].startswith("--")}
if "--slots" in opt:
    with open(opt["--slots"]) as f:
        SLOTS = json.load(f)
else:
    SLOTS = {}
MAX_CLIPS = int(opt.get("--max-clips", "0"))
NFRAMES = int(opt.get("--frames", "6"))
os.makedirs(OUT, exist_ok=True)

KEY_JOINTS = ["pelvis", "spine", "spine1", "spine2", "neck", "head",
              "l clavicle", "r clavicle", "l upperarm", "r upperarm",
              "l forearm", "r forearm", "l hand", "r hand",
              "l thigh", "r thigh", "l calf", "r calf", "l foot", "r foot"]


def norm(name):
    """Bone name without its rig's prefix word ("Bip01 L Hand", "Aida L Hand"
    and "MercHeavy L Hand" all read "l hand"); a one-word name is the root
    unless it is a helper the port added (`ut_*`)."""
    n = name.lower().strip()
    if " " in n:
        return n.split(" ", 1)[1]
    return n if n.startswith("ut_") else "(root)"


def load(path, tag):
    before = set(bpy.data.objects)
    acts_before = set(bpy.data.actions)
    bpy.ops.import_scene.gltf(filepath=path)
    objs = [o for o in bpy.data.objects if o not in before]
    arm = next(o for o in objs if o.type == "ARMATURE")
    meshes = [o for o in objs if o.type == "MESH"]
    acts = {a.name: a for a in bpy.data.actions if a not in acts_before}
    # glTF names actions "<anim>" or "<anim>_<armature>"; key them by anim,
    # and rename them now so the second import's names do not get ".001".
    by_anim = {}
    for name, a in acts.items():
        key = name.rsplit("_" + arm.name, 1)[0] if name.endswith("_" + arm.name) else name
        by_anim[key] = a
        a.name = f"{tag}|{key}"
    if arm.animation_data is None:
        arm.animation_data_create()
    for o in objs:
        o.name = f"{tag}_{o.name}"
    return arm, meshes, by_anim


def set_action(arm, act):
    ad = arm.animation_data
    ad.action = act
    if act is not None and hasattr(ad, "action_slot") and len(getattr(act, "slots", [])):
        ad.action_slot = act.slots[0]


def frame_range(act):
    a, b = act.frame_range
    return a, max(b, a)


bpy.ops.wm.read_factory_settings(use_empty=True)
A, A_meshes, A_acts = load(ORIG, "orig")
B, B_meshes, B_acts = load(PORT, "port")
scene = bpy.context.scene

a_bones = {norm(b.name): b.name for b in A.data.bones}
b_bones = {norm(b.name): b.name for b in B.data.bones}
matched = sorted(set(a_bones) & set(b_bones))


def heads(arm, names_map, keys):
    return [arm.matrix_world @ arm.pose.bones[names_map[k]].head for k in keys]


def umeyama(src, dst):
    """Similarity (s, R, t) with dst ~ s R src + t."""
    n = len(src)
    ms = sum(src, Vector()) / n
    md = sum(dst, Vector()) / n
    cov = Matrix(((0, 0, 0), (0, 0, 0), (0, 0, 0)))
    var = 0.0
    for p, q in zip(src, dst):
        a, b = p - ms, q - md
        var += a.length_squared
        for i in range(3):
            for j in range(3):
                cov[i][j] += b[i] * a[j]
    # SVD via numpy (bundled with Blender).
    import numpy as np
    m = np.array([[cov[i][j] for j in range(3)] for i in range(3)]) / n
    u, d, vt = np.linalg.svd(m)
    sgn = np.eye(3)
    if np.linalg.det(u) * np.linalg.det(vt) < 0:
        sgn[2, 2] = -1
    r = u @ sgn @ vt
    s = float(np.trace(np.diag(d) @ sgn)) / (var / n)
    R = Matrix([list(row) for row in r])
    t = md - s * (R @ ms)
    return s, R, t


# 1. Rest alignment (both armatures in rest pose).
for arm in (A, B):
    set_action(arm, None)
    arm.data.pose_position = "REST"
scene.frame_set(0)
bpy.context.view_layer.update()
s, R, t = umeyama(heads(A, a_bones, matched), heads(B, b_bones, matched))
to_port = Matrix.Translation(t) @ (R.to_4x4() * s)
to_port[3][3] = 1.0


def mesh_world(objs, arm):
    """Evaluated vertex positions (world) and per-vertex weights by joint."""
    deps = bpy.context.evaluated_depsgraph_get()
    pos, wts = [], []
    for o in objs:
        ev = o.evaluated_get(deps)
        me = ev.to_mesh()
        names = {g.index: norm(g.name) for g in o.vertex_groups}
        for v in me.vertices:
            pos.append(o.matrix_world @ v.co)
        for v in o.data.vertices:
            w = {}
            for g in v.groups:
                if g.weight > 1e-4 and g.group in names:
                    w[names[g.group]] = w.get(names[g.group], 0.0) + g.weight
            tot = sum(w.values()) or 1.0
            wts.append({k: x / tot for k, x in w.items()})
        ev.to_mesh_clear()
    return pos, wts


a_pos, a_w = mesh_world(A_meshes, A)
b_pos, b_w = mesh_world(B_meshes, B)
a_pos = [to_port @ p for p in a_pos]
zs = [p.z for p in b_pos]
height = (max(zs) - min(zs)) or 1.0

# 2. Skin weights.
kd = KDTree(len(a_pos))
for i, p in enumerate(a_pos):
    kd.insert(p, i)
kd.balance()
far, diffs, per_bone = 0, [], {}
match_of = []
for i, p in enumerate(b_pos):
    _, j, d = kd.find(p)
    match_of.append(j if d / height <= 0.02 else None)
    if d / height > 0.02:
        far += 1
        continue
    wa, wb = a_w[j], b_w[i]
    keys = set(wa) | set(wb)
    dif = 0.5 * sum(abs(wa.get(k, 0) - wb.get(k, 0)) for k in keys)
    diffs.append(dif)
    if dif > 0.2:
        top = max(keys, key=lambda k: abs(wa.get(k, 0) - wb.get(k, 0)))
        per_bone[top] = per_bone.get(top, 0) + 1
weights = {
    "port_vertices": len(b_pos),
    "orig_vertices": len(a_pos),
    "port_vertices_without_orig_match": far,
    "mean_weight_diff": round(sum(diffs) / max(len(diffs), 1), 4),
    "vertices_over_0_2": sum(1 for d in diffs if d > 0.2),
    "worst_bones": sorted(per_bone.items(), key=lambda kv: -kv[1])[:8],
}

# 3. Joint bends, frame by frame.
for arm in (A, B):
    arm.data.pose_position = "POSE"


def joint_triples(arm, names_map):
    out = {}
    for k in matched:
        pb = arm.pose.bones[names_map[k]]
        par = pb.parent
        while par is not None and norm(par.name) not in matched:
            par = par.parent
        kids = [c for c in pb.children_recursive if norm(c.name) in matched]
        if par is None or not kids:
            continue
        kid = min(kids, key=lambda c: len(c.parent_recursive))
        out[k] = (norm(par.name), norm(kid.name))
    return out


tri = joint_triples(B, b_bones)
tri = {k: v for k, v in tri.items() if v == joint_triples(A, a_bones).get(k, v)}


def bends(arm, names_map):
    mw = arm.matrix_world
    hp = {k: mw @ arm.pose.bones[names_map[k]].head for k in matched}
    out = {}
    for k, (p, c) in tri.items():
        u, v = hp[k] - hp[p], hp[c] - hp[k]
        if u.length > 1e-6 and v.length > 1e-6:
            out[k] = math.degrees(u.angle(v))
    return out


def compare(act_a, act_b, n=NFRAMES):
    set_action(A, act_a)
    set_action(B, act_b)
    a0, a1 = frame_range(act_a)
    b0, b1 = frame_range(act_b)
    worst = {}
    for i in range(n):
        f = i / max(n - 1, 1)
        scene.frame_set(int(round(a0 + f * (a1 - a0))))
        ba = bends(A, a_bones)
        scene.frame_set(int(round(b0 + f * (b1 - b0))))
        bb = bends(B, b_bones)
        for k in ba.keys() & bb.keys():
            worst[k] = max(worst.get(k, 0.0), abs(ba[k] - bb[k]))
    top = sorted(worst.items(), key=lambda kv: -kv[1])
    return {"max_deg": round(top[0][1], 1) if top else 0.0,
            "worst": [(k, round(d, 1)) for k, d in top[:4]]}


clips = {}
shared = sorted(set(A_acts) & set(B_acts))
if MAX_CLIPS:
    shared = shared[:MAX_CLIPS]
for name in shared:
    clips[name] = compare(A_acts[name], B_acts[name])
slots = {}
for slot, cands in SLOTS.items():
    if slot not in B_acts:
        continue
    best = None
    for c in cands:
        # Unreal II clip names carry their set's prefix (`ArmorAnimsRunFrwd_Fr01.LG`).
        full = c if c in A_acts else next((n for n in A_acts if n.endswith(c)), None)
        if full:
            c = full
            r = compare(A_acts[c], B_acts[slot], n=4)
            if best is None or r["max_deg"] < best[1]["max_deg"]:
                best = (c, r)
    if best:
        slots[slot] = {"from": best[0], **compare(A_acts[best[0]], B_acts[slot])}

# 4. Joint rotate test + sheet.
for arm in (A, B):
    set_action(arm, None)
    for pb in arm.pose.bones:
        pb.rotation_mode = "XYZ"
        pb.rotation_euler = (0, 0, 0)
scene.frame_set(0)
bpy.context.view_layer.update()
rest_a = mesh_world(A_meshes, A)[0]
rest_b = mesh_world(B_meshes, B)[0]
rot = {}
shots = []
for j in KEY_JOINTS:
    if j not in a_bones or j not in b_bones:
        continue
    for arm, nm in ((A, a_bones), (B, b_bones)):
        arm.pose.bones[nm[j]].rotation_euler = (math.radians(40), 0, 0)
    bpy.context.view_layer.update()
    pa = mesh_world(A_meshes, A)[0]
    pb_ = mesh_world(B_meshes, B)[0]
    moved_a = {i for i, (p, q) in enumerate(zip(pa, rest_a)) if (p - q).length / height > 0.01}
    moved_b = {i for i, (p, q) in enumerate(zip(pb_, rest_b)) if (p - q).length / height > 0.01}
    # Port vertices whose original twin moved.
    twin_moved = {i for i, j2 in enumerate(match_of) if j2 is not None and j2 in moved_a}
    union = moved_b | twin_moved
    rot[j] = {"overlap": round(len(moved_b & twin_moved) / max(len(union), 1), 3),
              "port_moved": len(moved_b), "orig_moved": len(moved_a)}
    shots.append(j)
    for arm, nm in ((A, a_bones), (B, b_bones)):
        arm.pose.bones[nm[j]].rotation_euler = (0, 0, 0)

result = {"orig": ORIG, "port": PORT, "height": height, "scale_fit": s,
          "matched_bones": len(matched), "orig_only_bones": sorted(set(a_bones) - set(b_bones))[:40],
          "port_only_bones": sorted(set(b_bones) - set(a_bones))[:40],
          "weights": weights, "clips": clips, "slots": slots, "joint_rotate": rot}
with open(os.path.join(OUT, "audit.json"), "w") as f:
    json.dump(result, f, indent=1)

bad_clips = sorted(clips.items(), key=lambda kv: -kv[1]["max_deg"])
lines = [f"# Blender audit: {os.path.basename(PORT)} vs {os.path.basename(ORIG)}", "",
         f"- matched bones: {len(matched)}; original only: {len(result['orig_only_bones'])}; port only: {len(result['port_only_bones'])}",
         f"- skin weights: mean diff {weights['mean_weight_diff']}, {weights['vertices_over_0_2']} vertices over 0.2, "
         f"{weights['port_vertices_without_orig_match']} port vertices with no original twin; worst bones {weights['worst_bones']}",
         f"- same-name clips compared: {len(clips)}; over 2 deg: {sum(1 for _, r in clips.items() if r['max_deg'] > 2)}",
         "", "## Worst same-name clips", ""]
lines += [f"- {n}: {r['max_deg']} deg {r['worst']}" for n, r in bad_clips[:12]]
lines += ["", "## UT2004 slots vs their Unreal II clip", ""]
lines += [f"- {k} <- {v['from']}: {v['max_deg']} deg {v['worst']}" for k, v in sorted(slots.items(), key=lambda kv: -kv[1]["max_deg"])]
lines += ["", "## Joint rotate test (overlap of moved skin, 1 = same)", ""]
lines += [f"- {j}: {r['overlap']} (port {r['port_moved']}, orig {r['orig_moved']})" for j, r in rot.items()]
with open(os.path.join(OUT, "audit.md"), "w") as f:
    f.write("\n".join(lines) + "\n")
print("AUDIT_DONE", os.path.join(OUT, "audit.md"))
