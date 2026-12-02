#!/usr/bin/env python3
"""Full end-to-end Characters & Weapons pipeline audit across all installed Unreal games.

Never modifies game installs or NAS folders. Writes temporary exports under
/tmp/unrealizer_audit_cw/ (cleaned by default unless --keep-tmp) and saves
reports to work/audit-chars-weapons-report.{json,md}.

Can also be invoked by Blender in batch mode:
  blender -b --factory-startup --python scripts/audit_chars_weapons.py -- --blender-batch <manifest.json>
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass, field, asdict
import glob
import json
import math
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import zipfile

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CLI = Path("/home/jaredf/.local/bin/unrealizer")
BLENDER_BIN = Path("/usr/bin/blender")
STEAM_ROOT = Path.home() / ".local/share/Steam/steamapps/common"
NAS_ROOT = Path("/mnt/truenas-nfs/archive/projects/UNREAL")

UT4_PAK = (
    NAS_ROOT
    / "UnrealTournament4/UnrealTournament/UnrealTournament/Content/Paks/UnrealTournament-WindowsNoEditor.pak"
)
UC2_ANIMS_DIR = NAS_ROOT / "UC2004/Animations"
UC2_XBOX_ANIMS_DIR = NAS_ROOT / "unreal_championship_2_source/Avaris/UC2004/XboxAnimations"


def run_blender_batch(manifest_path: Path) -> int:
    import bpy

    items = json.loads(manifest_path.read_text())
    results = []
    for item in items:
        rec = {
            "id": item["id"],
            "gltf": item["gltf"],
            "ok": False,
            "error": None,
            "meshes": 0,
            "verts": 0,
            "polys": 0,
            "armatures": 0,
            "actions": 0,
            "has_armature_mod": False,
        }
        try:
            bpy.ops.wm.read_factory_settings(use_empty=True)
            for obj in list(bpy.data.objects):
                bpy.data.objects.remove(obj, do_unlink=True)
            bpy.ops.import_scene.gltf(filepath=item["gltf"])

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
            actions = len(bpy.data.actions)

            errs = []
            if not meshes:
                errs.append("no meshes imported")
            if verts == 0:
                errs.append("0 vertices in Blender")
            if polys == 0:
                errs.append("0 polygons in Blender")
            if item.get("expect_skin"):
                if not armatures:
                    errs.append("expected armature missing")
                if not has_arm_mod:
                    errs.append("expected armature modifier missing")
            if item.get("expect_anim") and actions == 0:
                errs.append("expected actions missing")

            rec.update(
                {
                    "ok": len(errs) == 0,
                    "error": "; ".join(errs) if errs else None,
                    "meshes": len(meshes),
                    "verts": verts,
                    "polys": polys,
                    "armatures": len(armatures),
                    "actions": actions,
                    "has_armature_mod": has_arm_mod,
                }
            )
        except Exception as exc:  # noqa: BLE001
            rec["error"] = f"{type(exc).__name__}: {exc}"
        results.append(rec)

    out_path = Path(str(manifest_path) + ".out.json")
    out_path.write_text(json.dumps(results, indent=2))
    return 0


if "--blender-batch" in sys.argv:
    idx = sys.argv.index("--blender-batch")
    sys.exit(run_blender_batch(Path(sys.argv[idx + 1])))


# ---------------------------------------------------------------------------
# Normal audit harness mode (pure Python 3 stdlib)
# ---------------------------------------------------------------------------

WEAPON_PATTERNS = re.compile(
    r"(dispersion|automag|stinger|asmd|eightball|flak|razor|gesbio|biorifle|bio_rifle|"
    r"rifle|minigun|shotgun|pistol|enforcer|pulse|shock|ripper|rocket|sniper|hammer|"
    r"redeemer|warhead|transloc|chainsaw|car(_|rifle|$)|grenade|cannon|blaster|"
    r"flamethrower|leech|mindclaw|takkra|skaarjglove|laser|avril|canister|linkgun|"
    r"link_gun|lightning|goo|gun$|weapon|wep|wp_|_fp$|_tp$|hand$|view$|pickup|"
    r"instagib|ionpainter|painter|targetpainter|shieldgun|assault|superweapon)",
    re.IGNORECASE,
)

NON_CHAR_WEAPON_PATTERNS = re.compile(
    r"(^tree|^plant|^lamp|^chair|^table|^book|^barrel|^crate|^box$|^ammo|^medbox|"
    r"^health|^flare|^flashlight|^suit|^boots|^amplifier|^seed|^fruit|^flag|^key|"
    r"^trophy|fragment|gib|chunk|^ring$|^bolt$|^shell|^effect|^smoke|^flame|"
    r"^spark|^wave|^blast|explosion|muzzle|impact|decal|projectile|casing|"
    r"^barrel|^rock|^boulder|^statue|^pillar|^torch|^candle|^lantern|^urn|^vase|"
    r"^chest|^sign|^switch|^button|^lever|^door|^fan|^gear|^wheel|^ship|"
    r"physicsasset|_skeleton$|_phy$)",
    re.IGNORECASE,
)

CHAR_PATTERNS = re.compile(
    r"(male|female|skaarj|nali|brute|krall|mercenary|merc|titan|gasbag|manta|"
    r"pupae|slith|fly|tentacle|queen|warlord|cow|rabbit|bird|predator|spinner|"
    r"marine|commando|soldier|boss|xan|jugg|bot|robot|hellion|necris|nightmare|"
    r"thundercrash|liandri|sobek|apophis|anubis|raiden|brock|lauren|malcom|malcolm|"
    r"ra_|mirage|judas|selket|szalor|devastator|torgr|arclite|sapphire|rapier|"
    r"aida|isaak|izarian|kai|araknid|drakk|tosc|colonist|tech|strider|"
    r"iron|corrupt|krall|rhino|hero|character|char|human|body|head|_3p|_1p|"
    r"trooper|guardian|egypt|abaddon|abbey|psych|alien|cyber|gorge|garrett|"
    r"jacob|kane|gitty|rae|biggirl|goth|warmachine)",
    re.IGNORECASE,
)

UT2004_MOD_PREFIXES = (
    "UT99Chars_",
    "UT3Chars_",
    "SC2Chars_",
    "UC1Anims",
    "UT3Anims",
    "intro_",
    "Intro_",
    "Scene3_",
    "2K4_NvidiaIntro",
    "NvidiaGorge",
    "Merc_intro",
    "Skaarj_intro",
)


def classify_mesh(game: str, pkg_path: Path, asset_name: str, extra_hint: str = "") -> str:
    pkg_low = pkg_path.name.lower()
    asset_low = asset_name.lower()
    hint_low = extra_hint.lower()

    if game == "unreal2":
        p_str = str(pkg_path).lower()
        if "/weapons/" in p_str:
            return "weapon"
        if "/characters/" in p_str or "/creatures/" in p_str:
            return "character"
    if game == "uc2" or game == "uc2_xbox":
        if "weapon" in pkg_low:
            return "weapon"
        return "character"
    if game == "ut3":
        if pkg_low.startswith("wp_"):
            return "weapon"
        if pkg_low.startswith("ch_"):
            return "character"
    if game == "ut4":
        if "/weapons/" in hint_low or "/weapon" in hint_low:
            return "weapon"
        if "/character" in hint_low:
            return "character"
    if game == "ut2004":
        if pkg_low in ("weapons.ukx", "newweapons2004.ukx", "onsweapons-a.ukx"):
            return "weapon"
        if "cannon" in pkg_low or "vehicle" in pkg_low or "tank" in pkg_low:
            return "other_mesh"
        if WEAPON_PATTERNS.search(asset_low) and not CHAR_PATTERNS.search(asset_low):
            return "weapon"
        return "character"

    # UE1 (Unreal Gold / UT99): classify exports cleanly
    if WEAPON_PATTERNS.search(asset_low):
        # e.g. WarMachine / WarHead / Skaarj / MalePlayer etc. guard
        if any(k in asset_low for k in ("warhead", "eightball", "automag", "dispersion", "stinger", "asmd", "flak", "razor", "ripper", "enforcer", "pulse", "shock", "minigun", "sniper", "hammer", "redeemer", "transloc", "chainsaw", "biorifle", "gesbio", "car", "grenade", "shotgun", "cannon", "rifle", "pistol", "pickup", "hand", "view")):
            return "weapon"
    if NON_CHAR_WEAPON_PATTERNS.search(asset_low):
        return "other_mesh"
    if CHAR_PATTERNS.search(asset_low):
        return "character"
    if WEAPON_PATTERNS.search(asset_low):
        return "weapon"
    return "other_mesh"


@dataclass
class AssetTarget:
    id: str
    game: str
    category: str  # character | weapon | other_mesh
    source: str    # path or internal PAK path
    asset: str | None
    pak_game: str | None = None
    pkg_name: str = ""
    mesh_class: str = ""


def parse_unrealizer_list(output: str) -> list[tuple[str, str]]:
    """Return list of (Class, ObjectName) from `unrealizer list`."""
    rows = []
    for line in output.splitlines():
        s = line.strip()
        if not s or s.startswith("Index") or s.startswith("detected "):
            continue
        parts = s.split(None, 2)
        if len(parts) == 3 and parts[0].isdigit():
            rows.append((parts[1], parts[2]))
    return rows


def list_pkg_exports(cli: Path, source: str, pak_game: str | None = None) -> tuple[int, list[tuple[str, str]], str]:
    cmd = [str(cli)]
    if pak_game:
        cmd.extend(["--game", pak_game])
    cmd.extend(["list", source])
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=45)
        rows = parse_unrealizer_list(r.stdout)
        err = (r.stderr or r.stdout).strip()[:400] if r.returncode != 0 else ""
        return r.returncode, rows, err
    except Exception as exc:  # noqa: BLE001
        return -1, [], str(exc)


def discover_targets(cli: Path, games: set[str], include_mods: bool, workers: int) -> tuple[list[AssetTarget], list[dict]]:
    targets: list[AssetTarget] = []
    notes: list[dict] = []

    def add_target(game: str, cat: str, source: str, asset: str | None, pak_game: str | None, pkg_name: str, mesh_class: str) -> None:
        idx = len(targets)
        safe = re.sub(r"[^A-Za-z0-9._-]+", "_", f"{pkg_name}_{asset or 'default'}")[:80]
        targets.append(
            AssetTarget(
                id=f"{game}__{idx:04d}__{safe}",
                game=game,
                category=cat,
                source=source,
                asset=asset,
                pak_game=pak_game,
                pkg_name=pkg_name,
                mesh_class=mesh_class,
            )
        )

    # 1. Unreal Gold
    if "unreal_gold" in games:
        root = STEAM_ROOT / "Unreal Gold/System"
        if root.exists():
            for name in ("UnrealShare.u", "UnrealI.u", "UPak.u"):
                pkg = root / name
                if not pkg.exists():
                    continue
                rc, rows, err = list_pkg_exports(cli, str(pkg))
                if rc != 0:
                    notes.append({"game": "unreal_gold", "pkg": name, "error": err})
                    continue
                for cls, obj in rows:
                    if cls in ("LodMesh", "Mesh", "SkeletalMesh"):
                        cat = classify_mesh("unreal_gold", pkg, obj)
                        if cat in ("character", "weapon"):
                            add_target("unreal_gold", cat, str(pkg), obj, None, pkg.stem, cls)
        else:
            notes.append({"game": "unreal_gold", "error": f"missing {root}"})

    # 2. UT99
    if "ut99" in games:
        root = STEAM_ROOT / "Unreal Tournament/System"
        if root.exists():
            for name in ("BotPack.u", "SkeletalChars.u", "UnrealShare.u", "UnrealI.u", "multimesh.u", "epiccustommodels.u"):
                pkg = root / name
                if not pkg.exists():
                    continue
                rc, rows, err = list_pkg_exports(cli, str(pkg))
                if rc != 0:
                    notes.append({"game": "ut99", "pkg": name, "error": err})
                    continue
                for cls, obj in rows:
                    if cls in ("SkeletalMesh", "LodMesh", "Mesh"):
                        cat = classify_mesh("ut99", pkg, obj)
                        if cat in ("character", "weapon"):
                            add_target("ut99", cat, str(pkg), obj, None, pkg.stem, cls)
        else:
            notes.append({"game": "ut99", "error": f"missing {root}"})

    # 3. Unreal II (.gem)
    if "unreal2" in games:
        root = STEAM_ROOT / "Unreal II The Awakening/Meshes"
        if root.exists():
            gems = sorted(
                p
                for sub in ("Characters", "Creatures", "Weapons")
                for p in (root / sub).rglob("*.gem")
            )

            def scan_gem(p: Path):
                r = subprocess.run([str(cli), "scan", str(p)], capture_output=True, text=True, timeout=30)
                return p, r.returncode, r.stdout + "\n" + r.stderr

            with ThreadPoolExecutor(max_workers=workers) as ex:
                for p, rc, txt in ex.map(scan_gem, gems):
                    if rc != 0:
                        notes.append({"game": "unreal2", "pkg": p.name, "error": txt[:200]})
                        continue
                    if "animation library" in txt.lower() and "golem model" not in txt.lower():
                        continue
                    cat = classify_mesh("unreal2", p, p.stem)
                    # Parse `Characters (N): A, B` or `Weapons (N): A, B` or `Meshes (N): A, B`
                    blueprints: list[str] = []
                    for line in txt.splitlines():
                        m = re.match(r"^\s*(Characters|Weapons|Meshes)\s+\((\d+)\):\s*(.+)$", line)
                        if m:
                            items = [x.strip() for x in m.group(3).split(",") if x.strip() and " and " not in x]
                            blueprints.extend(items)
                    if not blueprints:
                        blueprints = [None]  # default export
                    for bp in blueprints:
                        add_target("unreal2", cat, str(p), bp, None, p.stem, "GolemMesh")
        else:
            notes.append({"game": "unreal2", "error": f"missing {root}"})

    # 4. UT2004 (.ukx)
    if "ut2004" in games:
        root = STEAM_ROOT / "Unreal Tournament 2004/Animations"
        if root.exists():
            ukxs = sorted(root.glob("*.ukx"))
            stock_ukxs = []
            for p in ukxs:
                is_mod = p.name.startswith(UT2004_MOD_PREFIXES)
                if is_mod and not include_mods:
                    continue
                stock_ukxs.append((p, is_mod))

            def list_ukx(item):
                p, is_mod = item
                return p, is_mod, list_pkg_exports(cli, str(p))

            with ThreadPoolExecutor(max_workers=workers) as ex:
                for p, is_mod, (rc, rows, err) in ex.map(list_ukx, stock_ukxs):
                    if rc != 0:
                        notes.append({"game": "ut2004", "pkg": p.name, "error": err})
                        continue
                    for cls, obj in rows:
                        if cls == "SkeletalMesh":
                            cat = classify_mesh("ut2004", p, obj)
                            if cat in ("character", "weapon"):
                                g = "ut2004_mods" if is_mod else "ut2004"
                                add_target(g, cat, str(p), obj, None, p.stem, cls)
        else:
            notes.append({"game": "ut2004", "error": f"missing {root}"})

    # 5. UC2 (.ukx PC + Xbox spot check)
    if "uc2" in games:
        if UC2_ANIMS_DIR.exists():
            uc2_pkgs = [
                "K_Male.ukx",
                "K_Female.ukx",
                "K_Liandri.ukx",
                "K_Skaarj.ukx",
                "K_Nali.ukx",
                "K_Crab.ukx",
                "K_Weapons.ukx",
            ]
            for name in uc2_pkgs:
                p = UC2_ANIMS_DIR / name
                if not p.exists():
                    continue
                rc, rows, err = list_pkg_exports(cli, str(p))
                if rc != 0:
                    notes.append({"game": "uc2", "pkg": name, "error": err})
                    continue
                for cls, obj in rows:
                    if cls == "SkeletalMesh":
                        cat = classify_mesh("uc2", p, obj)
                        add_target("uc2", cat, str(p), obj, None, p.stem, cls)
        else:
            notes.append({"game": "uc2", "error": f"missing {UC2_ANIMS_DIR}"})

        if UC2_XBOX_ANIMS_DIR.exists():
            for name in ("K_Male.ukx", "K_Weapons.ukx"):
                p = UC2_XBOX_ANIMS_DIR / name
                if not p.exists():
                    continue
                rc, rows, err = list_pkg_exports(cli, str(p))
                if rc != 0:
                    notes.append({"game": "uc2_xbox", "pkg": name, "error": err})
                    continue
                for cls, obj in rows:
                    if cls == "SkeletalMesh":
                        cat = classify_mesh("uc2_xbox", p, obj)
                        add_target("uc2_xbox", cat, str(p), obj, None, f"xbox_{p.stem}", cls)

    # 6. UT3 (.upk CH_* and WP_*)
    if "ut3" in games:
        root = STEAM_ROOT / "Unreal Tournament 3/UTGame/CookedPC"
        if root.exists():
            upks = sorted(
                p
                for p in root.rglob("*.upk")
                if p.name.startswith(("CH_", "WP_"))
                and not p.name.endswith(("_SF.upk", "_FaceFX.upk", "_Anim.upk"))
                and "Anim" not in p.stem
            )

            def list_upk(p: Path):
                return p, list_pkg_exports(cli, str(p))

            with ThreadPoolExecutor(max_workers=workers) as ex:
                for p, (rc, rows, err) in ex.map(list_upk, upks):
                    if rc != 0:
                        notes.append({"game": "ut3", "pkg": p.name, "error": err})
                        continue
                    for cls, obj in rows:
                        if cls == "SkeletalMesh":
                            cat = classify_mesh("ut3", p, obj)
                            add_target("ut3", cat, str(p), obj, None, p.stem, cls)
        else:
            notes.append({"game": "ut3", "error": f"missing {root}"})

    # 7. UT4 (.pak)
    if "ut4" in games:
        if UT4_PAK.exists():
            r = subprocess.run([str(cli), "unpack", "--list", str(UT4_PAK)], capture_output=True, text=True, timeout=60)
            if r.returncode != 0:
                notes.append({"game": "ut4", "error": r.stderr[:300]})
            else:
                skip_tokens = (
                    "texture", "material", "/t_", "/m_", "/mi_", "anim", "sound", "audio",
                    "fx_", "vfx", "particle", "physics", "skeleton", "blueprint", "bp_",
                    "montage", "blendspace", "decal", "voice", "portrait", "atlas",
                    "meteriallayers", "vector_field", "gib",
                )
                candidates = []
                for line in r.stdout.splitlines():
                    parts = line.strip().split(None, 1)
                    if len(parts) != 2:
                        continue
                    upath = parts[1]
                    ulow = upath.lower()
                    if not ulow.endswith(".uasset"):
                        continue
                    if "/character" not in ulow and "/weapon" not in ulow:
                        continue
                    if any(tok in ulow for tok in skip_tokens):
                        continue
                    candidates.append(upath)

                def list_ut4(upath: str):
                    return upath, list_pkg_exports(cli, upath, pak_game=str(UT4_PAK))

                with ThreadPoolExecutor(max_workers=workers) as ex:
                    for upath, (rc, rows, err) in ex.map(list_ut4, candidates):
                        if rc != 0:
                            continue
                        for cls, obj in rows:
                            if cls == "SkeletalMesh":
                                cat = classify_mesh("ut4", Path(upath), obj, extra_hint=upath)
                                add_target("ut4", cat, upath, obj, str(UT4_PAK), Path(upath).stem, cls)
        else:
            notes.append({"game": "ut4", "error": f"missing {UT4_PAK}"})

    return targets, notes


# ---------------------------------------------------------------------------
# Strict glTF verification (reads JSON + .bin)
# ---------------------------------------------------------------------------

COMPONENT_FMT = {
    5120: ("b", 1),   # BYTE
    5121: ("B", 1),   # UNSIGNED_BYTE
    5122: ("h", 2),   # SHORT
    5123: ("H", 2),   # UNSIGNED_SHORT
    5125: ("I", 4),   # UNSIGNED_INT
    5126: ("f", 4),   # FLOAT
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


def validate_gltf(gltf_path: Path) -> dict:
    info = {
        "valid": False,
        "errors": [],
        "warnings": [],
        "vertices": 0,
        "triangles": 0,
        "skins": 0,
        "bones": 0,
        "animations": 0,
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
        max_joints = skin_joint_counts[skin_idx] if skin_idx is not None and skin_idx < len(skin_joint_counts) else 0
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
                    info["errors"].append(f"non-finite vertex position in mesh[{m_idx}].prim[{p_idx}]")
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
                    info["errors"].append(f"out-of-range index in mesh[{m_idx}].prim[{p_idx}]")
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
        info["errors"].append("0 vertices")
    elif total_verts < 12:
        info["warnings"].append(f"tiny_mesh ({total_verts} vertices)")
    if total_tris == 0:
        info["errors"].append("0 triangles")

    if all(math.isfinite(x) for x in pos_min + pos_max):
        extent = max(pos_max[i] - pos_min[i] for i in range(3))
        if extent <= 1e-6 and total_verts > 0:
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
    info["valid"] = len(info["errors"]) == 0
    return info


# ---------------------------------------------------------------------------
# Convert execution + Downstream pipeline checks
# ---------------------------------------------------------------------------


def convert_target(cli: Path, target: AssetTarget, work_root: Path) -> dict:
    out_dir = work_root / target.game / target.id
    out_dir.mkdir(parents=True, exist_ok=True)
    cmd = [str(cli)]
    if target.pak_game:
        cmd.extend(["--game", target.pak_game])
    cmd.extend(["convert", target.source])
    if target.asset:
        cmd.extend(["--asset", target.asset])
    cmd.extend(["--to", "gltf", "-o", str(out_dir)])

    t0 = time.monotonic()
    res = {
        "id": target.id,
        "game": target.game,
        "category": target.category,
        "pkg_name": target.pkg_name,
        "source": target.source,
        "asset": target.asset,
        "mesh_class": target.mesh_class,
        "convert_ok": False,
        "convert_rc": None,
        "convert_err": None,
        "gltf_path": None,
        "gltf_check": None,
        "blender_check": None,
        "resolved_images": None,
        "unresolved_images": None,
        "elapsed_s": 0.0,
    }
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
        res["convert_rc"] = r.returncode
        combined = r.stdout + "\n" + r.stderr
        m = re.search(r"(\d+)\s+image\(s\)\s+resolved,\s*(\d+)\s+unresolved", combined)
        if m:
            res["resolved_images"] = int(m.group(1))
            res["unresolved_images"] = int(m.group(2))
        if r.returncode != 0:
            res["convert_err"] = combined.strip()[-400:]
            res["elapsed_s"] = round(time.monotonic() - t0, 2)
            return res

        gltfs = sorted(out_dir.glob("*.gltf"))
        if not gltfs:
            res["convert_err"] = "exit 0 but no .gltf output written"
            res["elapsed_s"] = round(time.monotonic() - t0, 2)
            return res

        gltf_path = gltfs[0]
        res["convert_ok"] = True
        res["gltf_path"] = str(gltf_path)
        res["gltf_check"] = validate_gltf(gltf_path)
    except subprocess.TimeoutExpired:
        res["convert_rc"] = -9
        res["convert_err"] = "timeout (60s)"
    except Exception as exc:  # noqa: BLE001
        res["convert_rc"] = -1
        res["convert_err"] = str(exc)
    res["elapsed_s"] = round(time.monotonic() - t0, 2)
    return res


def run_blender_batch_for_results(
    results: list[dict], batch_dir: Path, blender_workers: int = 4
) -> None:
    if not BLENDER_BIN.exists():
        for r in results:
            if r["gltf_path"]:
                r["blender_check"] = {"ok": False, "error": "blender binary missing"}
        return

    by_id = {r["id"]: r for r in results}
    queue = [
        {
            "id": r["id"],
            "gltf": r["gltf_path"],
            "expect_skin": bool(r["gltf_check"] and r["gltf_check"]["skins"] > 0),
            "expect_anim": bool(r["gltf_check"] and r["gltf_check"]["animations"] > 0),
        }
        for r in results
        if r["convert_ok"] and r["gltf_path"] and r["gltf_check"] and r["gltf_check"]["valid"]
    ]
    if not queue:
        return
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
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
            out_p = Path(str(mp) + ".out.json")
            if out_p.exists():
                return sub, json.loads(out_p.read_text()), None
            return sub, None, f"blender batch failed rc={r.returncode}: {r.stderr[-300:]}"
        except Exception as exc:  # noqa: BLE001
            return sub, None, str(exc)

    with ThreadPoolExecutor(max_workers=n_workers) as ex:
        futs = [ex.submit(run_one, wi, sub) for wi, sub in enumerate(sublists)]
        for fut in as_completed(futs):
            sub, recs, err = fut.result()
            if recs is not None:
                for brec in recs:
                    by_id[brec["id"]]["blender_check"] = brec
            else:
                for item in sub:
                    by_id[item["id"]]["blender_check"] = {"ok": False, "error": err}


def run_downstream_e2e(
    cli: Path, targets: list[AssetTarget], convert_results: list[dict], work_root: Path, skip_blender: bool
) -> dict:
    """Run print, render, weapon-info, and mix E2E across representative games."""
    e2e = {"print": [], "render": [], "weapon_info": [], "mix": []}
    ok_ids = {
        r["id"]
        for r in convert_results
        if r["convert_ok"] and r["gltf_check"] and r["gltf_check"]["valid"]
        and not any("tiny_mesh" in w for w in r["gltf_check"]["warnings"])
    }
    by_id = {t.id: t for t in targets}

    # Pick 1 character + 1 weapon per game (from converted assets; prefer rich/well-known ones)
    reps: list[AssetTarget] = []
    seen_pairs: set[tuple[str, str]] = set()
    preferred = (
        "MaleThree", "Skaarj", "Female1", "Commando", "Boss", "Enforcer", "ShockRifle", "FlakCannon",
        "Aida", "MarineMedium", "Izarian", "RocketLauncher", "SniperRifle",
        "MercMaleA", "MercFemaleA", "JuggMaleA", "Gorge", "LinkGun", "Shock",
        "malcom_body", "brock_body", "Sobek", "Rocket",
        "SK_CH_IronGuard", "SK_WP_ShockRifle", "base_3p", "necris_male_3p", "Shock_Rifle_3p", "Flak_Cannon_3p",
    )
    ordered_ok = sorted(
        (by_id[tid] for tid in ok_ids if tid in by_id),
        key=lambda t: (
            0 if any(p.lower() in (t.asset or t.pkg_name).lower() for p in preferred) else 1,
            t.game,
            t.category,
            t.id,
        ),
    )
    for t in ordered_ok:
        if t.game == "uc2_xbox":
            continue
        pair = (t.game, t.category)
        if pair not in seen_pairs and t.category in ("character", "weapon"):
            seen_pairs.add(pair)
            reps.append(t)

    edir = work_root / "_downstream_e2e"
    edir.mkdir(parents=True, exist_ok=True)

    for t in reps:
        tag = f"{t.game}_{t.category}_{re.sub(r'[^A-Za-z0-9_]+', '_', t.asset or t.pkg_name)}"

        # 1. Print (.3mf)
        p_out = edir / f"{tag}.3mf"
        cmd_p = [str(cli)]
        if t.pak_game:
            cmd_p.extend(["--game", t.pak_game])
        cmd_p.extend(["print", t.source])
        if t.asset:
            cmd_p.extend(["--asset", t.asset])
        if t.category == "weapon":
            cmd_p.extend(["--longest", "120", "--base", "none"])
        else:
            cmd_p.extend(["--height", "100", "--base", "round"])
        cmd_p.extend(["-o", str(p_out)])
        rp = subprocess.run(cmd_p, capture_output=True, text=True, timeout=90)
        p_ok = False
        p_err = None
        if rp.returncode == 0 and p_out.exists():
            try:
                with zipfile.ZipFile(p_out) as zf:
                    names = zf.namelist()
                    if "3D/3dmodel.model" in names and zf.getinfo("3D/3dmodel.model").file_size > 500:
                        p_ok = True
                    else:
                        p_err = f"invalid 3mf contents: {names}"
            except Exception as exc:  # noqa: BLE001
                p_err = f"bad zip: {exc}"
        else:
            p_err = (rp.stderr or rp.stdout).strip()[-250:]
        e2e["print"].append({"game": t.game, "category": t.category, "asset": t.asset or t.pkg_name, "ok": p_ok, "error": p_err})

        # 2. Render (.png)
        r_out = edir / f"{tag}.png"
        cmd_r = [str(cli)]
        if t.pak_game:
            cmd_r.extend(["--game", t.pak_game])
        cmd_r.extend(["render", t.source])
        if t.asset:
            cmd_r.extend(["--asset", t.asset])
        cmd_r.extend(["-o", str(r_out)])
        rr = subprocess.run(cmd_r, capture_output=True, text=True, timeout=90)
        r_ok = (
            rr.returncode == 0
            and r_out.exists()
            and r_out.stat().st_size > 1000
            and r_out.read_bytes()[:4] == b"\x89PNG"
        )
        r_err = None if r_ok else (rr.stderr or rr.stdout).strip()[-250:]
        e2e["render"].append({"game": t.game, "category": t.category, "asset": t.asset or t.pkg_name, "ok": r_ok, "error": r_err})

        # 3. weapon-info on weapons
        if t.category == "weapon":
            cmd_w = [str(cli)]
            if t.pak_game:
                cmd_w.extend(["--game", t.pak_game])
            cmd_w.extend(["weapon-info", t.source])
            if t.asset:
                cmd_w.extend(["--asset", t.asset])
            rw = subprocess.run(cmd_w, capture_output=True, text=True, timeout=45)
            w_ok = rw.returncode == 0 and len(rw.stdout.strip()) > 0
            w_err = None if w_ok else (rw.stderr or rw.stdout).strip()[-250:]
            e2e["weapon_info"].append({"game": t.game, "asset": t.asset or t.pkg_name, "ok": w_ok, "error": w_err})

    # 4. Mixer recipes (character + weapon)
    for label, rpath in (
        ("char_night_merc", REPO_ROOT / "docs/recipes/examples/night-merc.recipe.json"),
        ("weapon_rocket_car", REPO_ROOT / "docs/recipes/examples/rocket-car.recipe.json"),
    ):
        if not rpath.exists():
            continue
        actual_rpath = rpath
        if label == "weapon_rocket_car":
            upak = STEAM_ROOT / "Unreal Gold/System/UPak.u"
            if upak.exists() and not (STEAM_ROOT / "Unreal Tournament/System/UPak.u").exists():
                rec = json.loads(rpath.read_text())
                for sec_key in ("sources", "projectiles"):
                    for entry in rec.get("recipe", {}).get(sec_key, {}).values():
                        if isinstance(entry.get("package"), str) and "UPak.u" in entry["package"]:
                            entry["package"] = str(upak)
                actual_rpath = edir / "rocket-car.resolved.recipe.json"
                actual_rpath.write_text(json.dumps(rec, indent=2))
        mout = edir / f"mix_{label}"
        rm = subprocess.run([str(cli), "mix", str(actual_rpath), "-o", str(mout)], capture_output=True, text=True, timeout=90)
        gltfs = sorted(mout.glob("*.gltf")) if mout.exists() else []
        rep_ok = (mout / "mix-report.json").exists() or (mout / "weapon.json").exists()
        gcheck = validate_gltf(gltfs[0]) if gltfs else None
        m_ok = rm.returncode == 0 and bool(gltfs) and rep_ok and bool(gcheck and gcheck["valid"])
        blender_ok = None
        if m_ok and not skip_blender and BLENDER_BIN.exists():
            mp = edir / f"mix_{label}_blender.json"
            mp.write_text(json.dumps([{"id": label, "gltf": str(gltfs[0]), "expect_skin": gcheck["skins"] > 0, "expect_anim": gcheck["animations"] > 0}]))
            subprocess.run([str(BLENDER_BIN), "-b", "--factory-startup", "--python", str(Path(__file__).resolve()), "--", "--blender-batch", str(mp)], capture_output=True, text=True, timeout=90)
            bo = Path(str(mp) + ".out.json")
            if bo.exists():
                brec = json.loads(bo.read_text())[0]
                blender_ok = brec["ok"]
                m_ok = m_ok and blender_ok
        e2e["mix"].append({
            "recipe": label,
            "ok": m_ok,
            "blender_ok": blender_ok,
            "verts": gcheck["vertices"] if gcheck else 0,
            "error": None if m_ok else (rm.stderr or rm.stdout).strip()[-250:],
        })

    return e2e


def build_markdown_report(summary: dict, results: list[dict], e2e: dict, notes: list[dict]) -> str:
    lines = [
        "# Characters & Weapons End-to-End Audit Report",
        "",
        f"Generated: `{summary['timestamp']}`  |  Elapsed: `{summary['elapsed_s']}s`  |  Blender checked: `{not summary['skip_blender']}`",
        "",
        "## Per-Game Summary",
        "",
        "| Game | Category | Discovered | Convert OK | glTF Valid | Blender OK | Tiny Mesh (<12v) | Textured Assets | Animated Assets |",
        "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for row in summary["table"]:
        lines.append(
            f"| {row['game']} | {row['category']} | {row['total']} | {row['convert_ok']} | "
            f"{row['gltf_ok']} | {row['blender_ok']} | {row['tiny_mesh']} | {row['textured']} | {row['animated']} |"
        )

    lines.extend(["", "## Downstream E2E Pipeline", ""])
    for stage in ("print", "render", "weapon_info", "mix"):
        items = e2e.get(stage, [])
        ok_n = sum(1 for x in items if x["ok"])
        lines.append(f"### `{stage}` ({ok_n}/{len(items)} passed)")
        for x in items:
            tag = x.get("recipe") or f"{x.get('game')} / {x.get('category', 'weapon')} / {x.get('asset')}"
            status = "PASS" if x["ok"] else f"FAIL: {x.get('error')}"
            lines.append(f"- **{tag}**: {status}")
        lines.append("")

    failures = [
        r for r in results
        if not r["convert_ok"]
        or not (r["gltf_check"] and r["gltf_check"]["valid"])
        or (r["blender_check"] is not None and not r["blender_check"]["ok"])
        or (r["gltf_check"] and any("tiny_mesh" in w for w in r["gltf_check"]["warnings"]))
    ]
    lines.append(f"## Failures & Warnings ({len(failures)} total)")
    lines.append("")
    if not failures:
        lines.append("None! Every tested character and weapon passed.")
    else:
        for f in failures[:150]:
            reasons = []
            if not f["convert_ok"]:
                reasons.append(f"convert rc={f['convert_rc']}: {f['convert_err']}")
            elif f["gltf_check"] and not f["gltf_check"]["valid"]:
                reasons.append("gltf: " + "; ".join(f["gltf_check"]["errors"]))
            if f["gltf_check"] and f["gltf_check"]["warnings"]:
                reasons.append("warn: " + "; ".join(f["gltf_check"]["warnings"]))
            if f["blender_check"] is not None and not f["blender_check"]["ok"]:
                reasons.append(f"blender: {f['blender_check']['error']}")
            lines.append(
                f"- `{f['game']}` [{f['category']}] `{f['pkg_name']}` / `{f['asset']}` ({f['mesh_class']}): "
                + " | ".join(reasons)
            )
        if len(failures) > 150:
            lines.append(f"- ... +{len(failures) - 150} more (see JSON report)")

    if notes:
        lines.extend(["", "## Discovery Notes", ""])
        for n in notes[:40]:
            lines.append(f"- `{n}`")

    return "\n".join(lines) + "\n"


def sample_targets_by_tier(targets: list[AssetTarget], tier: str) -> list[AssetTarget]:
    if tier == "full":
        return targets
    per_bucket = 2 if tier == "smoke" else 10
    buckets: dict[tuple[str, str], list[AssetTarget]] = {}
    for t in targets:
        if t.game == "uc2_xbox":
            continue
        buckets.setdefault((t.game, t.category), []).append(t)
    sampled: list[AssetTarget] = []
    for key in sorted(buckets):
        grp = buckets[key]
        if len(grp) <= per_bucket:
            sampled.extend(grp)
        else:
            step = (len(grp) - 1) / max(1, per_bucket - 1)
            idxs = sorted({round(i * step) for i in range(per_bucket)})
            sampled.extend(grp[i] for i in idxs)
    return sampled


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", type=Path, default=DEFAULT_CLI)
    ap.add_argument("--tier", choices=("smoke", "standard", "full"), default="full")
    ap.add_argument("--games", default="unreal_gold,ut99,unreal2,ut2004,uc2,ut3,ut4")
    ap.add_argument("--include-mods", action="store_true")
    ap.add_argument("--skip-blender", action="store_true")
    ap.add_argument("--keep-tmp", action="store_true")
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--blender-workers", type=int, default=4)
    args = ap.parse_args()

    t0 = time.monotonic()
    games = {g.strip().lower() for g in args.games.split(",") if g.strip()}
    work_root = REPO_ROOT / "work/_audit_tmp/chars_weapons"
    if work_root.exists():
        shutil.rmtree(work_root, ignore_errors=True)
    work_root.mkdir(parents=True, exist_ok=True)

    print(f"Discovering characters & weapons across {sorted(games)}...", flush=True)
    targets, notes = discover_targets(args.cli, games, args.include_mods, args.workers)
    targets = sample_targets_by_tier(targets, args.tier)
    print(f"Selected {len(targets)} assets ({sum(1 for t in targets if t.category=='character')} chars, "
          f"{sum(1 for t in targets if t.category=='weapon')} weapons) for tier `{args.tier}`.", flush=True)

    results: list[dict] = []
    batch_size = 60
    for bi in range(0, len(targets), batch_size):
        chunk = targets[bi : bi + batch_size]
        chunk_root = work_root / f"chunk_{bi // batch_size:03d}"
        chunk_results: list[dict] = []
        with ThreadPoolExecutor(max_workers=args.workers) as ex:
            futs = [ex.submit(convert_target, args.cli, t, chunk_root) for t in chunk]
            for fut in as_completed(futs):
                chunk_results.append(fut.result())
        if not args.skip_blender:
            run_blender_batch_for_results(
                chunk_results, chunk_root / "_blender", blender_workers=args.blender_workers
            )
        results.extend(chunk_results)
        if not args.keep_tmp:
            shutil.rmtree(chunk_root, ignore_errors=True)
        print(
            f"  processed {min(bi + batch_size, len(targets))}/{len(targets)} assets ({time.monotonic() - t0:.1f}s)",
            flush=True,
        )
    results.sort(key=lambda r: r["id"])

    print("Running downstream E2E checks (print, render, weapon-info, mix)...", flush=True)
    e2e = run_downstream_e2e(args.cli, targets, results, work_root, args.skip_blender)

    # Aggregate table
    buckets: dict[tuple[str, str], list[dict]] = {}
    for r in results:
        buckets.setdefault((r["game"], r["category"]), []).append(r)

    table = []
    for (g, cat), grp in sorted(buckets.items()):
        table.append({
            "game": g,
            "category": cat,
            "total": len(grp),
            "convert_ok": sum(1 for r in grp if r["convert_ok"]),
            "gltf_ok": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["valid"]),
            "blender_ok": (
                "skipped"
                if args.skip_blender
                else sum(1 for r in grp if r["blender_check"] and r["blender_check"]["ok"])
            ),
            "tiny_mesh": sum(
                1 for r in grp if r["gltf_check"] and any("tiny_mesh" in w for w in r["gltf_check"]["warnings"])
            ),
            "textured": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["images"] > 0),
            "animated": sum(1 for r in grp if r["gltf_check"] and r["gltf_check"]["animations"] > 0),
        })

    summary = {
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S"),
        "elapsed_s": round(time.monotonic() - t0, 1),
        "skip_blender": args.skip_blender,
        "total_discovered": len(targets),
        "table": table,
    }

    report_dir = REPO_ROOT / "work"
    report_dir.mkdir(parents=True, exist_ok=True)
    json_path = report_dir / "audit-chars-weapons-report.json"
    md_path = report_dir / "audit-chars-weapons-report.md"

    json_path.write_text(json.dumps({"summary": summary, "e2e": e2e, "notes": notes, "results": results}, indent=2))
    md_text = build_markdown_report(summary, results, e2e, notes)
    md_path.write_text(md_text)

    if not args.keep_tmp:
        shutil.rmtree(work_root, ignore_errors=True)

    print("\n" + "\n".join(md_text.splitlines()[:40]), flush=True)
    print(f"\nFull reports written to {md_path} and {json_path}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
