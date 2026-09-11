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
- UE3 `UTexture2D` reader (`assets/ue3/texture.rs`): property list +
  inline `FByteBulkData` mip tail, `EPixelFormat` ordinal mapping; streamed
  `.tfc` bulk data reported as a clear unsupported error
- UE4/5 `UTexture2D` reader (`assets/ue4/texture.rs`): cooked platform-data
  loop, `FByteBulkDataHeader` (inline + `PayloadAtEndOfFile`-with-no-fixup),
  pixel-format-string mapping; `.ubulk`/compressed/UE5.4 CPU-copy data
  reported as clear unsupported errors. UE5 shares this layout (no per-mip
  `cooked` bool). Cross-checked against CUE4Parse source
- Generic property-tag parser (`package/property_tag.rs`): UE1-3
  compact-index tags + UE4/5 `FName`-pair tags with `HasPropertyGuid`
  handling — the groundwork `UObject::Serialize` needs before any class's
  custom binary tail
- UE4/5 package-header fixes (`package/header.rs`): `FileVersionUE5` field
  (missing before, silently shifted every field for real UE5 content) and
  the three historical custom-version container formats
- Codecs: `codecs/texture/` — P8 (+ `encode_p8` via `color_quant`), raw
  RGB(A), L8, BC1/2/3 (DXT1/3/5, hand-rolled + validated), and BC4/5,
  BC6H, BC7, ETC1/2, ASTC, PVRTC (via `texpresso`/`texture2ddecoder`),
  with generation-aware format-code resolution (UE1: 6/7 = DXT3/DXT5 vs
  UE2: 7/8; per UEViewer `GetTexturePixelFormat`)
- Mipmap regeneration (`convert/texture.rs`, Lanczos3 down to 1x1) and
  export (`export/texture.rs`) to PNG, TGA, and EXR (LDR upcast)
- Export: `unrealizer export-texture <package> [object] -o <out> [--mip N]`
  for every generation, with `--all` batch (UE1/UE2) and format chosen by
  output extension

Validated against real assets: **all 119 texture exports** in the shipped
UT99 files decode end-to-end (7 skins in `Male1Skins.utx`, 112 textures in
`UPak.u`), covering square and non-square (128x256) mip chains that clamp
at 1x1, a degenerate single-mip 1x1 texture, and PNG round-trips. UE2
(DXT1/P8/L8) and the corrected UE1 RGB8/DXT5 code mappings are covered by
synthetic fixtures + codec unit tests until real UE2 assets are uploaded
(see `shared/test-packages.md`). UE3/UE4/UE5 deserializers, the property
parser, and the header fixes are covered by synthetic fixtures + regression
tests (cross-checked against CUE4Parse/UEViewer source) until real
`.upk`/`.uasset` samples are uploaded.

