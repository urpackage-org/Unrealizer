// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context};
use unrealizer_core::assets::{sound, xact};
use unrealizer_core::codecs::audio;
use unrealizer_core::files::write_atomic;
use unrealizer_core::ir::{AudioFormat, IrSound};
use unrealizer_core::package::Package;

/// Export sounds/music from a package. One object (named, or the first)
/// goes to the file `output`; `--all` writes every one into the folder
/// `output`. `wav` decodes Ogg and renders tracker music to WAV; a `.wav`
/// output file name implies it.
pub fn run(
    package_path: &Path,
    object: Option<&str>,
    output: &Path,
    all: bool,
    wav: bool,
) -> anyhow::Result<()> {
    if !super::ue45::using_game() && is_xact_path(package_path) {
        return export_xact(package_path, object, output, all);
    }
    let mut guard = super::ue45::output_guard(package_path)?;
    if !super::ue45::using_game()
        && sniff_header(package_path, 64).is_some_and(|h| audio::is_adx(&h))
    {
        if all {
            bail!("--all applies to packages, not standalone .adx streams");
        }
        let raw_file = std::fs::read(package_path)
            .with_context(|| format!("failed to read {}", package_path.display()))?;
        let wav_bytes = audio::adx_to_wav(&raw_file)
            .with_context(|| format!("failed to decode {}", package_path.display()))?;
        let stem = package_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("sound");
        let s = IrSound::new(stem, "ADX", wav_bytes);
        let dest = resolve_single_dest(output, "wav");
        guard.export(&dest)?;
        return write_sound(&s, &dest, true);
    }
    let loaded;
    let (pkg, raw, ubulk_owned);
    let ubulk: Option<&[u8]> = if super::ue45::using_game() {
        loaded = super::ue45::load(package_path)?;
        pkg = loaded.package;
        raw = loaded.data;
        loaded.bulk.as_deref()
    } else {
        (pkg, raw) = Package::open(package_path)
            .with_context(|| format!("failed to open {}", package_path.display()))?;
        ubulk_owned = std::fs::read(package_path.with_extension("ubulk"))
            .or_else(|_| std::fs::read(package_path.with_extension("uptnl")))
            .ok();
        ubulk_owned.as_deref()
    };

    if all {
        std::fs::create_dir_all(output)
            .with_context(|| format!("failed to create {}", output.display()))?;
        let (mut ok, mut failed) = (0usize, 0usize);
        let mut used_names = HashSet::new();
        for index in sound::sound_exports(&pkg) {
            let name = &pkg.exports[index].object_name;
            let result = sound::read_sound_export(&pkg, index, &raw, ubulk)
                .map_err(anyhow::Error::from)
                .and_then(|s| {
                    let ext = if wav { "wav" } else { s.format.extension() };
                    let base = safe_sound_stem(&s.name);
                    let mut stem = base.clone();
                    let mut n = 1usize;
                    while !used_names.insert(format!("{}.{ext}", stem.to_ascii_lowercase())) {
                        stem = format!("{base}_{n}");
                        n += 1;
                    }
                    let dest = output.join(format!("{stem}.{ext}"));
                    // `used_names` keeps the outputs apart; a fresh copy of the
                    // guard only checks the inputs, however big the bank is.
                    guard.clone().export(&dest)?;
                    write_sound(&s, &dest, wav)
                });
            match result {
                Ok(()) => ok += 1,
                Err(e) => {
                    failed += 1;
                    eprintln!("skip {name}: {e:#}");
                }
            }
        }
        println!(
            "Exported {ok} sound(s) to {} ({failed} failed)",
            output.display()
        );
        if ok == 0 {
            bail!("no sound could be exported");
        }
        return Ok(());
    }

    let s = match object {
        Some(name) => sound::read_sound_by_name(&pkg, name, &raw, ubulk)?,
        None => sound::read_first_sound_with_bulk(&pkg, &raw, ubulk)
            .context("no sound could be read from this package")
            .map_err(|e| super::explain_missing_asset(e, package_path))?,
    };
    let to_wav = wav || has_ext(output, "wav");
    let ext = if to_wav { "wav" } else { s.format.extension() };
    let dest = resolve_single_dest(output, ext);
    guard.export(&dest)?;
    write_sound(&s, &dest, to_wav)
}

