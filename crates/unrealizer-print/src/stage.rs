// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Turn any supported input into a glTF the poser can read: converted glTF
//! is used as is; game packages, UE1 `.3d` meshes and mixer recipes are
//! converted with the same core readers the `convert` and `mix` commands use.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Context;
use unrealizer_core::assets::{ue1, ue45};
use unrealizer_core::convert::character::{
    load_ue1_skeletal_closure, load_ue1_vertex_closure, load_ue2_closure_at, load_ue3_closure_at,
    load_ue45_closure_at,
};
use unrealizer_core::convert::map::{
    default_search_dirs, load_static_mesh_at, load_ue3_static_mesh_at, PackageSearch,
};
use unrealizer_core::export::encode_texture_png;
use unrealizer_core::export::gltf::{
    closure_texture_files, export_closure, export_mesh_with_materials, slot_texture_files,
};
use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
use unrealizer_core::ir::material::{translate_legacy_to_pbr, IrMaterial};
use unrealizer_core::ir::{IrCharacter, IrTexture};
use unrealizer_core::package::{EngineGeneration, Package};

/// Where an input comes from.
#[derive(Debug, Clone, Default)]
pub struct Source {
    pub path: PathBuf,
    /// Object inside a package (mesh name); first readable one when `None`.
    pub asset: Option<String>,
    /// Export index inside the package, distinguishing duplicate names across groups.
    pub export_index: Option<usize>,
    /// Extra texture packages for skins (found automatically when empty).
    pub skins: Vec<PathBuf>,
}

