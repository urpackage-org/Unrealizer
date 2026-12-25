"""Check FBX animations against the glTF export of the same character.

    blender -b --factory-startup --python scripts/blender-fbx-anim-check.py -- \
        <x.fbx> <x.gltf> <out.json> [max_actions]

Imports each file with Blender's own importer, plays every animation (or the
first `max_actions`, spread evenly) and compares the *skinned mesh* at the
start, middle and end of each one: the deformed vertex positions are what a
player sees, so this checks bone keys, bind pose and skin together. Vertices
with more than 4 influences are skipped (glTF keeps only 4). Exit code 0 when
every action is found in both files and every vertex stays within tolerance.
"""

import json
import sys
from pathlib import Path

import bpy
from mathutils import kdtree

TOL = 0.002  # metres (0.2 cm)

argv = sys.argv[sys.argv.index("--") + 1 :]
fbx_path, gltf_path, out_json = (Path(a).resolve() for a in argv[:3])
max_actions = int(argv[3]) if len(argv) > 3 else 0


def short(name):
    """Action name without the FBX importer's `Armature|<take>|<layer>` decoration."""
    parts = name.split("|")
    return parts[1] if len(parts) == 3 else parts[-1]


def load(path):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    if path.suffix.lower() == ".fbx":
        bpy.ops.import_scene.fbx(filepath=str(path), anim_offset=0.0)
    else:
        bpy.ops.import_scene.gltf(filepath=str(path))
    scene = bpy.context.scene
    arm = next(o for o in scene.objects if o.type == "ARMATURE")
    mesh = next(o for o in scene.objects if o.type == "MESH" and o.find_armature() == arm)
    return scene, arm, mesh


def skinned(scene, mesh):
    deps = bpy.context.evaluated_depsgraph_get()
    ev = mesh.evaluated_get(deps)
    data = ev.to_mesh()
    coords = [tuple(ev.matrix_world @ v.co) for v in data.vertices]
    ev.to_mesh_clear()
    return coords


def play(path, wanted=None):
    """{short action name: [(time, coords)]} at start/middle/end of each action."""
    scene, arm, mesh = load(path)
    fps = scene.render.fps / scene.render.fps_base
    rest = [tuple(mesh.matrix_world @ v.co) for v in mesh.data.vertices]
    infl = [sum(1 for g in v.groups if g.weight > 0) for v in mesh.data.vertices]
    if arm.animation_data is None:
        arm.animation_data_create()
    out = {}
    for act in bpy.data.actions:
        name = short(act.name)
        if wanted is not None and name not in wanted:
            continue
        arm.animation_data.action = act
        if hasattr(arm.animation_data, "action_slot") and act.slots:
            arm.animation_data.action_slot = act.slots[0]
        # Bones the action does not key keep whatever pose was last set, so
        # start every action from the rest pose.
        for pb in arm.pose.bones:
            pb.location = (0.0, 0.0, 0.0)
            pb.rotation_quaternion = (1.0, 0.0, 0.0, 0.0)
            pb.rotation_euler = (0.0, 0.0, 0.0)
            pb.scale = (1.0, 1.0, 1.0)
        start, end = act.frame_range
        samples = []
        for frame in (start, (start + end) / 2, end):
            scene.frame_set(int(frame), subframe=frame - int(frame))
            samples.append((frame / fps, skinned(scene, mesh)))
        out[name] = samples
    return rest, infl, out


fbx_rest, fbx_infl, _ = play(fbx_path, wanted=set())
fbx_names = {short(act.name) for act in bpy.data.actions}
_, _, gltf_anims = play(gltf_path)
names = sorted(gltf_anims)
if max_actions and len(names) > max_actions:
    step = len(names) / max_actions
    names = [names[int(i * step)] for i in range(max_actions)]
_, _, fbx_anims = play(fbx_path, wanted=set(names))
gltf_rest, _, _ = play(gltf_path, wanted=set())

tree = kdtree.KDTree(len(gltf_rest))
for i, co in enumerate(gltf_rest):
    tree.insert(co, i)
tree.balance()
# Stacked vertices: any glTF vertex at the same rest spot is a valid partner.
partners = [[j for _, j, _ in tree.find_range(co, 1e-5)] or [tree.find(co)[1]] for co in fbx_rest]

worst = {}
missing = sorted(gltf_anims.keys() - fbx_names)
missing_gltf = sorted(fbx_names - gltf_anims.keys())
for name in names:
    if name not in fbx_anims:
        continue
    err = 0.0
    for (t_f, fc), (t_g, gc) in zip(fbx_anims[name], gltf_anims[name]):
        for i, co in enumerate(fc):
            if fbx_infl[i] > 4:
                continue
            d = min(sum((a - b) ** 2 for a, b in zip(co, gc[j])) ** 0.5 for j in partners[i])
            err = max(err, d)
    worst[name] = err

bad = {n: round(e, 5) for n, e in worst.items() if e > TOL}
report = {
    "fbx": str(fbx_path),
    "gltf_actions": len(gltf_anims),
    "checked": len(worst),
    "missing_in_fbx": missing,
    "missing_in_gltf": missing_gltf,
    "max_vertex_error_m": round(max(worst.values(), default=0.0), 6),
    "worst_action": max(worst, key=worst.get) if worst else None,
    "over_tolerance": bad,
}
report["ok"] = not missing and not missing_gltf and not bad and len(worst) == len(names)
out_json.write_text(json.dumps(report, indent=2))
print("ANIMCHECK", json.dumps(report))
sys.exit(0 if report["ok"] else 1)
