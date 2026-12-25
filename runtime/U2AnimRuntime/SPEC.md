# U2AnimRules generator contract

The declaration in [Classes/U2AnimRules.uc](Classes/U2AnimRules.uc) defines the interface. Emit one **concrete**, data-only class per mesh into `U2AnimRuntime/Classes/U2AnimRules_<MeshObjectName>.uc`. Use the mesh object's short Unreal name verbatim, including any `Mesh` suffix. The filename and class name must agree. Use only ASCII letters, digits and underscores. Short names must be nonempty and unique across the build, ignoring case. The class lives in **U2AnimRuntime**, separate from the character package, so the latter can load on its own.

The mutator spawns one replicated director. On each non-dedicated viewer, `FindRules` loads `U2AnimRuntime.U2AnimRules_` plus `Model.Name`, checks the full mesh path and caches matches. Misses expire after five seconds. The timer checks species before spawning the local driver. There is no class registry to edit. Rebuild the shared package with **all** desired subclasses and restart the match after a change. The generator takes both paths from the final UPL, including a custom voice species when present.

Use ordinary UT2004 `defaultproperties` syntax, one entry per line, contiguous zero-based indices, plain decimal numbers, `True` or `False`, and double quotes around paths and names with spaces. Times are game seconds. Angles are degrees. Names compare case-insensitively. Missing names are `None`. Omitted fields of new array entries start at zero, false or None. Replace inherited look records in full. Emit finite nonnegative times, valid skeleton roots and existing clips. The runtime trusts the skeleton data.

## Top level

| Field | Type | Meaning |
|---|---|---|
| MeshPath | string | Required exact object path from the UPL Mesh field, e.g. `U2R4MarineBake.U2R4MarineBakeMesh`. No type prefix or quotes inside the value. A mismatch disables binding. |
| SpeciesPath | string | Empty by default. If set, additionally require an xPawn with this exact species class path, e.g. `XGame.SPECIES_Merc`. A shared stock species alone never opts a mesh in. |
| Actions | array<ActionRule> | One record per mapped native slot. First match wins. Empty by default. |
| Holds | array<HoldRule> | Ambient weapon hold for each `WeaponIdle` and `Stance` (`Stand`, `Walk`, `Run`, `Crouch`, `CrouchWalk`). Use Clip, BlendIn and, for runs, bSyncAnimAll to enter at the ground phase. A missing row leaves the arms to the body clip. Generated rows use AmbientAlert, the state U2 sends for real players. Skaarj has only `Crouch`. HeavyArmor has `Stand` and `Run`. A hold that loses its row fades over its own BlendIn. Ports built beside a UT2004 install have no rows: every baked clip carries stock's arms instead. |
| Idles | array<IdleRule> | Standing idle choices. Empty keeps native idle. |
| Turns | array<TurnRule> | Standing turn buckets. U2's crouched state has no turn branch. Ports built beside a UT2004 install add one crouched row with stock's steps; others carry none. Empty leaves turn selection to UT. |
| Look | array<LookRule> | Ordered parent-to-child cumulative targets, optionally followed by two sibling eyes. Inherits four Armor records. Use the first LookCount records. |
| LookCount | int | Number of active parent-to-child entries, default 4. Set 0 to keep native torso control. Values greater than 6 or the available length also leave native control enabled. |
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
| bSyncAnimAll | bool | Copy the preceding ground cycle phase when entering this movement slot. Rate is already in the PSA. |
| bClearUpper | bool | Clear the controlled upper layer for this ground cycle. Preserve the native weapon clock and allow an ongoing burst to resume. |
| StillClip | name | Fire actions only. Plays this clip on the body and upper layers while the pawn stands or crouches still. Moving hands a looping shot back to Clip on the arms alone. None keeps every shot on the arms. A missing sequence is ignored. |
| StillBlendIn | float | Entry time for StillClip. |
| bPreMasked | bool | Upper actions only. True uses one Spine1 subtree at envelope weight because the keys already contain the graded mask. False uses the three runtime mask levels. Independent of whether a lead-in is baked. |

Ground selection uses the pawn's F/B/L/R `MovementAnims`, `WalkAnims`, `CrouchAnims` and `IdleCrouchAnim`. Supply matching rows such as `RunF`, `WalkB`, `CrouchR` and `Crouch` for rate-1 playback. Give a dodge the matching directional run row for its underlying cycle. Keep Hold zero for ground loops. GAL `syncchannel AnimAll` opts movement cycles into phase transfer. A missing ground row releases to native movement.

