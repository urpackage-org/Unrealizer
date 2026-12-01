//! `mix`: build a character from parts of others (recipe JSON) and write it as
//! glTF, optionally installing it into a game or UE5 project. Weapon recipes
//! go to [`super::mix_weapon`].

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use unrealizer_core::export::encode_texture_png;
use unrealizer_core::export::gltf::{closure_texture_files, export_closure};
use unrealizer_core::games::{
    apply_install, identify, plan_character_install, sanitize_name, GameInstall,
};
use unrealizer_core::mixer::{load_source, mix, MixRecipe};

pub fn run(
    recipe_path: &Path,
    output: &Path,
    install: Option<&Path>,
    overwrite: bool,
    json: bool,
) -> anyhow::Result<()> {
    let text = std::fs::read_to_string(recipe_path)
        .with_context(|| format!("failed to read {}", recipe_path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .with_context(|| format!("invalid recipe {}", recipe_path.display()))?;
    if super::mix_weapon::is_weapon_recipe(&value) {
        return super::mix_weapon::run(recipe_path, value, output, install, json);
    }
    let mut recipe: MixRecipe = serde_json::from_value(value)
        .with_context(|| format!("invalid recipe {}", recipe_path.display()))?;

    // Relative package paths are relative to the recipe file.
    let recipe_dir = recipe_path.parent().unwrap_or(Path::new("."));
    for src in recipe.sources.values_mut() {
        if src.package.is_relative() {
            src.package = recipe_dir.join(&src.package);
        }
        for skin in &mut src.skins {
            if skin.is_relative() {
                *skin = recipe_dir.join(&*skin);
            }
        }
    }

    let mut closures = HashMap::new();
    for (id, src) in &recipe.sources {
        let closure = load_source(id, src).with_context(|| {
            format!(
                "failed to load source `{id}` from {}",
                src.package.display()
            )
        })?;
        closures.insert(id.clone(), closure);
    }
    let mixed = mix(&recipe, &closures).context("mix failed")?;

    let name = sanitize_name(&recipe.name);
    let bin_name = format!("{name}.bin");
    let doc = export_closure(&mixed, &bin_name, "textures").context("failed to build glTF")?;
    let mut payloads: HashMap<PathBuf, Vec<u8>> = HashMap::new();
    payloads.insert(PathBuf::from(format!("{name}.gltf")), doc.json.into_bytes());
    payloads.insert(PathBuf::from(&bin_name), doc.bin);
    for (file, tex) in closure_texture_files(&mixed) {
        let png = encode_texture_png(tex).context("failed to encode texture PNG")?;
        payloads.insert(Path::new("textures").join(file), png);
    }

    std::fs::create_dir_all(output)
        .with_context(|| format!("failed to create {}", output.display()))?;
    for (rel, bytes) in &payloads {
        let dest = output.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dest, bytes)
            .with_context(|| format!("failed to write {}", dest.display()))?;
    }
    let report_path = output.join("mix-report.json");
    serde_json::to_writer_pretty(
        std::fs::File::create(&report_path)?,
        &serde_json::json!({ "recipe": recipe, "report": mixed.report }),
    )?;

    let mut installed = Vec::new();
    let mut plan_json = serde_json::Value::Null;
    if let Some(root) = install {
        let Some(game) = identify(root) else {
            bail!(
                "{} is not a recognized game install or UE5 project",
                root.display()
            );
        };
        let plan = plan_character_install(
            &GameInstall {
                game,
                root: root.to_path_buf(),
            },
            &name,
        );
        plan_json = serde_json::to_value(&plan)?;
        let dir = plan
            .files
            .first()
            .and_then(|f| f.path.parent())
            .map(Path::to_path_buf)
            .unwrap_or_default();
        let prefixed = payloads
            .iter()
            .map(|(rel, b)| (dir.join(rel), b.clone()))
            .collect();
        installed = apply_install(&plan, &prefixed, overwrite)
            .with_context(|| format!("install into {} failed", root.display()))?;
    }

    if json {
        let out = serde_json::json!({
            "name": name,
            "output": output.display().to_string(),
            "vertices": doc.stats.vertex_count,
            "bones": doc.stats.bone_count,
            "animations": doc.stats.animation_count,
            "materials": mixed.materials.len(),
            "install_plan": plan_json,
            "installed": installed,
            "report": mixed.report,
        });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("unrealizer mix: {name}");
        println!("  output: {}", output.display());
        println!(
            "  {} vertices, {} bones, {} animation(s), {} material slot(s)",
            doc.stats.vertex_count,
            doc.stats.bone_count,
            doc.stats.animation_count,
            mixed.materials.len()
        );
        for d in &mixed.report.decisions {
            println!("  [{:?}] {}", d.severity, d.message);
        }
        for p in &mixed.report.preserved {
            println!("  [preserved] {p}");
        }
        for path in &installed {
            println!("  installed: {}", path.display());
        }
    }
    Ok(())
}
