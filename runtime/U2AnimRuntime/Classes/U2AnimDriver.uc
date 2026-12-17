// Local authority even on a network client. Never calls a pawn gameplay event.
class U2AnimDriver extends Info dependsOn(U2AnimRules);

const GroundChannel = 12;
const BodyChannel = 13;
const UpperChannel = 14;
const HitChannel = 19;
const UnitsPerDegree = 182.044444;

struct Layer
{
    var U2AnimRules.ActionRule Spec;
    var float Age, Weight;
    var bool bLeaving;
};

var Pawn Subject;
var xPawn XP;
var Mesh BoundMesh;
var MeshInstance BoundInstance;
var class<SpeciesType> BoundSpecies;
var U2AnimRules Rules;
var Layer Ground, Body, Upper, Hit;
var name Roots[5];
var bool bHadTwist, bOwnLook, bDodging, bTurning, bMuted, bTaunt;
var int PreviousYaw, LastHit, LastHealth, MoveDir, DodgeDir;
var float PreviousZ, PreviousFrame, PreviousFireFrame, IdleRemaining;
var bool bAirborne;
var name PreviousBase, PreviousFire, PreviousAction, IdleFamily, GroundSlot;
var float FootYaw, LegYaw, LookAge, LookPitch[6], LookYaw[6];
var Actor HeadTarget;

function Bind(Pawn P, U2AnimRules R)
{
    Subject = P;
    XP = xPawn(P);
    if (XP != None)
        BoundSpecies = XP.Species;
    BoundMesh = P.Mesh;
    Rules = R;
    PreviousYaw = P.Rotation.Yaw;
    FootYaw = PreviousYaw;
    PreviousZ = P.Velocity.Z;
    PreviousAction = P.AnimAction;
    LastHit = P.HitFxTicker;
    LastHealth = P.Health;
    bAirborne = P.Physics == PHYS_Falling;
    Roots[0] = R.Upper.Spine1;
    Roots[1] = R.Upper.Spine2;
    Roots[2] = R.Upper.Neck;
    Roots[3] = R.Upper.LeftClavicle;
    Roots[4] = R.Upper.RightClavicle;

    // Reserve stages once. Do not stop/restart channels 0..11.
    P.AnimBlendParams(HitChannel, 0.0, 0.0, 0.0, Roots[0]);
    BoundInstance = P.MeshInstance;
    bHadTwist = P.bDoTorsoTwist;
    bOwnLook = R.LookCount > 0 && R.LookCount <= R.Look.Length &&
        R.LookCount <= ArrayCount(LookPitch);
    if (bOwnLook)
    {
        P.bDoTorsoTwist = false;
        P.SetBoneRotation(P.RootBone, rot(0,0,0), 0, 0);
        P.SetBoneDirection(P.SpineBone1, rot(0,0,0), vect(0,0,0), 0);
        P.SetBoneDirection(P.SpineBone2, rot(0,0,0), vect(0,0,0), 0);
        P.SetBoneDirection(P.HeadBone, rot(0,0,0), vect(0,0,0), 0);
    }
}

function Destroyed()
{
    local int I;

    if (Subject != None && !Subject.bDeleteMe)
    {
        if (bOwnLook)
            Subject.bDoTorsoTwist = bHadTwist;
        if (Subject.Mesh == BoundMesh && Subject.MeshInstance == BoundInstance)
        {
            if (bMuted && XP != None && Subject.Health > 0 && !Subject.bTearOff &&
                Subject.DrivenVehicle == None && Subject.IsAnimating(1) &&
                (XP.FireState == FS_Looping || XP.FireState == FS_PlayOnce))
                Subject.AnimBlendParams(1, 1, 0, 0.2, XP.FireRootBone);
            for (I = GroundChannel; I <= HitChannel; ++I)
            {
                Subject.AnimStopLooping(I);
                Subject.AnimBlendParams(I, 0);
            }
            if (bOwnLook)
            {
                Subject.SetBoneRotation(Subject.RootBone, rot(0,0,0), 0, 0);
                for (I = 0; I < Rules.LookCount; ++I)
                    Subject.SetBoneDirection(Rules.Look[I].Bone, rot(0,0,0), vect(0,0,0), 0);
            }
            if (Rules.Strafe.Scale != 0)
            {
                Subject.SetBoneDirection(Rules.Strafe.Pelvis, rot(0,0,0), vect(0,0,0), 0);
                Subject.SetBoneDirection(Rules.Strafe.CounterBone, rot(0,0,0), vect(0,0,0), 0);
            }
        }
    }
    Super.Destroyed();
}

