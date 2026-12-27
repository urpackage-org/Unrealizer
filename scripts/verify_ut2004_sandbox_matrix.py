#!/usr/bin/env python3
"""End-to-end UT2004 mathematical port verification suite (sandbox only).

Tests all five source game pipelines (UT99, UC1/UE2, UC2, Unreal II, UT3) in an
isolated symlinked UT2004 sandbox — never writing into a live Steam install:
  1. `unrealizer port-ut2004 ... --compile` (compile, FMeshMaterial patch, binary verify + foot_slide)
  2. Visual `unrealizer render` contact sheet across Idle_Rifle, RunF, and Vehicle_Driving
  3. Live retail-3369 UT2004 engine soak test (`wine UCC.exe server` + probe mutator) verifying
     `.upl` roster visibility (no menu lock), `DynamicLoadObject` mesh/skin/species loads,
     live `xPawn.Setup(Rec)`, animation playback, and clean `soak.log`.
"""

from __future__ import annotations

import argparse
import tempfile
import json
import os
import shutil
import signal
import subprocess
import sys
from pathlib import Path
from typing import Any

LIVE_UT2004_DEFAULT = (
    Path.home() / ".local/share/Steam/steamapps/common/Unreal Tournament 2004"
)
STEAM_COMMON = Path.home() / ".local/share/Steam/steamapps/common"
REPO_ROOT = Path(__file__).resolve().parent.parent

