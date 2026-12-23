# Test results

Every official game install we have, converted from start to finish on 2026-12-17. Tested commit: `5c8b43e` (after v0.3.32). This page doesn't cover v0.3.33 and v0.3.34, which came later.

17,270 of 17,448 packages opened. Of 256,904 assets tried, 239,748 passed, 15,187 converted with a warning and 1,969 failed. Of the failures, 1,968 are Unreal Championship 1 sounds.

- **Pass:** converted, and the automatic checks found nothing wrong.
- **Warning:** converted, but something looks off, such as a missing texture.
- **Fail:** did not convert.

A pass is an automatic check. It does not mean someone looked at the result or tried it in the game.

## By game

Each cell is pass / warning / fail. A dash means nothing of that kind was tested.

| Game | Packages opened | Characters and animated meshes | Static meshes | Animations | Maps | Textures | Sounds | Music | Scripts |
|---|---|---|---|---|---|---|---|---|---|
| UT99 (PC) | 273 of 273 | 452/99/0 | - | - | 4/79/0 | 6584/45/0 | 1665/0/0 | 30/0/0 | 4317/0/0 |
| UT99 (Dreamcast) | 6 of 6 | 206/51/0 | - | - | 0/79/0 | 1198/10/0 | 522/0/0 | - | 530/0/0 |
| UT99 (PS2) | 5 of 5 | - | - | - | 2/54/0 | 388/0/0 | - | - | - |
| Unreal Gold | 238 of 238 | 337/57/0 | - | - | 14/84/0 | 4195/37/0 | 1183/0/0 | 49/0/0 | 1390/0/0 |
| Unreal II | 319 of 319 | - | 2331/283/0 | - | 34/27/0 | 3438/232/0 | 3716/0/0 | 1919/0/0 | 1317/0/0 |
| Unreal Championship (Xbox) | 165 of 165 | 45/1/0 | 94/22/0 | 23/0/0 | 0/33/1 | 1775/87/0 | 4685/0/1968 | - | 1252/0/0 |
| UT2004 | 835 of 835 | 177/26/0 | 5816/367/0 | 112/0/0 | 83/48/0 | 9724/601/0 | 4257/5/0 | 64/0/0 | 9800/0/0 |
| Unreal Championship 2 (Xbox) | 302 of 480 | 135/10/0 | 2071/279/0 | 81/0/0 | 70/52/0 | 3825/131/0 | 228/0/0 | - | 513/0/0 |
| UT3 (PC) | 953 of 953 | 1327/10/0 | 11053/4194/0 | 1347/0/0 | 2/130/0 | 15069/157/0 | 58968/0/0 | - | 6054/0/0 |
| UT3 (PS3) | 117 of 117 | 692/2/0 | 5458/2785/0 | 384/0/0 | 0/94/0 | 5085/30/0 | 4384/0/0 | - | - |
| UT3 (Xbox 360) | 420 of 420 | 667/2/0 | 6637/3486/0 | 384/0/0 | 0/112/0 | 6723/173/0 | 23274/0/0 | - | - |
| UDK | 283 of 283 | 30/1/0 | 522/149/0 | - | 28/12/0 | 2288/402/0 | 701/0/0 | - | 2368/0/0 |
| UT4 | 13354 of 13354 | 77/3/0 | 1613/608/0 | - | 36/2/0 | 2547/36/0 | 1379/0/0 | - | - |
| **Total** | **17270 of 17448** | **4145/262/0** | **35595/12173/0** | **2331/0/0** | **273/806/1** | **62839/1941/0** | **104962/5/1968** | **2062/0/0** | **27541/0/0** |

Weapons are included in the mesh columns: 1631 passed, 776 had warnings and none failed.

Not tested: UT2003 (we have no copy) and UE5 (no official game files).

## Other checks

| Check | Result |
|---|---|
| glTF files through the Khronos validator | 14,990 checked, 75 with errors |
| Rust tests | 1,334 passed, 1 ignored |
| Scripted viewer click-throughs | 17 passed |
| Viewer start on Wayland and X11, Vulkan and OpenGL, and after losing the GPU | 6 of 6 passed on software rendering, repeated on v0.3.34 |
| Example recipes | 13 passed, 1 skipped |
| Blender import, export and re-import | 6 passed |
| UT2004 compile of a mixed character | passed on the second try; the first test copy had no `UT2004.ini` |
| Fuzzing, 10 minutes per target | package, texture and UE4/UE5 mesh readers: no crashes. 3D print: 1 |

## Known problems

- `unrealizer render` draws about 8,500 static meshes white, though they were textured in an early December run. The change came in v0.3.16.
- 3D-print splitting can hang on a tiny broken mesh.
- 74 map glTF files have color values above 1.0, which the validator rejects. One UT2004 map (ONS-FrostBite) has an empty data block.
- With `UNREALIZER_NO_GAME_SEARCH=1`, maps lose their own game folder and render white.
- `mix --game-dir` doesn't override a game found through Steam.
- 1,968 Unreal Championship sounds and 178 Unreal Championship 2 `.xwb` sound banks can't be read yet.

To run the same tests on your own games, see the [sweep guide](sweep.md) and [testing guide](testing.md).