// Return a value copy only on a transition. Never mutate shared rules.
function bool Resolve(name Slot, out U2AnimRules.ActionRule A)
{
    local int I;

    if (Slot == '')
        return false;
    for (I = 0; I < Rules.Actions.Length; ++I)
        if (Rules.Actions[I].Slot == Slot)
        {
            A = Rules.Actions[I];
            if (A.Clip == '')
                A.Clip = Slot;
            return Subject.HasAnim(A.Clip);
        }
    return false;
}

function SetWeight(int Ch, float W, bool bPreMasked)
{
    local float A, B, C;
    local int I;

    if (Ch == UpperChannel)
    {
        // Effective alphas after subtree composition must be .5W, .75W and W.
        if (bPreMasked)
            A = W;
        else
        {
            A = 0.5 * W;
            B = 0.25 * W / (1.0 - A);
            C = 0.25 * W / (1.0 - 0.75 * W);
        }
        Subject.AnimBlendParams(Ch, A, 0, 0, Roots[0]);
        Subject.AnimBlendParams(Ch+1, B, 0, 0, Roots[1]);
        for (I = 2; I < 5; ++I)
            Subject.AnimBlendParams(Ch+I, C, 0, 0, Roots[I]);
    }
    else if (Ch == HitChannel)
        Subject.AnimBlendParams(Ch, W, 0, 0, Roots[0]);
    else
        Subject.AnimBlendParams(Ch, W, 0, 0, Subject.RootBone);
}

function StopLayer(out Layer L, int Ch)
{
    local int I;

    if (L.Spec.Clip == '')
        return;
    SetWeight(Ch, 0, L.Spec.bPreMasked);
    if (L.Spec.bLoop)
    {
        Subject.AnimStopLooping(Ch);
        if (Ch == UpperChannel && !L.Spec.bPreMasked)
            for (I = 1; I < 5; ++I)
                Subject.AnimStopLooping(Ch+I);
    }
    L.Spec.Clip = '';
    L.Weight = 0;
}

// Extra copies must not duplicate footsteps or gameplay notifies.
function PlayCopy(int Ch, U2AnimRules.ActionRule A, float Tween)
{
    if (A.bPose)
    {
        Subject.PlayAnim(A.Clip, 0.0, 0, Ch);
        Subject.SetAnimFrame(A.PoseFrame, Ch, 0);
    }
    else if (A.bLoop)
        Subject.LoopAnim(A.Clip, 1.0, Tween, Ch);
    else
        Subject.PlayAnim(A.Clip, 1.0, Tween, Ch);
    Subject.EnableChannelNotify(Ch, 0);
}

function StartLayer(out Layer L, int Ch, U2AnimRules.ActionRule A)
{
    local int I;
    local float Tween;

    // Tween within an occupied layer, ramp alpha when entering from below.
    if (L.Spec.Clip != '' && !A.bPose && L.Spec.bPreMasked == A.bPreMasked)
        Tween = A.BlendIn;
    else
        StopLayer(L, Ch);
    L.Spec = A;
    L.Age = 0;
    L.bLeaving = false;
    if (A.BlendIn <= 0)
        L.Weight = 1;
    SetWeight(Ch, L.Weight, A.bPreMasked);
    PlayCopy(Ch, A, Tween);
    if (Ch == UpperChannel && !A.bPreMasked)
        for (I = 1; I < 5; ++I)
            PlayCopy(Ch+I, A, Tween);
}

function Advance(out Layer L, int Ch, float DT)
{
    local float Old, EndTime;

    if (L.Spec.Clip == '')
        return;
    Old = L.Weight;
    L.Age += DT;
    if (!L.bLeaving)
    {
        if (L.Spec.BlendIn > 0)
            L.Weight = FMin(1, L.Weight + DT / L.Spec.BlendIn);
        EndTime = L.Spec.BlendIn + L.Spec.Hold;
        if (L.Spec.Hold > 0 && L.Age >= EndTime)
        {
            L.bLeaving = true;
            DT = L.Age - EndTime;
        }
        else if (L.Spec.Hold <= 0 && !L.Spec.bLoop && !Subject.IsAnimating(Ch))
            L.bLeaving = true;
    }
    if (L.bLeaving)
    {
        if (L.Spec.BlendOut <= 0 || L.Weight * L.Spec.BlendOut <= DT)
        {
            StopLayer(L, Ch);
            return;
        }
        L.Weight -= DT / L.Spec.BlendOut;
    }
    if (Old != L.Weight)
        SetWeight(Ch, L.Weight, L.Spec.bPreMasked);
}