PROBE_UC_TEMPLATE = r"""class UnrealizerPortProbe extends Mutator;

var string Targets[16];
var int TargetCount;
var string StockMeshes[8];
var int StockCount;
var bool bRan;
var bool bSockPhase;
var bool bFxPhase;
var array<xPawn> SockPawns;
var array<string> SockWho;
var string Verdict;

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(0.5, false);
}

// Attach points UT2004 gameplay asks for by name: the gun (righthand), the
// off-hand gun, and the hit/gib/effect points. Logs whether AttachToBone
// finds each one and its bone frame in pawn space at Idle_Rifle frame 0.
// Hold a pawn still in Idle_Rifle frame 0 (no physics, movement or torso
// twist animation) so its skeleton is measured a tick later.
function PoseForSockets(xPawn P, string Who)
{
    P.SetPhysics(PHYS_None);
    // Held pawns must not block the next spawn at the same spot.
    P.SetCollision(false, false, false);
    P.bPhysicsAnimUpdate = false;
    P.bDoTorsoTwist = false;
    P.AnimBlendToAlpha(1, 0.0, 0.0);
    P.PlayAnim('Idle_Rifle', 1.0, 0.0);
    P.FreezeAnimAt(0.0);
    SockPawns[SockPawns.Length] = P;
    SockWho[SockWho.Length] = Who;
}

function LogSockets(xPawn P, string Who)
{
    local array<name> Tags;
    local int k;
    local Actor A;
    local bool bOk;
    local coords C;
    local vector O, X, Y, Z, AO, AX, AY, AZ;

    Tags[0] = 'righthand'; Tags[1] = 'bip01 l hand'; Tags[2] = 'head'; Tags[3] = 'spine';
    Tags[4] = 'lthigh'; Tags[5] = 'rthigh'; Tags[6] = 'lfarm'; Tags[7] = 'rfarm';
    Tags[8] = 'lfoot'; Tags[9] = 'rfoot'; Tags[10] = 'lshoulder'; Tags[11] = 'rshoulder';
    for (k = 0; k < Tags.Length; k++)
    {
        A = Spawn(class'UnrealizerSockMarker',,, P.Location);
        bOk = A != None && P.AttachToBone(A, Tags[k]);
        C = P.GetBoneCoords(Tags[k]);
        O = (C.Origin - P.Location) << P.Rotation;
        X = C.XAxis << P.Rotation;
        Y = C.YAxis << P.Rotation;
        Z = C.ZAxis << P.Rotation;
        if (bOk)
        {
            GetAxes(A.Rotation, AX, AY, AZ);
            AX = AX << P.Rotation;
            AY = AY << P.Rotation;
            AZ = AZ << P.Rotation;
            AO = (A.Location - P.Location) << P.Rotation;
            Log("[UPORT_SOCKA] who=" $ Who $ " tag=" $ Tags[k]
                $ " O=(" $ AO.X $ "," $ AO.Y $ "," $ AO.Z $ ")"
                $ " X=(" $ AX.X $ "," $ AX.Y $ "," $ AX.Z $ ")"
                $ " Y=(" $ AY.X $ "," $ AY.Y $ "," $ AY.Z $ ")"
                $ " Z=(" $ AZ.X $ "," $ AZ.Y $ "," $ AZ.Z $ ")");
        }
        Log("[UPORT_SOCK] who=" $ Who $ " tag=" $ Tags[k] $ " attach=" $ bOk
            $ " O=(" $ O.X $ "," $ O.Y $ "," $ O.Z $ ")"
            $ " X=(" $ X.X $ "," $ X.Y $ "," $ X.Z $ ")"
            $ " Y=(" $ Y.X $ "," $ Y.Y $ "," $ Y.Z $ ")"
            $ " Z=(" $ Z.X $ "," $ Z.Y $ "," $ Z.Z $ ")");
        if (A != None)
        {
            if (bOk)
                P.DetachFromBone(A);
            A.Destroy();
        }
    }
}

// Bone frames of the stock Biped bones, to find which bone each tag uses.
function LogBones(xPawn P, string Who)
{
    local array<name> B;
    local int k;
    local coords C;
    local vector O, X, Y, Z;

    B[0] = 'Bip01 Head'; B[1] = 'Bip01 Neck'; B[2] = 'Bip01 Spine'; B[3] = 'Bip01 Spine1';
    B[4] = 'Bip01 Spine2'; B[5] = 'Bip01 Pelvis'; B[6] = 'Bip01 L Thigh'; B[7] = 'Bip01 R Thigh';
    B[8] = 'Bip01 L Calf'; B[9] = 'Bip01 R Calf'; B[10] = 'Bip01 L Foot'; B[11] = 'Bip01 R Foot';
    B[12] = 'Bip01 L UpperArm'; B[13] = 'Bip01 R UpperArm'; B[14] = 'Bip01 L Forearm'; B[15] = 'Bip01 R Forearm';
    B[16] = 'Bip01 L Clavicle'; B[17] = 'Bip01 R Clavicle'; B[18] = 'Bip01 R Hand'; B[19] = 'Bip01 L Hand';
    B[20] = 'Bone_weapon'; B[21] = 'Bip01 L Toe0'; B[22] = 'Bip01 R Toe0'; B[23] = 'Bip01';
    B[24] = 'Bip01 Spine3'; B[25] = 'Bip01 Head1'; B[26] = 'Bone_weapon2';
    B[27] = 'ut_righthand'; B[28] = 'ut_head'; B[29] = 'ut_lfoot'; B[30] = 'ut_rfoot';
    for (k = 0; k < B.Length; k++)
    {
        C = P.GetBoneCoords(B[k]);
        O = (C.Origin - P.Location) << P.Rotation;
        X = C.XAxis << P.Rotation;
        Y = C.YAxis << P.Rotation;
        Z = C.ZAxis << P.Rotation;
        Log("[UPORT_BONE] who=" $ Who $ " bone=" $ B[k]
            $ " O=(" $ O.X $ "," $ O.Y $ "," $ O.Z $ ")"
            $ " X=(" $ X.X $ "," $ X.Y $ "," $ X.Z $ ")"
            $ " Y=(" $ Y.X $ "," $ Y.Y $ "," $ Y.Z $ ")"
            $ " Z=(" $ Z.X $ "," $ Z.Y $ "," $ Z.Z $ ")");
    }
}

function LogVoice(xPawn P, xUtil.PlayerRecord R, string Who)
{
    local class<TeamVoicePack> V;
    local string Line;

    Line = "[UPORT_VOICE] who=" $ Who $ " rec_voice=" $ R.VoiceClassName $ " group=" $ P.SoundGroupClass;
    if (P.SoundGroupClass != None)
        Line = Line $ " pain=" $ P.SoundGroupClass.static.GetHitSound() $ " death=" $ P.SoundGroupClass.static.GetDeathSound();
    if (R.VoiceClassName != "")
        V = class<TeamVoicePack>(DynamicLoadObject(R.VoiceClassName, class'Class', true));
    Line = Line $ " voice=" $ V;
    if (V != None)
        Line = Line $ " taunt=" $ V.default.TauntSound[0] $ " ack=" $ V.default.AckSound[0];
    Log(Line);
}

function LogFx(xPawn P, string Who, string Tag)
{
    local Actor A;
    local string Kids;

    foreach P.ChildActors(class'Actor', A)
        if (!A.bDeleteMe)
            Kids = Kids $ string(A.Class.Name) $ ";";
    foreach P.BasedActors(class'Actor', A)
        if (!A.bDeleteMe && A.Owner != P)
            Kids = Kids $ string(A.Class.Name) $ "@;";
    Log(Tag $ " who=" $ Who $ " gib=" $ P.GibGroupClass $ " step0=" $ P.SoundFootsteps[0]
        $ " step3=" $ P.SoundFootsteps[3] $ " rag=" $ P.RagImpactSounds.Length
        $ " trans0=" $ P.TransEffects[0] $ " jumps=" $ P.MultiJumpRemaining $ " kids=" $ Kids);
}

function Timer()
{
    local array<xUtil.PlayerRecord> Recs;
    local int i, j, t, Passed, Failed, TeamOK;
    local Material TeamBody, TeamFace;
    local bool bFound;
    local xUtil.PlayerRecord R;
    local Mesh M;
    local Material BodyMat, FaceMat, PortMat;
    local class<SpeciesType> SpecCls;
    local xPawn P;
    local NavigationPoint N;
    local vector SpawnLoc;
    local rotator SpawnRot;

    if (bFxPhase)
    {
        // What the character's effect code spawned for the double jump.
        for (i = 0; i < SockPawns.Length; i++)
        {
            if (SockPawns[i] == None)
                continue;
            LogFx(SockPawns[i], SockWho[i], "[UPORT_FXJUMP]");
            SockPawns[i].Destroy();
        }
        Log(Verdict);
        ConsoleCommand("exit");
        return;
    }
    if (bSockPhase)
    {
        for (i = 0; i < SockPawns.Length; i++)
        {
            if (SockPawns[i] == None)
                continue;
            LogSockets(SockPawns[i], SockWho[i]);
            LogBones(SockPawns[i], SockWho[i]);
            if (Left(SockWho[i], 6) ~= "stock:")
            {
                SockPawns[i].Destroy();
                continue;
            }
            // Effects wired at Setup, then a real double jump (as xPawn does it).
            LogFx(SockPawns[i], SockWho[i], "[UPORT_FX]");
            SockPawns[i].StopAnimating();
            SockPawns[i].bPhysicsAnimUpdate = true;
            SockPawns[i].SetPhysics(PHYS_Falling);
            j = SockPawns[i].MultiJumpRemaining;
            SockPawns[i].DoDoubleJump(false);
            if (SockPawns[i].MultiJumpRemaining == j)
                SockPawns[i].MultiJumpRemaining = j - 1;
        }
        bFxPhase = true;
        SetTimer(0.4, false);
        return;
    }
    if (bRan)
        return;
    bRan = true;

    class'xUtil'.static.GetPlayerList(Recs);
    Log("[UPORT_SOAK] ROSTER_COUNT=" $ Recs.Length);

    SpawnLoc = vect(0, 0, 128);
    SpawnRot = rot(0, 0, 0);
    for (N = Level.NavigationPointList; N != None; N = N.nextNavigationPoint)
    {
        if (PlayerStart(N) != None)
        {
            SpawnLoc = N.Location;
            SpawnRot = N.Rotation;
            break;
        }
    }

    for (i = 0; i < TargetCount; i++)
    {
        bFound = false;
        for (j = 0; j < Recs.Length; j++)
        {
            if (Recs[j].DefaultName ~= Targets[i])
            {
                R = Recs[j];
                bFound = true;
                break;
            }
        }
        if (!bFound)
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i] $ " reason=missing_from_xUtil_roster");
            Failed++;
            continue;
        }
        if (R.Menu != "" && !(R.Menu ~= "SP"))
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i] $ " reason=retail_menu_lock:" $ R.Menu);
            Failed++;
            continue;
        }

        M = Mesh(DynamicLoadObject(R.MeshName, class'Mesh'));
        BodyMat = Material(DynamicLoadObject(R.BodySkinName, class'Material'));
        FaceMat = Material(DynamicLoadObject(R.FaceSkinName, class'Material'));
        PortMat = R.Portrait;
        SpecCls = R.Species;

        if (M == None || BodyMat == None || FaceMat == None || PortMat == None || SpecCls == None)
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i]
                $ " reason=load_failed mesh=" $ (M != None)
                $ " body=" $ (BodyMat != None)
                $ " face=" $ (FaceMat != None)
                $ " portrait=" $ (PortMat != None)
                $ " species=" $ (SpecCls != None));
            Failed++;
            continue;
        }

        P = Spawn(class'xPawn',,, SpawnLoc + vect(0, 0, 20) + vect(80, 0, 0) * i, SpawnRot);
        if (P == None)
        {
            P = Spawn(class'xPawn',,, SpawnLoc + vect(0, 0, 64), SpawnRot);
        }
        if (P == None)
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i] $ " reason=spawn_xPawn_failed");
            Failed++;
            continue;
        }

        P.Setup(R, true);
        LogVoice(P, R, Targets[i]);
        if (P.Mesh == None || P.Skins.Length < 2 || P.Skins[0] == None || P.Skins[1] == None)
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i] $ " reason=setup_missing_mesh_or_skins");
            P.Destroy();
            Failed++;
            continue;
        }
        if (!P.HasAnim('Idle_Rifle') || !P.HasAnim('RunF') || !P.HasAnim('Vehicle_Driving'))
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i]
                $ " reason=missing_core_anim idle=" $ P.HasAnim('Idle_Rifle')
                $ " runf=" $ P.HasAnim('RunF')
                $ " veh=" $ P.HasAnim('Vehicle_Driving'));
            P.Destroy();
            Failed++;
            continue;
        }

        // Team skins: SpeciesType.SetTeamSkin must put <BodySkin>_<t> (and
        // <FaceSkin>_<t> with TeamFace=1) on the pawn for red, blue, green, gold.
        TeamOK = 0;
        for (t = 0; t < 4; t++)
        {
            TeamBody = Material(DynamicLoadObject(R.BodySkinName $ "_" $ t, class'Material', true));
            TeamFace = None;
            if (R.TeamFace)
                TeamFace = Material(DynamicLoadObject(R.FaceSkinName $ "_" $ t, class'Material', true));
            R.Species.static.SetTeamSkin(P, R, t);
            if (TeamBody != None && P.Skins[0] == TeamBody && (!R.TeamFace || (TeamFace != None && P.Skins[1] == TeamFace)))
                TeamOK++;
        }
        if (TeamOK != 4)
        {
            Log("[UPORT_SOAK] FAIL name=" $ Targets[i] $ " reason=team_skins ok=" $ TeamOK $ "/4 teamface=" $ R.TeamFace);
            P.Destroy();
            Failed++;
            continue;
        }

        P.LoopAnim('Idle_Rifle', 1.0, 0.0);
        P.LoopAnim('RunF', 1.0, 0.0);
        P.LoopAnim('Vehicle_Driving', 1.0, 0.0);

        Log("[UPORT_SOAK] PASS name=" $ Targets[i]
            $ " mesh=" $ R.MeshName
            $ " skins=" $ P.Skins.Length
            $ " idle=1 runf=1 veh=1 teams=4 teamface=" $ R.TeamFace);
        PoseForSockets(P, Targets[i]);
        Passed++;
    }

    // Stock reference pawns, for the same socket readout.
    for (i = 0; i < StockCount; i++)
    {
        for (j = 0; j < Recs.Length; j++)
        {
            if (Recs[j].MeshName ~= StockMeshes[i])
            {
                P = Spawn(class'xPawn',,, SpawnLoc + vect(0, 0, 20) + vect(0, 80, 0) * (i + 1), SpawnRot);
                if (P == None)
                    P = Spawn(class'xPawn',,, SpawnLoc + vect(0, 0, 64), SpawnRot);
                if (P != None)
                {
                    P.Setup(Recs[j], true);
                    PoseForSockets(P, "stock:" $ StockMeshes[i]);
                }
                break;
            }
        }
    }

    if (Failed == 0 && Passed == TargetCount)
        Verdict = "[UPORT_SOAK] VERDICT=PASS passed=" $ Passed $ "/" $ TargetCount;
    else
        Verdict = "[UPORT_SOAK] VERDICT=FAIL passed=" $ Passed $ "/" $ TargetCount $ " failed=" $ Failed;

    // Measure the attach points a few ticks later, once the held poses are
    // in the skeletons.
    bSockPhase = true;
    SetTimer(0.3, false);
}

defaultproperties
{
__TARGET_DEFAULTS__
}
"""


