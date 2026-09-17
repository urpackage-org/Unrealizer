# Unrealizer - Task Routing

Start here. Find the right stage for what you need to do.

## Development stages

| Task | Go to | Description |
|------|-------|-------------|
| Binary I/O, package parsing | `stages/01-foundation/CONTEXT.md` | BinaryReader/Writer, compact index, package headers, name/import/export tables |
| Texture conversion | `stages/02-textures/CONTEXT.md` | Texture deserialization, codecs, export, cooked UE4/UE5 write (`convert --to ue45`) |
| Character E2E (HumanFemaleA tracer) | `docs/superpowers/specs/2026-09-17-one-character-e2e.md` | Named closure → glTF → UE5 hub; Phase A loader complete |
| Mesh conversion | `stages/03-geometry/CONTEXT.md` | Static meshes, skeletal meshes, vertex formats, collision, LODs |
| Animation conversion | `stages/04-animation/CONTEXT.md` | Animation sequences, decompression codecs, ACL, retargeting |
| Material translation | `stages/05-materials/CONTEXT.md` | Fixed-function to PBR translation, material graph parsing |
| Audio conversion | `stages/06-audio/CONTEXT.md` | Sound deserialization, .umx tracker modules, re-encoding |
| Archives and batch | `stages/07-archives/CONTEXT.md` | PAK/IoStore reading/writing, batch conversion, dependency resolution |
| CLI, GUI, polish | `stages/08-integration/CONTEXT.md` | CLI commands, fidelity reports, GUI, game adapters |

## Reference materials

| Resource | Location | Contains |
|----------|----------|----------|
| Coding conventions | `_config/conventions.md` | Rust style, naming, error handling |
| UE glossary | `_config/glossary.md` | Unreal Engine terminology definitions |
| Format versions | `_config/format-versions.md` | Package version ranges per game |
| Prior art | `_config/prior-art.md` | UEViewer/FModel/CUE4Parse cross-references |
| Test packages | `shared/test-packages.md` | Where to get test assets per engine |
| Conversion rules | `shared/conversion-rules.md` | Cross-version conversion heuristics |
| Milestone close | `shared/documentation-maintenance.md` | Docs, commit, push, merge at every milestone |
