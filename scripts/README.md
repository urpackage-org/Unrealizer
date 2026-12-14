# Scripts

Helper scripts for testing and releasing. Most contributors only need `test-all`.

## Everyday

| Script | What it does |
|---|---|
| `test-all`, `test-all.ps1`, `test-all.bat`, `test_all.py` | Runs every automated check in tiers ([docs/testing.md](../docs/testing.md)) |
| `viewer-smoke.sh` | Opens the viewer offscreen on each Linux display and graphics backend |
| `sweep.py` | Converts and renders whole official game installs and reports failures ([docs/sweep.md](../docs/sweep.md)) |
| `gltf-validate.js` | Validates glTF files with the Khronos validator |
| `probe-package.py` | Dumps a package's header and tables from raw bytes |
| `texture-audit.sh` | Converts one texture and writes a PNG to compare in UnrealEd |
| `third_party_licenses.py` | Writes `THIRD-PARTY-LICENSES.txt` for release builds |

## Blender and Unreal Engine checks

| Script | What it does |
|---|---|
| `blender-roundtrip.py`, `blender-gltf-proof.py` | Loads Unrealizer glTF output in headless Blender and checks it |
| `blender-fbx-check.py`, `blender-fbx-anim-check.py` | Compares an FBX character and its animations with the glTF of the same character |
| `blender_pose_sheet.py` | Renders one pose of several characters side by side |
| `ue_fbx_skin_dump.py`, `fbx_skin_compare.py`, `fbx_anim_compare.py` | Imports FBX characters in UE 5 and compares what Unreal stored with the file |

## UT2004 character ports (in testing)

These need your own copies of UT2004 and the source games.

| Script | What it does |
|---|---|
| `port_roster.py` | Ports a game's whole character roster in one command |
| `port_voice_spec.py` | Writes voice specs from a character pack's voice classes |
| `make_ut2004_sandbox.sh` | Makes a UT2004 test copy that can't write into the real install |
| `safe_run.sh` | Runs a heavy job (UT2004 client, wine builds, ffmpeg) with memory, CPU and time limits |
| `parity_gate.py` | Checks ported characters against the source animations |
| `verify_ut2004_sandbox_matrix.py`, `verify_ut2004_fx_client.py` | Loads ports in a real UT2004 client and checks animations and effects |
| `check_ragdoll_bends.py` | Checks that ragdoll knees and elbows bend the right way |
| `compare_ut3_port_anims.py`, `release_lineup.py`, `lineup_review.py` | Side-by-side sheets and films of ports against the originals |
| `blender_u2_port_audit.py`, `u2_blender_audit_all.py`, `u2_360_inspect.py` | Unreal II ports next to the originals in Blender, from every angle |
| `unreal2_shots.sh` | Films Unreal II itself as the reference for its ports |

## Releasing

`release.sh`, `release.ps1`, `release.bat` and `release.py` cut a release through the GitHub API ([docs/releasing.md](../docs/releasing.md)).
