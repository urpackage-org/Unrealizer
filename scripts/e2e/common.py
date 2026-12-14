#!/usr/bin/env python3
"""Shared discovery, strict artifact validators, and parallel Blender 5.3
verification helpers for Unrealizer end-to-end test suites.

Also serves as the Blender-side worker script when invoked with:
  blender -b --factory-startup --python scripts/e2e/common.py -- --blender-batch <manifest.json>
  PYTHONPATH=blender blender -b --factory-startup --python scripts/e2e/common.py -- --blender-addon-test <manifest.json>
"""

from __future__ import annotations

import base64
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import math
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import urllib.parse
import xml.etree.ElementTree as ET
import zipfile

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
DEFAULT_CLI = Path.home() / ".local/bin/unrealizer"
BLENDER_BIN = Path("/usr/bin/blender")
STEAM_ROOT = Path.home() / ".local/share/Steam/steamapps/common"
NAS_ROOT = Path("/mnt/truenas-nfs/archive/projects/UNREAL")

UT4_PAK = (
    NAS_ROOT
    / "UnrealTournament4/UnrealTournament/UnrealTournament/Content/Paks/UnrealTournament-WindowsNoEditor.pak"
)
UC2_ROOT = NAS_ROOT / "UC2004"

ALL_GAMES = ("unreal_gold", "ut99", "unreal2", "ut2004", "uc2", "ut3", "ut4")


# ---------------------------------------------------------------------------
# Blender worker entrypoints (run inside Blender's bundled Python)
# ---------------------------------------------------------------------------


