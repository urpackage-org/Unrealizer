#!/usr/bin/env python3
"""Shared E2E case model, real asset discovery, and result accounting."""

from __future__ import annotations

from dataclasses import dataclass, field
from pathlib import Path
import shutil
import threading
from typing import Callable

from .common import NAS_ROOT, REPO_ROOT, STEAM_ROOT, UC2_ROOT, UT4_PAK, safe_slug

FEATURE_TITLES: dict[str, str] = {
    "E2E-01": "UE 5.6+ IoStore AES-CTR encrypted containers",
    "E2E-02": "Uncooked UE4/UE5 TextureSource (TSF_*) & Cube/Array",
    "E2E-03": "UE5 USoundWave streamed chunks & codecs",
    "E2E-04": "UE4/UE5 ACL animations (standard, stripped-keyframe, database-split)",
    "E2E-05": "Nanite-only UE5 StaticMesh (no fallback LOD)",
    "E2E-06": "Uncooked UE4.13+/UE5 SkeletalMesh (SoftVertices / FSkeletalMeshModel)",
    "E2E-07": "Uncooked UE4/UE5 StaticMesh (FRawMesh / MeshDescription)",
    "E2E-08": "UDK external .tfc texture streaming & ancestor Cooked* lookup",
    "E2E-09": "UDK v806 skeletal, v868 static/maps, UDK sounds & support catalog",
    "E2E-10": "UE1 Dreamcast .DAT placed actors & PVRT (YUV422/PAL4/PAL8) textures",
    "E2E-11": "UE1 PS2 .lin embedded textures (common.lin + map .lin)",
    "E2E-12": "UE2 UC1 .lin placed StaticMeshActors",
    "E2E-13": "UE2 UC1 & UC2 Xbox XACT audio (.xwb/.xsb/.uax)",
    "E2E-14": "UE2 UC2 Xbox .xpr (lic=1) static meshes, animations, & weapons",
    "E2E-15": "Cross-gen glTF & FBX export parity (UE1-UE5)",
    "E2E-16": "Cross-gen 3D Print, Viewer/Render, Blender & MCP parity",
}

FEATURE_IDS: tuple[str, ...] = tuple(FEATURE_TITLES.keys())

NAS_ARCHIVE_ROOT = Path("/mnt/truenas-nfs/archive/UNREAL")


@dataclass
class CaseResult:
    case_id: str
    tier: int
    feature_id: str
    title: str
    surface: str
    status_tag: str
    status: str  # "PASS" | "FAIL" | "SKIP"
    detail: str = ""
    duration_s: float = 0.0
    artifacts: list[str] = field(default_factory=list)


@dataclass
class RunContext:
    cli: Path
    work_root: Path
    fixtures: dict[str, object]
    assets: dict[str, Path]
    mode: str = "full"
    skip_blender: bool = False
    skip_render: bool = False
    skip_nas: bool = False
    require_nas: bool = False
    _cleaned_cases: set[str] = field(default_factory=set, repr=False)
    _lock: threading.Lock = field(default_factory=threading.Lock, repr=False)

    def case_dir(self, case_id: str) -> Path:
        p = self.work_root / safe_slug(case_id)
        with self._lock:
            if case_id not in self._cleaned_cases:
                shutil.rmtree(p, ignore_errors=True)
                self._cleaned_cases.add(case_id)
            p.mkdir(parents=True, exist_ok=True)
        return p

    def asset(self, key: str) -> Path | None:
        p = self.assets.get(key)
        if p is not None and p.exists():
            return p
        return None


@dataclass(frozen=True)
class E2ECase:
    case_id: str
    tier: int
    feature_id: str
    title: str
    surface: str
    status_tag: str  # "baseline" | "r1" | "r2" | "r3" | "r4"
    runner: Callable[[RunContext], CaseResult]
    requires_nas: bool = False
    requires_blender: bool = False
    requires_gpu_render: bool = False
    extra_features: tuple[str, ...] = ()

    def make_result(
        self,
        status: str,
        detail: str = "",
        artifacts: list[str] | None = None,
    ) -> CaseResult:
        return CaseResult(
            case_id=self.case_id,
            tier=self.tier,
            feature_id=self.feature_id,
            title=self.title,
            surface=self.surface,
            status_tag=self.status_tag,
            status=status,
            detail=detail,
            artifacts=artifacts or [],
        )