Air inputs come from `TakeoffStillAnim`, `TakeoffAnims`, `DodgeAnims`, `DoubleJumpAnims`, xPawn `WallDodgeAnims`, `Jump_Land` and `LandAnims`. Emit separate entries for all available directions. Ordinary midair playback stays native. A qualifying landing during a dodge waits until the dodge envelope ends. Another takeoff cancels the pending landing. For authored flips and moving lands, play the clip through or use its actual lock duration. Do not freeze it as if it were a two-frame pose.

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
| TurnRule.bClearUpper | bool | Fade the weapon hold out for the length of this turn. |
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

Require Spine2 below Spine1, Neck below Spine2 and both clavicles below Neck. Thighs must be outside this tree. Each UE2 stage has one root. For envelope weight W, use `A=.5W`, `B=.25W/(1-A)`, `C=.25W/(1-.75W)`. The second stage contributes to the remaining weight, so `A+(1-A)B=.75W`. The third level is the neck alone and uses C for a total of W. Both clavicles inherit it, so their own stages stay at zero. At full weight the three levels are .5, .5 and 1. This preserves the intended ramp even at partial weight.

With `bStockArms` (ports built beside a UT2004 install) the upper stages blend in global pose, so a shot keeps the barrel on the aim however far the run turns the hips, as stock does. The look chain then drops U2's velocity lead, which would swing the gun into every strafe, and halves the pitch on the spine and neck (not the head or eyes): stock tilts the gun half the aim angle.

## LookRule and StrafeRule

| Field | Type | Meaning |
|---|---|---|
| LookRule.Bone | name | Required controller bone in parent-to-child order. |
| LookRule.PitchScale, YawScale | float | Cumulative fractions of the requested pitch and yaw, before clamping. |
| LookRule.PitchLimit, YawLimit | float | Symmetric absolute angle limits relative to the clamp base, in degrees. Zero locks an axis, 180 permits the full signed range. |
| LookRule.PitchSpeed, YawSpeed | float | Per-axis response coefficients in inverse seconds. Zero snaps. Positive values use `1-exp(-speed*dt)`. |
| LookRule.PitchAxis, YawAxis | vector | Signed basis for one degree of input in SetBoneDirection space 0. X maps to rotator pitch, Y to yaw and Z to roll. Defaults (Z=1) and (Y=-1). Calibrate on the ported skeleton. |
| LookRule.BlendIn | float | Solver entry ramp in seconds, applied to the target before smoothing. |
| LookRule.bEye | bool | Independent eye target relative to the smoothed head. Neither eye contributes to the other. |
| LookRule.bHead | bool | Last non-eye row. Use the driver's optional local HeadTarget actor instead of the aim ray when available. |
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

The driver subtracts the preceding smoothed cumulative target before applying each body bone. The port uses the UT direction-controller basis of positive roll for pitch and negative yaw for yaw after the mesh origin change. This Euler approximation and the exponential response still need a visual comparison against U2. NodeLook2 stores pitch/yaw in X/Y. Legacy NodeLook stores roll/pitch/yaw, so use Y/Z. Armor ramps both solvers over 0.1 s. Skaarj uses 30/60/115° body limits and a legacy head with 180° limits and speeds 15/15. Aida uses MercFem's 180° weapon chain on the two shared spines and neck. Her own head uses scale 0.925, limits 45/45 and speeds 3/5. Both eyes have yaw limit 10 and speed 20. Weapon aim takes priority on overlapping spine bones. The separate story spine targets remain in JSON.

## Generated defaults and approximations

