# U2AnimRules generator contract

The declaration in [Classes/U2AnimRules.uc](Classes/U2AnimRules.uc) defines the interface. Emit one **concrete**, data-only class per mesh into `U2AnimRuntime/Classes/U2AnimRules_<MeshObjectName>.uc`. Use the mesh object's short Unreal name verbatim, including any `Mesh` suffix. The filename and class name must agree. Make short names unique across the build. The class lives in **U2AnimRuntime**, separate from the character package, so the latter can load on its own.

Use ordinary UT2004 `defaultproperties` syntax, one entry per line, contiguous zero-based indices, plain decimal numbers, `True` or `False`, and double quotes around paths and names with spaces. Times are game seconds. Angles are degrees. Names compare case-insensitively. Missing names are `None`. Omitted fields of new array entries start at zero, false or None. Replace inherited look records in full. Emit finite nonnegative times, valid skeleton roots and existing clips. The runtime trusts the skeleton data.

## Top level

| Field | Type | Meaning |
|---|---|---|
| MeshPath | string | Required exact object path from the UPL Mesh field, e.g. `U2R4MarineBake.U2R4MarineBakeMesh`. No type prefix or quotes inside the value. A mismatch disables binding. |
| SpeciesPath | string | Empty by default. If set, additionally require an xPawn with this exact species class path, e.g. `XGame.SPECIES_Merc`. A shared stock species alone never opts a mesh in. |
| Actions | array<ActionRule> | One record per mapped native slot. First match wins. Empty by default. |
| Idles | array<IdleRule> | Standing idle choices. Empty keeps native idle. |
| Turns | array<TurnRule> | Standing and crouched turn buckets. Empty leaves turn selection to UT. |
| Look | array<LookRule> | Ordered parent-to-child cumulative targets, up to four. Inherits four Armor records. Use the first LookCount records. |
| LookCount | int | Number of active parent-to-child entries, default 4. Set 0 to keep native torso control. Values greater than 4 or the available length also leave native control enabled. |
| Upper | UpperMask | Five subtree roots, default Bip01 names below. |
| Strafe | StrafeRule | Optional lower-body twist. Disabled by default. |
| IdleMin, IdleMax | float | Minimum and maximum time before another weighted draw, default 2 and 5. Require 0 < IdleMin <= IdleMax. |
| IdleBlendIn, IdleBlendOut | float | Ground-layer entry or idle-change tween and exit duration. Defaults 0.4 and 0.2. |
| TurnRateThreshold | float | Minimum absolute pawn yaw speed in degrees/s for small turns, default 45. At 45 degrees of accumulated turn or more, only the bucket threshold applies. The speed default is a runtime tuning choice. |
| MoveThreshold | float | Horizontal speed in UU/s above which the pawn moves, default 5 to reject jitter. |
| LandSpeed | float | Minimum preceding downward speed in UU/s for a falling to walking landing, default 100. |

## ActionRule

| Field | Type | Meaning |
|---|---|---|
| Slot | name | Required native trigger. Use the actual pawn slot name, never the GAL wrapper name. |
| Clip | name | Sequence on the current mesh. None means use Slot. Use a distinct name for an unmasked clip when the stock slot contains fallback weights. |
| BlendIn | float | Linear weight rise from zero. When replacing an active clip on the same layer, tween from its current pose. |
| Hold | float | Positive values keep the layer until BlendIn + Hold after start, even with a short clip. Zero waits for the one-shot to end or the loop's release signal. |
| BlendOut | float | Time to fade from weight one to zero. Zero releases instantly. |
| bPose | bool | Play at zero rate and sample PoseFrame. Requires positive Hold, with bLoop false. Use for a held dodge or stationary land. |
| PoseFrame | float | Normalized UT sequence position for bPose. Use zero for the first key or a verified full-weight sample in a fallback envelope. UT frame i in an N-frame sequence is i/N. |
| bLoop | bool | Set for sustained channel-1 fire. Use Hold=0. Ground cycles loop implicitly. Leave false on other actions. |
| bPreMasked | bool | Upper actions only. True uses one Spine1 subtree at envelope weight because the keys already contain the graded mask. False uses the three runtime mask levels. Independent of whether a lead-in is baked. |

