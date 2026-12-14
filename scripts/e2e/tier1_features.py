#!/usr/bin/env python3
"""Tier 1: Isolated feature coverage cases (>=5 per feature across E2E-01..E2E-16)."""

from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess

from .catalog_cases import CaseResult, E2ECase, RunContext
from .common import (
    BLENDER_BIN,
    REPO_ROOT,
    run_blender_batch,
    run_cli,
    run_mcp_session,
    validate_3mf,
    validate_audio_file,
    validate_fbx,
    validate_gltf,
    validate_image_file,
    validate_obj,
    validate_stl,
)


def _need_asset(ctx: RunContext, case: E2ECase, key: str) -> Path | CaseResult:
    p = ctx.asset(key)
    if p is not None:
        return p
    if case.requires_nas and ctx.require_nas:
        return case.make_result("FAIL", f"missing required NAS asset `{key}`")
    return case.make_result("SKIP", f"asset `{key}` not present on disk")


def _first_file(root: Path, suffixes: tuple[str, ...]) -> Path | None:
    for p in sorted(root.rglob("*")):
        if p.is_file() and p.suffix.lower() in suffixes:
            return p
    return None


def _all_files(root: Path, suffixes: tuple[str, ...]) -> list[Path]:
    return sorted(p for p in root.rglob("*") if p.is_file() and p.suffix.lower() in suffixes)


def _run_blender_single(
    case: E2ECase,
    ctx: RunContext,
    item_path: Path,
    *,
    kind: str = "gltf",
    expect_skin: bool = False,
    expect_anim: bool = False,
    expect_displacement: bool = False,
) -> CaseResult:
    work = ctx.case_dir(case.case_id)
    res_map = run_blender_batch(
        [
            {
                "id": case.case_id,
                "path": str(item_path),
                "kind": kind,
                "expect_skin": expect_skin,
                "expect_anim": expect_anim,
                "check_displacement": expect_displacement,
                "expect_displacement": expect_displacement,
            }
        ],
        work / "blender",
        blender_workers=1,
    )
    rec = res_map.get(case.case_id, {})
    if rec.get("ok"):
        return case.make_result(
            "PASS",
            f"blender meshes={rec.get('meshes')} verts={rec.get('verts')} actions={rec.get('actions')}",
            [str(item_path)],
        )
    return case.make_result("FAIL", f"blender check failed: {rec.get('error')}")


# ---------------------------------------------------------------------------
# E2E-01: UE 5.6+ IoStore AES-CTR encrypted containers
# ---------------------------------------------------------------------------