function bool PickIdle(out U2AnimRules.ActionRule A)
{
    local int I, Total, Pick;

    for (I = 0; I < Rules.Idles.Length; ++I)
        if ((Rules.Idles[I].WeaponIdle == '' || Rules.Idles[I].WeaponIdle == IdleFamily)
            && Subject.HasAnim(Rules.Idles[I].Clip))
            Total += Rules.Idles[I].Weight;
    if (Total <= 0)
        return false;
    Pick = Rand(Total);
    for (I = 0; I < Rules.Idles.Length; ++I)
        if ((Rules.Idles[I].WeaponIdle == '' || Rules.Idles[I].WeaponIdle == IdleFamily)
            && Subject.HasAnim(Rules.Idles[I].Clip))
        {
            Pick -= Rules.Idles[I].Weight;
            if (Pick < 0)
            {
                A.Clip = Rules.Idles[I].Clip;
                A.BlendIn = Rules.IdleBlendIn;
                A.BlendOut = Rules.IdleBlendOut;
                return true;
            }
        }
    return false;
}

function UpdateGround(bool Moving, float DT)
{
    local name Slot, OldSeq;
    local float Phase, Rate;
    local U2AnimRules.ActionRule A;

    if (bAirborne && !bDodging)
    {
        Ground.bLeaving = true;
        GroundSlot = '';
        return;
    }
    if (!Moving && !Subject.bIsCrouched && !bDodging)
    {
        IdleRemaining -= DT;
        if (GroundSlot == 'Idle' && IdleFamily == Subject.IdleWeaponAnim && IdleRemaining > 0)
            return;
        IdleFamily = Subject.IdleWeaponAnim;
        GroundSlot = 'Idle';
        IdleRemaining = Rules.IdleMin + FRand() * (Rules.IdleMax - Rules.IdleMin);
        if (!PickIdle(A))
        {
            Ground.bLeaving = true;
            return;
        }
    }
    else
    {
        if (bDodging)
            Slot = Subject.MovementAnims[DodgeDir];
        else if (Subject.bIsCrouched && !Moving)
            Slot = Subject.IdleCrouchAnim;
        else if (Subject.bIsCrouched)
            Slot = Subject.CrouchAnims[MoveDir];
        else if (Subject.bIsWalking)
            Slot = Subject.WalkAnims[MoveDir];
        else
            Slot = Subject.MovementAnims[MoveDir];
        if (Slot == GroundSlot)
            return;
        GroundSlot = Slot;
        if (!Resolve(Slot, A))
        {
            Ground.bLeaving = true;
            return;
        }
    }
    A.bLoop = true;
    if (A.Clip != Ground.Spec.Clip || Ground.bLeaving)
    {
        // Golem syncchannel AnimAll. Only transfer phase between movement cycles.
        if (Moving && A.bSyncAnimAll && Ground.Spec.Slot != '' && !Ground.bLeaving && !bDodging)
            Subject.GetAnimParams(GroundChannel, OldSeq, Phase, Rate);
        StartLayer(Ground, GroundChannel, A);
        if (OldSeq != '' && Phase > 0 && Phase < 1)
            Subject.SetAnimFrame(Phase, GroundChannel, 0);
    }
}

// Unwrap yaw before thresholding, including across 65535 -> 0.
function int SignedAngle(int Y)
{
    return ((Y + 32768) & 65535) - 32768;
}