def discover_real_assets() -> dict[str, Path]:
    """Return canonical read-only asset paths across test-assets, JumpCut, Steam, and NAS."""
    ta = REPO_ROOT / "test-assets"
    proto = NAS_ARCHIVE_ROOT / "prototype-unpack-2026-12-11"
    unpacked = NAS_ARCHIVE_ROOT / "unpacked-installers"

    return {
        # Local test-assets (read-only)
        "ue1_chizra": ta / "ue1/Chizra.unr",
        "ue1_upak": ta / "ue1/UPak.u",
        "ue1_male1skins": ta / "ue1/Male1Skins.utx",
        "ue1_amboutside": ta / "ue1/AmbOutside.uax",
        "ue1_chizra1": ta / "ue1/Chizra1.umx",
        "ue1_marine_d": ta / "ue1/Marine_d.3d",
        "ue1_naliskel_d": ta / "ue1/Naliskel_d.3d",
        "ue1_alfafx": ta / "ue1/AlfaFX.utx",
        "ue1_ut_logo_map": ta / "ue1/UT-Logo-Map.unr",
        "uc1_adrift_utx": ta / "uc1/AdriftML.utx",
        "ue2_human_female": ta / "HumanFemaleA.ukx",
        "ue2_human_ka": ta / "Human.ka",
        "ue2_cannons": ta / "ue2/Cannons.ukx",
        "ue2_effect_meshes": ta / "ue2/EffectMeshes.usx",
        "ue2_general_static": ta / "ue2/GeneralStatic.usx",
        "ue2_player_footsteps": ta / "ue2/PlayerFootSteps.uax",
        "ue2_server_icons": ta / "ue2/ServerIcons.utx",
        "u2_aida_gem": ta / "Aida.gem",
        "u2_pd_hell": ta / "PD_Hell.un2",
        "u2_glands": ta / "Glands.utx",
        "uc2_k_female": ta / "K_Female.ukx",
        "uc2_t_charskins": ta / "T_CharacterSkins.utx",
        "uc2_dm_praxis": ta / "DM-Praxis.unr",
        "ue3_krall": ta / "CH_Krall_Cine.upk",
        "ue3_anim_human": ta / "ue3/CH_AnimHuman_Hero.upk",
        "ue3_envy_resources": ta / "ue3/EnvyEditorResources.upk",
        "ue3_simple_meshes": ta / "ue3/UN_SimpleMeshes.upk",
        "ue4_bloodstained": ta / "ue4/cooked/Bloodstained/m01SIP_000_BG.umap",
        "ue4_codevein": ta / "ue4/cooked/CodeVein/SK_Inner_Female1.uasset",
        "ue4_pak_v5": ta / "ue4/pak/packs/pack_v5.pak",
        "ue4_pak_v11": ta / "ue4/pak/packs/pack_v11.pak",
        "ue5_clay_usmap": ta / "ue5/cooked/Clay/Clay.usmap",
        "ue5_clay_sphere": ta / "ue5/cooked/Clay/Sphere.uasset",
        "ue5_clay_tex": ta / "ue5/cooked/Clay/T_Sky_Blue.uasset",
        "ue5_female_common": ta / "ue5/female_common.uasset",
        "ue5_female_common_skel": ta / "ue5/female_common_Skeleton.uasset",
        "audio_sine440": ta / "audio/sine440.ogg",
        # Local JumpCut UE5.8 IoStore
        "jumpcut_paks": Path.home() / "Projects/megajam-game/Saved/StagedBuilds/Linux/JumpCut/Content/Paks",
        "jumpcut_utoc": Path.home() / "Projects/megajam-game/Saved/StagedBuilds/Linux/JumpCut/Content/Paks/JumpCut-Linux.utoc",
        # Local Steam installs
        "steam_unreal_gold_dir": STEAM_ROOT / "Unreal Gold",
        "steam_ut99_botpack": STEAM_ROOT / "Unreal Tournament/System/BotPack.u",
        "steam_ut99_deck16": STEAM_ROOT / "Unreal Tournament/Maps/DM-Deck16][.unr",
        "steam_ut2004_dir": STEAM_ROOT / "Unreal Tournament 2004",
        "steam_ut3_dir": STEAM_ROOT / "Unreal Tournament 3/UTGame/CookedPC",
        # NAS UE1
        "nas_u1_1995_unr": proto / "u1-1995-monster-tech-demo/ROR-UNRM.RAR_x/UNREAL.UNR",
        "nas_ut99_dc_dat": proto / "ut99-2001-03-09/fs/DM_AGONY_DC.DAT",
        "nas_ut99_dc_pvr": proto / "ut99-2001-03-09/fs/0GDTEX.PVR",
        "nas_ut99_dc_utx": proto / "ut99-2001-03-09/fs/DCTEX.UTX",
        "nas_ut99_ps2_agony": NAS_ROOT / "extracted/UT99Playstation/System/dm-agony.lin",
        "nas_ut99_ps2_common": NAS_ROOT / "extracted/UT99Playstation/System/common.lin",
        # NAS UE2 (UC1 / UC2)
        "nas_uc1_adrift": proto / "uc1-2002-10-18/fs/System/BR-Adrift.lin",
        "nas_uc1_xboxgame": proto / "uc1-2002-10-18/fs/System/common.lin",
        "nas_uc1_xwb": proto / "uc1-2002-10-18/fs/Sounds/WEAPONSOUNDS.xwb",
        "nas_uc1_xsb": proto / "uc1-2002-10-18/fs/Sounds/Everything.xsb",
        "nas_uc2_xbox_usx": proto / "uc2-2004-12-09/fs/XboxStaticMeshes/S_LI_Architecture.usx",
        "nas_uc2_xbox_xwb": proto / "uc2-2004-12-09/fs/Sounds/A_Weapon.xwb",
        "nas_uc2_avaris_dir": unpacked / "05-unreal-championship-2/datadungeon-unreal_championship_2_2005/source/unknown_complete/avaris/Avaris.part01_nested/UC2004",
        "nas_uc2_avaris_flak_xpr": unpacked / "05-unreal-championship-2/datadungeon-unreal_championship_2_2005/source/unknown_complete/avaris/Avaris.part01_nested/UC2004/XboxTextures/FlakCannon_a_uma.xpr",
        "nas_uc2_k_weapons": UC2_ROOT / "Animations/K_Weapons.ukx",
        # NAS UE3 / UDK
        "nas_udk_v805": unpacked / "11-engine-source-and-udk/ia-udkbeta-2011/UDKBeta2011/UDKInstall-2011-01-BETA/UDKGame/Content/Characters/CH_LIAM_Cathode.upk",
        "nas_udk_v810": unpacked / "11-engine-source-and-udk/ia-udkbeta-2011/UDKBeta2011/UDKInstall-2011-02-BETA/UDKGame/Content/Characters/CH_LIAM_Cathode.upk",
        "nas_udk_v868_dir": NAS_ARCHIVE_ROOT / "udk/udkbeta-2015/UDK/UDKGame/Content",
        "nas_udk_v868_skel": NAS_ARCHIVE_ROOT / "udk/udkbeta-2015/UDK/UDKGame/Content/UT3/Characters/CH_IronGuard_Male.upk",
        "nas_udk_v868_map": NAS_ARCHIVE_ROOT / "udk/udkbeta-2015/UDK/UDKGame/Content/Maps/Showcases/FoliageMap.udk",
        "nas_udk_v868_sound": NAS_ARCHIVE_ROOT / "udk/udkbeta-2015/UDK/UDKGame/Content/UT3/Sounds/A_Character_Footsteps.upk",
        "nas_udk_tfc_dir": unpacked / "11-engine-source-and-udk/ia-udkdemo-games/UDKDemoGames/UDKInstall-Construction_nested/UDKGame",
        # NAS UE4 / UE5
        "nas_ue4_editor_sphere": NAS_ROOT / "UnrealTournamentEditor/UnrealTournament/Content/StarterContent/Shapes/Shape_Sphere.uasset",
        "nas_ue4_editor_sound": NAS_ROOT / "UnrealTournamentEditor/UnrealTournament/Content/RestrictedAssets/Audio/UI/A_UI_BigSelect01.uasset",
        "nas_ue4_editor_hdri": NAS_ROOT / "UnrealTournamentEditor/UnrealTournament/Content/HDRI/HDRI_Epic_Courtyard_Daylight.uasset",
        "nas_ue4_infiltrator_cube": proto / "infiltrator-UE4_4-26/InfiltratorDemo/Content/Character/CAR/Textures/T_EyeShadow_Cubemap.uasset",
        "nas_ue5_uc2004_malcolm": NAS_ROOT / "UC2004_UE5/Content/UC2004/Characters/Malcolm/Malcolm.uasset",
        "nas_ue5_tron2_alan": NAS_ROOT / "Tron2_UE5/Content/Tron2/Characters/ALAN/ALAN.uasset",
        "nas_ue5_utlegacy_merc": NAS_ROOT / "UTLegacy/Content/Characters/UT2004/MercMaleA/MercMaleA.uasset",
        "nas_ut4_pak": UT4_PAK,
    }


def check_clean_error(rc: int, stderr: str, expected_substrings: tuple[str, ...] = ()) -> tuple[bool, str]:
    """Verify a negative boundary CLI invocation failed cleanly without crashing or panicking."""
    if rc <= 0 or rc >= 128:
        return False, f"expected clean non-zero error exit (1..127), got rc={rc}"
    low = stderr.lower()
    crash_markers = (
        "panicked at",
        "rust_backtrace",
        "sigsegv",
        "sigabrt",
        "aborted",
        "fatal runtime error",
        "stack backtrace:",
    )
    if any(marker in low for marker in crash_markers):
        return False, f"panic/crash detected in stderr: {stderr.strip()[-250:]}"
    if expected_substrings:
        if not any(sub.lower() in low for sub in expected_substrings):
            return False, f"stderr missing expected {expected_substrings}: {stderr.strip()[-250:]}"
    elif rc == 2 and "usage:" in low:
        return False, f"unexpected CLI usage error (rc=2): {stderr.strip()[-250:]}"
    return True, f"clean rc={rc}"