def _t1_e2e01_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E01_01"]
    utoc = _need_asset(ctx, case, "jumpcut_utoc")
    if isinstance(utoc, CaseResult):
        return utoc
    r = run_cli(ctx.cli, ["unpack", "--list", str(utoc)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    lines = [ln for ln in r.stdout.splitlines() if ln.strip()]
    if len(lines) < 5:
        return case.make_result("FAIL", f"expected >=5 entries in JumpCut utoc, got {len(lines)}")
    return case.make_result("PASS", f"listed {len(lines)} entries from UE5.8 JumpCut.utoc")


def _t1_e2e01_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E01_02"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    r = run_cli(ctx.cli, ["--aes-key", fx["key_hex"], "unpack", "--list", str(fx["utoc"])])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    if "SynthCtr.uasset" not in r.stdout:
        return case.make_result("FAIL", f"SynthCtr.uasset missing from listing: {r.stdout[:200]}")
    return case.make_result("PASS", "decrypted indexed AES-CTR directory index")


def _t1_e2e01_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E01_03"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    out = ctx.case_dir(case.case_id) / "unpacked"
    r = run_cli(ctx.cli, ["--aes-key", fx["key_hex"], "unpack", str(fx["utoc"]), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    extracted = _first_file(out, (".uasset",))
    if not extracted:
        return case.make_result("FAIL", "no .uasset extracted from AES-CTR IoStore")
    if extracted.stat().st_size != fx["payload_len"]:
        return case.make_result("FAIL", f"size mismatch: {extracted.stat().st_size} != {fx['payload_len']}")
    return case.make_result("PASS", f"unpacked {extracted.name} ({extracted.stat().st_size}B)", [str(extracted)])


def _t1_e2e01_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E01_04"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    work = ctx.case_dir(case.case_id)
    src_dir = work / "src"
    src_dir.mkdir(parents=True, exist_ok=True)
    utoc_copy = src_dir / fx["utoc"].name
    ucas_copy = src_dir / fx["ucas"].name
    shutil.copy2(fx["utoc"], utoc_copy)
    shutil.copy2(fx["ucas"], ucas_copy)
    out = work / "unpacked_env"
    r = run_cli(ctx.cli, ["unpack", str(utoc_copy), "-o", str(out)], env={"UNREALIZER_AES_KEY": fx["key_hex"]})
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    extracted = _first_file(out, (".uasset",))
    if not extracted:
        return case.make_result("FAIL", "no .uasset unpacked via UNREALIZER_AES_KEY")
    if extracted.stat().st_size != fx["payload_len"]:
        return case.make_result("FAIL", f"size mismatch: {extracted.stat().st_size} != {fx['payload_len']}")
    return case.make_result("PASS", f"unpacked {extracted.name} ({extracted.stat().st_size}B) via UNREALIZER_AES_KEY", [str(extracted)])


def _t1_e2e01_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E01_05"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_unpack_list",
                    "arguments": {"container": str(fx["utoc"]), "aes_key": fx["key_hex"]},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    res = resp["result"]
    text = res.get("content", [{}])[0].get("text", "")
    if "SynthCtr.uasset" not in text:
        return case.make_result("FAIL", f"MCP unpack_list missing SynthCtr.uasset: {text[:200]}")
    return case.make_result("PASS", "MCP unrealizer_unpack_list decrypted AES-CTR utoc")


# ---------------------------------------------------------------------------
# E2E-02: Uncooked UE4/UE5 TextureSource & Cube/Array
# ---------------------------------------------------------------------------


def _t1_e2e02_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E02_01"]
    tex = _need_asset(ctx, case, "ue5_clay_tex")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(tex, CaseResult):
        return tex
    if isinstance(usmap, CaseResult):
        return usmap
    out = ctx.case_dir(case.case_id) / "clay_sky.png"
    r = run_cli(ctx.cli, ["--ue", "5.1", "--usmap", str(usmap), "export-texture", str(tex), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"Clay PNG: {msg}", [str(out)])


def _t1_e2e02_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E02_02"]
    work = ctx.case_dir(case.case_id)
    texs = ctx.fixtures["uncooked_textures"]
    outs = []
    for key in ("synth_tsf_g16", "synth_tsf_rgba16"):
        out = work / f"{key}.png"
        r = run_cli(ctx.cli, ["export-texture", str(texs[key]), "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"{key} rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_image_file(out)
        if not ok:
            return case.make_result("FAIL", f"{key} invalid PNG: {msg}")
        outs.append(str(out))
    return case.make_result("PASS", "TSF_G16 + TSF_RGBA16 decoded to valid PNGs", outs)


def _t1_e2e02_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E02_03"]
    work = ctx.case_dir(case.case_id)
    texs = ctx.fixtures["uncooked_textures"]
    outs = []
    for key in ("synth_tsf_rgba16f", "synth_tsf_rgba32f", "synth_tsf_bgre8"):
        out = work / f"{key}.exr"
        r = run_cli(ctx.cli, ["export-texture", str(texs[key]), "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"{key} rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_image_file(out)
        if not ok:
            return case.make_result("FAIL", f"{key} invalid EXR: {msg}")
        outs.append(str(out))
    return case.make_result("PASS", "TSF_RGBA16F/RGBA32F/BGRE8 decoded to valid EXRs", outs)


def _t1_e2e02_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E02_04"]
    out = ctx.case_dir(case.case_id) / "rgba8.png"
    src = ctx.fixtures["uncooked_textures"]["synth_tsf_rgba8"]
    r = run_cli(ctx.cli, ["export-texture", str(src), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"TSF_RGBA8: {msg}", [str(out)])


def _t1_e2e02_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E02_05"]
    work = ctx.case_dir(case.case_id)
    texs = ctx.fixtures["uncooked_textures"]
    for key, min_cnt in (("synth_tex_array", 2), ("synth_tex_cube", 6)):
        d = work / key
        r = run_cli(ctx.cli, ["export-texture", str(texs[key]), "--all", "-o", str(d)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"{key} rc={r.returncode}: {r.stderr.strip()}")
        imgs = _all_files(d, (".png", ".exr"))
        if len(imgs) < min_cnt:
            return case.make_result("FAIL", f"{key} emitted {len(imgs)} images, expected >= {min_cnt}")
        for img in imgs:
            ok, msg = validate_image_file(img)
            if not ok:
                return case.make_result("FAIL", f"{key} invalid image {img.name}: {msg}")
    return case.make_result("PASS", "Texture2DArray (>=2) and TextureCube (>=6) exported and validated")


def _t1_e2e02_06(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E02_06"]
    hdri = _need_asset(ctx, case, "nas_ue4_editor_hdri")
    if isinstance(hdri, CaseResult):
        return hdri
    out = ctx.case_dir(case.case_id) / "hdri"
    r = run_cli(ctx.cli, ["export-texture", str(hdri), "--all", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    imgs = _all_files(out, (".png", ".exr"))
    if not imgs:
        return case.make_result("FAIL", "no images exported for NAS HDRI TextureCube")
    ok, msg = validate_image_file(imgs[0])
    return case.make_result("PASS" if ok else "FAIL", f"NAS TextureCube: {len(imgs)} file(s), {msg}")


# ---------------------------------------------------------------------------
# E2E-03: UE5 USoundWave streamed chunks & codecs
# ---------------------------------------------------------------------------


def _t1_e2e03_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E03_01"]
    paks = _need_asset(ctx, case, "jumpcut_paks")
    if isinstance(paks, CaseResult):
        return paks
    r = run_cli(ctx.cli, ["--game", str(paks), "--json", "info", "/Game/Audio/VO/SW_Jam_VO_Cut"])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    if data.get("generation") != "UE5":
        return case.make_result("FAIL", f"expected UE5 generation, got {data.get('generation')}")
    return case.make_result("PASS", f"JumpCut SoundWave info generation={data.get('generation')}")


def _t1_e2e03_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E03_02"]
    paks = _need_asset(ctx, case, "jumpcut_paks")
    if isinstance(paks, CaseResult):
        return paks
    out = ctx.case_dir(case.case_id) / "jumpcut_vo"
    r = run_cli(ctx.cli, ["--game", str(paks), "export-sound", "/Game/Audio/VO/SW_Jam_VO_Cut", "--all", "-o", str(out)])
    if r.returncode != 0:
        # JumpCut ships cooked UE5.8 unversioned properties without a .usmap; verify the exact
        # clean diagnostic, then require real UE4/5 SoundWave extraction on the NAS editor asset.
        if (
            "sw_jam_vo_cut" not in r.stderr.lower()
            or "unversioned properties: pass the game's mappings with --usmap" not in r.stderr.lower()
        ):
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        snd = _need_asset(ctx, case, "nas_ue4_editor_sound")
        if isinstance(snd, CaseResult):
            return snd
        out2 = ctx.case_dir(case.case_id) / "ut4_editor_sound"
        r2 = run_cli(ctx.cli, ["export-sound", str(snd), "--all", "-o", str(out2)])
        if r2.returncode != 0:
            return case.make_result("FAIL", f"editor sound rc={r2.returncode}: {r2.stderr.strip()}")
        files = sorted(p for p in out2.rglob("*") if p.is_file() and p.stat().st_size > 0)
        if not files:
            return case.make_result("FAIL", "no audio files extracted from editor SoundWave")
        ok, msg = validate_audio_file(files[0])
        if not ok:
            return case.make_result("FAIL", f"invalid editor audio {files[0].name}: {msg}")
        return case.make_result(
            "PASS",
            f"JumpCut clean --usmap diagnostic + editor SoundWave extracted {files[0].name} ({files[0].stat().st_size}B)",
            [str(files[0])],
        )
    files = sorted(p for p in out.rglob("*") if p.is_file() and p.stat().st_size > 0)
    if not files:
        return case.make_result("FAIL", "no audio files extracted from JumpCut SoundWave")
    for f in files:
        ok, msg = (
            validate_audio_file(f)
            if f.suffix.lower() in (".wav", ".ogg", ".it", ".xm", ".s3m")
            else _validate_exported_sound(f, ())
        )
        if not ok:
            return case.make_result("FAIL", f"invalid JumpCut audio {f.name}: {msg}")
    return case.make_result("PASS", f"extracted {len(files)} file(s), {files[0].name} ({files[0].stat().st_size}B)", [str(files[0])])


def _validate_exported_sound(path: Path, expected_magics: tuple[bytes, ...]) -> tuple[bool, str]:
    ext = path.suffix.lower()
    if ext in (".wav", ".ogg", ".it", ".xm", ".s3m"):
        return validate_audio_file(path)
    data = path.read_bytes()
    if len(data) < 16:
        return False, f"{path.name} too small ({len(data)}B)"
    if expected_magics and not any(data.startswith(m) for m in expected_magics):
        return False, f"{path.name} unexpected header {data[:8]!r}"
    return True, f"{path.name} ({len(data)}B)"


def _t1_e2e03_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E03_03"]
    work = ctx.case_dir(case.case_id)
    sws = ctx.fixtures["ue5_soundwaves"]
    magics = {"binka": (b"BINKA", b"KB2", b"RIFF"), "rada": (b"RADA", b"RIFF")}
    for codec in ("binka", "rada"):
        d = work / codec
        r = run_cli(ctx.cli, ["export-sound", str(sws[codec]), "--all", "-o", str(d)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"{codec} rc={r.returncode}: {r.stderr.strip()}")
        files = [p for p in d.rglob("*") if p.is_file() and p.stat().st_size > 0]
        if not files:
            return case.make_result("FAIL", f"{codec} produced no output")
        ok, msg = _validate_exported_sound(files[0], magics[codec])
        if not ok:
            return case.make_result("FAIL", f"{codec}: {msg}")
    return case.make_result("PASS", "exported & verified UE5 BINKA + RADA streamed sound containers")


def _t1_e2e03_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E03_04"]
    d = ctx.case_dir(case.case_id) / "opus"
    r = run_cli(ctx.cli, ["export-sound", str(ctx.fixtures["ue5_soundwaves"]["opus"]), "--all", "-o", str(d)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    files = [p for p in d.rglob("*") if p.is_file() and p.stat().st_size > 0]
    if not files:
        return case.make_result("FAIL", "OPUS SoundWave produced no output")
    ok, msg = _validate_exported_sound(files[0], (b"UEOPUS", b"OggS", b"RIFF"))
    return case.make_result("PASS" if ok else "FAIL", f"UE5 OPUS: {msg}", [str(files[0])])


def _t1_e2e03_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E03_05"]
    out = ctx.case_dir(case.case_id) / "adpcm.wav"
    r = run_cli(ctx.cli, ["export-sound", str(ctx.fixtures["ue5_soundwaves"]["adpcm"]), "--wav", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_audio_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"ADPCM->WAV: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-04: UE4/UE5 ACL animations
# ---------------------------------------------------------------------------


def _t1_e2e04_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E04_01"]
    cv = _need_asset(ctx, case, "ue4_codevein")
    if isinstance(cv, CaseResult):
        return cv
    out = ctx.case_dir(case.case_id) / "codevein"
    r = run_cli(ctx.cli, ["--ue", "4.18", "convert", str(cv), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "no .gltf generated for CodeVein")
    info = validate_gltf(gltf)
    if not info["valid"] or info["skins"] < 1:
        return case.make_result("FAIL", f"invalid CodeVein gltf: {info}")
    return case.make_result("PASS", f"CodeVein verts={info['vertices']} bones={info['bones']}", [str(gltf)])


def _t1_e2e04_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E04_02"]
    out = ctx.case_dir(case.case_id) / "acl_stripped"
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    r = run_cli(ctx.cli, ["convert", str(skel_mesh), "--anim", str(ctx.fixtures["acl_stripped"]), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "no .gltf emitted for stripped-keyframe ACL")
    info = validate_gltf(gltf, require_animations=True)
    if not info["valid"] or info["animations"] < 1:
        return case.make_result("FAIL", f"expected >=1 animation in ACL stripped glTF: {info}")
    return case.make_result("PASS", f"ACL stripped animations={info['animations']}", [str(gltf)])


def _t1_e2e04_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E04_03"]
    anim_path, _db_path = ctx.fixtures["acl_database"]
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    out = ctx.case_dir(case.case_id) / "acl_db"
    r = run_cli(ctx.cli, ["convert", str(skel_mesh), "--anim", str(anim_path), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "no .gltf emitted for ACL database animation")
    info = validate_gltf(gltf, require_animations=True)
    if not info["valid"] or info["animations"] < 1:
        return case.make_result("FAIL", f"expected >=1 animation in ACL db glTF: {info}")
    return case.make_result("PASS", f"ACL database animations={info['animations']}", [str(gltf)])


def _t1_e2e04_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E04_04"]
    anim_path, db_path = ctx.fixtures["acl_database"]
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    work = ctx.case_dir(case.case_id)
    iso_anim = work / "anim_only" / anim_path.name
    iso_db_dir = work / "db_search"
    iso_anim.parent.mkdir(parents=True, exist_ok=True)
    iso_db_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(anim_path, iso_anim)
    shutil.copy2(db_path, iso_db_dir / db_path.name)
    out = work / "out"
    r = run_cli(ctx.cli, ["convert", str(skel_mesh), "--anim", str(iso_anim), "--search", str(iso_db_dir), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "no .gltf via --search ACL database")
    info = validate_gltf(gltf, require_animations=True)
    if not info["valid"] or info["animations"] < 1:
        return case.make_result("FAIL", f"invalid glTF via --search ACL database: {info}")
    return case.make_result("PASS", f"resolved ACL database via --search (anims={info['animations']})", [str(gltf)])


def _t1_e2e04_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E04_05"]
    out = ctx.case_dir(case.case_id) / "gltf"
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    r = run_cli(ctx.cli, ["convert", str(skel_mesh), "--anim", str(ctx.fixtures["acl_stripped"]), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"convert rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "missing .gltf for Blender ACL check")
    return _run_blender_single(case, ctx, gltf, expect_skin=True, expect_anim=True)


# ---------------------------------------------------------------------------
# E2E-05: Nanite-only UE5 StaticMesh
# ---------------------------------------------------------------------------


def _t1_e2e05_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E05_01"]
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(sphere, CaseResult):
        return sphere
    if isinstance(usmap, CaseResult):
        return usmap
    out = ctx.case_dir(case.case_id) / "sphere"
    r = run_cli(ctx.cli, ["--ue", "5.1", "--usmap", str(usmap), "convert", str(sphere), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False, "errors": ["missing gltf"]}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"Clay Sphere: {info}", [str(gltf)] if gltf else [])


def _t1_e2e05_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E05_02"]
    out = ctx.case_dir(case.case_id) / "nanite.gltf"
    r = run_cli(ctx.cli, ["export-mesh", str(ctx.fixtures["nanite_only"]), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    info = validate_gltf(out)
    if not info["valid"] or info["vertices"] < 3 or info["triangles"] < 1:
        return case.make_result("FAIL", f"invalid Nanite glTF: {info}")
    return case.make_result("PASS", f"Nanite export-mesh verts={info['vertices']} tris={info['triangles']}", [str(out)])


def _t1_e2e05_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E05_03"]
    out = ctx.case_dir(case.case_id) / "nanite_conv"
    r = run_cli(ctx.cli, ["convert", str(ctx.fixtures["nanite_only"]), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "no .gltf produced for Nanite convert")
    info = validate_gltf(gltf)
    return case.make_result("PASS" if info["valid"] else "FAIL", f"Nanite convert: {info}", [str(gltf)])


def _t1_e2e05_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E05_04"]
    out = ctx.case_dir(case.case_id) / "nanite.3mf"
    r = run_cli(ctx.cli, ["print", str(ctx.fixtures["nanite_only"]), "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_3mf(out)
    return case.make_result("PASS" if ok else "FAIL", f"Nanite 3MF: {msg}", [str(out)])


def _t1_e2e05_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E05_05"]
    out = ctx.case_dir(case.case_id) / "nanite.fbx"
    r = run_cli(ctx.cli, ["export-mesh", str(ctx.fixtures["nanite_only"]), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_fbx(out)
    return case.make_result("PASS" if ok else "FAIL", f"Nanite FBX: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-06: Uncooked UE4.13+/UE5 SkeletalMesh
# ---------------------------------------------------------------------------


def _t1_e2e06_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E06_01"]
    fc = _need_asset(ctx, case, "ue5_female_common")
    if isinstance(fc, CaseResult):
        return fc
    r = run_cli(ctx.cli, ["--json", "list", str(fc)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    classes = [e.get("class") for e in data.get("exports", [])]
    if "SkeletalMesh" not in classes:
        return case.make_result("FAIL", f"SkeletalMesh missing in exports: {classes}")
    return case.make_result("PASS", f"female_common exports={len(classes)} (SkeletalMesh present)")


def _t1_e2e06_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E06_02"]
    fc = _need_asset(ctx, case, "ue5_female_common")
    if isinstance(fc, CaseResult):
        return fc
    out = ctx.case_dir(case.case_id) / "female_common"
    r = run_cli(ctx.cli, ["convert", str(fc), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False, "errors": ["missing gltf"]}
    if not info["valid"] or info["skins"] < 1:
        return case.make_result("FAIL", f"female_common invalid gltf: {info}")
    return case.make_result("PASS", f"female_common verts={info['vertices']} bones={info['bones']}", [str(gltf)])


def _t1_e2e06_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E06_03"]
    fc = _need_asset(ctx, case, "ue5_female_common")
    if isinstance(fc, CaseResult):
        return fc
    out = ctx.case_dir(case.case_id) / "female_common.gltf"
    r = run_cli(ctx.cli, ["export-mesh", str(fc), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    info = validate_gltf(out)
    return case.make_result("PASS" if info["valid"] else "FAIL", f"export-mesh female_common: {info}", [str(out)])


def _t1_e2e06_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E06_04"]
    malcolm = _need_asset(ctx, case, "nas_ue5_uc2004_malcolm")
    if isinstance(malcolm, CaseResult):
        return malcolm
    out = ctx.case_dir(case.case_id) / "malcolm"
    r = run_cli(ctx.cli, ["convert", str(malcolm), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False, "errors": ["missing gltf"]}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UC2004_UE5 Malcolm: {info}", [str(gltf)] if gltf else [])


def _t1_e2e06_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E06_05"]
    alan = _need_asset(ctx, case, "nas_ue5_tron2_alan")
    if isinstance(alan, CaseResult):
        return alan
    out = ctx.case_dir(case.case_id) / "alan"
    r = run_cli(ctx.cli, ["convert", str(alan), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False, "errors": ["missing gltf"]}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"Tron2_UE5 ALAN: {info}", [str(gltf)] if gltf else [])


# ---------------------------------------------------------------------------
# E2E-07: Uncooked UE4/UE5 StaticMesh (FRawMesh / MeshDescription)
# ---------------------------------------------------------------------------


def _t1_e2e07_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E07_01"]
    paks = _need_asset(ctx, case, "jumpcut_paks")
    if isinstance(paks, CaseResult):
        return paks
    r = run_cli(ctx.cli, ["--game", str(paks), "--json", "list", "/Game/Meshes/Road/SM_Road_S1"])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    classes = [e.get("class") for e in data.get("exports", [])]
    if "StaticMesh" not in classes:
        return case.make_result("FAIL", f"StaticMesh missing in JumpCut SM_Road_S1: {classes}")
    return case.make_result("PASS", "JumpCut UE5.8 StaticMesh listed cleanly")


def _t1_e2e07_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E07_02"]
    sphere = _need_asset(ctx, case, "nas_ue4_editor_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    out = ctx.case_dir(case.case_id) / "shape_sphere.gltf"
    r = run_cli(ctx.cli, ["export-mesh", str(sphere), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    info = validate_gltf(out)
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UTEditor Shape_Sphere: {info}", [str(out)])


def _t1_e2e07_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E07_03"]
    sphere = _need_asset(ctx, case, "nas_ue4_editor_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    out = ctx.case_dir(case.case_id) / "shape_sphere_conv"
    r = run_cli(ctx.cli, ["convert", str(sphere), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"convert Shape_Sphere: {info}")


def _t1_e2e07_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E07_04"]
    p = _need_asset(ctx, case, "nas_ue5_utlegacy_merc")
    if isinstance(p, CaseResult):
        return p
    out = ctx.case_dir(case.case_id) / "utlegacy.gltf"
    r = run_cli(ctx.cli, ["export-mesh", str(p), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    info = validate_gltf(out)
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UTLegacy uncooked mesh: {info}", [str(out)])


def _t1_e2e07_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E07_05"]
    sphere = _need_asset(ctx, case, "nas_ue4_editor_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    out = ctx.case_dir(case.case_id) / "shape_sphere.3mf"
    r = run_cli(ctx.cli, ["print", str(sphere), "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_3mf(out)
    return case.make_result("PASS" if ok else "FAIL", f"Shape_Sphere 3MF: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-08: UDK external .tfc texture streaming & ancestor lookup
# ---------------------------------------------------------------------------


def _t1_e2e08_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E08_01"]
    envy = _need_asset(ctx, case, "ue3_envy_resources")
    if isinstance(envy, CaseResult):
        return envy
    out = ctx.case_dir(case.case_id) / "envy_tex"
    r = run_cli(ctx.cli, ["export-texture", str(envy), "--all", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    pngs = _all_files(out, (".png",))
    if not pngs:
        return case.make_result("FAIL", "no PNGs exported from EnvyEditorResources.upk")
    ok, msg = validate_image_file(pngs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UE3 Envy {len(pngs)} textures, {msg}")


def _pick_udk_tfc_map(udk_dir: Path) -> Path | None:
    preferred = udk_dir / "CookedPC/Maps/UT3/UDKFrontEndMap.udk"
    if preferred.is_file():
        return preferred
    pkgs = sorted((udk_dir / "CookedPC/Maps").rglob("*.udk"))
    for p in pkgs:
        if p.name.lower() != "envyentry.udk":
            return p
    return pkgs[0] if pkgs else None


def _t1_e2e08_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E08_02"]
    udk_dir = _need_asset(ctx, case, "nas_udk_tfc_dir")
    if isinstance(udk_dir, CaseResult):
        return udk_dir
    pkg = _pick_udk_tfc_map(udk_dir)
    if pkg is None:
        return case.make_result("SKIP", "no .udk map files under UDKInstall-Construction_nested")
    out = ctx.case_dir(case.case_id) / "tfc_tex"
    r = run_cli(ctx.cli, ["export-texture", str(pkg), "--all", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    pngs = _all_files(out, (".png",))
    if not pngs:
        return case.make_result("FAIL", f"no PNGs exported from {pkg.name}")
    ok, msg = validate_image_file(pngs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UDK .tfc ancestor textures: {len(pngs)}, {msg}")


def _t1_e2e08_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E08_03"]
    udk_dir = _need_asset(ctx, case, "nas_udk_tfc_dir")
    if isinstance(udk_dir, CaseResult):
        return udk_dir
    pkgs = sorted((udk_dir / "CookedPC/Maps").rglob("*.udk"))
    if not pkgs:
        return case.make_result("SKIP", "no .udk map files under UDKInstall-Construction_nested")
    out = ctx.case_dir(case.case_id) / "udk_map"
    r = run_cli(ctx.cli, ["convert", str(pkgs[0]), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf, allow_empty_scene=True) if gltf else {"valid": False}
    if not info["valid"] or (info["vertices"] == 0 and info["lights"] == 0):
        return case.make_result("FAIL", f"UDK .tfc map glTF invalid or empty: {info}")
    return case.make_result("PASS", f"UDK .tfc map glTF: {info}", [str(gltf)])


def _t1_e2e08_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E08_04"]
    udk_dir = _need_asset(ctx, case, "nas_udk_tfc_dir")
    if isinstance(udk_dir, CaseResult):
        return udk_dir
    maps_dir = udk_dir / "CookedPC/Maps"
    out = ctx.case_dir(case.case_id) / "batch_out"
    r = run_cli(ctx.cli, ["batch", str(maps_dir), "-o", str(out), "--json"])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    report = out / "batch-report.json"
    if not report.exists():
        return case.make_result("FAIL", "missing batch-report.json")
    try:
        rep = json.loads(report.read_text())
    except Exception as exc:  # noqa: BLE001
        return case.make_result("FAIL", f"invalid batch-report.json: {exc}")
    summary = rep.get("summary", {}) if isinstance(rep, dict) else {}
    if (
        not isinstance(summary, dict)
        or summary.get("converted", 0) < 1
        or summary.get("failed", 0) != 0
        or summary.get("unreadable", 0) != 0
        or summary.get("files_written", 0) < 1
    ):
        return case.make_result("FAIL", f"batch-report.json summary failed: {summary}")
    return case.make_result("PASS", f"UDK .tfc batch completed ({summary})")


def _t1_e2e08_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E08_05"]
    udk_dir = _need_asset(ctx, case, "nas_udk_tfc_dir")
    if isinstance(udk_dir, CaseResult):
        return udk_dir
    pkg = _pick_udk_tfc_map(udk_dir)
    if pkg is None:
        return case.make_result("SKIP", "no .udk map files")
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_export_texture",
                    "arguments": {"package": str(pkg), "all": True, "output": "udk_tex", "include_image": False},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    pngs = _all_files(mcp_dir / "udk_tex", (".png",))
    if not pngs:
        return case.make_result("FAIL", "MCP UDK .tfc exported 0 PNGs")
    ok, msg = validate_image_file(pngs[0])
    return case.make_result("PASS" if ok else "FAIL", f"MCP UDK .tfc exported {len(pngs)} PNG(s), {msg}")


# ---------------------------------------------------------------------------
# E2E-09: UDK v806 skeletal, v868 static/maps, UDK sounds & support catalog
# ---------------------------------------------------------------------------


def _t1_e2e09_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E09_01"]
    r_json = run_cli(ctx.cli, ["--json", "support"])
    r_md = run_cli(ctx.cli, ["support", "--markdown"])
    if r_json.returncode != 0 or r_md.returncode != 0:
        return case.make_result("FAIL", f"support rc=({r_json.returncode},{r_md.returncode})")
    games = json.loads(r_json.stdout)
    ids = {g.get("id") for g in games}
    required = {"unreal", "ut99", "ut99dc", "ut99ps2", "uc1", "uc2", "udk", "ut4", "ue5"}
    missing = required - ids
    if missing or "|" not in r_md.stdout:
        return case.make_result("FAIL", f"missing games {missing} or invalid markdown")
    return case.make_result("PASS", f"support catalog covers {len(ids)} games + markdown")


def _t1_e2e09_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E09_02"]
    r = run_cli(ctx.cli, ["--json", "support", "udk"])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    rows = json.loads(r.stdout)
    udk = rows[0] if isinstance(rows, list) else rows
    levels = {s["kind"]: s["level"] for s in udk.get("support", [])}
    if levels.get("static_meshes") != "works" or levels.get("maps") != "works":
        return case.make_result("FAIL", f"stale UDK catalog levels: {levels}")
    return case.make_result("PASS", f"UDK catalog reflects static_meshes/maps={levels['maps']}")


def _t1_e2e09_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E09_03"]
    upk = _need_asset(ctx, case, "nas_udk_v810")
    if isinstance(upk, CaseResult):
        return upk
    out = ctx.case_dir(case.case_id) / "udk_v810"
    r = run_cli(ctx.cli, ["convert", str(upk), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UDK v810 skel: {info}")


def _t1_e2e09_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E09_04"]
    udk_map = _need_asset(ctx, case, "nas_udk_v868_map")
    if isinstance(udk_map, CaseResult):
        return udk_map
    out = ctx.case_dir(case.case_id) / "foliage"
    r = run_cli(ctx.cli, ["convert", str(udk_map), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UDK v868 map: {info}")


def _t1_e2e09_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E09_05"]
    snd = _need_asset(ctx, case, "nas_udk_v868_sound")
    if isinstance(snd, CaseResult):
        return snd
    out = ctx.case_dir(case.case_id) / "udk_sounds"
    r = run_cli(ctx.cli, ["export-sound", str(snd), "--all", "--wav", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    wavs = _all_files(out, (".wav", ".ogg"))
    if not wavs:
        return case.make_result("FAIL", "no audio files from UDK SoundNodeWave")
    ok, msg = validate_audio_file(wavs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UDK sounds: {len(wavs)}, {msg}")


def _t1_e2e09_06(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E09_06"]
    upk = _need_asset(ctx, case, "nas_udk_v805")
    if isinstance(upk, CaseResult):
        return upk
    out = ctx.case_dir(case.case_id) / "udk_v805"
    r = run_cli(ctx.cli, ["convert", str(upk), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UDK v805 pre-806 skel: {info}")


# ---------------------------------------------------------------------------
# E2E-10: UE1 Dreamcast .DAT placed actors & PVRT
# ---------------------------------------------------------------------------


def _t1_e2e10_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E10_01"]
    pvr = _need_asset(ctx, case, "nas_ut99_dc_pvr")
    if isinstance(pvr, CaseResult):
        return pvr
    out = ctx.case_dir(case.case_id) / "0gdtex.png"
    r = run_cli(ctx.cli, ["export-texture", str(pvr), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"DC 0GDTEX.PVR: {msg}", [str(out)])


def _t1_e2e10_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E10_02"]
    dat = _need_asset(ctx, case, "nas_ut99_dc_dat")
    if isinstance(dat, CaseResult):
        return dat
    out = ctx.case_dir(case.case_id) / "dc_agony"
    r = run_cli(ctx.cli, ["convert", str(dat), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    map_json = out / "map.json"
    if not info["valid"] or not map_json.exists():
        return case.make_result("FAIL", f"DC .DAT gltf/map.json invalid: {info}")
    mj = json.loads(map_json.read_text())
    actors = mj.get("actors", [])
    if not actors or not any(a.get("mesh_exported") for a in actors):
        return case.make_result("FAIL", f"DC .DAT map.json missing placed actor meshes (actors={len(actors)})")
    return case.make_result("PASS", f"DC DM_AGONY_DC.DAT verts={info['vertices']} actors={len(actors)}", [str(gltf)])


def _t1_e2e10_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E10_03"]
    work = ctx.case_dir(case.case_id)
    pvrs = ctx.fixtures["pvrt"]
    for key in ("yuv422_rect", "yuv422_twiddled"):
        out = work / f"{key}.png"
        r = run_cli(ctx.cli, ["export-texture", str(pvrs[key]), "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"{key} rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_image_file(out)
        if not ok:
            return case.make_result("FAIL", f"{key}: {msg}")
    return case.make_result("PASS", "PVRT YUV422 rect + twiddled decoded to valid PNGs")


def _t1_e2e10_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E10_04"]
    work = ctx.case_dir(case.case_id)
    pvrs = ctx.fixtures["pvrt"]
    for key in ("pal4", "pal8"):
        out = work / f"{key}.png"
        r = run_cli(ctx.cli, ["export-texture", str(pvrs[key]), "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"{key} rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_image_file(out)
        if not ok:
            return case.make_result("FAIL", f"{key}: {msg}")
    return case.make_result("PASS", "PVRT PAL4 + PAL8 decoded to valid PNGs")


def _t1_e2e10_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E10_05"]
    dat = _need_asset(ctx, case, "nas_ut99_dc_dat")
    if isinstance(dat, CaseResult):
        return dat
    out = ctx.case_dir(case.case_id) / "dc_agony.3mf"
    r = run_cli(ctx.cli, ["print", str(dat), "--longest", "150", "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_3mf(out)
    return case.make_result("PASS" if ok else "FAIL", f"DC .DAT 3MF: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-11: UE1 PS2 .lin embedded textures
# ---------------------------------------------------------------------------


def _t1_e2e11_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E11_01"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_agony")
    if isinstance(lin, CaseResult):
        return lin
    r = run_cli(ctx.cli, ["--json", "scan", str(lin)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    fk = data.get("file_kind")
    kind_val = fk.get("kind") if isinstance(fk, dict) else fk
    if kind_val != "linear_load" or data.get("engine") != "UE1":
        return case.make_result("FAIL", f"unexpected PS2 scan metadata: kind={fk}, engine={data.get('engine')}")
    return case.make_result("PASS", f"PS2 scan kind={kind_val} engine={data.get('engine')}")


def _t1_e2e11_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E11_02"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_agony")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "ps2_agony"
    r = run_cli(ctx.cli, ["convert", str(lin), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    if not info["valid"] or info["images"] == 0:
        return case.make_result("FAIL", f"PS2 .lin expected embedded images in glTF: {info}")
    return case.make_result("PASS", f"PS2 dm-agony verts={info['vertices']} images={info['images']}", [str(gltf)])


def _t1_e2e11_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E11_03"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_agony")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "ps2_tex"
    r = run_cli(ctx.cli, ["export-texture", str(lin), "--all", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    pngs = _all_files(out, (".png",))
    if not pngs:
        return case.make_result("FAIL", "no PNGs exported from PS2 dm-agony.lin")
    ok, msg = validate_image_file(pngs[0])
    return case.make_result("PASS" if ok else "FAIL", f"PS2 map textures: {len(pngs)}, {msg}")


def _t1_e2e11_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E11_04"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_common")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "ps2_common_tex"
    r = run_cli(ctx.cli, ["export-texture", str(lin), "--all", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    pngs = _all_files(out, (".png",))
    if not pngs:
        return case.make_result("FAIL", "no PNGs exported from PS2 common.lin")
    for png in pngs[:5]:
        ok, msg = validate_image_file(png)
        if not ok:
            return case.make_result("FAIL", f"invalid PS2 common.lin PNG {png.name}: {msg}")
    return case.make_result("PASS", f"PS2 common.lin exported {len(pngs)} texture(s)")


def _t1_e2e11_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E11_05"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_agony")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "ps2_agony.png"
    r = run_cli(ctx.cli, ["render", str(lin), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"PS2 render: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-12: UE2 UC1 .lin placed StaticMeshActors
# ---------------------------------------------------------------------------


def _t1_e2e12_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E12_01"]
    utx = _need_asset(ctx, case, "uc1_adrift_utx")
    if isinstance(utx, CaseResult):
        return utx
    out = ctx.case_dir(case.case_id) / "adrift_utx"
    r = run_cli(ctx.cli, ["export-texture", str(utx), "--all", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    pngs = _all_files(out, (".png",))
    if not pngs:
        return case.make_result("FAIL", "no PNGs exported from AdriftML.utx")
    ok, msg = validate_image_file(pngs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UC1 AdriftML.utx: {len(pngs)}, {msg}")


def _t1_e2e12_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E12_02"]
    lin = _need_asset(ctx, case, "nas_uc1_adrift")
    if isinstance(lin, CaseResult):
        return lin
    r = run_cli(ctx.cli, ["--json", "scan", str(lin)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    fk = data.get("file_kind")
    kind_val = fk.get("kind") if isinstance(fk, dict) else fk
    if kind_val != "linear_load" or data.get("engine") != "UE2":
        return case.make_result("FAIL", f"unexpected UC1 scan metadata: kind={fk}, engine={data.get('engine')}")
    return case.make_result("PASS", f"UC1 scan kind={kind_val} engine={data.get('engine')}")


def _t1_e2e12_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E12_03"]
    lin = _need_asset(ctx, case, "nas_uc1_adrift")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "uc1_adrift"
    r = run_cli(ctx.cli, ["convert", str(lin), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    map_json = out / "map.json"
    if not info["valid"] or not map_json.exists():
        return case.make_result("FAIL", f"UC1 BR-Adrift glTF/map.json check failed: {info}")
    mj = json.loads(map_json.read_text())
    actors = mj.get("actors", [])
    exported_actors = sum(1 for a in actors if a.get("mesh_exported"))
    if not actors or exported_actors == 0:
        return case.make_result("FAIL", f"UC1 BR-Adrift map.json missing placed StaticMeshActors (actors={len(actors)}, exported={exported_actors})")
    return case.make_result("PASS", f"UC1 BR-Adrift verts={info['vertices']} placed_actors={exported_actors}/{len(actors)}", [str(gltf)])


def _t1_e2e12_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E12_04"]
    lin = _need_asset(ctx, case, "nas_uc1_adrift")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "uc1_adrift.3mf"
    r = run_cli(ctx.cli, ["print", str(lin), "--longest", "150", "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_3mf(out)
    return case.make_result("PASS" if ok else "FAIL", f"UC1 3MF: {msg}", [str(out)])


def _t1_e2e12_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E12_05"]
    lin = _need_asset(ctx, case, "nas_uc1_adrift")
    if isinstance(lin, CaseResult):
        return lin
    out = ctx.case_dir(case.case_id) / "uc1_adrift"
    r = run_cli(ctx.cli, ["convert", str(lin), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "missing UC1 glTF for Blender")
    return _run_blender_single(case, ctx, gltf)


# ---------------------------------------------------------------------------
# E2E-13: UE2 UC1 & UC2 Xbox XACT audio
# ---------------------------------------------------------------------------


def _t1_e2e13_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E13_01"]
    uax = _need_asset(ctx, case, "ue2_player_footsteps")
    if isinstance(uax, CaseResult):
        return uax
    out = ctx.case_dir(case.case_id) / "footsteps"
    r = run_cli(ctx.cli, ["export-sound", str(uax), "--all", "--wav", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    wavs = _all_files(out, (".wav",))
    if not wavs:
        return case.make_result("FAIL", "no .wav files exported from PlayerFootSteps.uax")
    ok, msg = validate_audio_file(wavs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UE2 UAX: {len(wavs)} wavs, {msg}")


def _t1_e2e13_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E13_02"]
    xwb = _need_asset(ctx, case, "nas_uc1_xwb")
    if isinstance(xwb, CaseResult):
        return xwb
    out = ctx.case_dir(case.case_id) / "uc1_wavs"
    r = run_cli(ctx.cli, ["export-sound", str(xwb), "--all", "--wav", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    wavs = _all_files(out, (".wav",))
    if not wavs:
        return case.make_result("FAIL", "no WAVs decoded from UC1 WEAPONSOUNDS.xwb")
    ok, msg = validate_audio_file(wavs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UC1 XACT .xwb: {len(wavs)} wavs, {msg}")


def _t1_e2e13_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E13_03"]
    xwb = _need_asset(ctx, case, "nas_uc2_xbox_xwb")
    if isinstance(xwb, CaseResult):
        return xwb
    out = ctx.case_dir(case.case_id) / "uc2_wavs"
    r = run_cli(ctx.cli, ["export-sound", str(xwb), "--all", "--wav", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    wavs = _all_files(out, (".wav",))
    if not wavs:
        return case.make_result("FAIL", "no WAVs decoded from UC2 A_Weapon.xwb")
    ok, msg = validate_audio_file(wavs[0])
    return case.make_result("PASS" if ok else "FAIL", f"UC2 XACT .xwb: {len(wavs)} wavs, {msg}")


def _t1_e2e13_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E13_04"]
    xwb = _need_asset(ctx, case, "nas_uc2_xbox_xwb")
    if isinstance(xwb, CaseResult):
        return xwb
    work = ctx.case_dir(case.case_id)
    src_dir = work / "xwb_dir"
    src_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(xwb, src_dir / xwb.name)
    out = work / "batch_out"
    r = run_cli(ctx.cli, ["batch", str(src_dir), "-o", str(out), "--json"])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    report = out / "batch-report.json"
    if not report.exists():
        return case.make_result("FAIL", "missing batch-report.json for .xwb")
    try:
        rep = json.loads(report.read_text())
    except Exception as exc:  # noqa: BLE001
        return case.make_result("FAIL", f"invalid batch-report.json for .xwb: {exc}")
    summary = rep.get("summary", {}) if isinstance(rep, dict) else {}
    if (
        not isinstance(summary, dict)
        or summary.get("converted", 0) < 1
        or summary.get("failed", 0) != 0
        or summary.get("unreadable", 0) != 0
        or summary.get("files_written", 0) < 1
    ):
        return case.make_result("FAIL", f"batch-report.json summary failed for .xwb: {summary}")
    return case.make_result("PASS", f"batch processed .xwb cleanly ({summary})")


def _t1_e2e13_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E13_05"]
    xwb = _need_asset(ctx, case, "nas_uc1_xwb")
    if isinstance(xwb, CaseResult):
        return xwb
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_export_sound",
                    "arguments": {"package": str(xwb), "all": True, "wav": True, "output": "uc1_xact"},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    wavs = _all_files(mcp_dir / "uc1_xact", (".wav",))
    if not wavs:
        return case.make_result("FAIL", "MCP UC1 XACT exported 0 WAVs")
    ok, msg = validate_audio_file(wavs[0])
    return case.make_result("PASS" if ok else "FAIL", f"MCP UC1 XACT exported {len(wavs)} WAVs, {msg}")


# ---------------------------------------------------------------------------
# E2E-14: UE2 UC2 Xbox .xpr (lic=1) static meshes, animations, & weapons
# ---------------------------------------------------------------------------


def _t1_e2e14_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E14_01"]
    kf = _need_asset(ctx, case, "uc2_k_female")
    if isinstance(kf, CaseResult):
        return kf
    out = ctx.case_dir(case.case_id) / "k_female"
    r = run_cli(ctx.cli, ["convert", str(kf), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UC2 K_Female.ukx: {info}", [str(gltf)] if gltf else [])


def _t1_e2e14_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E14_02"]
    usx = _need_asset(ctx, case, "nas_uc2_xbox_usx")
    if isinstance(usx, CaseResult):
        return usx
    out = ctx.case_dir(case.case_id) / "uc2_arch.gltf"
    r = run_cli(ctx.cli, ["export-mesh", str(usx), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    info = validate_gltf(out)
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UC2 Xbox StaticMesh lic=1: {info}", [str(out)])


def _t1_e2e14_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E14_03"]
    avaris = _need_asset(ctx, case, "nas_uc2_avaris_dir")
    flak_xpr = _need_asset(ctx, case, "nas_uc2_avaris_flak_xpr")
    if isinstance(avaris, CaseResult):
        return avaris
    if isinstance(flak_xpr, CaseResult):
        return flak_xpr
    work = ctx.case_dir(case.case_id)
    xpr_out = work / "flak_xpr"
    r_xpr = run_cli(ctx.cli, ["export-texture", str(flak_xpr), "--all", "-o", str(xpr_out)])
    if r_xpr.returncode != 0:
        return case.make_result("FAIL", f"xpr rc={r_xpr.returncode}: {r_xpr.stderr.strip()}")
    pngs = _all_files(xpr_out, (".png",))
    if not pngs or not validate_image_file(pngs[0])[0]:
        return case.make_result("FAIL", f"invalid FlakCannon_a_uma.xpr PNG output (count={len(pngs)})")

    flak_ukx = avaris / "XboxAnimations/K_Weapons.ukx"
    if not flak_ukx.exists():
        flak_ukx = next((avaris / "XboxAnimations").glob("*.ukx"), None)
    if not flak_ukx or not flak_ukx.exists():
        return case.make_result("SKIP", "no .ukx found under Avaris XboxAnimations")
    out = work / "avaris_weapons"
    r = run_cli(ctx.cli, ["convert", str(flak_ukx), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    if not info["valid"] or info["images"] == 0:
        return case.make_result("FAIL", f"UC2 Avaris weapon glTF missing valid geometry or images: {info}")
    return case.make_result("PASS", f"UC2 Avaris xpr={len(pngs)} png(s) + weapon glTF images={info['images']}", [str(gltf)])


def _t1_e2e14_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E14_04"]
    kw = _need_asset(ctx, case, "nas_uc2_k_weapons")
    if isinstance(kw, CaseResult):
        return kw
    r = run_cli(ctx.cli, ["--json", "weapon-info", str(kw), "--asset", "HandsLauren"])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    if not data:
        return case.make_result("FAIL", "empty weapon-info JSON for UC2 K_Weapons.ukx")
    return case.make_result("PASS", "UC2 K_Weapons weapon-info verified")


def _t1_e2e14_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E14_05"]
    usx = _need_asset(ctx, case, "nas_uc2_xbox_usx")
    if isinstance(usx, CaseResult):
        return usx
    out = ctx.case_dir(case.case_id) / "uc2_arch.3mf"
    r = run_cli(ctx.cli, ["print", str(usx), "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_3mf(out)
    return case.make_result("PASS" if ok else "FAIL", f"UC2 Xbox 3MF: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-15: Cross-gen glTF & FBX export parity
# ---------------------------------------------------------------------------


def _t1_e2e15_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E15_01"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    work = ctx.case_dir(case.case_id)
    gltf_out = work / "human.gltf"
    fbx_dir = work / "human_fbx"
    r1 = run_cli(ctx.cli, ["export", str(hf), "-o", str(gltf_out)])
    r2 = run_cli(ctx.cli, ["convert", str(hf), "--to", "fbx", "-o", str(fbx_dir)])
    if r1.returncode != 0 or r2.returncode != 0:
        return case.make_result("FAIL", f"rc=({r1.returncode},{r2.returncode})")
    g_info = validate_gltf(gltf_out)
    fbx = _first_file(fbx_dir, (".fbx",))
    f_ok, f_msg = validate_fbx(fbx) if fbx else (False, "missing .fbx")
    if not g_info["valid"] or not f_ok:
        return case.make_result("FAIL", f"gltf={g_info} fbx={f_msg}")
    return case.make_result("PASS", f"UE2 export glTF + convert FBX ({f_msg})", [str(gltf_out), str(fbx)])


def _t1_e2e15_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E15_02"]
    cv = _need_asset(ctx, case, "ue4_codevein")
    if isinstance(cv, CaseResult):
        return cv
    out = ctx.case_dir(case.case_id) / "cv_fbx"
    r = run_cli(ctx.cli, ["--ue", "4.18", "convert", str(cv), "--to", "fbx", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    fbx = _first_file(out, (".fbx",))
    ok, msg = validate_fbx(fbx) if fbx else (False, "missing .fbx")
    return case.make_result("PASS" if ok else "FAIL", f"UE4 convert --to fbx: {msg}", [str(fbx)] if fbx else [])


def _t1_e2e15_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E15_03"]
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(sphere, CaseResult):
        return sphere
    if isinstance(usmap, CaseResult):
        return usmap
    out = ctx.case_dir(case.case_id) / "sphere_fbx"
    r = run_cli(ctx.cli, ["--ue", "5.1", "--usmap", str(usmap), "convert", str(sphere), "--to", "fbx", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    fbx = _first_file(out, (".fbx",))
    ok, msg = validate_fbx(fbx) if fbx else (False, "missing .fbx")
    return case.make_result("PASS" if ok else "FAIL", f"UE5 StaticMesh convert --to fbx: {msg}", [str(fbx)] if fbx else [])


def _t1_e2e15_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E15_04"]
    cv = _need_asset(ctx, case, "ue4_codevein")
    if isinstance(cv, CaseResult):
        return cv
    out = ctx.case_dir(case.case_id) / "cv_export.gltf"
    r = run_cli(ctx.cli, ["--ue", "4.18", "export", str(cv), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    info = validate_gltf(out)
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UE4 export gltf: {info}", [str(out)])


def _t1_e2e15_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E15_05"]
    upak = _need_asset(ctx, case, "ue1_upak")
    ue3 = _need_asset(ctx, case, "ue3_simple_meshes")
    if isinstance(upak, CaseResult):
        return upak
    if isinstance(ue3, CaseResult):
        return ue3
    work = ctx.case_dir(case.case_id)
    fbx1 = work / "upak.fbx"
    fbx3 = work / "ue3.fbx"
    r1 = run_cli(ctx.cli, ["export-mesh", str(upak), "-o", str(fbx1)])
    r3 = run_cli(ctx.cli, ["export-mesh", str(ue3), "-o", str(fbx3)])
    if r1.returncode != 0 or r3.returncode != 0:
        return case.make_result("FAIL", f"rc=({r1.returncode},{r3.returncode})")
    ok1, m1 = validate_fbx(fbx1)
    ok3, m3 = validate_fbx(fbx3)
    if not (ok1 and ok3):
        return case.make_result("FAIL", f"ue1={m1} ue3={m3}")
    return case.make_result("PASS", f"UE1 + UE3 export-mesh FBX: {m1}; {m3}", [str(fbx1), str(fbx3)])


def _t1_e2e15_06(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E15_06"]
    unr = _need_asset(ctx, case, "nas_u1_1995_unr")
    if isinstance(unr, CaseResult):
        return unr
    out = ctx.case_dir(case.case_id) / "u1_1995"
    r = run_cli(ctx.cli, ["convert", str(unr), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(out, (".gltf",))
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"1995 UnrealResource: {info}", [str(gltf)] if gltf else [])


# ---------------------------------------------------------------------------
# E2E-16: Cross-gen 3D Print, Viewer/Render, Blender & MCP parity
# ---------------------------------------------------------------------------


def _t1_e2e16_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E16_01"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    work = ctx.case_dir(case.case_id)
    out_3mf = work / "hf.3mf"
    out_stl = work / "hf.stl"
    out_obj = work / "hf.obj"
    r1 = run_cli(ctx.cli, ["--json", "print", str(hf), "--base", "round", "-o", str(out_3mf)])
    r2 = run_cli(ctx.cli, ["print", str(hf), "--base", "none", "-o", str(out_stl)])
    r3 = run_cli(ctx.cli, ["print", str(hf), "--base", "square", "-o", str(out_obj)])
    if r1.returncode != 0 or r2.returncode != 0 or r3.returncode != 0:
        return case.make_result("FAIL", f"print rc=({r1.returncode},{r2.returncode},{r3.returncode})")
    rep = json.loads(r1.stdout)
    if rep.get("result", {}).get("triangles", 0) <= 0 or rep.get("result", {}).get("volume_mm3", 0) <= 0:
        return case.make_result("FAIL", f"bad PrintReport: {rep}")
    ok1, m1 = validate_3mf(out_3mf)
    ok2, m2 = validate_stl(out_stl)
    ok3, m3 = validate_obj(out_obj)
    if not (ok1 and ok2 and ok3):
        return case.make_result("FAIL", f"3mf={m1} stl={m2} obj={m3}")
    return case.make_result("PASS", f"Print 3MF/STL/OBJ: {m1}; {m2}; {m3}", [str(out_3mf), str(out_stl), str(out_obj)])


def _t1_e2e16_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E16_02"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    out = ctx.case_dir(case.case_id) / "hf_render.png"
    r = run_cli(ctx.cli, ["render", str(hf), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"Render PNG: {msg}", [str(out)])


def _t1_e2e16_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E16_03"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    work = ctx.case_dir(case.case_id)
    gltf_dir = work / "hf_gltf"
    r = run_cli(ctx.cli, ["convert", str(hf), "--to", "gltf", "-o", str(gltf_dir)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"convert rc={r.returncode}: {r.stderr.strip()}")
    gltf = _first_file(gltf_dir, (".gltf",))
    if not gltf:
        return case.make_result("FAIL", "missing glTF for Blender check")
    return _run_blender_single(case, ctx, gltf, expect_skin=True, expect_anim=True, expect_displacement=True)


def _t1_e2e16_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E16_04"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(ctx.cli, [{"id": 1, "method": "tools/list"}], mcp_dir)
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP tools/list error: {resp}")
    tools = resp["result"].get("tools", [])
    by_name = {t["name"]: t for t in tools}
    if "unrealizer_export_mesh" not in by_name:
        return case.make_result("FAIL", "MCP missing unrealizer_export_mesh tool")
    conv_enum = by_name.get("unrealizer_convert", {}).get("inputSchema", {}).get("properties", {}).get("to", {}).get("enum", [])
    if "fbx" not in conv_enum:
        return case.make_result("FAIL", f"unrealizer_convert missing 'fbx' enum: {conv_enum}")
    vopen_props = by_name.get("unrealizer_viewer_open", {}).get("inputSchema", {}).get("properties", {})
    for param in ("ue", "usmap", "aes_key"):
        if param not in vopen_props:
            return case.make_result("FAIL", f"unrealizer_viewer_open missing UE4/5 param `{param}`")
    return case.make_result("PASS", f"MCP tools={len(tools)} includes export_mesh, fbx, viewer_open UE4/5 params")


def _t1_e2e16_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E16_05"]
    upak = _need_asset(ctx, case, "ue1_upak")
    if isinstance(upak, CaseResult):
        return upak
    out = ctx.case_dir(case.case_id) / "upak.3mf"
    r = run_cli(ctx.cli, ["print", str(upak), "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_3mf(out)
    return case.make_result("PASS" if ok else "FAIL", f"UE1 UPak print: {msg}", [str(out)])


def _t1_e2e16_06(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T1_E2E16_06"]
    gem = _need_asset(ctx, case, "u2_aida_gem")
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(gem, CaseResult):
        return gem
    if isinstance(sphere, CaseResult):
        return sphere
    if isinstance(usmap, CaseResult):
        return usmap

    if not BLENDER_BIN.exists():
        return case.make_result("SKIP", "Blender binary missing")
    work = ctx.case_dir(case.case_id)
    manifest = work / "addon_manifest.json"
    out_json = Path(str(manifest) + ".out.json")
    out_json.unlink(missing_ok=True)
    manifest.write_text(
        json.dumps(
            {
                "cli": str(ctx.cli),
                "items": [
                    {"id": "aida_gem", "source": str(gem), "out_dir": str(work / "gem")},
                    {"id": "clay_ue5", "source": str(sphere), "out_dir": str(work / "clay"), "ue": "5.1"},
                ],
            }
        )
    )
    cmd = [
        str(BLENDER_BIN),
        "-b",
        "--factory-startup",
        "--python",
        str((REPO_ROOT / "scripts/e2e/common.py").resolve()),
        "--",
        "--blender-addon-test",
        str(manifest),
    ]
    r = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        timeout=180,
        env={**os.environ, "UNREALIZER_USMAP": str(usmap)},
    )
    if r.returncode != 0 or not out_json.exists():
        return case.make_result("FAIL", f"addon test failed rc={r.returncode}: {r.stderr[-300:]}")
    recs = json.loads(out_json.read_text())
    if len(recs) != 2:
        return case.make_result("FAIL", f"expected 2 addon records, got {len(recs)}: {recs}")
    bad = [rec for rec in recs if not rec.get("ok")]
    if bad:
        return case.make_result("FAIL", f"addon failures: {bad}")
    return case.make_result("PASS", f"Blender addon verified {len(recs)} items (.gem + UE5)")


TIER1_CASES: list[E2ECase] = [
    # E2E-01 (5)
    E2ECase("T1_E2E01_01", 1, "E2E-01", "List unencrypted UE5.8 JumpCut IoStore", "cli", "baseline", _t1_e2e01_01),
    E2ECase("T1_E2E01_02", 1, "E2E-01", "List indexed AES-CTR IoStore with --aes-key", "cli", "r1", _t1_e2e01_02),
    E2ECase("T1_E2E01_03", 1, "E2E-01", "Unpack indexed AES-CTR IoStore chunk", "cli", "r1", _t1_e2e01_03),
    E2ECase("T1_E2E01_04", 1, "E2E-01", "Unpack indexed AES-CTR IoStore via UNREALIZER_AES_KEY", "cli", "r1", _t1_e2e01_04),
    E2ECase("T1_E2E01_05", 1, "E2E-01", "MCP unrealizer_unpack_list on AES-CTR IoStore", "mcp", "r1", _t1_e2e01_05),
    # E2E-02 (6)
    E2ECase("T1_E2E02_01", 1, "E2E-02", "Cooked UE5 Clay Texture2D export with --usmap", "cli", "baseline", _t1_e2e02_01),
    E2ECase("T1_E2E02_02", 1, "E2E-02", "Uncooked TSF_G16 & TSF_RGBA16 TextureSource export", "cli", "r1", _t1_e2e02_02),
    E2ECase("T1_E2E02_03", 1, "E2E-02", "Uncooked HDR TSF_RGBA16F/RGBA32F/BGRE8 EXR export", "cli", "r1", _t1_e2e02_03),
    E2ECase("T1_E2E02_04", 1, "E2E-02", "Uncooked TSF_RGBA8 channel preservation", "cli", "r1", _t1_e2e02_04),
    E2ECase("T1_E2E02_05", 1, "E2E-02", "Uncooked Texture2DArray & TextureCube --all export", "cli", "r1", _t1_e2e02_05),
    E2ECase("T1_E2E02_06", 1, "E2E-02", "Real NAS HDRI TextureCube export", "cli", "r1", _t1_e2e02_06, requires_nas=True),
    # E2E-03 (5)
    E2ECase("T1_E2E03_01", 1, "E2E-03", "UE5.8 JumpCut SoundWave info via IoStore --game", "cli", "baseline", _t1_e2e03_01),
    E2ECase("T1_E2E03_02", 1, "E2E-03", "UE5.8 JumpCut SoundWave export-sound", "cli", "r1", _t1_e2e03_02),
    E2ECase("T1_E2E03_03", 1, "E2E-03", "UE5 USoundWave BINKA & RADA streamed chunks", "cli", "r1", _t1_e2e03_03),
    E2ECase("T1_E2E03_04", 1, "E2E-03", "UE5 USoundWave OPUS streamed chunk export", "cli", "r1", _t1_e2e03_04),
    E2ECase("T1_E2E03_05", 1, "E2E-03", "UE5 USoundWave ADPCM --wav decode", "cli", "r1", _t1_e2e03_05),
    # E2E-04 (5)
    E2ECase("T1_E2E04_01", 1, "E2E-04", "Cooked UE4.18 CodeVein SkeletalMesh convert to glTF", "cli", "baseline", _t1_e2e04_01),
    E2ECase("T1_E2E04_02", 1, "E2E-04", "ACL stripped-keyframe AnimSequence glTF export", "cli", "r1", _t1_e2e04_02),
    E2ECase("T1_E2E04_03", 1, "E2E-04", "ACL database-split AnimSequence glTF export", "cli", "r1", _t1_e2e04_03),
    E2ECase("T1_E2E04_04", 1, "E2E-04", "ACL database-split resolution via --search", "cli", "r1", _t1_e2e04_04),
    E2ECase("T1_E2E04_05", 1, "E2E-04", "Blender import of stripped-keyframe ACL animation", "blender", "r1", _t1_e2e04_05, requires_blender=True),
    # E2E-05 (5)
    E2ECase("T1_E2E05_01", 1, "E2E-05", "Cooked UE5 Clay StaticMesh convert to glTF", "cli", "baseline", _t1_e2e05_01),
    E2ECase("T1_E2E05_02", 1, "E2E-05", "Nanite-only UE5 StaticMesh export-mesh glTF", "cli", "r1", _t1_e2e05_02),
    E2ECase("T1_E2E05_03", 1, "E2E-05", "Nanite-only UE5 StaticMesh convert to glTF", "cli", "r1", _t1_e2e05_03),
    E2ECase("T1_E2E05_04", 1, "E2E-05", "Nanite-only UE5 StaticMesh 3D Print .3mf", "print", "r1", _t1_e2e05_04),
    E2ECase("T1_E2E05_05", 1, "E2E-05", "Nanite-only UE5 StaticMesh export-mesh FBX", "cli", "r1", _t1_e2e05_05),
    # E2E-06 (5)
    E2ECase("T1_E2E06_01", 1, "E2E-06", "Uncooked UE5.7 female_common export listing", "cli", "baseline", _t1_e2e06_01),
    E2ECase("T1_E2E06_02", 1, "E2E-06", "Uncooked UE5.7 female_common convert to glTF", "cli", "r1", _t1_e2e06_02),
    E2ECase("T1_E2E06_03", 1, "E2E-06", "Uncooked UE5.7 female_common export-mesh glTF", "cli", "r1", _t1_e2e06_03),
    E2ECase("T1_E2E06_04", 1, "E2E-06", "Real NAS UC2004_UE5 Malcolm SkeletalMesh glTF", "cli", "r1", _t1_e2e06_04, requires_nas=True),
    E2ECase("T1_E2E06_05", 1, "E2E-06", "Real NAS Tron2_UE5 ALAN SkeletalMesh glTF", "cli", "r1", _t1_e2e06_05, requires_nas=True),
    # E2E-07 (5)
    E2ECase("T1_E2E07_01", 1, "E2E-07", "UE5.8 JumpCut StaticMesh list via IoStore --game", "cli", "baseline", _t1_e2e07_01),
    E2ECase("T1_E2E07_02", 1, "E2E-07", "Real NAS UnrealTournamentEditor FRawMesh export-mesh", "cli", "r1", _t1_e2e07_02, requires_nas=True),
    E2ECase("T1_E2E07_03", 1, "E2E-07", "Real NAS UnrealTournamentEditor FRawMesh convert", "cli", "r1", _t1_e2e07_03, requires_nas=True),
    E2ECase("T1_E2E07_04", 1, "E2E-07", "Real NAS UTLegacy uncooked StaticMesh export-mesh", "cli", "r1", _t1_e2e07_04, requires_nas=True),
    E2ECase("T1_E2E07_05", 1, "E2E-07", "Real NAS UnrealTournamentEditor FRawMesh 3D Print", "print", "r1", _t1_e2e07_05, requires_nas=True),
    # E2E-08 (5)
    E2ECase("T1_E2E08_01", 1, "E2E-08", "UT3 inline Texture2D export-texture --all", "cli", "baseline", _t1_e2e08_01),
    E2ECase("T1_E2E08_02", 1, "E2E-08", "Nested UDK .tfc ancestor CookedPC texture export", "cli", "r2", _t1_e2e08_02, requires_nas=True),
    E2ECase("T1_E2E08_03", 1, "E2E-08", "Nested UDK .tfc map convert to textured glTF", "cli", "r2", _t1_e2e08_03, requires_nas=True),
    E2ECase("T1_E2E08_04", 1, "E2E-08", "Nested UDK .tfc batch processing", "cli", "r2", _t1_e2e08_04, requires_nas=True),
    E2ECase("T1_E2E08_05", 1, "E2E-08", "MCP unrealizer_export_texture on UDK .tfc package", "mcp", "r2", _t1_e2e08_05, requires_nas=True),
    # E2E-09 (6)
    E2ECase("T1_E2E09_01", 1, "E2E-09", "support --json & --markdown game catalog", "cli", "baseline", _t1_e2e09_01),
    E2ECase("T1_E2E09_02", 1, "E2E-09", "support udk --json reflects v868 static & map support", "cli", "r2", _t1_e2e09_02),
    E2ECase("T1_E2E09_03", 1, "E2E-09", "UDK v810 post-v806 SkeletalMesh glTF conversion", "cli", "r2", _t1_e2e09_03, requires_nas=True),
    E2ECase("T1_E2E09_04", 1, "E2E-09", "UDK v868 FoliageMap.udk glTF conversion", "cli", "r2", _t1_e2e09_04, requires_nas=True),
    E2ECase("T1_E2E09_05", 1, "E2E-09", "UDK v868 SoundNodeWave WAV export", "cli", "r2", _t1_e2e09_05, requires_nas=True),
    E2ECase("T1_E2E09_06", 1, "E2E-09", "UDK v805 pre-v806 SkeletalMesh glTF conversion", "cli", "r2", _t1_e2e09_06, requires_nas=True),
    # E2E-10 (5)
    E2ECase("T1_E2E10_01", 1, "E2E-10", "Dreamcast 0GDTEX.PVR export-texture", "cli", "baseline", _t1_e2e10_01, requires_nas=True),
    E2ECase("T1_E2E10_02", 1, "E2E-10", "Dreamcast DM_AGONY_DC.DAT placed actors glTF", "cli", "r3", _t1_e2e10_02, requires_nas=True),
    E2ECase("T1_E2E10_03", 1, "E2E-10", "Synthetic PVRT YUV422 rectangle & twiddled decode", "cli", "r3", _t1_e2e10_03),
    E2ECase("T1_E2E10_04", 1, "E2E-10", "Synthetic PVRT PAL4 & PAL8 decode", "cli", "r3", _t1_e2e10_04),
    E2ECase("T1_E2E10_05", 1, "E2E-10", "Dreamcast DM_AGONY_DC.DAT 3D Print .3mf", "print", "r3", _t1_e2e10_05, requires_nas=True),
    # E2E-11 (5)
    E2ECase("T1_E2E11_01", 1, "E2E-11", "PS2 dm-agony.lin scan metadata", "cli", "baseline", _t1_e2e11_01, requires_nas=True),
    E2ECase("T1_E2E11_02", 1, "E2E-11", "PS2 dm-agony.lin convert to textured glTF", "cli", "r3", _t1_e2e11_02, requires_nas=True),
    E2ECase("T1_E2E11_03", 1, "E2E-11", "PS2 dm-agony.lin embedded texture export", "cli", "r3", _t1_e2e11_03, requires_nas=True),
    E2ECase("T1_E2E11_04", 1, "E2E-11", "PS2 common.lin embedded texture export", "cli", "r3", _t1_e2e11_04, requires_nas=True),
    E2ECase("T1_E2E11_05", 1, "E2E-11", "PS2 dm-agony.lin headless GPU render", "render", "r3", _t1_e2e11_05, requires_nas=True, requires_gpu_render=True),
    # E2E-12 (5)
    E2ECase("T1_E2E12_01", 1, "E2E-12", "Local UC1 AdriftML.utx texture export", "cli", "baseline", _t1_e2e12_01),
    E2ECase("T1_E2E12_02", 1, "E2E-12", "NAS UC1 BR-Adrift.lin scan metadata", "cli", "r3", _t1_e2e12_02, requires_nas=True),
    E2ECase("T1_E2E12_03", 1, "E2E-12", "NAS UC1 BR-Adrift.lin placed StaticMeshActors glTF", "cli", "r3", _t1_e2e12_03, requires_nas=True),
    E2ECase("T1_E2E12_04", 1, "E2E-12", "NAS UC1 BR-Adrift.lin 3D Print .3mf", "print", "r3", _t1_e2e12_04, requires_nas=True),
    E2ECase("T1_E2E12_05", 1, "E2E-12", "Blender import of UC1 BR-Adrift.lin glTF", "blender", "r3", _t1_e2e12_05, requires_nas=True, requires_blender=True),
    # E2E-13 (5)
    E2ECase("T1_E2E13_01", 1, "E2E-13", "Local UE2 PlayerFootSteps.uax WAV export", "cli", "baseline", _t1_e2e13_01),
    E2ECase("T1_E2E13_02", 1, "E2E-13", "UC1 WEAPONSOUNDS.xwb XACT WAV decode", "cli", "r3", _t1_e2e13_02, requires_nas=True),
    E2ECase("T1_E2E13_03", 1, "E2E-13", "UC2 A_Weapon.xwb XACT WAV decode", "cli", "r3", _t1_e2e13_03, requires_nas=True),
    E2ECase("T1_E2E13_04", 1, "E2E-13", "Batch processing of UC2 XACT .xwb folder", "cli", "r3", _t1_e2e13_04, requires_nas=True),
    E2ECase("T1_E2E13_05", 1, "E2E-13", "MCP unrealizer_export_sound on UC1 .xwb", "mcp", "r3", _t1_e2e13_05, requires_nas=True),
    # E2E-14 (5)
    E2ECase("T1_E2E14_01", 1, "E2E-14", "Local UC2 K_Female.ukx glTF conversion", "cli", "baseline", _t1_e2e14_01),
    E2ECase("T1_E2E14_02", 1, "E2E-14", "UC2 Xbox StaticMesh (lic=1) export-mesh glTF", "cli", "r3", _t1_e2e14_02, requires_nas=True),
    E2ECase("T1_E2E14_03", 1, "E2E-14", "UC2 Avaris _a_uma.xpr weapon anim conversion", "cli", "r3", _t1_e2e14_03, requires_nas=True),
    E2ECase("T1_E2E14_04", 1, "E2E-14", "UC2 K_Weapons.ukx weapon-info JSON", "cli", "r3", _t1_e2e14_04, requires_nas=True),
    E2ECase("T1_E2E14_05", 1, "E2E-14", "UC2 Xbox StaticMesh (lic=1) 3D Print .3mf", "print", "r3", _t1_e2e14_05, requires_nas=True),
    # E2E-15 (6)
    E2ECase("T1_E2E15_01", 1, "E2E-15", "UE2 export glTF + convert --to fbx parity", "cli", "baseline", _t1_e2e15_01),
    E2ECase("T1_E2E15_02", 1, "E2E-15", "UE4 CodeVein convert --to fbx parity", "cli", "r4", _t1_e2e15_02),
    E2ECase("T1_E2E15_03", 1, "E2E-15", "UE5 StaticMesh convert --to fbx parity", "cli", "r4", _t1_e2e15_03),
    E2ECase("T1_E2E15_04", 1, "E2E-15", "UE4 CodeVein export glTF parity", "cli", "r4", _t1_e2e15_04),
    E2ECase("T1_E2E15_05", 1, "E2E-15", "UE1 & UE3 export-mesh FBX parity", "cli", "r4", _t1_e2e15_05),
    E2ECase("T1_E2E15_06", 1, "E2E-15", "1995 UNREAL.UNR UnrealResource convert glTF", "cli", "r4", _t1_e2e15_06, requires_nas=True),
    # E2E-16 (6)
    E2ECase("T1_E2E16_01", 1, "E2E-16", "3D Print 3MF/STL/OBJ + PrintReport on UE2 mesh", "print", "baseline", _t1_e2e16_01),
    E2ECase("T1_E2E16_02", 1, "E2E-16", "Headless GPU render PNG on UE2 character", "render", "baseline", _t1_e2e16_02, requires_gpu_render=True),
    E2ECase("T1_E2E16_03", 1, "E2E-16", "Blender 5.3 import & anim deformation on UE2 mesh", "blender", "baseline", _t1_e2e16_03, requires_blender=True),
    E2ECase("T1_E2E16_04", 1, "E2E-16", "MCP R4 tool catalog (export_mesh, fbx, viewer_open)", "mcp", "r4", _t1_e2e16_04),
    E2ECase("T1_E2E16_05", 1, "E2E-16", "3D Print UE1 UPak.u skeletal/vertex routing", "print", "r4", _t1_e2e16_05),
    E2ECase("T1_E2E16_06", 1, "E2E-16", "Blender addon CLI import for .gem & UE5 StaticMesh", "blender", "r4", _t1_e2e16_06, requires_blender=True),
]

_CASE_BY_ID: dict[str, E2ECase] = {c.case_id: c for c in TIER1_CASES}