def _blender_run_batch(manifest_path: Path) -> int:
    import bpy
    from mathutils import Vector

    out_path = Path(str(manifest_path) + ".out.json")
    out_path.unlink(missing_ok=True)
    items = json.loads(manifest_path.read_text())
    results = []
    for item in items:
        rec = {
            "id": item["id"],
            "path": item.get("gltf") or item.get("path"),
            "kind": item.get("kind", "gltf"),
            "ok": False,
            "error": None,
            "meshes": 0,
            "verts": 0,
            "polys": 0,
            "armatures": 0,
            "actions": 0,
            "has_armature_mod": False,
            "max_displacement": None,
        }
        try:
            bpy.ops.wm.read_factory_settings(use_empty=True)
            for obj in list(bpy.data.objects):
                bpy.data.objects.remove(obj, do_unlink=True)

            fpath = str(item.get("gltf") or item.get("path"))
            kind = item.get("kind", "gltf")
            if kind == "fbx":
                bpy.ops.import_scene.fbx(filepath=fpath)
            else:
                bpy.ops.import_scene.gltf(filepath=fpath)

            armatures = [o for o in bpy.data.objects if o.type == "ARMATURE"]
            bone_shapes = {
                pb.custom_shape
                for a in armatures
                for pb in a.pose.bones
                if pb.custom_shape is not None
            }
            meshes = [
                o for o in bpy.data.objects if o.type == "MESH" and o not in bone_shapes
            ]
            verts = sum(len(m.data.vertices) for m in meshes)
            polys = sum(len(m.data.polygons) for m in meshes)
            has_arm_mod = any(
                md.type == "ARMATURE" for m in meshes for md in m.modifiers
            )
            actions = list(bpy.data.actions)

            errs = []
            if not meshes:
                errs.append("no meshes imported")
            if verts == 0:
                errs.append("0 vertices in Blender")
            if polys == 0 and not item.get("allow_zero_polys"):
                errs.append("0 polygons in Blender")
            if item.get("expect_skin"):
                if not armatures:
                    errs.append("expected armature missing")
                if not has_arm_mod:
                    errs.append("expected armature modifier missing")
            if item.get("expect_anim") and not actions:
                errs.append("expected actions missing")

            max_disp = None
            if item.get("check_displacement") or item.get("expect_displacement"):
                if (
                    armatures
                    and actions
                    and any(md.type == "ARMATURE" for m in meshes for md in m.modifiers)
                ):
                    rig = armatures[0]
                    body = next(
                        m for m in meshes if any(md.type == "ARMATURE" for md in m.modifiers)
                    )
                    act = next(
                        (a for a in actions if "idle" in a.name.lower()),
                        actions[0],
                    )
                    if rig.animation_data is None:
                        rig.animation_data_create()
                    rig.animation_data.action = act
                    if getattr(act, "slots", None):
                        rig.animation_data.action_slot = act.slots[0]
                    start_f, end_f = (int(f) for f in act.frame_range)
                    mid_f = max(start_f + 1, (start_f + end_f) // 2) if end_f > start_f else start_f

                    def eval_pts(f):
                        bpy.context.scene.frame_set(f)
                        dg = bpy.context.evaluated_depsgraph_get()
                        ev = body.evaluated_get(dg)
                        me = ev.to_mesh()
                        pts = [ev.matrix_world @ v.co for v in me.vertices]
                        ev.to_mesh_clear()
                        return pts

                    pts_a = eval_pts(start_f)
                    pts_b = eval_pts(mid_f)
                    max_disp = max((Vector(p) - Vector(q)).length for p, q in zip(pts_a, pts_b)) if pts_a else 0.0
                    if item.get("expect_displacement") and (max_disp is None or max_disp <= 1e-4):
                        errs.append(f"animation did not deform vertices (disp={max_disp})")
                elif item.get("expect_displacement"):
                    errs.append("cannot evaluate displacement: missing armature, actions, or armature modifier")

            rec.update(
                {
                    "ok": len(errs) == 0,
                    "error": "; ".join(errs) if errs else None,
                    "meshes": len(meshes),
                    "verts": verts,
                    "polys": polys,
                    "armatures": len(armatures),
                    "actions": len(actions),
                    "has_armature_mod": has_arm_mod,
                    "max_displacement": max_disp,
                }
            )
        except Exception as exc:  # noqa: BLE001
            rec["error"] = f"{type(exc).__name__}: {exc}"
        results.append(rec)

    out_path = Path(str(manifest_path) + ".out.json")
    out_path.write_text(json.dumps(results, indent=2))
    return 0


def _blender_run_addon_test(manifest_path: Path) -> int:
    import bpy

    out_path = Path(str(manifest_path) + ".out.json")
    out_path.unlink(missing_ok=True)

    blender_pkg_root = str(REPO_ROOT / "blender")
    if blender_pkg_root not in sys.path:
        sys.path.insert(0, blender_pkg_root)
    from unrealizer_import import cli as addon_cli

    spec = json.loads(manifest_path.read_text())
    cli_bin = spec["cli"]
    results = []
    for item in spec["items"]:
        rec = {"id": item["id"], "ok": False, "error": None, "meshes": 0, "verts": 0}
        try:
            gltf_path = addon_cli.convert(
                cli_bin,
                item["source"],
                item["out_dir"],
                asset=item.get("asset"),
                game=item.get("game") or "",
                ue_version=item.get("ue") or "",
            )
            if not gltf_path and item.get("fallback_gltf"):
                gltf_path = item["fallback_gltf"]
            bpy.ops.wm.read_factory_settings(use_empty=True)
            for obj in list(bpy.data.objects):
                bpy.data.objects.remove(obj, do_unlink=True)
            bpy.ops.import_scene.gltf(filepath=str(gltf_path))
            meshes = [o for o in bpy.data.objects if o.type == "MESH"]
            verts = sum(len(m.data.vertices) for m in meshes)
            if not meshes or verts == 0:
                rec["error"] = f"addon imported {len(meshes)} meshes, {verts} verts"
            else:
                rec.update({"ok": True, "meshes": len(meshes), "verts": verts})
        except Exception as exc:  # noqa: BLE001
            rec["error"] = f"{type(exc).__name__}: {exc}"
        results.append(rec)

    Path(str(manifest_path) + ".out.json").write_text(json.dumps(results, indent=2))
    return 0


if "--blender-batch" in sys.argv:
    sys.exit(_blender_run_batch(Path(sys.argv[sys.argv.index("--blender-batch") + 1])))

if "--blender-addon-test" in sys.argv:
    sys.exit(_blender_run_addon_test(Path(sys.argv[sys.argv.index("--blender-addon-test") + 1])))


# ---------------------------------------------------------------------------
# Normal stdlib helpers
# ---------------------------------------------------------------------------

_UT4_PAK_CACHE: dict[str, list[str]] = {}


def game_roots() -> dict[str, Path]:
    return {
        "unreal_gold": STEAM_ROOT / "Unreal Gold",
        "ut99": STEAM_ROOT / "Unreal Tournament",
        "unreal2": STEAM_ROOT / "Unreal II The Awakening",
        "ut2004": STEAM_ROOT / "Unreal Tournament 2004",
        "uc2": UC2_ROOT,
        "ut3": STEAM_ROOT / "Unreal Tournament 3/UTGame/CookedPC",
        "ut4": UT4_PAK,
    }


def find_ci_subdir(root: Path, name: str) -> Path:
    """Resolve `root / name` case-insensitively on Linux filesystems."""
    direct = root / name
    if direct.exists():
        return direct
    if root.is_dir():
        target = name.lower()
        for child in root.iterdir():
            if child.is_dir() and child.name.lower() == target:
                return child
    return direct


def apply_tier(items: list, tier: str, smoke_n: int = 2, standard_n: int = 12) -> list:
    if tier == "full":
        return list(items)
    limit = smoke_n if tier == "smoke" else standard_n
    if limit <= 0 or len(items) <= limit:
        return list(items)
    if limit == 1:
        return [items[0]]
    # Deterministic evenly spaced sampling across sorted items.
    step = (len(items) - 1) / (limit - 1)
    idxs = sorted({round(i * step) for i in range(limit)})
    return [items[i] for i in idxs]


def safe_slug(text: str, max_len: int = 80) -> str:
    return re.sub(r"[^A-Za-z0-9._-]+", "_", text).strip("_")[:max_len] or "item"


def list_ut4_pak(cli: Path = DEFAULT_CLI) -> list[str]:
    key = str(cli)
    if key in _UT4_PAK_CACHE:
        return _UT4_PAK_CACHE[key]
    if not UT4_PAK.exists():
        _UT4_PAK_CACHE[key] = []
        return []
    r = subprocess.run(
        [str(cli), "unpack", "--list", str(UT4_PAK)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    entries: list[str] = []
    if r.returncode == 0:
        for line in r.stdout.splitlines():
            parts = line.strip().split(None, 1)
            if len(parts) == 2:
                entries.append(parts[1])
    _UT4_PAK_CACHE[key] = entries
    return entries


def parse_unrealizer_list(output: str) -> list[tuple[str, str]]:
    rows = []
    for line in output.splitlines():
        s = line.strip()
        if not s or s.startswith("Index") or s.startswith("detected "):
            continue
        parts = s.split(None, 2)
        if len(parts) == 3 and parts[0].isdigit():
            rows.append((parts[1], parts[2]))
    return rows


def list_pkg_exports(
    cli: Path, source: str, pak_game: str | None = None, timeout: int = 45
) -> tuple[int, list[tuple[str, str]], str]:
    cmd = [str(cli)]
    if pak_game:
        cmd.extend(["--game", pak_game])
    cmd.extend(["list", source])
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        rows = parse_unrealizer_list(r.stdout)
        err = (r.stderr or r.stdout).strip()[-400:] if r.returncode != 0 else ""
        return r.returncode, rows, err
    except Exception as exc:  # noqa: BLE001
        return -1, [], str(exc)


def run_cli(
    cli: Path, args: list[str], timeout: int = 120, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    return subprocess.run(
        [str(cli), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=merged_env,
    )


# ---------------------------------------------------------------------------
# Strict structural validators
# ---------------------------------------------------------------------------

COMPONENT_FMT = {
    5120: ("b", 1),
    5121: ("B", 1),
    5122: ("h", 2),
    5123: ("H", 2),
    5125: ("I", 4),
    5126: ("f", 4),
}

TYPE_COUNT = {
    "SCALAR": 1,
    "VEC2": 2,
    "VEC3": 3,
    "VEC4": 4,
    "MAT2": 4,
    "MAT3": 9,
    "MAT4": 16,
}


def read_accessor_values(gltf: dict, buffers_data: list[bytes], acc_idx: int):
    acc = gltf["accessors"][acc_idx]
    bv = gltf["bufferViews"][acc["bufferView"]]
    buf = buffers_data[bv["buffer"]]
    fmt_char, comp_size = COMPONENT_FMT[acc["componentType"]]
    num_comps = TYPE_COUNT[acc["type"]]
    count = acc["count"]
    base_off = bv.get("byteOffset", 0) + acc.get("byteOffset", 0)
    stride = bv.get("byteStride") or (comp_size * num_comps)
    out = []
    for i in range(count):
        off = base_off + i * stride
        vals = struct.unpack_from(f"<{num_comps}{fmt_char}", buf, off)
        out.append(vals[0] if num_comps == 1 else vals)
    return out


def _decode_data_uri(uri: str) -> bytes:
    head, sep, body = uri.partition(",")
    if not sep:
        raise ValueError("malformed data URI")
    if ";base64" in head.lower():
        return base64.b64decode(body, validate=True)
    return urllib.parse.unquote_to_bytes(body)


def validate_gltf(
    gltf_path: Path,
    allow_empty_scene: bool = False,
    require_animations: bool = False,
) -> dict:
    info = {
        "valid": False,
        "errors": [],
        "warnings": [],
        "vertices": 0,
        "triangles": 0,
        "skins": 0,
        "bones": 0,
        "animations": 0,
        "lights": 0,
        "images": 0,
        "missing_images": 0,
    }
    try:
        gltf = json.loads(gltf_path.read_text())
    except Exception as exc:  # noqa: BLE001
        info["errors"].append(f"invalid gltf json: {exc}")
        return info

    if not isinstance(gltf, dict):
        info["errors"].append(f"invalid gltf root type: {type(gltf).__name__}")
        return info

    base_dir = gltf_path.parent
    buffers_data: list[bytes] = []
    buffers = gltf.get("buffers", [])
    if not isinstance(buffers, list):
        info["errors"].append("invalid gltf buffers field")
        return info
    for buf in buffers:
        if not isinstance(buf, dict):
            info["errors"].append("invalid buffer entry")
            return info
        uri = buf.get("uri")
        if not uri or not isinstance(uri, str):
            info["errors"].append("buffer missing uri")
            return info
        if uri.startswith("data:"):
            try:
                buffers_data.append(_decode_data_uri(uri))
            except Exception as exc:  # noqa: BLE001
                info["errors"].append(f"invalid data URI buffer: {exc}")
                return info
        else:
            bp = base_dir / urllib.parse.unquote(uri)
            if not bp.exists():
                info["errors"].append(f"missing buffer file: {uri}")
                return info
            buffers_data.append(bp.read_bytes())

    meshes = gltf.get("meshes", [])
    if not isinstance(meshes, list):
        info["errors"].append("invalid gltf meshes field")
        return info

    skins = gltf.get("skins", [])
    if not isinstance(skins, list):
        skins = []
    info["skins"] = len(skins)
    info["bones"] = sum(len(s.get("joints", [])) for s in skins if isinstance(s, dict))
    skin_joint_counts = [len(s.get("joints", [])) for s in skins if isinstance(s, dict)]

    node_skin_by_mesh: dict[int, int] = {}
    for node in gltf.get("nodes", []) if isinstance(gltf.get("nodes", []), list) else []:
        if isinstance(node, dict) and "mesh" in node and "skin" in node:
            node_skin_by_mesh[node["mesh"]] = node["skin"]

    pos_min = [math.inf, math.inf, math.inf]
    pos_max = [-math.inf, -math.inf, -math.inf]
    total_verts = 0
    total_tris = 0

    if not meshes:
        if allow_empty_scene:
            info["warnings"].append("empty_scene (0 meshes)")
        else:
            info["errors"].append("no meshes in gltf")
    else:
        for m_idx, mesh in enumerate(meshes):
            if not isinstance(mesh, dict):
                info["errors"].append(f"mesh[{m_idx}] is not an object")
                continue
            skin_idx = node_skin_by_mesh.get(m_idx, 0 if skins else None)
            max_joints = (
                skin_joint_counts[skin_idx]
                if skin_idx is not None and 0 <= skin_idx < len(skin_joint_counts)
                else 0
            )
            prims = mesh.get("primitives", [])
            if not isinstance(prims, list):
                info["errors"].append(f"mesh[{m_idx}].primitives is not a list")
                continue
            for p_idx, prim in enumerate(prims):
                if not isinstance(prim, dict):
                    info["errors"].append(f"mesh[{m_idx}].prim[{p_idx}] is not an object")
                    continue
                attrs = prim.get("attributes", {})
                if not isinstance(attrs, dict) or "POSITION" not in attrs:
                    info["errors"].append(f"mesh[{m_idx}].prim[{p_idx}] missing POSITION")
                    continue
                try:
                    pos_vals = read_accessor_values(gltf, buffers_data, attrs["POSITION"])
                except (KeyError, IndexError, TypeError, ValueError, struct.error) as exc:
                    info["errors"].append(
                        f"mesh[{m_idx}].prim[{p_idx}] POSITION accessor error: {exc}"
                    )
                    continue
                vcount = len(pos_vals)
                total_verts += vcount
                for pt in pos_vals:
                    if not isinstance(pt, tuple) or len(pt) != 3:
                        info["errors"].append(
                            f"invalid POSITION tuple in mesh[{m_idx}].prim[{p_idx}]"
                        )
                        break
                    x, y, z = pt
                    if not (math.isfinite(x) and math.isfinite(y) and math.isfinite(z)):
                        info["errors"].append(
                            f"non-finite vertex position in mesh[{m_idx}].prim[{p_idx}]"
                        )
                        break
                    pos_min[0] = min(pos_min[0], x)
                    pos_min[1] = min(pos_min[1], y)
                    pos_min[2] = min(pos_min[2], z)
                    pos_max[0] = max(pos_max[0], x)
                    pos_max[1] = max(pos_max[1], y)
                    pos_max[2] = max(pos_max[2], z)

                mode = prim.get("mode", 4)
                if "indices" in prim:
                    try:
                        idx_vals = read_accessor_values(gltf, buffers_data, prim["indices"])
                    except (KeyError, IndexError, TypeError, ValueError, struct.error) as exc:
                        info["errors"].append(
                            f"mesh[{m_idx}].prim[{p_idx}] indices accessor error: {exc}"
                        )
                        continue
                    if any(iv < 0 or iv >= vcount for iv in idx_vals):
                        info["errors"].append(
                            f"out-of-range index in mesh[{m_idx}].prim[{p_idx}]"
                        )
                    if mode == 4 and len(idx_vals) % 3 != 0:
                        info["errors"].append(
                            f"triangle primitive index count {len(idx_vals)} not divisible by 3 in mesh[{m_idx}].prim[{p_idx}]"
                        )
                    total_tris += len(idx_vals) // 3
                else:
                    if mode == 4 and vcount % 3 != 0:
                        info["errors"].append(
                            f"non-indexed triangle vertex count {vcount} not divisible by 3 in mesh[{m_idx}].prim[{p_idx}]"
                        )
                    total_tris += vcount // 3

                if "WEIGHTS_0" in attrs:
                    try:
                        w_vals = read_accessor_values(gltf, buffers_data, attrs["WEIGHTS_0"])
                        j_vals = (
                            read_accessor_values(gltf, buffers_data, attrs["JOINTS_0"])
                            if "JOINTS_0" in attrs
                            else None
                        )
                    except (KeyError, IndexError, TypeError, ValueError, struct.error) as exc:
                        info["errors"].append(
                            f"mesh[{m_idx}].prim[{p_idx}] skinning accessor error: {exc}"
                        )
                        continue
                    bad_weight = False
                    zero_weight = 0
                    for v_i, w4 in enumerate(w_vals):
                        j4 = j_vals[v_i] if j_vals is not None and v_i < len(j_vals) else (0, 0, 0, 0)
                        for j, w in zip(j4, w4):
                            if not math.isfinite(w):
                                info["errors"].append("non-finite skin weight")
                                bad_weight = True
                                break
                            if w < 0.0:
                                info["errors"].append(f"negative skin weight {w}")
                                bad_weight = True
                                break
                            if max_joints > 0 and w > 0.0 and (j < 0 or j >= max_joints):
                                info["errors"].append(f"joint index {j} >= {max_joints}")
                                bad_weight = True
                                break
                        if bad_weight:
                            break
                        if sum(w4) <= 1e-6:
                            zero_weight += 1
                    if not bad_weight and zero_weight == len(w_vals) and len(w_vals) > 0:
                        info["errors"].append("all vertices have 0 skin weight")

    info["vertices"] = total_verts
    info["triangles"] = total_tris

    if meshes:
        if total_verts == 0:
            if allow_empty_scene:
                info["warnings"].append("empty_scene (0 vertices)")
            else:
                info["errors"].append("0 vertices")
        elif total_verts < 12:
            info["warnings"].append(f"tiny_mesh ({total_verts} vertices)")
        if total_tris == 0 and not allow_empty_scene:
            info["errors"].append("0 triangles")

        if total_verts > 0 and all(math.isfinite(x) for x in pos_min + pos_max):
            extent = max(pos_max[i] - pos_min[i] for i in range(3))
            if extent <= 1e-6:
                info["errors"].append(f"degenerate bounds (extent={extent})")

    imgs = gltf.get("images", [])
    if not isinstance(imgs, list):
        imgs = []
    info["images"] = len(imgs)
    missing = 0
    for img in imgs:
        if not isinstance(img, dict):
            missing += 1
            continue
        uri = img.get("uri")
        if uri and isinstance(uri, str):
            if uri.startswith("data:"):
                try:
                    if len(_decode_data_uri(uri)) == 0:
                        missing += 1
                except Exception:  # noqa: BLE001
                    missing += 1
            else:
                ip = base_dir / urllib.parse.unquote(uri)
                if not ip.exists() or ip.stat().st_size == 0:
                    missing += 1
    info["missing_images"] = missing
    if missing:
        info["errors"].append(f"{missing} missing/empty image files")

    anims = gltf.get("animations", [])
    info["animations"] = len(anims) if isinstance(anims, list) else 0
    if require_animations:
        if info["animations"] < 1:
            info["errors"].append("no animations in gltf")
        else:
            has_nonempty_anim = any(
                isinstance(a, dict)
                and isinstance(a.get("channels"), list)
                and len(a["channels"]) > 0
                and isinstance(a.get("samplers"), list)
                and len(a["samplers"]) > 0
                for a in anims
            )
            if not has_nonempty_anim:
                info["errors"].append("animations in gltf have empty channels or samplers")
    khr_lights = (
        gltf.get("extensions", {}).get("KHR_lights_punctual", {}).get("lights", [])
    )
    info["lights"] = len(khr_lights) if isinstance(khr_lights, list) else 0
    info["valid"] = len(info["errors"]) == 0
    return info


def validate_image_file(path: Path) -> tuple[bool, str]:
    if not path.exists():
        return False, "missing file"
    data = path.read_bytes()
    ext = path.suffix.lower()
    if ext == ".png":
        if len(data) < 33 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
            return False, "invalid PNG header"
        ihdr_len = struct.unpack(">I", data[8:12])[0]
        if ihdr_len != 13:
            return False, f"invalid PNG IHDR length {ihdr_len}"
        w, h = struct.unpack(">II", data[16:24])
        if w == 0 or h == 0:
            return False, f"zero PNG dimensions ({w}x{h})"
        pos = 8
        saw_idat = False
        saw_iend = False
        while pos + 12 <= len(data):
            clen = struct.unpack(">I", data[pos : pos + 4])[0]
            ctag = data[pos + 4 : pos + 8]
            next_pos = pos + 12 + clen
            if next_pos > len(data):
                return False, f"truncated PNG chunk {ctag!r}"
            if ctag == b"IDAT" and clen > 0:
                saw_idat = True
            if ctag == b"IEND":
                if clen != 0:
                    return False, "non-empty PNG IEND chunk"
                saw_iend = True
                break
            pos = next_pos
        if not saw_idat or not saw_iend:
            return False, f"incomplete PNG chunks (idat={saw_idat}, iend={saw_iend})"
        return True, f"{w}x{h}"
    if ext == ".tga":
        if len(data) < 18:
            return False, "truncated TGA"
        id_len = data[0]
        cm_type = data[1]
        img_type = data[2]
        cm_len = struct.unpack_from("<H", data, 5)[0] if cm_type != 0 else 0
        cm_bpp = data[7] if cm_type != 0 else 0
        cm_bytes = cm_len * ((cm_bpp + 7) // 8)
        w, h = struct.unpack_from("<HH", data, 12)
        bpp = data[16]
        if w == 0 or h == 0:
            return False, f"zero TGA dimensions ({w}x{h})"
        if bpp not in (8, 15, 16, 24, 32):
            return False, f"invalid TGA bpp ({bpp})"
        hdr_end = 18 + id_len + cm_bytes
        if img_type in (1, 2, 3):
            need = hdr_end + w * h * ((bpp + 7) // 8)
            if len(data) < need:
                return False, f"truncated uncompressed TGA ({len(data)} < {need})"
        elif img_type in (9, 10, 11):
            if len(data) <= hdr_end:
                return False, f"truncated RLE TGA ({len(data)} <= {hdr_end})"
        else:
            return False, f"invalid TGA image_type ({img_type})"
        return True, f"{w}x{h}"
    if ext == ".exr":
        if len(data) <= 16 or data[:4] != b"\x76\x2f\x31\x01" or data[4] != 2:
            return False, "invalid EXR header"
        pos = 8
        header_end = None
        while pos < len(data):
            if data[pos] == 0:
                header_end = pos + 1
                break
            name_end = data.find(b"\x00", pos)
            if name_end < 0:
                return False, "truncated EXR attribute name"
            type_end = data.find(b"\x00", name_end + 1)
            if type_end < 0 or type_end + 5 > len(data):
                return False, "truncated EXR attribute type"
            attr_size = struct.unpack_from("<i", data, type_end + 1)[0]
            if attr_size < 0 or type_end + 5 + attr_size > len(data):
                return False, "invalid EXR attribute size"
            pos = type_end + 5 + attr_size
        if header_end is None or len(data) - header_end < 8:
            return False, "EXR missing header terminator or pixel data"
        return True, f"{len(data)}B"
    return len(data) > 0, f"{len(data)}B"


def validate_audio_file(path: Path) -> tuple[bool, str]:
    if not path.exists():
        return False, "missing file"
    data = path.read_bytes()
    if len(data) == 0:
        return False, "0-byte audio file"
    ext = path.suffix.lower()
    if ext == ".wav":
        if len(data) <= 44 or data[:4] != b"RIFF" or data[8:12] != b"WAVE":
            return False, "invalid WAV RIFF/WAVE header"
        off = 12
        fmt_ok = False
        data_ok = False
        while off + 8 <= len(data):
            cid = data[off : off + 4]
            csz = struct.unpack_from("<I", data, off + 4)[0]
            if off + 8 + csz > len(data):
                return False, f"truncated WAV chunk {cid!r}"
            if cid == b"fmt " and csz >= 16:
                fmt_ok = True
            elif cid == b"data" and csz > 0:
                data_ok = True
            off += 8 + csz + (csz & 1)
        if not fmt_ok or not data_ok:
            return False, f"WAV missing valid fmt/data chunks (fmt={fmt_ok}, data={data_ok})"
        return True, f"{len(data)}B"
    if ext == ".ogg":
        if len(data) <= 28 or data[:4] != b"OggS":
            return False, "invalid OggS header"
        page_segments = data[26]
        hdr_end = 27 + page_segments
        if page_segments == 0 or len(data) <= hdr_end:
            return False, "truncated OGG page segments"
        body_len = sum(data[27:hdr_end])
        if body_len == 0 or len(data) < hdr_end + body_len:
            return False, "truncated OGG packet payload"
        if not any(data[hdr_end : hdr_end + body_len]):
            return False, "all-zero OGG packet payload"
        return True, f"{len(data)}B"
    if ext == ".it" and data[:4] != b"IMPM":
        return False, "invalid IT IMPM header"
    if ext == ".xm" and not data.startswith(b"Extended Module:"):
        return False, "invalid XM header"
    if ext == ".s3m" and (len(data) < 48 or data[44:48] != b"SCRM"):
        return False, "invalid S3M SCRM header"
    return True, f"{len(data)}B"


def validate_3mf(path: Path) -> tuple[bool, str]:
    if not path.exists():
        return False, "missing .3mf"
    try:
        with zipfile.ZipFile(path) as zf:
            names = set(zf.namelist())
            for req in ("[Content_Types].xml", "_rels/.rels", "3D/3dmodel.model"):
                if req not in names:
                    return False, f"missing {req}"
            model_bytes = zf.read("3D/3dmodel.model")
            root = ET.fromstring(model_bytes)
            valid_meshes = 0
            total_tris = 0
            for elem in root.iter():
                if elem.tag.split("}")[-1] != "mesh":
                    continue
                verts_el = next((c for c in elem if c.tag.split("}")[-1] == "vertices"), None)
                tris_el = next((c for c in elem if c.tag.split("}")[-1] == "triangles"), None)
                if verts_el is None or tris_el is None:
                    continue
                n_verts = sum(1 for c in verts_el if c.tag.split("}")[-1] == "vertex")
                tri_children = [c for c in tris_el if c.tag.split("}")[-1] == "triangle"]
                if n_verts < 3 or not tri_children:
                    continue
                for tri in tri_children:
                    for attr in ("v1", "v2", "v3"):
                        idx = int(tri.attrib[attr])
                        if idx < 0 or idx >= n_verts:
                            return False, f"3MF triangle {attr}={idx} out of range (0..{n_verts})"
                valid_meshes += 1
                total_tris += len(tri_children)
            if valid_meshes == 0 or total_tris == 0:
                return False, "3MF contains no valid non-empty mesh"
            return True, f"{len(model_bytes)}B ({valid_meshes} mesh, {total_tris} tris)"
    except Exception as exc:  # noqa: BLE001
        return False, f"invalid 3mf: {exc}"


def validate_fbx(path: Path) -> tuple[bool, str]:
    if not path.exists():
        return False, "missing .fbx"
    data = path.read_bytes()
    if data.startswith(b"Kaydara FBX Binary  \x00"):
        if len(data) < 40:
            return False, f"truncated binary FBX ({len(data)}B)"
        version = struct.unpack_from("<I", data, 23)[0]
        if version < 6000:
            return False, f"invalid binary FBX version {version}"
        if version >= 7500:
            if len(data) < 52:
                return False, f"truncated binary FBX 7.5+ node ({len(data)}B)"
            end_off, _n_props, prop_len, name_len = struct.unpack_from("<QQQB", data, 27)
            hdr_sz = 25
        else:
            end_off, _n_props, prop_len, name_len = struct.unpack_from("<IIIB", data, 27)
            hdr_sz = 13
        if name_len == 0 or end_off > len(data) or 27 + hdr_sz + name_len + prop_len > end_off:
            return False, "invalid binary FBX root node record"
        return True, f"binary FBX v{version} ({len(data)}B)"
    # Unrealizer exports ASCII FBX 7.4 (`export/fbx.rs`).
    if len(data) >= 100 and b"; FBX 7." in data[:64]:
        text = data.decode("utf-8", errors="replace")
        clean = "\n".join(line.split(";", 1)[0] for line in text.splitlines())
        if "FBXHeaderExtension:" not in clean:
            return False, "ASCII FBX missing FBXHeaderExtension"
        vm = re.search(r"Vertices:\s*\*(\d+)\s*\{[^}]*?\ba:\s*([^}]*)\}", clean, re.DOTALL)
        pm = re.search(r"PolygonVertexIndex:\s*\*(\d+)\s*\{[^}]*?\ba:\s*([^}]*)\}", clean, re.DOTALL)
        if not vm or not pm:
            return False, "ASCII FBX missing Vertices or PolygonVertexIndex array"
        v_decl = int(vm.group(1))
        p_decl = int(pm.group(1))
        if v_decl <= 0 or p_decl <= 0:
            return False, f"ASCII FBX non-positive geometry counts ({v_decl}, {p_decl})"
        v_toks = [t.strip() for t in vm.group(2).split(",") if t.strip()]
        p_toks = [t.strip() for t in pm.group(2).split(",") if t.strip()]
        if not v_toks or not p_toks:
            return False, "ASCII FBX empty Vertices or PolygonVertexIndex data"
        try:
            v_vals = [float(t) for t in v_toks]
            _p_vals = [int(t) for t in p_toks]
        except ValueError as exc:
            return False, f"ASCII FBX malformed numeric geometry: {exc}"
        if len(v_vals) != v_decl:
            return False, f"ASCII FBX Vertices count mismatch ({len(v_vals)} != *{v_decl})"
        if len(v_vals) < 9 or len(v_vals) % 3 != 0:
            return False, f"ASCII FBX invalid Vertices float count ({len(v_vals)})"
        if len(p_toks) != p_decl:
            return False, f"ASCII FBX PolygonVertexIndex count mismatch ({len(p_toks)} != *{p_decl})"
        if not all(math.isfinite(v) for v in v_vals):
            return False, "ASCII FBX non-finite vertex coordinate"
        return True, f"ascii FBX 7.4 ({len(v_vals) // 3} verts, {len(data)}B)"
    return False, f"invalid FBX ({len(data)}B)"


def validate_stl(path: Path, min_triangles: int = 1) -> tuple[bool, str]:
    """Validate binary STL (80B header + u32 tris + 50B/tri + finite floats)."""
    if not path.exists():
        return False, "missing .stl"
    data = path.read_bytes()
    if len(data) < 84:
        return False, f"truncated STL header ({len(data)}B)"
    tris = struct.unpack_from("<I", data, 80)[0]
    if tris < min_triangles:
        return False, f"STL has {tris} triangles (expected >= {min_triangles})"
    expected_size = 84 + 50 * tris
    if len(data) != expected_size:
        return False, f"STL size {len(data)}B != expected {expected_size}B for {tris} tris"
    for i in range(tris):
        vals = struct.unpack_from("<12f", data, 84 + i * 50)
        if not all(math.isfinite(v) for v in vals):
            return False, f"non-finite float in STL triangle {i}"
    return True, f"binary STL ({tris} tris, {len(data)}B)"


def validate_obj(
    path: Path, min_vertices: int = 3, min_faces: int = 1
) -> tuple[bool, str]:
    """Validate Wavefront OBJ text geometry (vertices, faces, finite coords, valid indices)."""
    if not path.exists():
        return False, "missing .obj"
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except Exception as exc:  # noqa: BLE001
        return False, f"cannot read .obj: {exc}"
    verts = 0
    faces = 0
    for line_no, raw in enumerate(text.splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("v "):
            parts = line.split()
            if len(parts) < 4:
                return False, f"malformed vertex at line {line_no}"
            try:
                coords = [float(parts[1]), float(parts[2]), float(parts[3])]
            except ValueError:
                return False, f"non-numeric vertex at line {line_no}"
            if not all(math.isfinite(c) for c in coords):
                return False, f"non-finite vertex at line {line_no}"
            verts += 1
        elif line.startswith("f "):
            parts = line.split()[1:]
            if len(parts) < 3:
                return False, f"degenerate face at line {line_no}"
            for tok in parts:
                segs = tok.split("/")
                if len(segs) > 3:
                    return False, f"malformed face token {tok!r} at line {line_no}"
                try:
                    vi = int(segs[0])
                except ValueError:
                    return False, f"invalid face index {tok!r} at line {line_no}"
                if vi == 0:
                    return False, f"zero face index at line {line_no}"
                if vi > 0 and vi > verts:
                    return False, f"face index {vi} > {verts} vertices at line {line_no}"
                if vi < 0 and (-vi) > verts:
                    return False, f"negative face index {vi} out of range at line {line_no}"
                if len(segs) >= 2:
                    vt_str = segs[1]
                    if vt_str == "":
                        if len(segs) == 2:
                            return False, f"empty texcoord index in {tok!r} at line {line_no}"
                    else:
                        try:
                            vti = int(vt_str)
                        except ValueError:
                            return False, f"invalid texcoord index {tok!r} at line {line_no}"
                        if vti == 0:
                            return False, f"zero texcoord index at line {line_no}"
                if len(segs) == 3:
                    vn_str = segs[2]
                    if vn_str == "":
                        return False, f"empty normal index in {tok!r} at line {line_no}"
                    try:
                        vni = int(vn_str)
                    except ValueError:
                        return False, f"invalid normal index {tok!r} at line {line_no}"
                    if vni == 0:
                        return False, f"zero normal index at line {line_no}"
            faces += 1
    if verts < min_vertices:
        return False, f"OBJ has {verts} vertices (expected >= {min_vertices})"
    if faces < min_faces:
        return False, f"OBJ has {faces} faces (expected >= {min_faces})"
    return True, f"OBJ ({verts} verts, {faces} faces)"


def resolve_cli(explicit: Path | None = None) -> Path:
    """Resolve the unrealizer CLI binary.

    Order: explicit -> $UNREALIZER_BIN -> $UNREALIZER_CLI -> target/release/unrealizer
    -> target/debug/unrealizer -> shutil.which('unrealizer') -> DEFAULT_CLI.
    """
    if explicit is not None:
        p = Path(explicit)
        if p.is_file():
            return p
        raise FileNotFoundError(f"explicit CLI binary does not exist: {explicit}")

    for env_var in ("UNREALIZER_BIN", "UNREALIZER_CLI"):
        val = os.environ.get(env_var, "").strip()
        if val:
            ep = Path(val)
            if ep.is_file():
                return ep
            found = shutil.which(val)
            if found:
                return Path(found)
            raise FileNotFoundError(f"{env_var} binary does not exist: {val}")

    candidates: list[Path] = []
    candidates.append(REPO_ROOT / "target/release/unrealizer")
    candidates.append(REPO_ROOT / "target/debug/unrealizer")
    which_bin = shutil.which("unrealizer")
    if which_bin:
        candidates.append(Path(which_bin))
    candidates.append(DEFAULT_CLI)

    for cand in candidates:
        if cand.is_file():
            return cand
    raise FileNotFoundError(
        "could not locate unrealizer CLI binary (checked $UNREALIZER_BIN, "
        "$UNREALIZER_CLI, target/{release,debug}/unrealizer, PATH, DEFAULT_CLI)"
    )


def resolve_work_root(suite: str, out_dir: Path | None = None) -> Path:
    """Resolve writable scratch/output directory for an E2E suite."""
    slug = safe_slug(suite)
    if out_dir is not None:
        root = Path(out_dir) / slug
    else:
        env_out = os.environ.get("UNREALIZER_E2E_OUT", "").strip()
        if env_out:
            root = Path(env_out) / slug
        else:
            root = REPO_ROOT / "work/_audit_tmp" / slug
    root.mkdir(parents=True, exist_ok=True)
    return root


def run_mcp_session(
    cli: Path,
    requests: list[dict],
    output_dir: Path,
    timeout: int = 60,
    env: dict[str, str] | None = None,
) -> tuple[list[dict], str]:
    """Run a newline-delimited JSON-RPC 2.0 session against `unrealizer mcp`."""
    output_dir = Path(output_dir)
    output_dir.mkdir(parents=True, exist_ok=True)
    init_id = "__e2e_init__"
    frames_in: list[dict] = [
        {
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": {"name": "unrealizer-e2e", "version": "1.0"},
            },
        },
        {
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        },
    ]
    for req in requests:
        msg = dict(req)
        msg.setdefault("jsonrpc", "2.0")
        frames_in.append(msg)

    payload = "\n".join(json.dumps(m) for m in frames_in) + "\n"
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)

    proc = subprocess.run(
        [str(cli), "mcp", "--output-dir", str(output_dir)],
        input=payload,
        capture_output=True,
        text=True,
        timeout=timeout,
        env=merged_env,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"unrealizer mcp exited with code {proc.returncode}: {proc.stderr.strip()}"
        )

    expected_ids = [msg["id"] for msg in requests if "id" in msg and msg["id"] is not None]
    seen_ids: set = set()
    init_ok = False
    responses: list[dict] = []
    for raw_line in proc.stdout.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError as exc:
            raise RuntimeError(
                f"invalid JSON frame on MCP stdout: {line!r} ({exc})"
            ) from exc
        if not isinstance(obj, dict):
            raise RuntimeError(f"non-object JSON frame on MCP stdout: {obj!r}")
        if obj.get("id") == init_id:
            if "error" in obj:
                raise RuntimeError(f"MCP initialize error: {obj['error']}")
            init_ok = True
            continue
        if "id" not in obj or obj["id"] is None:
            # Filter out JSON-RPC server notifications.
            continue
        seen_ids.add(obj["id"])
        responses.append(obj)

    if not init_ok:
        raise RuntimeError(
            f"MCP initialize response missing (stderr={proc.stderr.strip()!r})"
        )
    missing_ids = [eid for eid in expected_ids if eid not in seen_ids]
    if missing_ids:
        raise RuntimeError(
            f"MCP session exited without response for request id(s): {missing_ids}"
        )
    return responses, proc.stderr


# ---------------------------------------------------------------------------
# Parallel Blender 5.3 verification
# ---------------------------------------------------------------------------


def run_blender_batch(
    queue: list[dict], batch_dir: Path, blender_workers: int = 4, timeout: int = 360
) -> dict[str, dict]:
    """Run headless Blender 5.3 import checks on `queue` across up to 4 workers."""
    out: dict[str, dict] = {}
    if not queue:
        return out
    if not BLENDER_BIN.exists():
        for item in queue:
            out[item["id"]] = {"ok": False, "error": "blender binary missing"}
        return out

    batch_dir.mkdir(parents=True, exist_ok=True)
    n_workers = max(1, min(blender_workers, len(queue)))
    sublists = [queue[i::n_workers] for i in range(n_workers)]

    def run_one(wi: int, sub: list[dict]):
        mp = batch_dir / f"manifest_{wi}.json"
        op = Path(str(mp) + ".out.json")
        op.unlink(missing_ok=True)
        mp.write_text(json.dumps(sub))
        cmd = [
            str(BLENDER_BIN),
            "-b",
            "--factory-startup",
            "--python",
            str(Path(__file__).resolve()),
            "--",
            "--blender-batch",
            str(mp),
        ]
        try:
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
            if op.exists():
                return sub, json.loads(op.read_text()), None
            return sub, None, f"blender rc={r.returncode}: {r.stderr[-300:]}"
        except Exception as exc:  # noqa: BLE001
            return sub, None, str(exc)

    with ThreadPoolExecutor(max_workers=n_workers) as ex:
        futs = [ex.submit(run_one, wi, sub) for wi, sub in enumerate(sublists)]
        for fut in as_completed(futs):
            sub, recs, err = fut.result()
            if recs is not None:
                for brec in recs:
                    out[brec["id"]] = brec
            else:
                for item in sub:
                    out[item["id"]] = {"ok": False, "error": err}
    return out


# ---------------------------------------------------------------------------
# Reporting
# ---------------------------------------------------------------------------


def write_suite_report(
    suite: str,
    summary: dict,
    markdown_text: str,
    payload: dict,
    out_dir: Path | None = None,
) -> tuple[Path, Path]:
    report_dir = out_dir or (REPO_ROOT / "work")
    report_dir.mkdir(parents=True, exist_ok=True)
    json_path = report_dir / f"e2e-{suite}-report.json"
    md_path = report_dir / f"e2e-{suite}-report.md"
    json_path.write_text(json.dumps({"summary": summary, **payload}, indent=2))
    md_path.write_text(markdown_text)
    return json_path, md_path