pub(super) fn is_xact_path(path: &Path) -> bool {
    has_ext(path, "xwb")
}

pub(super) fn xact_track_names(path: &Path, bank: &xact::WaveBank<'_>) -> Vec<Vec<String>> {
    guarded_track_names(
        path,
        bank,
        &mut unrealizer_core::files::OutputGuard::default(),
    )
}

fn guarded_track_names(
    path: &Path,
    bank: &xact::WaveBank<'_>,
    guard: &mut unrealizer_core::files::OutputGuard,
) -> Vec<Vec<String>> {
    let mut names: Vec<_> = bank
        .tracks
        .iter()
        .map(|track| track.name.iter().cloned().collect::<Vec<_>>())
        .collect();
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut companions: Vec<_> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|candidate| has_ext(candidate, "xsb"))
        .filter_map(|candidate| {
            let stem = candidate.file_stem()?.to_str()?;
            if path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(stem))
            {
                Some((0, candidate))
            } else if stem.eq_ignore_ascii_case("Everything") {
                Some((1, candidate))
            } else {
                None
            }
        })
        .collect();
    companions.sort();
    for (_, companion) in companions {
        guard.protect(&companion);
        let Ok(bytes) = std::fs::read(companion) else {
            continue;
        };
        let Ok(sound_bank) = xact::SoundBank::parse(&bytes) else {
            continue;
        };
        for (track, name) in sound_bank.wave_cues(&bank.name, bank.tracks.len()) {
            names[track].push(name.to_owned());
        }
    }
    for (i, aliases) in names.iter_mut().enumerate() {
        aliases.push(format!("track_{i:03}"));
    }
    names
}

pub(super) fn export_xact(
    path: &Path,
    object: Option<&str>,
    output: &Path,
    all: bool,
) -> anyhow::Result<()> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let bank = xact::WaveBank::parse(&bytes)
        .with_context(|| format!("failed to parse XACT wave bank {}", path.display()))?;
    let mut guard = unrealizer_core::files::OutputGuard::new([path]);
    let names = guarded_track_names(path, &bank, &mut guard);
    let write_track = |i: usize, dest: &Path| -> anyhow::Result<()> {
        let wav = bank.tracks[i]
            .to_wav()
            .with_context(|| format!("failed to decode XACT track {} ({})", names[i][0], i))?;
        write_atomic(dest, &wav).with_context(|| format!("failed to write {}", dest.display()))
    };
    if !all {
        let i = match object {
            Some(name) => names
                .iter()
                .position(|aliases| aliases.iter().any(|alias| alias.eq_ignore_ascii_case(name)))
                .with_context(|| {
                    format!("XACT cue or track `{name}` not found in {}", bank.name)
                })?,
            None => 0,
        };
        let dest = resolve_single_dest(output, "wav");
        guard.export(&dest)?;
        if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        write_track(i, &dest)?;
        println!("XACT {} -> {}", names[i][0], dest.display());
        return Ok(());
    }

    std::fs::create_dir_all(output)
        .with_context(|| format!("failed to create {}", output.display()))?;
    let mut used = HashSet::new();
    let mut paths = Vec::new();
    for aliases in &names {
        let base = safe_sound_stem(&aliases[0]);
        let mut stem = base.clone();
        let mut suffix = 1;
        while !used.insert(stem.to_ascii_lowercase()) {
            stem = format!("{base}_{suffix}");
            suffix += 1;
        }
        let dest = output.join(format!("{stem}.wav"));
        guard.clone().export(&dest)?;
        paths.push(dest);
    }
    for (i, dest) in paths.iter().enumerate() {
        write_track(i, dest)?;
    }
    println!(
        "Exported {} XACT track(s) to {}",
        bank.tracks.len(),
        output.display()
    );
    Ok(())
}

