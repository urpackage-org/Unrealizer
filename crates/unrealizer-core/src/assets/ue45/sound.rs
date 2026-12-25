// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked and uncooked UE4/UE5 `USoundWave` reader (UE5.8 `SoundWave.cpp`,
//! CUE4Parse `USoundWave.cs`, UEViewer `UnSound.h`):
//! supports UE5 `EClassSerializationControlExtension`, `ESoundWaveFlag`,
//! UE5.4+ `PlatformCuePoints`, cooked `FFormatContainer` (`OGG`, `PCM`, `WAV`,
//! `BINKA`, `RADA`, `OPUS`, `ADPCM`), uncooked `FByteBulkData` /
//! `FEditorBulkData` + `FPackageTrailer`, and `FStreamedAudioChunk`
//! reassembly (`SeekOffsetInAudioFrames` and `"SEEK"` seek-table stripping).

use super::bulk::{read_bulk_inflated, read_bulk_status, BulkFiles, BulkPayload};
use super::props::{skip_object_guid, Ctx, Prop};
use crate::binary::BinaryReader;
use crate::error::{ParseError, Result};
use crate::ir::sound::{AudioFormat, IrSound};
use crate::package::{ExportEntry, Package, PACKAGE_FILE_TAG};

const VER_UE4_SOUND_COMPRESSION_TYPE_ADDED: i32 = 392;
const VER_UE5_PROPERTY_TAG_EXTENSION: i32 = 1011;
const REMOVE_COMPRESSION_NAME: i32 = 12;
const SOUNDWAVE_VIRTUALIZATION_UPDATE: i32 = 66;
const MAX_FORMATS: i32 = 16;
const MAX_CHUNKS: i32 = 4096;
const MAX_CUE_POINTS: i32 = 65536;
const MAX_EDITOR_BULK_BYTES: u64 = 512 * 1024 * 1024;

// `ESoundWaveFlag` (`SoundWave.cpp:1269-1276`)
const SOUNDWAVE_COOKED_FLAG: u32 = 1 << 0;
const SOUNDWAVE_HAS_OWNER_LOADING_BEHAVIOR_FLAG: u32 = 1 << 1;

// `FStreamedAudioChunk` flags (`SoundWave.cpp:869-874`)
const CHUNK_HAS_SEEK_OFFSET: u32 = 1 << 1;

// `FEditorBulkData::EFlags`
const EBD_IS_VIRTUALIZED: u32 = 1 << 0;
const EBD_HAS_PAYLOAD_SIDECAR_FILE: u32 = 1 << 1;
const EBD_REFERENCES_LEGACY_FILE: u32 = 1 << 2;
const EBD_LEGACY_FILE_IS_COMPRESSED: u32 = 1 << 3;
const EBD_STORED_IN_PACKAGE_TRAILER: u32 = 1 << 9;
const EBD_IS_COOKED: u32 = 1 << 10;
const EBD_WAS_DETACHED: u32 = 1 << 11;

// `FPackageTrailer` tags
const TRAILER_HEADER_TAG: u64 = 0xD1C4_3B2E_80A5_F697;
const TRAILER_FOOTER_TAG: u64 = 0x29BF_CA04_5138_DE76;
const COMPRESSED_BUFFER_MAGIC: u32 = 0xB775_6362;

