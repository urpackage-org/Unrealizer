# Plan: test every asset of every supported game

Status: owner answered the open questions on 2026-12-03 (section 7). Tooling built in `scripts/sweep.py` (docs/sweep.md).

Goal: run every asset of every game Unrealizer supports through the tool, and
end with one row per asset that says pass, warning, fail, or skipped (with the
reason). "No asset left unlisted" is the bar.

## 1. Games and where the files are

| Game | Source on this machine | Packages | Ready? |
|---|---|---|---|
| Unreal Gold | Steam install | 238 | yes |
| UT99 | Steam install | 274 | yes |
| Unreal II | Steam install | 316 | yes |
| UT2004 | Steam install | 1,001 | yes |
| UT3 (PC) | Steam install | 953 | yes |
| UT3 (PS3) | NAS `urPackage-source-games/extracted/UT3_PS3` | 117 | yes |
| UT3 (Xbox 360) | NAS `urPackage-source-games/extracted/UT3_Xbox360/disc` | 420 | yes |
| UT4 pre-alpha | NAS `projects/UNREAL/UnrealTournament4` (one big .pak) | 1 pak | yes |
| UC2 (Xbox) | NAS `projects/UNREAL/UC2004` content tree (about 160 packages) and the disc image in `disc-dumps/` | ~160 | yes, need to confirm the tree is the full disc |
| UC1 (Xbox) | NAS `disc-dumps/uc1-xbox-xiso-20261130` (7z of the disc) | 139 inside `XBoxGame.umd` | needs unpacking to scratch |
| UT2004 top-50 mods | NAS `community-mods/ut2004-top50` | 2,453 | done in v0.3.3, re-run as a regression |
| UT99 Dreamcast | NAS `projects/UNREAL/UT Dreamcast` (7z of the GD-ROM dump) | on the disc | yes, the sweep reads the GD-ROM |
| UT99 PS2 | NAS `projects/UNREAL/UT99Playstation` (two `.UMD` containers) | in the containers | yes |
| UE5 | - | - | skipped by the owner for this test |
| UT2003 | not found | - | not tested |
| UDK | not installed | - | owner allows installing it; not done yet |

Missing games are listed in the final report as "not tested: no files", not
silently dropped.

## 2. Asset classes

Characters (skeletal meshes), vertex meshes (UE1), weapons, static meshes,
animations, textures, materials, sounds, music, maps, UnrealScript classes.
Anything else found in a package (fonts, particle emitters, Karma physics,
procedural textures, cubemaps) is listed and counted as "skipped: not
supported" so the totals add up.

## 3. What "displays properly" means, and the checks

Every check is automatic. A person only looks at contact sheets of the flagged
items, plus a random sample of the passes.

| Class | Displays properly means | Fail | Warning |
|---|---|---|---|
| Any package | opens and lists its exports | unreadable, panic, timeout | partial read |
| Skeletal / vertex mesh | converts to glTF, renders, something is drawn, textured | convert or render error, blank render, zero triangles, NaN or huge bounds | mostly white (untextured), magenta (missing texture), very thin sliver in frame (bad framing or exploded verts) |
| Weapon | same as mesh; first- and third-person meshes both counted | same | same |
| Static mesh | same as mesh, plus collision hulls written when present | same | same |
| Animation | every sequence exports; render one mid frame; pose differs from the rest pose; mesh bounds stay within a sane multiple of the rest bounds | export error, exploded pose, zero frames | pose identical to rest (animation did nothing) |
| Texture | PNG written at the size the package declares | cannot decode, wrong size, zero bytes | one solid colour, fully transparent |
| Material | every texture it points at resolves | - | unresolved texture reference |
| Sound | WAV/OGG written, header parses, has samples | unreadable, empty | silent (all zero), under 10 ms |
| Music | module or OGG written and non-empty | empty or unreadable | - |
| Map | converts to a glTF scene, overview render and in-map shot are not blank | convert or render error, blank render | unresolved textures, missing placed meshes |
| Script | class source extracted | extractor error | no source in package (noted, not a failure) |

New checks compared with today's tool: animations, zero-triangle and bounds
checks, texture size, silent sounds, music, materials, and the "everything
else" count.

## 4. Tool changes (extend `scripts/sweep.py`)

1. **Asset ledger.** One line per asset in `assets.jsonl`: game, package,
   object, class, status, reason, path of its render. This is what makes
   "every single asset" checkable: ledger rows must equal the export count
   from `unrealizer list`.
2. **New checks** from the table above.
3. **More sources.** Xbox disc images and the UC1 `.umd` unpack to scratch;
   PS3 / Xbox 360 UT3 trees; the UT4 pak with `--ue ut4`.
4. **Coverage matrix.** `report` adds `MATRIX.md`: game x asset class, with
   pass / warning / fail / skipped counts, plus the list of games with no files.
5. **`sweep.py all`.** One command that finds every source in section 1 and
   runs them in order, smallest first, with `--resume`.
6. Carry-overs from the mod sweep: score "saved empty" meshes as notes, retry
   PNGs that fail to open right after an NFS write.

Where the CLI itself cannot do something the plan needs (for example batch
does not yet render UE3/UE4 static meshes or maps), the ledger records
"skipped: not supported" first. Bugs get fixed in follow-up PRs; new features
wait for the freeze to lift.

Tests: the existing stub-CLI unit tests grow to cover the ledger, the new
checks and the matrix. No game files, no GPU in CI.

## 5. Running it

- Uses the v0.3.3 release build from this repo (the `unrealizer` on PATH is
  0.2.1 and will be updated first).
- Output goes to the NAS: `/mnt/truenas-nfs/archive/UNREAL/asset-sweep/<date>/<game>/`
  (15 TB free). Nothing is written into a game install. No game files in git.
- One GPU job at a time (renders use the GPU), run in the background with
  `--resume`. Rough size: about 3,500 stock packages plus the 2,453 mod
  packages. Expect many hours; it can run overnight.
- Order: Unreal Gold, UT99, Unreal II, UT2004, UT3 PC, UT3 consoles, UT4,
  UC2, UC1, UE5 samples, then the mod regression.

## 6. What you get

- `MATRIX.md`: the one-page scoreboard.
- `REPORT.md` per game: failures grouped by cause, with counts.
- `assets.jsonl`: every asset, one row.
- Contact sheets of every flagged render, and review sheets of all renders.
- A bug list in `docs/findings.md`, synced to the Unreal canon.

## 7. Owner's answers (2026-12-03)

1. UE5: skip it for this test.
2. UT99 Dreamcast and PS2 are on the NAS: include them. UT2003: no copy, not
   tested. UDK: may be installed if needed.

Changes from the draft: the texture size check is dropped (the CLI has no
command that prints a texture's size), and UE1 vertex meshes get no pose shot
(`render` does not play vertex animation).