def find_unrealizer_bin(explicit: str | None) -> Path:
    if explicit:
        p = Path(explicit)
        if p.is_file():
            return p
        raise SystemExit(f"unrealizer binary not found: {p}")
    for cand in [
        REPO_ROOT / "target/release/unrealizer",
        REPO_ROOT / "target/debug/unrealizer",
    ]:
        if cand.is_file():
            return cand
    raise SystemExit("Build unrealizer first (`cargo build -p unrealizer-cli`)")


SANDBOX_MARKER = ".unrealizer_ut2004_sandbox"


def check_sandbox(live_ut2004: Path, sandbox: Path, *, reuse: bool) -> None:
    live_res = live_ut2004.resolve()
    sb_res = sandbox.resolve()
    if sb_res == live_res or sb_res.is_relative_to(live_res) or live_res.is_relative_to(sb_res):
        raise SystemExit(
            f"Refusing unsafe sandbox path overlapping live UT2004 install: {sandbox}"
        )
    if sb_res in (Path("/"), Path.home().resolve()):
        raise SystemExit(f"Refusing unsafe sandbox path: {sandbox}")
    if (reuse or sandbox.exists()) and not (sandbox / SANDBOX_MARKER).is_file():
        raise SystemExit(f"Refusing non-sandbox directory (missing {SANDBOX_MARKER}): {sandbox}")


