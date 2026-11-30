# Unrealizer

Universal Unreal Engine asset conversion tool. Reads, converts, and writes game asset packages across every generation of Unreal Engine (UE1 through UE5).

## What this project does

Unrealizer bridges 25 years of Unreal Engine format evolution. Where existing tools (UEViewer, FModel) view and export assets, Unrealizer converts between engine versions and writes valid target-engine packages.

## Technology

- Language: Rust (stable)
- Binary parsing: `binrw` / `nom`
- Architecture: Intermediate Representation (IR) pattern. Source format -> IR -> Target format.

## Repository layout

| Path | What it is |
|------|-----------|
| `IDENTITY.md` | This file. Workspace map. |
| `CONTEXT.md` | Task router. Start here to find the right stage. |
| `_config/` | Shared rules: conventions, glossary, format versions, prior art references. |
| `stages/` | ICM development stages (01-foundation through 08-integration). |
| `shared/` | Cross-stage resources: test package sources, conversion rules, milestone close (`documentation-maintenance.md`). |
| `crates/` | Rust source code (unrealizer-core, unrealizer-cli, unrealizer-gui). |
| `scripts/` | Agent/dev helpers: `probe-package.py`, `ask_canon.sh`, `texture-audit.sh`. |
| `test-assets/` | Curated real packages. Full library is `~/Projects/Unreal`; refresh with `scripts/sync-test-assets.sh`. |
| `docs/` | Design notes, format research, and the character E2E spec (`docs/superpowers/specs/2026-09-17-one-character-e2e.md`). |
| `import/` | Scratch area for source packages being brought in for conversion. |
| `README.md` | Public-facing project overview. |
| `PROGRESS.md` | Running status of the eight development stages. |
| `Cargo.toml` / `Cargo.lock` | Rust workspace manifest and lockfile. |
| `.github/` | CI workflows. |
| `target/` | Cargo build output — generated, never edit. |

## Crate structure

| Crate | Purpose |
|-------|---------|
| `unrealizer-core` | Library. All parsing, conversion, and serialization logic. |
| `unrealizer-cli` | CLI binary. Commands: info, list, export, convert, batch, pack. |
| `unrealizer-gui` | GUI application — **not yet created on disk**; planned for Stage 08. |

## Reference projects

| Project | Use for |
|---------|---------|
| UEViewer (gildor2) | UE1-3 format knowledge, game-specific quirks, legacy formats |
| FModel / CUE4Parse (4sval) | UE4/5 property serialization, PAK/IoStore, modern format details |

## Key concepts

- **Package**: A binary container holding one or more UObjects (textures, meshes, sounds, etc.)
- **IR (Intermediate Representation)**: Canonical in-memory form for each asset type, representing the union of all engine versions' capabilities
- **Compact Index**: Variable-length integer encoding used in UE1-3 packages (1-5 bytes)
- **FName**: Indexed string reference into a package's name table
- **Property Tag**: Self-describing serialized property (name + type + size + value)
- **Character closure**: Mesh + skeleton + weights + anims + material slots + skin textures that must move together. Loader: `convert::character::load_ue2_closure`.

> **Canon review note (2026-11-29):** ~/Projects/Unreal was removed on 2026-10-14 (PROGRESS.md); test-assets/ is the curated set and UT2004 skins come from the live Steam install. unrealizer-gui does not exist yet.