/// Reads a cooked or uncooked UE4/UE5 `SoundWave` export into [`IrSound`].
pub fn read_sound_wave(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    ubulk: Option<&[u8]>,
) -> Result<IrSound> {
    let ctx = Ctx::new(pkg)?;
    let off = u64::try_from(export.serial_offset).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: format!("SoundWave {}: negative serial offset", export.object_name),
    })?;
    let export_end = if export.serial_size > 0 {
        off.saturating_add(export.serial_size as u64)
            .min(data.len() as u64)
    } else {
        data.len() as u64
    };
    let mut r = BinaryReader::new(&data[..export_end as usize]);
    r.seek(off);

    // UE 5.4+ (VER_UE5_PROPERTY_TAG_EXTENSION = 1011) serializes
    // EClassSerializationControlExtension before root UObject tagged properties.
    if !ctx.unversioned_props && ctx.ue5 >= VER_UE5_PROPERTY_TAG_EXTENSION {
        let ext = r.read_u8()?;
        if ext & 0x02 != 0 {
            r.read_u8()?; // EOverriddenPropertyOperation
        }
    }

    let props = ctx.read_object_props(&mut r, "SoundWave")?;
    skip_object_guid(&mut r)?;

    let prop_streaming = props
        .get("bStreaming")
        .and_then(Prop::as_i64)
        .map(|v| v != 0);
    let prop_lb = props
        .get("LoadingBehavior")
        .and_then(parse_loading_behavior);
    let raw_rate = props.get("SampleRate").and_then(Prop::as_i64);
    let raw_channels = props.get("NumChannels").and_then(Prop::as_i64);
    let sample_rate = raw_rate.unwrap_or(44_100).clamp(1_000, 384_000) as u32;
    let num_channels = raw_channels.unwrap_or(1).clamp(1, 16) as u16;

    let wave_flags = r.read_u32()?;
    let b_cooked = (wave_flags & SOUNDWAVE_COOKED_FLAG) != 0;
    let has_owner_lb = (wave_flags & SOUNDWAVE_HAS_OWNER_LOADING_BEHAVIOR_FLAG) != 0;
    let owner_lb = ((wave_flags >> 2) & 0b111) as u8;
    let effective_lb = if b_cooked && has_owner_lb && prop_lb != Some(4) {
        Some(owner_lb)
    } else {
        prop_lb
    };
    let primary_streaming = match prop_streaming {
        Some(b) => b,
        None => {
            if !b_cooked {
                false
            } else if ctx.ue5 >= 1000 {
                effective_lb != Some(4) // UE5 stream caching defaults to streaming unless ForceInline (4)
            } else {
                matches!(effective_lb, Some(1..=3))
            }
        }
    };

    let after_flags = r.position();
    let files = BulkFiles {
        data,
        ubulk,
        uptnl: None,
        start: pkg.header.bulk_data_start_offset,
        ue4: ctx.ue4,
    };

    let fw_ver = ctx.custom_version(0xCFFC743F, 0x43B04480, 0x939114DF, 0x171D2073);
    let default_dummy = ctx.ue4 >= VER_UE4_SOUND_COMPRESSION_TYPE_ADDED
        && match fw_ver {
            Some(v) => v < REMOVE_COMPRESSION_NAME,
            None => !ctx.at_least(4, 13),
        };

    let attempts: Vec<(bool, bool)> = if b_cooked {
        vec![
            (default_dummy, primary_streaming),
            (default_dummy, !primary_streaming),
            (!default_dummy, primary_streaming),
            (!default_dummy, !primary_streaming),
        ]
    } else {
        vec![(default_dummy, false), (!default_dummy, false)]
    };

    let mut first_err = None;
    let mut missing_ubulk_err = None;
    let mut parsed = None;
    for (has_dummy, streaming) in attempts {
        r.seek(after_flags);
        match try_read_sound_body(
            &mut r, &ctx, &files, b_cooked, streaming, has_dummy, export_end,
        ) {
            Ok(res) => {
                parsed = Some(res);
                break;
            }
            Err(e) if is_unrecoverable_sound_unsupported(&e) => return Err(e),
            Err(e) => {
                if matches!(e, ParseError::InvalidData { ref message, .. } if message.contains(".ubulk"))
                {
                    missing_ubulk_err.get_or_insert(e);
                } else if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }

    let (format_name, payload, used_streaming) = match parsed {
        Some(res) => res,
        None => return Err(missing_ubulk_err.or(first_err).unwrap()),
    };

    let base_fmt = base_format_name(&format_name).to_ascii_uppercase();
    match base_fmt.as_str() {
        "PCM" => {
            let final_payload = if payload.starts_with(b"RIFF") {
                payload
            } else {
                if raw_rate.is_none() || raw_channels.is_none() {
                    return Err(ParseError::InvalidData {
                        offset: off,
                        message: format!(
                            "SoundWave {}: raw PCM payload is missing SampleRate/NumChannels properties",
                            export.object_name
                        ),
                    });
                }
                wrap_pcm_as_wav(&payload, num_channels, sample_rate)?
            };
            Ok(IrSound::new(
                export.object_name.clone(),
                "SoundWave",
                final_payload,
            ))
        }
        "OPUS" => {
            let final_payload =
                if payload.starts_with(b"UEOPUS\0\0") || payload.starts_with(b"UE4OPUS\0") {
                    crate::codecs::audio::ue_opus_to_ogg_opus(&payload)?
                } else {
                    payload
                };
            let detected = AudioFormat::detect(&final_payload);
            let fmt = if detected == AudioFormat::Unknown {
                AudioFormat::Opus
            } else {
                detected
            };
            Ok(IrSound::with_format(
                export.object_name.clone(),
                "SoundWave",
                fmt,
                final_payload,
            ))
        }
        "ADPCM" => {
            if payload.starts_with(b"RIFF") && payload.get(8..12) == Some(b"WAVE") {
                Ok(
                    IrSound::new(export.object_name.clone(), "SoundWave", payload).with_audio_meta(
                        Some(sample_rate),
                        Some(num_channels),
                        Some(!used_streaming),
                    ),
                )
            } else {
                if raw_rate.is_none() || raw_channels.is_none() {
                    return Err(ParseError::InvalidData {
                        offset: off,
                        message: format!(
                            "SoundWave {}: headerless ADPCM payload is missing SampleRate/NumChannels properties",
                            export.object_name
                        ),
                    });
                }
                Ok(IrSound::with_format(
                    export.object_name.clone(),
                    "SoundWave",
                    AudioFormat::Adpcm,
                    payload,
                )
                .with_audio_meta(
                    Some(sample_rate),
                    Some(num_channels),
                    Some(!used_streaming),
                ))
            }
        }
        "BINKA" => {
            let detected = AudioFormat::detect(&payload);
            let fmt = if detected == AudioFormat::Unknown {
                AudioFormat::Binka
            } else {
                detected
            };
            Ok(IrSound::with_format(
                export.object_name.clone(),
                "SoundWave",
                fmt,
                payload,
            ))
        }
        "RADA" => {
            let detected = AudioFormat::detect(&payload);
            let fmt = if detected == AudioFormat::Unknown {
                AudioFormat::Rada
            } else {
                detected
            };
            Ok(IrSound::with_format(
                export.object_name.clone(),
                "SoundWave",
                fmt,
                payload,
            ))
        }
        _ => Ok(IrSound::new(
            export.object_name.clone(),
            "SoundWave",
            payload,
        )),
    }
}

fn is_unrecoverable_sound_unsupported(err: &ParseError) -> bool {
    matches!(
        err,
        ParseError::Unsupported(msg) if msg.contains("0xFFFF") || msg.contains("Oodle")
    )
}

fn parse_loading_behavior(prop: &Prop) -> Option<u8> {
    if let Some(v) = prop.as_i64() {
        return u8::try_from(v).ok();
    }
    let s = prop.as_str()?;
    match s.rsplit("::").next().unwrap_or(s) {
        "Inherited" => Some(0),
        "RetainOnLoad" => Some(1),
        "PrimeOnLoad" => Some(2),
        "LoadOnDemand" => Some(3),
        "ForceInline" => Some(4),
        _ => None,
    }
}

fn base_format_name(fmt: &str) -> &str {
    fmt.split('_').next().unwrap_or(fmt)
}

fn try_read_sound_body<'a>(
    r: &mut BinaryReader<'a>,
    ctx: &Ctx<'_>,
    files: &BulkFiles<'a>,
    b_cooked: bool,
    b_streaming: bool,
    has_dummy_name: bool,
    export_end: u64,
) -> Result<(String, Vec<u8>, bool)> {
    if has_dummy_name {
        ctx.name(r)?;
    }

    // UE 5.4+ `USoundWave::SerializeCuePoints` (`SoundWave.cpp:1392, 5125-5178`).
    if b_cooked && ctx.ue5 >= VER_UE5_PROPERTY_TAG_EXTENSION {
        let cue_pos = r.position();
        let cue_count = r.read_i32()?;
        if !(0..=MAX_CUE_POINTS).contains(&cue_count) {
            return Err(ParseError::InvalidData {
                offset: cue_pos,
                message: format!("SoundWave cue point count {cue_count} out of range"),
            });
        }
        for _ in 0..cue_count {
            ctx.read_object_props(r, "SoundWaveCuePoint")?;
        }
    }

    let mut formats: Vec<(String, Vec<u8>)> = Vec::new();
    let mut missing_ubulk = false;
    if !b_streaming {
        if b_cooked {
            let count = r.read_i32()?;
            if !(0..=MAX_FORMATS).contains(&count) {
                return Err(ParseError::InvalidData {
                    offset: r.position(),
                    message: format!("SoundWave format count {count} out of range"),
                });
            }
            for _ in 0..count {
                let fmt = ctx.name(r)?;
                match read_bulk_status(r, files)? {
                    BulkPayload::Bytes(bytes) if !bytes.is_empty() => {
                        formats.push((fmt, bytes.to_vec()));
                    }
                    BulkPayload::MissingExternalFile => missing_ubulk = true,
                    BulkPayload::Bytes(_) | BulkPayload::Empty => {}
                }
            }
        } else {
            let main_ver = ctx.custom_version(0x697D_D581, 0xE64F_41AB, 0xAA4A_51EC, 0xBEB7_B628);
            let use_editor_bulk = match main_ver {
                Some(v) => v >= SOUNDWAVE_VIRTUALIZATION_UPDATE,
                None => ctx.at_least(5, 1),
            };
            if use_editor_bulk {
                if let Some(bytes) = read_editor_bulk(r, files.data)? {
                    if !bytes.is_empty() {
                        if crate::codecs::audio::is_oodle_wave_wav(&bytes) {
                            return Err(ParseError::Unsupported(
                                "SoundWave raw data uses proprietary Oodle Wave compression (wFormatTag=0xFFFF, EnableUEWavComp)".into(),
                            ));
                        }
                        formats.push(("RAW".into(), bytes));
                    }
                }
            } else {
                let bulk_pos = r.position();
                match read_bulk_status(r, files) {
                    Ok(BulkPayload::Bytes(bytes)) if !bytes.is_empty() => {
                        if crate::codecs::audio::is_oodle_wave_wav(bytes) {
                            return Err(ParseError::Unsupported(
                                "SoundWave raw data uses proprietary Oodle Wave compression (wFormatTag=0xFFFF, EnableUEWavComp)".into(),
                            ));
                        }
                        formats.push(("RAW".into(), bytes.to_vec()));
                    }
                    Ok(BulkPayload::MissingExternalFile) => missing_ubulk = true,
                    Ok(BulkPayload::Bytes(_) | BulkPayload::Empty) => {}
                    Err(ParseError::UnsupportedCompression { .. }) => {
                        r.seek(bulk_pos);
                        if let Some(bytes) = read_bulk_inflated(r, files)? {
                            if !bytes.is_empty() {
                                if crate::codecs::audio::is_oodle_wave_wav(&bytes) {
                                    return Err(ParseError::Unsupported(
                                        "SoundWave raw data uses proprietary Oodle Wave compression (wFormatTag=0xFFFF, EnableUEWavComp)".into(),
                                    ));
                                }
                                formats.push(("RAW".into(), bytes));
                            }
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
    }

    r.skip(16)?; // CompressedDataGuid

    let export_remaining = export_end.saturating_sub(r.position());
    if b_cooked && (b_streaming || (formats.is_empty() && !missing_ubulk && export_remaining >= 12))
    {
        let num_chunks = r.read_i32()?;
        if !(0..=MAX_CHUNKS).contains(&num_chunks) {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: format!("SoundWave chunk count {num_chunks} out of range"),
            });
        }
        let streamed_fmt = ctx.name(r)?;
        let base_streamed_fmt = base_format_name(&streamed_fmt).to_ascii_uppercase();
        let mut combined = Vec::new();
        for _ in 0..num_chunks {
            let chunk_flags = r.read_u32()?;
            let bytes = match read_bulk_status(r, files)? {
                BulkPayload::Bytes(b) => Some(b),
                BulkPayload::MissingExternalFile => {
                    missing_ubulk = true;
                    None
                }
                BulkPayload::Empty => None,
            };
            let data_size = if ctx.at_least(4, 4) {
                r.read_i32()?
            } else {
                bytes.and_then(|b| i32::try_from(b.len()).ok()).unwrap_or(0)
            };
            let audio_size = if ctx.at_least(4, 19) {
                r.read_i32()?
            } else {
                data_size
            };
            if chunk_flags & CHUNK_HAS_SEEK_OFFSET != 0 {
                let _seek_offset_in_audio_frames = r.read_u32()?;
            }
            if let Some(chunk) = bytes {
                if audio_size > 0 && audio_size as usize > chunk.len() {
                    return Err(ParseError::InvalidData {
                        offset: r.position(),
                        message: format!(
                            "AudioDataSize {audio_size} exceeds {} chunk bytes",
                            chunk.len()
                        ),
                    });
                }
                let take = if audio_size > 0 {
                    audio_size as usize
                } else {
                    chunk.len()
                };
                let mut slice = &chunk[..take];
                if matches!(base_streamed_fmt.as_str(), "BINKA" | "RADA" | "OPUS")
                    && slice.starts_with(b"SEEK")
                {
                    slice = strip_chunk_seek_table(slice)?;
                }
                combined.extend_from_slice(slice);
            }
        }
        if missing_ubulk {
            return Err(ParseError::InvalidData {
                offset: r.position(),
                message: "SoundWave payload lives in an external .ubulk file that was not found"
                    .into(),
            });
        }
        if !combined.is_empty() {
            return Ok((streamed_fmt, combined, true));
        }
    }

    let err_pos = r.position();
    pick_best_format(formats)
        .map(|(fmt, bytes)| (fmt, bytes, false))
        .ok_or_else(|| {
            if missing_ubulk {
                ParseError::InvalidData {
                    offset: err_pos,
                    message:
                        "SoundWave payload lives in an external .ubulk file that was not found"
                            .into(),
                }
            } else {
                ParseError::EmptyAsset(
                    "SoundWave contains no inline or .ubulk audio payload (saved empty)".into(),
                )
            }
        })
}

/// Strip `FStreamedAudioChunkSeekTable` (`"SEEK"` / `'KEES'`) prefix from a
/// UE5 streamed chunk (`StreamedAudioChunkSeekTable.cpp:73-328`).
fn strip_chunk_seek_table(chunk: &[u8]) -> Result<&[u8]> {
    if !chunk.starts_with(b"SEEK") {
        return Ok(chunk);
    }
    if chunk.len() < 5 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "truncated FStreamedAudioChunkSeekTable header".into(),
        });
    }
    let mode = chunk[4];
    let skip = match mode {
        0 => {
            if chunk.len() < 15 {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: "truncated Mode 0 FStreamedAudioChunkSeekTable".into(),
                });
            }
            let count = i32::from_le_bytes(chunk[11..15].try_into().unwrap());
            let count = usize::try_from(count).map_err(|_| ParseError::InvalidData {
                offset: 11,
                message: format!("negative Mode 0 seek table count {count}"),
            })?;
            15usize
                .checked_add(count.checked_mul(2).ok_or(ParseError::InvalidData {
                    offset: 11,
                    message: "Mode 0 seek table size overflow".into(),
                })?)
                .ok_or(ParseError::InvalidData {
                    offset: 11,
                    message: "Mode 0 seek table end overflow".into(),
                })?
        }
        1 => {
            if chunk.len() < 9 {
                return Err(ParseError::InvalidData {
                    offset: 0,
                    message: "truncated Mode 1 FStreamedAudioChunkSeekTable".into(),
                });
            }
            let n0 = i32::from_le_bytes(chunk[5..9].try_into().unwrap());
            let n0 = usize::try_from(n0).map_err(|_| ParseError::InvalidData {
                offset: 5,
                message: format!("negative Mode 1 seek table offset count {n0}"),
            })?;
            let after_offsets = 9usize
                .checked_add(n0.checked_mul(2).ok_or(ParseError::InvalidData {
                    offset: 5,
                    message: "Mode 1 seek table offsets overflow".into(),
                })?)
                .ok_or(ParseError::InvalidData {
                    offset: 5,
                    message: "Mode 1 seek table offsets end overflow".into(),
                })?;
            let n1_off = after_offsets
                .checked_add(4)
                .ok_or(ParseError::InvalidData {
                    offset: after_offsets as u64,
                    message: "Mode 1 seek table FirstTimeItem overflow".into(),
                })?;
            let n1_end = n1_off.checked_add(4).ok_or(ParseError::InvalidData {
                offset: n1_off as u64,
                message: "Mode 1 seek table times count overflow".into(),
            })?;
            if n1_end > chunk.len() {
                return Err(ParseError::InvalidData {
                    offset: n1_off as u64,
                    message: "truncated Mode 1 FStreamedAudioChunkSeekTable times".into(),
                });
            }
            let n1 = i32::from_le_bytes(chunk[n1_off..n1_end].try_into().unwrap());
            let n1 = usize::try_from(n1).map_err(|_| ParseError::InvalidData {
                offset: n1_off as u64,
                message: format!("negative Mode 1 seek table times count {n1}"),
            })?;
            n1_end
                .checked_add(n1.checked_mul(2).ok_or(ParseError::InvalidData {
                    offset: n1_off as u64,
                    message: "Mode 1 seek table times size overflow".into(),
                })?)
                .ok_or(ParseError::InvalidData {
                    offset: n1_off as u64,
                    message: "Mode 1 seek table end overflow".into(),
                })?
        }
        other => {
            return Err(ParseError::InvalidData {
                offset: 4,
                message: format!("unknown FStreamedAudioChunkSeekTable mode {other}"),
            });
        }
    };
    if skip > chunk.len() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!(
                "FStreamedAudioChunkSeekTable size ({skip}) exceeds chunk length ({})",
                chunk.len()
            ),
        });
    }
    Ok(&chunk[skip..])
}