function UpdateTurn(float DT, bool Moving)
{
    local float Angle, Best, YawRate;
    local int I, Delta;
    local bool HasStance;
    local U2AnimRules.ActionRule A;

    YawRate = Abs(SignedAngle(Subject.Rotation.Yaw - PreviousYaw)) / (DT * UnitsPerDegree);
    PreviousYaw = Subject.Rotation.Yaw;
    if (Moving || bAirborne || Rules.Turns.Length == 0)
    {
        FootYaw = PreviousYaw;
        if (bTurning)
            Body.bLeaving = true;
        return;
    }
    if (bTurning && Body.Spec.Clip != '')
    {
        FootYaw = PreviousYaw - SignedAngle(PreviousYaw - int(FootYaw)) * Exp(-10 * DT);
        return;
    }
    bTurning = false;
    if (Body.Spec.Clip != '')
        return;
    Delta = SignedAngle(PreviousYaw - int(FootYaw));
    Angle = Abs(Delta) / UnitsPerDegree;
    if (Delta == 0)
        return;
    Best = -1;
    for (I = 0; I < Rules.Turns.Length; ++I)
        if (Rules.Turns[I].bCrouched == Subject.bIsCrouched)
        {
            HasStance = true;
            if (Rules.Turns[I].MinDegrees > Angle || Rules.Turns[I].MinDegrees <= Best)
                continue;
            Best = Rules.Turns[I].MinDegrees;
            if (Delta < 0)
                A.Clip = Rules.Turns[I].LeftClip;
            else
                A.Clip = Rules.Turns[I].RightClip;
            A.BlendIn = Rules.Turns[I].BlendIn;
            A.Hold = Rules.Turns[I].Hold;
            A.BlendOut = Rules.Turns[I].BlendOut;
        }
    if (!HasStance)
        FootYaw = PreviousYaw;
    // Slow rotation can still cross the first large-turn bucket (GE45).
    if (Best < 0 || (YawRate < Rules.TurnRateThreshold && Angle < 45))
        return;
    if (A.Clip == '' || !Subject.HasAnim(A.Clip))
    {
        FootYaw = PreviousYaw;
        return;
    }
    bTurning = true;
    StartLayer(Body, BodyChannel, A);
}

function int DodgeDirection(name Slot)
{
    local int I;

    if (Slot != '')
        for (I = 0; I < 4; ++I)
            if (Slot == Subject.DodgeAnims[I] || Slot == Subject.DoubleJumpAnims[I] ||
                (XP != None && Slot == XP.WallDodgeAnims[I]))
                return I;
    return -1;
}

function UpdateAir(name BaseSeq, bool NewBase, float Speed)
{
    local bool FallingNow;
    local int Direction;
    local name Slot;
    local U2AnimRules.ActionRule A;

    Direction = -1;
    FallingNow = Subject.Physics == PHYS_Falling;
    if (FallingNow)
    {
        if (Subject.AnimAction != PreviousAction && DodgeDirection(Subject.AnimAction) >= 0)
            Slot = Subject.AnimAction;
        else if (NewBase && DodgeDirection(BaseSeq) >= 0)
            Slot = BaseSeq;
        else if (!bAirborne && Subject.Velocity.Z > 0)
        {
            // Ordinary ground dodges do not set AnimAction.
            if (Subject.DodgeSpeedFactor > 1 &&
                Speed >= Subject.GroundSpeed * (1 + Subject.DodgeSpeedFactor) * 0.5)
                Slot = Subject.DodgeAnims[MoveDir];
            else if (Speed <= Rules.MoveThreshold)
                Slot = Subject.TakeoffStillAnim;
            else
                Slot = Subject.TakeoffAnims[MoveDir];
        }
        Direction = DodgeDirection(Slot);
    }
    else if (bAirborne && PreviousZ <= -Rules.LandSpeed && !bDodging)
    {
        if (Speed <= Rules.MoveThreshold)
            Slot = 'Jump_Land';
        else
            Slot = Subject.LandAnims[MoveDir];
    }
    // AnimAction and channel zero can report the same edge on adjacent ticks.
    if (Slot != '' && !(Slot == Body.Spec.Slot && Body.Age < 0.1) && Resolve(Slot, A))
    {
        StartLayer(Body, BodyChannel, A);
        bTurning = false;
        bDodging = Direction >= 0;
        if (bDodging)
        {
            DodgeDir = Direction;
            StopLayer(Upper, UpperChannel);
            GroundSlot = '';
        }
    }
    PreviousAction = Subject.AnimAction;
    PreviousZ = Subject.Velocity.Z;
    bAirborne = FallingNow;
}

