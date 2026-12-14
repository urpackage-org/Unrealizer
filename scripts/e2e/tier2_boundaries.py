#!/usr/bin/env python3
"""Tier 2: Boundary, corner, and negative cases (>=5 per feature across E2E-01..E2E-16)."""

from __future__ import annotations

import json
from pathlib import Path
import shutil
import struct

from .catalog_cases import CaseResult, E2ECase, RunContext, check_clean_error
from .common import (
    run_blender_batch,
    run_cli,
    run_mcp_session,
    validate_audio_file,
    validate_fbx,
    validate_gltf,
    validate_image_file,
    validate_stl,
)


def _need_asset(ctx: RunContext, case: E2ECase, key: str) -> Path | CaseResult:
    p = ctx.asset(key)
    if p is not None:
        return p
    if case.requires_nas and ctx.require_nas:
        return case.make_result("FAIL", f"missing required NAS asset `{key}`")
    return case.make_result("SKIP", f"asset `{key}` not present on disk")


def _neg_cli(
    case: E2ECase,
    ctx: RunContext,
    args: list[str],
    expected_substrings: tuple[str, ...] = (),
    env: dict[str, str] | None = None,
) -> CaseResult:
    r = run_cli(ctx.cli, args, env=env)
    ok, msg = check_clean_error(r.returncode, r.stderr, expected_substrings)
    return case.make_result("PASS" if ok else "FAIL", msg)


# ---------------------------------------------------------------------------
# E2E-01 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e01_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E01_01"]
    pak = _need_asset(ctx, case, "ue4_pak_v11")
    if isinstance(pak, CaseResult):
        return pak
    enc_pak = pak.parent / "pack_v11_encrypt_encryptindex.pak"
    if not enc_pak.exists():
        return case.make_result("SKIP", "pack_v11_encrypt_encryptindex.pak missing")
    return _neg_cli(case, ctx, ["--aes-key", "0x" + "22" * 32, "unpack", "--list", str(enc_pak)])


def _t2_e2e01_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E01_02"]
    return _neg_cli(case, ctx, ["unpack", "--list", str(ctx.fixtures["negative"]["truncated_utoc"])])


def _t2_e2e01_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E01_03"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    return _neg_cli(
        case,
        ctx,
        ["unpack", "--list", str(fx["utoc"])],
        ("--aes-key", "unrealizer_aes_key", "pass the game's aes key"),
    )


def _t2_e2e01_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E01_04"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    return _neg_cli(case, ctx, ["--aes-key", "0x1234", "unpack", "--list", str(fx["utoc"])])


def _t2_e2e01_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E01_05"]
    fx = ctx.fixtures["iostore_ctr_indexed"]
    work = ctx.case_dir(case.case_id)
    solo_utoc = work / "solo.utoc"
    shutil.copy2(fx["utoc"], solo_utoc)
    out = work / "out"
    r = run_cli(ctx.cli, ["--aes-key", fx["key_hex"], "unpack", str(solo_utoc), "-o", str(out)])
    combined = f"{r.stdout}\n{r.stderr}".lower()
    crash_markers = (
        "panicked at",
        "rust_backtrace",
        "sigsegv",
        "sigabrt",
        "aborted",
        "fatal runtime error",
        "stack backtrace:",
    )
    if r.returncode < 0 or r.returncode >= 128:
        return case.make_result("FAIL", f"crash signal exit rc={r.returncode}: {r.stderr.strip()[-250:]}")
    if any(marker in combined for marker in crash_markers):
        return case.make_result("FAIL", f"panic/crash marker detected: {r.stderr.strip()[-250:]}")
    if any(out.rglob("*.uasset")):
        return case.make_result("FAIL", "unexpected .uasset extracted despite missing .ucas")
    if r.returncode == 0 and "missing" not in combined and "could not read" not in combined:
        return case.make_result("FAIL", f"rc=0 without missing/.ucas error indication: {combined[-250:]}")
    if r.returncode == 2 and "usage:" in r.stderr.lower():
        return case.make_result("FAIL", f"unexpected CLI usage error rc=2: {r.stderr.strip()[-250:]}")
    return case.make_result("PASS", f"solo .utoc missing .ucas handled cleanly (rc={r.returncode}, 0 .uasset extracted)")


# ---------------------------------------------------------------------------
# E2E-02 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e02_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E02_01"]
    tex = _need_asset(ctx, case, "ue5_clay_tex")
    if isinstance(tex, CaseResult):
        return tex
    out = ctx.case_dir(case.case_id) / "no_usmap.png"
    return _neg_cli(case, ctx, ["--ue", "5.1", "export-texture", str(tex), "-o", str(out)], ("usmap",))


def _t2_e2e02_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E02_02"]
    tex = _need_asset(ctx, case, "ue5_clay_tex")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(tex, CaseResult):
        return tex
    if isinstance(usmap, CaseResult):
        return usmap
    out = ctx.case_dir(case.case_id) / "mip99.png"
    return _neg_cli(case, ctx, ["--ue", "5.1", "--usmap", str(usmap), "export-texture", str(tex), "--mip", "99", "-o", str(out)], ("mip",))


def _t2_e2e02_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E02_03"]
    out = ctx.case_dir(case.case_id) / "neg_bulk.png"
    return _neg_cli(case, ctx, ["export-texture", str(ctx.fixtures["negative"]["overflow_bulk"]), "-o", str(out)])


def _t2_e2e02_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E02_04"]
    out = ctx.case_dir(case.case_id) / "empty.png"
    return _neg_cli(case, ctx, ["export-texture", str(ctx.fixtures["negative"]["empty_uasset"]), "-o", str(out)])


def _t2_e2e02_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E02_05"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    cube = ctx.fixtures["uncooked_textures"]["synth_tex_cube"]
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_export_texture",
                    "arguments": {"package": str(cube), "all": True, "output": "cube", "include_image": False},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    pngs = sorted((mcp_dir / "cube").rglob("*.png"))
    if len(pngs) < 6:
        return case.make_result("FAIL", f"MCP cube faces={len(pngs)} (< 6)")
    for png in pngs:
        ok, msg = validate_image_file(png)
        if not ok:
            return case.make_result("FAIL", f"MCP cube invalid PNG {png.name}: {msg}")
    return case.make_result("PASS", f"MCP cube faces={len(pngs)} validated")


# ---------------------------------------------------------------------------
# E2E-03 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e03_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E03_01"]
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(sphere, CaseResult):
        return sphere
    if isinstance(usmap, CaseResult):
        return usmap
    out = ctx.case_dir(case.case_id) / "no_snd.wav"
    return _neg_cli(case, ctx, ["--ue", "5.1", "--usmap", str(usmap), "export-sound", str(sphere), "-o", str(out)])


