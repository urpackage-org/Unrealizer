// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Cooked UE4/UE5 packages for the export commands: from disk, or from
//! inside a game's archives when `--game` is given.

use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use unrealizer_core::archive::{GameFiles, LoadedPackage};
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue45;
use unrealizer_core::assets::ue45::material::{
    resolve_mesh_materials, resolve_mesh_materials_cached, MaterialCache, ResolvedMeshMaterials,
};
use unrealizer_core::export::{encode_texture_png, gltf};
use unrealizer_core::files::{OutputGuard, StagedFiles};
use unrealizer_core::ir::closure::{CharacterClosure, CharacterSource};
use unrealizer_core::ir::material::IrMaterial;
use unrealizer_core::ir::{
    IrAnimSequence, IrCharacter, IrSkeletalMesh, IrSkeleton, IrTexture, METERS_PER_UU_UE45,
};
use unrealizer_core::package::ue_version::{default_version, set_default, UT4};
use unrealizer_core::package::ExportEntry;

static SOURCE: OnceLock<(Option<PathBuf>, Option<String>)> = OnceLock::new();
static GAME: OnceLock<GameFiles> = OnceLock::new();

pub fn set_source(game: Option<PathBuf>, aes_key: Option<String>) {
    let _ = SOURCE.set((game, aes_key));
}

/// The `--game` archives, mounted on first use.
pub fn game() -> Result<Option<&'static GameFiles>> {
    let Some((Some(dir), _)) = SOURCE.get() else {
        return Ok(None);
    };
    if let Some(g) = GAME.get() {
        return Ok(Some(g));
    }
    let g = GameFiles::open(std::slice::from_ref(dir), self::key()?)
        .with_context(|| format!("failed to open the archives in {}", dir.display()))?;
    for (p, why) in &g.skipped {
        eprintln!("skipped {}: {why}", p.display());
    }
    if default_version().is_none() && g.detect_ut4() {
        set_default(Some(UT4));
        eprintln!("  detected UT4 archives; using UT4 (UE4.16/4.15 hybrid) layout");
    }
    Ok(Some(GAME.get_or_init(|| g)))
}

/// The AES key from `--aes-key` or UNREALIZER_AES_KEY.
pub fn key() -> Result<Option<unrealizer_core::archive::AesKey>> {
    super::unpack::aes_key(SOURCE.get().and_then(|(_, k)| k.as_deref()))
}

pub fn using_game() -> bool {
    matches!(SOURCE.get(), Some((Some(_), _)))
}

pub(super) fn output_guard(source: &Path) -> Result<OutputGuard> {
    let mut guard = OutputGuard::new([source]);
    if let Some(game) = game()? {
        for path in game.archive_paths() {
            guard.protect(path);
        }
    }
    Ok(guard)
}

/// Whether `path` should route through the UE4/UE5 `.umap` loader.
/// Peeks only the first 8 bytes on disk (`PACKAGE_FILE_TAG` + signed version
/// word): UE1–UE3 packages always start with a non-negative package version,
/// even if the rest of the package is corrupt, whereas UE4/UE5 start with a
/// negative `LegacyFileVersion`. Avoids reading huge `.umap` files twice.
pub(crate) fn is_ue45_umap(path: &Path) -> bool {
    if !path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("umap"))
    {
        return false;
    }
    if path.is_file() {
        use std::io::Read;
        const TAG: u32 = unrealizer_core::package::PACKAGE_FILE_TAG;
        if let Ok(mut file) = std::fs::File::open(path) {
            let mut head = [0u8; 8];
            if file.read_exact(&mut head).is_ok() {
                let tag = u32::from_le_bytes(head[0..4].try_into().unwrap());
                if tag == TAG && i32::from_le_bytes(head[4..8].try_into().unwrap()) >= 0 {
                    return false;
                }
                if tag.swap_bytes() == TAG
                    && i32::from_be_bytes(head[4..8].try_into().unwrap()) >= 0
                {
                    return false;
                }
            }
        }
    }
    true
}

pub fn content_root_for(source: &Path) -> Option<PathBuf> {
    if using_game() {
        return None;
    }
    std::path::absolute(source)
        .ok()?
        .ancestors()
        .find(|a| {
            a.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("Content"))
        })
        .map(Path::to_path_buf)
}

fn validate_relative_subpath(rel: &str) -> Result<PathBuf> {
    if rel.is_empty() || rel.contains('\\') {
        bail!("unsafe relative package path `{rel}`");
    }
    let rel_path = Path::new(rel);
    let mut out = PathBuf::new();
    for c in rel_path.components() {
        match c {
            std::path::Component::Normal(s) => out.push(s),
            _ => bail!("unsafe relative package path `{rel}`"),
        }
    }
    Ok(out)
}

/// Loads a `/Game/...` or `/Engine/...` package path via `--game` VFS or a
/// local `Content/` folder above the source file.
pub fn load_relative(pkg_path: &str, content_root: Option<&Path>) -> Result<LoadedPackage> {
    if using_game() {
        return load(Path::new(pkg_path));
    }
    load_from_content(pkg_path, content_root)
}

fn load_from_content(pkg_path: &str, content_root: Option<&Path>) -> Result<LoadedPackage> {
    let Some(root) = content_root else {
        bail!("no --game given and no Content folder above the source package");
    };
    if let Some(rel) = pkg_path
        .strip_prefix("/Game/")
        .or_else(|| pkg_path.strip_prefix("/game/"))
    {
        let sub = validate_relative_subpath(rel)?.with_extension("uasset");
        return load_loose(&root.join(sub));
    }
    if let Some(rel) = pkg_path
        .strip_prefix("/Engine/")
        .or_else(|| pkg_path.strip_prefix("/engine/"))
    {
        let sub = validate_relative_subpath(rel)?.with_extension("uasset");
        if let Some(proj) = root.parent() {
            let candidate = proj.join("Engine/Content").join(&sub);
            if candidate.is_file() {
                return load_loose(&candidate);
            }
            if let Some(grand) = proj.parent() {
                let candidate2 = grand.join("Engine/Content").join(&sub);
                if candidate2.is_file() {
                    return load_loose(&candidate2);
                }
            }
        }
    }
    bail!("cannot resolve external package {pkg_path} without --game")
}

fn load_dependency(
    pkg_path: &str,
    content: Option<&Path>,
    search: &[PathBuf],
) -> Result<LoadedPackage> {
    load_relative(pkg_path, content).or_else(|original| {
        search
            .iter()
            .find_map(|root| load_from_content(pkg_path, Some(root)).ok())
            .ok_or(original)
    })
}

