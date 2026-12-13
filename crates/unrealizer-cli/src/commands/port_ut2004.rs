// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `port-ut2004`: one-command mathematically calibrated character porting into
//! UT2004 across UT99/UE1, UC1, UC2, Unreal II, and UT3, with optional built-in
//! `ucc make` compile + `FMeshMaterial.TextureIndex` binary patching + post-compile
//! binary verification.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;
use serde::Serialize;

use unrealizer_core::games::ut2004::compile_package;
use unrealizer_core::games::{default_steam_roots, detect_installs, Game, GameInstall};
use unrealizer_core::ut2004_port::{
    compare_compiled_to_ir, load_port_source, load_uc1_source, load_uc2_source,
    load_unreal2_source, load_ut3_source_with_head, load_ut99_source, port_bundle_to_ut2004,
    verify_package_against_install, CheckStatus, PortCalibrationSummary, PortOptions,
    PortVerifyReport,
};

#[derive(Serialize)]
struct CompileSummary {
    command: String,
    output: PathBuf,
    success: bool,
    patched_meshes: usize,
    post_compile_verification: Option<PortVerifyReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    post_compile_verification_error: Option<String>,
}

#[derive(Serialize)]
struct PortCliJson<'a> {
    #[serde(flatten)]
    summary: &'a PortCalibrationSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    compile: Option<&'a CompileSummary>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    source: &Path,
    from: Option<&str>,
    package_in_umod: Option<&str>,
    asset: Option<&str>,
    head: Option<&str>,
    no_auto_head: bool,
    name: Option<&str>,
    skins: &[PathBuf],
    team_skins: Option<&Path>,
    anim_pkgs: &[PathBuf],
    ut2004: Option<&Path>,
    output: &Path,
    compile: bool,
    strict: bool,
    keep_source_grip: bool,
    keep_source_clips: bool,
    voice: Option<&Path>,
    json: bool,
) -> anyhow::Result<()> {
    let ut2004_install = resolve_ut2004_install_optional(ut2004)?;
    let ut2004_root = ut2004_install.as_ref().map(|i| i.root.clone());

    let mut extra_paths: Vec<PathBuf> = Vec::with_capacity(skins.len() + anim_pkgs.len());
    extra_paths.extend_from_slice(skins);
    extra_paths.extend_from_slice(anim_pkgs);

    let bundle = match from.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("ut99") | Some("ue1") => {
            load_ut99_source(source, asset, &extra_paths, ut2004_root.as_deref())?
        }
        Some("uc1") => load_uc1_source(source, package_in_umod, asset, &extra_paths)?,
        Some("uc2") => load_uc2_source(source, asset, head, no_auto_head, &extra_paths)?,
        Some("unreal2") | Some("u2") => load_unreal2_source(source, asset, &extra_paths)?,
        Some("ut3") => load_ut3_source_with_head(source, asset, head, &extra_paths)?,
        None | Some("auto") => load_port_source(
            source,
            package_in_umod,
            asset,
            head,
            no_auto_head,
            &extra_paths,
            ut2004_root.as_deref(),
        )?,
        Some(other) => {
            anyhow::bail!(
                "unsupported --from `{other}` (supported: auto, ut99/ue1, uc1, uc2, unreal2/u2, ut3)"
            )
        }
    };

    let char_name = name
        .map(String::from)
        .unwrap_or_else(|| bundle.closure.character.name.clone());

    let mut opts = PortOptions::new(char_name);
    opts.ut2004_root = ut2004_root.clone();
    opts.align_weapon_hold = !keep_source_grip;
    opts.keep_source_clips = keep_source_clips;
    opts.team_search_paths = team_search_paths(source, skins);
    opts.team_search_paths
        .splice(0..0, team_skins.map(Path::to_path_buf));
    opts.voice = voice
        .map(unrealizer_core::ut2004_port::voice::VoiceSpec::load)
        .transpose()?;

    let result = port_bundle_to_ut2004(bundle, &opts)?;

    // Write staged UT2004 package sources (.psk, .psa, .tga, .uc, .upl, port_report.json).
    let stage_root = if compile {
        let Some(ref inst) = ut2004_install else {
            anyhow::bail!("--compile requires a UT2004 install (pass --ut2004 <dir>)");
        };
        &inst.root
    } else {
        output
    };
    std::fs::create_dir_all(stage_root)
        .with_context(|| format!("creating output dir {}", stage_root.display()))?;
    let stage_real = stage_root.canonicalize()?;
    for (rel, bytes) in &result.files {
        let dest = stage_root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
            // A folder linked elsewhere (a sandbox's `KarmaData` -> the real
            // install) would put the file outside the stage root.
            if !parent.canonicalize()?.starts_with(&stage_real) {
                anyhow::bail!(
                    "refusing to write {}: its folder links outside {}",
                    dest.display(),
                    stage_root.display()
                );
            }
        }
        std::fs::write(&dest, bytes).with_context(|| format!("writing {}", dest.display()))?;
    }

    // Optional built-in compile via `ucc make` + FMeshMaterial.TextureIndex binary
    // patch + post-compile binary verification.
    let compile_summary = if compile {
        let install = ut2004_install
            .as_ref()
            .expect("checked above when compile is true");
        if !install.root.join("System").is_dir() {
            anyhow::bail!(
                "--compile target does not look like a UT2004 install (missing System/ folder): {}",
                install.root.display()
            );
        }
        let outcome = compile_package(install, &result.summary.package_name)?;
        let (post_verify, post_verify_err) = if outcome.success && outcome.output.is_file() {
            let mesh_name = format!("{}Mesh", result.summary.package_name);
            match verify_package_against_install(
                &outcome.output,
                Some(&mesh_name),
                None,
                &install.root,
                &[],
            ) {
                Ok(mut rep) => {
                    match compare_compiled_to_ir(
                        &outcome.output,
                        Some(&mesh_name),
                        &install.root,
                        &result.character,
                    ) {
                        Ok(item) => rep.checks.push(item),
                        Err(e) => eprintln!("compiled read-back skipped: {e}"),
                    }
                    (Some(rep), None)
                }
                Err(e) => (None, Some(e.to_string())),
            }
        } else {
            (None, None)
        };
        Some(CompileSummary {
            command: outcome.command,
            output: outcome.output,
            success: outcome.success,
            patched_meshes: outcome.patched_meshes,
            post_compile_verification: post_verify,
            post_compile_verification_error: post_verify_err,
        })
    } else {
        None
    };

    if json {
        let payload = PortCliJson {
            summary: &result.summary,
            compile: compile_summary.as_ref(),
        };
        serde_json::to_writer_pretty(std::io::stdout(), &payload)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        let s = &result.summary;
        println!(
            "Ported {} ({:?}) -> {} ({} files written to {})",
            s.display_name,
            s.source_game,
            s.package_name,
            result.files.len(),
            stage_root.display()
        );
        println!(
            "  scale/floor  source {:.2} UU -> target {:.2} UU (scale {:.4}, floor {:.2} UU)",
            s.scale_floor.source_height,
            s.scale_floor.target_height,
            s.scale_floor.scale_factor,
            s.scale_floor.measured_floor_z
        );
        if let Some(q) = &s.quat_audit {
            println!(
                "  quaternions  {} sequences, {} sign flips fixed ({} non-unit normalized)",
                q.sequences_checked, q.flips_fixed, q.non_unit_fixed
            );
        }
        if s.grounded_clips_shifted > 0 {
            println!(
                "  grounding    {} grounded clip(s) anchored (max shift {:.2} UU)",
                s.grounded_clips_shifted, s.max_clip_floor_shift_uu
            );
        }
        for note in &s.notes {
            println!("  note         {note}");
        }
        if let Some(ver) = &s.verification {
            print_verify_block("verify", ver);
        }
        if let Some(ref c) = compile_summary {
            println!(
                "  compile      {} -> {} (patched {} mesh material table(s))",
                if c.success { "OK" } else { "FAILED" },
                c.output.display(),
                c.patched_meshes
            );
            if let Some(ref pv) = c.post_compile_verification {
                print_verify_block("binary verify", pv);
            } else if let Some(ref err) = c.post_compile_verification_error {
                println!("  binary verify FAILED to run: {err}");
            }
        }
    }

    if strict {
        if let Some(ref c) = compile_summary {
            if !c.success {
                std::process::exit(1);
            }
            match c.post_compile_verification.as_ref() {
                None => anyhow::bail!(
                    "--strict: post-compile binary verification did not complete: {}",
                    c.post_compile_verification_error
                        .as_deref()
                        .unwrap_or("compiled package missing")
                ),
                Some(pv) if pv.has_failures() => std::process::exit(1),
                Some(_) => {}
            }
        }
        match result.summary.verification.as_ref() {
            None => anyhow::bail!(
                "--strict requires a UT2004 install for mathematical verification (pass --ut2004 <dir>)"
            ),
            Some(v) if v.has_failures() => std::process::exit(1),
            Some(_) => {}
        }
    }
    Ok(())
}

