// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use unrealizer_core::codecs::audio;
use unrealizer_core::convert::write::uax::{write_uax, UaxSound, UaxTarget};
use unrealizer_core::ir::AudioFormat;

/// Pack WAV/OGG files into a UT99 or UT2004 `.uax`. Each file becomes a
/// `Sound` named after its file stem; Ogg Vorbis is decoded to PCM first.
pub fn run(inputs: &[PathBuf], to: &str, group: Option<&str>, output: &Path) -> anyhow::Result<()> {
    let target = match to.to_ascii_lowercase().as_str() {
        "ut99" | "ue1" => UaxTarget::Ut99,
        "ut2004" | "ut2k4" | "ue2" => UaxTarget::Ut2004,
        other => bail!("unknown target '{other}' (expected ut99 or ut2004)"),
    };
    if inputs.is_empty() {
        bail!("no input sounds given");
    }
    let mut sounds = Vec::new();
    for path in inputs {
        if unrealizer_core::files::same_file(path, output) {
            bail!("refusing to overwrite input sound {}", path.display());
        }
        let bytes =
            std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
        let wav = match AudioFormat::detect(&bytes) {
            AudioFormat::Wav => bytes,
            AudioFormat::Ogg => audio::ogg_vorbis_to_wav(&bytes)?,
            _ => bail!(
                "{}: only WAV and Ogg Vorbis inputs are supported",
                path.display()
            ),
        };
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .context("input file has no name")?
            .to_string();
        sounds.push((name, wav));
    }
    let list: Vec<UaxSound> = sounds
        .iter()
        .map(|(name, wav)| UaxSound { name, wav })
        .collect();
    let bytes = write_uax(target, group, &list)?;
    unrealizer_core::files::write_atomic(output, &bytes)
        .with_context(|| format!("failed to write {}", output.display()))?;
    let package = output.file_stem().and_then(|s| s.to_str()).unwrap_or("?");
    let prefix = group.map_or(package.to_string(), |g| format!("{package}.{g}"));
    println!(
        "Wrote {} ({} sounds, {} bytes)",
        output.display(),
        list.len(),
        bytes.len()
    );
    for s in &list {
        println!("  {prefix}.{}", s.name);
    }
    Ok(())
}

#[test]
fn pack_sound_preserves_input_and_aliases() {
    let dir = super::batch::TempBatchDir::new().unwrap();
    let input = dir.path().join("Hit.wav");
    let alias = dir.path().join("Sounds.uax");
    let wav = audio::write_pcm_wav(1, 22050, 16, &[0, 0]);
    std::fs::write(&input, &wav).unwrap();
    std::fs::hard_link(&input, &alias).unwrap();
    for output in [&input, &alias] {
        assert!(run(std::slice::from_ref(&input), "ut99", None, output).is_err());
        assert_eq!(std::fs::read(&input).unwrap(), wav);
    }
}
