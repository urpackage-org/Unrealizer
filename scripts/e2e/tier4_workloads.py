#!/usr/bin/env python3
"""Tier 4: Real-world end-to-end user workload scenarios (>=10 scenarios)."""

from __future__ import annotations

import json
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


def _all(root: Path, exts: tuple[str, ...]) -> list[Path]:
    return sorted(p for p in root.rglob("*") if p.is_file() and p.suffix.lower() in exts)


def _s01(ctx: RunContext) -> CaseResult:
    """Scenario 1: 1995 UNREAL.UNR & Unreal Gold legacy pipeline."""
    case = _CASE_BY_ID["T4_SCEN_01"]
    unr95 = _need(ctx, case, "nas_u1_1995_unr")
    chizra = _need(ctx, case, "ue1_chizra")
    if isinstance(unr95, CaseResult):
        return unr95
    if isinstance(chizra, CaseResult):
        return chizra
    work = ctx.case_dir(case.case_id)

    r_info = run_cli(ctx.cli, ["--json", "info", str(unr95)])
    r_conv = run_cli(ctx.cli, ["convert", str(unr95), "--to", "gltf", "-o", str(work / "u95_gltf")])
    r_tex = run_cli(ctx.cli, ["export-texture", str(unr95), "--all", "-o", str(work / "u95_tex")])
    r_prt = run_cli(ctx.cli, ["print", str(chizra), "--longest", "120", "--base", "none", "-o", str(work / "chizra.3mf")])
    for label, r in (("info", r_info), ("convert", r_conv), ("tex", r_tex), ("print", r_prt)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    g = _first(work / "u95_gltf", (".gltf",))
    if not g or not validate_gltf(g)["valid"]:
        return case.make_result("FAIL", "1995 UNREAL.UNR gltf invalid")
    u95_pngs = _all(work / "u95_tex", (".png",))
    if not u95_pngs:
        return case.make_result("FAIL", "1995 UNREAL.UNR exported 0 textures")
    for png in u95_pngs[:5]:
        ok_img, msg_img = validate_image_file(png)
        if not ok_img:
            return case.make_result("FAIL", f"1995 UNREAL.UNR invalid PNG {png.name}: {msg_img}")
    ok3, m3 = validate_3mf(work / "chizra.3mf")
    if not ok3:
        return case.make_result("FAIL", f"Chizra 3mf invalid: {m3}")
    return case.make_result("PASS", "1995 UNREAL.UNR + Unreal Gold pipeline passed")


def _s02(ctx: RunContext) -> CaseResult:
    """Scenario 2: UT99 Dreamcast .DAT + .PVR + PS2 .lin/common.lin pipeline."""
    case = _CASE_BY_ID["T4_SCEN_02"]
    dc_dat = _need(ctx, case, "nas_ut99_dc_dat")
    dc_pvr = _need(ctx, case, "nas_ut99_dc_pvr")
    ps2_lin = _need(ctx, case, "nas_ut99_ps2_agony")
    for x in (dc_dat, dc_pvr, ps2_lin):
        if isinstance(x, CaseResult):
            return x
    work = ctx.case_dir(case.case_id)
    r_dat = run_cli(ctx.cli, ["convert", str(dc_dat), "--to", "gltf", "-o", str(work / "dc_map")])
    r_pvr = run_cli(ctx.cli, ["export-texture", str(dc_pvr), "-o", str(work / "pvr.png")])
    r_ps2 = run_cli(ctx.cli, ["convert", str(ps2_lin), "--to", "gltf", "-o", str(work / "ps2_map")])
    for label, r in (("dc_dat", r_dat), ("dc_pvr", r_pvr), ("ps2_lin", r_ps2)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    g_dc = _first(work / "dc_map", (".gltf",))
    g_ps2 = _first(work / "ps2_map", (".gltf",))
    ok_p, _ = validate_image_file(work / "pvr.png")
    if not (g_dc and validate_gltf(g_dc)["valid"] and g_ps2 and validate_gltf(g_ps2)["valid"] and ok_p):
        return case.make_result("FAIL", "Dreamcast/PS2 console pipeline validation failed")
    return case.make_result("PASS", "Dreamcast .DAT/.PVR + PS2 .lin pipeline passed")


def _s03(ctx: RunContext) -> CaseResult:
    """Scenario 3: UT99 .u + .3d vertex mesh across glTF, 3D Print, Blender, and MCP."""
    case = _CASE_BY_ID["T4_SCEN_03"]
    upak = _need(ctx, case, "ue1_upak")
    marine = _need(ctx, case, "ue1_marine_d")
    if isinstance(upak, CaseResult):
        return upak
    if isinstance(marine, CaseResult):
        return marine
    work = ctx.case_dir(case.case_id)

    r1 = run_cli(ctx.cli, ["convert", str(upak), "--to", "gltf", "-o", str(work / "upak_gltf")])
    r2 = run_cli(ctx.cli, ["export-mesh3d", str(marine), "-o", str(work / "marine.gltf")])
    r3 = run_cli(ctx.cli, ["print", str(marine), "--base", "none", "-o", str(work / "marine.stl")])
    for label, r in (("upak", r1), ("mesh3d", r2), ("print_stl", r3)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    g1 = _first(work / "upak_gltf", (".gltf",))
    if not g1 or not validate_gltf(g1)["valid"] or not validate_gltf(work / "marine.gltf")["valid"]:
        return case.make_result("FAIL", "glTF validation failed in UT99 workflow")
    ok_stl, msg_stl = validate_stl(work / "marine.stl")
    if not ok_stl:
        return case.make_result("FAIL", f"STL failed: {msg_stl}")

    resps, _ = run_mcp_session(
        ctx.cli,
        [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_info", "arguments": {"package": str(upak)}}}],
        work / "mcp",
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP info failed: {resp}")

    bres = run_blender_batch([{"id": case.case_id, "path": str(work / "marine.gltf")}], work / "blender", 1)[case.case_id]
    if not bres.get("ok"):
        return case.make_result("FAIL", f"Blender failed: {bres}")
    return case.make_result("PASS", "UT99 UPak + Marine_d.3d across glTF/STL/MCP/Blender passed")


def _s04(ctx: RunContext) -> CaseResult:
    """Scenario 4: UC1 .lin StaticMeshActor map + Xbox XACT audio extraction."""
    case = _CASE_BY_ID["T4_SCEN_04"]
    lin = _need(ctx, case, "nas_uc1_adrift")
    xwb = _need(ctx, case, "nas_uc1_xwb")
    if isinstance(lin, CaseResult):
        return lin
    if isinstance(xwb, CaseResult):
        return xwb
    work = ctx.case_dir(case.case_id)
    r_map = run_cli(ctx.cli, ["convert", str(lin), "--to", "gltf", "-o", str(work / "uc1_map")])
    r_snd = run_cli(ctx.cli, ["export-sound", str(xwb), "--all", "--wav", "-o", str(work / "uc1_snd")])
    if r_map.returncode != 0 or r_snd.returncode != 0:
        return case.make_result("FAIL", f"rc=({r_map.returncode},{r_snd.returncode})")
    g = _first(work / "uc1_map", (".gltf",))
    wavs = _all(work / "uc1_snd", (".wav",))
    if not g or not validate_gltf(g)["valid"] or not wavs or not validate_audio_file(wavs[0])[0]:
        return case.make_result("FAIL", "UC1 map or XACT wav validation failed")
    mj_path = work / "uc1_map/map.json"
    if not mj_path.exists():
        return case.make_result("FAIL", "UC1 map.json missing")
    mj = json.loads(mj_path.read_text())
    if not any(a.get("mesh_exported") for a in mj.get("actors", [])):
        return case.make_result("FAIL", "UC1 map.json missing placed actor meshes")
    return case.make_result("PASS", f"UC1 map + {len(wavs)} XACT WAVs passed")


def _s05(ctx: RunContext) -> CaseResult:
    """Scenario 5: UC2 Xbox .xpr + _a_uma.xpr weapons + .usx + XACT + .ukx."""
    case = _CASE_BY_ID["T4_SCEN_05"]
    usx = _need(ctx, case, "nas_uc2_xbox_usx")
    xwb = _need(ctx, case, "nas_uc2_xbox_xwb")
    avaris = _need(ctx, case, "nas_uc2_avaris_dir")
    flak_xpr = _need(ctx, case, "nas_uc2_avaris_flak_xpr")
    kf = _need(ctx, case, "uc2_k_female")
    for x in (usx, xwb, avaris, flak_xpr, kf):
        if isinstance(x, CaseResult):
            return x
    work = ctx.case_dir(case.case_id)
    r_usx = run_cli(ctx.cli, ["export-mesh", str(usx), "-o", str(work / "arch.gltf")])
    r_xwb = run_cli(ctx.cli, ["export-sound", str(xwb), "--all", "--wav", "-o", str(work / "snd")])
    r_fbx = run_cli(ctx.cli, ["convert", str(kf), "--to", "fbx", "-o", str(work / "kf_fbx")])
    r_xpr = run_cli(ctx.cli, ["export-texture", str(flak_xpr), "--all", "-o", str(work / "xpr_tex")])
    av_ukx = avaris / "XboxAnimations/K_Weapons.ukx"
    if not av_ukx.exists():
        if ctx.require_nas:
            return case.make_result("FAIL", f"missing required NAS asset `{av_ukx}`")
        return case.make_result("SKIP", f"asset `{av_ukx}` missing")
    r_av = run_cli(ctx.cli, ["convert", str(av_ukx), "--to", "gltf", "-o", str(work / "av_weapons")])
    for label, r in (("usx", r_usx), ("xwb", r_xwb), ("fbx", r_fbx), ("xpr", r_xpr), ("avaris", r_av)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    if not validate_gltf(work / "arch.gltf")["valid"]:
        return case.make_result("FAIL", "UC2 .usx glTF invalid")
    wavs = _all(work / "snd", (".wav",))
    if not wavs or not validate_audio_file(wavs[0])[0]:
        return case.make_result("FAIL", "UC2 .xwb produced no valid wavs")
    fbx = _first(work / "kf_fbx", (".fbx",))
    if not fbx or not validate_fbx(fbx)[0]:
        return case.make_result("FAIL", "UC2 K_Female FBX invalid")
    xpr_imgs = _all(work / "xpr_tex", (".png",))
    if not xpr_imgs or not validate_image_file(xpr_imgs[0])[0]:
        return case.make_result("FAIL", "UC2 FlakCannon_a_uma.xpr texture invalid")
    g_av = _first(work / "av_weapons", (".gltf",))
    av_info = validate_gltf(g_av) if g_av else {"valid": False}
    if not av_info["valid"] or av_info["images"] == 0:
        return case.make_result("FAIL", f"UC2 Avaris K_Weapons glTF invalid: {av_info}")
    return case.make_result("PASS", "UC2 Xbox .usx/.xpr + Avaris + XACT + .ukx FBX pipeline passed")


def _s06(ctx: RunContext) -> CaseResult:
    """Scenario 6: Nested UDK v868 map + .tfc streaming + v810 skel + sounds + catalog."""
    case = _CASE_BY_ID["T4_SCEN_06"]
    udk_tfc = _need(ctx, case, "nas_udk_tfc_dir")
    udk_v810 = _need(ctx, case, "nas_udk_v810")
    udk_map = _need(ctx, case, "nas_udk_v868_map")
    udk_snd = _need(ctx, case, "nas_udk_v868_sound")
    for x in (udk_tfc, udk_v810, udk_map, udk_snd):
        if isinstance(x, CaseResult):
            return x
    preferred_tfc = udk_tfc / "CookedPC/Maps/UT3/UDKFrontEndMap.udk"
    if preferred_tfc.is_file():
        tfc_map = preferred_tfc
    else:
        tfc_maps = sorted((udk_tfc / "CookedPC/Maps").rglob("*.udk"))
        tfc_map = next((p for p in tfc_maps if p.name.lower() != "envyentry.udk"), tfc_maps[0] if tfc_maps else None)
    if tfc_map is None:
        return case.make_result("SKIP", "no .udk maps found under UDKInstall-Construction_nested")
    work = ctx.case_dir(case.case_id)
    r_cat = run_cli(ctx.cli, ["--json", "support", "udk"])
    r_tfc = run_cli(ctx.cli, ["export-texture", str(tfc_map), "--all", "-o", str(work / "tfc_tex")])
    r_v810 = run_cli(ctx.cli, ["convert", str(udk_v810), "--to", "gltf", "-o", str(work / "v810")])
    r_map = run_cli(ctx.cli, ["convert", str(udk_map), "--to", "gltf", "-o", str(work / "v868_map")])
    r_snd = run_cli(ctx.cli, ["export-sound", str(udk_snd), "--all", "--wav", "-o", str(work / "snd")])
    for label, r in (("cat", r_cat), ("tfc", r_tfc), ("v810", r_v810), ("map", r_map), ("snd", r_snd)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    tfc_pngs = _all(work / "tfc_tex", (".png",))
    if not tfc_pngs or not validate_image_file(tfc_pngs[0])[0]:
        return case.make_result("FAIL", "UDK .tfc texture export invalid")
    g_v810 = _first(work / "v810", (".gltf",))
    g_map = _first(work / "v868_map", (".gltf",))
    auds = _all(work / "snd", (".wav", ".ogg"))
    if not (g_v810 and validate_gltf(g_v810)["valid"] and g_map and validate_gltf(g_map)["valid"]):
        return case.make_result("FAIL", "UDK glTF validation failed")
    if not auds or not validate_audio_file(auds[0])[0]:
        return case.make_result("FAIL", "UDK audio validation failed")
    return case.make_result("PASS", "UDK v810/v868 + .tfc + sounds + catalog passed")


def _s07(ctx: RunContext) -> CaseResult:
    """Scenario 7: Unreal II .gem + UT2004 multi-surface export (glTF, FBX, Render, Print, Blender)."""
    case = _CASE_BY_ID["T4_SCEN_07"]
    gem = _need(ctx, case, "u2_aida_gem")
    hf = _need(ctx, case, "ue2_human_female")
    pd = _need(ctx, case, "u2_pd_hell")
    for x in (gem, hf, pd):
        if isinstance(x, CaseResult):
            return x
    work = ctx.case_dir(case.case_id)
    r_gem = run_cli(ctx.cli, ["convert", str(gem), "--to", "gltf", "-o", str(work / "gem")])
    r_fbx = run_cli(ctx.cli, ["convert", str(hf), "--to", "fbx", "-o", str(work / "hf_fbx")])
    r_map = run_cli(ctx.cli, ["convert", str(pd), "--to", "gltf", "-o", str(work / "pd_map")])
    r_prt = run_cli(ctx.cli, ["print", str(gem), "--base", "round", "-o", str(work / "aida.3mf")])
    r_rnd = run_cli(ctx.cli, ["render", str(gem), "-o", str(work / "aida.png")])
    for label, r in (("gem", r_gem), ("fbx", r_fbx), ("map", r_map), ("print", r_prt), ("render", r_rnd)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    g_gem = _first(work / "gem", (".gltf",))
    g_pd = _first(work / "pd_map", (".gltf",))
    f_hf = _first(work / "hf_fbx", (".fbx",))
    if not (
        g_gem and validate_gltf(g_gem)["valid"]
        and g_pd and validate_gltf(g_pd)["valid"]
        and f_hf and validate_fbx(f_hf)[0]
        and validate_3mf(work / "aida.3mf")[0]
        and validate_image_file(work / "aida.png")[0]
    ):
        return case.make_result("FAIL", "Unreal II / UT2004 output validation failed")
    bres = run_blender_batch([{"id": case.case_id, "path": str(g_gem), "expect_skin": True}], work / "blender", 1)[case.case_id]
    if not bres.get("ok"):
        return case.make_result("FAIL", f"Blender failed: {bres}")
    return case.make_result("PASS", "Unreal II .gem + UT2004 multi-surface workflow passed")


def _s08(ctx: RunContext) -> CaseResult:
    """Scenario 8: UE4 editor & cooked workflow (UnrealTournamentEditor + Infiltrator + CodeVein + Bloodstained + pak v11)."""
    case = _CASE_BY_ID["T4_SCEN_08"]
    ed_sphere = _need(ctx, case, "nas_ue4_editor_sphere")
    inf_cube = _need(ctx, case, "nas_ue4_infiltrator_cube")
    cv = _need(ctx, case, "ue4_codevein")
    bs = _need(ctx, case, "ue4_bloodstained")
    pak = _need(ctx, case, "ue4_pak_v11")
    for x in (ed_sphere, inf_cube, cv, bs, pak):
        if isinstance(x, CaseResult):
            return x
    work = ctx.case_dir(case.case_id)
    r_ed = run_cli(ctx.cli, ["export-mesh", str(ed_sphere), "-o", str(work / "ed_sphere.gltf")])
    r_cube = run_cli(ctx.cli, ["export-texture", str(inf_cube), "--all", "-o", str(work / "cube")])
    r_cv = run_cli(ctx.cli, ["--ue", "4.18", "convert", str(cv), "--to", "fbx", "-o", str(work / "cv_fbx")])
    r_bs = run_cli(ctx.cli, ["--ue", "4.22", "convert", str(bs), "--to", "gltf", "-o", str(work / "bs_map")])
    r_pak = run_cli(ctx.cli, ["unpack", "--list", str(pak)])
    for label, r in (("ed", r_ed), ("cube", r_cube), ("cv", r_cv), ("bs", r_bs), ("pak", r_pak)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    if not validate_gltf(work / "ed_sphere.gltf")["valid"]:
        return case.make_result("FAIL", "UE4 editor sphere invalid gltf")
    cube_imgs = _all(work / "cube", (".png", ".exr"))
    if not cube_imgs or not validate_image_file(cube_imgs[0])[0]:
        return case.make_result("FAIL", "Infiltrator cubemap export invalid")
    cv_fbx = _first(work / "cv_fbx", (".fbx",))
    if not cv_fbx or not validate_fbx(cv_fbx)[0]:
        return case.make_result("FAIL", "CodeVein FBX missing or invalid")
    g_bs = _first(work / "bs_map", (".gltf",))
    bs_info = validate_gltf(g_bs, allow_empty_scene=True) if g_bs else {"valid": False}
    if not bs_info["valid"] or (bs_info["vertices"] == 0 and bs_info["lights"] == 0):
        return case.make_result("FAIL", f"Bloodstained glTF invalid or empty: {bs_info}")
    return case.make_result("PASS", "UE4 editor/cooked/pak workflow passed")


def _s09(ctx: RunContext) -> CaseResult:
    """Scenario 9: UE5 uncooked & cooked workflow (female_common + Clay + UC2004_UE5 + Tron2_UE5 + JumpCut)."""
    case = _CASE_BY_ID["T4_SCEN_09"]
    fc = _need(ctx, case, "ue5_female_common")
    sphere = _need(ctx, case, "ue5_clay_sphere")
    usmap = _need(ctx, case, "ue5_clay_usmap")
    malcolm = _need(ctx, case, "nas_ue5_uc2004_malcolm")
    alan = _need(ctx, case, "nas_ue5_tron2_alan")
    jumpcut = _need(ctx, case, "jumpcut_paks")
    for x in (fc, sphere, usmap, malcolm, alan, jumpcut):
        if isinstance(x, CaseResult):
            return x
    work = ctx.case_dir(case.case_id)
    r_fc = run_cli(ctx.cli, ["convert", str(fc), "--to", "gltf", "-o", str(work / "fc")])
    r_cl = run_cli(ctx.cli, ["--ue", "5.1", "--usmap", str(usmap), "convert", str(sphere), "--to", "fbx", "-o", str(work / "clay_fbx")])
    r_ma = run_cli(ctx.cli, ["convert", str(malcolm), "--to", "gltf", "-o", str(work / "malcolm")])
    r_al = run_cli(ctx.cli, ["convert", str(alan), "--to", "gltf", "-o", str(work / "alan")])
    r_jc = run_cli(ctx.cli, ["--game", str(jumpcut), "export-sound", "/Game/Audio/VO/SW_Jam_VO_Cut", "--all", "-o", str(work / "jc_vo")])
    for label, r in (("fc", r_fc), ("clay", r_cl), ("malcolm", r_ma), ("alan", r_al)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    if r_jc.returncode != 0:
        if (
            "sw_jam_vo_cut" not in r_jc.stderr.lower()
            or "unversioned properties: pass the game's mappings with --usmap" not in r_jc.stderr.lower()
        ):
            return case.make_result("FAIL", f"jumpcut rc={r_jc.returncode}: {r_jc.stderr.strip()}")
    for label, gdir in (("female_common", work / "fc"), ("malcolm", work / "malcolm"), ("alan", work / "alan")):
        g = _first(gdir, (".gltf",))
        info = validate_gltf(g) if g else {"valid": False}
        if not info["valid"]:
            return case.make_result("FAIL", f"{label} invalid glTF: {info}")
    clay_fbx = _first(work / "clay_fbx", (".fbx",))
    if not clay_fbx or not validate_fbx(clay_fbx)[0]:
        return case.make_result("FAIL", "Clay Sphere FBX missing or invalid")
    if r_jc.returncode == 0:
        jc_auds = _all(work / "jc_vo", (".wav", ".ogg", ".bin", ".binka", ".rada", ".opus"))
        if not jc_auds:
            jc_auds = [p for p in (work / "jc_vo").rglob("*") if p.is_file() and p.stat().st_size > 0]
        if not jc_auds:
            return case.make_result("FAIL", "JumpCut VO produced 0 audio files")
        if jc_auds[0].suffix.lower() in (".wav", ".ogg"):
            ok_a, msg_a = validate_audio_file(jc_auds[0])
            if not ok_a:
                return case.make_result("FAIL", f"JumpCut audio invalid: {msg_a}")
    return case.make_result("PASS", "UE5 uncooked + cooked + JumpCut workflow passed")


def _s10(ctx: RunContext) -> CaseResult:
    """Scenario 10: R1 Modern UE5 synthetic end-to-end workflow (AES-CTR -> Nanite -> ACL -> Sound -> glTF/FBX/Print/MCP)."""
    case = _CASE_BY_ID["T4_SCEN_10"]
    work = ctx.case_dir(case.case_id)
    fx_io = ctx.fixtures["iostore_ctr_indexed"]
    nanite = ctx.fixtures["nanite_only"]
    acl = ctx.fixtures["acl_stripped"]
    skel_mesh = ctx.fixtures["acl_skel_mesh"]
    adpcm = ctx.fixtures["ue5_soundwaves"]["adpcm"]

    r1 = run_cli(ctx.cli, ["--aes-key", fx_io["key_hex"], "unpack", str(fx_io["utoc"]), "-o", str(work / "io_out")])
    r2 = run_cli(ctx.cli, ["export-mesh", str(nanite), "-o", str(work / "nanite.gltf")])
    r3 = run_cli(ctx.cli, ["export-mesh", str(nanite), "-o", str(work / "nanite.fbx")])
    r4 = run_cli(ctx.cli, ["print", str(nanite), "--base", "none", "-o", str(work / "nanite.3mf")])
    r5 = run_cli(ctx.cli, ["convert", str(skel_mesh), "--anim", str(acl), "--to", "gltf", "-o", str(work / "acl_out")])
    r6 = run_cli(ctx.cli, ["export-sound", str(adpcm), "--wav", "-o", str(work / "adpcm.wav")])
    for label, r in (("iostore", r1), ("nanite_gltf", r2), ("nanite_fbx", r3), ("nanite_3mf", r4), ("acl", r5), ("sound", r6)):
        if r.returncode != 0:
            return case.make_result("FAIL", f"{label} rc={r.returncode}: {r.stderr.strip()}")
    io_uasset = _first(work / "io_out", (".uasset",))
    if not io_uasset or io_uasset.stat().st_size != fx_io["payload_len"]:
        return case.make_result("FAIL", "AES-CTR IoStore unpacked .uasset missing or size mismatch")
    if not validate_gltf(work / "nanite.gltf")["valid"] or not validate_fbx(work / "nanite.fbx")[0] or not validate_3mf(work / "nanite.3mf")[0]:
        return case.make_result("FAIL", "Nanite synthetic outputs failed validation")
    g_acl = _first(work / "acl_out", (".gltf",))
    if not g_acl or not validate_gltf(g_acl, require_animations=True)["valid"]:
        return case.make_result("FAIL", "ACL synthetic glTF invalid or missing animations")
    if not validate_audio_file(work / "adpcm.wav")[0]:
        return case.make_result("FAIL", "ADPCM synthetic wav invalid")
    resps, _ = run_mcp_session(
        ctx.cli,
        [{"id": 1, "method": "tools/call", "params": {"name": "unrealizer_convert", "arguments": {"source": str(nanite), "to": "gltf", "output": "mcp_nanite"}}}],
        work / "mcp",
    )
    resp = resps[0]
    if "result" not in resp or "error" in resp or resp["result"].get("isError"):
        return case.make_result("FAIL", f"MCP Nanite convert failed: {resp}")
    g_mcp = _first(work / "mcp/mcp_nanite", (".gltf",))
    if not g_mcp or not validate_gltf(g_mcp)["valid"]:
        return case.make_result("FAIL", "MCP Nanite glTF invalid")
    return case.make_result("PASS", "R1 synthetic end-to-end workflow passed across CLI/Print/MCP")


TIER4_CASES: list[E2ECase] = [
    E2ECase("T4_SCEN_01", 4, "E2E-15", "Scenario 1: 1995 UNREAL.UNR & Unreal Gold legacy pipeline", "multi", "r4", _s01, requires_nas=True, extra_features=("E2E-16",)),
    E2ECase("T4_SCEN_02", 4, "E2E-10", "Scenario 2: UT99 Dreamcast .DAT/.PVR & PS2 .lin pipeline", "multi", "r3", _s02, requires_nas=True, extra_features=("E2E-11", "E2E-15")),
    E2ECase("T4_SCEN_03", 4, "E2E-15", "Scenario 3: UT99 UPak + .3d across glTF, STL, Blender, MCP", "multi", "baseline", _s03, requires_blender=True, extra_features=("E2E-16",)),
    E2ECase("T4_SCEN_04", 4, "E2E-12", "Scenario 4: UC1 .lin StaticMeshActor map + Xbox XACT audio", "multi", "r3", _s04, requires_nas=True, extra_features=("E2E-13", "E2E-15")),
    E2ECase("T4_SCEN_05", 4, "E2E-14", "Scenario 5: UC2 Xbox .xpr/.usx + XACT + .ukx FBX/glTF", "multi", "r3", _s05, requires_nas=True, extra_features=("E2E-13", "E2E-15")),
    E2ECase("T4_SCEN_06", 4, "E2E-08", "Scenario 6: Nested UDK v868 map + .tfc + v810 skel + sounds", "multi", "r2", _s06, requires_nas=True, extra_features=("E2E-09", "E2E-15")),
    E2ECase("T4_SCEN_07", 4, "E2E-16", "Scenario 7: Unreal II .gem + UT2004 multi-surface export", "multi", "baseline", _s07, requires_blender=True, requires_gpu_render=True, extra_features=("E2E-15",)),
    E2ECase("T4_SCEN_08", 4, "E2E-07", "Scenario 8: UE4 editor/cooked/cubemap/pak v11 workflow", "multi", "r1", _s08, requires_nas=True, extra_features=("E2E-02", "E2E-15")),
    E2ECase("T4_SCEN_09", 4, "E2E-06", "Scenario 9: UE5 uncooked/cooked + JumpCut IoStore & USoundWave", "multi", "r1", _s09, requires_nas=True, extra_features=("E2E-03", "E2E-07", "E2E-15")),
    E2ECase("T4_SCEN_10", 4, "E2E-01", "Scenario 10: R1 Modern UE5 synthetic end-to-end workflow", "multi", "r1", _s10, extra_features=("E2E-03", "E2E-04", "E2E-05", "E2E-15", "E2E-16")),
]

_CASE_BY_ID: dict[str, E2ECase] = {c.case_id: c for c in TIER4_CASES}
