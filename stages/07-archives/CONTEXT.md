# Stage 07: Archives

PAK/IoStore archive handling, batch conversion, dependency resolution, game-specific adapters.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 01-06 output | All asset pipelines | Full conversion capability |
| _config | `prior-art.md` section: PAK/IoStore | CUE4Parse archive format reference |
| _config | `format-versions.md` | Game identification |
| references | `pak-format-spec.md` | PAK index and mount point format |
| references | `iostore-spec.md` | .ucas/.utoc format |

## Process

1. Implement PAK archive reader (index parsing, mount points, file extraction)
2. Implement PAK AES-256 decryption (user-supplied keys)
3. Implement IoStore reader (.ucas container chunks, .utoc table of contents)
4. Implement Oodle decompression (dynamic linking to oo2core, ooz fallback)
5. Implement PAK archive writer for UE4/5 output
6. Implement IoStore writer for UE5 output
7. Build dependency resolver: scan packages, build reference graph, convert closures
8. Implement batch conversion: directories, archives, recursive
9. Build game-specific adapter registry for UE3 licensee variants
10. Implement progress reporting and resumable batch operations

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Archive module | `crates/unrealizer-core/src/archive/` | Rust source |
| Oodle compression | `crates/unrealizer-core/src/compression/oodle.rs` | Rust source |
| Game adapters | `crates/unrealizer-core/src/games/` | Rust source |
| Batch CLI commands | `crates/unrealizer-cli/src/commands/batch.rs`, `pack.rs` | Rust source |

## Audit

- Read a UE4 PAK file, list contents, extract a single asset — **pass** for the Unrealizer `UPAK` test format (`archive::pak`). Encrypted/versioned Epic PAKs return a clear unsupported error.
- Read a UE5 IoStore archive, list contents — **not started**.
- Batch convert a directory of UE2 packages to UE4 format — **partial**: `unrealizer batch` exports every `.utx` in a directory to PNG (interchange). Cooked hub batch is `convert --to ue45` per file.
- Dependency resolver correctly identifies cross-package references — **not started**.
