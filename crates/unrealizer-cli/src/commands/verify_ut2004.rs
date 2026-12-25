// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `verify-ut2004`: run Unrealizer's built-in mathematical UT2004 character
//! port verifier against an installed UT2004 baseline.

use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use unrealizer_core::games::{default_steam_roots, detect_installs, Game};
use unrealizer_core::ut2004_port::{
    audit_upl, parse_upl, verify_package_against_install, CheckItem, CheckStatus, PortVerifyReport,
};

#[allow(clippy::too_many_arguments)]
pub fn run(
    package: &Path,
    mesh: Option<&str>,
    anim: Option<&str>,
    ut2004: Option<&Path>,
    search: &[PathBuf],
    upl: Option<&Path>,
    strict: bool,
    json: bool,
) -> anyhow::Result<()> {
    let ut2004_root = resolve_ut2004_root(ut2004)?;
    let mut report = verify_package_against_install(package, mesh, anim, &ut2004_root, search)?;

    if let Some(upl_path) = upl {
        let text = std::fs::read_to_string(upl_path)?;
        let recs = parse_upl(&text);
        let stock_names = load_stock_upl_names(&ut2004_root);
        let audit = audit_upl(&recs, &stock_names);
        let status = upl_status(&audit);
        let summary = if recs.is_empty() {
            "no player records found in the supplied UPL".into()
        } else if audit.is_clean() {
            format!(
                "{} UPL record(s), clean for retail 3369",
                audit.record_count
            )
        } else {
            format!(
                "{} record(s): {} menu-lock, {} missing-field, {} dup, {} stock collision(s)",
                audit.record_count,
                audit.menu_lock_errors.len(),
                audit.missing_fields.len(),
                audit.duplicate_names.len(),
                audit.stock_collisions.len()
            )
        };
        report.checks.push(CheckItem {
            name: "upl".into(),
            status,
            summary,
            details: serde_json::to_value(&audit).unwrap_or_default(),
        });
        report =
            PortVerifyReport::from_checks(report.subject, report.stock_reference, report.checks);
    }

    if json {
        serde_json::to_writer_pretty(std::io::stdout(), &report)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!(
            "UT2004 port verify: {} (baseline: {}) -> {:?}",
            report.subject, report.stock_reference, report.overall
        );
        for item in &report.checks {
            let tag = match item.status {
                CheckStatus::Pass => "PASS",
                CheckStatus::Warn => "WARN",
                CheckStatus::Fail => "FAIL",
                CheckStatus::Skip => "SKIP",
            };
            println!("  [{tag}] {:<20} {}", item.name, item.summary);
        }
    }

    if strict && report.has_failures() {
        std::process::exit(1);
    }
    Ok(())
}

fn upl_status(audit: &unrealizer_core::ut2004_port::UplAudit) -> CheckStatus {
    if audit.record_count == 0
        || !audit.menu_lock_errors.is_empty()
        || !audit.missing_fields.is_empty()
    {
        CheckStatus::Fail
    } else if !audit.duplicate_names.is_empty() || !audit.stock_collisions.is_empty() {
        CheckStatus::Warn
    } else {
        CheckStatus::Pass
    }
}

#[test]
fn empty_explicit_upl_fails() {
    let audit = audit_upl(&parse_upl("[Public]\n"), &HashSet::new());
    assert_eq!(upl_status(&audit), CheckStatus::Fail);
}

fn resolve_ut2004_root(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(p) = explicit {
        if p.is_dir() {
            return Ok(p.to_path_buf());
        }
        anyhow::bail!("UT2004 folder does not exist: {}", p.display());
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let installs = detect_installs(&default_steam_roots(&home), &[]);
    installs
        .into_iter()
        .find(|i| i.game == Game::Ut2004)
        .map(|i| i.root)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no UT2004 install detected automatically; pass --ut2004 <UT2004 folder>"
            )
        })
}

fn load_stock_upl_names(ut2004_root: &Path) -> HashSet<String> {
    let mut names = HashSet::new();
    let sys = ut2004_root.join("System");
    for file in ["xplayersL1.upl", "xplayersL2.upl", "xaplayersl3.upl"] {
        let Ok(text) = std::fs::read_to_string(sys.join(file)) else {
            continue;
        };
        for rec in parse_upl(&text) {
            let n = rec.name();
            if !n.is_empty() {
                names.insert(n.to_ascii_lowercase());
            }
        }
    }
    names
}
