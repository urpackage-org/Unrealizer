#!/usr/bin/env python3
"""Shared discovery, strict artifact validators, and parallel Blender 5.3
verification helpers for Unrealizer end-to-end test suites.

Also serves as the Blender-side worker script when invoked with:
  blender -b --factory-startup --python scripts/e2e/common.py -- --blender-batch <manifest.json>
  PYTHONPATH=blender blender -b --factory-startup --python scripts/e2e/common.py -- --blender-addon-test <manifest.json>
"""

from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import math
import os
from pathlib import Path
import re
import struct
import subprocess
import sys
import time
import zipfile

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
DEFAULT_CLI = Path("/home/jaredf/.local/bin/unrealizer")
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
            if (
                item.get("check_displacement")
                and armatures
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


def validate_gltf(gltf_path: Path, allow_empty_scene: bool = False) -> dict:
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

    base_dir = gltf_path.parent
    buffers_data: list[bytes] = []
    for buf in gltf.get("buffers", []):
        uri = buf.get("uri")
        if not uri:
            info["errors"].append("buffer missing uri")
            return info
        bp = base_dir / uri
        if not bp.exists():
            info["errors"].append(f"missing buffer file: {uri}")
            return info
        buffers_data.append(bp.read_bytes())

    meshes = gltf.get("meshes", [])
    if not meshes:
        if allow_empty_scene:
            info["warnings"].append("empty_scene (0 meshes)")
            info["valid"] = True
            return info
        info["errors"].append("no meshes in gltf")
        return info

    skins = gltf.get("skins", [])
    info["skins"] = len(skins)
    info["bones"] = sum(len(s.get("joints", [])) for s in skins)
    skin_joint_counts = [len(s.get("joints", [])) for s in skins]

    node_skin_by_mesh: dict[int, int] = {}
    for node in gltf.get("nodes", []):
        if "mesh" in node and "skin" in node:
            node_skin_by_mesh[node["mesh"]] = node["skin"]

    pos_min = [math.inf, math.inf, math.inf]
    pos_max = [-math.inf, -math.inf, -math.inf]
    total_verts = 0
    total_tris = 0

    for m_idx, mesh in enumerate(meshes):
        skin_idx = node_skin_by_mesh.get(m_idx, 0 if skins else None)
        max_joints = (
            skin_joint_counts[skin_idx]
            if skin_idx is not None and skin_idx < len(skin_joint_counts)
            else 0
        )
        for p_idx, prim in enumerate(mesh.get("primitives", [])):
            attrs = prim.get("attributes", {})
            if "POSITION" not in attrs:
                info["errors"].append(f"mesh[{m_idx}].prim[{p_idx}] missing POSITION")
                continue
            pos_vals = read_accessor_values(gltf, buffers_data, attrs["POSITION"])
            vcount = len(pos_vals)
            total_verts += vcount
            for x, y, z in pos_vals:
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

            if "indices" in prim:
                idx_vals = read_accessor_values(gltf, buffers_data, prim["indices"])
                if any(iv >= vcount for iv in idx_vals):
                    info["errors"].append(
                        f"out-of-range index in mesh[{m_idx}].prim[{p_idx}]"
                    )
                total_tris += len(idx_vals) // 3
            else:
                total_tris += vcount // 3

            if "JOINTS_0" in attrs and "WEIGHTS_0" in attrs and max_joints > 0:
                j_vals = read_accessor_values(gltf, buffers_data, attrs["JOINTS_0"])
                w_vals = read_accessor_values(gltf, buffers_data, attrs["WEIGHTS_0"])
                bad_joint = False
                zero_weight = 0
                for j4, w4 in zip(j_vals, w_vals):
                    for j, w in zip(j4, w4):
                        if not math.isfinite(w):
                            info["errors"].append("non-finite skin weight")
                            bad_joint = True
                            break
                        if w > 0 and j >= max_joints:
                            info["errors"].append(f"joint index {j} >= {max_joints}")
                            bad_joint = True
                            break
                    if bad_joint:
                        break
                    if sum(w4) <= 1e-6:
                        zero_weight += 1
                if zero_weight == len(w_vals) and len(w_vals) > 0:
                    info["warnings"].append("all vertices have 0 skin weight")

    info["vertices"] = total_verts
    info["triangles"] = total_tris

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
    info["images"] = len(imgs)
    missing = 0
    for img in imgs:
        uri = img.get("uri")
        if uri:
            ip = base_dir / uri
            if not ip.exists() or ip.stat().st_size == 0:
                missing += 1
    info["missing_images"] = missing
    if missing:
        info["errors"].append(f"{missing} missing/empty image files")

    info["animations"] = len(gltf.get("animations", []))
    khr_lights = (
        gltf.get("extensions", {}).get("KHR_lights_punctual", {}).get("lights", [])
    )
    info["lights"] = len(khr_lights)
    info["valid"] = len(info["errors"]) == 0
    return info


def validate_image_file(path: Path) -> tuple[bool, str]:
    if not path.exists():
        return False, "missing file"
    data = path.read_bytes()
    ext = path.suffix.lower()
    if ext == ".png":
        if len(data) < 24 or data[:8] != b"\x89PNG\r\n\x1a\n" or data[12:16] != b"IHDR":
            return False, "invalid PNG header"
        w, h = struct.unpack(">II", data[16:24])
        if w == 0 or h == 0:
            return False, f"zero PNG dimensions ({w}x{h})"
        return True, f"{w}x{h}"
    if ext == ".tga":
        if len(data) < 18:
            return False, "truncated TGA"
        w, h = struct.unpack_from("<HH", data, 12)
        if w == 0 or h == 0:
            return False, f"zero TGA dimensions ({w}x{h})"
        return True, f"{w}x{h}"
    if ext == ".exr":
        if len(data) < 8 or data[:4] != b"\x76\x2f\x31\x01":
            return False, "invalid EXR magic"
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
        return True, f"{len(data)}B"
    if ext == ".ogg":
        if len(data) < 28 or data[:4] != b"OggS":
            return False, "invalid OggS header"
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
            if "3D/3dmodel.model" not in zf.namelist():
                return False, "missing 3D/3dmodel.model"
            sz = zf.getinfo("3D/3dmodel.model").file_size
            if sz <= 500:
                return False, f"3dmodel.model too small ({sz}B)"
            return True, f"{sz}B"
    except Exception as exc:  # noqa: BLE001
        return False, f"invalid 3mf zip: {exc}"


def validate_fbx(path: Path) -> tuple[bool, str]:
    if not path.exists():
        return False, "missing .fbx"
    data = path.read_bytes()
    if data.startswith(b"Kaydara FBX Binary  \x00") and len(data) >= 1000:
        return True, f"binary FBX ({len(data)}B)"
    # Unrealizer exports ASCII FBX 7.4 (`export/fbx.rs`).
    if (
        len(data) >= 500
        and b"; FBX 7." in data[:64]
        and b"FBXHeaderExtension:" in data[:2048]
        and b"Vertices:" in data
        and b"PolygonVertexIndex:" in data
    ):
        return True, f"ascii FBX 7.4 ({len(data)}B)"
    return False, f"invalid FBX ({len(data)}B)"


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
            op = Path(str(mp) + ".out.json")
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
