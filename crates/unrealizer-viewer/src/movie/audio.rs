// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The movie's sound track: music, footsteps, weapon fire and sound cues,
//! mixed to 48 kHz stereo and muxed into the video with ffmpeg.
//!
//! Sounds placed in the scene pan with the live camera and get quieter with
//! distance. Package sounds (`.uax`) are read with Unrealizer's own sound
//! reader; every source is decoded once with ffmpeg and cached.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context};
use glam::Vec3;

use super::acting::Blocking;
use super::{Movie, SoundRef};

pub const RATE: u32 = 48_000;

/// One sound at one time, optionally at a place in the scene.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioEvent {
    pub t: f32,
    pub sound: SoundRef,
    pub at: Option<Vec3>,
    pub gain: f32,
}

/// The game's own footstep sounds, when an install can be found next to
/// the movie's map or actors (`<game>/Sounds/PlayerSounds.uax`).
pub fn default_footsteps(movie: &Movie) -> Vec<SoundRef> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(m) = &movie.map {
        dirs.extend(m.parent().and_then(Path::parent).map(Path::to_path_buf));
    }
    for a in &movie.actors {
        dirs.extend(
            a.source
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf),
        );
    }
    for d in dirs {
        for name in ["Sounds/PlayerSounds.uax", "sounds/PlayerSounds.uax"] {
            let p = d.join(name);
            if p.is_file() {
                return (1..=6)
                    .map(|i| SoundRef {
                        file: p.clone(),
                        object: Some(format!("BFootstepRock{i}")),
                        volume: Some(0.45),
                    })
                    .collect();
            }
        }
    }
    Vec::new()
}

/// Every sound the movie plays, in time order. `chest(actor)` is how high
/// above the feet a sound on that actor sits.
pub fn events(
    movie: &Movie,
    blocking: &Blocking,
    anim_len: &dyn Fn(usize, &str) -> Option<f32>,
) -> Vec<AudioEvent> {
    let mut out = Vec::new();
    let actor_pos = |i: usize, t: f32| blocking.position(i, t) + Vec3::Z * 50.0;
    for c in &movie.sounds {
        let at = c
            .actor
            .as_ref()
            .and_then(|id| movie.actors.iter().position(|a| &a.id == id))
            .map(|i| actor_pos(i, c.t));
        out.push(AudioEvent {
            t: c.t,
            sound: c.sound.clone(),
            at,
            gain: 1.0,
        });
    }
    for shot in Blocking::shots(movie) {
        if let Some(s) = &movie.actors[shot.actor].fire[shot.fire].sound {
            out.push(AudioEvent {
                t: shot.t,
                sound: s.clone(),
                at: Some(actor_pos(shot.actor, shot.t)),
                gain: 1.0,
            });
        }
    }
    let steps: Vec<SoundRef> = match &movie.footstep {
        Some(s) => vec![s.clone()],
        None => default_footsteps(movie),
    };
    if !steps.is_empty() {
        for (k, (t, i)) in blocking.footsteps(movie, anim_len).into_iter().enumerate() {
            out.push(AudioEvent {
                t,
                sound: steps[(k * 7 + i) % steps.len()].clone(),
                at: Some(blocking.position(i, t)),
                gain: 1.0,
            });
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

/// Decoded sounds, 48 kHz stereo `f32`, by source.
#[derive(Default)]
pub struct SoundBank {
    decoded: HashMap<(PathBuf, Option<String>), Vec<f32>>,
    pub warnings: Vec<String>,
}

impl SoundBank {
    /// Samples of `s` (stereo, interleaved), or `None` with a warning when
    /// it cannot be read.
    pub fn get(&mut self, s: &SoundRef) -> Option<&[f32]> {
        let key = (s.file.clone(), s.object.clone());
        if !self.decoded.contains_key(&key) {
            match decode(s) {
                Ok(pcm) => {
                    self.decoded.insert(key.clone(), pcm);
                }
                Err(e) => {
                    self.warnings.push(format!(
                        "sound {}{}: {e:#}",
                        s.file.display(),
                        s.object
                            .as_deref()
                            .map(|o| format!(" {o}"))
                            .unwrap_or_default()
                    ));
                    self.decoded.insert(key.clone(), Vec::new());
                }
            }
        }
        self.decoded
            .get(&key)
            .filter(|v| !v.is_empty())
            .map(|v| v.as_slice())
    }
}

fn is_package(path: &Path) -> bool {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "uax" | "u" | "umx" | "ukx" | "utx" | "usx" | "ut2" | "unr" | "upk" | "uasset"
    )
}

/// Bytes ffmpeg can read for `s`: the file itself, or the sound object
/// pulled out of a package.
fn source_bytes(s: &SoundRef) -> anyhow::Result<Vec<u8>> {
    if !is_package(&s.file) {
        return std::fs::read(&s.file).with_context(|| format!("reading {}", s.file.display()));
    }
    let (pkg, raw) = unrealizer_core::package::Package::open(&s.file)
        .with_context(|| format!("opening {}", s.file.display()))?;
    let sound = match &s.object {
        Some(name) => unrealizer_core::assets::sound::read_sound_by_name(&pkg, name, &raw, None)?,
        None => unrealizer_core::assets::sound::read_first_sound_with_bulk(&pkg, &raw, None)
            .map_err(|e| anyhow!("no sound in {}: {e}", s.file.display()))?,
    };
    if sound.format == unrealizer_core::ir::AudioFormat::Wav {
        Ok(unrealizer_core::codecs::audio::to_wav(&sound).unwrap_or(sound.data))
    } else {
        Ok(sound.data)
    }
}

fn decode(s: &SoundRef) -> anyhow::Result<Vec<f32>> {
    let bytes = source_bytes(s)?;
    let mut child = Command::new("ffmpeg")
        .args([
            "-v", "error", "-i", "pipe:0", "-f", "f32le", "-ac", "2", "-ar",
        ])
        .arg(RATE.to_string())
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting ffmpeg (is it installed?)")?;
    let mut stdin = child.stdin.take().unwrap();
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        let _ = stdin.write_all(&bytes);
    });
    let mut out = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut out)?;
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err)?;
    let _ = writer.join();
    let status = child.wait()?;
    if !status.success() || out.is_empty() {
        bail!("ffmpeg could not decode it: {}", err.trim());
    }
    Ok(out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect())
}

