// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `port-ut2004`: one-command mathematically calibrated character porting into
//! UT2004 (Phase 2: UC1 and UC2 source adapters + shared math calibration +
//! built-in pre-compile proof scorecard).

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::Context;

use unrealizer_core::games::{default_steam_roots, detect_installs, Game};
use unrealizer_core::ut2004_port::{
    load_port_source, load_uc1_source, load_uc2_source, load_unreal2_source, load_ut3_source,
    port_bundle_to_ut2004, CheckStatus, PortOptions,
};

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
    ut2004: Option<&Path>,
    output: &Path,
    strict: bool,
    json: bool,
) -> anyhow::Result<()> {
    let bundle = match from.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("uc1") => load_uc1_source(source, package_in_umod, asset, skins)?,
        Some("uc2") => load_uc2_source(source, asset, head, no_auto_head, skins)?,
        Some("unreal2") | Some("u2") => load_unreal2_source(source, asset, skins)?,
        Some("ut3") => load_ut3_source(source, asset)?,
        None | Some("auto") => {
            load_port_source(source, package_in_umod, asset, head, no_auto_head, skins)?
        }
        Some(other) => {
            anyhow::bail!(
                "unsupported --from `{other}` (supported: auto, uc1, uc2, unreal2/u2, ut3)"
            )
        }
    };

    let char_name = name
        .map(String::from)
        .unwrap_or_else(|| bundle.closure.character.name.clone());
    let ut2004_root = resolve_ut2004_root_optional(ut2004)?;

    let mut opts = PortOptions::new(char_name);
    opts.ut2004_root = ut2004_root;

    let result = port_bundle_to_ut2004(bundle, &opts)?;

    // Write staged UT2004 package sources (.psk, .psa, .tga, .uc, .upl, port_report.json).
    std::fs::create_dir_all(output)
        .with_context(|| format!("creating output dir {}", output.display()))?;
    for (rel, bytes) in &result.files {
        let dest = output.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, bytes).with_context(|| format!("writing {}", dest.display()))?;
    }

    if json {
        serde_json::to_writer_pretty(std::io::stdout(), &result.summary)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        let s = &result.summary;
        println!(
            "Ported {} ({:?}) -> {} ({} files written to {})",
            s.display_name,
            s.source_game,
            s.package_name,
            result.files.len(),
            output.display()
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
            println!("  verify ({}) -> {:?}", ver.stock_reference, ver.overall);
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
    }

    if strict {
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

fn resolve_ut2004_root_optional(explicit: Option<&Path>) -> anyhow::Result<Option<PathBuf>> {
    if let Some(p) = explicit {
        if p.is_dir() {
            return Ok(Some(p.to_path_buf()));
        }
        anyhow::bail!("UT2004 folder does not exist: {}", p.display());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let installs = detect_installs(&default_steam_roots(&home), &[]);
    Ok(installs
        .into_iter()
        .find(|i| i.game == Game::Ut2004)
        .map(|i| i.root))
}
