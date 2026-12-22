// Data only. See SPEC.md for the generator contract and units.
class U2AnimRules extends Object abstract;

struct ActionRule
{
    var name Slot;              // Native signal, e.g. DodgeL or Rifle_Aimed
    var name Clip;              // Optional distinct runtime sequence
    var float BlendIn, Hold, BlendOut;
    var bool bPose;             // Sample PoseFrame instead of playing through
    var float PoseFrame;
    var bool bLoop;             // Sustained fire, released by the native channel
    var bool bSyncAnimAll;     // Inherit ground phase at entry only
    var bool bClearUpper;      // GAL set AnimUpper {} on this ground cycle
    var bool bPreMasked;        // Already contains the graded upper-body mask
    var name StillClip;         // Whole-body shot while not moving (HeavyArmor)
    var float StillBlendIn;
};

struct HoldRule
{
    var name WeaponIdle;        // Idle_Rifle or Idle_Biggun
    var name Stance;            // Stand, Walk, Run, Crouch or CrouchWalk
    var name Clip;
    var float BlendIn;          // Also the fade when a stance has no hold
    var bool bSyncAnimAll;      // Inherit ground phase at entry only
};

struct IdleRule
{
    var name WeaponIdle;        // None = either weapon family
    var name Clip;
    var int Weight;
};

struct TurnRule
{
    var float MinDegrees;
    var name LeftClip, RightClip;
    var bool bCrouched;
    var float BlendIn, Hold, BlendOut;
    var bool bClearUpper;       // GAL set AnimUpper {} for the whole turn
};

struct LookRule
{
    var name Bone;
    var float PitchScale, YawScale;
    var float PitchLimit, YawLimit;
    var float PitchSpeed, YawSpeed;
    var vector PitchAxis, YawAxis; // Direction controller components (pitch,yaw,roll)
    var bool bHead;
    var bool bEye;             // Local residual after the head, sibling eyes
    var float BlendIn;         // Solver channel weight on entry
};

struct UpperMask
{
    var name Spine1, Spine2, Neck, LeftClavicle, RightClavicle;
};

struct StrafeRule
{
    var name Pelvis, CounterBone;
    var float Scale, Limit, Speed;
    var vector YawAxis;
};

var string MeshPath, SpeciesPath;
var array<ActionRule> Actions;
var array<HoldRule> Holds;     // Optional ambient upper loop for each stance
var array<IdleRule> Idles;
var array<TurnRule> Turns;
var array<LookRule> Look;
var int LookCount;             // Active prefix of the inherited chain
var UpperMask Upper;
var StrafeRule Strafe;

var float IdleMin, IdleMax, IdleBlendIn, IdleBlendOut;
var bool bStockArms;           // Clips carry UT2004's arms: shots aim from the pawn, not the hips
var float TurnRateThreshold, MoveThreshold, LandSpeed;

defaultproperties
{
    IdleMin=2.0
    IdleMax=5.0
    IdleBlendIn=0.4
    IdleBlendOut=0.2
    TurnRateThreshold=45.0
    MoveThreshold=5.0
    LandSpeed=100.0
    LookCount=4
    Upper=(Spine1="Bip01 Spine1",Spine2="Bip01 Spine2",Neck="Bip01 Neck",LeftClavicle="Bip01 L Clavicle",RightClavicle="Bip01 R Clavicle")
    Look(0)=(Bone="Bip01 Spine1",PitchScale=0.5,YawScale=0.5,PitchLimit=20,YawLimit=20,PitchSpeed=10,YawSpeed=10,PitchAxis=(Z=1),YawAxis=(Y=-1))
    Look(1)=(Bone="Bip01 Spine2",PitchScale=0.75,YawScale=0.75,PitchLimit=45,YawLimit=45,PitchSpeed=10,YawSpeed=10,PitchAxis=(Z=1),YawAxis=(Y=-1))
    Look(2)=(Bone="Bip01 Neck",PitchScale=1,YawScale=1,PitchLimit=80,YawLimit=85,PitchSpeed=10,YawSpeed=10,PitchAxis=(Z=1),YawAxis=(Y=-1))
    Look(3)=(Bone="Bip01 Head",PitchScale=1,YawScale=1,PitchLimit=35,YawLimit=75,PitchSpeed=8,YawSpeed=6,PitchAxis=(Z=1),YawAxis=(Y=-1),bHead=True)
}
