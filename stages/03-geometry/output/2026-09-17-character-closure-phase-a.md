# Character E2E Phase A — 2026-09-17

Named UE2 character-closure loader for tracer `MercFemaleA`.

## Commands run

```
cargo fmt --all
cargo test --workspace
cargo test -p unrealizer-core --test ue2_character_closure -- --nocapture
```

`cargo test --workspace` finished with 0 failures (202 tests across
unrealizer-cli + unrealizer-core, including the two new closure tests).

## Results

`convert::character::load_ue2_closure` + `ue2::read_character_named` on
`test-assets/HumanFemaleA.ukx` mesh `MercFemaleA`:

| Field | Value |
|---|---|
| Bones | 39 |
| Animations | 89 (`BipedFemaleA`) |
| Vertices | 2490 |
| Material slots | 2 |
| Slot textures | `MercFemaleABodyA`, `MercFemaleAHeadA` |

Without extra packages those textures stay unresolved (imports). With
`~/Projects/Unreal/Unreal Tournament 2004/Textures/PlayerSkins.utx` both
decode. `DemoPlayerSkins.utx` does not: its names are `MercFem1_Body` /
`MercFem1_head`.

First `SkeletalMesh` export in the package is `MercFemaleB` (31 bones).
Unnamed `read_character` is the wrong tracer mesh.

## Limits

- No CLI yet; library API only. Phase C adds `convert --to gltf`.
- `validate_closure` still treats `texture_ref` as a material-slot index.
  Real UE2 values are package `ObjectRef`s (usually negative imports).
  Phase A does not call it.
- Materials are slot stubs (`poly_flags` + texture name). PBR defaults are
  Phase B.
- `PlayerSkins.utx` is not in `test-assets/` (105 MB). The skins test skips
  when the file is absent.
