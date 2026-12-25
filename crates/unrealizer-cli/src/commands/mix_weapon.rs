// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! `mix` for weapon recipes (see docs/weapon-mixer.md), and `weapon-info`.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use unrealizer_core::archive::LoadedPackage;
use unrealizer_core::games::{
    apply_install, identify, plan_weapon_install, sanitize_name, ut2004, Game, GameInstall,
};
use unrealizer_core::ir::CharacterClosure;
use unrealizer_core::mixer::weapon::{
    analyze, load_projectile, load_weapon, mix_weapon, weapon_export_payloads,
    write_weapon_folder_checked, LoadedProjectile, LoadedWeapon, ProjectileProfile, ProjectileRef,
    WeaponRecipe, WeaponSourceRef, WeaponView,
};
use unrealizer_core::mixer::SourceRef;

/// Build a weapon recipe whose package paths are already resolved.
pub fn run(
    (recipe_path, original): (&Path, &WeaponRecipe),
    recipe: WeaponRecipe,
    output: &Path,
    install: Option<&Path>,
    overwrite: bool,
    compile: bool,
    json: bool,
) -> anyhow::Result<()> {
    let loader = MixLoader::new();
    let mut sources = HashMap::new();
    for (id, src) in &recipe.sources {
        let w = loader.weapon(id, src).with_context(|| {
            format!(
                "failed to load weapon `{id}` from {}",
                src.package.display()
            )
        })?;
        sources.insert(id.clone(), w);
    }
    let mut projectiles = HashMap::new();
    for (id, p) in &recipe.projectiles {
        let loaded = loader.projectile(id, p).with_context(|| {
            format!(
                "failed to load projectile `{id}` from {}",
                p.package.display()
            )
        })?;
        projectiles.insert(id.clone(), loaded);
    }
    let weapon = mix_weapon(&recipe, &sources, &projectiles).context("weapon mix failed")?;
    let files =
        write_weapon_folder_checked(output, original, &weapon, &projectiles, Some(recipe_path))
            .with_context(|| format!("failed to write {}", output.display()))?;

    let mut installed = Vec::new();
    let mut plan_json = serde_json::Value::Null;
    let mut build_steps: Vec<String> = Vec::new();
    let mut compile_json = serde_json::Value::Null;
    if let Some(root) = install {
        let Some(game) = identify(root) else {
            bail!(
                "{} is not a recognized game install or UE5 project",
                root.display()
            );
        };
        let name = sanitize_name(&weapon.name);
        let inst = GameInstall {
            game,
            root: root.to_path_buf(),
        };
        let plan = plan_weapon_install(&inst, &name);
        plan_json = serde_json::to_value(&plan)?;
        let install_payloads: HashMap<PathBuf, Vec<u8>> = match game {
            Game::Ut2004 => ut2004::weapon_files(&weapon, &name)
                .context("failed to build UT2004 weapon files")?,
            Game::Ue5Project => weapon_export_payloads(
                &root.join(&plan.content_dir),
                recipe_path,
                original,
                &weapon,
                &projectiles,
            )?
            .into_iter()
            .map(|(rel, b)| (plan.content_dir.join(rel), b))
            .collect(),
            _ => HashMap::new(),
        };
        installed = apply_install(&plan, &install_payloads, overwrite)
            .with_context(|| format!("install into {} failed", root.display()))?;
        build_steps = plan.build_steps.clone();
        if compile && game == Game::Ut2004 {
            let outcome = ut2004::compile_package(&inst, &name)
                .with_context(|| format!("ucc make failed in {}", root.display()))?;
            if !outcome.success {
                bail!("ucc make failed:\n{}", outcome.log);
            }
            compile_json = serde_json::json!({
                "output": outcome.output.display().to_string(),
                "patched_meshes": outcome.patched_meshes,
            });
            build_steps.clear();
        }
    }

    let mesh = &weapon.closure.character.mesh;
    if json {
        let out = serde_json::json!({
            "name": weapon.name,
            "kind": "weapon",
            "output": output.display().to_string(),
            "vertices": mesh.vertices.len(),
            "triangles": mesh.indices.len() / 3,
            "parts": weapon.parts,
            "sockets": weapon.sockets,
            "fire_modes": weapon.fire_modes,
            "files": files,
            "install_plan": plan_json,
            "installed": installed,
            "compiled": compile_json,
            "build_steps": build_steps,
            "report": weapon.closure.report,
        });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("unrealizer mix (weapon): {}", weapon.name);
        println!("  output: {}", output.display());
        println!(
            "  {} vertices, {} triangles, {} material slot(s), {} file(s)",
            mesh.vertices.len(),
            mesh.indices.len() / 3,
            mesh.materials.len(),
            files.len()
        );
        for (part, source) in &weapon.parts {
            println!("  {:<9} {source}", part.label());
        }
        for m in &weapon.fire_modes {
            let what = m
                .projectile_class
                .clone()
                .or_else(|| m.instant_hit.then(|| "instant hit".to_string()))
                .unwrap_or_else(|| "-".into());
            let props: Vec<String> = m
                .properties
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            println!("  fire {}: {what} {}", m.mode, props.join(" "));
        }
        for d in &weapon.closure.report.decisions {
            println!("  [{:?}] {}", d.severity, d.message);
        }
        for path in &installed {
            println!("  installed: {}", path.display());
        }
        if let Some(out) = compile_json.get("output").and_then(|o| o.as_str()) {
            println!("  compiled: {out}");
        }
        for (i, step) in build_steps.iter().enumerate() {
            println!("  next {}: {step}", i + 1);
        }
    }
    Ok(())
}

