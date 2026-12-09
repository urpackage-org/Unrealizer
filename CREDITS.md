# Credits

Unrealizer uses format research, code and tools from the people and projects
below. Thank you.

## Games and engine

Unreal Engine and the games Unrealizer reads are made by Epic Games and partner
studios, including Digital Extremes, Legend Entertainment, Secret Level and
People Can Fly. Unrealizer contains none of their code or content. See
[LEGAL.md](LEGAL.md).

## Format references

Unrealizer's readers are original Rust code. These projects documented the
formats, and the source comments name the file or function each reader follows.

| Project | Authors | License | Used for |
|---|---|---|---|
| [UE Viewer (UModel)](https://github.com/gildor2/UEViewer) | Konstantin Nosov (Gildor) | MIT | UE1-UE3 meshes, animations, textures, materials, sounds, property tags, ActorX `.psk`/`.psa`, Xbox 360 texture untiling |
| [SurrealEngine](https://github.com/dpjudas/SurrealEngine) | Magnus Norddahl, Lupert Everett and contributors | zlib | UE1 levels, BSP models, classes and meshes |
| [CUE4Parse](https://github.com/FabianFG/CUE4Parse) | FabianFG and contributors | Apache-2.0 | UE4/UE5 `.pak`, IoStore, zen packages |
| [FModel](https://github.com/4sval/FModel) | 4sval and contributors | GPL-3.0 | UE4/UE5 version detection, `.usmap` |
| [repak](https://github.com/trumank/repak) | Truman Kilen, spuds | MIT / Apache-2.0 | `.pak` layout; its sample paks are the v1-v11 test set |
| [retoc](https://github.com/trumank/retoc) | Truman Kilen, Archengius | MIT | IoStore and zen packages |
| [UAssetAPI](https://github.com/atenfyr/UAssetAPI) | atenfyr | MIT | Cooked UE4/UE5 test assets |
| [Animation Compression Library](https://github.com/nfrechette/acl) | Nicholas Frechette and contributors | MIT | Inline ACL animation decoding |
| [Dumper-7](https://github.com/Encryqed/Dumper-7), [UE4SS](https://github.com/UE4SS-RE/RE-UE4SS) | their contributors | | `.usmap` mappings format |
| [PuyoTools](https://github.com/nickworonekin/puyotools) | Nick Woronekin | MIT | Dreamcast PowerVR textures |
| [OldUnreal](https://www.oldunreal.com/) | the OldUnreal team | | UT99 v469 headers (`UnTex.h`), patched UT99/UT2004 installs for testing |
| [MS-PATCH LZX DELTA spec](https://learn.microsoft.com/en-us/openspecs/exchange_server_protocols/ms-patch/cc78752a-b4af-4eee-88cb-01f4d8a4c2bf), [libmspack](https://github.com/kyz/libmspack), [gcab](https://github.com/GNOME/gcab) | Microsoft, Stuart Caie, GNOME | | LZX decoding |

## Code included from other projects

- [`lzxd`](https://github.com/Lonami/lzxd) 0.2.7 by Lonami (MIT OR Apache-2.0),
  vendored and modified for Xbox 360 streams in
  `crates/unrealizer-core/src/compression/lzxd/`.
- Code that closely follows UE Viewer and ACL carries their MIT notices in
  [third-party/](third-party/).

Release downloads include `THIRD-PARTY-LICENSES.txt` with the license of every
compiled-in crate and the notices above.

## Libraries

Unrealizer is built on [egui](https://github.com/emilk/egui) and
[wgpu](https://github.com/gfx-rs/wgpu) (viewer), [gltf](https://github.com/gltf-rs/gltf),
[image](https://github.com/image-rs/image), [exr](https://github.com/johannesvollmer/exrs),
[texpresso](https://github.com/jansol/texpresso) and
[texture2ddecoder](https://github.com/UniversalGameExtraction/texture2ddecoder) (textures),
[lewton](https://github.com/RustAudio/lewton) (Ogg Vorbis),
[flate2](https://github.com/rust-lang/flate2-rs), [oozextract](https://github.com/lvlvllvlvllvlvl/oozextract),
[lzo](https://github.com/SecurityRonin/lzo), [ruzstd](https://github.com/KillingSpark/zstd-rs),
[lz4_flex](https://github.com/PSeitz/lz4_flex) and
[brotli-decompressor](https://github.com/dropbox/rust-brotli-decompressor) (compression),
[aes](https://github.com/RustCrypto/block-ciphers), [glam](https://github.com/bitshifter/glam-rs),
[clap](https://github.com/clap-rs/clap), [serde](https://github.com/serde-rs/serde) and
[mimalloc](https://github.com/microsoft/mimalloc) (the command line's memory allocator).
The viewer's fonts (Ubuntu Light, Hack, Noto Emoji, emoji-icon-font) come with egui. Full list:
`Cargo.lock` and `THIRD-PARTY-LICENSES.txt`.

## Rendering

The viewer and Photo Mode use these published techniques: GGX specular (Walter et al.),
Brian Karis's split-sum environment BRDF fit, Krzysztof Narkowicz's ACES fit,
Troy Sobotka's AgX view transform, Jorge Jimenez's interleaved gradient noise,
Vogel-disk sampling and Dave Hoskins's hash functions.

## Tools and community

- [Blender](https://www.blender.org/) for the import add-on and checking exports.
- [Khronos glTF Validator](https://github.com/KhronosGroup/glTF-Validator) for every glTF test.
- [Unreal Archive](https://unrealarchive.org/) for the missing-package links.
- [UTComp](https://github.com/Deaod/UTComp) (GPL-3.0) as a real-world UnrealScript test.
- The [Unreal Wiki](https://wiki.beyondunreal.com/) and the BeyondUnreal, OldUnreal,
  ModDB, Nexus Mods and GameBanana communities for decades of format notes and mods.

Missing someone? Open an issue or pull request.
