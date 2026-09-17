# Conventions

## Unrealizer v1 scope (locked)

- **Modern hub:** UE4/UE5 as the first real package target (forward-friendly, AI/MCP-relevant).
- **Interchange:** glTF / FBX / PNG as the universal step (skinned FBX in M2).
- **Readers:** UE1–UE5, with UC2/UT99/UE2/UE3 character + texture paths validated against real game assets.
- **Convert directions prioritized:** UC2→UT3 (UE2→UE3), UT99→UT2004 (UE1→UE2), and “anything → modern hub / interchange”.
- **Interfaces:** CLI + JSON mode for AI/automation, Tauri GUI with package browser + texture/3D preview for humans (GUI after CLI core).
- **Honesty:** every conversion carries a fidelity/warning note; early package writes may still need editor-side cleanup.
- **Character E2E:** one tracer (`MercFemaleA`) through IR then interchange then native `.uasset`. Spec `docs/superpowers/specs/2026-09-17-one-character-e2e.md`. Phases A–B: `load_ue2_closure` + PBR slot materials. Phase C is `convert --to gltf`.
- **Writer surface:** target-package writers live under `convert/write/<engine>` and are reached through library entry points (`convert_material`, `convert_texture`) that the CLI and GUI both call; `ConvertedPackage` is the shared builder.
- **UE4/UE5 writer:** `convert/write/ue45.rs` serializes a `ConvertedPackage` into a re-parseable `.uasset` (header + name/export/import tables + export payloads). Texture exports are cooked `UTexture2D` (`PF_B8G8R8A8`, inline mips). Material payloads remain placeholders. Editor-source `SourceArt` is not written.

## Rust style

- Edition 2021, stable toolchain
- `rustfmt` with default settings
- `clippy` with `#![warn(clippy::all)]`
- No `unsafe` unless required for FFI or performance-critical codec inner loops, and only with a safety comment

## Naming

- Types: `PascalCase` (e.g. `PackageHeader`, `IrTexture`)
- Functions/methods: `snake_case`
- Constants: `SCREAMING_SNAKE_CASE`
- IR types prefixed with `Ir` (e.g. `IrStaticMesh`, `IrAnimSequence`)
- Engine-specific modules named `ue1`, `ue2`, `ue3`, `ue4`, `ue5`

## Error handling

- Use `thiserror` for library error types, `anyhow` in CLI
- Every parse path returns `Result` - never panic on malformed input
- Error messages include the byte offset where parsing failed
- Use `tracing` for debug/info logging, never `println!` in library code

## Binary I/O

- All readers/writers are generic over endianness
- UE1-3 default to little-endian; UE3 cooked console packages may be big-endian
- Use `binrw` for declarative struct parsing where possible
- Fall back to manual `read_u32`, `read_compact_index` for complex conditional logic

## Testing

- Unit tests in the same file (`#[cfg(test)] mod tests`)
- Integration tests in `tests/` directory
- Test data from real packages stored in `test-assets/` via Git LFS
- Property-based tests for all codec round-trips

## File organization

- One public type per file when the type is complex (>100 lines)
- Group related small types in a single file
- Re-export public API through `mod.rs` / `lib.rs`