/// Packages that may hold team skins: the source, the `--skins` packages, and
/// same-prefix sibling packages of the source (UT3 `CH_Krall_Cine.upk` keeps
/// its red/blue art in `CH_Krall_Male.upk`).
fn team_search_paths(source: &Path, skins: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = vec![source.to_path_buf()];
    out.extend(skins.iter().cloned());
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let parts: Vec<&str> = stem.split('_').collect();
    if parts.len() >= 2 {
        let prefix = format!("{}_{}", parts[0], parts[1]);
        let mut siblings: Vec<PathBuf> = source
            .parent()
            .and_then(|d| std::fs::read_dir(d).ok())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("upk"))
                    && p.file_stem().and_then(|s| s.to_str()).is_some_and(|s| {
                        let s = s.to_ascii_lowercase();
                        s.starts_with(&prefix) && !s.contains("_anim") && !s.ends_with("_sf")
                    })
                    && !out.contains(p)
            })
            .collect();
        siblings.sort();
        out.extend(siblings);
    }
    out
}

fn print_verify_block(label: &str, ver: &PortVerifyReport) {
    println!("  {label} ({}) -> {:?}", ver.stock_reference, ver.overall);
    for item in &ver.checks {
        let tag = match item.status {
            CheckStatus::Pass => "PASS",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
            CheckStatus::Skip => "SKIP",
        };
        println!("    [{tag}] {:<18} {}", item.name, item.summary);
    }
}

fn resolve_ut2004_install_optional(explicit: Option<&Path>) -> anyhow::Result<Option<GameInstall>> {
    if let Some(p) = explicit {
        if !p.is_dir() {
            anyhow::bail!("UT2004 folder does not exist: {}", p.display());
        }
        let installs = detect_installs(&[], &[p.to_path_buf()]);
        if let Some(inst) = installs.into_iter().find(|i| i.game == Game::Ut2004) {
            return Ok(Some(inst));
        }
        return Ok(Some(GameInstall {
            game: Game::Ut2004,
            root: p.to_path_buf(),
        }));
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let installs = detect_installs(&default_steam_roots(&home), &[]);
    Ok(installs.into_iter().find(|i| i.game == Game::Ut2004))
}
