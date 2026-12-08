"""Check an Unrealizer FBX character against the glTF of the same character.

    blender -b --factory-startup --python scripts/blender-fbx-check.py -- \
        <x.fbx> <x.gltf> <out.json> [<render.png>]

Imports both files with Blender's own importers and compares, in metres:
vertex positions (nearest match), bone head positions by name, and skin weights
per vertex. glTF keeps at most 4 weights per vertex, so weights are compared only
where the FBX vertex has 4 or fewer; vertices with more are counted separately.
FBX keeps the source weights as stored; glTF renormalizes them to sum to 1, so
FBX weights are normalized before comparing.
Exit code 0 when positions, bones and weights agree.
"""

import json
import sys
from pathlib import Path

import bpy
from mathutils import kdtree

POS_TOL = 1e-4  # metres (0.01 cm)
WEIGHT_TOL = 1e-3

argv = sys.argv[sys.argv.index("--") + 1 :]
fbx_path, gltf_path, out_json = (Path(a).resolve() for a in argv[:3])
render_png = Path(argv[3]).resolve() if len(argv) > 3 else None


def fold(name):
    return name.replace(" ", "_").replace("-", "_").lower()


def load(path):
    bpy.ops.wm.read_factory_settings(use_empty=True)
    if path.suffix.lower() == ".fbx":
        bpy.ops.import_scene.fbx(filepath=str(path))
    else:
        bpy.ops.import_scene.gltf(filepath=str(path))
    arms = [o for o in bpy.context.scene.objects if o.type == "ARMATURE"]
    meshes = [o for o in bpy.context.scene.objects if o.type == "MESH"]
    heads = {}
    for arm in arms:
        for b in arm.data.bones:
            heads[fold(b.name)] = tuple(arm.matrix_world @ b.head_local)
    verts, weights = [], []
    for ob in meshes:
        names = [fold(g.name) for g in ob.vertex_groups]
        for v in ob.data.vertices:
            verts.append(tuple(ob.matrix_world @ v.co))
            weights.append({names[g.group]: g.weight for g in v.groups if g.weight > 0})
    return {"bones": heads, "verts": verts, "weights": weights, "armatures": len(arms),
            "meshes": len(meshes)}


fbx = load(fbx_path)
gltf = load(gltf_path)

tree = kdtree.KDTree(len(gltf["verts"]))
for i, co in enumerate(gltf["verts"]):
    tree.insert(co, i)
tree.balance()

max_pos = 0.0
max_w = 0.0
over_4 = 0
bad_weights = 0
max_infl = 0
sum_lo, sum_hi = 2.0, 0.0
for co, w in zip(fbx["verts"], fbx["weights"]):
    _, j, dist = tree.find(co)
    max_pos = max(max_pos, dist)
    max_infl = max(max_infl, len(w))
    if w:
        total = sum(w.values())
        sum_lo, sum_hi = min(sum_lo, total), max(sum_hi, total)
    if len(w) > 4:
        over_4 += 1
        continue
    # glTF weights are renormalized to sum to 1; FBX keeps the source values.
    w = {k: v / total for k, v in w.items()} if w else w
    # Several vertices can share a position (UV seams, stacked parts): take
    # the best-matching weights among all glTF vertices at this spot.
    def weight_diff(g):
        return max((abs(w.get(k, 0.0) - g.get(k, 0.0)) for k in set(w) | set(g)), default=0.0)

    same_spot = [i for _, i, d in tree.find_range(co, max(dist, POS_TOL))] or [j]
    diff = min(weight_diff(gltf["weights"][i]) for i in same_spot)
    max_w = max(max_w, diff)
    bad_weights += diff > WEIGHT_TOL

shared = set(fbx["bones"]) & set(gltf["bones"])
max_bone = max(
    (sum((a - b) ** 2 for a, b in zip(fbx["bones"][n], gltf["bones"][n])) ** 0.5 for n in shared),
    default=0.0,
)
fbx_skin_bones = {k for w in fbx["weights"] for k in w}
report = {
    "fbx": str(fbx_path),
    "fbx_vertices": len(fbx["verts"]),
    "gltf_vertices": len(gltf["verts"]),
    "fbx_bones": len(fbx["bones"]),
    "gltf_bones": len(gltf["bones"]),
    "bones_missing_in_fbx": sorted(set(gltf["bones"]) - set(fbx["bones"])),
    "weighted_bones_missing_in_gltf": sorted(fbx_skin_bones - set(gltf["bones"])),
    "max_vertex_offset_m": max_pos,
    "max_bone_head_offset_m": max_bone,
    "max_weight_diff": max_w,
    "vertices_weight_mismatch": bad_weights,
    "vertices_over_4": over_4,
    "fbx_max_influences": max_infl,
    "fbx_weight_sum_range": [round(sum_lo, 4), round(sum_hi, 4)],
}
report["ok"] = (
    fbx["armatures"] == 1
    and max_pos <= POS_TOL
    and max_bone <= POS_TOL
    and bad_weights == 0
    and not report["weighted_bones_missing_in_gltf"]
    and 0.98 <= sum_lo
    and sum_hi <= 1.02
)

if render_png:
    load(fbx_path)
    scene = bpy.context.scene
    cam_data = bpy.data.cameras.new("cam")
    cam = bpy.data.objects.new("cam", cam_data)
    scene.collection.objects.link(cam)
    scene.camera = cam
    obs = [o for o in scene.objects if o.type == "MESH"]
    lo = [min(c[i] for o in obs for c in (o.matrix_world @ v.co for v in o.data.vertices)) for i in range(3)]
    hi = [max(c[i] for o in obs for c in (o.matrix_world @ v.co for v in o.data.vertices)) for i in range(3)]
    mid = [(a + b) / 2 for a, b in zip(lo, hi)]
    size = max(b - a for a, b in zip(lo, hi))
    cam_data.type = "ORTHO"
    cam_data.ortho_scale = size * 1.15
    # Blender is Z-up; look from -Y (the character's front after import).
    cam.location = (mid[0], mid[1] - size * 3, mid[2])
    cam.rotation_euler = (1.5708, 0, 0)
    cam_data.clip_end = size * 10
    scene.render.engine = "BLENDER_WORKBENCH"
    scene.display.shading.light = "STUDIO"
    scene.display.shading.color_type = "MATERIAL"
    scene.render.resolution_x = scene.render.resolution_y = 512
    scene.render.filepath = str(render_png)
    bpy.ops.render.render(write_still=True)
    report["render"] = str(render_png)

out_json.write_text(json.dumps(report, indent=2))
print("FBXCHECK", json.dumps(report))
sys.exit(0 if report["ok"] else 1)