/// `weapon-info`: how the mixer splits one weapon, and its fire modes.
pub fn info(
    package: &Path,
    asset: Option<&str>,
    class: Option<&str>,
    view: WeaponView,
    json: bool,
) -> anyhow::Result<()> {
    let r = WeaponSourceRef {
        package: package.to_path_buf(),
        asset: asset.map(String::from),
        class: class.map(String::from),
        view,
        ..Default::default()
    };
    let is_gem = package
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gem"));
    let (closure, class_info) = if is_gem {
        (load_golem_weapon_closure(package, asset)?, None)
    } else if super::ue45::using_game()
        || package
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("uasset"))
    {
        (
            load_ue45_mesh(package, asset, super::ue45::load, false)?,
            None,
        )
    } else {
        if asset.is_none() && class.is_none() {
            anyhow::bail!(
                "weapon-info needs to know which weapon in {}: pass --asset <Mesh> or \
                 --class <WeaponClass>.\n  What to do: Run `unrealizer scan {}` to see the \
                 meshes and classes it holds.",
                package.display(),
                package.display()
            );
        }
        let w = load_weapon("weapon", &r)
            .with_context(|| format!("failed to load a weapon from {}", package.display()))?;
        (w.closure, w.class_info)
    };
    let a = analyze(&closure, &r);
    if json {
        let out = serde_json::json!({ "analysis": a, "class": class_info });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
        return Ok(());
    }
    println!("{}", a.name);
    println!(
        "  forward {}  up {}  length {:.2}  {}",
        a.frame.forward.label(),
        a.frame.up.label(),
        a.frame.length(),
        if a.vertex_animated {
            "vertex-animated"
        } else {
            "skinned"
        }
    );
    println!(
        "  muzzle {:?} ({})",
        a.muzzle.map(|v| (v * 100.0).round() / 100.0),
        a.muzzle_from
    );
    for (part, tris) in &a.part_triangles {
        println!("  {:<9} {tris} triangles", part.label());
    }
    if let Some(info) = &class_info {
        println!("  class {}", info.class);
        for m in &info.fire_modes {
            let fires = match (&m.projectile_class, &m.unreadable) {
                (Some(p), _) => p.clone(),
                (None, Some(class)) => format!("unknown (cannot read {class})"),
                (None, None) => "instant hit".into(),
            };
            println!("  fire {}: {fires}", m.mode);
        }
    }
    Ok(())
}

type Archive = fn(&Path) -> anyhow::Result<LoadedPackage>;
pub(super) struct MixLoader(Option<Archive>);

impl MixLoader {
    pub(super) fn new() -> Self {
        Self(super::ue45::using_game().then_some(super::ue45::load))
    }

    fn archive(&self, path: &Path) -> Option<Archive> {
        self.0.filter(|_| {
            path.extension()
                .is_none_or(|e| e.eq_ignore_ascii_case("uasset"))
                && !path.is_file()
        })
    }

    pub(super) fn character(&self, id: &str, src: &SourceRef) -> anyhow::Result<CharacterClosure> {
        let Some(load) = self.archive(&src.package) else {
            return Ok(unrealizer_core::mixer::load_source(id, src)?);
        };
        let mut closure = load_ue45_mesh(&src.package, src.asset.as_deref(), load, true)?;
        closure.character.mesh.ensure_smooth_normals();
        Ok(closure)
    }

    fn weapon(&self, id: &str, src: &WeaponSourceRef) -> anyhow::Result<LoadedWeapon> {
        let Some(load) = self.archive(&src.package).filter(|_| src.class.is_none()) else {
            return Ok(load_weapon(id, src)?);
        };
        let closure = load_ue45_mesh(&src.package, src.asset.as_deref(), load, false)?;
        Ok(LoadedWeapon {
            id: id.into(),
            closure,
            class_info: None,
        })
    }