fn resolve_single_dest(output: &Path, ext: &str) -> PathBuf {
    if output.extension().is_none_or(|e| e.is_empty()) {
        let mut os = output.as_os_str().to_os_string();
        if !os.to_string_lossy().ends_with('.') {
            os.push(".");
        }
        os.push(ext);
        PathBuf::from(os)
    } else {
        output.to_path_buf()
    }
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn sniff_header(path: &Path, len: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; len];
    let n = f.read(&mut buf).ok()?;
    buf.truncate(n);
    Some(buf)
}

fn write_sound(s: &IrSound, dest: &Path, to_wav: bool) -> anyhow::Result<()> {
    let bytes = if s.format == AudioFormat::Wav {
        // Normalize non-PCM WAVs (AICA ADPCM, UE5 planar/interleaved MS-ADPCM, IMA-ADPCM)
        // to 16-bit PCM even without --wav, and reject Oodle Wave (0xFFFF) via to_wav.
        let needs_decode = to_wav
            || s.adpcm_planar.is_some()
            || audio::is_aica_wav(&s.data)
            || audio::parse_wav(&s.data).is_ok_and(|i| i.format_tag != 1);
        if needs_decode {
            audio::to_wav(s)?
        } else {
            s.data.clone()
        }
    } else if !to_wav {
        s.data.clone()
    } else if s.format.is_tracker() {
        render_tracker(s)?
    } else if matches!(s.format, AudioFormat::Msf | AudioFormat::Xma) {
        transcode_console_to_wav(s)?
    } else {
        audio::to_wav(s)?
    };
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    write_atomic(dest, &bytes).with_context(|| format!("failed to write {}", dest.display()))?;
    let detail = match audio::parse_wav(&bytes) {
        Ok(i) => format!(
            "{} ch, {} Hz, {:.2}s",
            i.channels,
            i.sample_rate,
            i.duration_secs()
        ),
        Err(_) => format!("{} bytes", bytes.len()),
    };
    println!("{} {} -> {} ({detail})", s.class, s.name, dest.display());
    Ok(())
}

fn safe_sound_stem(name: &str) -> String {
    unrealizer_core::export::gltf::sanitize_file_stem(name, "sound")
}

struct TempWorkDir(PathBuf);