function UpdateHit(name BaseSeq, bool NewBase)
{
    local name Slot;
    local int Index, Y;
    local U2AnimRules.ActionRule A;

    if (NewBase && (BaseSeq == 'HitF' || BaseSeq == 'HitB' ||
        BaseSeq == 'HitL' || BaseSeq == 'HitR' || BaseSeq == 'Hit_Head'))
        Slot = BaseSeq;
    else if (LastHit != Subject.HitFxTicker || LastHealth > Subject.Health)
    {
        if (LastHit != Subject.HitFxTicker)
        {
            Index = (Subject.HitFxTicker + 7) % 8;
            if (Subject.HitFX[Index].Bone == 'head' || Subject.HitFX[Index].Bone == Subject.HeadBone)
                Slot = 'Hit_Head';
            Y = SignedAngle(Subject.HitFX[Index].RotDir.Yaw - Subject.Rotation.Yaw);
        }
        // xPawn sets TakeHitLocation for death. Health alone has no bearing,
        // so use a front flinch if there is no directional FX record.
        if (Slot == '')
        {
            if (Abs(Y) < 8192)
                Slot = 'HitF';
            else if (Abs(Y) >= 24576)
                Slot = 'HitB';
            else if (Y > 0)
                Slot = 'HitR';
            else
                Slot = 'HitL';
        }
    }
    LastHit = Subject.HitFxTicker;
    LastHealth = Subject.Health;
    if (Slot != '' && !(Hit.Spec.Clip != '' && Hit.Age < 0.05 && Hit.Spec.Slot == Slot))
    {
        if (Resolve(Slot, A) || (Slot == 'Hit_Head' && Resolve('HitF', A)))
            StartLayer(Hit, HitChannel, A);
    }
}

// Observe the actual result of StartFiring/SetAnimAction rather than replaying
// their side effects. Leave channel 1 running for xPawn.AnimEnd and FireState.
function bool UpdateWeapon()
{
    local name Seq;
    local float Frame, Rate;
    local bool Playing, Changed, Suppressed;
    local U2AnimRules.ActionRule A;

    Subject.GetAnimParams(1, Seq, Frame, Rate);
    Playing = Seq != '' && Subject.IsAnimating(1);
    Changed = Seq != PreviousFire || (Frame < PreviousFireFrame && !Upper.Spec.bLoop);
    // A dodge or lateral run can end mid-burst. Do not restart the loop
    // every tick while GAL is clearing the upper channel.
    Suppressed = bDodging || (GroundSlot != '' && Ground.Spec.bClearUpper);
    if (bMuted && !Suppressed && Upper.Spec.Clip == '' &&
        XP != None && XP.FireState == FS_Looping)
        Changed = true;
    if (Playing && Changed)
    {
        if (Resolve(Seq, A))
        {
            bMuted = true;
            if (!Suppressed)
            {
                // Stock xPawn keeps the weapon-family trigger while crouched.
                // Preserve that trigger for native loop release detection.
                if (Subject.bIsCrouched)
                {
                    if (Seq == 'Rifle_Burst' || Seq == 'Biggun_Burst')
                        Resolve('Crouch_Burst', A);
                    else if (Seq == 'Rifle_Aimed' || Seq == 'Biggun_Aimed')
                        Resolve('Crouch_Aimed', A);
                    A.Slot = Seq;
                }
                StartLayer(Upper, UpperChannel, A);
            }
        }
        else if (Seq != Subject.IdleWeaponAnim)
        {
            bMuted = false;
            StopLayer(Upper, UpperChannel);
        }
    }
    if (Upper.Spec.bLoop && Upper.Spec.Slot != '' && Upper.Spec.Clip != '' &&
        (!Playing || Seq != Upper.Spec.Slot || (XP != None && XP.FireState != FS_Looping)))
        Upper.bLeaving = true;

    if (bMuted)
    {
        // StartFiring can reset the native alpha even without restarting a loop.
        if (XP != None)
            Subject.AnimBlendParams(1, 0, 0, 0, XP.FireRootBone);
        else
            Subject.AnimBlendParams(1, 0, 0, 0, Roots[0]);
        if (!Playing)
            bMuted = false;
    }
    if (Playing)
        PreviousFire = Seq;
    else
        PreviousFire = '';
    PreviousFireFrame = Frame;
    return Playing && !bMuted && Seq != Subject.IdleWeaponAnim;
}