    fn projectile(&self, id: &str, src: &ProjectileRef) -> anyhow::Result<LoadedProjectile> {
        let Some(load) = self
            .archive(&src.package)
            .filter(|_| src.class.is_none() && src.asset.is_some())
        else {
            return Ok(load_projectile(id, src)?);
        };
        let mesh = load_ue45_mesh(&src.package, src.asset.as_deref(), load, false)?;
        Ok(LoadedProjectile {
            id: id.into(),
            profile: ProjectileProfile {
                mesh: src.asset.clone(),
                ..Default::default()
            },
            mesh: Some(mesh),
            mesh_note: None,
        })
    }
}

fn load_ue45_mesh(
    package: &Path,
    asset: Option<&str>,
    load: Archive,
    skeletal_only: bool,
) -> anyhow::Result<CharacterClosure> {
    use unrealizer_core::ir::closure::CharacterSource;
    use unrealizer_core::ir::{IrBone, IrCharacter, IrInfluence, IrMeshMaterial};

    let lp = load(package)?;
    let mut mesh = if skeletal_only && asset.is_none() {
        super::ue45::read_skeletal_mesh(&lp)?
    } else {
        let (mesh, skeletal) = super::ue45::read_mesh_named(&lp, asset)?;
        anyhow::ensure!(
            !skeletal_only || skeletal,
            "{} is not a SkeletalMesh",
            mesh.name
        );
        mesh
    };
    let res = super::ue45::resolve_materials_for(
        &lp,
        &mesh,
        super::ue45::content_root_for(package).as_deref(),
        &[],
    );
    let mut ch = IrCharacter::new(mesh.name.clone());
    if mesh.skeleton.bones.is_empty() {
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        for v in &mut mesh.vertices {
            if v.influences.is_empty() {
                v.influences = vec![IrInfluence {
                    bone: 0,
                    weight: 1.0,
                }];
            }
        }
    }
    while mesh.materials.len() < res.diffuse_textures.len() {
        let i = mesh.materials.len() as i32;
        mesh.materials.push(IrMeshMaterial {
            skin_index: i,
            ..Default::default()
        });
    }
    ch.skeleton = mesh.skeleton.clone();
    ch.mesh = mesh;
    ch.sync_mesh_skeleton();

    let mut closure = CharacterClosure::new(
        CharacterSource::Ue45Package {
            path: package.display().to_string(),
            package_name: package
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Package")
                .to_string(),
            object_name: asset.map(String::from),
        },
        ch,
    );
    closure.textures = res.diffuse_textures;
    closure.normal_textures = res.normal_textures;
    closure.emissive_textures = res.emissive_textures;
    closure.materials = res.materials.into_iter().map(Some).collect();
    closure
        .textures
        .resize(closure.character.mesh.materials.len(), None);
    closure
        .materials
        .resize(closure.character.mesh.materials.len(), None);
    Ok(closure)
}

fn load_golem_weapon_closure(
    package: &Path,
    asset: Option<&str>,
) -> anyhow::Result<unrealizer_core::ir::closure::CharacterClosure> {
    let bytes =
        std::fs::read(package).with_context(|| format!("failed to read {}", package.display()))?;
    let dirs = unrealizer_core::convert::map::default_search_dirs(package, &[]);
    unrealizer_core::convert::character::load_golem_closure(package, &bytes, asset, &[], &[], &dirs)
        .with_context(|| format!("failed to load Golem weapon from {}", package.display()))
}

#[test]
fn archive_only_mix_sources_reach_the_named_export() {
    let loader = MixLoader(Some(|path| {
        use unrealizer_core::package::{fixtures::minimal_ue4_5_package, Package};
        assert_eq!(path, Path::new("/Game/Weapons/Rifle.uasset"));
        let data = minimal_ue4_5_package(-7, 522, 0, "SkeletalMesh", "Rifle");
        Ok(LoadedPackage {
            path: path.display().to_string(),
            package: Package::parse(&data)?,
            data,
            bulk: None,
            optional: None,
            legacy_offset_delta: 0,
            zen: false,
            slot_materials: vec![],
        })
    }));
    // Request a missing export to distinguish a successful lookup from a disk open error.
    let src = serde_json::json!({"package":"/Game/Weapons/Rifle.uasset", "asset":"AbsentMesh"});
    for err in [
        loader
            .character("a", &serde_json::from_value(src.clone()).unwrap())
            .unwrap_err(),
        loader
            .weapon("b", &serde_json::from_value(src.clone()).unwrap())
            .unwrap_err(),
        loader
            .projectile("c", &serde_json::from_value(src).unwrap())
            .unwrap_err(),
    ] {
        assert!(err.to_string().contains("AbsentMesh"), "{err}");
    }
}