impl TempWorkDir {
    fn new(prefix: &str) -> anyhow::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        for _ in 0..16 {
            let dir = std::env::temp_dir().join(format!(
                "{prefix}-{}-{ts}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
        anyhow::bail!("could not create unique temporary directory for {prefix}")
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempWorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn transcode_console_to_wav(s: &IrSound) -> anyhow::Result<Vec<u8>> {
    let dir = TempWorkDir::new("unrealizer-console-audio")?;
    let (in_name, in_fmt, in_bytes) = match s.format {
        AudioFormat::Msf => ("input.msf", "msf", s.data.clone()),
        AudioFormat::Xma => ("input.wav", "wav", audio::wrap_ue3_xma2_to_riff(&s.data)?),
        other => anyhow::bail!("unsupported console audio format {}", other.extension()),
    };
    let in_path = dir.path().join(in_name);
    let wav_path = dir.path().join("output.wav");
    std::fs::write(&in_path, &in_bytes)?;
    let status = Command::new("ffmpeg")
        .stdin(std::process::Stdio::null())
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-y",
            "-protocol_whitelist",
            "file",
            "-f",
            in_fmt,
            "-i",
        ])
        .arg(&in_path)
        .args(["-acodec", "pcm_s16le"])
        .arg(&wav_path)
        .status()
        .with_context(|| {
            format!(
                "{}: decoding {} audio to WAV requires ffmpeg on PATH",
                s.name,
                s.format.extension()
            )
        })?;
    if !status.success() {
        anyhow::bail!(
            "{}: ffmpeg failed to decode {} audio to WAV (export without --wav to keep raw .{})",
            s.name,
            s.format.extension(),
            s.format.extension()
        );
    }
    std::fs::read(&wav_path).map_err(anyhow::Error::from)
}

/// Render a tracker module to WAV with `openmpt123` or `ffmpeg` (libopenmpt
/// build), whichever is installed. Neither ships with Unrealizer.
fn render_tracker(s: &IrSound) -> anyhow::Result<Vec<u8>> {
    let dir = TempWorkDir::new("unrealizer-music")?;
    let module = dir.path().join(format!("input.{}", s.format.extension()));
    std::fs::write(&module, &s.data)?;
    let wav: PathBuf = dir.path().join("output.wav");
    let rendered = (Command::new("openmpt123")
        .stdin(std::process::Stdio::null())
        .args(["--batch", "--quiet", "--force", "--render", "--"])
        .arg(&module)
        .status()
        .is_ok_and(|st| st.success())
        && std::fs::rename(
            dir.path()
                .join(format!("input.{}.wav", s.format.extension())),
            &wav,
        )
        .is_ok())
        || Command::new("ffmpeg")
            .stdin(std::process::Stdio::null())
            .args([
                "-nostdin",
                "-loglevel",
                "error",
                "-y",
                "-protocol_whitelist",
                "file",
                "-i",
            ])
            .arg(&module)
            .arg(&wav)
            .status()
            .is_ok_and(|st| st.success());
    if rendered {
        std::fs::read(&wav).map_err(anyhow::Error::from)
    } else {
        Err(anyhow::anyhow!(
            "{}: rendering {} music to WAV needs openmpt123 or ffmpeg on PATH; export without --wav to keep the module",
            s.name,
            s.format.extension()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::binary::BinaryWriter;
    use unrealizer_core::codecs::audio::write_pcm_wav;
    use unrealizer_core::package::fixtures::{write_ue4_5_summary, Ue45Summary};
    use unrealizer_core::package::primitives::write_fstring_fixed;

    fn build_ue5_soundwave_uasset(obj_name: &str, fmt_name: &str, payload: &[u8]) -> Vec<u8> {
        let names = [
            "None",
            "/Script/Engine",
            "Class",
            "SoundWave",
            obj_name,
            fmt_name,
            "SampleRate",
            "IntProperty",
            "NumChannels",
        ];
        let mut s = Ue45Summary {
            legacy_file_version: -8,
            file_version_ue4: 522,
            file_version_ue5: 1018,
            name_count: names.len() as i32,
            export_count: 1,
            import_count: 1,
            ..Default::default()
        };

        let mut w = BinaryWriter::new();
        write_ue4_5_summary(&mut w, &s);
        s.name_offset = w.position() as i32;
        for name in names {
            write_fstring_fixed(&mut w, name);
            w.write_u16(0);
            w.write_u16(0);
        }

        s.import_offset = w.position() as i32;
        w.write_i32(1); // class package -> /Script/Engine
        w.write_i32(0);
        w.write_i32(2); // class name -> Class
        w.write_i32(0);
        w.write_i32(0); // outer
        w.write_i32(3); // object name -> SoundWave
        w.write_i32(0);
        w.write_i32(0); // PackageName (editor)
        w.write_i32(0);
        w.write_i32(0); // bImportOptional

        s.export_offset = w.position() as i32;
        w.write_i32(-1); // class -> import 0 (SoundWave)
        w.write_i32(0); // super
        w.write_i32(0); // template
        w.write_i32(0); // outer
        w.write_i32(4); // object name -> obj_name
        w.write_i32(0);
        w.write_u32(0); // object flags
        let serial_size_pos = w.position();
        w.write_i64(0);
        let serial_offset_pos = w.position();
        w.write_i64(0);
        w.write_bytes(&[0; 12]);
        w.write_i32(0); // bIsInheritedInstance
        w.write_u32(0); // PackageFlags
        w.write_i32(0); // bNotAlwaysLoadedForEditorGame
        w.write_i32(1); // bIsAsset
        w.write_i32(0); // bGeneratePublicHash
        w.write_bytes(&[0; 20]); // export deps
        w.write_i64(0); // ScriptSerializationStartOffset
        w.write_i64(0); // ScriptSerializationEndOffset
        s.depends_offset = w.position() as i32;
        s.total_header_size = s.depends_offset;

        let serial_offset = w.position();
        // EClassSerializationControlExtension
        w.write_u8(0);
        // SampleRate + NumChannels (UE5.4 CompleteTypeName) so headerless ADPCM works
        for (prop_idx, val) in [(6i32, 22_050i32), (8i32, 1i32)] {
            w.write_i32(prop_idx);
            w.write_i32(0);
            w.write_i32(7); // IntProperty
            w.write_i32(0);
            w.write_i32(0); // 0 inner types
            w.write_i32(4);
            w.write_u8(0);
            w.write_i32(val);
        }
        // None terminator
        w.write_i32(0);
        w.write_i32(0);
        // ObjectGuid absent
        w.write_i32(0);
        // wave_flags = CookedFlag (1) | HasOwnerLB (2) | ForceInline (4 << 2)
        w.write_u32(1 | 2 | (4 << 2));
        // UE5.4 CuePoints = 0
        w.write_i32(0);
        // FFormatContainer count = 1
        w.write_i32(1);
        w.write_i32(5); // fmt_name
        w.write_i32(0);
        // Inline FByteBulkData
        w.write_u32(0);
        w.write_i32(payload.len() as i32);
        w.write_i32(payload.len() as i32);
        w.write_i64(0);
        w.write_bytes(payload);
        // CompressedDataGuid
        w.write_bytes(&[0u8; 16]);
        let serial_size = w.position() - serial_offset;

        let mut summary = BinaryWriter::new();
        write_ue4_5_summary(&mut summary, &s);
        w.patch_bytes(0, &summary.into_bytes());
        w.patch_bytes(serial_size_pos, &(serial_size as i64).to_le_bytes());
        w.patch_bytes(serial_offset_pos, &(serial_offset as i64).to_le_bytes());
        w.into_bytes()
    }

    #[test]
    fn single_sound_preserves_source_package() {
        let tmp = TempWorkDir::new("unrealizer-sound-input").unwrap();
        let source = tmp.path().join("Tone.uasset");
        let wav = write_pcm_wav(1, 22_050, 16, &[0, 0, 1, 0]);
        let bytes = build_ue5_soundwave_uasset("Tone", "WAV", &wav);
        std::fs::write(&source, &bytes).unwrap();
        let err = run(&source, None, &source, false, false).unwrap_err();
        assert!(err.to_string().contains("refusing to overwrite"));
        assert_eq!(std::fs::read(source).unwrap(), bytes);
    }

    #[test]
    fn all_sounds_fails_for_empty_list() {
        let tmp = TempWorkDir::new("unrealizer-no-sounds").unwrap();
        let source = tmp.path().join("T.uasset");
        let bytes =
            unrealizer_core::package::fixtures::minimal_ue4_5_package(-7, 522, 0, "Texture2D", "T");
        std::fs::write(&source, bytes).unwrap();
        let err = run(&source, None, tmp.path(), true, false).unwrap_err();
        assert!(err.to_string().contains("no sound could be exported"));
    }

    #[test]
    fn extensionless_output_uses_actual_container_extension_never_hardcoded_ogg() {
        let tmp = TempWorkDir::new("unrealizer-export-sound-ext").unwrap();
        let mut ueopus = Vec::new();
        ueopus.extend_from_slice(b"UEOPUS\0\0");
        ueopus.push(0);
        ueopus.push(1);
        ueopus.extend_from_slice(&48_000u32.to_le_bytes());
        ueopus.extend_from_slice(&48_000u32.to_le_bytes());
        ueopus.extend_from_slice(&960u64.to_le_bytes());
        ueopus.extend_from_slice(&1u32.to_le_bytes());
        ueopus.extend_from_slice(&0i32.to_le_bytes());
        ueopus.extend_from_slice(&0i32.to_le_bytes());
        ueopus.extend_from_slice(&0i32.to_le_bytes());
        ueopus.extend_from_slice(&3u16.to_le_bytes());
        ueopus.extend_from_slice(&[0xF8, 0xFF, 0xFE]);

        let cases: &[(&str, &str, Vec<u8>, &str)] = &[
            (
                "SndBinka",
                "BINKA",
                b"ABEU\x01\x01\x00\x00payload".to_vec(),
                "binka",
            ),
            (
                "SndRada",
                "RADA",
                b"ADAR\x00\x02\x00\x00payload".to_vec(),
                "rada",
            ),
            ("SndOpus", "OPUS", ueopus, "opus"),
            ("SndAdpcm", "ADPCM", vec![0u8; 512], "adpcm"),
            (
                "SndWav",
                "WAV",
                write_pcm_wav(1, 22_050, 16, &[0, 0, 1, 0]),
                "wav",
            ),
            ("SndOgg", "OGG", b"OggS\x00\x02dummy".to_vec(), "ogg"),
        ];

        for (name, fmt, payload, expected_ext) in cases {
            let pkg_path = tmp.path().join(format!("{name}.uasset"));
            std::fs::write(&pkg_path, build_ue5_soundwave_uasset(name, fmt, payload)).unwrap();
            let out_base = tmp.path().join("sounds").join(format!("{name}_1"));
            run(&pkg_path, None, &out_base, false, false).unwrap();

            let expected_path = out_base.with_extension(expected_ext);
            assert!(
                expected_path.is_file(),
                "expected {} to exist for {fmt}",
                expected_path.display()
            );
            if *expected_ext != "ogg" {
                assert!(
                    !out_base.with_extension("ogg").exists(),
                    "{fmt} must never be written with .ogg extension"
                );
            }
        }
    }

    fn build_planar_ue_ms_adpcm_riff(sample_rate: u32) -> Vec<u8> {
        let block_size = 512usize;
        let samples_per_block = (block_size - 7) * 2 + 2; // 1012
        let mut blk0 = vec![0u8; block_size];
        blk0[1..3].copy_from_slice(&230i16.to_le_bytes());
        blk0[3..5].copy_from_slice(&100i16.to_le_bytes());
        blk0[5..7].copy_from_slice(&50i16.to_le_bytes());
        let mut blk1 = vec![0u8; block_size];
        blk1[1..3].copy_from_slice(&230i16.to_le_bytes());
        blk1[3..5].copy_from_slice(&(-100i16).to_le_bytes());
        blk1[5..7].copy_from_slice(&(-50i16).to_le_bytes());
        let mut data_chunk = Vec::with_capacity(block_size * 2);
        data_chunk.extend_from_slice(&blk0);
        data_chunk.extend_from_slice(&blk1);

        let mut fmt = Vec::with_capacity(54);
        fmt.extend_from_slice(&0x0002u16.to_le_bytes());
        fmt.extend_from_slice(&2u16.to_le_bytes());
        fmt.extend_from_slice(&sample_rate.to_le_bytes());
        fmt.extend_from_slice(&sample_rate.to_le_bytes());
        fmt.extend_from_slice(&(block_size as u16).to_le_bytes());
        fmt.extend_from_slice(&4u16.to_le_bytes());
        fmt.extend_from_slice(&36u16.to_le_bytes());
        fmt.extend_from_slice(&(samples_per_block as u16).to_le_bytes());
        fmt.extend_from_slice(&7u16.to_le_bytes());
        for c in [
            256i16, 0, 512, -256, 0, 0, 192, 64, 240, 0, 460, -208, 392, -232,
        ] {
            fmt.extend_from_slice(&c.to_le_bytes());
        }
        fmt.extend_from_slice(&(samples_per_block as u32).to_le_bytes());

        let riff_len = 4 + 8 + fmt.len() + 8 + data_chunk.len();
        let mut out = Vec::with_capacity(8 + riff_len);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(riff_len as u32).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        out.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        out.extend_from_slice(&fmt);
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_chunk.len() as u32).to_le_bytes());
        out.extend_from_slice(&data_chunk);
        out
    }

    #[test]
    fn non_pcm_wav_and_planar_adpcm_decode_without_wav_flag_and_reject_oodle() {
        let tmp = TempWorkDir::new("unrealizer-export-sound-adpcm").unwrap();

        // 1. UE5 planar MS-ADPCM RIFF WAV inside a SoundWave exported with wav=false -> decoded PCM WAV.
        let planar_riff = build_planar_ue_ms_adpcm_riff(22_050);
        let pkg_path = tmp.path().join("PlanarAdpcm.uasset");
        std::fs::write(
            &pkg_path,
            build_ue5_soundwave_uasset("PlanarAdpcm", "ADPCM", &planar_riff),
        )
        .unwrap();
        let out_default = tmp.path().join("out_default");
        run(&pkg_path, None, &out_default, false, false).unwrap();
        let bytes_default = std::fs::read(out_default.with_extension("wav")).unwrap();
        let info_default = audio::parse_wav(&bytes_default).unwrap();
        assert_eq!(
            (
                info_default.format_tag,
                info_default.channels,
                info_default.sample_rate
            ),
            (1, 2, 22_050)
        );

        let out_wav = tmp.path().join("out_flag.wav");
        run(&pkg_path, None, &out_wav, false, true).unwrap();
        let bytes_wav = std::fs::read(&out_wav).unwrap();
        assert_eq!(bytes_default, bytes_wav);

        // 2. Standard MS IMA ADPCM (0x0011) WAV decodes to PCM even with wav=false.
        let mut ima = Vec::new();
        let mut fmt_ima = Vec::new();
        fmt_ima.extend_from_slice(&0x0011u16.to_le_bytes());
        fmt_ima.extend_from_slice(&1u16.to_le_bytes());
        fmt_ima.extend_from_slice(&16_000u32.to_le_bytes());
        fmt_ima.extend_from_slice(&8_000u32.to_le_bytes());
        fmt_ima.extend_from_slice(&8u16.to_le_bytes());
        fmt_ima.extend_from_slice(&4u16.to_le_bytes());
        let blk_ima = [0x00u8, 0x01, 0x10, 0x00, 0x12, 0x34, 0x56, 0x78];
        let riff_len = 4 + 8 + fmt_ima.len() + 8 + blk_ima.len();
        ima.extend_from_slice(b"RIFF");
        ima.extend_from_slice(&(riff_len as u32).to_le_bytes());
        ima.extend_from_slice(b"WAVEfmt ");
        ima.extend_from_slice(&(fmt_ima.len() as u32).to_le_bytes());
        ima.extend_from_slice(&fmt_ima);
        ima.extend_from_slice(b"data");
        ima.extend_from_slice(&(blk_ima.len() as u32).to_le_bytes());
        ima.extend_from_slice(&blk_ima);
        let ima_pkg = tmp.path().join("Ima.uasset");
        std::fs::write(&ima_pkg, build_ue5_soundwave_uasset("ImaSnd", "WAV", &ima)).unwrap();
        let out_ima = tmp.path().join("ima_default");
        run(&ima_pkg, None, &out_ima, false, false).unwrap();
        let ima_written = std::fs::read(out_ima.with_extension("wav")).unwrap();
        assert_eq!(audio::parse_wav(&ima_written).unwrap().format_tag, 1);

        // 3. Oodle Wave (0xFFFF) WAV must NOT silently pass through with wav=false.
        let mut oodle = write_pcm_wav(1, 44_100, 16, &[0, 0, 1, 0]);
        oodle[20..22].copy_from_slice(&0xFFFFu16.to_le_bytes());
        let oodle_sound = IrSound::new("OodleSnd", "SoundWave", oodle);
        let oodle_dest = tmp.path().join("oodle.wav");
        assert!(write_sound(&oodle_sound, &oodle_dest, false).is_err());
        assert!(!oodle_dest.exists());
    }
}
