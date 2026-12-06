# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Blender round-trip check for a glTF that Unrealizer wrote.

Usage:
    blender -b --factory-startup --python scripts/blender-roundtrip.py -- <model.gltf> <out-dir>

Imports the glTF, exports it again as .glb, imports that into an empty scene,
and compares what survived: triangles, bones, animations, materials and
images. Writes <out-dir>/roundtrip.json and exits 1 if anything was lost or
the first import has no mesh. Used by scripts/test-all (local tier).
"""

import json
import sys
from pathlib import Path

import bpy

argv = sys.argv[sys.argv.index("--") + 1 :]
src, out_dir = Path(argv[0]).resolve(), Path(argv[1]).resolve()
out_dir.mkdir(parents=True, exist_ok=True)


def reset():
    bpy.ops.wm.read_factory_settings(use_empty=True)


def stats():
    meshes = [o for o in bpy.data.objects if o.type == "MESH"]
    tris = 0
    for o in meshes:
        o.data.calc_loop_triangles()
        tris += len(o.data.loop_triangles)
    bones = sum(len(o.data.bones) for o in bpy.data.objects if o.type == "ARMATURE")
    return {
        "meshes": len(meshes),
        "triangles": tris,
        "bones": bones,
        "actions": len(bpy.data.actions),
        "materials": len([m for m in bpy.data.materials if m.users]),
        "images": len([i for i in bpy.data.images if i.users and i.source == "FILE"]),
    }


reset()
bpy.ops.import_scene.gltf(filepath=str(src))
first = stats()
glb = out_dir / "roundtrip.glb"
bpy.ops.export_scene.gltf(filepath=str(glb), export_format="GLB", export_animations=True)
reset()
bpy.ops.import_scene.gltf(filepath=str(glb))
second = stats()

problems = []
if first["meshes"] == 0 or first["triangles"] == 0:
    problems.append("first import has no triangles")
for key in ("triangles", "bones", "actions", "materials"):
    if second[key] < first[key]:
        problems.append(f"{key}: {first[key]} -> {second[key]}")
if second["images"] < first["images"]:
    problems.append(f"images: {first['images']} -> {second['images']}")

report = {"source": str(src), "import": first, "reimport": second, "problems": problems}
(out_dir / "roundtrip.json").write_text(json.dumps(report, indent=1))
print(json.dumps(report))
sys.exit(1 if problems else 0)