fn ext(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn find_static_mesh_index(
    pkg: &Package,
    asset: Option<&str>,
    export_index: Option<usize>,
) -> Option<usize> {
    let fits = |e: &unrealizer_core::package::ExportEntry| {
        unrealizer_core::assets::common::export_class_name(pkg, e)
            .eq_ignore_ascii_case("StaticMesh")
            && asset.is_none_or(|n| e.object_name.eq_ignore_ascii_case(n))
    };
    export_index
        .filter(|&i| pkg.exports.get(i).is_some_and(fits))
        .or_else(|| pkg.exports.iter().position(fits))
}

/// Return a glTF path for `source`, converting into `work_dir` if needed.
pub fn to_gltf(source: &Source, work_dir: &Path) -> anyhow::Result<PathBuf> {
    let path = &source.path;
    match ext(path).as_str() {
        "gltf" | "glb" => return Ok(path.clone()),
        "json" => return stage_recipe(path, work_dir),
        "3d" | "mac" => return stage_vertex_mesh(path, source.asset.as_deref(), work_dir),
        "gem" => return stage_golem(path, source.asset.as_deref(), &source.skins, work_dir),
        _ => {}
    }
    let (pkg, data) =
        Package::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let package_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Package")
        .to_string();
    let asset = source.asset.as_deref();

    let skins = if source.skins.is_empty() {
        imported_texture_packages(path, &pkg)
            .iter()
            .filter_map(|p| Package::open(p).ok())
            .collect()
    } else {
        explicit_skins(&source.skins)?
    };
    let mut skin_refs: Vec<(&Package, &[u8])> = vec![(&pkg, data.as_slice())];
    skin_refs.extend(skins.iter().map(|(p, d)| (p, d.as_slice())));

    let selected_class = source
        .export_index
        .and_then(|i| pkg.exports.get(i))
        .map(|e| unrealizer_core::assets::common::export_class_name(&pkg, e));
    let selected_is_static = selected_class
        .as_deref()
        .is_some_and(|c| c.eq_ignore_ascii_case("StaticMesh"));
    let selected_is_skeletal = selected_class.as_deref().is_some_and(|c| {
        c.eq_ignore_ascii_case("SkeletalMesh") || c.eq_ignore_ascii_case(ue1::eca::MESH_CLASS)
    });
    let load_ue23_static = |idx: usize| -> anyhow::Result<PathBuf> {
        let sm = &pkg.exports[idx];
        let mut search = PackageSearch::new(package_search_dirs(path));
        let load = if pkg.header.generation == EngineGeneration::Ue2 {
            load_static_mesh_at
        } else {
            load_ue3_static_mesh_at
        };
        let c = load(&pkg, &data, idx, &mut search)
            .with_context(|| format!("failed to load StaticMesh {}", sm.object_name))?;
        write_static_mesh(&c.mesh, &c.materials, &c.textures, asset, work_dir)
    };
    let load_ue45_static = |idx: usize,
                            fallback_err: Option<unrealizer_core::ParseError>|
     -> anyhow::Result<PathBuf> {
        let lp = match unrealizer_core::archive::LoadedPackage::open(path) {
            Ok(lp) => lp,
            Err(e) => {
                return Err(fallback_err
                    .map(|char_err| no_mesh(char_err, path))
                    .unwrap_or_else(|| e.into()))
            }
        };
        let export = &lp.package.exports[idx];
        let mesh =
            ue45::static_mesh::read_static_mesh(&lp.package, export, &lp.data, lp.bulk.as_deref())
                .map_err(|e| match fallback_err {
                    Some(char_err) => anyhow::anyhow!(
                        "no printable skeletal or static mesh in {}: {char_err}; {e}",
                        path.display()
                    ),
                    None => {
                        anyhow::anyhow!("failed to load StaticMesh {}: {e}", export.object_name)
                    }
                })?;
        let absolute = std::path::absolute(path)?;
        let root = absolute.ancestors().find(|a| {
            a.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("Content"))
        });
        let slots = ue45::material::resolve_mesh_materials(&lp, &mesh, &mut |name| {
            unrealizer_core::convert::character::open_relative_content_package(root, name)
        });
        let materials: Vec<_> = slots.materials.into_iter().map(Some).collect();
        write_static_mesh(&mesh, &materials, &slots.diffuse_textures, asset, work_dir)
    };
    if selected_is_static {
        if let Some(idx) = source.export_index {
            match pkg.header.generation {
                EngineGeneration::Ue2 | EngineGeneration::Ue3 => return load_ue23_static(idx),
                EngineGeneration::Ue4 | EngineGeneration::Ue5 => {
                    return load_ue45_static(idx, None)
                }
                EngineGeneration::Ue1 => {}
            }
        }
    }

    let closure = match pkg.header.generation {
        EngineGeneration::Ue1 => {
            let load = if selected_is_skeletal
                || (source.export_index.is_none() && ue1::has_skeletal_mesh(&pkg, asset))
            {
                load_ue1_skeletal_closure
            } else {
                load_ue1_vertex_closure
            };
            load(
                CharacterSource::Ue1Package {
                    path: path.display().to_string(),
                    package_name: package_name.clone(),
                    object_name: asset.map(String::from),
                },
                &pkg,
                &data,
                asset,
                &skin_refs,
                &package_search_dirs(path),
            )
        }
        EngineGeneration::Ue2 => load_ue2_closure_at(
            CharacterSource::Ue2Package {
                path: path.display().to_string(),
                package_name: package_name.clone(),
                object_name: asset.map(String::from),
            },
            &pkg,
            &data,
            asset,
            source.export_index,
            &skin_refs,
        ),
        EngineGeneration::Ue3 => load_ue3_closure_at(
            CharacterSource::Ue3Package {
                path: path.display().to_string(),
                package_name: package_name.clone(),
                object_name: asset.map(String::from),
            },
            &pkg,
            &data,
            asset,
            source.export_index,
        ),
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => load_ue45_closure_at(
            CharacterSource::Ue45Package {
                path: path.display().to_string(),
                package_name: package_name.clone(),
                object_name: asset.map(String::from),
            },
            path,
            asset,
            source.export_index,
        ),
    };
    match closure {
        Ok(mut c) => {
            resolve_dependencies(&mut c, &pkg, &data, path);
            write_closure(&c, asset.unwrap_or(&c.character.name).to_string(), work_dir)
        }
        Err(char_err)
            if !selected_is_skeletal
                && matches!(
                    pkg.header.generation,
                    EngineGeneration::Ue2 | EngineGeneration::Ue3
                ) =>
        {
            let Some(idx) = find_static_mesh_index(&pkg, asset, source.export_index) else {
                return Err(no_mesh(char_err, path));
            };
            load_ue23_static(idx)
        }
        Err(char_err)
            if !selected_is_skeletal
                && matches!(
                    pkg.header.generation,
                    EngineGeneration::Ue4 | EngineGeneration::Ue5
                ) =>
        {
            let Some(idx) = find_static_mesh_index(&pkg, asset, source.export_index) else {
                return Err(no_mesh(char_err, path));
            };
            load_ue45_static(idx, Some(char_err))
        }
        Err(e) => Err(e).with_context(|| format!("no printable mesh in {}", path.display())),
    }
}

