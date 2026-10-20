---
title: "Unrealizer resume: restored from NAS pack, Phase C dispatched"
author: Jared
date: 2026-10-20
branch: feat/phase-c-gltf-folder
cost: { minutes: 1, tokens: 69972 }
---

## Decided
- Owner un-tabled Unrealizer only (2026-10-20); recorded in ~/CLAUDE.md, workflow-tools WORKSPACE.md, memory project-unreal-work-tabled.
- Restored from NAS pack `/mnt/truenas-nfs/archive/projects/UNREAL/uc2-archive-20261013/packs/Unrealizer.tar.zst` to ~/Projects/Unrealizer (158 MB).
- Next work = Character E2E Phase C (`convert --to gltf` one folder for MercFemaleA). Branch feat/phase-c-gltf-folder off main; dispatched to Sonnet via nexus-route (brief in session scratchpad).
- Skins: read PlayerSkins.utx read-only from the live UT2004 install (~/.steam/steam/steamapps/common/Unreal Tournament 2004/Textures/).

## Tried and ruled out
- `workspace path Unrealizer`: unknown (not inventoried while tabled).
- Pack path in memory (`projects/uc2-archive-20261013/packs`) is stale: folder was moved under `projects/UNREAL/` on 2026-10-14 21:50; `.verified`/sha markers did not survive.
- Restored checkout sat on merged branch feat/v1-cli-and-ue45-writer; its tests fail 4 (ue45 writer) — main is green (204 passed). Stale doc edits (nas-archive refs) stashed, not committed.

## Watch out
- GitHub jf1shh/Unrealizer is still archived with CI off: no push/PR until the owner unarchives it.
- Phase C proof needs UE 5.8 Interchange; UE 5.8 is only on the NAS (73 GB). Owner decision: restore it or accept an interim Blender/validator proof.
- Leftover worktree .worktrees/stage02-texture-writers and gone-upstream branches; clean only with owner OK.