def _t2_e2e03_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E03_02"]
    uax = _need_asset(ctx, case, "ue2_player_footsteps")
    if isinstance(uax, CaseResult):
        return uax
    out = ctx.case_dir(case.case_id) / "missing.wav"
    return _neg_cli(case, ctx, ["export-sound", str(uax), "NoSuchSoundExport", "-o", str(out)])


def _t2_e2e03_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E03_03"]
    out = ctx.case_dir(case.case_id) / "empty.wav"
    return _neg_cli(case, ctx, ["export-sound", str(ctx.fixtures["negative"]["empty_uasset"]), "-o", str(out)])


def _t2_e2e03_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E03_04"]
    # Truncated/external SoundWave chunk simulation via truncated uasset copy
    work = ctx.case_dir(case.case_id)
    src = ctx.fixtures["ue5_soundwaves"]["binka"]
    trunc = work / "trunc_sound.uasset"
    raw = src.read_bytes()
    trunc.write_bytes(raw[:-32])
    return _neg_cli(case, ctx, ["export-sound", str(trunc), "--all", "-o", str(work / "out")])


def _t2_e2e03_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E03_05"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    adpcm = ctx.fixtures["ue5_soundwaves"]["adpcm"]
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_export_sound",
                    "arguments": {"package": str(adpcm), "wav": True, "output": "adpcm.wav"},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    wav = mcp_dir / "adpcm.wav"
    ok, msg = validate_audio_file(wav)
    return case.make_result("PASS" if ok else "FAIL", f"MCP ADPCM wav: {msg}")


# ---------------------------------------------------------------------------
# E2E-04 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e04_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E04_01"]
    out = ctx.case_dir(case.case_id) / "acl_bad"
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    return _neg_cli(case, ctx, ["convert", str(skel_mesh), "--anim", str(ctx.fixtures["negative"]["acl_overflow"]), "--to", "gltf", "-o", str(out)])


def _t2_e2e04_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E04_02"]
    anim_path, _db_path = ctx.fixtures["acl_database"]
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    work = ctx.case_dir(case.case_id)
    solo = work / "solo_dir" / anim_path.name
    solo.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(anim_path, solo)
    return _neg_cli(case, ctx, ["convert", str(skel_mesh), "--anim", str(solo), "--to", "gltf", "-o", str(work / "out")])


def _t2_e2e04_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E04_03"]
    out = ctx.case_dir(case.case_id) / "bad_asset"
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    return _neg_cli(case, ctx, ["convert", str(skel_mesh), "--asset", "DoesNotExist", "--anim", str(ctx.fixtures["acl_stripped"]), "--to", "gltf", "-o", str(out)])


def _t2_e2e04_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E04_04"]
    work = ctx.case_dir(case.case_id)
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    trunc = work / "trunc_acl.uasset"
    raw = ctx.fixtures["acl_stripped"].read_bytes()
    trunc.write_bytes(raw[:-40])
    return _neg_cli(case, ctx, ["convert", str(skel_mesh), "--anim", str(trunc), "--to", "gltf", "-o", str(work / "out")])


def _t2_e2e04_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E04_05"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_convert",
                    "arguments": {
                        "source": str(skel_mesh),
                        "anim": [str(ctx.fixtures["acl_stripped"])],
                        "to": "gltf",
                        "output": "acl_out",
                    },
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    gltfs = sorted((mcp_dir / "acl_out").rglob("*.gltf"))
    if not gltfs:
        return case.make_result("FAIL", "MCP ACL produced 0 .gltf files")
    info = validate_gltf(gltfs[0], require_animations=True)
    return case.make_result(
        "PASS" if info["valid"] else "FAIL",
        f"MCP ACL gltf: {info}",
        [str(gltfs[0])],
    )


# ---------------------------------------------------------------------------
# E2E-05 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e05_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E05_01"]
    out = ctx.case_dir(case.case_id) / "empty.gltf"
    return _neg_cli(case, ctx, ["export-mesh", str(ctx.fixtures["negative"]["empty_uasset"]), "-o", str(out)])


def _t2_e2e05_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E05_02"]
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    out = ctx.case_dir(case.case_id) / "bad_ue.gltf"
    return _neg_cli(case, ctx, ["--ue", "invalid_ver", "export-mesh", str(sphere), "-o", str(out)])


def _t2_e2e05_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E05_03"]
    work = ctx.case_dir(case.case_id)
    trunc = work / "trunc_nanite.uasset"
    raw = ctx.fixtures["nanite_only"].read_bytes()
    trunc.write_bytes(raw[:-64])
    return _neg_cli(case, ctx, ["export-mesh", str(trunc), "-o", str(work / "out.gltf")])