fn package_search_dirs(path: &Path) -> Vec<PathBuf> {
    let absolute = std::path::absolute(path);
    default_search_dirs(absolute.as_deref().unwrap_or(path), &[])
}

fn resolve_dependencies(c: &mut CharacterClosure, pkg: &Package, data: &[u8], path: &Path) {
    use unrealizer_core::convert::character::{
        resolve_ue2_slots_from_search, resolve_ue3_slots_from_search,
    };
    let resolve = match pkg.header.generation {
        EngineGeneration::Ue2 => resolve_ue2_slots_from_search,
        EngineGeneration::Ue3 => resolve_ue3_slots_from_search,
        _ => return,
    };
    resolve(c, pkg, data, &package_search_dirs(path));
}

fn explicit_skins(paths: &[PathBuf]) -> anyhow::Result<Vec<(Package, Vec<u8>)>> {
    paths
        .iter()
        .map(|p| {
            Package::open(p).with_context(|| format!("failed to open skin package {}", p.display()))
        })
        .collect()
}

/// Neither a character nor a static mesh: the character error stays in the
/// chain so callers can tell "nothing here" from a failed read.
fn no_mesh(char_err: unrealizer_core::ParseError, path: &Path) -> anyhow::Error {
    anyhow::Error::new(char_err).context(format!(
        "no printable skeletal or static mesh in {}",
        path.display()
    ))
}

fn write_static_mesh(
    mesh: &unrealizer_core::ir::IrSkeletalMesh,
    materials: &[Option<IrMaterial>],
    textures: &[Option<IrTexture>],
    asset: Option<&str>,
    work_dir: &Path,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(work_dir)?;
    let name = safe_stem(asset.unwrap_or(&mesh.name));
    let bin = format!("{name}.bin");
    let doc = export_mesh_with_materials(mesh, materials, textures, &[], &[], &bin, "textures")
        .context("failed to build glTF")?;
    for (file, tex) in slot_texture_files(materials.len(), textures, &[]) {
        std::fs::create_dir_all(work_dir.join("textures"))?;
        std::fs::write(
            work_dir.join("textures").join(file),
            encode_texture_png(tex)?,
        )?;
    }
    let gltf = work_dir.join(format!("{name}.gltf"));
    std::fs::write(&gltf, &doc.json)?;
    std::fs::write(work_dir.join(&bin), &doc.bin)?;
    Ok(gltf)
}

fn safe_stem(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        "asset".to_string()
    } else {
        cleaned
    }
}

fn write_closure(closure: &CharacterClosure, name: String, dir: &Path) -> anyhow::Result<PathBuf> {
    let name = safe_stem(&name);
    std::fs::create_dir_all(dir.join("textures"))?;
    let bin = format!("{name}.bin");
    let doc = export_closure(closure, &bin, "textures").context("failed to build glTF")?;
    let gltf = dir.join(format!("{name}.gltf"));
    std::fs::write(&gltf, &doc.json)?;
    std::fs::write(dir.join(&bin), &doc.bin)?;
    for (file, tex) in closure_texture_files(closure) {
        let png = encode_texture_png(tex).context("failed to encode texture PNG")?;
        std::fs::write(dir.join("textures").join(file), png)?;
    }
    Ok(gltf)
}

fn stage_golem(
    path: &Path,
    asset: Option<&str>,
    skins: &[PathBuf],
    dir: &Path,
) -> anyhow::Result<PathBuf> {
    use unrealizer_core::convert::character::load_golem_closure;
    use unrealizer_core::convert::map::default_search_dirs;

    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let mut search_dirs = default_search_dirs(path, &[]);
    if let Some(parent) = path.parent() {
        for anc in parent.ancestors().take(4) {
            for sub in ["textures", "Textures", "StaticMeshes", "staticmeshes"] {
                let cand = anc.join(sub);
                if cand.is_dir() && !search_dirs.contains(&cand) {
                    search_dirs.push(cand);
                }
            }
        }
    }
    let skins_loaded = explicit_skins(skins)?;
    let skin_refs: Vec<(&Package, &[u8])> = skins_loaded
        .iter()
        .map(|(p, d)| (p, d.as_slice()))
        .collect();
    let closure = load_golem_closure(path, &bytes, asset, &[], &skin_refs, &search_dirs)
        .with_context(|| format!("failed to load Golem model {}", path.display()))?;
    let name = asset.unwrap_or(&closure.character.name).to_string();
    write_closure(&closure, name, dir)
}

