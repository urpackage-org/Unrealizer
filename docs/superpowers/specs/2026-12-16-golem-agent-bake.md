# Golem agent bake — Unreal II → UT2004 (design, 2026-12-16)

## Problem
Unreal II motion = clips **+ Golem agent rules** (clip choice, start frame, rate, blend/hold, layer masks, look solvers). Prior ports copied clips only, then patched symptoms with IK/clamps/stock swaps. Result: stiff, frozen, waddling, bad aim. Facts: U2 pack `docs/findings.md` 2026-12-16; `work/u2_round3/code_diff/{DIFF.md,GOLEM_AGENTS.md}`; GAL text `work/u2_round3/golem_agents/`.

## Principle
**Pure copy + bake the agent.** Keep the Unreal II skeleton, bind pose and keyframes exactly (new v0.3.32 standard-quaternion IR). Every change to a UT2004 slot must come from an agent rule or a proven UT2004 engine requirement. No heuristic IK, no clamps, no stock-clip swaps on the bake path (stock fill only for slots with no U2 source at all, e.g. swim for rigs without it, hit flinches).

## Parts
1. **Reader (`assets/golem.rs` → new `assets/golem_agent.rs`)**
   - `read_gem_agent(raw) -> Option<String>`: `GemAgent` object, `TextLength` bytes of GAL source. Also embedded agents (Aida.gem).
   - `read_gem_scripts(raw) -> GemScripts`: 4 arrays — Script 48 B (`u32 name, u16 itemCount, u16 firstItem, f32 fps, f32 frames`), Item 32 B (`u32 ability, +8 u16 thread, u16 paramCount, +12 u32 firstParam, +16 flags` bit0 disabled), Param 16 B (`u32 name, u16 type, u16 count, u32 firstValue`), Value 4 B (int/float/string idx/object ref). Names → LGEM string table.
   - Resolve per action: child clip name, start frame (`@N`), fps, frames, rate, blend, keepset/hold, looping, mask, syncchannel, notifies.
   - CLI: `unrealizer golem-agent <file.gem> [--json]` dumps resolved actions (deterministic tooling; replaces manual `strings`/`dd`).
2. **Bake table (`ut2004_port/golem_bake.rs`)** — UT2004 slot ← agent action:
   - `RunF/B/L/R`, `WalkF/B/L/R`, `CrouchF/B/L/R`: agent clip, cycle rotated so frame 0 = agent start frame, playback fps = clip fps × agent rate (Armor run 21 × 0.89). Footstep notifies from agent `notify` times.
   - `Idle_Rifle`/`Idle_Biggun`/`Idle_Rest`: `AimFrwd_Fr01_<LG|SH>` (and `IdleWaitBreathe01_*` for rest).
   - `TurnL/TurnR` (+ crouch): agent turn clip at agent rate; right = reversed if agent reverses.
   - `Rifle_Aimed/Burst`, `Biggun_Aimed/Burst`: agent `U_N_<wpn>_Fire/FireRapid` clips, fire blend 0.07538 s baked as lead-in.
   - `Dodge*`, `DoubleJump*`, `WallDodge*`: synthesize from held pose with agent envelope (Armor: ease-in 0.4 s from the run pose, hold 0.4 s, ease-out 0.2 s; MercFem: Flip/FlipRoll clips as authored). Ease = linear weight ramp `dt/blend` (Engine.dll), slerp per bone.
   - `Jump*_Land`: agent landing (0.1 s blend + 0.1 s hold).
   - `Weapon_Switch`: agent `Activate`/`Deactivate`.
   - Hits: no U2 clip (ragdoll-driven) → short synthesized flinch on Spine1 subtree; report it as a deviation.
3. **Skeleton fixes that UT2004 engine needs (lossless)**
   - Thighs parented to `Spine` in U2 → UT2004 fire channel roots at `bip01 Spine` and would freeze legs. Reparent thighs to `Pelvis` with world-transform-preserving key recompute (0 vertex change, 0 world-pose delta, verified).
   - Bone renames to `Bip01 *` only (names, not transforms).
4. **Aim parity**: compare UT2004 `SetTwistLook` bone distribution (Spine1/Spine2/Head) with U2 `NodeLook2` (.5/.75/1, ±20/45/80). If UT2004 native differs, bake a correction into bind/rest orientation only if provably lossless; otherwise document.
5. **Gate (`golem_bake` audit)**: for each slot, world-space joint delta vs a reference produced by evaluating the agent on the original U2 clips (new parity exporter). Target 0.0° on copied clips; envelope clips within 0.5°. Emit `bake_report.json`.

## Wiring
`port-ut2004 --from unreal2 --golem-bake` (default for Unreal II once proven). Old heuristic path stays behind the flag for comparison only.

## Test characters
MarineMedium (ArmorAnims), Aida (own agent / MercFem), SkaarjLight (SkaarjAnims).
