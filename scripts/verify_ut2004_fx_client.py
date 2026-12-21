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
var int Hold, Held;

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
        Held = 0;
        return;
    }
    // --record: stay on each bot a while so the video shows it moving.
    if (Held < Hold)
    {
        Held++;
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


LINEUP_PROBE = r'''class UnrealizerFxProbe extends Mutator;

// --lineup: stock references (Natron, Sphinx) and the ports stand in a row and
// play the same animation together, one after another, while the camera
// (the hidden player) films them three-quarter and then from the side.
var array<string> Targets;
var array<name> Anims;
var int GibParity, Views, Hold;
var array<xPawn> Row;
var array<Actor> Guns;
var PlayerController PC;
var int Step, Cur, Pass;
var vector Base, Fwd, Rt;
var float Dist;

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(3.0, false);
}

function Place()
{
    local rotator R, Face;
    local int i;
    // The player is the camera: far back with a narrow lens, so every body
    // is seen from the same side. The row turns instead: facing the
    // camera, side on, then tipped forward (seen from above, forward = up).
    R = rotator(-Fwd);
    PC.SetRotation(R);
    PC.ClientSetRotation(R);
    PC.DefaultFOV = 36000 / Dist;
    PC.DesiredFOV = 36000 / Dist;
    PC.FOVAngle = 36000 / Dist;
    Face = rotator(Fwd);
    if (Pass == 1)
        Face = rotator(Rt);
    else if (Pass == 2)
    {
        Face = rotator(-Fwd);
        Face.Pitch = 16384;
    }
    for (i = 0; i < Row.Length; i++)
        if (Row[i] != None)
            Row[i].SetRotation(Face);
}

function PlayAll(name A)
{
    local int i;
    for (i = 0; i < Row.Length; i++)
        if (Row[i] != None)
        {
            if (Row[i].HasAnim(A))
                Row[i].LoopAnim(A, 1.0, 0.1);
            else
            {
                Row[i].LoopAnim('Idle_Rest', 1.0, 0.1);
                Log("[UFX] MISSING who=" $ Targets[i] $ " anim=" $ A);
            }
        }
}

function Timer()
{
    local array<xUtil.PlayerRecord> Recs;
    local xPawn P;
    local int i, j;
    local rotator Face, Try;
    local name A;
    local vector Start, Cam, D, Mid, Side;
    local int h, y;
    local bool bFound;
    local float Far;

    if (Step == 0)
    {
        PC = Level.GetLocalPlayerController();
        if (PC == None)
        {
            SetTimer(1.0, false);
            return;
        }
        // The player watches as a spectator (no body to fall or be shot).
        PC.bCollideWorld = false;
        PC.SetCollision(false, false, false);
        // A clear line through open air: up from the start, then level, far
        // enough for a narrow lens (every body seen from the same side).
        Start = PC.Location;
        for (Dist = 1500; Dist >= 700 && !bFound; Dist -= 400)
        {
            Far = Dist;
            for (h = 200; h <= 1400 && !bFound; h += 200)
            {
                Cam = Start + vect(0, 0, 1) * h;
                if (!FastTrace(Cam, Start))
                    break;
                for (y = 0; y < 65536 && !bFound; y += 4096)
                {
                    Try.Yaw = y;
                    D = vector(Try);
                    Mid = Cam + D * Dist;
                    Side = (vect(0, 0, 1) cross D) * 320;
                    bFound = FastTrace(Mid, Cam) && FastTrace(Mid + Side, Cam) && FastTrace(Mid - Side, Cam)
                        && FastTrace(Mid + vect(0, 0, 130), Cam) && FastTrace(Mid - vect(0, 0, 130), Cam)
                        && FastTrace(Mid + Side, Mid - Side);
                }
            }
        }
        Dist = Far;
        if (!bFound)
        {
            Log("[UFX] NOSPACE");
            Dist = 700;
            Cam = Start;
            D = vector(PC.Rotation);
            D.Z = 0;
            D = Normal(D);
        }
        Log("[UFX] STAGE dist=" $ Dist $ " cam=" $ Cam);
        PC.SetLocation(Cam);
        Fwd = -D;
        Rt = vect(0, 0, 1) cross Fwd;
        Base = Cam - Fwd * Dist + Rt * (36 * (Targets.Length - 1));
        // The row starts out facing the camera.
        Face = rotator(Fwd);
        class'xUtil'.static.GetPlayerList(Recs);
        for (i = 0; i < Targets.Length; i++)
        {
            P = None;
            for (j = 0; j < Recs.Length; j++)
                if (Recs[j].DefaultName ~= Targets[i])
                {
                    P = Spawn(class'xPawn',,, Base - Rt * (72 * i), Face);
                    if (P != None)
                    {
                        P.Setup(Recs[j], true);
                        P.SetPhysics(PHYS_None);
                        P.SetCollision(false, false, false);
                        P.bCollideWorld = false;
                        Guns[i] = Spawn(class'XWeapons.AssaultAttachment', P);
                        if (Guns[i] != None)
                            P.AttachToBone(Guns[i], 'righthand');
                    }
                    break;
                }
            Row[i] = P;
            Log("[UFX] SPAWN who=" $ Targets[i] $ " ok=" $ (P != None));
        }
        Step = 1;
        SetTimer(2.0, false);
        return;
    }
    if (Step == 1)
    {
        // Landed: freeze in place and stop the engine choosing animations.
        for (i = 0; i < Row.Length; i++)
            if (Row[i] != None)
            {
                Row[i].SetPhysics(PHYS_None);
                Row[i].bPhysicsAnimUpdate = false;
            }
        Place();
        Cur = 0;
        Step = 2;
    }
    if (Row[0] == None)
    {
        Log("[UFX] DONE");
        PC.ConsoleCommand("exit");
        return;
    }
    while (Cur < Anims.Length && !Row[0].HasAnim(Anims[Cur]))
        Cur++;
    if (Cur >= Anims.Length)
    {
        Pass++;
        Cur = 0;
        if (Pass >= Views)
        {
            Log("[UFX] DONE");
            // The log is written in blocks; leaving closes it for the runner.
            PC.ConsoleCommand("exit");
            return;
        }
        Place();
        while (Cur < Anims.Length && !Row[0].HasAnim(Anims[Cur]))
            Cur++;
    }
    A = Anims[Cur];
    PlayAll(A);
    PC.ClientMessage(string(A));
    Log("[UFX] ANIM pass=" $ Pass $ " t=" $ Level.TimeSeconds $ " anim=" $ A);
    Cur++;
    SetTimer(2.4, false);
}

defaultproperties
{
__TARGETS__
}
'''


WALK_PROBE = r'''class UnrealizerFxProbe extends Mutator;

// Real movement, not clips: every pawn has a controller and walking physics
// and is pushed the same way each frame, so the engine picks and blends the
// animations itself (movement set, turning, torso twist, aim pitch). Each
// pawn is put back on its spot every frame (a treadmill).
var array<string> Targets;
var int GibParity, Views, Hold;
var array<xPawn> Row;
var array<AIController> Ctl;
var array<vector> Spot;
var PlayerController PC;
var int Step, Cur, Pass;
var vector Fwd, Rt, Mid;
var float PhaseStart;
var bool bFree;
var array<string> Phases;
var array<xWeaponAttachment> Held;
var xWeaponAttachment Twins[16];
var class<xWeaponAttachment> GunClass;
var float GunTime, ShotTime;
struct Acc
{
    var float HdF, HdR, HdZ, SRoll;
    var float N, HC, HS, SC, SS, Slide, SlideN, SwayLo, SwayHi, RollLo, RollHi, SRollLo, SRollHi, BobLo, BobHi, HeadLo, HeadHi, Pitch;
    var int Steps, Low;
    var vector LastL, LastR;
    var bool bHave;
};
var array<Acc> M;

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(3.0, false);
}

function bool Stage(vector N, vector D, bool bFlat)
{
    local int i;
    local vector S, R, Cam, HL, HN;
    R = vect(0, 0, 1) cross D;
    Cam = N + D * 330 + vect(0, 0, 10);
    if (!FastTrace(Cam, N))
        return false;
    for (i = 0; i < Targets.Length; i++)
    {
        S = N + R * (95.0 * (i - (Targets.Length - 1) * 0.5));
        if (!FastTrace(S, N) || !FastTrace(S, Cam) || !FastTrace(S + D * 60, S) || !FastTrace(S - D * 60, S))
            return false;
        if (Trace(HL, HN, S - vect(0, 0, 120), S, false) == None || Abs((S.Z - HL.Z) - (N.Z - GroundZ(N))) > 10 || HN.Z < 0.97)
            return false;
        // Running on a slope or a bump reads as falling, so ask for level ground first.
        if (bFlat && (HN.Z < 0.999 || Abs(GroundZ(S + D * 40) - HL.Z) > 1 || Abs(GroundZ(S - D * 40) - HL.Z) > 1
            || Abs(GroundZ(S + R * 40) - HL.Z) > 1 || Abs(GroundZ(S - R * 40) - HL.Z) > 1))
            return false;
    }
    return true;
}

function float GroundZ(vector N)
{
    local vector HL, HN;
    if (Trace(HL, HN, N - vect(0, 0, 200), N, false) == None)
        return N.Z - 9999;
    return HL.Z;
}

function Face()
{
    local rotator R;
    local int i;
    R = rotator(Fwd);
    if (Pass == 1)
        R = rotator(Rt);
    for (i = 0; i < Row.Length; i++)
        if (Ctl[i] != None)
        {
            Ctl[i].SetRotation(R);
            Ctl[i].FocalPoint = Row[i].Location + vector(R) * 5000;
            Ctl[i].Focus = None;
            Row[i].SetRotation(R);
        }
}

function Tick(float dt)
{
    local int i;
    local string Ph;
    local vector Dir, F, R;
    local rotator Rot;
    local float T, Speed;
    local Actor Ground;
    local bool bGunLog, bShot;
    if (Step < 2 || Cur >= Phases.Length)
        return;
    Ph = Phases[Cur];
    // "RunLeftFire" is RunLeft with the trigger held.
    // Guns call StartFiring every shot; without that stock drops the arms after one loop.
    if (Right(Ph, 4) == "Fire" && Level.TimeSeconds - ShotTime > 0.15)
    {
        bShot = true;
        ShotTime = Level.TimeSeconds;
    }
    if (Len(Ph) > 4 && Right(Ph, 4) == "Fire")
        Ph = Left(Ph, Len(Ph) - 4);
    bGunLog = Level.TimeSeconds - GunTime > 0.06;
    if (bGunLog)
        GunTime = Level.TimeSeconds;
    T = Level.TimeSeconds - PhaseStart;
    Rot = rotator(Fwd);
    if (Pass == 1)
        Rot = rotator(Rt);
    if (Ph == "TurnLeft" || Ph == "CrouchTurnLeft")
        Rot.Yaw -= int(T * 16384);
    else if (Ph == "TurnRight" || Ph == "CrouchTurnRight")
        Rot.Yaw += int(T * 16384);
    // Turning tests: a player flicking the view 60 degrees and back while
    // standing, a slow spin, running or strafing while the view turns, and
    // strafing left-right-left (zigzag).
    else if (Ph == "Flick")
        Rot.Yaw += 10923 * (int(T / 1.2) % 2);
    else if (Ph == "SpinSlow")
        Rot.Yaw += int(T * 5461);
    else if (Ph == "RunTurn" || Ph == "StrafeTurn")
        Rot.Yaw += int(T * 8192);
    // The engine takes the aim from the controller, so SetViewPitch alone does nothing.
    else if (Ph == "AimUp")
        Rot.Pitch = Min(int(T * 8000), 12000);
    else if (Ph == "AimDown")
        Rot.Pitch = -Min(int(T * 8000), 12000);
    F = vector(Rot);
    R = vect(0, 0, 1) cross F;
    Speed = 440;
    if (Left(Ph, 3) == "Run") Dir = F;
    if (Ph == "RunBack") Dir = -F;
    else if (Ph == "RunLeft") Dir = -R;
    else if (Ph == "RunRight") Dir = R;
    else if (Ph == "RunForwardLeft") Dir = Normal(F - R);
    else if (Ph == "WalkForward" || Ph == "CrouchForward") Dir = F;
    else if (Ph == "WalkLeft") Dir = -R;
    else if (Ph == "StrafeTurn") Dir = -R;
    else if (Ph == "ZigZag") Dir = R * (2 * (int(T / 0.7) % 2) - 1);
    for (i = 0; i < Row.Length; i++)
    {
        if (Row[i] == None || Ctl[i] == None)
            continue;
        if (bShot)
            Row[i].StartFiring(Held[i] != None && Held[i].bHeavy, true);
        Ctl[i].SetRotation(Rot);
        Ctl[i].FocalPoint = Row[i].Location + F * 5000;
        Row[i].SetWalking(Left(Ph, 4) == "Walk");
        Row[i].ShouldCrouch(Left(Ph, 6) == "Crouch");
        if (Left(Ph, 5) == "Twist" || Left(Ph, 4) == "Look")
        {
            // The engine's own chest twist and aim pitch, asked for directly.
            Row[i].bPhysicsAnimUpdate = false;
            if (Ph == "TwistRight") Row[i].SetTwistLook(8000, 0);
            else if (Ph == "TwistLeft") Row[i].SetTwistLook(-8000, 0);
            else if (Ph == "LookUp") Row[i].SetTwistLook(0, 8000);
            else if (Ph == "LookDown") Row[i].SetTwistLook(0, -8000);
            else Row[i].SetTwistLook(0, 0);
        }
        else if (!Row[i].bPhysicsAnimUpdate)
        {
            Row[i].SetTwistLook(0, 0);
            Row[i].bPhysicsAnimUpdate = true;
        }
        Row[i].Acceleration = Dir * Row[i].AccelRate;
        if (Dir != vect(0, 0, 0) && Row[i].Physics == PHYS_Walking)
        {
            Speed = Row[i].GroundSpeed;
            if (Row[i].bIsWalking) Speed *= Row[i].WalkingPct;
            if (Row[i].bIsCrouched) Speed *= Row[i].CrouchedPct;
            Row[i].Velocity = Dir * Speed;
        }
        if (T > 0.6)
            Measure(i, dt, F, R, Row[i].Velocity);
        if (bGunLog)
            GunLog(i, T, F, R);
        if (Ph == "Flick" || Ph == "SpinSlow" || Ph == "RunTurn" || Ph == "StrafeTurn" || Ph == "ZigZag")
            TurnLog(i, T, Rot);
        if (!bFree || Row[i].Physics == PHYS_Walking)
            if (VSize(Row[i].Location - Spot[i]) > 6 && Row[i].Physics == PHYS_Walking)
            {
                // A move forgets the floor, and a walker with no floor falls: the clip was then
                // a string of small hops. Put the floor back too.
                Ground = Row[i].Base;
                // Back to the height it stood at; a crouch is shorter.
                Row[i].SetLocation(Spot[i] + vect(0, 0, 1) * (Row[i].CollisionHeight - Row[i].Default.CollisionHeight));
                if (Ground != None && Row[i].Physics == PHYS_Walking)
                    Row[i].SetBase(Ground);
            }
    }
}

function string InFrame(vector V, vector F, vector R)
{
    return (V dot F) $ "," $ (V dot R) $ "," $ V.Z;
}

// Where the gun socket is, where it points and where both hands are, about 15
// times a second, as (forward, right, up) of the view. scripts/gun_hold_report.py
// compares the ports with the stock character.
function GunLog(int i, float T, vector F, vector R)
{
    local coords C;
    local xPawn P;
    P = Row[i];
    if (Held[i] == None)
        return;
    C = P.GetBoneCoords('righthand');
    Log("[UFX] GUN " $ Pass $ " " $ Phases[Cur] $ " " $ Targets[i] $ " " $ T
        $ " " $ InFrame(C.Origin - P.Location, F, R)
        $ " " $ InFrame(C.XAxis, F, R) $ " " $ InFrame(C.YAxis, F, R) $ " " $ InFrame(C.ZAxis, F, R)
        $ " " $ InFrame(P.GetBoneCoords('Bip01 R Hand').Origin - P.Location, F, R)
        $ " " $ InFrame(P.GetBoneCoords('Bip01 L Hand').Origin - P.Location, F, R)
        $ " " $ InFrame(P.GetBoneCoords(P.HeadBone).Origin - P.Location, F, R)
        $ " " $ InFrame(Held[i].Location - P.Location, F, R) $ " " $ InFrame(vector(Held[i].Rotation), F, R));
    if (Twins[i] != None)
        Log("[UFX] TWIN " $ Pass $ " " $ Phases[Cur] $ " " $ Targets[i] $ " " $ T
            $ " " $ InFrame(Twins[i].Location - Held[i].Location, F, R) $ " " $ InFrame(vector(Twins[i].Rotation), F, R));
}

// Every frame of a turning test: where the hips, shoulders and head point
// (degrees right of the view), against the view, and the clip playing.
function TurnLog(int i, float T, rotator View)
{
    local xPawn P;
    local vector F, R, D;
    local name A;
    local float Fr, Ra, H, S;
    P = Row[i];
    F = vector(View);
    F.Z = 0;
    F = Normal(F);
    R = vect(0, 0, 1) cross F;
    D = Normal((P.GetBoneCoords('rthigh').Origin - P.GetBoneCoords('lthigh').Origin) * vect(1, 1, 0));
    H = Atan(-(D dot F), D dot R) * 57.3;
    D = Normal((P.GetBoneCoords('rshoulder').Origin - P.GetBoneCoords('lshoulder').Origin) * vect(1, 1, 0));
    S = Atan(-(D dot F), D dot R) * 57.3;
    P.GetAnimParams(0, A, Fr, Ra);
    Log("[UFX] TURN " $ Phases[Cur] $ " who=" $ Targets[i] $ " t=" $ int(T * 100) $ " hips=" $ int(H)
        $ " sh=" $ int(S) $ " mesh=" $ int(((P.Rotation.Yaw - View.Yaw + 98304) % 65536 - 32768) / 182)
        $ " anim=" $ A $ " fr=" $ int(Fr * 100) $ " rate=" $ int(Ra * 100) $ " v=" $ int(VSize(P.Velocity)));
}

// Measured on the live pawn every frame of a move, in the pawn's own frame
// (F = where it looks, R = its right): where hips and shoulders point, how
// much the hips sway side to side and roll, how much the body bobs, how many
// steps it takes and how far the standing foot slides over the ground.
function Measure(int i, float dt, vector F, vector R, vector Vel)
{
    local xPawn P;
    local vector LT, RT, LS, RS, LF, RF, D, Mid, V, Hd;
    local float Roll, Sway, Bob, Side;
    P = Row[i];
    LT = P.GetBoneCoords('lthigh').Origin - P.Location;
    RT = P.GetBoneCoords('rthigh').Origin - P.Location;
    LS = P.GetBoneCoords('lshoulder').Origin - P.Location;
    RS = P.GetBoneCoords('rshoulder').Origin - P.Location;
    LF = P.GetBoneCoords('lfoot').Origin - P.Location;
    RF = P.GetBoneCoords('rfoot').Origin - P.Location;
    Hd = P.GetBoneCoords('head').Origin - P.Location;
    M[i].N += 1;
    D = Normal((RT - LT) * vect(1, 1, 0));
    M[i].HC += D dot R;
    M[i].HS -= D dot F;
    Roll = Atan(RT.Z - LT.Z, VSize((RT - LT) * vect(1, 1, 0))) * 57.3;
    D = Normal((RS - LS) * vect(1, 1, 0));
    M[i].SC += D dot R;
    M[i].SS -= D dot F;
    Mid = (LT + RT) * 0.5;
    Sway = Mid dot R;
    Bob = Mid.Z;
    Side = Hd dot R;
    M[i].HdF += Hd dot F;
    M[i].HdR += Side;
    M[i].HdZ += Hd.Z;
    M[i].SRoll += Atan(RS.Z - LS.Z, VSize((RS - LS) * vect(1, 1, 0))) * 57.3;
    if (M[i].N == 1)
    {
        M[i].SwayLo = Sway; M[i].SwayHi = Sway; M[i].RollLo = Roll; M[i].RollHi = Roll;
        M[i].BobLo = Bob; M[i].BobHi = Bob; M[i].HeadLo = Side; M[i].HeadHi = Side;
    }
    M[i].SwayLo = FMin(M[i].SwayLo, Sway); M[i].SwayHi = FMax(M[i].SwayHi, Sway);
    M[i].RollLo = FMin(M[i].RollLo, Roll); M[i].RollHi = FMax(M[i].RollHi, Roll);
    M[i].BobLo = FMin(M[i].BobLo, Bob); M[i].BobHi = FMax(M[i].BobHi, Bob);
    M[i].HeadLo = FMin(M[i].HeadLo, Side); M[i].HeadHi = FMax(M[i].HeadHi, Side);
    if (M[i].Low == 0 && RF.Z < LF.Z - 2)
    {
        M[i].Low = 1;
        M[i].Steps++;
    }
    else if (M[i].Low == 1 && LF.Z < RF.Z - 2)
    {
        M[i].Low = 0;
        M[i].Steps++;
    }
    if (M[i].bHave && dt > 0)
    {
        if (M[i].Low == 1)
            V = (RF - M[i].LastR) / dt;
        else
            V = (LF - M[i].LastL) / dt;
        V.Z = 0;
        // A planted foot goes back under the body as fast as the body goes forward.
        M[i].Slide += VSize(V + Vel);
        M[i].SlideN += 1;
    }
    M[i].LastL = LF;
    M[i].LastR = RF;
    M[i].bHave = true;
}

// U2AnimRuntime draws over channel 0: legs on 12, whole-body move on 13, arms on 14.
function string Layers(Pawn P)
{
    local name G, B, U;
    local float Fr, Ra;
    P.GetAnimParams(12, G, Fr, Ra);
    P.GetAnimParams(13, B, Fr, Ra);
    P.GetAnimParams(14, U, Fr, Ra);
    return " legs=" $ G $ " body=" $ B $ " upper=" $ U;
}

function Sample(string Ph)
{
    local int i;
    local name A;
    local float Fr, Ra, T;
    local Acc Z;
    T = Level.TimeSeconds - PhaseStart - 0.6;
    for (i = 0; i < Row.Length; i++)
    {
        if (Row[i] == None)
            continue;
        Row[i].GetAnimParams(0, A, Fr, Ra);
        Log("[UFX] POSE pass=" $ Pass $ " " $ Ph $ " who=" $ Targets[i] $ " anim=" $ A $ " rate=" $ Ra
            $ " hips=" $ int(Atan(M[i].HS, M[i].HC) * 57.3) $ " shoulders=" $ int(Atan(M[i].SS, M[i].SC) * 57.3)
            $ " sway=" $ (M[i].SwayHi - M[i].SwayLo) $ " roll=" $ (M[i].RollHi - M[i].RollLo)
            $ " bob=" $ (M[i].BobHi - M[i].BobLo) $ " headside=" $ (M[i].HeadHi - M[i].HeadLo)
            $ " steps=" $ (M[i].Steps / FMax(T, 0.1)) $ " slide=" $ (M[i].Slide / FMax(M[i].SlideN, 1))
            $ " sroll=" $ (M[i].SRoll / FMax(M[i].N, 1)) $ " head=" $ int(M[i].HdF / FMax(M[i].N, 1)) $ "," $ int(M[i].HdR / FMax(M[i].N, 1)) $ "," $ int(M[i].HdZ / FMax(M[i].N, 1))
            $ " speed=" $ int(VSize(Row[i].Velocity)) $ " phys=" $ Row[i].Physics $ Layers(Row[i]));
        M[i] = Z;
    }
}

function Begin(string Ph)
{
    local int i;
    bFree = (Ph == "Jump" || Left(Ph, 5) == "Dodge" || Ph == "DoubleJump");
    for (i = 0; i < Row.Length; i++)
    {
        if (Row[i] == None)
            continue;
        if (Row[i].Physics == PHYS_Walking)
            Row[i].SetLocation(Spot[i]);
        if (Ph == "Jump" || Ph == "DoubleJump")
            Row[i].DoJump(false);
        else if (Ph == "DodgeLeft")
            Row[i].Dodge(DCLICK_Left);
        else if (Ph == "DodgeForward")
            Row[i].Dodge(DCLICK_Forward);
        else if (Right(Ph, 4) == "Fire")
            Row[i].StartFiring(Held[i] != None && Held[i].bHeavy, true);
        if (Right(Ph, 4) != "Fire")
            Row[i].StopFiring();
        if (Left(Ph, 5) == "Twist" || Left(Ph, 4) == "Look")
            Row[i].LoopAnim('Idle_Rifle', 1.0, 0.1);
        if (Ph == "Hit")
            Row[i].PlayDirectionalHit(Row[i].Location + Fwd * 50);
    }
}

function Timer()
{
    local array<xUtil.PlayerRecord> Recs;
    local xPawn P;
    local int i, j, y;
    local NavigationPoint N;
    local rotator Try;
    local bool bFound, bLevel;
    local xWeaponAttachment Gun, Twin;

    if (Step == 0)
    {
        PC = Level.GetLocalPlayerController();
        if (PC == None)
        {
            SetTimer(1.0, false);
            return;
        }
        PC.bCollideWorld = false;
        PC.SetCollision(false, false, false);
        for (j = 0; j < 2 && !bFound; j++)
            for (N = Level.NavigationPointList; N != None && !bFound; N = N.NextNavigationPoint)
                for (y = 0; y < 65536 && !bFound && N.IsA('PathNode'); y += 8192)
                {
                    Try.Yaw = y;
                    if (Stage(N.Location, vector(Try), j == 0))
                    {
                        bFound = true;
                        bLevel = j == 0;
                        Mid = N.Location;
                        Fwd = vector(Try);
                    }
                }
        if (!bFound)
        {
            Log("[UFX] NOSPACE");
            Log("[UFX] DONE");
            PC.ConsoleCommand("exit");
            return;
        }
        Rt = vect(0, 0, 1) cross Fwd;
        Log("[UFX] STAGE mid=" $ Mid $ " level=" $ bLevel);
        PC.SetLocation(Mid + Fwd * 330 + vect(0, 0, 10));
        PC.SetRotation(rotator(-Fwd));
        PC.ClientSetRotation(rotator(-Fwd));
        PC.DefaultFOV = 15 + 14 * Targets.Length;
        PC.DesiredFOV = PC.DefaultFOV;
        PC.FOVAngle = PC.DefaultFOV;
        class'xUtil'.static.GetPlayerList(Recs);
        for (i = 0; i < Targets.Length; i++)
        {
            P = None;
            Ctl[i] = None;
            for (j = 0; j < Recs.Length; j++)
                if (Recs[j].DefaultName ~= Targets[i])
                {
                    P = Spawn(class'xPawn',,, Mid + Rt * (95.0 * (i - (Targets.Length - 1) * 0.5)), rotator(Fwd));
                    if (P != None)
                    {
                        P.Setup(Recs[j], true);
                        P.SetCollision(true, false, false);
                        Ctl[i] = Spawn(class'AIController');
                        Ctl[i].Possess(P);
                        P.Controller = Ctl[i];
                        P.SetMovementPhysics();
                        if (P.Physics == PHYS_None)
                            P.SetPhysics(PHYS_Falling);
                        Gun = Spawn(GunClass, P);
                        if (Gun != None)
                        {
                            P.AttachToBone(Gun, 'righthand');
                            // The stance (rifle or heavy) follows the gun, as in a match.
                            P.SetWeaponAttachment(Gun);
                        }
                        Held[i] = Gun;
                        Twin = None;
                        if (__DUAL__)
                            Twin = Spawn(GunClass, P);
                        if (Twin != None)
                        {
                            // As AssaultRifle.AttachToPawn does it.
                            P.AttachToBone(Twin, P.GetOffhandBoneFor(None));
                            Twin.SetRelativeRotation(rot(0,0,32768));
                            Twin.SetRelativeLocation(vect(40,-3,-7));
                            Twins[i] = Twin;
                        }
                    }
                    break;
                }
            Row[i] = P;
            Log("[UFX] SPAWN who=" $ Targets[i] $ " ok=" $ (P != None));
            if (Held[i] != None)
                Log("[UFX] GUNDEF " $ Held[i].Class $ " heavy=" $ Held[i].bHeavy $ " rel=" $ Held[i].RelativeLocation
                    $ " rot=" $ Held[i].RelativeRotation $ " scale=" $ Held[i].DrawScale $ " mesh=" $ Held[i].Mesh);
        }
        Step = 1;
        SetTimer(2.5, false);
        return;
    }
    if (Step == 1)
    {
        for (i = 0; i < Row.Length; i++)
            if (Row[i] != None)
            {
                Spot[i] = Row[i].Location;
                Log("[UFX] LANDED who=" $ Targets[i] $ " phys=" $ Row[i].Physics $ " ctl=" $ Row[i].Controller);
            }
        M.Length = Row.Length;
        Step = 2;
        Cur = -1;
    }
    if (Cur >= 0 && Cur < Phases.Length)
        Sample(Phases[Cur]);
    Cur++;
    if (Cur >= Phases.Length)
    {
        Pass++;
        Cur = 0;
        if (Pass >= 2)
        {
            Step = 3;
            Log("[UFX] DONE");
            PC.ConsoleCommand("exit");
            return;
        }
    }
    PhaseStart = Level.TimeSeconds;
    Begin(Phases[Cur]);
    PC.ClientMessage(Phases[Cur]);
    for (i = 0; i < Row.Length; i++)
        if (Row[i] != None)
            Log("[UFX] PHASE pass=" $ Pass $ " " $ Phases[Cur] $ " who=" $ Targets[i] $ " phys=" $ Row[i].Physics);
    SetTimer(2.6, false);
}

defaultproperties
{
    GunClass=Class'__GUN__'
__PHASES__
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
    # Fill the 1280x720 display so the photos and films are full size.
    ini = RUN_SB / "System/UT2004.ini"
    t = ini.read_text(encoding="latin-1")
    t = re.sub(r"(?m)^WindowedViewportX=.*$", "WindowedViewportX=1280", t)
    t = re.sub(r"(?m)^WindowedViewportY=.*$", "WindowedViewportY=720", t)
    ini.write_text(t, encoding="latin-1")
    for d in DIRS:
        link_tree(CLIENT / d, RUN_SB / d)
        link_tree(MATRIX_SB / d, RUN_SB / d)


def compile_probe(names: list[str], gib_parity: int = 0, views: int = 1, src: str = PROBE,
                  death: str = "XWeapons.DamTypeShockBeam", hold: int = 0) -> None:
    d = MATRIX_SB / "UnrealizerFxProbe/Classes"
    d.mkdir(parents=True, exist_ok=True)
    targets = "\n".join(f'    Targets({i})="{n}"' for i, n in enumerate(names))
    (d / "UnrealizerFxProbe.uc").write_text(src.replace("__TARGETS__", targets + f"\n    GibParity={gib_parity}\n    Views={views}"
                    + (f"\n    DeathType=Class'{death}'" if src is PROBE else f"\n    Hold={hold}")
                    .replace("__TARGETS__", "")))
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


def run_win_client(disp: str, timeout_s: int, opts: str, record: Path | None = None, level: str = MAP) -> str:
    sys_dir = WIN_SB / "System"
    shots = WIN_SB / "ScreenShots"
    shutil.rmtree(shots, ignore_errors=True)
    shots.mkdir()
    log = sys_dir / "UT2004.log"
    url = f"{level}?Mutator=UnrealizerFxProbe.UnrealizerFxProbe{EXTRA_MUTATORS}?quickstart=1?numplay=1{opts}"
    env = dict(os.environ, DISPLAY=disp, WINEDEBUG="-all")
    env.pop("WAYLAND_DISPLAY", None)
    with (sys_dir / "UT2004_client.out").open("wb") as sink:
        proc = subprocess.Popen(["wine", "UT2004.exe", url, "-windowed", "-nosound"],
                                cwd=sys_dir, env=env, stdout=sink, stderr=subprocess.STDOUT,
                                start_new_session=True)
    try:
        end = time.time() + timeout_s
        rec = None
        while time.time() < end and proc.poll() is None:
            text = log.read_text(errors="replace") if log.is_file() else ""
            if record and rec is None and "[UFX] STAGE" in text:
                rec = subprocess.Popen(["ffmpeg", "-loglevel", "error", "-y", "-f", "x11grab", "-framerate", "30",
                                        "-video_size", "1280x720", "-i", disp, "-c:v", "libx264", "-preset",
                                        "veryfast", "-crf", "23", "-pix_fmt", "yuv420p", str(record)],
                                       stdin=subprocess.PIPE)
            if "[UFX] DONE" in text:
                time.sleep(2)
                break
            time.sleep(1)
    finally:
        if rec is not None:
            try:
                rec.communicate(b"q", timeout=20)
            except Exception:
                rec.kill()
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
               opts: str = "?Game=XGame.xDeathMatch?NumBots=0?MinPlayers=1?bAutoNumBots=false",
               record: Path | None = None, start_tag: str = "[UFX] ADDED", level: str = MAP) -> str:
    sys_dir = RUN_SB / "System"
    shots = RUN_SB / "ScreenShots"
    shutil.rmtree(shots, ignore_errors=True)
    shots.mkdir()
    log = sys_dir / "UT2004.log"
    if log.exists() or log.is_symlink():
        log.unlink()
    url = f"{level}?Mutator=UnrealizerFxProbe.UnrealizerFxProbe{EXTRA_MUTATORS}?quickstart=1?numplay=1{opts}"
    env = dict(os.environ, DISPLAY=disp, SDL_VIDEODRIVER="x11")
    env.pop("WAYLAND_DISPLAY", None)
    with (sys_dir / "UT2004_client.out").open("wb") as sink:
        proc = subprocess.Popen(["./ut2004-bin", url, "-windowed", "-nohomedir", "-nosound"],
                                cwd=sys_dir, env=env, stdout=sink, stderr=subprocess.STDOUT,
                                start_new_session=True)
    rec = None
    try:
        end = time.time() + timeout_s
        while time.time() < end and proc.poll() is None:
            text = log.read_text(errors="replace") if log.is_file() else ""
            if record and rec is None and (not start_tag or start_tag in text):
                # The match is on: film the display (what the spectator sees).
                rec = subprocess.Popen(["ffmpeg", "-loglevel", "error", "-y", "-f", "x11grab",
                                        "-framerate", "30", "-video_size", "1280x720", "-i", disp,
                                        "-c:v", "libx264", "-preset", "veryfast", "-crf", "23",
                                        "-pix_fmt", "yuv420p", str(record)],
                                       stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
            if "[UFX] DONE" in text:
                time.sleep(2)
                break
            time.sleep(1)
    finally:
        if rec is not None:
            rec.communicate(b"q", timeout=30)
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=15)
            except subprocess.TimeoutExpired:
                proc.kill()
    return log.read_text(errors="replace") if log.is_file() else ""


EXTRA_MUTATORS = ""


def main() -> int:
    global MATRIX_SB
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--names", default="")
    ap.add_argument("--extra-mutators", default="",
                    help="comma-separated extra mutator classes appended to the probe (e.g. U2AnimRuntime.U2AnimMutator)")
    ap.add_argument("--gib-odd", action="store_true",
                    help="gib the odd-numbered ports and kill the even ones (second pass)")
    ap.add_argument("--orbit", action="store_true",
                    help="three extra close-ups of each ragdoll (both sides, above)")
    ap.add_argument("--death", default="XWeapons.DamTypeShockBeam",
                    help="damage type of the probe's kills (XWeapons.DamTypeLinkShaft skeletizes)")
    ap.add_argument("--bots", type=int, default=0, metavar="ROUNDS",
                    help="instead: a team match of bots playing as the ports; photograph each bot ROUNDS times")
    ap.add_argument("--lineup", type=Path, metavar="NAMES_TXT",
                    help="instead: stock Natron and Sphinx beside the ports, all playing each animation "
                         "named in NAMES_TXT (one per line; stock's own set is kept), filmed to <out>/lineup.mp4")
    ap.add_argument("--phases", default="Stand,RunForward,RunBack,RunLeft,RunRight,RunForwardLeft,WalkForward,"
                    "WalkLeft,CrouchForward,CrouchTurnLeft,CrouchTurnRight,TurnLeft,TurnRight,TwistNone,TwistLeft,TwistRight,LookUp,LookDown,Fire,"
                    "Jump,DodgeLeft,DodgeForward,Hit", help="the moves --walk goes through, in order")
    ap.add_argument("--walk", action="store_true",
                    help="instead: stock Natron beside the named ports, all really moving (controller, walking "
                         "physics, on a treadmill): run, strafe, walk, crouch, turn, aim, fire, jump, dodge; "
                         "filmed from the front then the side to <out>/lineup.mp4")
    ap.add_argument("--stock", default="Natron", help="with --walk: stock character(s) to stand beside the ports")
    ap.add_argument("--gun", default="XWeapons.AssaultAttachment",
                    help="with --walk: third-person gun in every hand (XWeapons.MinigunAttachment is a heavy one)")
    ap.add_argument("--dual", action="store_true", help="with --walk: a second gun in the left hand")
    ap.add_argument("--record", type=int, default=0, metavar="SECONDS",
                    help="with --bots: film the match to <out>/match.mp4, holding the camera SECONDS on each bot")
    ap.add_argument("--windows", action="store_true",
                    help="run the retail Windows client (D3D under wine) instead of the 3374 GL client")
    ap.add_argument("--out", type=Path, default=Path("/tmp/unrealizer_ut2004_fx_client"))
    ap.add_argument("--sandbox", type=Path, default=Path("/tmp/unrealizer_ut2004_matrix_sb"),
                    help="UT2004 sandbox holding the compiled ports (e.g. a port_roster --ut2004 folder)")
    a = ap.parse_args()
    global EXTRA_MUTATORS
    EXTRA_MUTATORS = "".join("," + m.strip() for m in a.extra_mutators.split(",") if m.strip())
    MATRIX_SB = a.sandbox
    if not (MATRIX_SB / "System").is_dir():
        raise SystemExit(f"run verify_ut2004_sandbox_matrix.py --keep-sandbox first ({MATRIX_SB})")
    names = [n for n in a.names.split(",") if n] or sorted(
        p.stem for p in (MATRIX_SB / "System").glob("*SB.upl"))
    build_run_sandbox()
    if a.windows:
        build_win_sandbox()
    if a.walk:
        names = a.stock.split(",") + names
        phases = a.phases.split(",")
        compile_probe(names, 0, 2, WALK_PROBE.replace("__GUN__", a.gun).replace("__DUAL__", str(a.dual)).replace("__PHASES__", "\n".join(
            f'    Phases({i})="{n}"' for i, n in enumerate(phases))))
    elif a.lineup:
        anims = [l.strip() for l in a.lineup.read_text().splitlines() if l.strip()]
        names = ["Natron", "Sphinx"] + names
        src = LINEUP_PROBE.replace("__TARGETS__", "\n".join(
            f"    Anims({i})={n}" for i, n in enumerate(anims)) + "\n__TARGETS__")
        compile_probe(names, 0, 3, src)
    elif a.bots:
        compile_probe(names, 0, a.bots, BOT_PROBE, hold=int(a.record / 1.5))
    else:
        compile_probe(names, 1 if a.gib_odd else 0, 4 if a.orbit else 1, death=a.death)
    x, disp = start_xvfb()
    try:
        bot_opts = ("?Game=XGame.xTeamGame?SpectatorOnly=1?NumBots=0?MinPlayers=0"
                    "?bAutoNumBots=false?GoalScore=0?TimeLimit=0")
        if a.walk and a.windows:
            a.out.mkdir(parents=True, exist_ok=True)
            log = run_win_client(disp, 900, "?Game=XGame.xDeathMatch?NumBots=0?MinPlayers=0?bAutoNumBots=false?SpectatorOnly=1",
                                 a.out / "lineup.mp4", "CTF-FaceClassic")
        elif a.lineup or a.walk:
            a.out.mkdir(parents=True, exist_ok=True)
            log = run_client(disp, 1800, "?Game=XGame.xDeathMatch?NumBots=0?MinPlayers=0?bAutoNumBots=false?SpectatorOnly=1",
                             a.out / "lineup.mp4", start_tag="", level="CTF-FaceClassic")
        elif a.windows:
            log = run_win_client(disp, 900, bot_opts if a.bots else
                                 "?Game=XGame.xDeathMatch?NumBots=0?MinPlayers=1?bAutoNumBots=false")
        else:
            a.out.mkdir(parents=True, exist_ok=True)
            log = (run_client(disp, 600 + a.bots * len(names) * a.record, bot_opts,
                              a.out / "match.mp4" if a.record else None)
                   if a.bots else run_client(disp))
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