fn stage_vertex_mesh(path: &Path, asset: Option<&str>, dir: &Path) -> anyhow::Result<PathBuf> {
    let model = ue1::load_loose_asset(path, asset)?;
    let (mesh, mut textures) = (model.mesh, model.slot_textures);
    let base = unrealizer_core::export::gltf::sanitize_file_stem(&mesh.name, "mesh");
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.sync_mesh_skeleton();
    if textures.iter().any(Option::is_some) {
        let source = CharacterSource::Ue1VertexMesh {
            data_path: model.data_path.display().to_string(),
            anim_path: String::new(),
            object_name: asset.map(str::to_string),
        };
        let mut closure = CharacterClosure::new(source, character);
        textures.resize(closure.character.mesh.materials.len(), None);
        closure.materials = closure
            .character
            .mesh
            .materials
            .iter()
            .zip(&textures)
            .map(|(slot, texture)| {
                texture.as_ref().map(|t| {
                    translate_legacy_to_pbr(
                        &t.name,
                        Some(t.clone()),
                        None,
                        None,
                        slot.poly_flags,
                        false,
                    )
                })
            })
            .collect();
        closure.textures = textures;
        return write_closure(&closure, base, dir);
    }
    let bin = format!("{base}.bin");
    let doc = unrealizer_core::export::gltf::export_character(&character, &bin)?;
    std::fs::create_dir_all(dir)?;
    let gltf = dir.join(format!("{base}.gltf"));
    std::fs::write(&gltf, &doc.json)?;
    std::fs::write(dir.join(&bin), &doc.bin)?;
    Ok(gltf)
}

fn parse_and_resolve_recipe(
    path: &Path,
) -> anyhow::Result<unrealizer_core::recipe_file::RecipeFile> {
    use unrealizer_core::games::{default_steam_roots, detect_installs};
    use unrealizer_core::recipe_file::{resolve_paths, RecipeFile};

    let text = std::fs::read_to_string(path)?;
    let mut file =
        RecipeFile::parse(&text).with_context(|| format!("invalid recipe {}", path.display()))?;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    let installs = detect_installs(&default_steam_roots(&home), &[]);
    let recipe_dir = path.parent().unwrap_or(Path::new("."));
    resolve_paths(&mut file, recipe_dir, &installs)?;
    Ok(file)
}

fn staged_weapon_gltf(dir: &Path, written: &[PathBuf]) -> anyhow::Result<PathBuf> {
    written
        .iter()
        .find(|p| {
            p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gltf"))
        })
        .map(|p| dir.join(p))
        .ok_or_else(|| anyhow::anyhow!("weapon mix produced no glTF"))
}

fn stage_recipe(path: &Path, dir: &Path) -> anyhow::Result<PathBuf> {
    use unrealizer_core::mixer::weapon::{
        load_projectile, load_weapon, mix_weapon, write_weapon_folder,
    };
    use unrealizer_core::mixer::{load_source, mix};
    use unrealizer_core::recipe_file::RecipeKind;

    let file = parse_and_resolve_recipe(path)?;
    if file.kind == RecipeKind::Weapon {
        let recipe = file
            .weapon()
            .with_context(|| format!("invalid weapon recipe {}", path.display()))?;
        let mut sources = HashMap::new();
        for (id, src) in &recipe.sources {
            sources.insert(id.clone(), load_weapon(id, src)?);
        }
        let mut projectiles = HashMap::new();
        for (id, p) in &recipe.projectiles {
            projectiles.insert(id.clone(), load_projectile(id, p)?);
        }
        let weapon = mix_weapon(&recipe, &sources, &projectiles).context("weapon mix failed")?;
        std::fs::create_dir_all(dir)?;
        let written = write_weapon_folder(dir, &recipe, &weapon, &projectiles)?;
        return staged_weapon_gltf(dir, &written);
    }
    let recipe = file
        .character()
        .with_context(|| format!("invalid recipe {}", path.display()))?;
    let mut closures = HashMap::new();
    for (id, src) in &recipe.sources {
        closures.insert(id.clone(), load_source(id, src)?);
    }
    let mixed = mix(&recipe, &closures).context("mix failed")?;
    write_closure(&mixed, recipe.name.clone(), dir)
}