/// Loads `package`: a path inside `--game`, else a file on disk.
pub fn load(package: &Path) -> Result<LoadedPackage> {
    match game()? {
        Some(g) => {
            let mut lp = g
                .load_package(&package.to_string_lossy())
                .with_context(|| {
                    format!(
                        "failed to load {} from the game archives",
                        package.display()
                    )
                })?;
            lp.slot_materials = ue45::material::level_slot_materials(g, &lp);
            Ok(lp)
        }
        None => load_loose(package),
    }
}

fn load_loose(package: &Path) -> Result<LoadedPackage> {
    LoadedPackage::open(package).with_context(|| format!("failed to open {}", package.display()))
}

fn find<'a>(p: &'a LoadedPackage, classes: &[&str]) -> Option<(&'a ExportEntry, String)> {
    p.package.exports.iter().find_map(|e| {
        let c = export_class_name(&p.package, e);
        classes.contains(&c.as_str()).then_some((e, c))
    })
}

fn find_named<'a>(
    p: &'a LoadedPackage,
    asset: Option<&str>,
    classes: &[&str],
) -> Option<(&'a ExportEntry, String)> {
    if let Some(name) = asset {
        return p.package.exports.iter().find_map(|e| {
            let c = export_class_name(&p.package, e);
            (classes.contains(&c.as_str()) && e.object_name.eq_ignore_ascii_case(name))
                .then_some((e, c))
        });
    }
    find(p, classes)
}

pub(super) fn selects_map(p: &LoadedPackage, asset: Option<&str>) -> bool {
    let is_world =
        |e: &ExportEntry| matches!(export_class_name(&p.package, e).as_str(), "World" | "Level");
    if !p.path.to_ascii_lowercase().ends_with(".umap") && !p.package.exports.iter().any(is_world) {
        return false;
    }
    asset.is_none_or(|name| {
        Path::new(&p.path)
            .file_stem()
            .is_some_and(|s| s.eq_ignore_ascii_case(name))
            || p.package
                .exports
                .iter()
                .any(|e| e.object_name.eq_ignore_ascii_case(name) && is_world(e))
    })
}

/// The named (or first) StaticMesh or SkeletalMesh in `p`.
pub fn read_mesh_named(p: &LoadedPackage, asset: Option<&str>) -> Result<(IrSkeletalMesh, bool)> {
    let (export, class) =
        find_named(p, asset, &["StaticMesh", "SkeletalMesh"]).with_context(|| match asset {
            Some(a) => format!("no StaticMesh or SkeletalMesh named `{a}` in {}", p.path),
            None => format!("no StaticMesh or SkeletalMesh in {}", p.path),
        })?;
    let is_skeletal = class == "SkeletalMesh";
    let mesh = read_mesh_export(p, export, &class)?;
    Ok((mesh, is_skeletal))
}

/// The first SkeletalMesh in `p`, even if a StaticMesh precedes it.
pub fn read_skeletal_mesh(p: &LoadedPackage) -> Result<IrSkeletalMesh> {
    let (export, class) =
        find(p, &["SkeletalMesh"]).with_context(|| format!("no SkeletalMesh in {}", p.path))?;
    read_mesh_export(p, export, &class)
}

fn read_mesh_export(
    p: &LoadedPackage,
    export: &ExportEntry,
    class: &str,
) -> Result<IrSkeletalMesh> {
    let bulk = p.bulk.as_deref();
    if class == "SkeletalMesh" {
        ue45::skeletal_mesh::read_skeletal_mesh(&p.package, export, &p.data, bulk)
    } else {
        ue45::static_mesh::read_static_mesh(&p.package, export, &p.data, bulk)
    }
    .with_context(|| {
        format!(
            "failed to read {class} {} from {}",
            export.object_name, p.path
        )
    })
}

/// The package's first StaticMesh or SkeletalMesh.
pub fn read_mesh(p: &LoadedPackage) -> Result<IrSkeletalMesh> {
    read_mesh_named(p, None).map(|(m, _)| m)
}

/// Resolves materials and textures for `mesh` if `--game`, a `Content/` root or
/// `search` folders are available.
pub fn resolve_materials_for(
    mesh_pkg: &LoadedPackage,
    mesh: &IrSkeletalMesh,
    content_root: Option<&Path>,
    search: &[PathBuf],
) -> ResolvedMeshMaterials {
    if !using_game() && content_root.is_none() && search.is_empty() {
        return ResolvedMeshMaterials::default();
    }
    resolve_mesh_materials(mesh_pkg, mesh, &mut |pkg_path| {
        load_dependency(pkg_path, content_root, search)
            .map_err(|e| unrealizer_core::ParseError::Unsupported(format!("{e:#}")))
    })
}

/// Stages `textures/*.png` into `tex_dir` using the glTF slot allocator naming.
fn stage_slot_textures(
    guard: &mut OutputGuard,
    tex_dir: &Path,
    slot_count: usize,
    diffuse: &[Option<IrTexture>],
    normals: &[Option<IrTexture>],
    emissive: &[Option<IrTexture>],
) -> Result<(usize, StagedFiles)> {
    let files =
        gltf::TextureFileAllocator::new().alloc_slot_maps(slot_count, diffuse, normals, emissive);
    if !files.is_empty() {
        std::fs::create_dir_all(tex_dir)
            .with_context(|| format!("failed to create {}", tex_dir.display()))?;
    }
    for (name, _) in &files {
        guard.export(&tex_dir.join(name))?;
    }
    #[cfg(not(test))]
    let mut staged = StagedFiles::default();
    #[cfg(test)]
    let mut staged = StagedFiles::for_test()?;
    for (file_name, tex) in &files {
        let png = encode_texture_png(tex).context("failed to encode texture PNG")?;
        let path = tex_dir.join(file_name);
        staged
            .stage(&path, &png)
            .with_context(|| format!("failed to write {}", path.display()))?;
    }
    Ok((files.len(), staged))
}

fn sanitize_stem(name: &str) -> String {
    gltf::sanitize_file_stem(name, "asset")
}

