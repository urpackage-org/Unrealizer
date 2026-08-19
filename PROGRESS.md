# Progress

Current status of the ICM development stages. Every push and PR runs
`cargo build --workspace` + `cargo test --workspace` via
`.github/workflows/ci.yml`.

## Stage 01 — Foundation: ✅ Complete

Binary I/O, package parsing, and chunk decompression for all five engine
generations.

- `binary/` — endianness-aware `BinaryReader`/`BinaryWriter`
- `package/` — header, name/import/export tables, compact index, primitives,
  object refs, `.uasset` + `.uexp` pairing
- `compression/` — zlib, LZO, and LZX chunk decompression
- CLI — `unrealizer info`, `unrealizer list`

Audit:

| Criterion | Status |
|-----------|--------|
| Compact index round-trips (0, 1, -1, 127, 128, 16383, 16384, i32::MAX, i32::MIN) | ✅ |
| `info` prints correct metadata for one package per engine generation (UE1–UE5) | ✅ |
| `list` shows correct class names and object names | ✅ |
| No panics on truncated or corrupted input | ✅ |

Caveat: package parsers are validated against **synthetic** fixtures only.
No real `.u`/`.upk`/`.uasset` samples are checked into `test-assets/` yet
(UE2–UE5 are empty placeholders). See `shared/test-packages.md`.

## Stage 02 — Textures: 🔄 In progress

Texture deserialization, codecs, mipmap generation, export, and package
writing.

- Shared UE1/UE2 `UTexture` reader (`assets/texture.rs`): P8, raw RGB(A),
  L8, and DXT1/3/5 payloads -> RGBA8, full mip chains, palette resolution,
  `read_all_textures` batch API, UE1 `bHasComp` compressed-mip skip
- Codecs: `codecs/texture/` — P8, raw RGB(A), L8, BC1/BC2/BC3 (DXT1/3/5),
  with generation-aware format-code resolution (UE1: 6/7 = DXT3/DXT5 vs
  UE2: 7/8; per UEViewer `GetTexturePixelFormat`)
- Export: `unrealizer export-texture` -> PNG (base mip) for UE1 and UE2

Validated against real assets: **all 119 texture exports** in the shipped
UT99 files decode end-to-end (7 skins in `Male1Skins.utx`, 112 textures in
`UPak.u`), covering square and non-square (128x256) mip chains that clamp
at 1x1, a degenerate single-mip 1x1 texture, and PNG round-trips. UE2
(DXT1/P8/L8) and the corrected UE1 RGB8/DXT5 code mappings are covered by
synthetic fixtures + codec unit tests until real UE2 assets are uploaded
(see `shared/test-packages.md`).

Audit progress:

| Criterion | Status |
|-----------|--------|
| Extract a UE1 P8 texture, export to PNG, visually verify | ✅ (t_blue, 256x256, 9 mips) |
| Extract a UE3 DXT5 texture, export to PNG, compare to UEViewer | ⏳ needs UE3 assets |
| Convert UE1 .utx texture to UE4 .uasset, load in UE4 editor | ⏳ |
| Round-trip: UE4 texture -> IR -> UE4, binary-identical mips | ⏳ |

Not started: UE2/UE3/UE4/UE5 texture deserializers, mipmap generation,
TGA/EXR export, package writing.

## Stage 03 — Geometry: 🟡 Partial (out of sequence)

- UE1–UE3 skeletal meshes → IR → glTF (tested)
- UE1 vertex meshes (`.3d`) → IR → glTF with morph targets (tested)
- UE2/UE3 static meshes, UE4/UE5 meshes, collision, LODs, FBX: not started

## Stage 04 — Animation: 🟡 Partial (out of sequence)

- UE1–UE3 keyframed animation → IR → glTF (tested)
- Decompression codecs (RemoveLinearKeys, BitwiseCompress, ACL),
  retargeting, re-compression: not started

## Stages 05–08 — Not started

Materials, audio, archives/batch, and integration/GUI.