fn pick_best_format(mut formats: Vec<(String, Vec<u8>)>) -> Option<(String, Vec<u8>)> {
    const PREFERENCE: [&str; 8] = ["OGG", "WAV", "PCM", "BINKA", "OPUS", "ADPCM", "RADA", "RAW"];
    for wanted in PREFERENCE {
        if let Some(idx) = formats
            .iter()
            .position(|(name, _)| base_format_name(name).eq_ignore_ascii_case(wanted))
        {
            return Some(formats.swap_remove(idx));
        }
    }
    formats.into_iter().next()
}

/// Read UE5.1+ `FEditorBulkData` and decompress its `FCompressedBuffer`
/// (either inline at `OffsetInFile` or via `FPackageTrailer` at EOF).
pub(super) fn read_editor_bulk(r: &mut BinaryReader, data: &[u8]) -> Result<Option<Vec<u8>>> {
    let at = r.position();
    let flags = r.read_u32()?;
    r.skip(16)?; // BulkDataId: FGuid
    let payload_id_slice = r.read_bytes(20)?;
    let mut payload_id = [0u8; 20];
    payload_id.copy_from_slice(payload_id_slice);
    let payload_size = r.read_i64()?;

    let offset_in_file = if (flags & EBD_STORED_IN_PACKAGE_TRAILER) == 0
        && (flags & EBD_IS_VIRTUALIZED) == 0
        && (flags & EBD_IS_COOKED) == 0
    {
        Some(r.read_i64()?)
    } else {
        None
    };

    if payload_size == 0 || (flags & EBD_WAS_DETACHED) != 0 {
        return Ok(None);
    }

    if (flags & EBD_STORED_IN_PACKAGE_TRAILER) != 0 {
        if let Some(payload) = find_payload_in_package_trailer(data, &payload_id)? {
            return Ok(Some(payload));
        }
        if (flags & EBD_HAS_PAYLOAD_SIDECAR_FILE) != 0 {
            return Err(ParseError::Unsupported(
                "editor bulk data payload is stored in an external .upayload sidecar file".into(),
            ));
        }
        return Ok(None);
    }

    if (flags & EBD_HAS_PAYLOAD_SIDECAR_FILE) != 0 {
        return Err(ParseError::Unsupported(
            "editor bulk data payload is stored in an external .upayload sidecar file".into(),
        ));
    }

    if (flags & EBD_IS_VIRTUALIZED) != 0 {
        return Ok(None);
    }

    let Some(off) = offset_in_file else {
        return Ok(None);
    };
    if off < 0 {
        return Ok(None);
    }
    let off_usize = usize::try_from(off).map_err(|_| ParseError::InvalidData {
        offset: at,
        message: format!("invalid FEditorBulkData OffsetInFile {off}"),
    })?;
    if off_usize > data.len() {
        return Err(ParseError::InvalidData {
            offset: at,
            message: format!(
                "FEditorBulkData OffsetInFile {off_usize} exceeds file length {}",
                data.len()
            ),
        });
    }

    if (flags & EBD_REFERENCES_LEGACY_FILE) != 0 {
        let len = usize::try_from(payload_size).map_err(|_| ParseError::InvalidData {
            offset: at,
            message: format!("invalid legacy bulk payload size {payload_size}"),
        })?;
        if (flags & EBD_LEGACY_FILE_IS_COMPRESSED) != 0 {
            let compressed = data
                .get(off_usize..)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: at,
                    message: format!("legacy bulk offset {off_usize} out of range"),
                })?;
            return inflate_legacy_compressed_chunks(compressed, len).map(Some);
        }
        let end = off_usize
            .checked_add(len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: at,
                message: "legacy bulk range overflow".into(),
            })?;
        let slice = data
            .get(off_usize..end)
            .ok_or_else(|| ParseError::InvalidData {
                offset: at,
                message: format!(
                    "legacy bulk payload {off_usize}..{end} out of bounds ({})",
                    data.len()
                ),
            })?;
        return Ok(Some(slice.to_vec()));
    }

    decompress_compressed_buffer(data, off_usize).map(Some)
}

