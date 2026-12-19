// Test-only second mutator. Run with U2AnimMutator in a standalone match.
class CheckBindings extends Mutator;

var int Index, Attempts;
var bool bWaiting, bFiring, bReleasing;
var string Models[4];

function PostBeginPlay()
{
    Super.PostBeginPlay();
    SetTimer(0.6, true);
}

function bool ValidClips(xPawn P, U2AnimRules R)
{
    local int I;

    if (R.Actions.Length != 47 || R.Turns.Length != 4 || R.Idles.Length == 0)
        return false;
    for (I = 0; I < R.Actions.Length; ++I)
        if (!P.HasAnim(R.Actions[I].Clip) ||
            (R.Actions[I].StillClip != '' && !P.HasAnim(R.Actions[I].StillClip)))
            return false;
    for (I = 0; I < R.Idles.Length; ++I)
        if (!P.HasAnim(R.Idles[I].Clip))
            return false;
    for (I = 0; I < R.Turns.Length; ++I)
        if (!P.HasAnim(R.Turns[I].LeftClip) || !P.HasAnim(R.Turns[I].RightClip))
            return false;
    return true;
}

function bool IsHold(U2AnimDriver D, name Seq)
{
    local int I;

    for (I = 0; I < D.Rules.Holds.Length; ++I)
        if (D.Rules.Holds[I].Clip == Seq)
            return true;
    return false;
}

// A standing pawn shows its rule's weapon hold, or nothing without a rule.
function bool ValidHold(xPawn P, U2AnimDriver D)
{
    local int I;
    local name Want, Seq;
    local float Frame, Rate;

    for (I = 0; I < D.Rules.Holds.Length; ++I)
    {
        if (!P.HasAnim(D.Rules.Holds[I].Clip))
            return false;
        if (D.Rules.Holds[I].Stance == 'Stand' && D.Rules.Holds[I].WeaponIdle == P.IdleWeaponAnim)
            Want = D.Rules.Holds[I].Clip;
    }
    if (Want == '')
        return D.Upper.Spec.Clip == '' && !P.HasAnim('U2_LG_AmbientAlert');
    P.GetAnimParams(D.UpperChannel, Seq, Frame, Rate);
    return D.Upper.Spec.Clip == Want && Seq == Want && D.Upper.Weight > 0 &&
        D.Upper.Spec.bLoop && P.IsAnimating(D.UpperChannel);
}

// Drive one weapon tick with a native clip at a chosen phase.
function FireTick(xPawn P, U2AnimDriver D, name Seq, float Frame)
{
    P.PlayAnim(Seq, 1, 0, 1);
    P.SetAnimFrame(Frame, 1, 0);
    D.UpdateWeapon(false);
}