/// Where the camera is and which way is right on screen, at a time.
pub type Listener<'a> = dyn Fn(f32) -> (Vec3, Vec3) + 'a;

/// Mix the whole track: `duration` seconds of interleaved stereo.
pub fn mix(
    movie: &Movie,
    events: &[AudioEvent],
    listener: &Listener,
    duration: f32,
    bank: &mut SoundBank,
) -> Vec<f32> {
    let frames = (duration * RATE as f32).ceil() as usize;
    let mut out = vec![0.0f32; frames * 2];

    if let Some(music) = &movie.music {
        if let Some(pcm) = bank.get(&music.sound) {
            let vol = music.sound.volume.unwrap_or(0.8);
            let start = (music.start.max(0.0) * RATE as f32) as usize;
            let skip = (music.offset.max(0.0) * RATE as f32) as usize;
            let fade_in = (music.fade_in * RATE as f32) as usize;
            let fade_out = (music.fade_out * RATE as f32) as usize;
            for f in start..frames {
                let src = f - start + skip;
                if src * 2 + 1 >= pcm.len() {
                    break;
                }
                let mut g = vol;
                if fade_in > 0 {
                    g *= ((f - start) as f32 / fade_in as f32).min(1.0);
                }
                if fade_out > 0 && frames - f < fade_out {
                    g *= (frames - f) as f32 / fade_out as f32;
                }
                out[f * 2] += pcm[src * 2] * g;
                out[f * 2 + 1] += pcm[src * 2 + 1] * g;
            }
        }
    }

    for e in events {
        let Some(pcm) = bank.get(&e.sound) else {
            continue;
        };
        let mut gain = e.gain * e.sound.volume.unwrap_or(1.0);
        let (mut left, mut right) = (1.0f32, 1.0f32);
        if let Some(at) = e.at {
            let (eye, right_dir) = listener(e.t);
            let d = at - eye;
            let dist = d.length();
            gain *= (900.0 / (dist + 300.0)).clamp(0.12, 1.0);
            let pan = if dist > 1.0 {
                (d / dist).dot(right_dir).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            // Constant power, never fully one-sided.
            let a = (pan * 0.7 + 1.0) * std::f32::consts::FRAC_PI_4;
            left = a.cos() * std::f32::consts::SQRT_2;
            right = a.sin() * std::f32::consts::SQRT_2;
        }
        let start = (e.t.max(0.0) * RATE as f32) as usize;
        for (k, s) in pcm.as_chunks::<2>().0.iter().enumerate() {
            let f = start + k;
            if f >= frames {
                break;
            }
            out[f * 2] += s[0] * gain * left;
            out[f * 2 + 1] += s[1] * gain * right;
        }
    }

    // Soft limiter: leave quiet audio alone, round off peaks.
    for x in &mut out {
        let a = x.abs();
        if a > 0.8 {
            let over = a - 0.8;
            *x = x.signum() * (0.8 + 0.2 * (over / 0.2).tanh());
        }
    }
    out
}

/// Write interleaved stereo as a raw `f32` file for ffmpeg.
pub fn write_raw(path: &Path, pcm: &[f32]) -> anyhow::Result<()> {
    let mut bytes = Vec::with_capacity(pcm.len() * 4);
    for x in pcm {
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    std::fs::write(path, bytes).with_context(|| format!("writing {}", path.display()))
}

/// Audio codec for a video container (None: the format has no sound).
pub fn audio_codec(output: &Path) -> Option<&'static [&'static str]> {
    let ext = output
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "gif" => None,
        "webm" => Some(&["-c:a", "libopus", "-b:a", "192k"]),
        "mov" => Some(&["-c:a", "pcm_s24le"]),
        _ => Some(&["-c:a", "aac", "-b:a", "256k"]),
    }
}

