# Unrealizer

Universal Unreal Engine asset conversion tool. Reads packages from UE1 through
UE5, converts through an intermediate representation, and writes a UE4/UE5 hub
package or interchange files (glTF, FBX, PNG).

## Status

v1 stages 01–08 are complete at the CLI/interchange hub (see [PROGRESS.md](PROGRESS.md)).
Character E2E Phase A–B: named UE2 closure + PBR slot materials for `MercFemaleA`.
Phase C `convert --to gltf` writes one textured, animated glTF folder (Blender-proven;
UE 5.8 Interchange pending). See [PROGRESS.md](PROGRESS.md#resume-here-2026-10-20).
A 3D asset viewer with an Unreal-editor look ships as `unrealizer-viewer`
([docs/viewer](docs/viewer/README.md)).
Post-v1: Nanite, IoStore, ACL, UE3 material graphs.
Prototype: character part mixer ([docs/character-mixer.md](docs/character-mixer.md)) builds a
character from regions of others and installs glTF into UE5 projects; installs into
UT99/UT2004/UT3/UT4 are blocked on their package writers.

Cooked `.uasset` files are not editor-source. Import the companion PNG in
UnrealEd. Limits: no UE1/2/3 package writers, no `.tfc`/`.ubulk`, no HDR IR.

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
cargo run --release -p unrealizer-viewer -- [folder|package|.gltf]  # 3D viewer
cargo run -p unrealizer-cli -- mix <recipe.json> -o out-dir/ [--install <ue5-project>]  # character part mixer (prototype)
cargo run -p unrealizer-cli -- games [<install-or-project-dir>...]   # detected installs + character install support
scripts/texture-audit.sh <package> [object]   # .uasset + PNG
python3 scripts/probe-package.py <package>    # raw tables, not our parser
```

Agent entry: [AGENTS.md](AGENTS.md). Format research: [CLAUDE.md](CLAUDE.md)
and `.grok/skills/unreal-format-research/`.