fn inflate_legacy_compressed_chunks(data: &[u8], expected_len: usize) -> Result<Vec<u8>> {
    const MAX_OUT: i64 = 512 << 20;
    let mut r = BinaryReader::new(data);
    let bad = |r: &BinaryReader, m: String| ParseError::InvalidData {
        offset: r.position(),
        message: m,
    };
    let tag = r.read_i64()?;
    let block = r.read_i64()?;
    r.skip(8)?; // summed compressed size
    let total = r.read_i64()?;
    if tag as u32 != PACKAGE_FILE_TAG || block <= 0 || !(0..=MAX_OUT).contains(&total) {
        return Err(bad(
            &r,
            format!("bad compressed legacy bulk header (block {block}, size {total})"),
        ));
    }
    let blocks = usize::try_from((total as u64).div_ceil(block as u64))
        .map_err(|_| bad(&r, "compressed legacy bulk block count overflow".into()))?;
    if blocks.saturating_mul(16) > r.remaining() {
        return Err(bad(
            &r,
            format!(
                "compressed legacy bulk claims {blocks} blocks in {} bytes",
                r.remaining()
            ),
        ));
    }
    let mut sizes = Vec::with_capacity(blocks);
    for _ in 0..blocks {
        let (c, u) = (r.read_i64()?, r.read_i64()?);
        if c < 0 || !(0..=block).contains(&u) {
            return Err(bad(
                &r,
                format!("bad compressed legacy bulk block ({c} / {u})"),
            ));
        }
        sizes.push((c as usize, u as usize));
    }
    let mut out = Vec::with_capacity(total as usize);
    for (c, u) in sizes {
        out.extend(crate::compression::decompress(
            crate::compression::CompressionCodec::Zlib,
            r.read_bytes(c)?,
            u,
        )?);
    }
    if out.len() != total as usize || out.len() != expected_len {
        return Err(bad(
            &r,
            format!(
                "inflated legacy bulk {} bytes, expected {total} (payload {expected_len})",
                out.len()
            ),
        ));
    }
    Ok(out)
}