// HeavyArmor fires with the whole body while standing and drops its weapon
// hold to walk and turn. Other agents must do neither.
function bool ValidHeavy(xPawn P, U2AnimDriver D)
{
    local U2AnimRules.ActionRule A;
    local xPawn.EFireAnimState Old;
    local bool bHeavy, bOK;

    if (!D.Resolve('Rifle_Burst', A))
        return false;
    bHeavy = A.StillClip != '';
    if (D.Rules.Turns[0].bClearUpper != bHeavy || bHeavy != (Index == 3))
    {
        Log("U2PROBE FAIL heavy rules" @ Index @ bHeavy);
        return false;
    }
    if (!bHeavy)
        return D.Body.Spec.StillClip == '';

    // The turn check above leaves its own marks on both layers.
    D.StopLayer(D.Body, D.BodyChannel);
    D.StopLayer(D.Upper, D.UpperChannel);
    Old = P.FireState;
    P.FireState = FS_Looping;
    FireTick(P, D, 'Rifle_Burst', 0.1);
    bOK = D.Body.Spec.Clip == A.StillClip && !D.Body.bLeaving && D.Upper.Spec.Clip == A.StillClip;
    // Typing takes the body away. The held shot must get it back.
    D.StopLayer(D.Body, D.BodyChannel);
    P.SetAnimFrame(0.15, 1, 0);
    D.Tick(0.02);
    P.SetAnimFrame(0.16, 1, 0);
    D.Tick(0.02);
    bOK = bOK && D.Body.Spec.Clip == A.StillClip && !D.Body.bLeaving;
    // Walking off mid-burst hands the shot back to the arms alone.
    P.SetAnimFrame(0.2, 1, 0);
    D.UpdateWeapon(true);
    bOK = bOK && D.Body.bLeaving && D.Upper.Spec.Clip == A.Clip;
    P.FireState = Old;
    if (!bOK)
    {
        Log("U2PROBE FAIL whole-body shot" @ D.Body.Spec.Clip @ D.Upper.Spec.Clip);
        return false;
    }

    D.StopLayer(D.Body, D.BodyChannel);
    D.StopLayer(D.Upper, D.UpperChannel);
    D.UpdateHold(false, false);
    bOK = D.Upper.Spec.Clip != '' && !D.Upper.bLeaving;
    D.bTurning = false;
    D.bTurnClear = false;
    D.PreviousYaw = P.Rotation.Yaw;
    D.FootYaw = P.Rotation.Yaw - 12000;
    D.UpdateTurn(0.02, false);
    bOK = bOK && D.bTurning && D.bTurnClear;
    D.UpdateHold(false, false);
    bOK = bOK && D.Upper.bLeaving;
    D.bTurning = false;
    D.StopLayer(D.Body, D.BodyChannel);
    D.UpdateHold(false, false);
    bOK = bOK && !D.Upper.bLeaving;
    if (!bOK)
        Log("U2PROBE FAIL heavy hold" @ D.Upper.Spec.Clip @ D.Upper.bLeaving);
    return bOK;
}

// The pawn stands throughout. Physics owns bIsCrouched, so start each edge
// from the crouched side of the driver's own record.
function bool ValidFire(xPawn P, U2AnimDriver D)
{
    local name Standing;
    local xPawn.EFireAnimState Old;
    local U2AnimRules.ActionRule A;

    // A repeated shot must show even after the weapon hold has resumed.
    FireTick(P, D, 'Rifle_Aimed', 0.5);
    D.StopLayer(D.Upper, D.UpperChannel);
    D.UpdateHold(false, false);
    FireTick(P, D, 'Rifle_Aimed', 0.1);
    if (D.Upper.Spec.Slot != 'Rifle_Aimed')
    {
        Log("U2PROBE FAIL repeated shot" @ D.Upper.Spec.Clip);
        return false;
    }

    // Standing up in a held burst swaps the crouched clip.
    Old = P.FireState;
    P.FireState = FS_Looping;
    FireTick(P, D, 'Rifle_Burst', 0.1);
    Standing = D.Upper.Spec.Clip;
    if (!D.Resolve('Crouch_Burst', A) || A.Clip == Standing)
        return false;
    A.Slot = 'Rifle_Burst';
    D.StartLayer(D.Upper, D.UpperChannel, A);
    D.bFireCrouched = true;
    FireTick(P, D, 'Rifle_Burst', 0.2);
    P.FireState = Old;
    if (D.Upper.Spec.Clip != Standing || D.bFireCrouched)
    {
        Log("U2PROBE FAIL burst stance" @ Standing @ D.Upper.Spec.Clip);
        return false;
    }

    // A stance change ends a turn made for the other stance.
    D.bTurning = true;
    D.bTurnCrouched = true;
    D.Body.bLeaving = false;
    D.UpdateTurn(0.01, false);
    D.bTurning = false;
    if (!D.Body.bLeaving)
    {
        Log("U2PROBE FAIL turn stance");
        return false;
    }

    if (!ValidHeavy(P, D))
        return false;

    // Both layers give way to a taunt, or nobody would see it. The game plays
    // it on channel 0 for an idle player and on channel 1 for anyone else.
    P.SetAnimAction(P.TauntAnims[0]);
    D.Tick(0.02);
    if ((!D.bTaunt && D.PreviousFire != P.AnimAction) || D.Upper.Weight > 0 || D.Ground.Weight > 0)
    {
        Log("U2PROBE FAIL taunt" @ P.AnimAction @ D.bTaunt @ D.PreviousBase @ D.PreviousFire @
            D.Upper.Weight @ D.Ground.Weight);
        return false;
    }
    return true;
}