fn load_anim_package(anim_path: &Path, content_root: Option<&Path>) -> Result<LoadedPackage> {
    let s = anim_path.to_string_lossy();
    let looks_ue_mount = !using_game()
        && (s.starts_with("/Game/")
            || s.starts_with("/Engine/")
            || s.starts_with("/game/")
            || s.starts_with("/engine/"));
    if looks_ue_mount {
        if let Ok(p) = load_relative(&s, content_root) {
            return Ok(p);
        }
        if anim_path.exists() {
            return load(anim_path);
        }
        return load_relative(&s, content_root);
    }
    load(anim_path)
}

fn open_leaf_in_dir(dir: &Path, leaf: &str) -> Option<LoadedPackage> {
    let want = format!("{leaf}.uasset");
    let exact = dir.join(&want);
    if exact.is_file() {
        if let Ok(lp) = load(&exact) {
            return Some(lp);
        }
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case(&want))
        {
            if let Ok(lp) = load(&p) {
                return Some(lp);
            }
        }
    }
    None
}

fn load_anim_dep(
    pkg_path: &str,
    anim_dir: Option<&Path>,
    content_root: Option<&Path>,
    search: &[PathBuf],
) -> std::result::Result<LoadedPackage, unrealizer_core::ParseError> {
    if let Ok(lp) = load_relative(pkg_path, content_root) {
        return Ok(lp);
    }
    let leaf = pkg_path.rsplit('/').next().filter(|s| !s.is_empty());
    if !using_game() {
        if let (Some(dir), Some(name)) = (anim_dir, leaf) {
            if let Some(lp) = open_leaf_in_dir(dir, name) {
                return Ok(lp);
            }
        }
        for s in search {
            if s.is_file() {
                if let Some(name) = leaf {
                    if s.file_stem()
                        .and_then(|st| st.to_str())
                        .is_some_and(|st| st.eq_ignore_ascii_case(name))
                    {
                        if let Ok(lp) = load(s) {
                            return Ok(lp);
                        }
                    }
                }
                continue;
            }
            if s.is_dir() {
                if let Ok(lp) = load_relative(pkg_path, Some(s)) {
                    return Ok(lp);
                }
                if let Some(name) = leaf {
                    if let Some(lp) = open_leaf_in_dir(s, name) {
                        return Ok(lp);
                    }
                }
            }
        }
    }
    load_relative(pkg_path, content_root)
        .map_err(|e| unrealizer_core::ParseError::Unsupported(format!("{e:#}")))
}

#[allow(dead_code)]
pub(crate) fn load_anims_for_mesh(
    anims: &[PathBuf],
    target_skeleton: &IrSkeleton,
    content_root: Option<&Path>,
) -> Result<Vec<IrAnimSequence>> {
    load_anims_for_mesh_with_search(anims, target_skeleton, content_root, &[])
}

fn skeleton_key<'a>(dir: Option<&'a Path>, package: &str) -> (Option<&'a Path>, String) {
    (dir, package.to_ascii_lowercase())
}

pub(crate) fn load_anims_for_mesh_with_search(
    anims: &[PathBuf],
    target_skeleton: &IrSkeleton,
    content_root: Option<&Path>,
    search: &[PathBuf],
) -> Result<Vec<IrAnimSequence>> {
    let mut skel_cache = HashMap::new();
    let mut acl_db_cache: HashMap<String, Arc<ue45::acl::AclDatabase>> = HashMap::new();
    let mut out = Vec::with_capacity(anims.len());
    for anim_path in anims {
        let anim_pkg = load_anim_package(anim_path, content_root)
            .with_context(|| format!("failed to load animation {}", anim_path.display()))?;
        let anim_dir = anim_path.parent();
        let (export, _) = find(&anim_pkg, &["AnimSequence"])
            .with_context(|| format!("no AnimSequence export in {}", anim_pkg.path))?;
        let skel_path = ue45::anim::anim_skeleton_path(&anim_pkg.package, export, &anim_pkg.data)?;
        let source_skel = if let Some(sp) = skel_path {
            skel_cache
                .entry(skeleton_key(anim_dir, &sp))
                .or_insert_with(|| {
                    match load_anim_dep(&sp, anim_dir, content_root, search)
                        .map_err(anyhow::Error::from)
                        .and_then(|spkg| {
                            let (sexp, _) = find(&spkg, &["Skeleton"])
                                .with_context(|| format!("no Skeleton export in {}", spkg.path))?;
                            ue45::skeleton::read_skeleton(&spkg.package, sexp, &spkg.data)
                                .with_context(|| {
                                    format!("failed to read Skeleton from {}", spkg.path)
                                })
                        }) {
                        Ok(s) => Some(s),
                        Err(e) => {
                            eprintln!(
                                "  warning: could not load companion Skeleton {sp} for {} ({e:#}); matching bone indices directly",
                                anim_pkg.path
                            );
                            None
                        }
                    }
                })
                .clone()
        } else {
            None
        };
        let seq = ue45::anim::read_anim_sequence_with_db_cache(
            &anim_pkg.package,
            export,
            &anim_pkg.data,
            target_skeleton,
            source_skel.as_ref(),
            |pkg_path| load_anim_dep(pkg_path, anim_dir, content_root, search),
            &mut acl_db_cache,
        )
        .with_context(|| {
            format!(
                "failed to decode AnimSequence {} from {}",
                export.object_name, anim_pkg.path
            )
        })?;
        if seq.tracks.is_empty() {
            eprintln!(
                "  warning: animation {} matched 0 bones on the target skeleton and was skipped",
                seq.name
            );
            continue;
        }
        out.push(seq);
    }
    Ok(out)
}