fn find_payload_in_package_trailer(data: &[u8], id: &[u8; 20]) -> Result<Option<Vec<u8>>> {
    if data.len() < 20 {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: "package too small for FPackageTrailer footer".into(),
        });
    }
    let footer_pos = data.len() - 20;
    let mut fr = BinaryReader::new(data);
    fr.seek(footer_pos as u64);
    let footer_tag = fr.read_u64()?;
    let trailer_len = fr.read_u64()?;
    let package_tag = fr.read_u32()?;
    if package_tag != PACKAGE_FILE_TAG || footer_tag != TRAILER_FOOTER_TAG {
        return Err(ParseError::InvalidData {
            offset: footer_pos as u64,
            message: format!(
                "invalid FPackageTrailer footer (tag=0x{footer_tag:016X}, pkg=0x{package_tag:08X})"
            ),
        });
    }
    let trailer_len_usize = usize::try_from(trailer_len)
        .ok()
        .filter(|&l| l >= 28 && l <= data.len())
        .ok_or_else(|| ParseError::InvalidData {
            offset: footer_pos as u64,
            message: format!("implausible FPackageTrailer length {trailer_len}"),
        })?;
    let trailer_pos = data.len() - trailer_len_usize;
    let mut tr = BinaryReader::new(data);
    tr.seek(trailer_pos as u64);
    let header_tag = tr.read_u64()?;
    if header_tag != TRAILER_HEADER_TAG {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!("invalid FPackageTrailer header tag 0x{header_tag:016X}"),
        });
    }
    let version = tr.read_u32()?;
    if version > 2 {
        return Err(ParseError::Unsupported(format!(
            "unsupported FPackageTrailer version {version}"
        )));
    }
    let header_len = tr.read_u32()? as usize;
    let payloads_data_len = tr.read_u64()?;
    let legacy_access_mode = if version < 1 {
        Some(tr.read_u8()?)
    } else {
        None
    };
    let num_payloads = tr.read_i32()?;
    if num_payloads < 0 {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!("negative FPackageTrailer NumPayloads {num_payloads}"),
        });
    }
    let payloads_base =
        trailer_pos
            .checked_add(header_len)
            .ok_or_else(|| ParseError::InvalidData {
                offset: trailer_pos as u64,
                message: "FPackageTrailer header overflow".into(),
            })?;
    let payloads_end = payloads_base
        .checked_add(usize::try_from(payloads_data_len).unwrap_or(usize::MAX))
        .ok_or_else(|| ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: "FPackageTrailer payload region overflow".into(),
        })?;
    if payloads_end > data.len() {
        return Err(ParseError::InvalidData {
            offset: trailer_pos as u64,
            message: format!(
                "FPackageTrailer payloads exceed file size ({payloads_end} > {})",
                data.len()
            ),
        });
    }

    for _ in 0..num_payloads {
        let entry_id = tr.read_bytes(20)?;
        let entry_offset = tr.read_i64()?;
        let compressed_size = tr.read_u64()?;
        let raw_size = tr.read_u64()?;
        if version >= 2 {
            let _flags = tr.read_u16()?;
            let _filter_flags = tr.read_u16()?;
        }
        let access_mode = if version >= 1 {
            tr.read_u8()?
        } else if entry_offset != -1 {
            legacy_access_mode.unwrap_or(0)
        } else {
            2
        };

        if entry_id == id {
            return match access_mode {
                0 => {
                    if entry_offset < 0 {
                        return Ok(None);
                    }
                    let abs = payloads_base
                        .checked_add(usize::try_from(entry_offset).unwrap_or(usize::MAX))
                        .filter(|&p| p < payloads_end)
                        .ok_or_else(|| ParseError::InvalidData {
                            offset: trailer_pos as u64,
                            message: format!(
                                "FPackageTrailer local payload offset {entry_offset} out of bounds"
                            ),
                        })?;
                    super::bulk::decode_trailer_payload(
                        &data[..payloads_end],
                        abs,
                        compressed_size,
                        raw_size,
                        decompress_compressed_buffer,
                    )
                    .map(Some)
                }
                1 => Err(ParseError::Unsupported(
                    "FPackageTrailer payload is referenced in an external workspace domain file"
                        .into(),
                )),
                2 => Ok(None),
                other => Err(ParseError::InvalidData {
                    offset: tr.position(),
                    message: format!("unknown FPackageTrailer access mode {other}"),
                }),
            };
        }
    }
    Ok(None)
}