// Pawn reserves 2..11. Linux 3374 ValidateAnimChannel accepts 0..256.
// Verify the actual mesh instance can play and read back every extra stage.
function bool ValidChannels(xPawn P, U2AnimDriver D)
{
    local int Ch;
    local name Seq;
    local float Frame, Rate;

    if (D.GroundChannel != 12 || D.BodyChannel != 13 || D.UpperChannel != 14 ||
        D.HitChannel != 19 || D.HitChannel > 256)
        return false;
    for (Ch = D.BodyChannel; Ch <= D.HitChannel; ++Ch)
    {
        // A stopped weapon hold finishes its loop at zero weight.
        P.GetAnimParams(Ch, Seq, Frame, Rate);
        if ((P.IsAnimating(Ch) && !IsHold(D, Seq)) || !P.PlayAnim('HitF', 1, 0, Ch))
            return false;
        P.EnableChannelNotify(Ch, 0);
        P.AnimBlendParams(Ch, 0);
        P.GetAnimParams(Ch, Seq, Frame, Rate);
        if (Seq != 'HitF')
            return false;
    }
    return true;
}

// Exercise the edges directly so a standalone run needs no bot or input.
function bool ValidTransitions(U2AnimDirector Director, U2AnimDriver D)
{
    local U2AnimMutator Extra;
    local bool bShared;

    Extra = Spawn(class'U2AnimMutator');
    if (Extra == None)
        return false;
    bShared = Extra.Director == Director && Director.MutatorCount == 2;
    Extra.Destroy();
    if (!bShared || Director.bDeleteMe || Director.MutatorCount != 1)
        return false;

    D.bDodging = true;
    D.bAirborne = true;
    D.PreviousZ = -D.Rules.LandSpeed - 1;
    D.UpdateAir('', false, 0);
    if (!D.bPendingLand || D.Body.Spec.Clip != '')
        return false;
    D.bDodging = false;
    D.UpdateAir('', false, 0);
    if (D.bPendingLand || D.Body.Spec.Slot != 'Jump_Land')
        return false;

    D.PauseLayers();
    if (!D.bPaused || D.Ground.Spec.Clip != '' || D.Body.Spec.Clip != '' ||
        D.Subject.bDoTorsoTwist != D.bHadTwist)
        return false;
    D.ResumeLayers();
    return !D.bPaused && !D.Subject.bDoTorsoTwist && D.Subject.MeshInstance == D.BoundInstance;
}

