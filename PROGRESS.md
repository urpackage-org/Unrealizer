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