fn package_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// `.utx` packages the package imports, from its folder or the game's
/// sibling `Textures` folder (the viewer's lookup, shared here).
fn imported_texture_packages(path: &Path, pkg: &Package) -> Vec<PathBuf> {
    let dir = package_dir(path);
    let wanted: Vec<String> = pkg
        .imports
        .iter()
        .filter(|i| i.class_name.eq_ignore_ascii_case("Package"))
        .map(|i| format!("{}.utx", i.object_name.to_ascii_lowercase()))
        .collect();
    let mut found: Vec<PathBuf> = Vec::new();
    for candidate in [
        dir.to_path_buf(),
        dir.join("../Textures"),
        dir.join("../textures"),
    ] {
        let Ok(entries) = std::fs::read_dir(&candidate) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if wanted.contains(&name)
                && !found
                    .iter()
                    .any(|f| f.file_name() == Some(&entry.file_name()))
            {
                found.push(entry.path());
            }
        }
    }
    found.truncate(16);
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use unrealizer_core::recipe_file::RecipeKind;

    #[test]
    fn static_mesh_keeps_diffuse_texture() {
        use unrealizer_core::ir::{
            IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrTextureMip, IrVertex,
        };
        let dir = crate::work_dir().unwrap();
        let mut mesh = IrSkeletalMesh::new("Box");
        for p in [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
            mesh.add_vertex(IrVertex::new(p, [0.; 2]));
        }
        mesh.indices = vec![0, 1, 2];
        mesh.materials.push(IrMeshMaterial::default());
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let mut tex = IrTexture::new("Red");
        tex.push_mip(IrTextureMip::new(1, 1, vec![255, 0, 0, 255]).unwrap())
            .unwrap();
        let gltf = write_static_mesh(
            &mesh,
            &[Some(IrMaterial::new("Paint"))],
            &[Some(tex)],
            None,
            &dir,
        )
        .unwrap();
        let m = crate::pose::load_posed(&gltf, &crate::Pose::default()).unwrap();
        assert_eq!(m.mesh.triangle_color(0, &m.materials), [255, 0, 0, 255]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolves_skin_and_animation_from_sibling_packages() {
        use unrealizer_core::ir::IrMeshMaterial;
        use unrealizer_core::package::{fixtures::minimal_compact_package, ImportEntry, ObjectRef};
        let dir = crate::work_dir().unwrap();
        let mut bytes = minimal_compact_package(128, false, "Texture", "Skin");
        // The export ends with a zero serial size. Append a one-pixel mip.
        bytes.pop();
        let offset = bytes.len() + 3;
        bytes.extend([18, 0x40 | (offset as u8 & 63), (offset >> 6) as u8]);
        bytes.extend([0, 1]);
        bytes.extend(((offset + 8) as i32).to_le_bytes());
        bytes.extend([1, 128, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
        std::fs::write(dir.join("Skins.utx"), bytes).unwrap();

        let mut anim = minimal_compact_package(128, false, "MeshAnimation", "Hold");
        anim.pop();
        let offset = anim.len() + 3;
        let mut body = vec![0; 6]; // End properties, version, no bones.
        body.push(1);
        body.extend([0; 33]); // One motion with an empty root track.
        body.extend([1, 0, 0, 0, 0, 4, 0]); // One sequence named Hold.
        body.extend(0i32.to_le_bytes());
        body.extend(1i32.to_le_bytes());
        body.push(0); // No notifies.
        body.extend(30f32.to_le_bytes());
        assert!(body.len() < 64);
        anim.extend([
            body.len() as u8,
            0x40 | (offset as u8 & 63),
            (offset >> 6) as u8,
        ]);
        anim.extend(body);
        std::fs::write(dir.join("Moves.ukx"), anim).unwrap();

        let data = minimal_compact_package(128, false, "SkeletalMesh", "Hero");
        let mut pkg = Package::parse(&data).unwrap();
        pkg.imports.push(ImportEntry {
            class_package: "Core".into(),
            class_name: "Package".into(),
            outer: ObjectRef::Null,
            object_name: "Skins".into(),
        });
        pkg.imports.push(ImportEntry {
            class_package: "Engine".into(),
            class_name: "Texture".into(),
            outer: ObjectRef::Import(1),
            object_name: "Skin".into(),
        });
        let mut c = CharacterClosure::new(
            CharacterSource::Ue2Package {
                path: "Hero.ukx".into(),
                package_name: "Hero".into(),
                object_name: None,
            },
            IrCharacter::new("Hero"),
        );
        c.character.mesh.materials.push(IrMeshMaterial {
            texture_ref: -3,
            ..Default::default()
        });
        c.materials.push(None);
        c.textures.push(None);
        c.character.external_animation = Some("Moves.Hold".into());
        resolve_dependencies(&mut c, &pkg, &data, &dir.join("Hero.ukx"));
        assert_eq!(c.textures[0].as_ref().unwrap().name, "Skin");
        assert_eq!(c.character.animations[0].name, "Hold");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn script_respects_named_mesh() {
        let dir = crate::work_dir().unwrap();
        let path = dir.join("Models.mac");
        let mut data = vec![0u8; 48];
        data[0] = 1;
        data[2] = 3;
        data.extend([0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0]);
        let mut script = String::new();
        for (name, x) in [("First", 8), ("Second", 16)] {
            std::fs::write(dir.join(format!("{name}_d.3d")), &data).unwrap();
            std::fs::write(
                dir.join(format!("{name}_a.3d")),
                [1, 0, 12, 0, x, 0, 0, 0, 0, 8, 0, 0, 0, 0, 64, 0],
            )
            .unwrap();
            script.push_str(&format!(
                "MESH IMPORT MESH={name} ANIVFILE={name}_a.3d DATAFILE={name}_d.3d\n"
            ));
        }
        std::fs::write(&path, script).unwrap();
        let stage = |asset: &str| {
            to_gltf(
                &Source {
                    path: path.clone(),
                    asset: Some(asset.into()),
                    ..Default::default()
                },
                &dir,
            )
        };
        let width = |asset: &str| {
            let m =
                crate::pose::load_posed(&stage(asset).unwrap(), &crate::Pose::default()).unwrap();
            let (lo, hi) = m.mesh.bounds().unwrap();
            hi.x - lo.x
        };
        assert_eq!(stage("Second").unwrap(), dir.join("Second.gltf"));
        assert!(width("Second") > width("First"));
        assert!(stage("Missing").is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn loose_model_keeps_its_pcx_skin() {
        let dir = crate::work_dir().unwrap();
        let mut data = vec![0u8; 48];
        data[0] = 1;
        data[2] = 3;
        data.extend([0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0]);
        std::fs::write(dir.join("Box_d.3d"), data).unwrap();
        std::fs::write(
            dir.join("Box_a.3d"),
            [1, 0, 12, 0, 8, 0, 0, 0, 0, 8, 0, 0, 0, 0, 64, 0],
        )
        .unwrap();
        // A one-pixel red PCX.
        let mut pcx = vec![0u8; 128];
        pcx[..4].copy_from_slice(&[10, 5, 1, 8]);
        pcx[65] = 1;
        pcx[66] = 2;
        pcx.extend([1, 0, 12]);
        let mut palette = vec![0u8; 768];
        palette[3] = 255;
        pcx.extend(palette);
        std::fs::write(dir.join("red.pcx"), pcx).unwrap();
        let path = dir.join("Box.mac");
        std::fs::write(
            &path,
            "MESH IMPORT MESH=Box ANIVFILE=Box_a.3d DATAFILE=Box_d.3d\n\
             TEXTURE IMPORT NAME=Red FILE=red.pcx\n\
             MESHMAP SETTEXTURE MESHMAP=Box NUM=0 TEXTURE=Red\n",
        )
        .unwrap();
        let source = Source {
            path,
            ..Default::default()
        };
        let gltf = to_gltf(&source, &dir).unwrap();
        let m = crate::pose::load_posed(&gltf, &crate::Pose::default()).unwrap();
        assert_eq!(m.mesh.triangle_color(0, &m.materials), [255, 0, 0, 255]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rigged_ue1_mesh_prints_standing_up() {
        use unrealizer_core::package::fixtures::{minimal_compact_package, ue1_skeletal_mesh_body};
        let dir = crate::work_dir().unwrap();
        let mut bytes = minimal_compact_package(69, false, "SkeletalMesh", "Robot");
        // The export ends with a zero serial size. Append the mesh.
        bytes.pop();
        let body = ue1_skeletal_mesh_body();
        let offset = bytes.len() + 4;
        for n in [body.len(), offset] {
            bytes.extend([0x40 | (n & 63) as u8, (n >> 6) as u8]);
        }
        bytes.extend(body);
        let path = dir.join("Robots.u");
        std::fs::write(&path, bytes).unwrap();

        let source = Source {
            path,
            asset: Some("Robot".into()),
            ..Default::default()
        };
        let gltf = to_gltf(&source, &dir).unwrap();
        let m = crate::pose::load_posed(&gltf, &crate::Pose::default()).unwrap();
        let (lo, hi) = m.mesh.bounds().unwrap();
        let size = hi - lo;
        // 40 units tall, 4 deep and 3 wide after the stored half scale.
        assert!((size.max_element() / size.min_element() - 40.0 / 3.0).abs() < 0.1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn explicit_skins_must_open() {
        let dir = crate::work_dir().unwrap();
        let path = dir.join("Bad.utx");
        for _ in 0..2 {
            let err = explicit_skins(std::slice::from_ref(&path)).unwrap_err();
            assert!(err.to_string().contains("Bad.utx"));
            std::fs::write(&path, b"bad").unwrap();
        }
        assert!(explicit_skins(&[]).unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bare_package_searches_current_directory() {
        assert_eq!(package_dir(Path::new("Hero.ukx")), Path::new("."));
        assert_eq!(package_dir(Path::new("./Hero.ukx")), Path::new("."));
    }

    #[test]
    fn weapon_gltf_is_relative_to_the_staging_directory() {
        let written = [PathBuf::from("TestGun.bin"), PathBuf::from("TestGun.gltf")];
        let dir = Path::new("work/stage");
        assert_eq!(
            staged_weapon_gltf(dir, &written).unwrap(),
            dir.join("TestGun.gltf")
        );
    }

    #[test]
    fn stage_recipe_parses_v1_envelope_and_resolves_relative_paths() {
        let root =
            std::env::temp_dir().join(format!("unrealizer-print-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let recipe_path = root.join("hero.recipe.json");
        std::fs::write(
            &recipe_path,
            r#"{
  "unrealizer_recipe": 1,
  "kind": "character",
  "recipe": {
    "name": "TestHero",
    "base": "body",
    "sources": {
      "body": { "package": "Animations/Human.ukx", "mesh": "Merc" }
    }
  }
}"#,
        )
        .unwrap();

        let parsed = parse_and_resolve_recipe(&recipe_path).unwrap();
        assert_eq!(parsed.kind, RecipeKind::Character);
        let ch = parsed.character().unwrap();
        assert_eq!(ch.name, "TestHero");
        assert_eq!(
            ch.sources["body"].package,
            root.join("Animations/Human.ukx")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn find_static_mesh_index_prefers_export_index() {
        let bytes =
            unrealizer_core::package::fixtures::minimal_ue3_package(575, "StaticMesh", "Dup");
        let mut pkg = Package::parse(&bytes).unwrap();
        let second = pkg.exports[0].clone();
        pkg.exports.push(second);
        assert_eq!(find_static_mesh_index(&pkg, Some("Dup"), None), Some(0));
        assert_eq!(find_static_mesh_index(&pkg, Some("Dup"), Some(1)), Some(1));
    }

    #[test]
    fn to_gltf_dispatches_on_selected_export_class_not_name_fallback() {
        use unrealizer_core::binary::BinaryWriter;
        use unrealizer_core::package::fixtures::write_ue3_export_tail;
        use unrealizer_core::package::PACKAGE_FILE_TAG;

        let write_fstr = |w: &mut BinaryWriter, s: &str| {
            w.write_i32((s.len() + 1) as i32);
            w.write_bytes(s.as_bytes());
            w.write_u8(0);
        };
        let names = ["None", "Core", "Class", "SkeletalMesh", "StaticMesh", "Dup"];
        let version = 512u16;
        let mut w = BinaryWriter::new();
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_u16(version);
        w.write_u16(0);
        w.write_i32(0);
        write_fstr(&mut w, "None");
        w.write_u32(0);
        w.write_i32(names.len() as i32);
        let name_off_pos = w.position();
        w.write_i32(0);
        w.write_i32(2); // SkeletalMesh Dup, StaticMesh Dup
        let exp_off_pos = w.position();
        w.write_i32(0);
        w.write_i32(2); // imports: SkeletalMesh, StaticMesh
        let imp_off_pos = w.position();
        w.write_i32(0);
        w.write_i32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_u32(0);
        w.write_i32(0);

        let imp_off = w.position();
        for cls_idx in [3i32, 4i32] {
            w.write_i32(1);
            w.write_i32(0);
            w.write_i32(2);
            w.write_i32(0);
            w.write_i32(0);
            w.write_i32(cls_idx);
            w.write_i32(0);
        }
        let name_off = w.position();
        for name in names {
            write_fstr(&mut w, name);
            w.write_u64(0);
        }
        // Minimal valid UE3 SkeletalMesh (0 LODs) for export 0.
        let mut skel_body = BinaryWriter::new();
        skel_body.write_i32(0); // NetIndex
        skel_body.write_i32(0); // "None" tag name index
        skel_body.write_i32(0); // "None" tag upper
        for _ in 0..7 {
            skel_body.write_f32(0.0); // Bounds
        }
        skel_body.write_i32(0); // Materials
        for _ in 0..3 {
            skel_body.write_f32(0.0); // MeshOrigin
        }
        for _ in 0..3 {
            skel_body.write_i32(0); // RotOrigin
        }
        skel_body.write_i32(0); // RefSkeleton
        skel_body.write_i32(0); // SkeletalDepth
        skel_body.write_i32(0); // LODModels
        let skel_bytes = skel_body.into_bytes();

        let exp_off = w.position();
        let exp_len = 32 + 12 + 4 * 4;
        let skel_off_pos_list = w.position();
        for (class_ref, serial_size, serial_off) in
            [(-1i32, skel_bytes.len() as i32, 0i32), (-2i32, 0i32, 0i32)]
        {
            w.write_i32(class_ref);
            w.write_i32(0);
            w.write_i32(0);
            w.write_i32(5); // Dup
            w.write_i32(0);
            w.write_i32(0);
            w.write_u64(0);
            w.write_i32(serial_size);
            w.write_i32(serial_off);
            write_ue3_export_tail(&mut w, version as i32);
        }
        let data_off = w.position();
        let _ = exp_len;
        w.write_bytes(&skel_bytes);
        let export_entry_size = (data_off - skel_off_pos_list) / 2;
        w.patch_bytes(skel_off_pos_list + 32, &(data_off as i32).to_le_bytes());
        w.patch_bytes(
            skel_off_pos_list + export_entry_size + 32,
            &((data_off as usize + skel_bytes.len()) as i32).to_le_bytes(),
        );
        w.patch_bytes(name_off_pos, &(name_off as i32).to_le_bytes());
        w.patch_bytes(exp_off_pos, &(exp_off as i32).to_le_bytes());
        w.patch_bytes(imp_off_pos, &(imp_off as i32).to_le_bytes());

        let dir = crate::work_dir().unwrap();
        let pkg_path = dir.join("Dups.upk");
        std::fs::write(&pkg_path, w.into_bytes()).unwrap();

        let err = to_gltf(
            &Source {
                path: pkg_path.clone(),
                asset: Some("Dup".into()),
                export_index: Some(1),
                skins: Vec::new(),
            },
            &dir,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("failed to load StaticMesh Dup"),
            "expected StaticMesh dispatch for export 1, got: {err:#}"
        );
        let skel_out = to_gltf(
            &Source {
                path: pkg_path,
                asset: Some("Dup".into()),
                export_index: Some(0),
                skins: Vec::new(),
            },
            &dir,
        );
        assert!(
            !skel_out
                .as_ref()
                .is_err_and(|e| e.to_string().contains("failed to load StaticMesh")),
            "expected SkeletalMesh dispatch for export 0, got: {skel_out:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
