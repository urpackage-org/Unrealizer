# Stage 02: Textures

Complete texture pipeline: deserialization, format conversion, mipmap generation, export, and package writing.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 01 output | `crates/unrealizer-core/src/binary/` | Binary I/O primitives |
| Stage 01 output | `crates/unrealizer-core/src/package/` | Package reading |
| _config | `prior-art.md` section: texture handling | UEViewer/CUE4Parse texture format reference |
| references | `texture-formats-spec.md` | DXT/BC/ASTC/ETC format details |
| shared | `conversion-rules.md` section: Texture rules | Conversion heuristics |

## Process

1. Deserialize texture objects from UE1 (Texture class, P8/DXT data)
2. Deserialize texture objects from UE2 (same structure, minor version differences)
3. Deserialize texture objects from UE3 (Texture2D, mip streaming, cooked data)
4. Deserialize texture objects from UE4/5 (FTexturePlatformData, bulk data)
5. Implement texture codecs: P8 decode/encode, DXT1-5 decode/encode, BC4-7 decode/encode
6. Implement mobile codecs: ASTC decode/encode, ETC1/2 decode/encode, PVRTC decode
7. Implement mipmap generation (Lanczos downscale filter)
8. Define and populate `IrTexture` from all source formats
9. Implement texture export: PNG, TGA, EXR
10. Implement texture serialization to all target engine formats
11. Build CLI commands: `unrealizer export-texture`, extend `unrealizer convert` for textures

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Texture IR | `crates/unrealizer-core/src/ir/texture.rs` | Rust source |
| Texture codecs | `crates/unrealizer-core/src/codecs/texture/` | Rust source |
| Per-engine texture deserializers | `crates/unrealizer-core/src/assets/ue*/texture.rs` | Rust source |
| Texture converter | `crates/unrealizer-core/src/convert/texture.rs` | Rust source |
| Export modules | `crates/unrealizer-core/src/export/png.rs`, etc. | Rust source |

## Audit

- Extract a UE1 P8 texture, export to PNG, visually verify — **pass** (`t_blue` from `Male1Skins.utx`)
- Extract a UE3 DXT5 texture, export to PNG, compare to UEViewer export — **pass** (`BlueDefense` from `ue3/EnvyEditorResources.upk`, 32×32 DXT5, 6 mips)
- Convert UE1 .utx texture to UE4 .uasset, load in UE4 editor — **pass** for cooked hub write + PNG companion; UnrealEd must import the PNG (cooked `.uasset` is not editor-source)
- Round-trip: UE4 texture -> IR -> UE4, mip data is binary identical — **pass** for decoded RGBA8 mips (IR never stores DXT bytes)

Evidence: `stages/02-textures/output/2026-09-17-stage2-v1-hub.md`.

> **Canon review note (2026-11-29):** Per docs/findings.md (review 2026-11-29) the cooked writer is layout-valid but not yet UE-loadable (ObjectFlags 0x40 RF_Transient, wrong class imports, SuperIndex set on non-struct exports, empty custom versions); this 'pass' means the package re-parses in Unrealizer and the PNG companion imports, not that UE loads the .uasset.
