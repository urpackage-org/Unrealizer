# Unrealizer

Universal Unreal Engine asset conversion tool. Reads packages from UE1 through
UE5, converts through an intermediate representation, and writes a UE4/UE5 hub
package or interchange files (glTF, FBX, PNG).

New here? Read the [quick start](docs/quick-start.md), then the
[wiki](docs/wiki/README.md). You need your own copy of each game: Unrealizer
ships no game content ([LEGAL.md](LEGAL.md)).

## Status

v1 stages 01–08 are complete at the CLI/interchange hub (see [PROGRESS.md](PROGRESS.md)).
Character E2E Phase A–B: named UE2 closure + PBR slot materials for `MercFemaleA`.
Phase C `convert --to gltf` writes one textured, animated glTF folder (Blender-proven;
UE 5.8 Interchange pending). See [PROGRESS.md](PROGRESS.md#resume-here-2026-10-20).
A 3D asset viewer with an Unreal-editor look ships as `unrealizer-viewer`
([docs/viewer](docs/viewer/README.md)).
A Blender add-on imports packages through the CLI with skeletons, animations and
textures ([blender/](blender/README.md)).
UE4/UE5 games: meshes, skeletal meshes, textures and map layouts convert straight from
`.pak`/`.utoc` archives with `--game` ([docs/ue4-ue5.md](docs/ue4-ue5.md)); animations are next.
Post-v1: Nanite, ACL, UE3 material graphs.
Prototype: character part mixer ([docs/character-mixer.md](docs/character-mixer.md)) builds a
character from regions of others and installs glTF into UE5 projects, or UT2004 sources
built by the game's `ucc make`; UT99/UT3/UT4 installs are blocked on their package writers.
The weapon mixer ([docs/weapon-mixer.md](docs/weapon-mixer.md)) builds a weapon from parts
of others and pairs it with any projectile.
3D printing: `unrealizer print` and the viewer's 3D Print window turn any character
(posed), weapon, mesh, map or mixed character into a watertight STL / 3MF / OBJ
([docs/3d-printing.md](docs/3d-printing.md)).

Cooked `.uasset` files are not editor-source. Import the companion PNG in
UnrealEd. Limits: no UE1/2/3 package writers, no `.tfc`/`.ubulk`, no HDR IR.

## Install

Prebuilt downloads are on the [Releases](https://github.com/jf1shh/Unrealizer/releases) page:

- **Windows:** run `unrealizer-<version>-windows-x86_64-setup.exe`. It installs for your
  user without an admin prompt, adds `unrealizer` to PATH, and adds a Start menu entry for
  the viewer. A plain `.zip` is there too.
- **Linux:** unpack `unrealizer-<version>-linux-x86_64.tar.gz` and run `./install.sh`
  (installs to `~/.local/bin`; `./install.sh --uninstall` removes it).

No game files ship with Unrealizer: point it at your own install. Building and publishing a
release: [docs/releasing.md](docs/releasing.md).

## First steps

```
unrealizer scan <any game file or folder>   # which game, what is inside, the command to convert it
unrealizer convert <file> --asset <Name>    # character, weapon or map -> glTF folder (skins found automatically)
unrealizer support                          # what converts for each game; `support ut2004` for quirks
```

Supported games and per-game quirks: [docs/games.md](docs/games.md) (generated from
`crates/unrealizer-core/src/games/catalog.rs`).

## Commands

```
cargo test --workspace
cargo run -p unrealizer-cli -- info <package>
cargo run -p unrealizer-cli -- list <package>
cargo run -p unrealizer-cli -- export-texture <package> [object] -o out.png
cargo run -p unrealizer-cli -- convert <src> --to ue45 -o out.uasset
cargo run -p unrealizer-cli -- convert <ukx> --to gltf --asset <Mesh> --skins <utx> -o out-dir/
cargo run -p unrealizer-cli -- export <pkg> -o out.gltf
cargo run -p unrealizer-cli -- export-mesh <pkg> -o out.gltf   # or .fbx
cargo run -p unrealizer-cli -- --game <Paks> [--ue 4.15] export-mesh /Game/X/SK_Y -o out.gltf  # UE4/UE5 from .pak/.utoc (docs/ue4-ue5.md)
cargo run -p unrealizer-cli -- unpack <Paks|x.pak|x.utoc> -o files/ [--list] [--filter Text] [--aes-key K]
cargo run --release -p unrealizer-cli -- batch <install-or-mod-dir> -o out-dir/ [--check]  # convert everything, with a report (docs/batch.md)
cargo run --release -p unrealizer-viewer -- [folder|package|.gltf]  # 3D viewer
cargo run --release -p unrealizer-cli -- render <asset> --style neon --title "Name" -o shot.png  # showcase render (docs/viewer/photo-mode.md)
python3 -m unittest discover blender/tests    # Blender add-on CLI layer (blender/README.md)
cargo run -p unrealizer-cli -- mix <recipe.json> -o out-dir/ [--install <ue5-project>]  # character or weapon part mixer (prototype)
cargo run -p unrealizer-cli -- weapon-info <pkg> [--class <C>|--asset <Mesh>]   # how a weapon splits into parts
cargo run -p unrealizer-cli -- print <pkg|.gltf|recipe.json> [--anim A --frame N] [--height 120] [--base round] -o out.3mf  # 3D printing
cargo run -p unrealizer-cli -- build-map <map.json> -o out-dir/ [--game ut99|ut2004]  # map builder: .t3d + glTF (docs/map-builder.md)
cargo run -p unrealizer-cli -- games [<install-or-project-dir>...]   # detected installs + character install support
cargo run -p unrealizer-cli -- recipe check <x.recipe.json>...      # shareable recipe ready to post? (docs/recipes)
cargo run -p unrealizer-cli -- recipe gallery <dir> -o <dir>/index.html  # static gallery page of a recipe folder
scripts/texture-audit.sh <package> [object]   # .uasset + PNG
python3 scripts/probe-package.py <package>    # raw tables, not our parser
```

Agent entry: [AGENTS.md](AGENTS.md). Format research: [CLAUDE.md](CLAUDE.md)
and `.grok/skills/unreal-format-research/`.

## License

Unrealizer is free software under the [GNU General Public License v3.0 or later](LICENSE).
It does not include any game assets: you supply files from games you own.
