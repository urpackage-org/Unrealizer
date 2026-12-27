"""Render one pose of several characters side by side, front and side view.

  blender -b --factory-startup --python scripts/blender_pose_sheet.py -- OUT.png \
      LABEL=path.gltf@Action[@0.5] [LABEL=...]

Each entry is a glTF (from `unrealizer convert --to gltf`), the action to pose
(an exact name, else the first whose name ends with it) and where in the clip
(0..1, default 0). Workbench renders, so no GPU heavy lifting. Top row front,
bottom row from the character's side.
"""
import os
import sys

import bpy
from mathutils import Vector

argv = sys.argv[sys.argv.index("--") + 1:]
GUN = None
if "--gun" in argv:
    i = argv.index("--gun")
    GUN = argv[i + 1]
    del argv[i:i + 2]
OUT, entries = argv[0], argv[1:]
SOCKETS = ("ut_righthand", "Bone_weapon", "righthand")


def with_socket(path):
    """Copy of the glTF with an empty node under the gun-hand bone, so the
    gun can ride the same transform UT2004 attaches the weapon to."""
    import json
    with open(path) as f:
        d = json.load(f)
    names = [n.get("name", "") for n in d["nodes"]]
    bone = next((names.index(s) for s in SOCKETS if s in names), None)
    if bone is None:
        return path, None
    d["nodes"].append({"name": "GUNSOCKET"})
    d["nodes"][bone].setdefault("children", []).append(len(d["nodes"]) - 1)
    out = path[:-5] + ".gunsock.gltf"
    with open(out, "w") as f:
        json.dump(d, f)
    return out, names[bone]
bpy.ops.wm.read_factory_settings(use_empty=True)
scene = bpy.context.scene
scene.render.engine = "BLENDER_WORKBENCH"
scene.display.shading.light = "FLAT"
scene.display.shading.color_type = "TEXTURE"
scene.render.resolution_x, scene.render.resolution_y = 360, 520
scene.render.film_transparent = False
world = bpy.data.worlds.new("w")
scene.world = world

tiles = []
for n, e in enumerate(entries):
    label, rest = e.split("=", 1)
    parts = rest.split("@")
    path, act_name = parts[0], parts[1]
    frac = float(parts[2]) if len(parts) > 2 else 0.0
    # In-game mesh scale (port report scale_factor): the gun is drawn at
    # world size, the body at raw size times this.
    # "auto": size the gun so it is as long against this body as against the
    # first entry's (list a stock character first).
    auto = len(parts) > 3 and parts[3] == "auto"
    mesh_scale = 1.0 if (len(parts) <= 3 or auto) else float(parts[3])
    for o in list(bpy.data.objects):
        bpy.data.objects.remove(o)
    # Clear the last character's clips so same-named ones don't get ".001".
    for a in list(bpy.data.actions):
        bpy.data.actions.remove(a)
    acts_before = set(bpy.data.actions)
    sock_bone = None
    if GUN:
        path, sock_bone = with_socket(path)
    bpy.ops.import_scene.gltf(filepath=path)
    arm = next(o for o in bpy.data.objects if o.type == "ARMATURE")
    if GUN and sock_bone:
        sock = next(o for o in bpy.data.objects if o.name.startswith("GUNSOCKET"))
        before = set(bpy.data.objects)
        bpy.ops.import_scene.gltf(filepath=GUN)
        gun_objs = [o for o in bpy.data.objects if o not in before]
        for o in gun_objs:
            if o.parent is None:
                o.parent = sock
                o.matrix_parent_inverse.identity()
                o.scale = (1.0 / mesh_scale,) * 3
        # The gun's own clips are not wanted.
        for o in gun_objs:
            if o.animation_data:
                o.animation_data.action = None
    acts = [a for a in bpy.data.actions if a not in acts_before]
    act = next((a for a in acts if a.name == act_name or a.name == f"{act_name}_{arm.name}"), None) \
        or next((a for a in acts if a.name.split("_" + arm.name)[0].endswith(act_name)), None)
    if arm.animation_data is None:
        arm.animation_data_create()
    if act:
        arm.animation_data.action = act
        if hasattr(arm.animation_data, "action_slot") and len(getattr(act, "slots", [])):
            arm.animation_data.action_slot = act.slots[0]
        a0, a1 = act.frame_range
        scene.frame_set(int(round(a0 + frac * (a1 - a0))))
    bpy.context.view_layer.update()
    deps = bpy.context.evaluated_depsgraph_get()
    pts = []
    for o in bpy.data.objects:
        if o.type == "MESH":
            ev = o.evaluated_get(deps)
            me = ev.to_mesh()
            pts += [o.matrix_world @ v.co for v in me.vertices]
            ev.to_mesh_clear()
    lo = Vector((min(p.x for p in pts), min(p.y for p in pts), min(p.z for p in pts)))
    hi = Vector((max(p.x for p in pts), max(p.y for p in pts), max(p.z for p in pts)))
    mid, h = (lo + hi) / 2, hi.z - lo.z
    if n == 0:
        REF_H = h
    if GUN and sock_bone and auto:
        for o in gun_objs:
            if o.parent == sock:
                o.scale = (h / REF_H,) * 3
        bpy.context.view_layer.update()
    cam_d = bpy.data.cameras.new("c")
    cam_d.type = "ORTHO"
    cam_d.ortho_scale = h * 1.15
    cam = bpy.data.objects.new("c", cam_d)
    scene.collection.objects.link(cam)
    scene.camera = cam
    # glTF imports Y-up as Blender Z-up; characters face -Y.
    # UT2004 pawns face -Y after the glTF import (measured: stock's support
    # hand, ahead of the shoulders in pawn space, lands at -Y). The gun is
    # drawn on the bone without the socket's own turn, the same for every
    # character, so compare guns between tiles, not against the camera.
    for view, d in (("front", Vector((0, -1, 0))), ("side", Vector((1, 0, 0)))):
        cam.location = mid + d * (h * 3)
        cam.rotation_euler = (-d).to_track_quat("-Z", "Y").to_euler()
        f = os.path.join(os.path.dirname(OUT) or ".", f"_tile{n}_{view}.png")
        scene.render.filepath = f
        bpy.ops.render.render(write_still=True)
        tiles.append((n, view, f, f"{label}{' [' + sock_bone + ']' if sock_bone else ''} {act.name.split('_' + arm.name)[0] if act else 'REST'} @{frac}"))

# Compose with Pillow if present, else leave tiles.
try:
    from PIL import Image, ImageDraw
    cols = len(entries)
    sheet = Image.new("RGB", (360 * cols, 520 * 2 + 24), "white")
    dr = ImageDraw.Draw(sheet)
    for n, view, f, lab in tiles:
        im = Image.open(f).convert("RGB")
        sheet.paste(im, (360 * n, 24 + (0 if view == "front" else 520)))
        if view == "front":
            dr.text((360 * n + 4, 4), lab[:58], fill="black")
        os.remove(f)
    sheet.save(OUT)
except ImportError:
    print("tiles left beside", OUT)
print("SHEET_DONE", OUT)
