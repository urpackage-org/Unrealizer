// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `ragdoll`: a UT2004 Karma ragdoll (`.ka`) for a `.psk` skeleton, fitted
//! from a source game's own ragdoll (UT2004 / UC2 `.ka`, UE3 PhysicsAsset,
//! Unreal II GemRagdoll).

use std::path::{Path, PathBuf};

use unrealizer_core::files::{write_atomic, OutputGuard};
use unrealizer_core::ut2004_port::ka;
use unrealizer_core::ut2004_port::port::fit_ragdoll;
use unrealizer_core::ut2004_port::voice::RagdollSource;

#[allow(clippy::too_many_arguments)]
pub fn run(
    source: &Path,
    asset: &str,
    psk: &Path,
    name: &str,
    mesh_scale: f64,
    skeleton: Option<&Path>,
    chains: &[String],
    output: &Path,
    json: bool,
) -> anyhow::Result<()> {
    OutputGuard::new([source, psk].into_iter().chain(skeleton)).export(output)?;
    let src = RagdollSource {
        ka: source.to_path_buf(),
        asset: asset.to_string(),
        chains: chains.to_vec(),
        skeleton: skeleton.map(PathBuf::from),
    };
    let fitted = fit_ragdoll(&src, &std::fs::read(psk)?, mesh_scale, name, None)?;
    // Add to (or replace in) an existing file: one `.ka` can hold a pack.
    let pack = ka::merge_pack(output, &fitted.asset)?;
    if let Some(dir) = output.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    write_atomic(output, pack.as_bytes())?;
    if json {
        println!(
            "{}",
            serde_json::json!({"output": output, "name": name, "parts": fitted.parts, "notes": fitted.notes})
        );
    } else {
        for n in &fitted.notes {
            println!("{n}");
        }
        println!("{name}: {} parts -> {}", fitted.parts, output.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ragdoll_protects_all_inputs_and_game_packages() {
        let root = std::env::temp_dir().join(format!("rag-guard-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let source = root.join("source.ka");
        let psk = root.join("bones.psk");
        let skeleton = root.join("bind.gem");
        let game = root.join("Hero.ukx");
        for path in [&source, &psk, &skeleton, &game] {
            std::fs::write(path, b"original").unwrap();
            let err = run(
                &source,
                "Src",
                &psk,
                "Hero",
                1.,
                Some(&skeleton),
                &[],
                path,
                false,
            )
            .unwrap_err();
            assert!(err.to_string().contains("refusing to overwrite"), "{err}");
            assert_eq!(std::fs::read(path).unwrap(), b"original");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ragdoll_atomically_appends_to_a_pack() {
        let root = std::env::temp_dir().join(format!("rag-pack-{}", std::process::id()));
        std::fs::create_dir_all(root.join("KarmaData")).unwrap();
        let source = root.join("source.ka");
        let psk = root.join("bones.psk");
        let out = root.join("KarmaData/Pack.ka");
        let copy = root.join("copy.ka");
        let old = r#"<ASSET id="Guest"/>"#;
        std::fs::write(&out, old).unwrap();
        std::fs::hard_link(&out, &copy).unwrap();
        std::fs::write(
            &source,
            r#"<ASSET id="Src"><MODEL id="hips"/><PART id="hips" model="hips"/></ASSET>"#,
        )
        .unwrap();
        let mut bytes = [0u8; 152];
        bytes[..8].copy_from_slice(b"REFSKELT");
        bytes[24] = 120;
        bytes[28] = 1;
        bytes[32..36].copy_from_slice(b"hips");
        bytes[120..124].copy_from_slice(&1f32.to_le_bytes());
        std::fs::write(&psk, bytes).unwrap();
        run(&source, "Src", &psk, "Hero", 1., None, &[], &out, false).unwrap();
        assert_eq!(std::fs::read_to_string(copy).unwrap(), old);
        let doc = ka::parse(&std::fs::read_to_string(out).unwrap());
        for id in ["Guest", "Hero"] {
            assert!(ka::find_asset(&doc, id).is_some());
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
