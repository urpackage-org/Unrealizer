use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context};
use unrealizer_core::assets::sound;
use unrealizer_core::codecs::audio;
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
    let (pkg, raw) = Package::open(package_path)
        .with_context(|| format!("failed to open {}", package_path.display()))?;
    let ubulk = std::fs::read(package_path.with_extension("ubulk")).ok();
    let ubulk = ubulk.as_deref();

    if all {
        std::fs::create_dir_all(output)
            .with_context(|| format!("failed to create {}", output.display()))?;
        let (mut ok, mut failed) = (0usize, 0usize);
        for index in sound::sound_exports(&pkg) {
            let name = &pkg.exports[index].object_name;
            let result = sound::read_sound_export(&pkg, index, &raw, ubulk)
                .map_err(anyhow::Error::from)
                .and_then(|s| {
                    let ext = if wav { "wav" } else { s.format.extension() };
                    let dest = output.join(format!("{}.{ext}", s.name));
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
        if ok == 0 && failed > 0 {
            bail!("no sound could be exported");
        }
        return Ok(());
    }

    let s = match object {
        Some(name) => sound::read_sound_by_name(&pkg, name, &raw, ubulk)?,
        None => sound::read_first_sound(&pkg, &raw).context("no sound or music export found")?,
    };
    let to_wav = wav || has_ext(output, "wav");
    write_sound(&s, output, to_wav)
}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn write_sound(s: &IrSound, dest: &Path, to_wav: bool) -> anyhow::Result<()> {
    let bytes = if !to_wav || s.format == AudioFormat::Wav {
        s.data.clone()
    } else if s.format.is_tracker() {
        render_tracker(s)?
    } else {
        audio::to_wav(s)?
    };
    std::fs::write(dest, &bytes).with_context(|| format!("failed to write {}", dest.display()))?;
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

/// Render a tracker module to WAV with `openmpt123` or `ffmpeg` (libopenmpt
/// build), whichever is installed. Neither ships with Unrealizer.
fn render_tracker(s: &IrSound) -> anyhow::Result<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("unrealizer-music-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let module = dir.join(format!("{}.{}", s.name, s.format.extension()));
    std::fs::write(&module, &s.data)?;
    let wav: PathBuf = dir.join(format!("{}.wav", s.name));
    let rendered = Command::new("openmpt123")
        .args(["--batch", "--quiet", "--force", "--render"])
        .arg(&module)
        .status()
        .is_ok_and(|st| st.success())
        && std::fs::rename(
            dir.join(format!(
                "{}.wav",
                module.file_name().unwrap().to_string_lossy()
            )),
            &wav,
        )
        .is_ok()
        || Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-i"])
            .arg(&module)
            .arg(&wav)
            .status()
            .is_ok_and(|st| st.success());
    let result = if rendered {
        std::fs::read(&wav).map_err(anyhow::Error::from)
    } else {
        Err(anyhow::anyhow!(
            "{}: rendering {} music to WAV needs openmpt123 or ffmpeg on PATH; export without --wav to keep the module",
            s.name,
            s.format.extension()
        ))
    };
    let _ = std::fs::remove_dir_all(&dir);
    result
}