Ground selection uses the pawn's F/B/L/R `MovementAnims`, `WalkAnims`, `CrouchAnims` and `IdleCrouchAnim`. Supply matching rows such as `RunF`, `WalkB`, `CrouchR` and `Crouch` for rate-1 playback. Give a dodge the matching directional run row for its underlying cycle. Keep Hold zero for ground loops. New movement cycles inherit ground phase. A missing ground row releases to native movement.

Air inputs come from `TakeoffStillAnim`, `TakeoffAnims`, `DodgeAnims`, `DoubleJumpAnims`, xPawn `WallDodgeAnims`, `Jump_Land` and `LandAnims`. Emit separate entries for all available directions. Ordinary midair playback stays native. A dodge takes priority over a landing while its envelope runs. For authored flips and moving lands, play the clip through or use its actual lock duration. Do not freeze it as if it were a two-frame pose.

Weapon inputs are the actual sequences played on channel 1, typically `Rifle_Aimed`, `Rifle_Burst`, `Biggun_Aimed`, `Biggun_Burst` and `Weapon_Switch`. Map the names used by the target pawn. Unmapped channel-1 actions retain native control. Register `HitF`, `HitB`, `HitL`, `HitR` and optionally `Hit_Head` for the Spine1 reaction layer. No GAL U2_Hit clip exists. Synthesized flinches approximate U2_HitRagdoll.

### Avoid applying a bake twice

- All runtime copies use rate 1. Start frame, reversal and speed already belong to the keys and sequence metadata.
- Prefer raw upper clips for runtime masking. For raw Armor fire use `BlendIn=0.07538`. For an already eased, masked fallback use `BlendIn=0,bPreMasked=True`. An already graded clip cannot recover the raw pose relative to a different moving base.
- For an Armor held dodge use 0.4 in, 0.4 hold and 0.2 out. For a stationary land use 0.1 in and 0.1 hold. Supply a raw pose or sample the plateau of the baked clip. Do not advance a second envelope inside the runtime envelope.
- A zero Hold with a playable one-shot uses UT's sequence end. The driver never guesses frame counts. For a lock measured from action start, subtract BlendIn before emitting a positive Hold.

## IdleRule and TurnRule

| Field | Type | Meaning |
|---|---|---|
| IdleRule.WeaponIdle | name | Require this `Pawn.IdleWeaponAnim`, e.g. `Idle_Rifle` or `Idle_Biggun`. None joins every weapon pool. |
| IdleRule.Clip | name | Required loopable sequence or held idle variant. Missing clips are skipped. |
| IdleRule.Weight | int | Positive relative integer weight. Armor's three AimFrwd variants have equal weights. Repeats are allowed. |
| TurnRule.MinDegrees | float | Inclusive minimum absolute yaw gap between planted feet and pawn, 0 to 180. Greatest qualifying value wins within the stance. Use 0, 45, 90, 135 for GAL buckets when distinct. |
| TurnRule.LeftClip, RightClip | name | Required baked left and right sequences. Negative signed yaw selects left. A reversed right turn must already be reversed in the bake. |
| TurnRule.bCrouched | bool | True only for the crouch table. |
| TurnRule.BlendIn, Hold, BlendOut | float | Same timing as ActionRule. Zero Hold plays one turn to completion. |

Idle choices are local. Distinct source poses must exist as separate UT sequences. Use one entry for a single-pose agent. A new turn requires a nonzero signed yaw gap. UT simulated proxies do not expose U2's intended turn angle, so the driver estimates it from observed yaw.

## UpperMask

| Field | Type | Default subtree root |
|---|---|---|
| Spine1 | name | Bip01 Spine1 |
| Spine2 | name | Bip01 Spine2 |
| Neck | name | Bip01 Neck |
| LeftClavicle | name | Bip01 L Clavicle |
| RightClavicle | name | Bip01 R Clavicle |

Require Spine2 below Spine1 and the three full-weight branches below Spine2. Thighs must be outside this tree. Each UE2 stage has one root. For envelope weight W, use `A=.5W`, `B=.25W/(1-A)`, `C=.25W/(1-.75W)`. The second stage contributes to the remaining weight, so `A+(1-A)B=.75W`. The last three disjoint roots each use C for a total of W. At full weight the three levels are .5, .5 and 1. This preserves the intended ramp even at partial weight.

## LookRule and StrafeRule