Since then, real **UE2/UC2** assets have been validated: **419 textures**
exported cleanly from `UC2PlayerPictures.utx` (195) and
`UC2PlayerSkins.utx` (224) — full mip chains, RGBA8 data, verified as real
image content (thousands of unique colors, alpha). This surfaced and fixed
a real-world gap: UC2 packages omit the `Format` property on textures, so
the reader now infers the pixel format from the base mip's byte count when
`Format` is absent (4Bpp -> RGBA8, 3Bpp -> RGB8, 1Bpp -> P8 with the
engine's grayscale-palette fallback, 0.5Bpp block-aligned -> DXT1), and
palette-less P8 textures get the default grayscale ramp (UC2
`UTexture::PostLoad` behavior) instead of failing. Known follow-up: a real
UT2004 package (`WarfareFonts.utx`) fails on an FString property with a
lone-surrogate UTF-16 — pre-existing, unrelated to the texture pipeline.

Audit progress:

| Criterion | Status |
|-----------|--------|
| Extract a UE1 P8 texture, export to PNG, visually verify | ✅ (t_blue, 256x256, 9 mips) |
| Extract a UE3 DXT5 texture, export to PNG, compare to UEViewer | ⏳ needs UE3 assets |
| Convert UE1 .utx texture to UE4 .uasset, load in UE4 editor | ⏳ |
| Round-trip: UE4 texture -> IR -> UE4, binary-identical mips | ⏳ |

Not started: package writing (UE1-5 texture serializers), true HDR (f32)
IR path, `.tfc`/`.ubulk`/compressed bulk data, virtual textures, UE5.4+
CPU-copy platform data.

## Stage 03 — Geometry: 🟡 Partial (out of sequence)

- UE1–UE3 skeletal meshes → IR → glTF (tested)
- UE1 vertex meshes (`.3d`) → IR → glTF with morph targets (tested)
- UE2 `UStaticMesh` → IR (float vertex/UV streams, sections, dropped kDOP
  collision tail) → FBX 7.4 ASCII (`assets/ue2/static_mesh.rs`,
  `export/fbx.rs`, `unrealizer export-mesh`; validated against a synthetic
  v128 package — the real `PD_Hell.un2` on disk is Unreal II v110, the
  pre-112 layout UEViewer itself skips)
- FBX exporter handles static and skinned meshes from `IrSkeletalMesh`
  (unit-tested both paths)
- UE3/UE4/UE5 static meshes, collision hulls (kDOP → IR), character→FBX:
  not started (see `stages/03-geometry/CONTEXT.md`)

## Stage 04 — Animation: 🟡 Partial (out of sequence)

- UE1–UE3 keyframed animation → IR → glTF (tested)
- Decompression codecs (RemoveLinearKeys, BitwiseCompress, ACL),
  retargeting, re-compression: not started

## Stages 05–08 — Not started

Materials, audio, archives/batch, and integration/GUI.

### v1 CLI surface — M1 (done)

- New CLI commands `unrealizer browse` and `unrealizer convert`, both with `--json` output mode for AI/automation use.
- `IrMaterial` added to the IR layer (`ir/material.rs`) and a conversion stub module (`convert/material.rs`) so materials have a place to live before the first target-package writer.
- `info`/`list` honor the new `--json` flag.
- Test suite added for `browse`/`convert` dispatch and JSON output.

### v1 writer skeleton — M2 start (done)

- `ConvertedPackage` builder added in `convert/write/mod.rs`: shared in-memory bag for a target-engine package under construction (target, source path, warnings/errors, body bytes, export entries, fidelity note).
- UE4/UE5 package writer skeleton in `convert/write/ue45.rs`: `write_material` and `write_texture` entry points that validate inputs against the IR surface, record a clear “not implemented yet” fidelity note, and write an empty/placeholder body so the CLI and GUI can exercise the path without crashing.
- Library re-exports: `ConvertedPackage`, `write_material`, `write_texture`, `convert_material`, `convert_texture` from `unrealizer_core` so the CLI and GUI call the same surface.
- `convert_material` / `convert_texture` dispatcher in `convert/mod.rs` routes to the `ue45` writer; unknown targets return a clear `NotImplemented` error.
- `Package` helpers for the convert path: `export_by_name`, `texture_by_name(package, raw, name)`, `material_by_name` (stub, not-implemented), and a top-level `package::read_package` helper. New error variants `MissingExport` and `NotImplemented` added to `ParseError`.
- CLI `convert --target ue45` now opens the source package, routes the first export through the library, and writes the converted package to `--output` (or reports a clear note when the path is not implemented for that asset type).
- `supported_targets()` updated to list `ue45`; test updated accordingly.

### UE4/UE5 package writer body — M2 (done)

- Real UE4/UE5 `.uasset` serialization in `convert/write/ue45.rs`: writes a full `FPackageFileSummary` header (modern -7 legacy file version, optimized custom-version container, folder name, package flags, name/export/import counts and offsets, depends offset), a name table (fixed-length FStrings), an export table (one entry per `ExportEntry`, with placeholder compact indices/flags/serial size), and an empty import table.
- `write_package(&ConvertedPackage) -> Result<Vec<u8>>` is the core entry point: builds the header with backpatched offsets (total header size, name offset, export offset, import offset), writes the name table, writes the export table, and writes the import table position.
- `materialize_material` / ` materialize_texture` build a `ConvertedPackage` from an `IrMaterial` / `IrTexture` with a minimal name table and a placeholder export entry; `write_material` / `write_texture` combine materialization + `write_package` and stash the bytes in the package body.
- The written packages parse back through the existing `Package::parse` path (header + name table + export table round-trip; export entries carry placeholder indices so the parser doesn't choke — real name/index wiring comes with per-export uobject serialization).
- Test suite: writer produces the package tag, produces bytes large enough for header+name+export tables, material/texture write paths return a package with a body and a fidelity note, and the material/texture round-trip writes are structurally consistent.
- Known v1 limitation documented in-code: export table indices are placeholders (0); real name/index wiring and per-export serialized payloads come when uobject serialization is added per asset type.