// A slotless upper loop is the agent's AmbientRun. A native action wins.
function UpdateRunUpper()
{
    local U2AnimRules.ActionRule A;
    local name Seq;
    local float Phase, Rate;
    local int I;

    if (GroundSlot != '' && Ground.Spec.bClearUpper && !bDodging)
    {
        StopLayer(Upper, UpperChannel);
        return;
    }
    if (Upper.Spec.Clip != '' && Upper.Spec.Slot != '')
        return;
    if (!bAirborne && !bDodging && GroundSlot == Subject.MovementAnims[MoveDir] &&
        GroundSlot != '' && !Ground.bLeaving)
    {
        if (Subject.IdleWeaponAnim == 'Idle_Rifle')
            A = Rules.RifleRun;
        else if (Subject.IdleWeaponAnim == 'Idle_Biggun')
            A = Rules.BiggunRun;
    }
    if (A.Clip == Upper.Spec.Clip)
        return;
    if (A.Clip == '' || !Subject.HasAnim(A.Clip))
    {
        StopLayer(Upper, UpperChannel);
        return;
    }
    A.bLoop = true;
    Subject.GetAnimParams(GroundChannel, Seq, Phase, Rate);
    StartLayer(Upper, UpperChannel, A);
    if (Phase > 0 && Phase < 1)
        for (I = 0; I < 5; ++I)
            Subject.SetAnimFrame(Phase, UpperChannel + I, 0);
}

function float Follow(float Current, float Target, float Speed, float DT)
{
    if (Speed <= 0)
        return Target;
    return Current + (Target - Current) * (1 - Exp(-Speed * DT));
}

function ApplyDirection(name Bone, vector V)
{
    local rotator R;

    R.Pitch = Round(V.X * UnitsPerDegree);
    R.Yaw = Round(V.Y * UnitsPerDegree);
    R.Roll = Round(V.Z * UnitsPerDegree);
    Subject.SetBoneDirection(Bone, R, vect(0,0,0), 1.0, 0);
}

function UpdateLook(float DT)
{
    local int I;
    local rotator View, Offset;
    local float Pitch, Yaw, ParentPitch, ParentYaw, GoalPitch, GoalYaw;
    local U2AnimRules.LookRule Node;
    local vector Aim;

    if (!bOwnLook)
        return;
    if (Subject.Controller != None)
        View = Subject.Controller.Rotation;
    else
    {
        View = Subject.Rotation;
        View.Pitch = 256 * Subject.ViewPitch;
    }
    LookAge += DT;
    View.Pitch = Clamp(SignedAngle(View.Pitch), -14500, 14500);
    Aim = vector(View) * 100;
    if ((Subject.Velocity dot Aim) > 0)
        Aim += Subject.Velocity * DT * 4;
    View = rotator(Aim);
    Offset.Yaw = SignedAngle(int(FootYaw) - Subject.Rotation.Yaw);
    Subject.SetBoneRotation(Subject.RootBone, Offset, 0, 1.0);
    Pitch = SignedAngle(View.Pitch) / UnitsPerDegree;
    Yaw = SignedAngle(View.Yaw - int(FootYaw)) / UnitsPerDegree;

    for (I = 0; I < Rules.LookCount; ++I)
    {
        Node = Rules.Look[I];
        if (Node.bHead && HeadTarget != None && !HeadTarget.bDeleteMe)
        {
            View = rotator(HeadTarget.Location - Subject.Location - vect(0,0,1)*Subject.EyeHeight);
            Pitch = SignedAngle(View.Pitch) / UnitsPerDegree;
            Yaw = SignedAngle(View.Yaw - int(FootYaw)) / UnitsPerDegree;
        }
        GoalPitch = Pitch;
        GoalYaw = Yaw;
        if (Node.bEye)
        {
            GoalPitch -= ParentPitch;
            GoalYaw -= ParentYaw;
        }
        GoalPitch = FClamp(GoalPitch * Node.PitchScale, -Node.PitchLimit, Node.PitchLimit);
        GoalYaw = FClamp(GoalYaw * Node.YawScale, -Node.YawLimit, Node.YawLimit);
        if (LookAge < Node.BlendIn)
        {
            GoalPitch *= LookAge / Node.BlendIn;
            GoalYaw *= LookAge / Node.BlendIn;
        }
        LookPitch[I] = Follow(LookPitch[I], GoalPitch, Node.PitchSpeed, DT);
        LookYaw[I] = Follow(LookYaw[I], GoalYaw, Node.YawSpeed, DT);
        if (Node.bEye)
        {
            ApplyDirection(Node.Bone, Node.PitchAxis * LookPitch[I] + Node.YawAxis * LookYaw[I]);
            continue;
        }
        // Limits are relative to the clamp base. Apply only the remainder here.
        ApplyDirection(Node.Bone, Node.PitchAxis * (LookPitch[I] - ParentPitch)
            + Node.YawAxis * (LookYaw[I] - ParentYaw));
        ParentPitch = LookPitch[I];
        ParentYaw = LookYaw[I];
    }
}

