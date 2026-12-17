// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `transfer-weights`: copy skin weights from one .psk onto another mesh.

use std::path::Path;

use anyhow::{Context, Result};
use unrealizer_core::convert::weight_transfer::{transfer_mesh_weights, TransferOptions};

pub fn run(source: &Path, target: &Path, output: &Path, opts: &TransferOptions) -> Result<()> {
    let read = |p: &Path| -> Result<_> {
        let bytes = std::fs::read(p).with_context(|| format!("can't read {}", p.display()))?;
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("mesh");
        let mesh = unrealizer_core::assets::psk::read_psk(stem, &bytes)
            .with_context(|| format!("{} is not a readable .psk", p.display()))?;
        let names = unrealizer_core::assets::psk::inspect_psk(&bytes)
            .map(|s| s.materials)
            .unwrap_or_default();
        Ok((mesh, names))
    };
    let (source_mesh, _) = read(source)?;
    let (mut target_mesh, names) = read(target)?;
    let report = transfer_mesh_weights(&source_mesh, &mut target_mesh, opts)?;
    let bytes = unrealizer_core::export::psk::export_psk(&target_mesh, &names)?;
    std::fs::write(output, bytes).with_context(|| format!("can't write {}", output.display()))?;

    let pct = |n: usize| 100.0 * n as f64 / report.vertices.max(1) as f64;
    println!(
        "Wrote {} ({} bones from {})",
        output.display(),
        source_mesh.skeleton.bones.len(),
        source.display()
    );
    println!(
        "  {} points: {} matched ({:.1}%), {} filled in ({:.1}%), {} kept nearest weights ({:.1}%)",
        report.vertices,
        report.matched,
        pct(report.matched),
        report.inpainted,
        pct(report.inpainted),
        report.unanchored,
        pct(report.unanchored)
    );
    if report.unanchored > 0 {
        println!("  Loose pieces with no close match kept the nearest weights. Check them in the viewer.");
    }
    if report.solver_residual > 1e-4 {
        println!(
            "  Warning: the fill-in solve stopped early (residual {:.1e}). Check the result.",
            report.solver_residual
        );
    }
    println!("  Still in testing: check the weights in the viewer or UnrealEd before you share the mesh.");
    Ok(())
}