fn decompress_compressed_buffer(data: &[u8], offset: usize) -> Result<Vec<u8>> {
    let header_end = offset
        .checked_add(64)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: "FCompressedBuffer header offset overflow".into(),
        })?;
    let hdr = data
        .get(offset..header_end)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "truncated FCompressedBuffer header at {offset} (file len {})",
                data.len()
            ),
        })?;
    let magic = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if magic != COMPRESSED_BUFFER_MAGIC {
        return Err(ParseError::InvalidData {
            offset: offset as u64,
            message: format!("bad FCompressedBuffer magic 0x{magic:08X}"),
        });
    }
    let method = hdr[8];
    let block_size_exp = hdr[11];
    let block_count = u32::from_be_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    let total_raw_size = u64::from_be_bytes([
        hdr[16], hdr[17], hdr[18], hdr[19], hdr[20], hdr[21], hdr[22], hdr[23],
    ]);
    let total_compressed_size = u64::from_be_bytes([
        hdr[24], hdr[25], hdr[26], hdr[27], hdr[28], hdr[29], hdr[30], hdr[31],
    ]);

    if total_compressed_size < 64 || total_raw_size > MAX_EDITOR_BULK_BYTES {
        return Err(ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "implausible FCompressedBuffer sizes (raw={total_raw_size}, compressed={total_compressed_size})"
            ),
        });
    }
    let comp_len = usize::try_from(total_compressed_size).map_err(|_| ParseError::InvalidData {
        offset: offset as u64,
        message: "FCompressedBuffer compressed size overflow".into(),
    })?;
    let end = offset
        .checked_add(comp_len)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: "FCompressedBuffer end offset overflow".into(),
        })?;
    let body = data
        .get(header_end..end)
        .ok_or_else(|| ParseError::InvalidData {
            offset: offset as u64,
            message: format!(
                "FCompressedBuffer {offset}..{end} exceeds buffer length {}",
                data.len()
            ),
        })?;

    let raw_len = total_raw_size as usize;
    if raw_len == 0 {
        return Ok(Vec::new());
    }

    match method {
        0 => {
            if body.len() < raw_len {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "uncompressed FCompressedBuffer has {} bytes, expected {raw_len}",
                        body.len()
                    ),
                });
            }
            Ok(body[..raw_len].to_vec())
        }
        3 | 4 => {
            let codec = if method == 3 { "Oodle" } else { "LZ4" };
            if block_size_exp >= 31 {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "implausible FCompressedBuffer block exponent {block_size_exp}"
                    ),
                });
            }
            let block_max = 1usize << block_size_exp;
            let meta_bytes = block_count
                .checked_mul(4)
                .ok_or_else(|| ParseError::InvalidData {
                    offset: offset as u64,
                    message: "FCompressedBuffer block table overflow".into(),
                })?;
            if body.len() < meta_bytes {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: "FCompressedBuffer truncated block size table".into(),
                });
            }
            let mut pos = meta_bytes;
            let mut out = Vec::with_capacity(raw_len);
            for i in 0..block_count {
                let c_size = u32::from_be_bytes([
                    body[i * 4],
                    body[i * 4 + 1],
                    body[i * 4 + 2],
                    body[i * 4 + 3],
                ]) as usize;
                let remaining = raw_len.saturating_sub(out.len());
                let raw_block = remaining.min(block_max);
                let chunk_end = pos
                    .checked_add(c_size)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: offset as u64,
                        message: "FCompressedBuffer block offset overflow".into(),
                    })?;
                let chunk = body
                    .get(pos..chunk_end)
                    .ok_or_else(|| ParseError::InvalidData {
                        offset: offset as u64,
                        message: format!(
                            "FCompressedBuffer block {i} ({pos}..{chunk_end}) truncated"
                        ),
                    })?;
                pos = chunk_end;
                if c_size >= raw_block {
                    out.extend_from_slice(&chunk[..raw_block]);
                } else {
                    let dec = crate::compression::decompress_named(codec, chunk, raw_block)?;
                    out.extend_from_slice(&dec);
                }
            }
            if out.len() != raw_len {
                return Err(ParseError::InvalidData {
                    offset: offset as u64,
                    message: format!(
                        "FCompressedBuffer decoded {} bytes, expected {raw_len}",
                        out.len()
                    ),
                });
            }
            Ok(out)
        }
        other => Err(ParseError::Unsupported(format!(
            "unsupported FCompressedBuffer compression method {other}"
        ))),
    }
}

