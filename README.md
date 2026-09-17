# Unrealizer

Universal Unreal Engine asset conversion tool. Reads packages from UE1 through
UE5, converts through an intermediate representation, and writes a UE4/UE5 hub
package or interchange files (glTF, FBX, PNG).

## Status

Stage 01 (package parse) and Stage 02 (textures, v1 hub writer) are complete
enough to convert a UE1 texture to a cooked UE4/UE5 `.uasset`. Geometry and
animation export to glTF/FBX are partial. See [PROGRESS.md](PROGRESS.md).

Cooked `.uasset` files are not editor-source. Import the companion PNG in
UnrealEd. Limits: no UE1/2/3 package writers, no `.tfc`/`.ubulk`, no HDR IR.

## Commands

```
cargo test --workspace
cargo run -p unrealizer-cli -- info <package>
cargo run -p unrealizer-cli -- list <package>
cargo run -p unrealizer-cli -- export-texture <package> [object] -o out.png
cargo run -p unrealizer-cli -- convert <src> --to ue45 -o out.uasset
cargo run -p unrealizer-cli -- export <pkg> -o out.gltf
cargo run -p unrealizer-cli -- export-mesh <pkg> -o out.gltf   # or .fbx
scripts/texture-audit.sh <package> [object]   # .uasset + PNG
python3 scripts/probe-package.py <package>    # raw tables, not our parser
```

Agent entry: [AGENTS.md](AGENTS.md). Format research: [CLAUDE.md](CLAUDE.md)
and `.grok/skills/unreal-format-research/`.