/// Exports a cooked UE4/UE5 mesh to `<output_dir>/<Name>.gltf` + `.bin` + `textures/*.png`,
/// also searching `search` directories for materials, textures and companion
/// animation databases/settings.
pub(super) fn export_textured_gltf_with_search(
    source: &Path,
    asset: Option<&str>,
    anims: &[PathBuf],
    search: &[PathBuf],
    output_dir: &Path,
    json: bool,
    mut outputs: super::convert::Outputs<'_>,
) -> Result<()> {
    let loaded = load(source)?;
    let content_root = content_root_for(source);
    let (mesh, is_skeletal) = read_mesh_named(&loaded, asset)?;
    let mut resolved = resolve_materials_for(&loaded, &mesh, content_root.as_deref(), search);
    let mesh_name = mesh.name.clone();
    let safe_name = sanitize_stem(&mesh_name);
    let loaded_anims = if is_skeletal && !mesh.skeleton.bones.is_empty() && !anims.is_empty() {
        load_anims_for_mesh_with_search(anims, &mesh.skeleton, content_root.as_deref(), search)?
    } else if let (true, Some(root)) = (is_skeletal && anims.is_empty(), content_root.as_deref()) {
        // A loose mesh: the first animations its Content folder holds for
        // its skeleton.
        use unrealizer_core::convert::character::{
            load_ue45_content_animations, UE45_AUTO_ANIMATIONS,
        };
        let (found, total) = load_ue45_content_animations(
            &loaded,
            asset,
            root,
            &mesh.skeleton,
            None,
            UE45_AUTO_ANIMATIONS,
        );
        if total > found.len() {
            resolved.warnings.push(format!(
                "{} of {total} animations for this skeleton baked; name others with --anim",
                found.len()
            ));
        }
        found
    } else {
        if !anims.is_empty() {
            resolved
                .warnings
                .push("--anim ignored because target asset has no skeletal rig".to_string());
        }
        Vec::new()
    };

    std::fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create {}", output_dir.display()))?;

    let gltf_path = output_dir.join(format!("{safe_name}.gltf"));
    let bin_name = format!("{safe_name}.bin");
    super::claim_gltf(&mut outputs.guard, &gltf_path)?;
    outputs.claim_report()?;
    let slot_count = resolved.materials.len();
    let verts = mesh.vertices.len();
    let tris = mesh.indices.len() / 3;
    let bones = mesh.skeleton.bones.len();
    let anim_count = loaded_anims.len();
    let mut warnings = std::mem::take(&mut resolved.warnings);

    let (doc, tex_written, mut staged) = stage_textured_mesh_gltf(
        mesh,
        &loaded.path,
        resolved,
        loaded_anims,
        &bin_name,
        output_dir,
        &mut outputs.guard,
    )?;

    if let Some(warning) = doc.stats.skin_loss_message() {
        warnings.insert(0, warning);
    }

    outputs.stage_gltf_summary(&mut staged, source, &mesh_name, &gltf_path, &warnings)?;
    super::export_mesh::commit_gltf(staged, &gltf_path, &doc)?;
    let print_warnings = || {
        for w in warnings.iter().take(5) {
            eprintln!("  warning: {w}");
        }
    };
    if outputs.quiet {
        print_warnings();
        return Ok(());
    }
    if json {
        let out = serde_json::json!({
            "source": loaded.path,
            "target": "gltf",
            "asset": mesh_name,
            "status": "ok",
            "output": gltf_path.display().to_string(),
            "vertices": verts,
            "triangles": tris,
            "bones": bones,
            "animations": anim_count,
            "materials": slot_count,
            "textures_written": tex_written,
            "warnings": warnings,
        });
        serde_json::to_writer_pretty(std::io::stdout(), &out)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!("\nunrealizer convert --to gltf");
        println!("  output: {}", gltf_path.display());
        println!(
            "  {verts} vertices, {tris} triangles, {bones} bone(s), {anim_count} animation(s), {slot_count} material(s), {tex_written} texture(s)"
        );
        print_warnings();
    }
    Ok(())
}

/// Builds the direct UE4/UE5 glTF export and stages its slot texture PNGs.
pub(super) fn stage_textured_mesh_gltf(
    mesh: IrSkeletalMesh,
    pkg_path: &str,
    resolved: ResolvedMeshMaterials,
    animations: Vec<IrAnimSequence>,
    bin_uri: &str,
    out_dir: &Path,
    guard: &mut OutputGuard,
) -> Result<(gltf::GltfDocument, usize, StagedFiles)> {
    let pkg_name = Path::new(pkg_path)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&mesh.name)
        .to_string();
    let src = CharacterSource::Ue45Package {
        path: pkg_path.to_string(),
        package_name: pkg_name,
        object_name: Some(mesh.name.clone()),
    };
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    character.animations = animations;
    let mut closure = CharacterClosure::new(src, character);
    closure.materials = resolved.materials.into_iter().map(Some).collect();
    closure.textures = resolved.diffuse_textures;
    closure.normal_textures = resolved.normal_textures;
    closure.emissive_textures = resolved.emissive_textures;
    let texture_dir = "textures";
    let mesh = &closure.character.mesh;
    let doc = if mesh.skeleton.bones.is_empty() {
        gltf::export_resolved_level_with_maps(
            &mesh.name,
            std::slice::from_ref(mesh),
            &[],
            &[],
            &[],
            &closure.materials,
            &closure.textures,
            &closure.normal_textures,
            &closure.emissive_textures,
            bin_uri,
            texture_dir,
            mesh.meters_per_uu,
            gltf::default_scale_mode(),
        )
    } else {
        gltf::export_closure(&closure, bin_uri, texture_dir)
    }
    .context("failed to build glTF document")?;
    let (written, staged) = stage_slot_textures(
        guard,
        &out_dir.join(texture_dir),
        closure.materials.len(),
        &closure.textures,
        &closure.normal_textures,
        &closure.emissive_textures,
    )?;
    Ok((doc, written, staged))
}

/// The named texture export, or the package's first Texture2D/TextureCube/Texture2DArray.
pub fn read_texture(p: &LoadedPackage, name: Option<&str>) -> Result<IrTexture> {
    let export = match name {
        Some(n) => p
            .package
            .exports
            .iter()
            .enumerate()
            .find(|(i, e)| e.object_name.eq_ignore_ascii_case(n) || i.to_string() == n)
            .map(|(_, e)| e)
            .with_context(|| format!("no export {n:?} in {}", p.path))?,
        None => {
            find(
                p,
                &[
                    "Texture2D",
                    "TextureCube",
                    "TextureCubeArray",
                    "Texture2DArray",
                ],
            )
            .context("no Texture2D, TextureCube, or Texture2DArray in this package")?
            .0
        }
    };
    p.read_texture(export).with_context(|| {
        format!(
            "failed to decode texture {} from {}",
            export.object_name, p.path
        )
    })
}

fn collect_landscapes(
    level: &mut ue45::level::LevelPlacements,
    map: &LoadedPackage,
    load_heightmap: impl Fn(&str) -> Result<LoadedPackage>,
) -> Vec<IrSkeletalMesh> {
    let mut meshes = Vec::new();
    for tile in &level.landscapes {
        match landscape_mesh(tile, map, &load_heightmap) {
            Ok(mesh) => meshes.push(mesh),
            Err(e) => level.skipped.push(format!("{}: {e:#}", tile.name)),
        }
    }
    meshes
}