function Timer()
{
    local PlayerController PC;
    local xPawn P;
    local U2AnimDirector Director;
    local U2AnimDriver D;
    local int I;
    local CacheManager.MutatorRecord Entry;
    local name Seq;
    local float Frame, Rate;
    local bool bChannels;

    PC = Level.GetLocalPlayerController();
    if (++Attempts > 25)
    {
        Log("U2PROBE FAIL timeout at" @ Index);
        ConsoleCommand("quit");
        return;
    }
    if (PC == None || xPawn(PC.Pawn) == None)
        return;
    P = xPawn(PC.Pawn);
    if (!bWaiting)
    {
        if (Index == 0)
        {
            Entry = class'CacheManager'.static.GetMutatorRecord("U2AnimRuntime.U2AnimMutator");
            Log("U2PROBE cache" @ Entry.ClassName @ Entry.FriendlyName);
            if (!(Entry.ClassName ~= "U2AnimRuntime.U2AnimMutator") || Entry.FriendlyName == "")
            {
                Log("U2PROBE FAIL mutator cache");
                PC.ConsoleCommand("quit");
                return;
            }
        }
        // Reuse the local pawn. SpeciesType.Setup otherwise skips LinkMesh
        // or appends another species' taunts to a fixed 16-name table.
        P.bAlreadySetup = false;
        P.TauntAnims = class'xPawn'.default.TauntAnims;
        P.Setup(class'xUtil'.static.FindPlayerRecord(Models[Index]), true);
        Log("U2PROBE setup" @ P.Mesh @ P.Species @ P.IdleWeaponAnim);
        bWaiting = true;
        return;
    }
    foreach DynamicActors(class'U2AnimDirector', Director)
        for (I = 0; I < Director.Drivers.Length; ++I)
        {
            D = Director.Drivers[I];
            if (D == None || D.Subject != P || D.BoundMesh != P.Mesh || D.bDeleteMe ||
                !(D.Rules.MeshPath ~= (Models[Index] $ "." $ Models[Index] $ "Mesh")) ||
                D.Rules != Director.FindRules(P.Mesh) || !D.bOwnLook || D.Ground.Weight <= 0)
                continue;
            P.GetAnimParams(12, Seq, Frame, Rate);
            if (Seq == '' || Seq != D.Ground.Spec.Clip)
                continue;
            if (bReleasing)
            {
                if (D.bMuted || (D.Upper.Spec.Clip != '' && D.Upper.Spec.Slot != '') || !ValidHold(P, D))
                    continue;
                if (!ValidFire(P, D) || !ValidTransitions(Director, D))
                {
                    Log("U2PROBE FAIL transitions" @ P.Mesh);
                    PC.ConsoleCommand("quit");
                    return;
                }
                Log("U2PROBE PASS" @ D.Rules.Class @ D.BoundMesh @ D.BoundSpecies
                    @ Seq @ D.Rules.Actions.Length @ D.Rules.LookCount
                    @ "weapon hold, channels 12-19, burst release, repeated shot, stance swap, whole-body rules, taunt, shared director, landing and resume");
                bReleasing = false;
                bWaiting = false;
                ++Index;
                if (Index == 4)
                    PC.ConsoleCommand("quit");
                return;
            }
            if (!bFiring)
            {
                if (!ValidHold(P, D))
                    continue;
                D.PauseLayers();
                bChannels = ValidChannels(P, D);
                D.ResumeLayers();
                if (!bChannels || !ValidClips(P, D.Rules))
                {
                    Log("U2PROBE FAIL clips or channels" @ P.Mesh);
                    PC.ConsoleCommand("quit");
                    return;
                }
                P.StartFiring(false, true);
                bFiring = true;
                return;
            }
            // HeavyArmor fires standing with its whole body.
            if ((D.Upper.Spec.Clip != 'U2_Rifle_Burst' && D.Upper.Spec.Clip != 'U2_Rifle_BurstStill') ||
                !D.Upper.Spec.bLoop ||
                D.Upper.Spec.bPreMasked || D.Upper.Weight <= 0)
                continue;
            Log("U2PROBE burst" @ D.Upper.Spec.Clip @ D.Upper.Weight @ D.Ground.Spec.Clip @ D.Ground.Weight @ "base" @ D.PreviousBase @ "fire" @ D.PreviousFire @ P.Physics @ P.Velocity @ P.bWaitForAnim @ P.HasAnim(P.AnimAction));
            P.StopFiring();
            bFiring = false;
            bReleasing = true;
            return;
        }
    Log("U2PROBE waiting" @ P.Mesh @ P.Physics @ P.bPhysicsAnimUpdate @ P.IdleWeaponAnim);
}

defaultproperties
{
    Models(0)="MarineMedium"
    Models(1)="Aida"
    Models(2)="SkaarjLight"
    Models(3)="MarineHeavy"
}
