// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `transfer-weights`: copy skin weights from one .psk onto another mesh.

use std::path::Path;

use anyhow::{Context, Result};
use unrealizer_core::assets::psk::{read_psk, read_psk_with_material_names};
use unrealizer_core::convert::weight_transfer::{transfer_mesh_weights, TransferOptions};
use unrealizer_core::files::{write_atomic, OutputGuard};

fn read_mesh<T>(
    path: &Path,
    parse: impl FnOnce(&str, &[u8]) -> unrealizer_core::error::Result<T>,
) -> Result<T> {
    let bytes = std::fs::read(path).with_context(|| format!("can't read {}", path.display()))?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("mesh");
    parse(stem, &bytes).with_context(|| format!("can't read PSK mesh {}", path.display()))
}

pub fn run(source: &Path, target: &Path, output: &Path, opts: &TransferOptions) -> Result<()> {
    OutputGuard::new([source, target]).export(output)?;
    let source_mesh = read_mesh(source, read_psk)?;
    let (mut target_mesh, names) = read_mesh(target, read_psk_with_material_names)?;
    let report = transfer_mesh_weights(&source_mesh, &mut target_mesh, opts)?;
    let bytes =
        unrealizer_core::export::psk::export_psk_preserving_texture_indices(&target_mesh, &names)?;
    write_atomic(output, &bytes).with_context(|| format!("can't write {}", output.display()))?;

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_never_replaces_an_input() {
        let dir = std::env::temp_dir().join(format!("transfer-weights-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (source, target) = (dir.join("rig.psk"), dir.join("mesh.psk"));
        std::fs::write(&source, b"rig").unwrap();
        std::fs::write(&target, b"mesh").unwrap();
        for output in [&source, &target] {
            let err = run(&source, &target, output, &TransferOptions::default()).unwrap_err();
            assert!(err.to_string().contains("refusing"), "{err}");
        }
        assert_eq!(std::fs::read(&source).unwrap(), b"rig");
        assert_eq!(std::fs::read(&target).unwrap(), b"mesh");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