def make_sandbox(live_ut2004: Path, sandbox: Path) -> None:
    check_sandbox(live_ut2004, sandbox, reuse=False)
    if sandbox.exists():
        shutil.rmtree(sandbox)
    (sandbox / "System").mkdir(parents=True)
    (sandbox / SANDBOX_MARKER).write_text("unrealizer sandbox\n", encoding="utf-8")

    # Match standard UT2004 subdirectories case-insensitively (Linux Steam
    # installs ship lowercase `maps/` while UT2004.ini expects `Maps`).
    # Keep Animations, Textures and KarmaData (ports write their own ragdoll
    # `.ka`) as real local directories populated with
    # per-file symlinks so nothing can write new files through a directory link
    # into the live Steam install.
    existing_dirs = {p.name.lower(): p for p in live_ut2004.iterdir() if p.is_dir()}
    for folder in (
        "Animations",
        "Textures",
        "Sounds",
        "StaticMeshes",
        "KarmaData",
        "Maps",
        "Music",
        "Speech",
        "Help",
        "Web",
        "ForceFeedback",
    ):
        src = existing_dirs.get(folder.lower())
        if src is None:
            continue
        dst = sandbox / folder
        if folder in ("Animations", "Textures", "KarmaData"):
            dst.mkdir(parents=True, exist_ok=True)
            for item in src.iterdir():
                (dst / item.name).symlink_to(item)
        else:
            dst.symlink_to(src)

    # Copy writable config files (`UT2004.ini`, `User.ini`) and skip logs;
    # symlink read-only binaries/packages.
    copy_files = {"ut2004.ini", "user.ini"}
    skip_files = {"ucc.log", "ut2004.log", "soak.log"}
    for item in (live_ut2004 / "System").iterdir():
        low = item.name.lower()
        if low in skip_files:
            continue
        if low in copy_files and item.is_file():
            shutil.copy2(item, sandbox / "System" / item.name)
        else:
            (sandbox / "System" / item.name).symlink_to(item)