fn wrap_pcm_as_wav(pcm: &[u8], channels: u16, sample_rate: u32) -> Result<Vec<u8>> {
    let bits_per_sample: u16 = 16;
    let block_align = channels * (bits_per_sample / 8);
    let byte_rate = sample_rate * block_align as u32;
    let data_len = u32::try_from(pcm.len()).map_err(|_| ParseError::InvalidData {
        offset: 0,
        message: "PCM audio exceeds 4 GiB WAV limit".into(),
    })?;
    let riff_len = 36u32.checked_add(data_len).ok_or(ParseError::InvalidData {
        offset: 0,
        message: "PCM audio exceeds 4 GiB WAV RIFF limit".into(),
    })?;

    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_len.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::sound::AudioFormat;
    use crate::package::{
        EngineGeneration, ImportEntry, NameTableEntry, ObjectRef, PackageHeader, PACKAGE_FILE_TAG,
    };

    fn dummy_sound_pkg(names: &[&str], file_ver: i32) -> Package {
        let entries = names
            .iter()
            .map(|&s| NameTableEntry {
                name: s.into(),
                ..Default::default()
            })
            .collect();
        Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue4,
                version: file_ver,
                licensee_version: 0,
                legacy_file_version: -7,
                file_version_ue4: file_ver,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: String::new(),
                package_flags: 0,
                name_count: names.len() as i32,
                name_offset: 0,
                export_count: 1,
                export_offset: 0,
                import_count: 2,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                unversioned: false,
                soft_object_path_count: 0,
            },
            names: entries,
            imports: vec![
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Package".into(),
                    outer: ObjectRef::Null,
                    object_name: "/Script/Engine".into(),
                },
                ImportEntry {
                    class_package: "CoreUObject".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Import(0),
                    object_name: "SoundWave".into(),
                },
            ],
            exports: vec![ExportEntry {
                class: ObjectRef::Import(1),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                object_name: "TestSound".into(),
                flags: 0,
                serial_size: 0,
                serial_offset: 0,
            }],
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn write_fname(buf: &mut Vec<u8>, idx: i32) {
        buf.extend_from_slice(&idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
    }

    fn write_inline_bulk(buf: &mut Vec<u8>, payload: &[u8]) {
        buf.extend_from_slice(&0u32.to_le_bytes()); // flags = inline (0)
        buf.extend_from_slice(&(payload.len() as i32).to_le_bytes()); // ElementCount
        buf.extend_from_slice(&(payload.len() as i32).to_le_bytes()); // SizeOnDisk
        buf.extend_from_slice(&0i64.to_le_bytes()); // OffsetInFile
        buf.extend_from_slice(payload);
    }

    fn write_ubulk_ref(buf: &mut Vec<u8>, offset: i64, size: i32) {
        let flags: u32 = 0x0100; // BULKDATA_PayloadInSeperateFile
        buf.extend_from_slice(&flags.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&offset.to_le_bytes());
    }

    #[test]
    fn reads_cooked_format_container_ogg() {
        let pkg = dummy_sound_pkg(&["None", "OGG"], 514); // UE4.18
        let mut data = Vec::new();
        write_fname(&mut data, 0); // empty properties -> None
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent
        data.extend_from_slice(&1u32.to_le_bytes()); // bCooked = true
        data.extend_from_slice(&1i32.to_le_bytes()); // FormatCount = 1
        write_fname(&mut data, 1); // Format = "OGG"
        let ogg_bytes = b"OggS\x00\x02dummy_vorbis_frame".to_vec();
        write_inline_bulk(&mut data, &ogg_bytes);
        data.extend_from_slice(&[0u8; 16]); // CompressedDataGuid

        let sound = read_sound_wave(&pkg, &pkg.exports[0], &data, None).unwrap();
        assert_eq!(sound.format, AudioFormat::Ogg);
        assert_eq!(sound.data, ogg_bytes);
    }

    #[test]
    fn reassembles_streamed_chunks_across_inline_and_ubulk() {
        let pkg = dummy_sound_pkg(&["None", "bStreaming", "BoolProperty", "OGG"], 518); // UE4.24
        let mut data = Vec::new();
        // Tagged property `bStreaming = true`
        write_fname(&mut data, 1);
        write_fname(&mut data, 2);
        data.extend_from_slice(&0i32.to_le_bytes()); // Size
        data.extend_from_slice(&0i32.to_le_bytes()); // ArrayIndex
        data.push(1u8); // bool value = true
        data.push(0u8); // HasPropertyGuid = 0
        write_fname(&mut data, 0); // None
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent
        data.extend_from_slice(&1u32.to_le_bytes()); // bCooked = true
        data.extend_from_slice(&[0u8; 16]); // CompressedDataGuid
        data.extend_from_slice(&2i32.to_le_bytes()); // NumChunks = 2
        write_fname(&mut data, 3); // StreamedFormat = "OGG"

        // Chunk 0: inline
        data.extend_from_slice(&1u32.to_le_bytes());
        write_inline_bulk(&mut data, b"OggS_part1_");
        data.extend_from_slice(&11i32.to_le_bytes()); // DataSize
        data.extend_from_slice(&11i32.to_le_bytes()); // AudioDataSize (UE4.19+)

        // Chunk 1: in .ubulk with trailing padding trimmed via AudioDataSize
        let ubulk = b"part2_tailZZZZ";
        data.extend_from_slice(&1u32.to_le_bytes());
        write_ubulk_ref(&mut data, 0, ubulk.len() as i32);
        data.extend_from_slice(&(ubulk.len() as i32).to_le_bytes());
        data.extend_from_slice(&10i32.to_le_bytes()); // AudioDataSize = 10 ("part2_tail")

        let sound = read_sound_wave(&pkg, &pkg.exports[0], &data, Some(ubulk)).unwrap();
        assert_eq!(sound.format, AudioFormat::Ogg);
        assert_eq!(sound.data, b"OggS_part1_part2_tail");

        let size_at = data.len() - 4;
        data[size_at..].copy_from_slice(&15i32.to_le_bytes());
        assert!(
            matches!(read_sound_wave(&pkg, &pkg.exports[0], &data, Some(ubulk)),
            Err(ParseError::InvalidData {message, ..}) if message.contains("AudioDataSize"))
        );
    }

    #[test]
    fn wraps_raw_pcm_payload_as_wav() {
        let pkg = dummy_sound_pkg(
            &["None", "SampleRate", "IntProperty", "NumChannels", "PCM"],
            516,
        );
        let mut data = Vec::new();
        // SampleRate = 22050
        write_fname(&mut data, 1);
        write_fname(&mut data, 2);
        data.extend_from_slice(&4i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.push(0u8);
        data.extend_from_slice(&22_050i32.to_le_bytes());
        // NumChannels = 2
        write_fname(&mut data, 3);
        write_fname(&mut data, 2);
        data.extend_from_slice(&4i32.to_le_bytes());
        data.extend_from_slice(&0i32.to_le_bytes());
        data.push(0u8);
        data.extend_from_slice(&2i32.to_le_bytes());
        write_fname(&mut data, 0);
        data.extend_from_slice(&0i32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes()); // bCooked
        data.extend_from_slice(&1i32.to_le_bytes()); // FormatCount = 1
        write_fname(&mut data, 4); // "PCM"
        write_inline_bulk(&mut data, &[1, 0, 2, 0, 3, 0, 4, 0]);
        data.extend_from_slice(&[0u8; 16]);

        let sound = read_sound_wave(&pkg, &pkg.exports[0], &data, None).unwrap();
        assert_eq!(sound.format, AudioFormat::Wav);
        assert_eq!(&sound.data[0..4], b"RIFF");
        assert_eq!(&sound.data[8..12], b"WAVE");
        assert_eq!(sound.data.len(), 52);
    }

    #[test]
    fn reads_pre_ue413_dummy_compression_name_and_never_panics_when_truncated() {
        let pkg = dummy_sound_pkg(&["None", "Dummy", "OGG"], 504); // UE4.12
        let mut data = Vec::new();
        write_fname(&mut data, 0); // None
        data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent
        data.extend_from_slice(&1u32.to_le_bytes()); // bCooked = true
        write_fname(&mut data, 1); // DummyCompressionName
        data.extend_from_slice(&1i32.to_le_bytes()); // FormatCount = 1
        write_fname(&mut data, 2); // OGG
        write_inline_bulk(&mut data, b"OggS_pre413");
        data.extend_from_slice(&[0u8; 16]);

        let sound = read_sound_wave(&pkg, &pkg.exports[0], &data, None).unwrap();
        assert_eq!(sound.format, AudioFormat::Ogg);
        assert_eq!(sound.data, b"OggS_pre413");

        for len in 0..data.len() {
            let _ = read_sound_wave(&pkg, &pkg.exports[0], &data[..len], None);
        }
    }

    #[test]
    fn distinguishes_empty_soundwave_stub_from_missing_ubulk() {
        let pkg = dummy_sound_pkg(&["None", "OGG"], 514);

        let mut empty_data = Vec::new();
        write_fname(&mut empty_data, 0); // empty properties -> None
        empty_data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent
        empty_data.extend_from_slice(&1u32.to_le_bytes()); // bCooked = true
        empty_data.extend_from_slice(&0i32.to_le_bytes()); // FormatCount = 0
        empty_data.extend_from_slice(&[0u8; 16]); // CompressedDataGuid
        let err = read_sound_wave(&pkg, &pkg.exports[0], &empty_data, None).unwrap_err();
        assert!(matches!(err, ParseError::EmptyAsset(_)), "got: {err:?}");

        let mut ubulk_data = Vec::new();
        write_fname(&mut ubulk_data, 0); // empty properties -> None
        ubulk_data.extend_from_slice(&0i32.to_le_bytes()); // ObjectGuid absent
        ubulk_data.extend_from_slice(&1u32.to_le_bytes()); // bCooked = true
        ubulk_data.extend_from_slice(&1i32.to_le_bytes()); // FormatCount = 1
        write_fname(&mut ubulk_data, 1); // Format = "OGG"
        write_ubulk_ref(&mut ubulk_data, 0, 128);
        ubulk_data.extend_from_slice(&[0u8; 16]); // CompressedDataGuid
        let err = read_sound_wave(&pkg, &pkg.exports[0], &ubulk_data, None).unwrap_err();
        assert!(
            matches!(err, ParseError::InvalidData { .. }),
            "got: {err:?}"
        );
        assert!(err.to_string().contains(".ubulk"), "got: {err}");
    }
}