| Source | Runtime choice |
|---|---|
| Armor still | Three equal-weight poses per weapon family, 2–5 s between draws, 0.4 s in. |
| Aida still | Own three breathing poses with weights 3/1/1, 3–5 s, 0.5 s in. MercFem supplies movement and combat. |
| Skaarj still | Baked ambient pool with weights 2/2/1/2/1, outer 1–3 s timer, 0.3 s in. UT has no U2 ambient/lowered state. The nested normal/ambient choice is approximated by the selected pool. |
| Turns | Emit 0/45/90/135° for standing turns, using the large-weapon clips. Armor steps left in both directions, as U2 does. A crouched pawn keeps its crouch pose, or takes stock's steps from the crouched row when there is one. Reuse the baked pair across equivalent buckets. A turn occupies the body layer through release. Interpret Pawn.MinIsTurningRate 1000 as Unreal rotation units/s, or 5.493164°/s. The observed yaw gap approximates U2's desired rotation. |
| Unspecified transitions | Use the incoming run blend for idle, ground, switch and turn releases (0.2 s on Armor and MercFem, 0.4 s on Skaarj). A missing idle timer uses 2–5 s. MoveThreshold 5 and LandSpeed 100 are UT tuning values. |
| Fire and switch | Aimed plays once, Burst loops. Use raw `U2_<family>_<action>` with 0.07538 s in and xPawn's 0.12 s release. Skaarj borrows that entry time. Crouched shots use the crouch variant while retaining the native release trigger. The concatenated `Weapon_Switch` already has graded keys, so only it sets bPreMasked. |
| HeavyArmor | Still shots use StillClip with 0.1 s in. Burst loops the single shot because U2 repeats Fire for each one. Turns clear the hold. There are no walk or crouch holds. |
| Air and hits | All three directional dodge families share the raw held dodge where authored. Skaarj releases over 0.4 s. MercFem flips and rolls keep their own UT clips and a 1 s lock including the 0.3 s entry. Takeoff locks include their tween too. Moving lands advance on the raw clip clock for the 0.1 + 0.1 s envelope. Stationary landing holds key zero. Synthesized hit keys already include recovery. |
| **Unknown Skaarj twist** | RunL/RunR select forward keys and explicitly execute `set AnimUpper {}`. Emit bClearUpper on those two rows only, and on none when the clips carry stock's arms. WalkL/WalkR also use forward keys but keep their upper layer. Neither branch provides a yaw constant or a velocity-to-twist law. Disable the optional pelvis/spine controllers with Scale=0, Limit=0 and Speed=0. Lateral foot direction remains unverified. |

Footsteps already live in the character import script. The driver disables duplicate channel notifies. Swimming, midair cycles, death, gestures and unobservable alert/lowered variants stay outside the generated action table.

## Compilable excerpt

This excerpt shows a subset of generated MarineMedium rows. The generator also emits the remaining actions, the other holds, full look records and mask roots.

```uc
class U2AnimRules_MarineMediumMesh extends U2AnimRules;

defaultproperties
{
    MeshPath="MarineMedium.MarineMediumMesh"
    SpeciesPath="xGame.SPECIES_Merc"
    TurnRateThreshold=5.493164
    Idles(0)=(WeaponIdle=Idle_Rifle,Clip=Idle_Rifle,Weight=1)
    Turns(0)=(MinDegrees=0,LeftClip=TurnL,RightClip=TurnR,BlendIn=0.4,Hold=0,BlendOut=0.2)
    Holds(0)=(WeaponIdle=Idle_Rifle,Stance=Stand,Clip=U2_LG_AmbientAlert,BlendIn=0.5)
    Holds(2)=(WeaponIdle=Idle_Rifle,Stance=Run,Clip=U2_LG_AmbientAlertRun,BlendIn=0.5,bSyncAnimAll=True)
    Actions(0)=(Slot=RunF,Clip=RunF,BlendIn=0.2,Hold=0,BlendOut=0.2,bSyncAnimAll=True)
    Actions(1)=(Slot=DodgeF,Clip=U2_DodgeF,BlendIn=0.4,Hold=0.4,BlendOut=0.2,bPose=True,PoseFrame=0)
    Actions(2)=(Slot=Jump_Land,Clip=U2_Jump_Land,BlendIn=0.1,Hold=0.1,BlendOut=0,bPose=True,PoseFrame=0)
    Actions(3)=(Slot=Rifle_Aimed,Clip=U2_Rifle_Aimed,BlendIn=0.07538,Hold=0,BlendOut=0.12)
    Actions(4)=(Slot=Rifle_Burst,Clip=U2_Rifle_Burst,BlendIn=0.07538,Hold=0,BlendOut=0.12,bLoop=True)
    Actions(5)=(Slot=Weapon_Switch,Clip=Weapon_Switch,BlendIn=0.5,Hold=0,BlendOut=0.2,bPreMasked=True)
}
```
