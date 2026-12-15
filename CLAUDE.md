# Unrealizer

Universal Unreal Engine asset conversion tool (UE1 through UE5).

## Project structure

This project uses ICM (Interpretable Context Methodology) for AI-assisted development.

- Start at `CONTEXT.md` to find the right development stage
- Character E2E (HumanFemaleA / MercFemaleA): `docs/superpowers/specs/2026-09-17-one-character-e2e.md` — Phases A–C done (C Blender-proven, UE 5.8 Interchange pending); D1–D2 done, D3a Skeleton payload done, D3b Skeleton .uasset next
- Read `IDENTITY.md` for a full workspace map
- Stage contracts live in `stages/01-foundation/` through `stages/08-integration/`
- Shared config in `_config/` (conventions, glossary, format versions, prior art)
- Rust source code in `crates/` (unrealizer-core, unrealizer-cli, unrealizer-viewer)

## Key commands

```
cargo build                    # Build all crates
cargo test                     # Run all tests
cargo run -p unrealizer-cli -- scan <file|folder>   # Start here: game, contents, exact convert command
cargo run -p unrealizer-cli -- support [<game>] [--markdown]   # Per-game support + quirks (docs/games.md)
cargo run -p unrealizer-cli -- unpack <x.umod|.ut4mod|.umd> [-o <dir>]   # UMOD containers (UC1 XBoxGame.umd)
cargo run -p unrealizer-cli -- info <package>   # Dump package metadata
cargo run -p unrealizer-cli -- list <package>   # List package exports
cargo run -p unrealizer-cli -- export <pkg> -o out.gltf  # Character (UE1-5) -> glTF
cargo run -p unrealizer-cli -- export-mesh <pkg> -o out.fbx   # UE1 vertex mesh, UE2/UE3 StaticMesh, or UE4/UE5 mesh -> FBX
cargo run -p unrealizer-cli -- export-mesh <pkg> -o out.gltf  # Same mesh types -> glTF
cargo run -p unrealizer-cli -- --game <Paks> [--ue X.Y] [--usmap F] [--aes-key K] export-mesh|export-texture <in-archive path> -o out  # UE4/UE5 (docs/ue4-ue5.md); also scan/batch/convert .umap
cargo run -p unrealizer-cli -- export-texture <pkg> [obj] -o out.png  # Texture -> PNG/TGA/EXR
cargo run -p unrealizer-cli -- convert <src> --to ue45 -o <out>  # Convert
cargo run -p unrealizer-cli -- convert <src> --asset <Name> --to gltf --skins <PlayerSkins.utx> -o <out-dir>  # UE2 character/weapon or UE1 LodMesh -> one glTF folder
cargo run -p unrealizer-cli -- convert <src> --asset <Name> --to gltf|fbx --bake-skeletal game-ready|high-fidelity|lossless [--ref-rig <rig.psk>] [--max-bones N] -o <out-dir>  # UE1 vertex animation -> skeletal rig + bone anims
cargo run -p unrealizer-cli -- convert <src> --asset <Name> --to fbx -o <out-dir>   # UE1-3 skinned character -> binary FBX, every skin weight (no 4-bone cap), bind pose, skeletal takes + <Name>_Anims/<Seq>.fbx (one per animation, for Unreal)
cargo run -p unrealizer-cli -- convert <pkg> --asset <Name> --to fbx -o <out-dir>   # UE2-UE5 StaticMesh or UE4/UE5 SkeletalMesh -> binary FBX 7.4 in cm
cargo run -p unrealizer-cli -- convert <pkg> --asset <StaticMesh> --to gltf -o <out-dir>    # UE2/UE3 static mesh (+ UCX_ collision)
cargo run -p unrealizer-cli -- convert <pkg> --asset <StaticMesh> --to ut2004 -o <UT2004>   # ASE + TGA + #exec script for ucc make
cargo run -p unrealizer-cli -- convert <Map.unr> --to gltf [--search <dir>] -o <out-dir>  # UT99 map -> glTF scene + map.json
cargo run -p unrealizer-cli -- convert <X.mac|DATAnn.3d|X_d.3d> --to gltf -o <out-dir>   # Loose UE1 vertex mesh (1995-98 dev files): import script gives names, moves and PCX skins; also render/scan/viewer
cargo run -p unrealizer-cli -- convert <1995 UNREAL.UNR> --asset <Dragon> --to gltf -o <out-dir>   # 1995 "Unreal Resource" tech-demo file: models + skins; also list/info/scan/render/export-texture
cargo run -p unrealizer-cli -- export-sound <pkg> [obj] -o out.wav  # Sound/Music (UE1-5) -> WAV/OGG/module; --all -o <dir>, --wav
cargo run -p unrealizer-cli -- pack-sound <a.wav b.ogg> --to ut99|ut2004 -o Pkg.uax  # WAV/OGG -> .uax
cargo run -p unrealizer-cli -- mix <recipe.json> -o <out-dir> [--install <dir>]  # Character part mixer (docs/character-mixer.md); weapon recipes: docs/weapon-mixer.md
cargo run -p unrealizer-cli -- weapon-info <pkg> [--class <C>|--asset <Mesh>]  # Weapon part split
cargo run -p unrealizer-cli -- print <pkg|.gltf|recipe.json> [--anim A --frame N] [--height MM] [--base round] -o out.3mf  # 3D print (docs/3d-printing.md)
cargo run -p unrealizer-cli -- build-map <map.json>|--starter DM-X -o <out-dir> [--game ut99|ut2004]  # Map builder -> UnrealEd .t3d + glTF (docs/map-builder.md)
cargo run -p unrealizer-cli -- games [<dir>...]                  # Detected game installs + install support
cargo run -p unrealizer-cli -- recipe check|gallery ...          # Shareable recipes (docs/recipes/README.md)
cargo run -p unrealizer-cli -- batch <dir> -o <out-dir> [--check] [--search <dir>]  # Whole install/mod folder -> glTF/PNG/WAV + batch-report.json (docs/batch.md)
cargo run --release -p unrealizer-viewer -- [folder|package|.gltf]  # 3D viewer GUI (docs/viewer)
cargo run --release -p unrealizer-cli -- render <asset> [--recipe r.json] [--style neon] -o shot.png  # Photo-mode render (docs/viewer/photo-mode.md)
cargo run --release -p unrealizer-cli -- movie matinee|import <map> [-o out.movie.json]   # Map cutscenes (UE2 Matinee, UE1 InterpolationPoint paths) -> shot files (docs/movie.md)
cargo run --release -p unrealizer-cli -- movie preset orbit|dolly|flythrough <asset|map> -o x.movie.json [--render x.mp4]   # Shot templates
cargo run --release -p unrealizer-cli -- movie duel <map> --a <char.ukx> --a-asset X --a-weapon minigun --b ... --b-weapon shock -o duel.movie.json [--render duel.mp4]   # Two-fighter action scene: acting, weapons, effects, sound
cargo run --release -p unrealizer-cli -- movie render <x.movie.json> -o out.mp4 [--draft] | movie frame <x.movie.json> -t S -o f.png   # Film a shot file / check one moment
cargo run -p unrealizer-cli -- script extract <Pkg.u> -o <dir>   # UnrealScript source out of a package (docs/unrealscript.md)
python3 scripts/sweep.py run <install|mod|archive>... --out <dir> && python3 scripts/sweep.py report <dir>  # Batch-test many packages: convert, scripts, renders, checks (docs/sweep.md)
python3 scripts/sweep.py all --out <dir> [--sources sources.json]   # Every supported game: asset ledger + MATRIX.md (docs/sweep.md)
python3 -m unittest discover blender/tests     # Blender add-on (blender/README.md); blender_smoke.py runs it in Blender
python3 scripts/probe-package.py <package>     # Raw header/tables (does not use our parser)
scripts/ask_canon.sh "layout question"         # Nexus unreal_canon; verify hits
~/Projects/nexus/backend/venv/bin/python scripts/sync_project_canon.py --source <abs.md> --query "<probe>" --out .canon_sync/<run>  # Write reviewed notes to the canon
scripts/texture-audit.sh <package> [object]    # Cooked .uasset + companion PNG
blender -b --factory-startup --python scripts/blender-gltf-proof.py -- <x.gltf> <out-dir>  # Headless import proof + render
blender -b --factory-startup --python scripts/blender-fbx-check.py -- <x.fbx> <x.gltf> <out.json> [shot.png]  # FBX vs glTF: positions, bones, weights
blender -b --factory-startup --python scripts/blender-fbx-anim-check.py -- <x.fbx> <x.gltf> <out.json> [max_actions]  # FBX takes vs glTF animations: skinned vertices at start/mid/end
RIG_IN=<dir> RIG_OUT=<dir> UnrealEditor-Cmd <P>.uproject -run=pythonscript -script=<abs>/scripts/ue_fbx_skin_dump.py -nullrhi -unattended && python3 scripts/fbx_skin_compare.py <x.fbx> <dump.json>  # UE import keeps every weight; imports <Name>_Anims/*.fbx onto the skeleton too
python3 scripts/fbx_anim_compare.py <convert-out-dir> <dump.json>   # UE AnimSequences vs the FBX takes (bone positions, length, frames)
scripts/sync-test-assets.sh                    # Copy curated samples from ~/Projects/Unreal
```