| Field | Type | Meaning |
|---|---|---|
| LookRule.Bone | name | Required controller bone in parent-to-child order. |
| LookRule.PitchScale, YawScale | float | Cumulative fractions of the requested pitch and yaw, before clamping. |
| LookRule.PitchLimit, YawLimit | float | Symmetric absolute angle limits relative to the clamp base, in degrees. Zero locks an axis, 180 permits the full signed range. |
| LookRule.PitchSpeed, YawSpeed | float | Per-axis response coefficients in inverse seconds. Zero snaps. Positive values use `1-exp(-speed*dt)`. |
| LookRule.PitchAxis, YawAxis | vector | Signed basis for one degree of input in SetBoneDirection space 0. X maps to rotator pitch, Y to yaw and Z to roll. Defaults (Z=1) and (Y=-1). Calibrate on the ported skeleton. |
| LookRule.bHead | bool | Last row only. Use the driver's optional local HeadTarget actor instead of the aim ray when available. |
| StrafeRule.Pelvis | name | Pelvis subtree to rotate, typically Bip01 Pelvis. |
| StrafeRule.CounterBone | name | First torso ancestor below the pelvis, typically Bip01 Spine. Receives the opposite delta. Must be distinct from Look bones. |
| StrafeRule.Scale | float | Fraction of velocity heading to apply. Zero disables both controllers. |
| StrafeRule.Limit | float | Maximum absolute twist in degrees. |
| StrafeRule.Speed | float | Same response rule as LookRule, including zero for snap. |
| StrafeRule.YawAxis | vector | Signed yaw basis in the same convention as LookRule. |

| Armor bone | Pitch/yaw scale | Pitch/yaw limit | Pitch/yaw speed |
|---|---|---|---|
| Bip01 Spine1 | .5 / .5 | 20 / 20 | 10 / 10 |
| Bip01 Spine2 | .75 / .75 | 45 / 45 | 10 / 10 |
| Bip01 Neck | 1 / 1 | 80 / 85 | 10 / 10 |
| Bip01 Head | 1 / 1 | 35 / 75 | 8 / 6 |

The driver subtracts the preceding smoothed cumulative target before applying each bone. This approximates the original solver with Euler deltas. MercFem's legacy NodeLook uses 180-degree limits and head speeds 15/15. Override those rows for the actual agent. For Skaarj, fold backward heading into ±90 degrees, then scale and clamp. A starting calibration is `Strafe=(Pelvis="Bip01 Pelvis",CounterBone="Bip01 Spine",Scale=1,Limit=85,Speed=10,YawAxis=(Y=-1))`. These Skaarj numbers need rig-specific validation. The available GAL did not establish their exact values.

## Compilable example

This partial example uses the Marine test package and fallback keys. Its idle look-around, turn threshold, switch release and fire release illustrate configuration choices. Generate the remaining directional and weapon rows from the actual export.

```uc
class U2AnimRules_U2R4MarineBakeMesh extends U2AnimRules;

defaultproperties
{
    MeshPath="U2R4MarineBake.U2R4MarineBakeMesh"
    Idles(0)=(WeaponIdle=Idle_Rifle,Clip=Idle_Rifle,Weight=1)
    Idles(1)=(WeaponIdle=Idle_Biggun,Clip=Idle_Biggun,Weight=1)
    Idles(2)=(Clip=Idle_Character01,Weight=1)
    Turns(0)=(MinDegrees=12,LeftClip=TurnL,RightClip=TurnR,BlendIn=0.4,BlendOut=0.2)
    Actions(0)=(Slot=RunF,BlendIn=0.2,BlendOut=0.2)
    Actions(1)=(Slot=DodgeF,BlendIn=0.4,Hold=0.4,BlendOut=0.2,bPose=True,PoseFrame=0.5)
    Actions(2)=(Slot=Jump_Land,BlendIn=0.1,Hold=0.1,bPose=True,PoseFrame=0.75)
    Actions(3)=(Slot=Rifle_Aimed,bPreMasked=True,BlendOut=0.12)
    Actions(4)=(Slot=Rifle_Burst,bPreMasked=True,bLoop=True,BlendOut=0.12)
    Actions(5)=(Slot=Weapon_Switch,bPreMasked=True,BlendOut=0.2)
    Actions(6)=(Slot=HitF,Hold=0.05,BlendOut=0.24)
}
```

For an unmasked runtime sequence replace the corresponding example entry with e.g. `Actions(3)=(Slot=Rifle_Aimed,Clip=U2_Rifle_Fire,BlendIn=0.07538,BlendOut=0.12)` only if that clip was exported.