fn landscape_mesh(
    tile: &ue45::level::LandscapeTile,
    map: &LoadedPackage,
    load_heightmap: impl FnOnce(&str) -> Result<LoadedPackage>,
) -> Result<IrSkeletalMesh> {
    let tex = if let Some(i) = tile.heightmap_export {
        let export = map
            .package
            .exports
            .get(i)
            .context("missing heightmap export")?;
        map.read_texture(export)
            .context("could not decode heightmap")?
    } else if let Some((path, name)) = &tile.heightmap_package {
        let loaded =
            load_heightmap(path).with_context(|| format!("could not load heightmap {path}"))?;
        read_texture(&loaded, Some(name))?
    } else {
        bail!("missing heightmap reference");
    };
    ue45::level::build_landscape_mesh(tile, &tex).context("could not build landscape mesh")
}

/// `convert <x.umap> --to gltf`: the level's placed static/instanced/skeletal
/// meshes, landscape heightmaps, and lights as one glTF scene, plus `map.json`
/// listing every placement and what was missing.
pub fn convert_map(source: &Path, output: &Path) -> Result<()> {
    convert_map_with_search(
        source,
        output,
        &[],
        false,
        super::convert::Outputs::new(source, None)?,
    )
}

pub(super) fn convert_map_with_search(
    source: &Path,
    output: &Path,
    search: &[PathBuf],
    json: bool,
    mut outputs: super::convert::Outputs<'_>,
) -> Result<()> {
    use unrealizer_core::assets::ue45::level::{external_actor_files_on_disk, read_level};
    let map = load(source)?;
    let mut level =
        read_level(&map.package, &map.data).context("failed to read the map's placements")?;
    let mut loaded_from_archive = false;
    if let Some(g) = game()? {
        let pkgs = g.external_actor_packages(&map.path);
        if !pkgs.is_empty() {
            loaded_from_archive = true;
            for ext_path in pkgs {
                match g.load_package(ext_path) {
                    Ok(ext) => match read_level(&ext.package, &ext.data) {
                        Ok(sub) => level.extend(sub, Some((ext_path, &ext.package))),
                        Err(e) => level.skipped.push(format!("{ext_path}: {e}")),
                    },
                    Err(e) => level.skipped.push(format!("{ext_path}: {e}")),
                }
            }
        }
    }
    if !loaded_from_archive && source.is_file() {
        for ext_file in external_actor_files_on_disk(source) {
            let label = ext_file.display().to_string();
            match LoadedPackage::open(&ext_file) {
                Ok(ext) => match read_level(&ext.package, &ext.data) {
                    Ok(sub) => level.extend(sub, Some((&label, &ext.package))),
                    Err(e) => level.skipped.push(format!("{label}: {e}")),
                },
                Err(e) => level.skipped.push(format!("{label}: {e}")),
            }
        }
    }
    let name = source
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Map")
        .to_string();
    // Disk maps: /Game/X -> <...>/Content/X.uasset
    let content_root = content_root_for(source);
    let mut meshes = Vec::new();
    let mut slot_materials: Vec<Option<IrMaterial>> = Vec::new();
    let mut slot_textures: Vec<Option<IrTexture>> = Vec::new();
    let mut slot_normals: Vec<Option<IrTexture>> = Vec::new();
    let mut slot_emissive: Vec<Option<IrTexture>> = Vec::new();
    fn mip0_hash(tex: Option<&IrTexture>) -> Option<(u32, u32, u64)> {
        let t = tex?;
        let m = t.mips.first()?;
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in &m.pixels {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        Some((t.width, t.height, h))
    }
    #[derive(Hash, PartialEq, Eq)]
    struct SlotKey {
        name: String,
        source_name: String,
        base_map: Option<String>,
        norm_map: Option<String>,
        emissive_map: Option<String>,
        opacity_map: Option<String>,
        base_color_tint: [u32; 4],
        emissive_color: [u32; 4],
        roughness: u32,
        metallic: u32,
        blend: u8,
        two_sided: bool,
        opacity_mask: bool,
        unlit: bool,
        diff_hash: Option<(u32, u32, u64)>,
        norm_hash: Option<(u32, u32, u64)>,
        emissive_hash: Option<(u32, u32, u64)>,
    }
    let mut mat_slot_dedup: HashMap<SlotKey, usize> = HashMap::new();
    let mut mat_cache = MaterialCache::default();
    let mut index: HashMap<(String, String), Option<usize>> = Default::default();
    let mut missing = Vec::new();
    let mut actors = Vec::new();

    let load_dep = |path: &str| load_dependency(path, content_root.as_deref(), search);
    let world_meshes = collect_landscapes(&mut level, &map, |path| {
        if source.is_file() && Path::new(path).is_file() {
            Ok(LoadedPackage::open(Path::new(path))?)
        } else {
            load_dep(path)
        }
    });

    for p in &level.placements {
        let key = (
            p.mesh_package.to_ascii_lowercase(),
            p.mesh_name.to_ascii_lowercase(),
        );
        let slot = *index.entry(key).or_insert_with(|| {
            let loaded = load_dep(&p.mesh_package);
            let mesh_name = (!p.mesh_name.is_empty()).then_some(p.mesh_name.as_str());
            match loaded.and_then(|l| {
                match mesh_name {
                    Some(name) => read_mesh_named(&l, Some(name)),
                    None => read_mesh(&l).map(|m| (m, false)),
                }
                .map(|(m, _)| (l, m))
            }) {
                Ok((l, mut m)) => {
                    let mut res = if using_game() || content_root.is_some() || !search.is_empty() {
                        resolve_mesh_materials_cached(&l, &m, &mut mat_cache, &mut |pkg_path| {
                            load_dep(pkg_path).map_err(|e| {
                                unrealizer_core::ParseError::Unsupported(format!("{e:#}"))
                            })
                        })
                    } else {
                        ResolvedMeshMaterials::default()
                    };
                    let needed = m
                        .sections
                        .iter()
                        .filter_map(|s| usize::try_from(s.material_index).ok())
                        .max()
                        .map_or(0, |idx| idx + 1)
                        .max(res.materials.len());
                    while res.materials.len() < needed {
                        res.materials
                            .push(IrMaterial::new(format!("Slot{}", res.materials.len())));
                        res.diffuse_textures.push(None);
                        res.normal_textures.push(None);
                        res.emissive_textures.push(None);
                    }
                    let mut slot_remap = Vec::with_capacity(res.materials.len());
                    for (((mat, dtex), ntex), etex) in res
                        .materials
                        .into_iter()
                        .zip(res.diffuse_textures)
                        .zip(res.normal_textures)
                        .zip(res.emissive_textures)
                    {
                        let key = SlotKey {
                            name: mat.name.clone(),
                            source_name: mat.source_name.clone(),
                            base_map: mat.base_color_map.clone(),
                            norm_map: mat.normal_map.clone(),
                            emissive_map: mat.emissive_map.clone(),
                            opacity_map: mat.opacity_map.clone(),
                            base_color_tint: mat.base_color_tint.map(f32::to_bits),
                            emissive_color: mat.emissive_color.map(f32::to_bits),
                            roughness: mat.roughness.to_bits(),
                            metallic: mat.metallic.to_bits(),
                            blend: mat.blend_mode as u8,
                            two_sided: mat.two_sided,
                            opacity_mask: mat.opacity_mask,
                            unlit: mat.unlit,
                            diff_hash: mip0_hash(dtex.as_ref()),
                            norm_hash: mip0_hash(ntex.as_ref()),
                            emissive_hash: mip0_hash(etex.as_ref()),
                        };
                        let global_idx = *mat_slot_dedup.entry(key).or_insert_with(|| {
                            let idx = slot_materials.len();
                            slot_materials.push(Some(mat));
                            slot_textures.push(dtex);
                            slot_normals.push(ntex);
                            slot_emissive.push(etex);
                            idx
                        });
                        slot_remap.push(global_idx);
                    }
                    for s in &mut m.sections {
                        if let Ok(local_idx) = usize::try_from(s.material_index) {
                            if let Some(&global_idx) = slot_remap.get(local_idx) {
                                s.material_index = global_idx as i32;
                            }
                        }
                    }
                    meshes.push(m);
                    Some(meshes.len() - 1)
                }
                Err(e) => {
                    missing.push(format!("{}: {e:#}", p.mesh_package));
                    None
                }
            }
        });
        if !p.actor.hidden && slot.is_some() {
            actors.push((p.actor.clone(), slot));
        }
    }
    std::fs::create_dir_all(output)
        .with_context(|| format!("failed to create {}", output.display()))?;
    let gltf_path = output.join(format!("{name}.gltf"));
    let map_path = output.join("map.json");
    super::claim_gltf(&mut outputs.guard, &gltf_path)?;
    outputs.guard.export(&map_path)?;
    outputs.claim_report()?;
    let bin = format!("{name}.bin");
    let meters_per_uu = world_meshes
        .first()
        .or_else(|| meshes.first())
        .map_or(METERS_PER_UU_UE45, |m| m.meters_per_uu);
    let doc = gltf::export_resolved_level_with_maps(
        &name,
        &world_meshes,
        &meshes,
        &actors,
        &level.lights,
        &slot_materials,
        &slot_textures,
        &slot_normals,
        &slot_emissive,
        &bin,
        "textures",
        meters_per_uu,
        gltf::default_scale_mode(),
    )
    .context("failed to build glTF document")?;
    let warnings: Vec<_> = doc.stats.skin_loss_message().into_iter().collect();
    let (tex_written, mut staged) = stage_slot_textures(
        &mut outputs.guard,
        &output.join("textures"),
        slot_materials.len(),
        &slot_textures,
        &slot_normals,
        &slot_emissive,
    )?;
    let report = serde_json::json!({
        "map": map.path,
        "placed": actors.len(),
        "meshes": meshes.len(),
        "landscapes": world_meshes.len(),
        "lights": level.lights.len(),
        "materials": slot_materials.len(),
        "textures_written": tex_written,
        "placements": level.placements.iter().map(|p| serde_json::json!({
            "actor": p.actor.name,
            "mesh": format!("{}.{}", p.mesh_package, p.mesh_name),
            "location": p.actor.location,
            "rotation_degrees": p.actor.rotation.map(|r| r as f32 * 360.0 / 65536.0),
            "scale": p.actor.draw_scale3d,
        })).collect::<Vec<_>>(),
        "missing_meshes": missing,
        "skipped": level.skipped,
    });
    staged
        .stage(&map_path, &serde_json::to_vec_pretty(&report)?)
        .with_context(|| format!("failed to write {}", map_path.display()))?;
    let mut summary =
        outputs.stage_gltf_summary(&mut staged, source, &name, &gltf_path, &warnings)?;
    super::export_mesh::commit_gltf(staged, &gltf_path, &doc)?;
    if outputs.quiet {
        // The caller prints the result; the hint below still helps.
    } else if json {
        summary["placed"] = actors.len().into();
        summary["meshes"] = meshes.len().into();
        summary["landscapes"] = world_meshes.len().into();
        summary["skipped"] = level.skipped.len().into();
        summary["missing_meshes"] = missing.len().into();
        serde_json::to_writer_pretty(std::io::stdout(), &summary)?;
        std::io::stdout().write_all(b"\n")?;
    } else {
        println!(
            "Exported {}: {} of {} placements with {} meshes, {} landscape(s), {} light(s), {} material(s), {} texture(s) ({} meshes missing, {} components skipped)",
            gltf_path.display(),
            actors.len(),
            level.placements.len(),
            meshes.len(),
            world_meshes.len(),
            level.lights.len(),
            slot_materials.len(),
            tex_written,
            missing.len(),
            level.skipped.len()
        );
    }
    for warning in &warnings {
        eprintln!("  warning: {warning}");
    }
    if !missing.is_empty() && !using_game() {
        eprintln!(
            "  Meshes live in the game's archives: add --game <Content/Paks folder> to place them."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::convert::Outputs;
    use super::*;

    fn minimal_ue3_v868_package() -> Vec<u8> {
        let mut w = Vec::new();
        w.extend_from_slice(&0x9E2A_83C1u32.to_le_bytes()); // PACKAGE_FILE_TAG
        w.extend_from_slice(&868u32.to_le_bytes()); // UDK version
        w.extend_from_slice(&49i32.to_le_bytes()); // HeadersSize
        w.extend_from_slice(&5i32.to_le_bytes()); // FolderName len
        w.extend_from_slice(b"None\0");
        w.extend_from_slice(&0u32.to_le_bytes()); // PackageFlags
        for _ in 0..3 {
            w.extend_from_slice(&0i32.to_le_bytes()); // count = 0
            w.extend_from_slice(&49i32.to_le_bytes()); // offset
        }
        w
    }

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn reserve(label: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};

            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir()
                    .join(format!("unrealizer-{label}-{}-{id}", std::process::id()));
                match std::fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(err) => panic!("cannot reserve test folder: {err}"),
                }
            }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn textured_mesh_gltf_writes_each_resolved_texture_to_its_bound_uri() {
        use unrealizer_core::ir::{IrBone, IrInfluence, IrMeshSection, IrTextureMip, IrVertex};

        let dir = TempDirGuard::reserve("mesh-slot-png");
        let texture = |red| {
            let mut tex = IrTexture::new("Shared Map");
            tex.push_mip(IrTextureMip::new(1, 1, vec![red, 0, 0, 255]).unwrap())
                .unwrap();
            tex
        };
        let diffuse = texture(10);
        let normal = texture(20);
        let emissive = texture(30);
        for (skinned, unlit) in [(false, false), (false, true), (true, false), (true, true)] {
            let output = dir.0.join(format!("skin-{skinned}-unlit-{unlit}"));
            let mut mesh = IrSkeletalMesh::new("Sign");
            mesh.vertices = vec![
                IrVertex::new([0., 0., 0.], [0., 0.]),
                IrVertex::new([1., 0., 0.], [1., 0.]),
                IrVertex::new([0., 1., 0.], [0., 1.]),
            ];
            mesh.indices = vec![0, 1, 2];
            mesh.sections.push(IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            });
            if skinned {
                for bone in 0..5 {
                    mesh.skeleton
                        .add_bone(IrBone::new(format!("Joint{bone}"), -1));
                    for vertex in &mut mesh.vertices {
                        vertex.influences.push(IrInfluence { bone, weight: 0.2 });
                    }
                }
            }
            let mut material = IrMaterial::new("Sign");
            material.unlit = unlit;
            material.emissive_map = Some(emissive.name.clone());
            material.emissive_color = [1.0, 0.5, 0.25, 1.0];
            let resolved = || ResolvedMeshMaterials {
                materials: vec![material.clone()],
                diffuse_textures: vec![Some(diffuse.clone())],
                normal_textures: vec![Some(normal.clone())],
                emissive_textures: vec![Some(emissive.clone())],
                warnings: Vec::new(),
            };
            let (doc, written, staged) = stage_textured_mesh_gltf(
                mesh.clone(),
                "Sign.uasset",
                resolved(),
                Vec::new(),
                "sign.bin",
                &output,
                &mut OutputGuard::default(),
            )
            .unwrap();
            assert_eq!(written, 3);
            super::super::export_mesh::commit_gltf(staged, &output.join("sign.gltf"), &doc)
                .unwrap();
            let json: serde_json::Value = serde_json::from_str(&doc.json).unwrap();
            assert_eq!(json["skins"].as_array().is_some(), skinned);
            assert_eq!(json["meshes"][0]["primitives"][0]["material"], 0);
            let material = &json["materials"][0];
            let original_glow = if unlit {
                let source = &material["extras"]["unrealizerUnlit"];
                assert_eq!(source["glowRgb"], serde_json::json!([1.0, 0.5, 0.25]));
                let index = material["emissiveTexture"]["index"].as_u64().unwrap() as usize;
                let image = json["textures"][index]["source"].as_u64().unwrap() as usize;
                let view = json["images"][image]["bufferView"].as_u64().unwrap() as usize;
                let view = &json["bufferViews"][view];
                let offset = view["byteOffset"].as_u64().unwrap() as usize;
                let len = view["byteLength"].as_u64().unwrap() as usize;
                let bin = std::fs::read(output.join("sign.bin")).unwrap();
                assert_eq!(&bin[offset..offset + len], &doc.bin[offset..offset + len]);
                assert_eq!(json["images"][image]["mimeType"], "image/png");
                serde_json::json!({"index": source["glowTexture"]})
            } else {
                assert_eq!(
                    material["emissiveFactor"],
                    serde_json::json!([1.0, 0.5, 0.25])
                );
                material["emissiveTexture"].clone()
            };
            let texture_uri = |binding: &serde_json::Value| {
                let index = binding["index"].as_u64().unwrap() as usize;
                let source = json["textures"][index]["source"].as_u64().unwrap() as usize;
                json["images"][source]["uri"].as_str().unwrap()
            };
            for (binding, texture) in [
                (
                    &material["pbrMetallicRoughness"]["baseColorTexture"],
                    &diffuse,
                ),
                (&material["normalTexture"], &normal),
                (&original_glow, &emissive),
            ] {
                let uri = texture_uri(binding);
                assert_eq!(
                    std::fs::read(output.join(uri)).unwrap(),
                    encode_texture_png(texture).unwrap(),
                    "{uri}",
                );
            }

            let protected = output.join(texture_uri(&original_glow));
            std::fs::write(&protected, b"previous export").unwrap();
            let blocked = output.join("blocked.gltf");
            std::fs::write(&blocked, b"previous document").unwrap();
            std::fs::create_dir(output.join("blocked.bin")).unwrap();
            let (blocked_doc, _, staged) = stage_textured_mesh_gltf(
                mesh.clone(),
                "Sign.uasset",
                resolved(),
                Vec::new(),
                "blocked.bin",
                &output,
                &mut OutputGuard::default(),
            )
            .unwrap();
            assert!(
                super::super::export_mesh::commit_gltf(staged, &blocked, &blocked_doc).is_err()
            );
            assert_eq!(std::fs::read(&blocked).unwrap(), b"previous document");
            assert_eq!(std::fs::read(&protected).unwrap(), b"previous export");

            if skinned {
                let reports = output.join("report.json");
                let source = Path::new("Sign.uasset");
                let warnings = [doc.stats.skin_loss_message().unwrap()];
                let mut staged = StagedFiles::for_test().unwrap();
                Outputs::new(source, Some(&reports))
                    .unwrap()
                    .stage_gltf_summary(
                        &mut staged,
                        source,
                        "Sign",
                        &output.join("sign.gltf"),
                        &warnings,
                    )
                    .unwrap();
                staged.commit().unwrap();
                let value: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&reports).unwrap()).unwrap();
                assert_eq!(value["warnings"][0], warnings[0]);

                mesh.vertices[0].influences[0].bone = 5;
                let error = stage_textured_mesh_gltf(
                    mesh,
                    "Sign.uasset",
                    resolved(),
                    Vec::new(),
                    "sign.bin",
                    &output,
                    &mut OutputGuard::default(),
                )
                .unwrap_err();
                assert!(format!("{error:#}").contains("out-of-range joint 5"));
                assert_eq!(
                    std::fs::read(&protected).unwrap().as_slice(),
                    b"previous export"
                );
            }
            let error = stage_slot_textures(
                &mut OutputGuard::new([&protected]),
                &output.join("textures"),
                1,
                &[Some(diffuse.clone())],
                &[Some(normal.clone())],
                &[Some(emissive.clone())],
            )
            .unwrap_err();
            assert!(error.to_string().contains("refusing to overwrite"));
        }
    }

    #[test]
    fn relative_content_root_is_absolute() {
        let root = content_root_for(Path::new("Content/Meshes/Hero.uasset")).unwrap();
        assert_eq!(root, std::env::current_dir().unwrap().join("Content"));
    }

    #[test]
    fn skeleton_cache_separates_sibling_directories() {
        for order in [["A", "B"], ["B", "A"]] {
            let mut cache = HashMap::new();
            for dir in order {
                cache
                    .entry(skeleton_key(Some(Path::new(dir)), "/Game/Rig"))
                    .or_insert_with(|| (dir == "B").then_some([1, 0]));
            }
            assert_eq!(
                cache[&skeleton_key(Some(Path::new("A")), "/game/rig")],
                None
            );
            assert_eq!(
                cache[&skeleton_key(Some(Path::new("B")), "/game/rig")],
                Some([1, 0])
            );
        }
    }

    #[test]
    fn map_dependency_uses_search_root_after_content() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-map-search-{}", std::process::id()));
        let _guard = TempDirGuard(dir.clone());
        let root = dir.join("Content");
        std::fs::create_dir_all(root.join("Props")).unwrap();
        let path = root.join("Props/Box.uasset");
        std::fs::write(
            &path,
            unrealizer_core::package::fixtures::minimal_ue4_5_package(
                -7,
                522,
                0,
                "StaticMesh",
                "Box",
            ),
        )
        .unwrap();
        assert!(load_dependency("/Game/Props/Box", None, &[]).is_err());
        let found = load_dependency("/Game/Props/Box", None, &[root]).unwrap();
        assert_eq!(found.package.exports[0].object_name, "Box");
    }

    #[test]
    fn landscape_failure_records_tile_and_reason() {
        use ue45::level::{LandscapeTile, LevelPlacements};
        let dir = std::env::temp_dir().join(format!("unrealizer-map-tile-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());
        let path = dir.join("City.umap");
        std::fs::write(
            &path,
            unrealizer_core::package::fixtures::minimal_ue4_5_package(
                -7,
                522,
                0,
                "Level",
                "PersistentLevel",
            ),
        )
        .unwrap();
        let map = load(&path).unwrap();
        let mut level = LevelPlacements::default();
        level.landscapes.push(LandscapeTile {
            name: "Hill".into(),
            world_axes: [[0.; 3]; 3],
            world_origin: [0.; 3],
            subsection_size_quads: 1,
            num_subsections: 1,
            heightmap_scale_bias: [0.; 4],
            heightmap_export: None,
            heightmap_package: Some(("/Game/H".into(), "H".into())),
        });
        assert!(collect_landscapes(&mut level, &map, |_| bail!("missing bytes")).is_empty());
        assert_eq!(level.skipped.len(), 1);
        assert!(level.skipped[0].contains("Hill") && level.skipped[0].contains("missing bytes"));
    }

    #[test]
    fn udk_ue3_umap_is_not_treated_as_ue45() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-umap-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let ue3_umap = dir.join("Template_Afternoon.umap");
        std::fs::write(&ue3_umap, minimal_ue3_v868_package()).unwrap();
        assert!(
            !is_ue45_umap(&ue3_umap),
            "UE3 v868 .umap routes to legacy loader"
        );

        // Even an 8-byte truncated/corrupt UE3 header stays on the legacy path.
        let corrupt_ue3 = dir.join("Corrupt_UE3.umap");
        std::fs::write(&corrupt_ue3, &minimal_ue3_v868_package()[..8]).unwrap();
        assert!(!is_ue45_umap(&corrupt_ue3));

        // Valid UE4 header: PACKAGE_FILE_TAG + LegacyFileVersion = -7.
        let ue4_umap = dir.join("Example_Map.umap");
        let mut ue4_head = Vec::new();
        ue4_head.extend_from_slice(&unrealizer_core::package::PACKAGE_FILE_TAG.to_le_bytes());
        ue4_head.extend_from_slice(&(-7i32).to_le_bytes());
        std::fs::write(&ue4_umap, ue4_head).unwrap();
        assert!(is_ue45_umap(&ue4_umap), "UE4 .umap routes to ue45 loader");
        assert!(!is_ue45_umap(&dir.join("ExampleMap.udk")));
    }

    #[test]
    fn load_anim_dep_resolves_companion_assets_from_search_dirs() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-anim-dep-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let anim_dir = dir.join("Anims");
        let search_flat = dir.join("SearchFlat");
        let search_nested = dir.join("SearchNested");
        std::fs::create_dir_all(&anim_dir).unwrap();
        std::fs::create_dir_all(&search_flat).unwrap();
        std::fs::create_dir_all(search_nested.join("Shared/Rigs")).unwrap();
        let _guard = TempDirGuard(dir.clone());

        let flat_skel = search_flat.join("FlatCompanion_Skeleton.uasset");
        std::fs::write(&flat_skel, minimal_ue3_v868_package()).unwrap();
        let nested_skel = search_nested.join("Shared/Rigs/Nested_Skeleton.uasset");
        std::fs::write(&nested_skel, minimal_ue3_v868_package()).unwrap();

        let search = vec![search_flat.clone(), search_nested.clone()];
        let loaded_flat = load_anim_dep(
            "/Game/Characters/FlatCompanion_Skeleton",
            Some(&anim_dir),
            None,
            &search,
        )
        .expect("leaf match in --search dir should resolve companion Skeleton");
        assert!(loaded_flat.path.ends_with("FlatCompanion_Skeleton.uasset"));

        let loaded_nested = load_anim_dep(
            "/Game/Shared/Rigs/Nested_Skeleton",
            Some(&anim_dir),
            None,
            &search,
        )
        .expect("relative /Game path under --search dir should resolve");
        assert!(loaded_nested.path.ends_with("Nested_Skeleton.uasset"));

        assert!(
            load_anim_dep("/Game/Missing/NoSuchAsset", Some(&anim_dir), None, &search).is_err(),
            "missing companion asset should return Err"
        );
    }
}