## Reference projects

When implementing format parsing, consult:
- `python3 scripts/probe-package.py <file>` first if a real sample fails to parse (`info`/`list` share this crate's parser)
- `scripts/ask_canon.sh` then `_config/prior-art.md` (UEViewer for UE1-3, CUE4Parse for UE4/5) and the sample bytes
- Skill: `.grok/skills/unreal-format-research/SKILL.md`

## Development workflow

Follow ICM stages sequentially. Each stage's `CONTEXT.md` defines:
- **Inputs**: what to read before starting
- **Process**: numbered steps to follow
- **Outputs**: what to produce
- **Audit**: pass/fail criteria

At every milestone (stage audit done, or a user-declared checkpoint), follow
[shared/documentation-maintenance.md](shared/documentation-maintenance.md):
update the docs, commit on the feature branch, push, and merge to `main`.
Do not leave finished milestone work unmerged.

### Release & workflow notes

- `python3 scripts/release-prep.py check|bump|verify|stage|public-sync|hub-check|hub-bump|tidy` — deterministic version check/bump, scrubbed public staging, Mod Hub link/privacy checks, and leftover `/tmp` cleanup.
- `python3 scripts/showcase_build.py check|build|contact-sheet|sync-hub` — rebuilds/checks the 10 cross-engine showcase mixes cleanly inside `TemporaryDirectory`, composites a single 10-tile contact sheet for 1-read review, and exports `1280x720` JPEGs to `urpackage.github.io`.
- `python3 scripts/wait-ci.py <run-id> ... --repo urpackage-org/Unrealizer` — quiet workflow poller (prints only state transitions + failed log tails instead of `gh run watch` ANSI redraws).
- **Cross-platform path tests:** Never compare `PathBuf::from("/a/b")` literals against `.join()` paths or rely on host `Path::is_absolute()` inside OS-parameterized unit tests (fails on Windows CI).
- **GitHub accounts (owner 2026-12-03, standing):** Unreal work goes on `urpackage`, the rest on `jf1shh`. Unrealizer's home is public `urpackage-org/Unrealizer`; push and open PRs there as `urpackage` via `release-prep.py public-sync` (see `shared/documentation-maintenance.md`). Never push to `origin` (`jf1shh/Unrealizer`, to be deleted). `urpackage.github.io` belongs to `urpackage`. Switch with `gh auth switch -u <account>` before `git push`, then back to `jf1shh`.

---

## Karpathy Coding Principles

> Derived from Andrej Karpathy's observations on LLM coding pitfalls ([multica-ai/andrej-karpathy-skills](https://github.com/multica-ai/andrej-karpathy-skills)). These four principles supplement the project-specific rules above.

### 1. Think Before Coding
**Don't assume. Don't hide confusion. Surface tradeoffs.**
- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them — don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

### 2. Simplicity First
**Minimum code that solves the problem. Nothing speculative.**
- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask yourself: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

### 3. Surgical Changes
**Touch only what you must. Clean up only your own mess.**
- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it — don't delete it.
- Remove imports/variables/functions that YOUR changes made unused.
- Don't remove pre-existing dead code unless asked.

The test: Every changed line should trace directly to the user's request.

### 4. Goal-Driven Execution
**Define success criteria. Loop until verified.**
- "Add validation" → "Write tests for invalid inputs, then make them pass"
- "Fix the bug" → "Write a test that reproduces it, then make it pass"
- "Refactor X" → "Ensure tests pass before and after"

For multi-step tasks, state a brief plan:
```
1. [Step] → verify: [check]
2. [Step] → verify: [check]
3. [Step] → verify: [check]
```

Strong success criteria let you loop independently. Weak criteria ("make it work") require constant clarification.

---

## Agent Skills

Installed globally at `~/.claude/skills/`. The authoritative roster lives in
`~/.claude/CLAUDE.md`, which loads in every session — read it there rather than keeping a
copy here. A duplicated list goes stale silently: this section previously advertised 13
skills that had been archived, so sessions were being pointed at commands that no longer
existed.

Before starting a task, check whether an installed skill covers it.