def ci_file(folder: Path, name: str) -> Path | None:
    """`folder/name` matched case-insensitively (Steam Linux keeps UT99's
    mixed-case names, e.g. `Soldierskins.utx`, `commandoskins.utx`)."""
    exact = folder / name
    if exact.is_file():
        return exact
    if folder.is_dir():
        for p in folder.iterdir():
            if p.name.lower() == name.lower() and p.is_file():
                return p
    return None


def default_cases() -> list[dict[str, Any]]:
    ut99 = STEAM_COMMON / "Unreal Tournament"
    u2 = STEAM_COMMON / "Unreal II The Awakening"
    ut3 = STEAM_COMMON / "Unreal Tournament 3/UTGame/CookedPC/Characters"
    assets = REPO_ROOT / "test-assets"
    if not assets.is_dir():
        # Worktrees live under <repo>/.worktrees/<name>; check parent repo test-assets.
        alt = REPO_ROOT.parent.parent / "test-assets"
        if alt.is_dir():
            assets = alt

    cases: list[dict[str, Any]] = []
    if (ut99 / "System/BotPack.u").is_file():
        cases.append(
            {
                "label": "UT99 Soldier",
                "name": "UT99SoldierSB",
                "from": "ut99",
                "source": ut99 / "System/BotPack.u",
                "asset": "Soldier",
                "skins": [p for p in [ci_file(ut99 / "Textures", "SoldierSkins.utx")] if p],
                "anim_pkgs": [],
            }
        )
    ps2_male = Path.home() / "Projects/UT99 Characters for UT2004/work/01_extract/ps2_skeletal/src/ut_ps2_male.PSK"
    ps2_male_psa = ps2_male.with_name("ut_ps2_male.PSA")
    soldier_skins = next(
        (p for p in [ut99 / "Textures/Soldierskins.utx", ut99 / "Textures/SoldierSkins.utx"] if p.is_file()),
        None,
    )
    if ps2_male.is_file() and ps2_male_psa.is_file() and soldier_skins is not None:
        cases.append(
            {
                "label": "UT99 PS2 Male",
                "name": "UT99PS2MaleSB",
                "from": "ut99",
                "source": ps2_male,
                "asset": None,
                "skins": [soldier_skins],
                "anim_pkgs": [ps2_male_psa],
            }
        )
    if (assets / "HumanFemaleA.ukx").is_file():
        cases.append(
            {
                "label": "UC1/UE2 Fem",
                "name": "UC1FemSB",
                "from": "uc1",
                "source": assets / "HumanFemaleA.ukx",
                "asset": "MercFemaleA",
                "skins": [],
                "anim_pkgs": [],
            }
        )
    if (assets / "K_Female.ukx").is_file() and (assets / "T_CharacterSkins.utx").is_file():
        cases.append(
            {
                "label": "UC2 Lauren",
                "name": "UC2LaurenSB",
                "from": "uc2",
                "source": assets / "K_Female.ukx",
                "asset": "lauren_body",
                "skins": [assets / "T_CharacterSkins.utx"],
                "anim_pkgs": [],
            }
        )
    if (u2 / "Meshes/Characters/MarineLight/MarineLightBody.gem").is_file():
        cases.append(
            {
                "label": "U2 MarineLight",
                "name": "U2MarineSB",
                "from": "unreal2",
                "source": u2 / "Meshes/Characters/MarineLight/MarineLightBody.gem",
                "asset": None,
                "skins": [u2 / "textures/GlmCharactersT.utx"],
                "anim_pkgs": [u2 / "Meshes/Characters/Biped/ArmorAnims.gem"],
            }
        )
    if (ut3 / "CH_Krall_Cine.upk").is_file() and (ut3 / "CH_AnimKrall.upk").is_file():
        cases.append(
            {
                "label": "UT3 Krall",
                "name": "UT3KrallSB",
                "from": "ut3",
                "source": ut3 / "CH_Krall_Cine.upk",
                "asset": "SK_CH_Krall_Cine_Male01",
                "skins": [],
                "anim_pkgs": [ut3 / "CH_AnimKrall.upk"],
            }
        )
    return cases