/// Put `raw` (the mixed track) into `video`, writing `output`.
pub fn mux(video: &Path, raw: &Path, output: &Path) -> anyhow::Result<()> {
    let Some(codec) = audio_codec(output) else {
        std::fs::rename(video, output)?;
        return Ok(());
    };
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-i"])
        .arg(video)
        .args(["-f", "f32le", "-ar"])
        .arg(RATE.to_string())
        .args(["-ac", "2", "-i"])
        .arg(raw)
        .args(["-map", "0:v", "-map", "1:a", "-c:v", "copy"])
        .args(codec)
        .args(["-shortest", "-movflags", "+faststart"])
        .arg(output)
        .status()
        .context("starting ffmpeg")?;
    if !status.success() {
        bail!(
            "ffmpeg could not add the sound track to {}",
            output.display()
        );
    }
    Ok(())
}

/// Write the track as a WAV (for PNG frame folders).
pub fn write_wav(raw: &Path, wav: &Path) -> anyhow::Result<()> {
    let status = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "f32le", "-ar"])
        .arg(RATE.to_string())
        .args(["-ac", "2", "-i"])
        .arg(raw)
        .args(["-c:a", "pcm_s16le"])
        .arg(wav)
        .status()
        .context("starting ffmpeg")?;
    if !status.success() {
        bail!("ffmpeg could not write {}", wav.display());
    }
    Ok(())
}

/// True when the movie has anything to hear.
pub fn has_audio(movie: &Movie) -> bool {
    movie.music.is_some()
        || !movie.sounds.is_empty()
        || movie.actors.iter().any(|a| {
            a.fire.iter().any(|f| f.sound.is_some()) || (a.footsteps && !a.moves.is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::movie::{Actor, SoundCue};

    #[test]
    fn mixes_cues_at_their_time_and_pans_by_camera() {
        let mut bank = SoundBank::default();
        let click = SoundRef {
            file: "click.wav".into(),
            ..Default::default()
        };
        bank.decoded
            .insert((click.file.clone(), None), vec![0.5, 0.5, 0.5, 0.5]);
        let mut m = Movie::default();
        m.actors.push(Actor {
            id: "a".into(),
            ..Default::default()
        });
        m.sounds.push(SoundCue {
            t: 0.5,
            sound: click.clone(),
            actor: None,
        });
        let ev = vec![
            AudioEvent {
                t: 0.5,
                sound: click.clone(),
                at: None,
                gain: 1.0,
            },
            AudioEvent {
                t: 0.75,
                sound: click,
                at: Some(Vec3::new(300.0, 0.0, 0.0)),
                gain: 1.0,
            },
        ];
        // Camera at the origin with +X to its right: the second click pans right.
        let listener = |_t: f32| (Vec3::ZERO, Vec3::X);
        let pcm = mix(&m, &ev, &listener, 1.0, &mut bank);
        let f = (0.5 * RATE as f32) as usize;
        assert!((pcm[f * 2] - 0.5).abs() < 1e-6);
        assert_eq!(pcm[(f - 1) * 2], 0.0);
        let g = (0.75 * RATE as f32) as usize;
        assert!(
            pcm[g * 2 + 1] > pcm[g * 2] * 2.0,
            "{} {}",
            pcm[g * 2],
            pcm[g * 2 + 1]
        );
    }

    #[test]
    fn limiter_keeps_peaks_under_one() {
        let mut bank = SoundBank::default();
        let loud = SoundRef {
            file: "loud.wav".into(),
            ..Default::default()
        };
        bank.decoded
            .insert((loud.file.clone(), None), vec![0.9; 200]);
        let ev: Vec<AudioEvent> = (0..4)
            .map(|_| AudioEvent {
                t: 0.0,
                sound: loud.clone(),
                at: None,
                gain: 1.0,
            })
            .collect();
        let pcm = mix(
            &Movie::default(),
            &ev,
            &|_| (Vec3::ZERO, Vec3::X),
            0.01,
            &mut bank,
        );
        assert!(pcm.iter().all(|x| x.abs() <= 1.0));
        assert!(pcm[0] > 0.95);
    }
}
