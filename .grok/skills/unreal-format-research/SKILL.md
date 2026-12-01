---
name: unreal-format-research
description: >
  Use when parsing or writing Unreal package bytes in Unrealizer, when
  info/list die with UnexpectedEof or IndexOutOfRange, when a real .u/.upk/.utx/.uasset
  disagrees with synthetic fixtures, or when a texture/mesh/anim serializer
  layout is uncertain. Triggers: format layout, FByteBulkData, FTexturePlatformData,
  compact index vs i32 FName, cooked vs uncooked, ask_canon, probe-package.
---

# Unreal format research

Our parser and `unrealizer info`/`list` are the same code. If they fail on a
real sample, do not debug from their output.

1. `python3 scripts/probe-package.py <file>` — raw header/table dump, independent of this crate.
2. `scripts/ask_canon.sh "specific layout question"` — Nexus `unreal_canon`. A hit is a lead. Recorded non-answers happen (wiki about the wrong engine). Verify against `_config/prior-art.md` (UEViewer for UE1-3, CUE4Parse for UE4/5) and the sample bytes.
3. Only then change the parser. Update synthetic fixtures to the **real** layout; do not keep a second "pre-validation" path.

`gpu-preflight` before a large GPU job. Canon embeddings run CPU-only on `127.0.0.1:8081` (`nexus-embeddings.service`); they do not need Lemonade or a GPU chat model loaded.

## Common mistakes

- Treating `CH_Krall_Cine.upk` as a UE3 `Texture2D` source. It parses (v512, 59 exports) but skins are `Texture2DComposite` plus **imported** textures.
- Patching UE4 header offsets with `usize.to_le_bytes()` (8 bytes). Use an i32 patch.
- Writing cooked `UTexture2D` and expecting UnrealEd 5.8 to open it. Emit a companion PNG (`scripts/texture-audit.sh`).