def run_port_compile(
    bin_path: Path, sandbox: Path, case: dict[str, Any]
) -> dict[str, Any]:
    cmd = [
        str(bin_path),
        "--json",
        "port-ut2004",
        str(case["source"]),
        "--from",
        case["from"],
        "--name",
        case["name"],
        "--ut2004",
        str(sandbox),
        "--compile",
    ]
    if case.get("asset"):
        cmd += ["--asset", case["asset"]]
    for sk in case.get("skins", []):
        cmd += ["--skins", str(sk)]
    for ap in case.get("anim_pkgs", []):
        cmd += ["--anim-pkg", str(ap)]
    if case.get("head"):
        cmd += ["--head", case["head"]]
    if case.get("keep_source_grip"):
        cmd += ["--keep-source-grip"]
    if case.get("voice"):
        cmd += ["--voice", str(case["voice"])]

    res = subprocess.run(cmd, capture_output=True, text=True, check=False)
    if res.returncode != 0:
        raise RuntimeError(
            f"port-ut2004 failed for {case['name']} (exit {res.returncode}):\n{res.stderr}\n{res.stdout}"
        )
    return json.loads(res.stdout)


def render_contact_sheet(
    bin_path: Path,
    sandbox: Path,
    cases: list[dict[str, Any]],
    out_dir: Path,
) -> Path:
    from PIL import Image, ImageDraw

    poses = [("Idle_Rifle", 0), ("RunF", 4), ("Vehicle_Driving", 0)]
    cell_w, cell_h = 360, 420
    header_h = 34
    out_dir.mkdir(parents=True, exist_ok=True)

    sheet = Image.new(
        "RGB",
        (len(poses) * cell_w, len(cases) * (cell_h + header_h)),
        (18, 20, 26),
    )
    draw = ImageDraw.Draw(sheet)

    for row, case in enumerate(cases):
        pkg_u = sandbox / "System" / f"{case['name']}.u"
        mesh_name = f"{case['name']}Mesh"
        for col, (anim, frame) in enumerate(poses):
            png = out_dir / f"{case['name']}_{anim}.png"
            cmd = [
                str(bin_path),
                "render",
                str(pkg_u),
                "--asset",
                mesh_name,
                "--anim",
                anim,
                "--frame",
                str(frame),
                "--shot",
                "three-quarter",
                "--width",
                str(cell_w),
                "--height",
                str(cell_h),
                "--no-dof",
                "-o",
                str(png),
            ]
            r = subprocess.run(cmd, capture_output=True, text=True, check=False)
            if r.returncode != 0 or not png.is_file():
                # Fallback to bind pose if external MeshAnimation isn't embedded in .u
                cmd_bind = [
                    str(bin_path),
                    "render",
                    str(pkg_u),
                    "--asset",
                    mesh_name,
                    "--shot",
                    "three-quarter",
                    "--width",
                    str(cell_w),
                    "--height",
                    str(cell_h),
                    "--no-dof",
                    "-o",
                    str(png),
                ]
                r2 = subprocess.run(cmd_bind, capture_output=True, text=True, check=False)
                if r2.returncode != 0 or not png.is_file():
                    raise RuntimeError(
                        f"render failed for {case['name']} ({anim}): {r.stderr} / {r2.stderr}"
                    )
                pose_label = f"{anim} (bind fallback)"
            else:
                pose_label = f"{anim} f{frame}"

            x0 = col * cell_w
            y0 = row * (cell_h + header_h)
            draw.rectangle([x0, y0, x0 + cell_w, y0 + header_h], fill=(28, 32, 42))
            draw.text(
                (x0 + 10, y0 + 9),
                f"{case['label']} | {pose_label}",
                fill=(240, 242, 248),
            )
            with Image.open(png) as img:
                sheet.paste(img.convert("RGB").resize((cell_w, cell_h)), (x0, y0 + header_h))

    sheet_path = out_dir / "ut2004_port_contact_sheet.png"
    sheet.save(sheet_path)
    return sheet_path


SOCK_MARKER_UC = """class UnrealizerSockMarker extends Actor;

defaultproperties
{
    DrawType=DT_None
    bHidden=true
    bHardAttach=true
    bCollideActors=false
    bBlockActors=false
    bBlockPlayers=false
    RemoteRole=ROLE_None
}
"""


