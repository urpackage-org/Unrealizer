#!/usr/bin/env python3
"""Make every character effect happen in a real UT2004 client and check it.

  python3 scripts/verify_ut2004_fx_client.py [--names UC2LaurenSB,UC2RaidenSB,...] [--out DIR]

Runs after `verify_ut2004_sandbox_matrix.py --voices ... --keep-sandbox`. The
dedicated-server soak cannot see effects: character effect code (UC2 double-
jump bursts, breath, Raiden's lightning body; UT3 footstep rhythm and FX
controller) only spawns on machines that draw, so this runs the OldUnreal
3374 Linux client (`ut2004-bin`) on a private Xvfb display:

  - run sandbox `/tmp/unrealizer_ut2004_fx_run`: per-file links to the 3374
    install, plus the matrix sandbox's ports and the packs' packages it uses;
  - probe mutator `UnrealizerFxProbe` (compiled with the matrix sandbox's
    retail UCC) spawns each port, then logs and photographs: effect helpers
    after Setup, a real double jump (`xPawn.DoDoubleJump`), the spawn-in
    effect (`PlayTeleportEffect`), footstep sounds, gibs (`ChunkUp`) and a
    death (`Died`), each with the actors it spawned.

Writes <out>/fx_report.json, <out>/UT2004.log and screenshots. Never touches
the live install or ~/Games/ut2004-3374 (links only; ini files are copies).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

HOME = Path.home()
CLIENT = HOME / "Games/ut2004-3374"
LIVE = HOME / ".local/share/Steam/steamapps/common/Unreal Tournament 2004"
MATRIX_SB = Path("/tmp/unrealizer_ut2004_matrix_sb")
RUN_SB = Path("/tmp/unrealizer_ut2004_fx_run")
MAP = "DM-Antalus"
DIRS = ["Animations", "Textures", "Sounds", "StaticMeshes", "Maps", "Music", "KarmaData", "Speech",
        "ForceFeedback", "Help", "Web", "Prefabs"]

PROBE = r'''class UnrealizerFxProbe extends Mutator;

var array<string> Targets;
var array<xPawn> Pawns;
var int Phase, Shot;
var PlayerController PC;
var int GibsBefore, GibParity;
var string PendingShot;
var int ShotOf, Orbit, Views;
var float Span[16];
var vector DeathLoc[16];
var class<DamageType> DeathType;

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(3.0, false);
}

function string Pose(Pawn P)
{
    local vector Pel;
    Pel = P.GetBoneCoords('Bip01 Pelvis').Origin;
    if (Pel == vect(0,0,0))
        return "";
    return " pose head=" $ (P.GetBoneCoords('Bip01 Head').Origin - Pel)
        $ " lfoot=" $ (P.GetBoneCoords('Bip01 L Foot').Origin - Pel)
        $ " rfoot=" $ (P.GetBoneCoords('Bip01 R Foot').Origin - Pel)
        $ " lhand=" $ (P.GetBoneCoords('Bip01 L Hand').Origin - Pel)
        $ " lelbow=" $ (P.GetBoneCoords('Bip01 L Forearm').Origin - Pel)
        $ " lknee=" $ (P.GetBoneCoords('Bip01 L Calf').Origin - Pel);
}

function string Kids(xPawn P)
{
    local Actor A;
    local string S;
    foreach P.ChildActors(class'Actor', A)
        if (!A.bDeleteMe && A != P)
            S = S $ string(A.Class) $ ";";
    foreach DynamicActors(class'Actor', A)
        if (!A.bDeleteMe && A.Base == P && A.Owner != P && A != P)
            S = S $ string(A.Class) $ "@;";
    return S;
}

function int CountClass(class<Actor> C)
{
    local Actor A;
    local int N;
    foreach DynamicActors(C, A)
        if (!A.bDeleteMe)
            N++;
    return N;
}

function string Emitters(xPawn P, float Radius)
{
    local Emitter E;
    local string S;
    foreach DynamicActors(class'Emitter', E)
        if (!E.bDeleteMe && (E.Owner == P || E.Base == P
            || (E.Owner == None && VSize(E.Location - P.Location) < Radius)))
            S = S $ string(E.Class) $ ";";
    return S;
}

// Effect actors on P that drew a frame lately (Actor.LastRenderTime).
function string Drawn(xPawn P)
{
    local Actor A;
    local string S;
    foreach DynamicActors(class'Actor', A)
        if (!A.bDeleteMe && A.Owner == P && A.DrawType == DT_Mesh)
            S = S $ string(A.Class.Name) $ "(mesh=" $ A.Mesh $ " hidden=" $ A.bHidden
                $ " scale=" $ A.DrawScale $ "/" $ P.DrawScale
                $ " drawn=" $ (Level.TimeSeconds - A.LastRenderTime < 0.25) $ ");";
    return S;
}

function Look(xPawn P, string Name)
{
    local rotator R;
    // Bring the port in front of the player's camera, facing it.
    R = PC.Rotation;
    R.Pitch = 0;
    P.SetPhysics(PHYS_None);
    P.SetCollision(false, false, false);
    P.SetLocation(PC.Pawn.Location + vector(R) * 150 + (vect(0, 0, 1) cross vector(R)) * 60 * ((Shot % 2) * 2 - 1));
    P.SetRotation(R + rot(0, 32768, 0));
    PC.SetRotation(R);
    PC.ClientSetRotation(R);
    if (PC.Pawn.Weapon != None)
        PC.Pawn.Weapon.bHidden = true;
    PendingShot = Name;
}

function TakeShot()
{
    if (PendingShot == "")
        return;
    Log("[UFX] SHOT " $ Shot $ " " $ PendingShot);
    Shot++;
    PC.ConsoleCommand("shot");
    PendingShot = "";
}

function Timer()
{
    local array<xUtil.PlayerRecord> Recs;
    local xUtil.PlayerRecord R;
    local xPawn P;
    local int i, j;
    local vector Loc;
    local rotator Rot;

    PC = Level.GetLocalPlayerController();
    if (PC == None || PC.Pawn == None)
    {
        SetTimer(1.0, false);
        return;
    }
    // A shot set up last step: the camera has moved and drawn a frame since.
    if (PendingShot != "")
    {
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None && InStr(Caps(Targets[i]), "RAIDEN") >= 0)
                Log("[UFX] DRAWN who=" $ Targets[i] $ " " $ Drawn(Pawns[i]));
        TakeShot();
        SetTimer(0.3, false);
        return;
    }
    // From phase 10: one death at a time (UT2004 keeps 4 ragdolls and drops
    // the oldest), checked and photographed close up 2.5 s later.
    if (Phase >= 10 && (Phase % 2) == 0)
    {
        if (Phase == 10)
            Log("[UFX] GIBS spawned=" $ (CountClass(class'Gib') - GibsBefore));
        ShotOf = -1;
        for (i = 0; i < Pawns.Length && ShotOf < 0; i++)
            if (Pawns[i] != None && !Pawns[i].bDeleteMe && Pawns[i].Health > 0)
            {
                Log("[UFX] DIE who=" $ Targets[i] $ " ragdoll=" $ Pawns[i].RagdollOverride $ Pose(Pawns[i]));
                Span[i] = VSize(Pawns[i].GetBoneCoords(Pawns[i].HeadBone).Origin - Pawns[i].GetBoneCoords(Pawns[i].RootBone).Origin);
                DeathLoc[i] = Pawns[i].Location;
                ShotOf = i;
                // Watch it from behind: a dying body nobody sees is removed.
                PC.SetViewTarget(Pawns[i]);
                PC.ClientSetViewTarget(Pawns[i]);
                PC.bBehindView = true;
                PC.ClientSetBehindView(true);
                Pawns[i].Died(None, DeathType, Pawns[i].Location);
            }
        if (ShotOf < 0)
        {
            Log("[UFX] DONE");
            return;
        }
        Phase++;
        SetTimer(2.5, false);
        return;
    }
    if (Phase >= 10)
    {
        i = ShotOf;
        if (Pawns[i] == None || Pawns[i].bDeleteMe)
            Log("[UFX] DEATH who=" $ Targets[i] $ " gone");
        else if (Orbit > 0)
        {
            // Extra close-ups: both sides across the body, then from above.
            // A body at rest de-resolves 3.5 s later; hold it for the photos.
            Pawns[i].LifeSpan = 20;
            Rot = rotator(Pawns[i].GetBoneCoords('Bip01 Head').Origin - Pawns[i].GetBoneCoords('Bip01 Pelvis').Origin);
            Rot.Pitch = -3000;
            Rot.Roll = 0;
            if (Orbit == 1)
                Rot.Yaw += 16384;
            else if (Orbit == 2)
                Rot.Yaw -= 16384;
            else
                Rot.Pitch = -15000;
            PC.SetRotation(Rot);
            PC.ClientSetRotation(Rot);
            PC.CameraDist = 3.5;
            PendingShot = "ragdoll_" $ Targets[i] $ "_view" $ Orbit;
        }
        else
        {
            Log("[UFX] DEATH who=" $ Targets[i] $ " state=" $ Pawns[i].GetStateName()
                $ " ragdoll=" $ (Pawns[i].Physics == PHYS_KarmaRagdoll)
                $ " span=" $ Span[i] $ " now=" $ VSize(Pawns[i].GetBoneCoords(Pawns[i].HeadBone).Origin - Pawns[i].GetBoneCoords(Pawns[i].RootBone).Origin)
                $ " moved=" $ VSize(Pawns[i].Location - DeathLoc[i])
                $ " kids=" $ Kids(Pawns[i]) $ Pose(Pawns[i]));
            PendingShot = "ragdoll_" $ Targets[i];
            if (Views > 1)
                Pawns[i].LifeSpan = 20;
        }
        Orbit++;
        if (Orbit >= Views || Pawns[i] == None || Pawns[i].bDeleteMe)
        {
            Orbit = 0;
            PC.CameraDist = PC.default.CameraDist;
            Phase++;
        }
        SetTimer(0.6, false);
        return;
    }
    switch (Phase)
    {
    case 0:
        class'xUtil'.static.GetPlayerList(Recs);
        for (i = 0; i < Targets.Length; i++)
        {
            P = None;
            for (j = 0; j < Recs.Length; j++)
                if (Recs[j].DefaultName ~= Targets[i])
                {
                    R = Recs[j];
                    Loc = PC.Pawn.Location + vector(PC.Pawn.Rotation) * (400 + 130 * (i / 6)) + vect(0, 1, 0) * 110 * (i % 6 - 3) + vect(0, 0, 40);
                    P = Spawn(class'xPawn',,, Loc, PC.Pawn.Rotation + rot(0, 32768, 0));
                    if (P == None)
                        P = Spawn(class'xPawn',,, PC.Pawn.Location + vect(0, 0, 300) + vect(0, 1, 0) * 140 * i);
                    if (P != None)
                        P.Setup(R, true);
                    break;
                }
            Pawns[i] = P;
            Log("[UFX] SPAWN who=" $ Targets[i] $ " ok=" $ (P != None) $ " species=" $ R.Species);
        }
        break;
    case 1:
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None)
                Log("[UFX] SETUP who=" $ Targets[i] $ " gib=" $ Pawns[i].GibGroupClass
                    $ " step0=" $ Pawns[i].SoundFootsteps[0] $ " step3=" $ Pawns[i].SoundFootsteps[3]
                    $ " rag=" $ Pawns[i].RagImpactSounds.Length $ " trans0=" $ Pawns[i].TransEffects[0]
                    $ " sg=" $ Pawns[i].SoundGroupClass $ " kids=" $ Kids(Pawns[i]));
        break;
    case 2: case 3: case 4: case 5:
        // Raiden's lightning shell: alternate between every Raiden spawned
        // (the port, and the release pack's for comparison when named).
        j = 0;
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None && InStr(Caps(Targets[i]), "RAIDEN") >= 0)
                j++;
        if (j > 0)
        {
            j = Phase % j;
            for (i = 0; i < Pawns.Length; i++)
                if (Pawns[i] != None && InStr(Caps(Targets[i]), "RAIDEN") >= 0 && j-- == 0)
                {
                    Log("[UFX] RAIDEN who=" $ Targets[i] $ " kids=" $ Kids(Pawns[i]));
                    Look(Pawns[i], "raiden_" $ Targets[i] $ "_" $ Phase);
                }
        }
        break;
    case 6:
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None)
            {
                Pawns[i].SetPhysics(PHYS_Falling);
                j = Pawns[i].MultiJumpRemaining;
                Pawns[i].DoDoubleJump(false);
                if (Pawns[i].MultiJumpRemaining == j)
                    Pawns[i].MultiJumpRemaining = j - 1;
            }
        break;
    case 7:
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None)
            {
                Log("[UFX] DOUBLEJUMP who=" $ Targets[i] $ " emitters=" $ Emitters(Pawns[i], 60) $ " kids=" $ Kids(Pawns[i]));
                if (InStr(Caps(Targets[i]), "RAIDEN") >= 0)
                    Look(Pawns[i], "doublejump_" $ Targets[i]);
            }
        break;
    case 8:
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None)
            {
                Pawns[i].SetPhysics(PHYS_None);
                Pawns[i].PlayTeleportEffect(true, true);
                Pawns[i].FootStepping(0);
            }
        break;
    case 9:
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None)
                Log("[UFX] SPAWNIN who=" $ Targets[i] $ " emitters=" $ Emitters(Pawns[i], 60));
        GibsBefore = CountClass(class'Gib');
        for (i = 0; i < Pawns.Length; i++)
            if (Pawns[i] != None && (i % 2) == GibParity)
                Pawns[i].ChunkUp(Pawns[i].Rotation, 1.0);
        break;
    }
    Phase++;
    SetTimer(0.6, false);
}

defaultproperties
{
    ShotOf=-1
__TARGETS__
}
'''


BOT_PROBE = r'''class UnrealizerFxProbe extends Mutator;

// --bots: a team match of bots playing as the ports. The local player
// spectates; the camera follows each bot in turn and photographs it.
var array<string> Targets;
var int GibParity, Views;
var PlayerController PC;
var int Step, Cam, Shot, Round;
var bool bShotPending;

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(4.0, false);
}

function Bot NthBot(int n)
{
    local Controller C;
    local int i;
    for (C = Level.ControllerList; C != None; C = C.NextController)
        if (Bot(C) != None && C.Pawn != None)
        {
            if (i == n)
                return Bot(C);
            i++;
        }
    return None;
}

function int CountBots()
{
    local Controller C;
    local int i;
    for (C = Level.ControllerList; C != None; C = C.NextController)
        if (Bot(C) != None)
            i++;
    return i;
}

function LogBots(string Tag)
{
    local Controller C;
    local string W;
    for (C = Level.ControllerList; C != None; C = C.NextController)
        if (Bot(C) != None)
        {
            W = "none";
            if (C.Pawn != None && C.Pawn.Weapon != None)
                W = string(C.Pawn.Weapon.Class.Name);
            Log("[UFX] " $ Tag $ " who=" $ C.PlayerReplicationInfo.CharacterName $ " team="
                $ C.GetTeamNum() $ " kills=" $ C.PlayerReplicationInfo.Kills
                $ " deaths=" $ int(C.PlayerReplicationInfo.Deaths) $ " alive=" $ (C.Pawn != None)
                $ " weapon=" $ W $ " state=" $ C.GetStateName());
        }
}

function Timer()
{
    local int i;
    local Bot B;
    local name Seq;
    local float Frame, Rate;
    if (Step == 0)
    {
        PC = Level.GetLocalPlayerController();
        for (i = 0; i < Targets.Length; i++)
            DeathMatch(Level.Game).AddBot(Targets[i]);
        Log("[UFX] ADDED " $ CountBots());
        Step = 1;
        SetTimer(1.5, true);
        return;
    }
    Step++;
    if (bShotPending)
    {
        Log("[UFX] SHOT " $ Shot);
        Shot++;
        PC.ConsoleCommand("shot");
        bShotPending = false;
        return;
    }
    // Let them play for a while before the first photo.
    if (Step < 12)
        return;
    if (Cam >= CountBots())
    {
        Cam = 0;
        Round++;
        LogBots("ROUND" $ Round);
        if (Round >= Views)
        {
            Log("[UFX] DONE");
            SetTimer(0, false);
            return;
        }
    }
    B = NthBot(Cam);
    Cam++;
    if (B == None)
        return;
    PC.SetViewTarget(B.Pawn);
    PC.bBehindView = true;
    PC.ClientSetViewTarget(B.Pawn);
    PC.ClientSetBehindView(true);
    B.Pawn.GetAnimParams(0, Seq, Frame, Rate);
    Log("[UFX] VIEW " $ Shot $ " who=" $ B.PlayerReplicationInfo.CharacterName $ " team=" $ B.GetTeamNum()
        $ " weapon=" $ B.Pawn.Weapon.Class.Name $ " speed=" $ int(VSize(B.Pawn.Velocity))
        $ " phys=" $ B.Pawn.Physics $ " anim=" $ Seq);
    bShotPending = true;
}

defaultproperties
{
__TARGETS__
}
'''


def link_tree(src: Path, dst: Path) -> None:
    dst.mkdir(parents=True, exist_ok=True)
    if not src.is_dir():
        return
    for p in src.iterdir():
        q = dst / p.name
        if q.exists() or q.is_symlink():
            continue
        q.symlink_to(p.resolve() if p.is_symlink() else p)


def build_run_sandbox() -> None:
    if RUN_SB.exists():
        shutil.rmtree(RUN_SB)
    RUN_SB.mkdir()
    # System: the 3374 client first (binaries, stock .u), then anything the
    # matrix sandbox has that the client lacks (packs and ports).
    # Copied, not linked: the client finds its folders (and writes its log,
    # ini and cdkey) next to the real path of its binary.
    shutil.copytree(CLIENT / "System", RUN_SB / "System", symlinks=False,
                    ignore=shutil.ignore_patterns("UT2004.log", "cdkey"))
    link_tree(MATRIX_SB / "System", RUN_SB / "System")
    for d in DIRS:
        link_tree(CLIENT / d, RUN_SB / d)
        link_tree(MATRIX_SB / d, RUN_SB / d)


def compile_probe(names: list[str], gib_parity: int = 0, views: int = 1, src: str = PROBE,
                  death: str = "XWeapons.DamTypeShockBeam") -> None:
    d = MATRIX_SB / "UnrealizerFxProbe/Classes"
    d.mkdir(parents=True, exist_ok=True)
    targets = "\n".join(f'    Targets({i})="{n}"' for i, n in enumerate(names))
    (d / "UnrealizerFxProbe.uc").write_text(src.replace("__TARGETS__", targets + f"\n    GibParity={gib_parity}\n    Views={views}"
                    + (f"\n    DeathType=Class'{death}'" if src is PROBE else "")))
    ini = MATRIX_SB / "System/UT2004.ini"
    lines = [l for l in ini.read_text(encoding="latin-1").splitlines() if l.strip() != "EditPackages=UnrealizerFxProbe"]
    last = max(i for i, l in enumerate(lines) if l.startswith("EditPackages="))
    lines.insert(last + 1, "EditPackages=UnrealizerFxProbe")
    ini.write_text("\r\n".join(lines) + "\r\n", encoding="latin-1")
    out = MATRIX_SB / "System/UnrealizerFxProbe.u"
    out.unlink(missing_ok=True)
    env = dict(os.environ, WINEDEBUG="-all")
    r = subprocess.run(["wine", "UCC.exe", "make"], cwd=MATRIX_SB / "System", env=env,
                       capture_output=True, text=True, timeout=300)
    if not out.is_file():
        log = (MATRIX_SB / "System/UCC.log").read_text(errors="replace")
        raise SystemExit("probe compile failed:\n" + "\n".join(l for l in log.splitlines() if "Error" in l)[:2000])
    for sb in (RUN_SB, WIN_SB):
        q = sb / "System/UnrealizerFxProbe.u"
        if not q.parent.is_dir():
            continue
        if q.exists() or q.is_symlink():
            q.unlink()
        shutil.copy2(out, q)


WIN_SB = Path("/tmp/unrealizer_ut2004_fx_win")


def build_win_sandbox() -> None:
    """The retail Windows client (`UT2004.exe`, D3D under wine), as players
    run it (Steam/Proton). It culls back faces where the 3374 GL client draws
    some meshes from both sides, so an inside-out mesh shows here."""
    if WIN_SB.exists():
        shutil.rmtree(WIN_SB)
    (WIN_SB / "System").mkdir(parents=True)
    for q in (MATRIX_SB / "System").iterdir():
        if q.name in ("UT2004.log", "UCC.log") or q.suffix.lower() == ".log":
            continue
        dst = WIN_SB / "System" / q.name
        # Anything the client writes (ini, its own binaries' state) is a copy,
        # so nothing reaches the install the sandbox links to.
        if q.suffix.lower() in (".ini", ".exe", ".dll"):
            shutil.copy2(q.resolve(), dst)
        else:
            dst.symlink_to(q.resolve() if q.is_symlink() else q)
    ini = WIN_SB / "System/UT2004.ini"
    t = ini.read_text(encoding="latin-1")
    t = re.sub(r"(?m)^StartupFullscreen=.*$", "StartupFullscreen=False", t)
    t = re.sub(r"(?m)^WindowedViewportX=.*$", "WindowedViewportX=1280", t)
    t = re.sub(r"(?m)^WindowedViewportY=.*$", "WindowedViewportY=720", t)
    ini.write_text(t, encoding="latin-1")
    for d in DIRS:
        link_tree(MATRIX_SB / d, WIN_SB / d)


def run_win_client(disp: str, timeout_s: int, opts: str) -> str:
    sys_dir = WIN_SB / "System"
    shots = WIN_SB / "ScreenShots"
    shutil.rmtree(shots, ignore_errors=True)
    shots.mkdir()
    log = sys_dir / "UT2004.log"
    url = f"{MAP}?Mutator=UnrealizerFxProbe.UnrealizerFxProbe?quickstart=1?numplay=1{opts}"
    env = dict(os.environ, DISPLAY=disp, WINEDEBUG="-all")
    env.pop("WAYLAND_DISPLAY", None)
    with (sys_dir / "UT2004_client.out").open("wb") as sink:
        proc = subprocess.Popen(["wine", "UT2004.exe", url, "-windowed", "-nosound"],
                                cwd=sys_dir, env=env, stdout=sink, stderr=subprocess.STDOUT,
                                start_new_session=True)
    try:
        end = time.time() + timeout_s
        while time.time() < end and proc.poll() is None:
            if log.is_file() and "[UFX] DONE" in log.read_text(errors="replace"):
                time.sleep(2)
                break
            time.sleep(1)
    finally:
        if proc.poll() is None:
            os.killpg(proc.pid, 15)
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, 9)
    return log.read_text(errors="replace") if log.is_file() else ""


def start_xvfb() -> tuple[subprocess.Popen, str]:
    for n in range(140, 180):
        if Path(f"/tmp/.X11-unix/X{n}").exists() or Path(f"/tmp/.X{n}-lock").exists():
            continue
        disp = f":{n}"
        x = subprocess.Popen(["Xvfb", disp, "-screen", "0", "1280x720x24", "-ac"],
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        env = dict(os.environ, DISPLAY=disp)
        for _ in range(40):
            if x.poll() is not None:
                break
            if subprocess.run(["xdpyinfo"], env=env, capture_output=True).returncode == 0:
                return x, disp
            time.sleep(0.25)
        x.kill()
    raise SystemExit("no Xvfb display")


def run_client(disp: str, timeout_s: int = 480,
               opts: str = "?Game=XGame.xDeathMatch?NumBots=0?MinPlayers=1?bAutoNumBots=false") -> str:
    sys_dir = RUN_SB / "System"
    shots = RUN_SB / "ScreenShots"
    shutil.rmtree(shots, ignore_errors=True)
    shots.mkdir()
    log = sys_dir / "UT2004.log"
    if log.exists() or log.is_symlink():
        log.unlink()
    url = f"{MAP}?Mutator=UnrealizerFxProbe.UnrealizerFxProbe?quickstart=1?numplay=1{opts}"
    env = dict(os.environ, DISPLAY=disp, SDL_VIDEODRIVER="x11")
    env.pop("WAYLAND_DISPLAY", None)
    with (sys_dir / "UT2004_client.out").open("wb") as sink:
        proc = subprocess.Popen(["./ut2004-bin", url, "-windowed", "-nohomedir", "-nosound"],
                                cwd=sys_dir, env=env, stdout=sink, stderr=subprocess.STDOUT,
                                start_new_session=True)
    try:
        end = time.time() + timeout_s
        while time.time() < end and proc.poll() is None:
            if log.is_file() and "[UFX] DONE" in log.read_text(errors="replace"):
                time.sleep(2)
                break
            time.sleep(1)
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
    return log.read_text(errors="replace") if log.is_file() else ""


def main() -> int:
    global MATRIX_SB
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--names", default="")
    ap.add_argument("--gib-odd", action="store_true",
                    help="gib the odd-numbered ports and kill the even ones (second pass)")
    ap.add_argument("--orbit", action="store_true",
                    help="three extra close-ups of each ragdoll (both sides, above)")
    ap.add_argument("--death", default="XWeapons.DamTypeShockBeam",
                    help="damage type of the probe's kills (XWeapons.DamTypeLinkShaft skeletizes)")
    ap.add_argument("--bots", type=int, default=0, metavar="ROUNDS",
                    help="instead: a team match of bots playing as the ports; photograph each bot ROUNDS times")
    ap.add_argument("--windows", action="store_true",
                    help="run the retail Windows client (D3D under wine) instead of the 3374 GL client")
    ap.add_argument("--out", type=Path, default=Path("/tmp/unrealizer_ut2004_fx_client"))
    ap.add_argument("--sandbox", type=Path, default=Path("/tmp/unrealizer_ut2004_matrix_sb"),
                    help="UT2004 sandbox holding the compiled ports (e.g. a port_roster --ut2004 folder)")
    a = ap.parse_args()
    MATRIX_SB = a.sandbox
    if not (MATRIX_SB / "System").is_dir():
        raise SystemExit(f"run verify_ut2004_sandbox_matrix.py --keep-sandbox first ({MATRIX_SB})")
    names = [n for n in a.names.split(",") if n] or sorted(
        p.stem for p in (MATRIX_SB / "System").glob("*SB.upl"))
    build_run_sandbox()
    if a.windows:
        build_win_sandbox()
    if a.bots:
        compile_probe(names, 0, a.bots, BOT_PROBE)
    else:
        compile_probe(names, 1 if a.gib_odd else 0, 4 if a.orbit else 1, death=a.death)
    x, disp = start_xvfb()
    try:
        bot_opts = ("?Game=XGame.xTeamGame?SpectatorOnly=1?NumBots=0?MinPlayers=0"
                    "?bAutoNumBots=false?GoalScore=0?TimeLimit=0")
        if a.windows:
            log = run_win_client(disp, 900, bot_opts if a.bots else
                                 "?Game=XGame.xDeathMatch?NumBots=0?MinPlayers=1?bAutoNumBots=false")
        else:
            log = run_client(disp, 600, bot_opts) if a.bots else run_client(disp)
    finally:
        # SIGTERM so Xvfb removes its /tmp/.X<n>-lock (SIGKILL leaves it and
        # the display range fills up over many runs).
        x.terminate()
        x.wait(10)
    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "UT2004.log").write_text(log)
    shots = sorted(((WIN_SB if a.windows else RUN_SB) / "ScreenShots").glob("*"))
    for s in shots:
        shutil.copy2(s, a.out / s.name)
    lines = [l.split("[UFX] ", 1)[1].strip() for l in log.splitlines() if "[UFX] " in l]
    bad = [l for l in log.splitlines() if re.search(r"Accessed None|Critical:|Failed to load", l)
           and any(n in l for n in names + ["UC2", "UT3", "U2", "UC1", "UT99"])]
    rep = {"names": names, "done": "DONE" in lines, "lines": lines, "bad_log_lines": bad[:40],
           "screenshots": [s.name for s in shots]}
    (a.out / "fx_report.json").write_text(json.dumps(rep, indent=1))
    print(json.dumps({"done": rep["done"], "lines": len(lines), "bad": len(bad), "shots": len(shots)}))
    return 0 if rep["done"] and not bad else 1


if __name__ == "__main__":
    sys.exit(main())