function UpdateLegs(float Heading, bool Moving, float DT)
{
    local float Goal;
    local vector V;

    if (Rules.Strafe.Scale == 0)
        return;
    if (Moving && !bAirborne && !bDodging)
    {
        // Fold backward movement so running straight back has no lateral twist.
        if (Heading > 90)
            Heading = 180 - Heading;
        else if (Heading < -90)
            Heading = -180 - Heading;
        Goal = FClamp(Heading * Rules.Strafe.Scale, -Rules.Strafe.Limit, Rules.Strafe.Limit);
    }
    LegYaw = Follow(LegYaw, Goal, Rules.Strafe.Speed, DT);
    V = Rules.Strafe.YawAxis * LegYaw;
    ApplyDirection(Rules.Strafe.Pelvis, V);
    ApplyDirection(Rules.Strafe.CounterBone, -V);
}

event Tick(float DT)
{
    local name Seq;
    local int I;
    local float Frame, Rate, Speed, Heading;
    local bool Moving, NewBase, NativeUpper;
    local vector V;

    if (Subject == None || Subject.bDeleteMe || Subject.bTearOff || Subject.bPlayedDeath ||
        Subject.Health <= 0 || Subject.Mesh != BoundMesh || Subject.MeshInstance != BoundInstance ||
        (XP != None && XP.Species != BoundSpecies) || Subject.DrivenVehicle != None ||
        !Subject.bPhysicsAnimUpdate ||
        (Subject.Physics != PHYS_Walking && Subject.Physics != PHYS_Falling))
    {
        Destroy();
        return;
    }
    if (DT <= 0)
        return;
    V = Subject.Velocity;
    V.Z = 0;
    Speed = VSize(V);
    Moving = Speed > Rules.MoveThreshold;
    if (Moving)
    {
        Heading = SignedAngle(rotator(V).Yaw - Subject.Rotation.Yaw) / UnitsPerDegree;
        if (Abs(Heading) < 30)
            MoveDir = 0;
        else if (Abs(Heading) > 150)
            MoveDir = 1;
        else if (Heading < 0)
            MoveDir = 2;
        else
            MoveDir = 3;
    }
    Subject.GetAnimParams(0, Seq, Frame, Rate);
    NewBase = Seq != PreviousBase || Frame < PreviousFrame;
    if (Seq != PreviousBase)
    {
        bTaunt = false;
        for (I = 0; I < Subject.TauntAnims.Length; ++I)
            if (Seq != '' && Subject.TauntAnims[I] == Seq)
            {
                bTaunt = true;
                break;
            }
    }
    PreviousBase = Seq;
    PreviousFrame = Frame;
    if (Body.Spec.Clip == '')
        bDodging = false;
    UpdateAir(Seq, NewBase, Speed);
    UpdateHit(Seq, NewBase);
    NativeUpper = UpdateWeapon();
    UpdateTurn(DT, Moving);
    if (NativeUpper || bTaunt || Subject.bIsTyping ||
        (Subject.AnimAction != '' && Subject.AnimAction == Seq && !bAirborne && !bDodging))
    {
        // A native taunt or unknown weapon animation must remain visible.
        GroundSlot = '';
        StopLayer(Ground, GroundChannel);
        if (bTurning)
            StopLayer(Body, BodyChannel);
    }
    else
        UpdateGround(Moving, DT);
    UpdateRunUpper();
    UpdateLook(DT);
    UpdateLegs(Heading, Moving, DT);
    Advance(Ground, GroundChannel, DT);
    Advance(Body, BodyChannel, DT);
    Advance(Upper, UpperChannel, DT);
    Advance(Hit, HitChannel, DT);
}

defaultproperties
{
    bHidden=True
    bGameRelevant=True
    bStasis=False
    RemoteRole=ROLE_None
}