def run_engine_soak(
    sandbox: Path, display_names: list[str], stock_meshes: list[str] | None = None
) -> dict[str, Any]:
    probe_dir = sandbox / "UnrealizerPortProbe/Classes"
    probe_dir.mkdir(parents=True, exist_ok=True)
    (probe_dir / "UnrealizerSockMarker.uc").write_text(SOCK_MARKER_UC, encoding="utf-8")

    defaults = [f'    TargetCount={len(display_names)}']
    for i, nm in enumerate(display_names):
        defaults.append(f'    Targets({i})="{nm}"')
    stock_meshes = sorted(set(m for m in (stock_meshes or []) if m))[:8]
    defaults.append(f"    StockCount={len(stock_meshes)}")
    for i, m in enumerate(stock_meshes):
        defaults.append(f'    StockMeshes({i})="{m}"')
    uc = PROBE_UC_TEMPLATE.replace("__TARGET_DEFAULTS__", "\n".join(defaults))
    (probe_dir / "UnrealizerPortProbe.uc").write_text(uc, encoding="utf-8")

    ini_path = sandbox / "System/UT2004.ini"
    ini_text = ini_path.read_text(encoding="latin-1")
    if "EditPackages=UnrealizerPortProbe" not in ini_text:
        if "EditPackages=OnslaughtBP" in ini_text:
            ini_text = ini_text.replace(
                "EditPackages=OnslaughtBP",
                "EditPackages=OnslaughtBP\nEditPackages=UnrealizerPortProbe",
                1,
            )
        elif "[Editor.EditorEngine]" in ini_text:
            ini_text = ini_text.replace(
                "[Editor.EditorEngine]",
                "[Editor.EditorEngine]\nEditPackages=UnrealizerPortProbe",
                1,
            )
        else:
            raise RuntimeError("Could not locate [Editor.EditorEngine] in sandbox UT2004.ini")
        ini_path.write_text(ini_text, encoding="latin-1")

    env = os.environ.copy()
    env.setdefault("WINEDEBUG", "-all")

    # 1. Compile the probe mutator inside the sandbox (fresh: ucc make skips
    # packages whose .u already exists).
    (sandbox / "System/UnrealizerPortProbe.u").unlink(missing_ok=True)
    mk = subprocess.run(
        ["wine", "UCC.exe", "make"],
        cwd=sandbox / "System",
        env=env,
        capture_output=True,
        text=True,
        timeout=120,
    )
    if not (sandbox / "System/UnrealizerPortProbe.u").is_file():
        raise RuntimeError(
            f"Failed to compile UnrealizerPortProbe.u:\n{mk.stdout}\n{mk.stderr}"
        )

    # 2. Boot real retail-3369 UT2004 dedicated server headlessly in sandbox.
    soak_log = sandbox / "System/soak.log"
    if soak_log.exists():
        soak_log.unlink()
    with subprocess.Popen(
        [
            "wine",
            "UCC.exe",
            "server",
            "DM-Rankin?game=XGame.xDeathMatch?Mutator=UnrealizerPortProbe.UnrealizerPortProbe",
            "-nohomedir",
            "-log=soak.log",
        ],
        cwd=sandbox / "System",
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    ) as srv:
        try:
            stdout, _ = srv.communicate(timeout=90)
        except BaseException as exc:  # Ctrl-C does not reach the server's own session
            try:
                os.killpg(srv.pid, signal.SIGKILL)
            except ProcessLookupError:
                # Server process group already exited before the kill signal arrived.
                pass
            if isinstance(exc, subprocess.TimeoutExpired):
                raise RuntimeError("UT2004 soak server timed out after 90s") from exc
            raise
    log_text = soak_log.read_text(encoding="latin-1", errors="replace") if soak_log.is_file() else stdout

    passes = [l.strip() for l in log_text.splitlines() if "[UPORT_SOAK] PASS " in l]
    fails = [l.strip() for l in log_text.splitlines() if "[UPORT_SOAK] FAIL " in l]
    verdict_lines = [l.strip() for l in log_text.splitlines() if "[UPORT_SOAK] VERDICT=" in l]
    verdict = verdict_lines[-1] if verdict_lines else "MISSING"

    bad_log_lines = [
        l.strip()
        for l in log_text.splitlines()
        if any(tok in l for tok in ("Critical:", "Failed loading", "Accessed None"))
        and any(nm in l for nm in display_names)
    ]

    return {
        "verdict": verdict,
        "passes": passes,
        "fails": fails,
        "bad_log_lines": bad_log_lines,
        "sockets": [l.split("[UPORT_SOCK] ", 1)[1].strip() for l in log_text.splitlines() if "[UPORT_SOCK] " in l],
        "socket_attachments": [
            l.split("[UPORT_SOCKA] ", 1)[1].strip() for l in log_text.splitlines() if "[UPORT_SOCKA] " in l
        ],
        "fx": [l.split("[UPORT_FX] ", 1)[1].strip() for l in log_text.splitlines() if "[UPORT_FX] " in l],
        "fx_jump": [l.split("[UPORT_FXJUMP] ", 1)[1].strip() for l in log_text.splitlines() if "[UPORT_FXJUMP] " in l],
        "voices": [l.split("[UPORT_VOICE] ", 1)[1].strip() for l in log_text.splitlines() if "[UPORT_VOICE] " in l],
        "stock_bones": [l.split("[UPORT_BONE] ", 1)[1].strip() for l in log_text.splitlines() if "[UPORT_BONE] " in l],
        "soak_log_tail": log_text.splitlines()[-25:],
    }


