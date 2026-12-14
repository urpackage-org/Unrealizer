#!/usr/bin/env python3
"""Tier 3: Pairwise combinatorial matrix (>=20 cross-generation x asset-kind x surface cases)."""

from __future__ import annotations

from pathlib import Path

from .catalog_cases import CaseResult, E2ECase, RunContext
from .common import (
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


def _need(ctx: RunContext, case: E2ECase, key: str) -> Path | CaseResult:
    p = ctx.asset(key)
    if p is not None:
        return p
    if case.requires_nas and ctx.require_nas:
        return case.make_result("FAIL", f"missing required NAS asset `{key}`")
    return case.make_result("SKIP", f"asset `{key}` missing")


def _first(root: Path, exts: tuple[str, ...]) -> Path | None:
    for p in sorted(root.rglob("*")):
        if p.is_file() and p.suffix.lower() in exts:
            return p
    return None


def _run_pair(
    case_id: str,
    ctx: RunContext,
    asset_key: str,
    mode: str,
    *,
    extra_args: list[str] | None = None,
    expect_skin: bool = False,
    allow_empty_scene: bool = False,
) -> CaseResult:
    case = _CASE_BY_ID[case_id]
    src = _need(ctx, case, asset_key)
    if isinstance(src, CaseResult):
        return src
    work = ctx.case_dir(case_id)
    pre = list(extra_args or [])

    if mode == "gltf":
        out = work / "gltf_out"
        r = run_cli(ctx.cli, [*pre, "convert", str(src), "--to", "gltf", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        g = _first(out, (".gltf",))
        info = validate_gltf(g, allow_empty_scene=allow_empty_scene) if g else {"valid": False}
        if info["valid"] and allow_empty_scene and info["vertices"] == 0 and info["lights"] == 0:
            return case.make_result("FAIL", f"glTF scene completely empty (0 vertices, 0 lights): {info}", [str(g)] if g else [])
        return case.make_result("PASS" if info["valid"] else "FAIL", f"glTF {info}", [str(g)] if g else [])

    if mode == "fbx":
        out = work / "fbx_out"
        r = run_cli(ctx.cli, [*pre, "convert", str(src), "--to", "fbx", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        f = _first(out, (".fbx",))
        ok, msg = validate_fbx(f) if f else (False, "missing .fbx")
        return case.make_result("PASS" if ok else "FAIL", msg, [str(f)] if f else [])

    if mode == "export_mesh_fbx":
        out = work / "mesh.fbx"
        r = run_cli(ctx.cli, [*pre, "export-mesh", str(src), "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_fbx(out)
        return case.make_result("PASS" if ok else "FAIL", msg, [str(out)])

    if mode == "3mf":
        out = work / "out.3mf"
        r = run_cli(ctx.cli, [*pre, "print", str(src), "--base", "none", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_3mf(out)
        return case.make_result("PASS" if ok else "FAIL", msg, [str(out)])

    if mode == "stl":
        out = work / "out.stl"
        r = run_cli(ctx.cli, [*pre, "print", str(src), "--base", "none", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_stl(out)
        return case.make_result("PASS" if ok else "FAIL", msg, [str(out)])

    if mode == "obj":
        out = work / "out.obj"
        r = run_cli(ctx.cli, [*pre, "print", str(src), "--base", "none", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_obj(out)
        return case.make_result("PASS" if ok else "FAIL", msg, [str(out)])

    if mode == "render":
        out = work / "render.png"
        r = run_cli(ctx.cli, [*pre, "render", str(src), "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        ok, msg = validate_image_file(out)
        return case.make_result("PASS" if ok else "FAIL", msg, [str(out)])

    if mode == "texture":
        out = work / "tex_out"
        r = run_cli(ctx.cli, [*pre, "export-texture", str(src), "--all", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        img = _first(out, (".png", ".tga", ".exr"))
        ok, msg = validate_image_file(img) if img else (False, "no textures exported")
        return case.make_result("PASS" if ok else "FAIL", msg, [str(img)] if img else [])

    if mode == "sound":
        out = work / "snd_out"
        r = run_cli(ctx.cli, [*pre, "export-sound", str(src), "--all", "--wav", "-o", str(out)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        aud = _first(out, (".wav", ".ogg", ".it", ".xm", ".s3m"))
        ok, msg = validate_audio_file(aud) if aud else (False, "no audio exported")
        return case.make_result("PASS" if ok else "FAIL", msg, [str(aud)] if aud else [])

    if mode == "blender_gltf":
        gdir = work / "gltf_out"
        r = run_cli(ctx.cli, [*pre, "convert", str(src), "--to", "gltf", "-o", str(gdir)])
        if r.returncode != 0:
            return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
        g = _first(gdir, (".gltf",))
        if not g:
            return case.make_result("FAIL", "missing gltf")
        res = run_blender_batch([{"id": case_id, "path": str(g), "expect_skin": expect_skin}], work / "blender", 1)[case_id]
        return case.make_result("PASS" if res.get("ok") else "FAIL", f"blender={res}", [str(g)])

    if mode == "mcp_convert":
        mcp_dir = work / "mcp"
        args_dict = {"source": str(src), "to": "gltf", "output": "conv"}
        if pre and "--ue" in pre:
            args_dict["ue"] = pre[pre.index("--ue") + 1]
        if pre and "--usmap" in pre:
            args_dict["usmap"] = pre[pre.index("--usmap") + 1]
        resps, _ = run_mcp_session(
            ctx.cli,
            [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_convert", "arguments": args_dict}}],
            mcp_dir,
        )
        resp = resps[0]
        if "result" not in resp or "error" in resp or resp["result"].get("isError"):
            return case.make_result("FAIL", f"MCP error: {resp}")
        g = _first(mcp_dir / "conv", (".gltf",))
        info = validate_gltf(g) if g else {"valid": False}
        return case.make_result("PASS" if info["valid"] else "FAIL", f"MCP glTF: {info}")

    raise ValueError(f"unknown pairwise mode {mode}")


def _p01(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_01", ctx, "ue1_upak", "gltf")


def _p02(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_02", ctx, "ue1_chizra", "3mf")


def _p03(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_03", ctx, "ue1_amboutside", "sound")


def _p04(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_04", ctx, "ue1_male1skins", "texture")


def _p05(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_05", ctx, "ue1_marine_d", "stl")


def _p06(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_06", ctx, "ue2_human_female", "obj")


def _p07(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_07", ctx, "ue2_general_static", "render")


def _p08(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_08", ctx, "u2_pd_hell", "gltf")


def _p09(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_09", ctx, "ue2_server_icons", "texture")


def _p10(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_10", ctx, "ue2_cannons", "fbx")


def _p11(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_11", ctx, "ue3_krall", "blender_gltf", expect_skin=True)


def _p12(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_12", ctx, "ue3_simple_meshes", "3mf")


def _p13(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_13", ctx, "ue3_simple_meshes", "export_mesh_fbx")


def _p14(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_14", ctx, "ue3_krall", "mcp_convert")


def _p15(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_15", ctx, "ue4_codevein", "fbx", extra_args=["--ue", "4.18"])


def _p16(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_16", ctx, "ue4_codevein", "render", extra_args=["--ue", "4.18"])


def _p17(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_17", ctx, "ue4_bloodstained", "gltf", extra_args=["--ue", "4.22"], allow_empty_scene=True)


def _p18(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T3_PAIR_18"]
    usmap = _need(ctx, case, "ue5_clay_usmap")
    if isinstance(usmap, CaseResult):
        return usmap
    return _run_pair("T3_PAIR_18", ctx, "ue5_clay_sphere", "stl", extra_args=["--ue", "5.1", "--usmap", str(usmap)])


def _p19(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T3_PAIR_19"]
    usmap = _need(ctx, case, "ue5_clay_usmap")
    if isinstance(usmap, CaseResult):
        return usmap
    return _run_pair("T3_PAIR_19", ctx, "ue5_clay_sphere", "mcp_convert", extra_args=["--ue", "5.1", "--usmap", str(usmap)])


def _p20(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_20", ctx, "ue5_female_common", "fbx")


def _p21(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_21", ctx, "nas_ut99_ps2_agony", "3mf")


def _p22(ctx: RunContext) -> CaseResult:
    return _run_pair("T3_PAIR_22", ctx, "nas_udk_v868_map", "render")


def _p23(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T3_PAIR_23"]
    # Cross-feature: AES-CTR IoStore unpack -> uncooked TextureSource export -> image validate
    fx = ctx.fixtures["iostore_ctr_indexed"]
    work = ctx.case_dir(case.case_id)
    unpacked = work / "unpacked"
    r1 = run_cli(ctx.cli, ["--aes-key", fx["key_hex"], "unpack", str(fx["utoc"]), "-o", str(unpacked)])
    if r1.returncode != 0:
        return case.make_result("FAIL", f"unpack rc={r1.returncode}: {r1.stderr.strip()}")
    uasset = _first(unpacked, (".uasset",))
    if not uasset:
        return case.make_result("FAIL", "no .uasset extracted from CTR IoStore")
    png = work / "ctr_tex.png"
    r2 = run_cli(ctx.cli, ["export-texture", str(uasset), "-o", str(png)])
    if r2.returncode != 0:
        return case.make_result("FAIL", f"export-texture rc={r2.returncode}: {r2.stderr.strip()}")
    ok, msg = validate_image_file(png)
    return case.make_result("PASS" if ok else "FAIL", f"IoStore AES-CTR -> TextureSource: {msg}", [str(png)])


def _p24(ctx: RunContext) -> CaseResult:
    case = _CASE_BY_ID["T3_PAIR_24"]
    # Cross-feature: Nanite-only UE5 StaticMesh -> export-mesh FBX + Blender import
    work = ctx.case_dir(case.case_id)
    fbx = work / "nanite.fbx"
    r = run_cli(ctx.cli, ["export-mesh", str(ctx.fixtures["nanite_only"]), "-o", str(fbx)])
    if r.returncode != 0:
        return case.make_result("FAIL", f"rc={r.returncode}: {r.stderr.strip()}")
    ok, msg = validate_fbx(fbx)
    if not ok:
        return case.make_result("FAIL", f"Nanite FBX invalid: {msg}")
    res = run_blender_batch([{"id": case.case_id, "path": str(fbx), "kind": "fbx"}], work / "blender", 1)[case.case_id]
    return case.make_result("PASS" if res.get("ok") else "FAIL", f"Nanite FBX->Blender: {res}", [str(fbx)])


TIER3_CASES: list[E2ECase] = [
    E2ECase("T3_PAIR_01", 3, "E2E-15", "UE1 x Skeletal/LodMesh x glTF (UPak.u)", "cli", "baseline", _p01),
    E2ECase("T3_PAIR_02", 3, "E2E-16", "UE1 x Level x 3D Print 3MF (Chizra.unr)", "print", "baseline", _p02),
    E2ECase("T3_PAIR_03", 3, "E2E-13", "UE1 x Sound x WAV (AmbOutside.uax)", "cli", "baseline", _p03),
    E2ECase("T3_PAIR_04", 3, "E2E-02", "UE1 x Texture x PNG (Male1Skins.utx)", "cli", "baseline", _p04),
    E2ECase("T3_PAIR_05", 3, "E2E-16", "UE1 x Vertex3d x 3D Print STL (Marine_d.3d)", "print", "baseline", _p05),
    E2ECase("T3_PAIR_06", 3, "E2E-16", "UE2 x SkeletalMesh x 3D Print OBJ (HumanFemaleA.ukx)", "print", "baseline", _p06),
    E2ECase("T3_PAIR_07", 3, "E2E-16", "UE2 x StaticMesh x GPU Render (GeneralStatic.usx)", "render", "baseline", _p07, requires_gpu_render=True),
    E2ECase("T3_PAIR_08", 3, "E2E-15", "UE2 (Unreal II) x Level x glTF (PD_Hell.un2)", "cli", "baseline", _p08),
    E2ECase("T3_PAIR_09", 3, "E2E-02", "UE2 x Texture x PNG (ServerIcons.utx)", "cli", "baseline", _p09),
    E2ECase("T3_PAIR_10", 3, "E2E-15", "UE2 x SkeletalMesh x FBX (Cannons.ukx)", "cli", "baseline", _p10),
    E2ECase("T3_PAIR_11", 3, "E2E-16", "UE3 x SkeletalMesh x Blender (CH_Krall_Cine.upk)", "blender", "baseline", _p11, requires_blender=True),
    E2ECase("T3_PAIR_12", 3, "E2E-16", "UE3 x StaticMesh x 3D Print 3MF (UN_SimpleMeshes.upk)", "print", "baseline", _p12),
    E2ECase("T3_PAIR_13", 3, "E2E-15", "UE3 x StaticMesh x export-mesh FBX (UN_SimpleMeshes.upk)", "cli", "r4", _p13),
    E2ECase("T3_PAIR_14", 3, "E2E-16", "UE3 x SkeletalMesh x MCP convert (CH_Krall_Cine.upk)", "mcp", "baseline", _p14),
    E2ECase("T3_PAIR_15", 3, "E2E-15", "UE4 x SkeletalMesh x convert FBX (CodeVein)", "cli", "r4", _p15),
    E2ECase("T3_PAIR_16", 3, "E2E-16", "UE4 x SkeletalMesh x GPU Render (CodeVein)", "render", "baseline", _p16, requires_gpu_render=True),
    E2ECase("T3_PAIR_17", 3, "E2E-15", "UE4 x Level x glTF (Bloodstained)", "cli", "baseline", _p17),
    E2ECase("T3_PAIR_18", 3, "E2E-16", "UE5 x StaticMesh x 3D Print STL (Clay Sphere)", "print", "baseline", _p18),
    E2ECase("T3_PAIR_19", 3, "E2E-16", "UE5 x StaticMesh x MCP convert (Clay Sphere)", "mcp", "baseline", _p19),
    E2ECase("T3_PAIR_20", 3, "E2E-15", "UE5 uncooked x SkeletalMesh x FBX (female_common)", "cli", "r4", _p20),
    E2ECase("T3_PAIR_21", 3, "E2E-11", "UE1 PS2 x Level .lin x 3D Print 3MF (dm-agony.lin)", "print", "r3", _p21, requires_nas=True),
    E2ECase("T3_PAIR_22", 3, "E2E-09", "UDK v868 x Level x GPU Render (FoliageMap.udk)", "render", "r2", _p22, requires_nas=True, requires_gpu_render=True),
    E2ECase("T3_PAIR_23", 3, "E2E-01", "Cross-feature: AES-CTR IoStore -> Uncooked TextureSource -> PNG", "cli", "r1", _p23, extra_features=("E2E-02",)),
    E2ECase("T3_PAIR_24", 3, "E2E-05", "Cross-feature: Nanite-only UE5 -> FBX -> Blender", "blender", "r1", _p24, requires_blender=True, extra_features=("E2E-15", "E2E-16")),
]

_CASE_BY_ID: dict[str, E2ECase] = {c.case_id: c for c in TIER3_CASES}
