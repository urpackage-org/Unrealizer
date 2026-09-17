# Stage 06: Audio

Sound deserialization, .umx tracker module handling, codec conversion.

## Inputs

| Source | File | Why |
|--------|------|-----|
| Stage 01 output | Package reading | Sound objects live in packages |
| _config | `prior-art.md` | Reference for sound object formats |
| references | `tracker-formats.md` | IT/S3M/XM/MOD format documentation |
| shared | `conversion-rules.md` section: Sound rules | Conversion heuristics |

## Process

1. Deserialize UE1/2 sounds: PCM WAV embedded in .uax packages
2. Deserialize UE2/3 sounds: Ogg Vorbis compressed
3. Deserialize UE4/5 sounds: SoundWave (Opus, Vorbis, ADPCM, platform-specific)
4. Populate IrSound (always decode to PCM)
5. Handle .umx tracker modules: detect format (IT/S3M/XM/MOD), preserve raw data
6. Render tracker modules to WAV for UE3+ targets (via openmpt)
7. Re-encode audio for target engine (PCM for UE1, Vorbis for UE2/3, Opus for UE4/5)
8. Export to WAV, OGG

## Outputs

| Artifact | Location | Format |
|----------|----------|--------|
| Sound IR | `crates/unrealizer-core/src/ir/sound.rs`, `music.rs` | Rust source |
| Per-engine sound deserializers | `crates/unrealizer-core/src/assets/ue*/sound.rs` | Rust source |
| Sound converter | `crates/unrealizer-core/src/convert/sound.rs` | Rust source |
| WAV/OGG export | `crates/unrealizer-core/src/export/wav.rs` | Rust source |

## Audit

- Extract a UT99 .uax sound, export to WAV, verify playback — **pass** (`AmbOutside.uax` → RIFF WAVE via `unrealizer export-sound`)
- Extract a .umx tracker module, verify format detection, render to WAV — **partial**: `Chizra1.umx` detects as S3M. Render-to-WAV (openmpt) not started.
- Convert UE1 sound to UE4 SoundWave, verify import in editor — **not started** (WAV interchange is the v1 path).