def ut99_roster_cases() -> list[dict[str, Any]]:
    ut99 = STEAM_COMMON / "Unreal Tournament"
    if not (ut99 / "System/BotPack.u").is_file():
        return []
    cases = []
    for asset in ("SGirl", "Commando", "FCommando", "Boss"):
        skins = ci_file(ut99 / "Textures", f"{asset}Skins.utx")
        cases.append(
            {
                "label": f"UT99 {asset}",
                "name": f"UT99{asset}SB",
                "from": "ut99",
                "source": ut99 / "System/BotPack.u",
                "asset": asset,
                "skins": [skins] if skins else [],
                "anim_pkgs": [],
            }
        )
    return cases


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--bin", default=None, help="Path to unrealizer binary")
    ap.add_argument("--ut2004", type=Path, default=LIVE_UT2004_DEFAULT)
    ap.add_argument(
        "--sandbox",
        type=Path,
        default=Path(tempfile.gettempdir()) / "unrealizer_ut2004_matrix_sb",
    )
    ap.add_argument(
        "--render-out",
        type=Path,
        default=Path(tempfile.gettempdir()) / "unrealizer_ut2004_matrix_renders",
    )
    ap.add_argument("--keep-sandbox", action="store_true")
    ap.add_argument(
        "--voices",
        type=Path,
        help="Folder of voice specs (scripts/port_voice_spec.py); <name>.json gives that port its own voice",
    )
    ap.add_argument(
        "--ut99-roster",
        action="store_true",
        help="Also port the PC UT99 SGirl, Commando, FCommando and Boss meshes",
    )
    ap.add_argument(
        "--cases-json",
        type=Path,
        help="JSON list of extra cases (label, name, from, source, asset, head, keep_source_grip, skins, anim_pkgs)",
    )
    ap.add_argument(
        "--only-extra",
        action="store_true",
        help="Run only the --cases-json cases (skip the built-in matrix)",
    )
    ap.add_argument(
        "--soak-only",
        action="store_true",
        help="Re-run only the live soak on the kept sandbox, using the cases in the last matrix_report.json",
    )
    args = ap.parse_args()

    if args.soak_only:
        check_sandbox(args.ut2004, args.sandbox, reuse=True)
        report_path = args.render_out / "matrix_report.json"
        summary = json.loads(report_path.read_text(encoding="utf-8"))
        soak = run_engine_soak(
            args.sandbox,
            [c["display_name"] for c in summary["cases"]],
            [c.get("stock_baseline") for c in summary["cases"]],
        )
        summary["engine_soak"] = soak
        report_path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
        print(f"      {soak['verdict']}")
        print(f"Report saved -> {report_path}")
        return 0 if "VERDICT=PASS" in soak["verdict"] else 1

    bin_path = find_unrealizer_bin(args.bin)
    cases = [] if args.only_extra else default_cases()
    if args.ut99_roster and not args.only_extra:
        cases += ut99_roster_cases()
    if args.cases_json:
        cases += json.loads(args.cases_json.read_text(encoding="utf-8"))
    if not cases:
        raise SystemExit("No test character assets found on this machine.")
    if args.voices:
        for c in cases:
            v = args.voices / f"{c['name']}.json"
            if v.is_file():
                c["voice"] = v

    make_sandbox(args.ut2004, args.sandbox)
    summary: dict[str, Any] = {"cases": [], "contact_sheet": None, "engine_soak": None}

    try:
        display_names = []
        for case in cases:
            print(f"[1/3] Porting & compiling {case['label']} ({case['name']})...", flush=True)
            res = run_port_compile(bin_path, args.sandbox, case)
            display_names.append(res["display_name"])
            pv = (res.get("compile") or {}).get("post_compile_verification") or {}
            checks = {c["name"]: (c["status"], c["summary"]) for c in pv.get("checks", [])}
            summary["cases"].append(
                {
                    "label": case["label"],
                    "display_name": res["display_name"],
                    "package_name": res.get("package_name"),
                    "stock_baseline": res.get("stock_baseline"),
                    "team_skins": [t.get("method") for t in res.get("team_skins", [])],
                    "compile_ok": bool((res.get("compile") or {}).get("success")),
                    "checks": checks,
                }
            )
            for cname, (st, text) in checks.items():
                print(f"      [{st.upper():<4}] {cname:<20} {text}")

        print("[2/3] Rendering compiled .u contact sheet...", flush=True)
        sheet = render_contact_sheet(bin_path, args.sandbox, cases, args.render_out)
        summary["contact_sheet"] = str(sheet)
        print(f"      Contact sheet saved -> {sheet}")

        print("[3/3] Running live retail-3369 UT2004 engine soak test...", flush=True)
        soak = run_engine_soak(
            args.sandbox,
            display_names,
            [c.get("stock_baseline") for c in summary["cases"]],
        )
        summary["engine_soak"] = soak
        for line in soak["passes"]:
            print(f"      {line}")
        for line in soak["fails"]:
            print(f"      {line}")
        print(f"      {soak['verdict']}")
        if soak["bad_log_lines"]:
            print("      BAD LOG LINES:", soak["bad_log_lines"])
    finally:
        if not args.keep_sandbox and args.sandbox.exists() and (args.sandbox / SANDBOX_MARKER).is_file():
            shutil.rmtree(args.sandbox)

    report_path = args.render_out / "matrix_report.json"
    report_path.write_text(json.dumps(summary, indent=2), encoding="utf-8")
    print(f"Report saved -> {report_path}")

    ok = (
        all(c["compile_ok"] for c in summary["cases"])
        and summary["engine_soak"] is not None
        and "VERDICT=PASS" in summary["engine_soak"]["verdict"]
        and not summary["engine_soak"]["bad_log_lines"]
    )
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
