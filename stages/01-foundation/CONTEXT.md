# Stage 01: Foundation

Binary I/O primitives and package parsing for all five engine generations.

## Inputs

| Source | File | Why |
|--------|------|-----|
| _config | `glossary.md` | UE terminology for naming Rust types |
| _config | `prior-art.md` section: UEViewer package parsing | Reference for header layout |
| _config | `format-versions.md` | Package version ranges per game |
| references | `package-header-spec.md` | Binary layout per version range |
| references | `compact-index-spec.md` | Variable-length integer encoding |

## Process

1. Implement `BinaryReader` and `BinaryWriter` with endianness support (little/big)
2. Implement compact index codec (UE1-3): encode and decode with round-trip tests
3. Implement primitive types: `FString`, `FName`, `FGuid`, `FVector`, `FRotator`, `FColor`
4. Implement package header parser, version-gated for all 5 engine generations
5. Implement name table deserialization (version-gated string format)
6. Implement import table deserialization (class, package, object references)
7. Implement export table deserialization (class, object, size, offset, flags)
8. Implement UE3 chunk decompression (zlib, LZO, LZX)
9. Implement UE4/5 paired .uasset + .uexp file reading
10. Build CLI commands: `unrealizer info` and `unrealizer list`

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Binary I/O module | `crates/unrealizer-core/src/binary/` | Rust source |
| Package module | `crates/unrealizer-core/src/package/` | Rust source |
| Compression module | `crates/unrealizer-core/src/compression/` | Rust source |
| CLI commands | `crates/unrealizer-cli/src/commands/` | Rust source |
| Unit tests | Inline `#[cfg(test)]` modules | Rust tests |

## Audit

- Compact index round-trips correctly for: 0, 1, -1, 127, 128, 16383, 16384, i32::MAX, i32::MIN
- `unrealizer info` prints correct metadata for one package per engine generation
- `unrealizer list` shows correct class names and object names for test packages
- No panics on truncated or corrupted input (returns Result::Err)