def _t2_e2e05_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E05_04"]
    out = ctx.case_dir(case.case_id) / "nanite.png"
    r = run_cli(ctx.cli, ["render", str(ctx.fixtures["nanite_only"]), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"Nanite render: {msg}", [str(out)])


def _t2_e2e05_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E05_05"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_convert",
                    "arguments": {"source": str(ctx.fixtures["nanite_only"]), "to": "gltf", "output": "nanite_out"},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    gltfs = sorted((mcp_dir / "nanite_out").rglob("*.gltf"))
    if not gltfs:
        return case.make_result("FAIL", "MCP Nanite produced 0 .gltf files")
    info = validate_gltf(gltfs[0])
    return case.make_result("PASS" if info["valid"] else "FAIL", f"MCP Nanite gltf: {info}", [str(gltfs[0])])


# ---------------------------------------------------------------------------
# E2E-06 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e06_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E06_01"]
    skel = _need_asset(ctx, case, "ue5_female_common_skel")
    if isinstance(skel, CaseResult):
        return skel
    out = ctx.case_dir(case.case_id) / "skel_only"
    return _neg_cli(case, ctx, ["convert", str(skel), "--to", "gltf", "-o", str(out)])


def _t2_e2e06_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E06_02"]
    cv = _need_asset(ctx, case, "ue4_codevein")
    if isinstance(cv, CaseResult):
        return cv
    out = ctx.case_dir(case.case_id) / "wrong_ue"
    r = run_cli(ctx.cli, ["--ue", "4.27", "convert", str(cv), "--to", "gltf", "-o", str(out)])
    if r.returncode == 0:
        gltf = next(out.rglob("*.gltf"), None)
        if gltf and validate_gltf(gltf)["valid"]:
            return case.make_result("PASS", "handled explicit --ue 4.27 cleanly")
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", f"wrong --ue on CodeVein: {msg}")


def _t2_e2e06_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E06_03"]
    fc = _need_asset(ctx, case, "ue5_female_common")
    if isinstance(fc, CaseResult):
        return fc
    work = ctx.case_dir(case.case_id)
    solo = work / "solo" / fc.name
    solo.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(fc, solo)
    r = run_cli(ctx.cli, ["convert", str(solo), "--to", "gltf", "-o", str(work / "out")])
    if r.returncode == 0:
        gltf = next((work / "out").rglob("*.gltf"), None)
        if gltf and validate_gltf(gltf)["valid"]:
            return case.make_result("PASS", "female_common exported cleanly without external Skeleton")
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", f"solo female_common: {msg}")


def _t2_e2e06_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E06_04"]
    fc = _need_asset(ctx, case, "ue5_female_common")
    if isinstance(fc, CaseResult):
        return fc
    out = ctx.case_dir(case.case_id) / "female_common.stl"
    r = run_cli(ctx.cli, ["print", str(fc), "--base", "none", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_stl(out)
    return case.make_result("PASS" if ok else "FAIL", f"female_common STL: {msg}", [str(out)])


def _t2_e2e06_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E06_05"]
    fc = _need_asset(ctx, case, "ue5_female_common")
    if isinstance(fc, CaseResult):
        return fc
    work = ctx.case_dir(case.case_id)
    out = work / "fc_gltf"
    r = run_cli(ctx.cli, ["convert", str(fc), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = next(out.rglob("*.gltf"), None)
    if not gltf:
        return case.make_result("FAIL", "missing female_common gltf")
    res = run_blender_batch([{"id": case.case_id, "path": str(gltf), "expect_skin": True}], work / "blender", 1)[case.case_id]
    return case.make_result("PASS" if res.get("ok") else "FAIL", f"blender={res}")


# ---------------------------------------------------------------------------
# E2E-07 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e07_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E07_01"]
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    out = ctx.case_dir(case.case_id) / "no_usmap.gltf"
    return _neg_cli(case, ctx, ["--ue", "5.1", "export-mesh", str(sphere), "-o", str(out)], ("usmap",))


def _t2_e2e07_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E07_02"]
    tex = _need_asset(ctx, case, "ue5_clay_tex")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(tex, CaseResult):
        return tex
    if isinstance(usmap, CaseResult):
        return usmap
    out = ctx.case_dir(case.case_id) / "not_mesh.gltf"
    return _neg_cli(case, ctx, ["--ue", "5.1", "--usmap", str(usmap), "export-mesh", str(tex), "-o", str(out)])


def _t2_e2e07_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E07_03"]
    pak = _need_asset(ctx, case, "ue4_pak_v5")
    if isinstance(pak, CaseResult):
        return pak
    out = ctx.case_dir(case.case_id) / "pak.gltf"
    return _neg_cli(case, ctx, ["export-mesh", str(pak), "-o", str(out)])


def _t2_e2e07_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E07_04"]
    sphere = _need_asset(ctx, case, "nas_ue4_editor_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    out = ctx.case_dir(case.case_id) / "sphere.fbx"
    r = run_cli(ctx.cli, ["export-mesh", str(sphere), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_fbx(out)
    return case.make_result("PASS" if ok else "FAIL", f"FRawMesh FBX: {msg}", [str(out)])


def _t2_e2e07_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E07_05"]
    sphere = _need_asset(ctx, case, "nas_ue4_editor_sphere")
    if isinstance(sphere, CaseResult):
        return sphere
    work = ctx.case_dir(case.case_id)
    out = work / "sphere.gltf"
    r = run_cli(ctx.cli, ["export-mesh", str(sphere), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    res = run_blender_batch([{"id": case.case_id, "path": str(out)}], work / "blender", 1)[case.case_id]
    return case.make_result("PASS" if res.get("ok") else "FAIL", f"blender={res}")


# ---------------------------------------------------------------------------
# E2E-08 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e08_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E08_01"]
    krall = _need_asset(ctx, case, "ue3_krall")
    if isinstance(krall, CaseResult):
        return krall
    out = ctx.case_dir(case.case_id) / "krall.png"
    return _neg_cli(case, ctx, ["export-texture", str(krall), "-o", str(out)], ("export name", "index"))


def _t2_e2e08_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E08_02"]
    krall = _need_asset(ctx, case, "ue3_krall")
    if isinstance(krall, CaseResult):
        return krall
    out = ctx.case_dir(case.case_id) / "missing.png"
    return _neg_cli(case, ctx, ["export-texture", str(krall), "NoSuchTex999", "-o", str(out)])


def _t2_e2e08_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E08_03"]
    udk_dir = _need_asset(ctx, case, "nas_udk_tfc_dir")
    if isinstance(udk_dir, CaseResult):
        return udk_dir
    pkgs = sorted((udk_dir / "CookedPC/Maps").rglob("*.udk"))
    if not pkgs:
        return case.make_result("SKIP", "no .udk maps found")
    work = ctx.case_dir(case.case_id)
    isolated = work / "isolated" / pkgs[0].name
    isolated.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(pkgs[0], isolated)
    r = run_cli(ctx.cli, ["export-texture", str(isolated), "--all", "-o", str(work / "out")])
    if r.returncode == 0:
        pngs = sorted((work / "out").rglob("*.png"))
        if not pngs:
            return case.make_result("FAIL", "isolated .tfc package exited 0 with 0 PNGs")
        for png in pngs[:5]:
            ok_img, msg_img = validate_image_file(png)
            if not ok_img:
                return case.make_result("FAIL", f"invalid fallback PNG {png.name}: {msg_img}")
        return case.make_result("PASS", f"exported {len(pngs)} inline fallback PNG(s) without .tfc")
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", f"isolated .tfc package: {msg}")


def _t2_e2e08_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E08_04"]
    upk = ctx.assets.get("ue3_krall")
    envy = upk.parent / "ue3/EnvyEditorResources.upk" if upk else None
    if not envy or not envy.exists():
        return case.make_result("SKIP", "EnvyEditorResources.upk missing")
    out = ctx.case_dir(case.case_id) / "envy_mip1"
    r = run_cli(ctx.cli, ["export-texture", str(envy), "--all", "--mip", "1", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    pngs = sorted(out.rglob("*.png"))
    if not pngs:
        return case.make_result("FAIL", "mip=1 exported 0 PNGs")
    for png in pngs[:5]:
        ok_img, msg_img = validate_image_file(png)
        if not ok_img:
            return case.make_result("FAIL", f"mip=1 invalid PNG {png.name}: {msg_img}")
    return case.make_result("PASS", f"mip=1 exported & validated {len(pngs)} PNG(s)")


def _t2_e2e08_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E08_05"]
    udk_dir = _need_asset(ctx, case, "nas_udk_tfc_dir")
    if isinstance(udk_dir, CaseResult):
        return udk_dir
    pkgs = sorted((udk_dir / "CookedPC/Maps").rglob("*.udk"))
    if not pkgs:
        return case.make_result("SKIP", "no .udk maps")
    out = ctx.case_dir(case.case_id) / "udk_tfc.png"
    r = run_cli(ctx.cli, ["render", str(pkgs[0]), "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_image_file(out)
    return case.make_result("PASS" if ok else "FAIL", f"UDK .tfc render: {msg}", [str(out)])


# ---------------------------------------------------------------------------
# E2E-09 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e09_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E09_01"]
    return _neg_cli(case, ctx, ["support", "unknown_game_xyz"])


def _t2_e2e09_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E09_02"]
    sm = _need_asset(ctx, case, "ue3_simple_meshes")
    if isinstance(sm, CaseResult):
        return sm
    r = run_cli(ctx.cli, ["--json", "info", str(sm)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    return case.make_result("PASS" if data.get("generation") == "UE3" else "FAIL", f"info={data.get('generation')}")


def _t2_e2e09_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E09_03"]
    sm = _need_asset(ctx, case, "ue3_simple_meshes")
    if isinstance(sm, CaseResult):
        return sm
    out = ctx.case_dir(case.case_id) / "bad_asset"
    return _neg_cli(case, ctx, ["convert", str(sm), "--asset", "NonExistentMesh999", "--to", "gltf", "-o", str(out)])


def _t2_e2e09_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E09_04"]
    upk = _need_asset(ctx, case, "nas_udk_v868_skel")
    if isinstance(upk, CaseResult):
        return upk
    out = ctx.case_dir(case.case_id) / "ig_male"
    r = run_cli(ctx.cli, ["convert", str(upk), "--to", "gltf", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    gltf = next(out.rglob("*.gltf"), None)
    info = validate_gltf(gltf) if gltf else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"UDK v868 skel: {info}")


def _t2_e2e09_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E09_05"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {"name": "unrealizer_support", "arguments": {"game": "udk", "format": "json"}},
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    res = resp["result"]
    txt = res.get("content", [{}])[0].get("text", "")
    return case.make_result("PASS" if "udk" in txt.lower() else "FAIL", "MCP unrealizer_support udk verified")


# ---------------------------------------------------------------------------
# E2E-10 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e10_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E10_01"]
    out = ctx.case_dir(case.case_id) / "trunc_pvr.png"
    return _neg_cli(case, ctx, ["export-texture", str(ctx.fixtures["negative"]["truncated_pvrt"]), "-o", str(out)])


def _t2_e2e10_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E10_02"]
    work = ctx.case_dir(case.case_id)
    bad = work / "bad_magic.pvr"
    bad.write_bytes(b"BAD!" + b"\x00" * 32)
    return _neg_cli(case, ctx, ["export-texture", str(bad), "-o", str(work / "bad.png")])


def _t2_e2e10_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E10_03"]
    work = ctx.case_dir(case.case_id)
    zero = work / "zero_dim.pvr"
    zero.write_bytes(b"PVRT" + struct.pack("<IBBHHH", 16, 0, 1, 0, 0, 0) + b"\x00" * 8)
    return _neg_cli(case, ctx, ["export-texture", str(zero), "-o", str(work / "zero.png")])


def _t2_e2e10_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E10_04"]
    work = ctx.case_dir(case.case_id)
    odd = work / "odd_yuv.pvr"
    odd.write_bytes(b"PVRT" + struct.pack("<IBBHHH", 8 + 12, 0x03, 0x09, 0, 3, 2) + b"\x80\xeb" * 6)
    r = run_cli(ctx.cli, ["export-texture", str(odd), "-o", str(work / "odd.png")])
    if r.returncode == 0:
        ok, msg = validate_image_file(work / "odd.png")
        return case.make_result("PASS" if ok else "FAIL", f"odd YUV422: {msg}")
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", f"odd YUV422 rejected cleanly: {msg}")


def _t2_e2e10_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E10_05"]
    dat = _need_asset(ctx, case, "nas_ut99_dc_dat")
    if isinstance(dat, CaseResult):
        return dat
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_scan", "arguments": {"path": str(dat)}}}],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP scan DC .DAT error: {resp}")
    txt = resp["result"].get("content", [{}])[0].get("text", "")
    if not txt.strip():
        return case.make_result("FAIL", "MCP scan DC .DAT returned empty content")
    try:
        data = json.loads(txt)
    except json.JSONDecodeError as exc:
        return case.make_result("FAIL", f"MCP scan DC .DAT returned invalid JSON: {exc}")
    if not data:
        return case.make_result("FAIL", "MCP scan DC .DAT returned empty JSON")
    return case.make_result("PASS", "MCP scan DC .DAT verified")


# ---------------------------------------------------------------------------
# E2E-11 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e11_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E11_01"]
    work = ctx.case_dir(case.case_id)
    empty_lin = work / "empty.lin"
    empty_lin.write_bytes(b"")
    return _neg_cli(case, ctx, ["convert", str(empty_lin), "--to", "gltf", "-o", str(work / "out")])


def _t2_e2e11_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E11_02"]
    work = ctx.case_dir(case.case_id)
    garbage = work / "garbage.lin"
    garbage.write_bytes(b"\xDE\xAD\xBE\xEF" * 16)
    return _neg_cli(case, ctx, ["export-texture", str(garbage), "--all", "-o", str(work / "out")])


def _t2_e2e11_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E11_03"]
    work = ctx.case_dir(case.case_id)
    return _neg_cli(case, ctx, ["convert", str(work / "nonexistent.lin"), "--to", "gltf", "-o", str(work / "out")])


def _t2_e2e11_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E11_04"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_agony")
    if isinstance(lin, CaseResult):
        return lin
    work = ctx.case_dir(case.case_id)
    solo = work / "solo" / lin.name
    solo.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(lin, solo)
    r = run_cli(ctx.cli, ["convert", str(solo), "--to", "gltf", "-o", str(work / "out")])
    if r.returncode == 0:
        gltf = next((work / "out").rglob("*.gltf"), None)
        if gltf and validate_gltf(gltf)["valid"]:
            return case.make_result("PASS", "solo PS2 .lin converted cleanly without common.lin")
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", f"solo PS2 .lin: {msg}")


def _t2_e2e11_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E11_05"]
    lin = _need_asset(ctx, case, "nas_ut99_ps2_agony")
    if isinstance(lin, CaseResult):
        return lin
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_convert", "arguments": {"source": str(lin), "to": "gltf", "output": "ps2"}}}],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP PS2 convert error: {resp}")
    gltfs = sorted((mcp_dir / "ps2").rglob("*.gltf"))
    if not gltfs:
        return case.make_result("FAIL", "MCP PS2 convert produced 0 .gltf files")
    info = validate_gltf(gltfs[0])
    return case.make_result("PASS" if info["valid"] else "FAIL", f"MCP PS2 convert: {info}", [str(gltfs[0])])


# ---------------------------------------------------------------------------
# E2E-12 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e12_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E12_01"]
    utx = _need_asset(ctx, case, "uc1_adrift_utx")
    if isinstance(utx, CaseResult):
        return utx
    out = ctx.case_dir(case.case_id) / "missing.png"
    return _neg_cli(case, ctx, ["export-texture", str(utx), "NoSuchUc1Tex", "-o", str(out)])


def _t2_e2e12_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E12_02"]
    work = ctx.case_dir(case.case_id)
    bad = work / "uc1_bad.lin"
    bad.write_bytes(b"\x01\x00\x00\x00" * 8)
    return _neg_cli(case, ctx, ["convert", str(bad), "--to", "gltf", "-o", str(work / "out")])


def _t2_e2e12_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E12_03"]
    lin = _need_asset(ctx, case, "nas_uc1_xboxgame")
    if isinstance(lin, CaseResult):
        return lin
    r = run_cli(ctx.cli, ["--json", "scan", str(lin)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    data = json.loads(r.stdout)
    fk = data.get("file_kind")
    kind_val = fk.get("kind") if isinstance(fk, dict) else fk
    if kind_val != "linear_load" or data.get("engine") != "UE2":
        return case.make_result("FAIL", f"unexpected UC1 common.lin scan: kind={fk}, engine={data.get('engine')}")
    return case.make_result("PASS", f"UC1 common.lin scan kind={kind_val} engine={data.get('engine')}")


def _t2_e2e12_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E12_04"]
    lin = _need_asset(ctx, case, "nas_uc1_adrift")
    if isinstance(lin, CaseResult):
        return lin
    work = ctx.case_dir(case.case_id)
    solo = work / "solo" / lin.name
    solo.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(lin, solo)
    r = run_cli(ctx.cli, ["convert", str(solo), "--to", "gltf", "-o", str(work / "out")])
    if r.returncode == 0:
        gltf = next((work / "out").rglob("*.gltf"), None)
        if not gltf:
            return case.make_result("FAIL", "solo UC1 .lin exited 0 without .gltf")
        info = validate_gltf(gltf)
        return case.make_result("PASS" if info["valid"] else "FAIL", f"solo UC1 .lin glTF: {info}", [str(gltf)])
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", msg)


def _t2_e2e12_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E12_05"]
    lin = _need_asset(ctx, case, "nas_uc1_adrift")
    if isinstance(lin, CaseResult):
        return lin
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_convert", "arguments": {"source": str(lin), "to": "gltf", "output": "uc1"}}}],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP UC1 convert error: {resp}")
    gltfs = sorted((mcp_dir / "uc1").rglob("*.gltf"))
    if not gltfs:
        return case.make_result("FAIL", "MCP UC1 convert produced 0 .gltf files")
    info = validate_gltf(gltfs[0])
    return case.make_result("PASS" if info["valid"] else "FAIL", f"MCP UC1 convert: {info}", [str(gltfs[0])])


# ---------------------------------------------------------------------------
# E2E-13 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e13_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E13_01"]
    work = ctx.case_dir(case.case_id)
    bad = work / "trunc.xwb"
    bad.write_bytes(b"WBND\x03\x00\x00\x00\x00\x00\x00\x00")
    return _neg_cli(case, ctx, ["export-sound", str(bad), "--all", "-o", str(work / "out")])


def _t2_e2e13_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E13_02"]
    work = ctx.case_dir(case.case_id)
    bad = work / "overflow.xwb"
    bad.write_bytes(b"WBND" + struct.pack("<IIIIIIII", 3, 1, 0xFFFFFFFF, 0xFFFFFFFF, 0, 0, 0, 0))
    return _neg_cli(case, ctx, ["export-sound", str(bad), "--all", "-o", str(work / "out")])


def _t2_e2e13_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E13_03"]
    usx = _need_asset(ctx, case, "ue2_general_static")
    if isinstance(usx, CaseResult):
        return usx
    return _neg_cli(case, ctx, ["export-sound", str(usx), "-o", str(ctx.case_dir(case.case_id) / "no_snd.wav")])


def _t2_e2e13_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E13_04"]
    xsb = _need_asset(ctx, case, "nas_uc1_xsb")
    if isinstance(xsb, CaseResult):
        return xsb
    r = run_cli(ctx.cli, ["--json", "scan", str(xsb)])
    if r.returncode == 0:
        try:
            data = json.loads(r.stdout)
        except json.JSONDecodeError as exc:
            return case.make_result("FAIL", f"scan on Everything.xsb returned invalid JSON: {exc}")
        if not isinstance(data, dict) or not data:
            return case.make_result("FAIL", f"scan on Everything.xsb returned unexpected JSON: {data!r}")
        return case.make_result("PASS", f"scan on Everything.xsb succeeded cleanly ({data.get('file_kind')})")
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", msg)


def _t2_e2e13_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E13_05"]
    xwb = _need_asset(ctx, case, "nas_uc1_xwb")
    if isinstance(xwb, CaseResult):
        return xwb
    return _neg_cli(case, ctx, ["export-sound", str(xwb), "NonExistentCue999", "-o", str(ctx.case_dir(case.case_id) / "cue.wav")])


# ---------------------------------------------------------------------------
# E2E-14 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e14_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E14_01"]
    return _neg_cli(case, ctx, ["export-mesh", str(ctx.fixtures["negative"]["overflow_xpr1"]), "-o", str(ctx.case_dir(case.case_id) / "bad.gltf")])


def _t2_e2e14_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E14_02"]
    return _neg_cli(case, ctx, ["convert", str(ctx.fixtures["negative"]["corrupt_ukx"]), "--to", "gltf", "-o", str(ctx.case_dir(case.case_id) / "out")])


def _t2_e2e14_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E14_03"]
    usx = _need_asset(ctx, case, "nas_uc2_xbox_usx")
    if isinstance(usx, CaseResult):
        return usx
    work = ctx.case_dir(case.case_id)
    solo = work / "solo" / usx.name
    solo.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(usx, solo)
    r = run_cli(ctx.cli, ["export-mesh", str(solo), "-o", str(work / "solo.gltf")])
    if r.returncode == 0:
        solo_gltf = work / "solo.gltf"
        if not solo_gltf.exists():
            return case.make_result("FAIL", "solo UC2 StaticMesh exited 0 without solo.gltf")
        info = validate_gltf(solo_gltf)
        return case.make_result("PASS" if info["valid"] else "FAIL", f"solo UC2 StaticMesh: {info}", [str(solo_gltf)])
    ok, msg = check_clean_error(r.returncode, r.stderr)
    return case.make_result("PASS" if ok else "FAIL", msg)


def _t2_e2e14_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E14_04"]
    kw = _need_asset(ctx, case, "nas_uc2_k_weapons")
    if isinstance(kw, CaseResult):
        return kw
    return _neg_cli(case, ctx, ["weapon-info", str(kw), "--view", "invalid-view"])


def _t2_e2e14_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E14_05"]
    kw = _need_asset(ctx, case, "nas_uc2_k_weapons")
    if isinstance(kw, CaseResult):
        return kw
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_weapon_info", "arguments": {"package": str(kw), "asset": "HandsLauren"}}}],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP weapon_info error: {resp}")
    txt = resp["result"].get("content", [{}])[0].get("text", "")
    if not txt.strip():
        return case.make_result("FAIL", "MCP weapon_info returned empty content")
    try:
        data = json.loads(txt)
    except json.JSONDecodeError as exc:
        return case.make_result("FAIL", f"MCP weapon_info returned invalid JSON: {exc}")
    if not data:
        return case.make_result("FAIL", "MCP weapon_info returned empty JSON")
    return case.make_result("PASS", "MCP weapon_info verified")


# ---------------------------------------------------------------------------
# E2E-15 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e15_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E15_01"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    return _neg_cli(case, ctx, ["convert", str(hf), "--to", "invalidfmt", "-o", str(ctx.case_dir(case.case_id) / "out")])


def _t2_e2e15_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E15_02"]
    utx = _need_asset(ctx, case, "ue1_alfafx")
    if isinstance(utx, CaseResult):
        return utx
    return _neg_cli(case, ctx, ["export-mesh", str(utx), "-o", str(ctx.case_dir(case.case_id) / "no_mesh.gltf")])


def _t2_e2e15_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E15_03"]
    work = ctx.case_dir(case.case_id)
    bad3d = work / "trunc_d.3d"
    bad3d.write_bytes(b"\x01\x00\x00\x00")
    return _neg_cli(case, ctx, ["export-mesh3d", str(bad3d), "-o", str(work / "bad3d.gltf")])


def _t2_e2e15_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E15_04"]
    usx = _need_asset(ctx, case, "ue2_effect_meshes")
    if isinstance(usx, CaseResult):
        return usx
    out = ctx.case_dir(case.case_id) / "eff_fbx"
    r = run_cli(ctx.cli, ["convert", str(usx), "--to", "fbx", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    fbx = next(out.rglob("*.fbx"), None)
    ok, msg = validate_fbx(fbx) if fbx else (False, "missing .fbx")
    return case.make_result("PASS" if ok else "FAIL", f"UE2 StaticMesh convert --to fbx: {msg}")


def _t2_e2e15_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E15_05"]
    md = _need_asset(ctx, case, "ue1_marine_d")
    if isinstance(md, CaseResult):
        return md
    out = ctx.case_dir(case.case_id) / "marine_fbx"
    r = run_cli(ctx.cli, ["convert", str(md), "--to", "fbx", "-o", str(out)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    fbx = next(out.rglob("*.fbx"), None)
    ok, msg = validate_fbx(fbx) if fbx else (False, "missing .fbx")
    return case.make_result("PASS" if ok else "FAIL", f"Marine .3d FBX: {msg}", [str(fbx)] if fbx else [])


# ---------------------------------------------------------------------------
# E2E-16 boundaries
# ---------------------------------------------------------------------------


def _t2_e2e16_01(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E16_01"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    return _neg_cli(case, ctx, ["print", str(hf), "--scale", "0", "-o", str(ctx.case_dir(case.case_id) / "bad.3mf")])


def _t2_e2e16_02(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E16_02"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_convert",
                    "arguments": {"source": str(hf), "to": "gltf", "output": "../../escape_dir"},
                },
            }
        ],
        mcp_dir,
    )
    res = resps[0].get("result", {})
    if not res.get("isError"):
        return case.make_result("FAIL", f"expected MCP sandbox rejection for ../ escape: {res}")
    return case.make_result("PASS", "MCP sandbox rejected path traversal cleanly")


def _t2_e2e16_03(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E16_03"]
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(ctx.cli, [{"id": 1, "method": "no/such/method"}], mcp_dir)
    err = resps[0].get("error", {})
    if err.get("code") != -32601:
        return case.make_result("FAIL", f"expected JSON-RPC -32601, got {resps[0]}")
    return case.make_result("PASS", "MCP unknown method returned JSON-RPC -32601")


def _t2_e2e16_04(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E16_04"]
    hf = _need_asset(ctx, case, "ue2_human_female")
    if isinstance(hf, CaseResult):
        return hf
    return _neg_cli(case, ctx, ["render", str(hf), "--asset", "NoSuchMesh999", "-o", str(ctx.case_dir(case.case_id) / "bad.png")])


def _t2_e2e16_05(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T2_E2E16_05"]
    sphere = _need_asset(ctx, case, "ue5_clay_sphere")
    usmap = _need_asset(ctx, case, "ue5_clay_usmap")
    if isinstance(sphere, CaseResult):
        return sphere
    if isinstance(usmap, CaseResult):
        return usmap
    mcp_dir = ctx.case_dir(case.case_id) / "mcp"
    resps, _ = run_mcp_session(
        ctx.cli,
        [
            {
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "unrealizer_export_mesh",
                    "arguments": {"package": str(sphere), "ue": "5.1", "usmap": str(usmap), "output": "sphere.gltf"},
                },
            }
        ],
        mcp_dir,
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP error: {resp}")
    gltf = mcp_dir / "sphere.gltf"
    info = validate_gltf(gltf) if gltf.exists() else {"valid": False}
    return case.make_result("PASS" if info["valid"] else "FAIL", f"MCP export_mesh: {info}")


TIER2_CASES: list[E2ECase] = [
    # E2E-01 (5)
    E2ECase("T2_E2E01_01", 2, "E2E-01", "Wrong AES key on encrypted-index pak fails cleanly", "cli", "baseline", _t2_e2e01_01),
    E2ECase("T2_E2E01_02", 2, "E2E-01", "Truncated .utoc fails cleanly without panic", "cli", "baseline", _t2_e2e01_02),
    E2ECase("T2_E2E01_03", 2, "E2E-01", "AES-CTR .utoc without --aes-key asks for key", "cli", "r1", _t2_e2e01_03),
    E2ECase("T2_E2E01_04", 2, "E2E-01", "Malformed short --aes-key rejected cleanly", "cli", "r1", _t2_e2e01_04),
    E2ECase("T2_E2E01_05", 2, "E2E-01", "AES-CTR .utoc missing companion .ucas fails cleanly", "cli", "r1", _t2_e2e01_05),
    # E2E-02 (5)
    E2ECase("T2_E2E02_01", 2, "E2E-02", "Unversioned UE5 Texture2D without --usmap fails cleanly", "cli", "baseline", _t2_e2e02_01),
    E2ECase("T2_E2E02_02", 2, "E2E-02", "Out-of-range --mip 99 fails cleanly", "cli", "baseline", _t2_e2e02_02),
    E2ECase("T2_E2E02_03", 2, "E2E-02", "Negative/overflow FByteBulkData fails cleanly", "cli", "baseline", _t2_e2e02_03),
    E2ECase("T2_E2E02_04", 2, "E2E-02", "Zero-byte .uasset fails cleanly", "cli", "baseline", _t2_e2e02_04),
    E2ECase("T2_E2E02_05", 2, "E2E-02", "MCP unrealizer_export_texture on TextureCube", "mcp", "r1", _t2_e2e02_05),
    # E2E-03 (5)
    E2ECase("T2_E2E03_01", 2, "E2E-03", "export-sound on StaticMesh-only package fails cleanly", "cli", "baseline", _t2_e2e03_01),
    E2ECase("T2_E2E03_02", 2, "E2E-03", "export-sound with nonexistent object name fails cleanly", "cli", "baseline", _t2_e2e03_02),
    E2ECase("T2_E2E03_03", 2, "E2E-03", "export-sound on zero-byte package fails cleanly", "cli", "baseline", _t2_e2e03_03),
    E2ECase("T2_E2E03_04", 2, "E2E-03", "Truncated UE5 USoundWave stream fails cleanly", "cli", "r1", _t2_e2e03_04),
    E2ECase("T2_E2E03_05", 2, "E2E-03", "MCP unrealizer_export_sound ADPCM wav=True", "mcp", "r1", _t2_e2e03_05),
    # E2E-04 (5)
    E2ECase("T2_E2E04_01", 2, "E2E-04", "Overflowing ACL header (0xFFFFFFFF tracks) fails cleanly", "cli", "baseline", _t2_e2e04_01),
    E2ECase("T2_E2E04_02", 2, "E2E-04", "ACL database-split anim missing database package fails cleanly", "cli", "baseline", _t2_e2e04_02),
    E2ECase("T2_E2E04_03", 2, "E2E-04", "ACL convert with nonexistent --asset fails cleanly", "cli", "baseline", _t2_e2e04_03),
    E2ECase("T2_E2E04_04", 2, "E2E-04", "Truncated ACL compressed payload fails cleanly", "cli", "r1", _t2_e2e04_04),
    E2ECase("T2_E2E04_05", 2, "E2E-04", "MCP unrealizer_convert on stripped-keyframe ACL", "mcp", "r1", _t2_e2e04_05),
    # E2E-05 (5)
    E2ECase("T2_E2E05_01", 2, "E2E-05", "export-mesh on zero-byte .uasset fails cleanly", "cli", "baseline", _t2_e2e05_01),
    E2ECase("T2_E2E05_02", 2, "E2E-05", "export-mesh with invalid --ue version fails cleanly", "cli", "baseline", _t2_e2e05_02),
    E2ECase("T2_E2E05_03", 2, "E2E-05", "Truncated Nanite RootData fails cleanly", "cli", "r1", _t2_e2e05_03),
    E2ECase("T2_E2E05_04", 2, "E2E-05", "Headless GPU render on Nanite-only StaticMesh", "render", "r1", _t2_e2e05_04, requires_gpu_render=True),
    E2ECase("T2_E2E05_05", 2, "E2E-05", "MCP unrealizer_convert on Nanite-only StaticMesh", "mcp", "r1", _t2_e2e05_05),
    # E2E-06 (5)
    E2ECase("T2_E2E06_01", 2, "E2E-06", "Skeleton-only .uasset convert fails cleanly", "cli", "baseline", _t2_e2e06_01),
    E2ECase("T2_E2E06_02", 2, "E2E-06", "Mismatched --ue 4.27 on UE4.18 CodeVein handled cleanly", "cli", "baseline", _t2_e2e06_02),
    E2ECase("T2_E2E06_03", 2, "E2E-06", "female_common isolated without companion Skeleton", "cli", "r1", _t2_e2e06_03),
    E2ECase("T2_E2E06_04", 2, "E2E-06", "3D Print STL on uncooked UE5.7 female_common", "print", "r1", _t2_e2e06_04),
    E2ECase("T2_E2E06_05", 2, "E2E-06", "Blender import of uncooked UE5.7 female_common", "blender", "r1", _t2_e2e06_05, requires_blender=True),
    # E2E-07 (5)
    E2ECase("T2_E2E07_01", 2, "E2E-07", "Unversioned StaticMesh export-mesh without --usmap", "cli", "baseline", _t2_e2e07_01),
    E2ECase("T2_E2E07_02", 2, "E2E-07", "export-mesh on Texture2D asset fails cleanly", "cli", "baseline", _t2_e2e07_02),
    E2ECase("T2_E2E07_03", 2, "E2E-07", "export-mesh on raw .pak container fails cleanly", "cli", "baseline", _t2_e2e07_03),
    E2ECase("T2_E2E07_04", 2, "E2E-07", "Uncooked FRawMesh export-mesh FBX", "cli", "r1", _t2_e2e07_04, requires_nas=True),
    E2ECase("T2_E2E07_05", 2, "E2E-07", "Blender import of uncooked FRawMesh StaticMesh", "blender", "r1", _t2_e2e07_05, requires_nas=True, requires_blender=True),
    # E2E-08 (5)
    E2ECase("T2_E2E08_01", 2, "E2E-08", "UE3 export-texture without object or --all fails cleanly", "cli", "baseline", _t2_e2e08_01),
    E2ECase("T2_E2E08_02", 2, "E2E-08", "UE3 export-texture with nonexistent object fails cleanly", "cli", "baseline", _t2_e2e08_02),
    E2ECase("T2_E2E08_03", 2, "E2E-08", "Isolated UDK package without Textures.tfc ancestor", "cli", "r2", _t2_e2e08_03, requires_nas=True),
    E2ECase("T2_E2E08_04", 2, "E2E-08", "UE3 export-texture --mip 1 downsampled mip", "cli", "baseline", _t2_e2e08_04),
    E2ECase("T2_E2E08_05", 2, "E2E-08", "Headless render on UDK .tfc-textured map/package", "render", "r2", _t2_e2e08_05, requires_nas=True, requires_gpu_render=True),
    # E2E-09 (5)
    E2ECase("T2_E2E09_01", 2, "E2E-09", "support unknown_game_xyz fails cleanly", "cli", "baseline", _t2_e2e09_01),
    E2ECase("T2_E2E09_02", 2, "E2E-09", "UE3 UN_SimpleMeshes.upk info --json", "cli", "baseline", _t2_e2e09_02),
    E2ECase("T2_E2E09_03", 2, "E2E-09", "UE3 convert with nonexistent --asset fails cleanly", "cli", "baseline", _t2_e2e09_03),
    E2ECase("T2_E2E09_04", 2, "E2E-09", "UDK v868 CH_IronGuard_Male.upk SkeletalMesh glTF", "cli", "r2", _t2_e2e09_04, requires_nas=True),
    E2ECase("T2_E2E09_05", 2, "E2E-09", "MCP unrealizer_support for UDK", "mcp", "r2", _t2_e2e09_05),
    # E2E-10 (5)
    E2ECase("T2_E2E10_01", 2, "E2E-10", "Truncated PVRT payload fails cleanly", "cli", "baseline", _t2_e2e10_01),
    E2ECase("T2_E2E10_02", 2, "E2E-10", "Invalid .pvr magic header fails cleanly", "cli", "baseline", _t2_e2e10_02),
    E2ECase("T2_E2E10_03", 2, "E2E-10", "Zero-dimension 0x0 PVRT fails cleanly", "cli", "baseline", _t2_e2e10_03),
    E2ECase("T2_E2E10_04", 2, "E2E-10", "Odd-width 3x2 YUV422 PVRT boundary", "cli", "r3", _t2_e2e10_04),
    E2ECase("T2_E2E10_05", 2, "E2E-10", "MCP unrealizer_scan on Dreamcast .DAT", "mcp", "r3", _t2_e2e10_05, requires_nas=True),
    # E2E-11 (5)
    E2ECase("T2_E2E11_01", 2, "E2E-11", "Empty 0-byte .lin fails cleanly", "cli", "baseline", _t2_e2e11_01),
    E2ECase("T2_E2E11_02", 2, "E2E-11", "Garbage .lin texture export fails cleanly", "cli", "baseline", _t2_e2e11_02),
    E2ECase("T2_E2E11_03", 2, "E2E-11", "Nonexistent .lin path fails cleanly", "cli", "baseline", _t2_e2e11_03),
    E2ECase("T2_E2E11_04", 2, "E2E-11", "Isolated PS2 dm-agony.lin without common.lin", "cli", "r3", _t2_e2e11_04, requires_nas=True),
    E2ECase("T2_E2E11_05", 2, "E2E-11", "MCP unrealizer_convert on PS2 dm-agony.lin", "mcp", "r3", _t2_e2e11_05, requires_nas=True),
    # E2E-12 (5)
    E2ECase("T2_E2E12_01", 2, "E2E-12", "UC1 AdriftML.utx nonexistent texture fails cleanly", "cli", "baseline", _t2_e2e12_01),
    E2ECase("T2_E2E12_02", 2, "E2E-12", "Truncated UC1 .lin stream fails cleanly", "cli", "baseline", _t2_e2e12_02),
    E2ECase("T2_E2E12_03", 2, "E2E-12", "UC1 common.lin shared stream scan", "cli", "baseline", _t2_e2e12_03, requires_nas=True),
    E2ECase("T2_E2E12_04", 2, "E2E-12", "Isolated UC1 BR-Adrift.lin without XBoxGame.umd", "cli", "r3", _t2_e2e12_04, requires_nas=True),
    E2ECase("T2_E2E12_05", 2, "E2E-12", "MCP unrealizer_convert on UC1 BR-Adrift.lin", "mcp", "r3", _t2_e2e12_05, requires_nas=True),
    # E2E-13 (5)
    E2ECase("T2_E2E13_01", 2, "E2E-13", "Truncated WBND .xwb fails cleanly", "cli", "baseline", _t2_e2e13_01),
    E2ECase("T2_E2E13_02", 2, "E2E-13", "Overflowing WBND entry count (0xFFFFFFFF) fails cleanly", "cli", "baseline", _t2_e2e13_02),
    E2ECase("T2_E2E13_03", 2, "E2E-13", "export-sound on StaticMesh-only .usx fails cleanly", "cli", "baseline", _t2_e2e13_03),
    E2ECase("T2_E2E13_04", 2, "E2E-13", "Scan UC1 Everything.xsb soundbank cleanly", "cli", "r3", _t2_e2e13_04, requires_nas=True),
    E2ECase("T2_E2E13_05", 2, "E2E-13", "Nonexistent cue name in UC1 .xwb fails cleanly", "cli", "r3", _t2_e2e13_05, requires_nas=True),
    # E2E-14 (5)
    E2ECase("T2_E2E14_01", 2, "E2E-14", "Overflowing XPR1 header (0xFFFFFFFF) fails cleanly", "cli", "baseline", _t2_e2e14_01),
    E2ECase("T2_E2E14_02", 2, "E2E-14", "Corrupt .ukx header fails cleanly", "cli", "baseline", _t2_e2e14_02),
    E2ECase("T2_E2E14_03", 2, "E2E-14", "Isolated UC2 StaticMesh without XboxTextures/*.xpr", "cli", "r3", _t2_e2e14_03, requires_nas=True),
    E2ECase("T2_E2E14_04", 2, "E2E-14", "weapon-info with invalid --view fails cleanly", "cli", "r3", _t2_e2e14_04, requires_nas=True),
    E2ECase("T2_E2E14_05", 2, "E2E-14", "MCP unrealizer_weapon_info on UC2 K_Weapons.ukx", "mcp", "r3", _t2_e2e14_05, requires_nas=True),
    # E2E-15 (5)
    E2ECase("T2_E2E15_01", 2, "E2E-15", "convert --to invalidfmt fails cleanly", "cli", "baseline", _t2_e2e15_01),
    E2ECase("T2_E2E15_02", 2, "E2E-15", "export-mesh on texture-only .utx fails cleanly", "cli", "baseline", _t2_e2e15_02),
    E2ECase("T2_E2E15_03", 2, "E2E-15", "Truncated .3d vertex mesh fails cleanly", "cli", "baseline", _t2_e2e15_03),
    E2ECase("T2_E2E15_04", 2, "E2E-15", "UE2 StaticMesh convert --to fbx parity", "cli", "r4", _t2_e2e15_04),
    E2ECase("T2_E2E15_05", 2, "E2E-15", "UE1 .3d convert --to fbx boundary", "cli", "r4", _t2_e2e15_05),
    # E2E-16 (5)
    E2ECase("T2_E2E16_01", 2, "E2E-16", "print --scale 0 fails cleanly", "print", "baseline", _t2_e2e16_01),
    E2ECase("T2_E2E16_02", 2, "E2E-16", "MCP sandbox blocks ../ path traversal", "mcp", "baseline", _t2_e2e16_02),
    E2ECase("T2_E2E16_03", 2, "E2E-16", "MCP unknown JSON-RPC method returns -32601", "mcp", "baseline", _t2_e2e16_03),
    E2ECase("T2_E2E16_04", 2, "E2E-16", "render with nonexistent --asset fails cleanly", "render", "baseline", _t2_e2e16_04, requires_gpu_render=True),
    E2ECase("T2_E2E16_05", 2, "E2E-16", "MCP unrealizer_export_mesh UE5 Clay Sphere", "mcp", "r4", _t2_e2e16_05),
]

_CASE_BY_ID: dict[str, E2ECase] = {c.case_id: c for c in TIER2_CASES}
