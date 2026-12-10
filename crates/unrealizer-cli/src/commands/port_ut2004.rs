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
    load_port_source, load_uc1_source, load_uc2_source, load_unreal2_source, load_ut3_source,
    load_ut99_source, port_bundle_to_ut2004, verify_package_against_install, CheckStatus,
    PortCalibrationSummary, PortOptions, PortVerifyReport,
};

/// Fill one material slot from `SLOT=TextureName`, searching the source package
/// first and then each `--skins` package.
fn apply_slot_texture(
    slots: &mut Vec<Option<unrealizer_core::ir::texture::IrTexture>>,
    spec: &str,
    source: &Path,
    skins: &[PathBuf],
) -> anyhow::Result<()> {
    let (slot, tex_name) = spec
        .split_once('=')
        .with_context(|| format!("--texture `{spec}`: expected SLOT=TextureName"))?;
    let slot: usize = slot
        .trim()
        .parse()
        .with_context(|| format!("--texture `{spec}`: slot must be a number"))?;
    let tex_name = tex_name.trim();
    for pkg_path in std::iter::once(source).chain(skins.iter().map(PathBuf::as_path)) {
        let Ok(raw) = std::fs::read(pkg_path) else {
            continue;
        };
        let Ok(data) = unrealizer_core::package::Package::decompress_if_compressed(raw) else {
            continue;
        };
        let Ok(pkg) = unrealizer_core::package::Package::parse(&data) else {
            continue;
        };
        if let Ok(tex) = pkg.texture_by_name(tex_name, &data) {
            if slots.len() <= slot {
                slots.resize(slot + 1, None);
            }
            slots[slot] = Some(tex);
            return Ok(());
        }
    }
    anyhow::bail!(
        "--texture `{spec}`: texture `{tex_name}` not found in the source or --skins packages"
    )
}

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
    anim_pkgs: &[PathBuf],
    textures: &[String],
    ut2004: Option<&Path>,
    output: &Path,
    compile: bool,
    strict: bool,
    json: bool,
) -> anyhow::Result<()> {
    let ut2004_install = resolve_ut2004_install_optional(ut2004)?;
    let ut2004_root = ut2004_install.as_ref().map(|i| i.root.clone());

    let mut extra_paths: Vec<PathBuf> = Vec::with_capacity(skins.len() + anim_pkgs.len());
    extra_paths.extend_from_slice(skins);
    extra_paths.extend_from_slice(anim_pkgs);

    let mut bundle = match from.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("ut99") | Some("ue1") => {
            load_ut99_source(source, asset, &extra_paths, ut2004_root.as_deref())?
        }
        Some("uc1") => load_uc1_source(source, package_in_umod, asset, &extra_paths)?,
        Some("uc2") => load_uc2_source(source, asset, head, no_auto_head, &extra_paths)?,
        Some("unreal2") | Some("u2") => load_unreal2_source(source, asset, &extra_paths)?,
        Some("ut3") => load_ut3_source(source, asset, &extra_paths)?,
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

    for spec in textures {
        apply_slot_texture(&mut bundle.closure.textures, spec, source, skins)?;
    }

    let char_name = name
        .map(String::from)
        .unwrap_or_else(|| bundle.closure.character.name.clone());

    let mut opts = PortOptions::new(char_name);
    opts.ut2004_root = ut2004_root.clone();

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
    for (rel, bytes) in &result.files {
        let dest = stage_root.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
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
                Ok(rep) => (Some(rep), None),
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
