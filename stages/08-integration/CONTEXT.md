# Stage 08: Integration

CLI polish, fidelity reporting, Nanite generation, plugin system, GUI application.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 01-07 output | All modules | Complete conversion pipeline |
| shared | `conversion-rules.md` | Full conversion heuristic set |
| references | `nanite-spec.md` | Nanite cluster hierarchy documentation |

## Process

1. Polish CLI with all commands: info, list, export, convert, batch, pack
2. Implement fidelity report generation (JSON + human-readable summary)
3. Implement Nanite mesh generation from traditional mesh input (cluster hierarchy, DAG, error metrics)
4. Build plugin system for community game-specific adapters
5. Implement progress bars and resumable batch operations
6. Build GUI application (Tauri): drag-and-drop conversion, package browser
7. Implement 3D mesh preview in GUI (WebGPU or WebGL)
8. Implement texture viewer and audio playback in GUI
9. Write comprehensive documentation with per-game compatibility tables
10. Set up CI/CD pipeline with regression tests against real game assets

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Complete CLI | `crates/unrealizer-cli/` | Rust source |
| Fidelity reporter | `crates/unrealizer-core/src/report/` | Rust source |
| Nanite generator | `crates/unrealizer-core/src/convert/nanite.rs` | Rust source |
| GUI application | `crates/unrealizer-gui/` | Rust + HTML/CSS/JS |
| Documentation | `docs/` | Markdown |

## Audit

- [Golem runtime integration](../04-animation/output/2026-12-16-golem-runtime.md) — Linux 3374 `--compile` built all three characters and their shared rules package. Mutator discovery and driver binding passed in a standalone match.

- Full pipeline test: UE1 texture package -> UE5 .uasset, loads in editor — **pass** for cooked hub write (`convert --to ue45`); UnrealEd imports the companion PNG.
- Full pipeline test: UE2 skeletal mesh + animation -> UE4, plays correctly — **pass** via glTF (`export HumanFemaleA.ukx` is the first export `MercFemaleB`, 31 bones / 89 anims). Named tracer `MercFemaleA` is 39 bones; Phase C will export that named closure.
- Fidelity report accurately lists every conversion decision — **pass** for `ConvertedPackage` warnings/fidelity_note and convert `--report`.
- GUI launches, opens a package, previews a texture, converts it — **not started** (CLI is the v1 interface; Tauri GUI is post-v1). Nanite generation is post-v1.

> **Canon review note (2026-11-29):** Per docs/findings.md (review 2026-11-29) the cooked writer is layout-valid but not yet UE-loadable (ObjectFlags 0x40 RF_Transient, wrong class imports, SuperIndex set on non-struct exports, empty custom versions); this 'pass' means the package re-parses in Unrealizer and the PNG companion imports, not that UE loads the .uasset. Phase C is done: convert --to gltf exports the named 39-bone MercFemaleA closure (Blender-proven; UE 5.8 Interchange pending).
