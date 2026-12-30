// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Export the active 3D viewport scene (preserving live material/texture edits
//! and animated pose) or quick-export an asset directly from the Content Browser.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context};
use glam::{Mat3, Mat4, Vec3};
use unrealizer_core::export::encode_texture_png;
use unrealizer_core::export::gltf::{
    export_mesh_with_pbr_maps, sanitize_file_stem, TextureFileAllocator,
};
use unrealizer_core::ir::material::IrMaterial;
use unrealizer_core::ir::{
    IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrTexture, IrTextureMip, IrVertex,
};

use crate::loaders::{self, LoadedAsset, PackageEntry};
use crate::saved::{Saved, NEXT_GLTF, NEXT_SOUND, NEXT_TEXTURE};
use crate::scene::{Scene, ViewImage, ViewMaterial};

/// Result summary returned after exporting a viewport [`Scene`] to glTF 2.0.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneExportSummary {
    pub dir: PathBuf,
    pub gltf_path: PathBuf,
    pub bin_path: PathBuf,
    pub texture_count: usize,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub material_count: usize,
}

fn view_image_to_ir_unique(
    img: &ViewImage,
    slot_tag: &str,
    seen_images: &mut std::collections::HashMap<String, (u32, u32, Vec<u8>)>,
) -> Option<IrTexture> {
    let expected = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|n| n.checked_mul(4))?;
    if img.width == 0 || img.height == 0 || img.pixels.len() != expected {
        return None;
    }
    let mut name = img.name.clone();
    if let Some((w, h, px)) = seen_images.get(&name) {
        if *w != img.width || *h != img.height || px.as_slice() != img.pixels.as_slice() {
            name = format!("{}_{}", img.name, slot_tag);
            let mut n = 1usize;
            while let Some((ew, eh, epx)) = seen_images.get(&name) {
                if *ew == img.width && *eh == img.height && epx.as_slice() == img.pixels.as_slice()
                {
                    break;
                }
                name = format!("{}_{}_{}", img.name, slot_tag, n);
                n += 1;
            }
        }
    }
    seen_images
        .entry(name.clone())
        .or_insert_with(|| (img.width, img.height, img.pixels.clone()));
    let mip = IrTextureMip::new(img.width, img.height, img.pixels.clone()).ok()?;
    let mut tex = IrTexture::new(name);
    tex.push_mip(mip).ok()?;
    Some(tex)
}

fn view_material_to_ir(
    mat: &ViewMaterial,
    diffuse: &Option<IrTexture>,
    normal: &Option<IrTexture>,
    emissive: &Option<IrTexture>,
) -> IrMaterial {
    let mut ir = IrMaterial::new(mat.name.clone());
    ir.blend_mode = mat.blend_mode;
    ir.base_color_tint = mat.base_color;
    ir.base_color_map = diffuse.as_ref().map(|t| t.name.clone());
    ir.roughness = mat.surface.roughness;
    ir.metallic = mat.surface.metallic;
    ir.normal_map = normal.as_ref().map(|t| t.name.clone());
    ir.emissive_color = [
        mat.surface.emissive[0],
        mat.surface.emissive[1],
        mat.surface.emissive[2],
        1.0,
    ];
    ir.emissive_map = emissive.as_ref().map(|t| t.name.clone());
    ir.two_sided = !(mat.one_sided || mat.surface.single_sided);
    ir.alpha_cutoff = mat.alpha_cutoff;
    ir.unlit = mat.unlit;
    ir
}

/// Export all visible, non-backdrop models in `scene` to `<out_dir>/<stem>.gltf`
/// (with `.bin` and `textures/*.png`), baking active poses, model transforms,
/// and all viewer material/texture overrides.
pub fn export_scene_gltf(
    scene: &Scene,
    out_dir: &Path,
    name_override: Option<&str>,
) -> anyhow::Result<SceneExportSummary> {
    let models: Vec<_> = scene
        .models()
        .iter()
        .filter(|m| m.visible && !m.backdrop && !m.mesh.positions.is_empty())
        .collect();
    if models.is_empty() {
        bail!("nothing visible in viewport to export");
    }

    let raw_name = name_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| models[0].mesh.name.as_str());
    let stem = sanitize_file_stem(raw_name, "model");

    let mut ir_mesh = IrSkeletalMesh::new(raw_name);
    // One size for the whole file, so models keep their places.
    ir_mesh.meters_per_uu = models[0].mesh.meters_per_unit;
    let mut slot_materials: Vec<Option<IrMaterial>> = Vec::new();
    let mut slot_textures: Vec<Option<IrTexture>> = Vec::new();
    let mut slot_normals: Vec<Option<IrTexture>> = Vec::new();
    let mut slot_emissive: Vec<Option<IrTexture>> = Vec::new();
    let mut slot_metal_rough: Vec<Option<IrTexture>> = Vec::new();
    let mut seen_images: std::collections::HashMap<String, (u32, u32, Vec<u8>)> =
        std::collections::HashMap::new();

    for model in models {
        let mesh = &model.mesh;
        let base_vert = ir_mesh.vertices.len() as u32;
        let base_slot = slot_materials.len();

        let (src_positions, src_normals) = match &model.pose {
            Some(pose)
                if pose.positions.len() == mesh.positions.len()
                    && pose.normals.len() == mesh.positions.len() =>
            {
                (&pose.positions[..], &pose.normals[..])
            }
            Some(_) => {
                tracing::warn!(
                    "Pose vertex count mismatch for {}; exporting bind pose instead",
                    mesh.name
                );
                (&mesh.positions[..], &mesh.normals[..])
            }
            None => (&mesh.positions[..], &mesh.normals[..]),
        };

        let is_identity = model.transform == Mat4::IDENTITY;
        let lin = Mat3::from_mat4(model.transform);
        let det = lin.determinant();
        let normal_mat = if det.abs() > 1e-6 {
            lin.inverse().transpose()
        } else {
            lin
        };
        let flip_winding = !is_identity && det < 0.0;

        for (i, &raw_p) in src_positions.iter().enumerate() {
            let raw_n = src_normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
            let uv = mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
            let (position, normal) = if is_identity {
                (raw_p, raw_n)
            } else {
                let p = model.transform.transform_point3(Vec3::from(raw_p));
                let n = normal_mat.mul_vec3(Vec3::from(raw_n)).normalize_or_zero();
                (
                    p.to_array(),
                    if n.length_squared() > 0.0 {
                        n.to_array()
                    } else {
                        [0.0, 0.0, 1.0]
                    },
                )
            };
            let mut v = IrVertex::new(position, uv);
            v.normal = normal;
            ir_mesh.vertices.push(v);
        }

        let start_idx = ir_mesh.indices.len() as u32;
        if flip_winding {
            let (tris, rem) = mesh.indices.as_chunks::<3>();
            for tri in tris {
                ir_mesh.indices.push(base_vert + tri[0]);
                ir_mesh.indices.push(base_vert + tri[2]);
                ir_mesh.indices.push(base_vert + tri[1]);
            }
            for r in rem {
                ir_mesh.indices.push(base_vert + *r);
            }
        } else {
            ir_mesh
                .indices
                .extend(mesh.indices.iter().map(|&idx| base_vert + idx));
        }

        let model_slots = mesh.materials.len().max(1);
        for slot_i in 0..model_slots {
            if let Some(mat) = mesh.materials.get(slot_i) {
                let global_slot = base_slot + slot_i;
                let diff = mat.texture.as_deref().and_then(|img| {
                    view_image_to_ir_unique(img, &format!("s{global_slot}"), &mut seen_images)
                });
                let norm = mat.normal_map.as_deref().and_then(|img| {
                    view_image_to_ir_unique(img, &format!("s{global_slot}_n"), &mut seen_images)
                });
                let emis = mat.surface.emissive_map.as_deref().and_then(|img| {
                    view_image_to_ir_unique(img, &format!("s{global_slot}_e"), &mut seen_images)
                });
                let metal_rough = mat.surface.metal_rough_map.as_deref().and_then(|img| {
                    let mut tex = view_image_to_ir_unique(
                        img,
                        &format!("s{global_slot}_mr"),
                        &mut seen_images,
                    )?;
                    tex.srgb = false;
                    Some(tex)
                });
                let ir_mat = view_material_to_ir(mat, &diff, &norm, &emis);
                slot_materials.push(Some(ir_mat));
                slot_textures.push(diff);
                slot_normals.push(norm);
                slot_emissive.push(emis);
                slot_metal_rough.push(metal_rough);
            } else {
                slot_materials.push(None);
                slot_textures.push(None);
                slot_normals.push(None);
                slot_emissive.push(None);
                slot_metal_rough.push(None);
            }
            ir_mesh.materials.push(IrMeshMaterial::default());
        }

        if mesh.sections.is_empty() && !mesh.indices.is_empty() {
            ir_mesh.sections.push(IrMeshSection {
                material_index: base_slot as i32,
                first_index: start_idx,
                index_count: ir_mesh.indices.len() as u32 - start_idx,
            });
        } else {
            for sec in &mesh.sections {
                let local_slot = sec.material.min(model_slots - 1);
                ir_mesh.sections.push(IrMeshSection {
                    material_index: (base_slot + local_slot) as i32,
                    first_index: start_idx + sec.first_index,
                    index_count: sec.index_count,
                });
            }
        }
    }

    let bin_name = format!("{stem}.bin");
    let doc = export_mesh_with_pbr_maps(
        &ir_mesh,
        &slot_materials,
        &slot_textures,
        &slot_normals,
        &slot_emissive,
        &slot_metal_rough,
        &bin_name,
        "textures",
    )
    .map_err(|e| anyhow!("glTF export failed: {e}"))?;

    std::fs::create_dir_all(out_dir)
        .with_context(|| format!("create export folder {}", out_dir.display()))?;
    let gltf_path = out_dir.join(format!("{stem}.gltf"));
    let bin_path = out_dir.join(&bin_name);
    #[cfg(not(test))]
    let mut files = unrealizer_core::files::StagedFiles::default();
    #[cfg(test)]
    let mut files = unrealizer_core::files::StagedFiles::for_test()?;
    files
        .stage(&bin_path, &doc.bin)
        .with_context(|| format!("write {}", bin_path.display()))?;

    let tex_files = TextureFileAllocator::new().alloc_slot_pbr_maps(
        slot_materials.len(),
        &slot_textures,
        &slot_normals,
        &slot_emissive,
        &slot_metal_rough,
    );
    let texture_count = tex_files.len();
    if texture_count > 0 {
        let tex_dir = out_dir.join("textures");
        std::fs::create_dir_all(&tex_dir)
            .with_context(|| format!("create texture folder {}", tex_dir.display()))?;
        for (file_name, tex) in tex_files {
            let png =
                encode_texture_png(tex).map_err(|e| anyhow!("encode PNG for {}: {e}", tex.name))?;
            let dest = tex_dir.join(file_name);
            files
                .stage(&dest, &png)
                .with_context(|| format!("write {}", dest.display()))?;
        }
    }

    files
        .stage(&gltf_path, doc.json.as_bytes())
        .with_context(|| format!("write {}", gltf_path.display()))?;
    files.commit().context("commit scene export")?;

    Ok(SceneExportSummary {
        dir: out_dir.to_path_buf(),
        gltf_path,
        bin_path,
        texture_count,
        vertex_count: doc.stats.vertex_count,
        triangle_count: doc.stats.index_count / 3,
        material_count: slot_materials.len(),
    })
}

pub(crate) fn reserve_export_folder(root: &Path, stem: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    let mut n = 0;
    loop {
        let path = root.join(if n == 0 {
            stem.to_owned()
        } else {
            format!("{stem}_{n}")
        });
        match std::fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e),
        }
    }
}

fn write_media(
    root: &Path,
    used: &mut HashSet<String>,
    stem: &str,
    ext: &str,
    bytes: &[u8],
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(root)?;
    loop {
        let path = root.join(unique_file_name(used, stem, ext));
        match std::fs::File::create_new(&path) {
            Ok(file) => drop(file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
        }
        if let Err(e) = unrealizer_core::files::write_atomic(&path, bytes) {
            let _ = std::fs::remove_file(&path);
            return Err(e).with_context(|| format!("write {}", path.display()));
        }
        return Ok(path);
    }
}

fn export_loaded_asset(
    loaded: LoadedAsset,
    exports_root: &Path,
    used: &mut HashSet<String>,
) -> anyhow::Result<Saved> {
    match loaded {
        LoadedAsset::Mesh(mesh) => {
            let stem = sanitize_file_stem(&mesh.name, "model");
            let mut scene = Scene::default();
            scene.set_single(mesh);
            let dest_dir = reserve_export_folder(exports_root, &stem)?;
            let summary = export_scene_gltf(&scene, &dest_dir, Some(&stem))?;
            Ok(Saved::new(
                format!(
                    "Exported {} ({} tris, {} textures) to {}",
                    stem,
                    summary.triangle_count,
                    summary.texture_count,
                    summary.gltf_path.display()
                ),
                summary.gltf_path,
            )
            .next(NEXT_GLTF))
        }
        LoadedAsset::Texture(tex) => {
            let img = tex
                .mips
                .first()
                .ok_or_else(|| anyhow!("texture {} has no decoded mips", tex.name))?;
            let stem = sanitize_file_stem(&tex.name, "texture");
            let buf = image::RgbaImage::from_raw(img.width, img.height, img.pixels.clone())
                .ok_or_else(|| anyhow!("invalid RGBA buffer for {}", tex.name))?;
            let mut png = std::io::Cursor::new(Vec::new());
            buf.write_to(&mut png, image::ImageFormat::Png)?;
            let dest = write_media(exports_root, used, &stem, "png", png.get_ref())?;
            Ok(
                Saved::new(format!("Exported {} to {}", tex.name, dest.display()), dest)
                    .next(NEXT_TEXTURE),
            )
        }
        LoadedAsset::Audio(audio) => {
            let stem = sanitize_file_stem(&audio.name, "sound");
            let ext = if audio.extension.is_empty() {
                "bin"
            } else {
                audio.extension.as_str()
            };
            let dest = write_media(exports_root, used, &stem, ext, &audio.bytes)?;
            Ok(Saved::new(
                format!("Exported {} to {}", audio.name, dest.display()),
                dest,
            )
            .next(NEXT_SOUND))
        }
        LoadedAsset::Text(_) | LoadedAsset::Script { .. } => {
            bail!("text and script files can be saved or extracted directly from the Script editor")
        }
    }
}

fn unique_file_name(used: &mut HashSet<String>, stem: &str, ext: &str) -> String {
    let mut candidate = format!("{stem}.{ext}");
    let mut n = 1usize;
    while !used.insert(candidate.to_ascii_lowercase()) {
        candidate = format!("{stem}_{n}.{ext}");
        n += 1;
    }
    candidate
}

fn export_batch(
    root: &Path,
    stem: &str,
    assets: impl IntoIterator<Item = anyhow::Result<LoadedAsset>>,
) -> anyhow::Result<Saved> {
    let out_dir = reserve_export_folder(root, stem)?;
    let mut used = HashSet::new();
    let (mut textures, mut sounds, mut failed) = (0, 0, 0);
    for result in assets {
        let asset = match result {
            Ok(a @ (LoadedAsset::Texture(_) | LoadedAsset::Audio(_))) => a,
            Ok(_) => continue,
            Err(_) => {
                failed += 1;
                continue;
            }
        };
        let audio = matches!(asset, LoadedAsset::Audio(_));
        if export_loaded_asset(asset, &out_dir, &mut used).is_err() {
            failed += 1;
        } else if audio {
            sounds += 1;
        } else {
            textures += 1;
        }
    }
    let ok = textures + sounds;
    if ok == 0 {
        let _ = std::fs::remove_dir(&out_dir); // only when empty
        bail!("no textures or sounds in {stem} could be exported ({failed} failed)");
    }
    let mut text = format!("Exported {ok} asset(s) to {}", out_dir.display());
    if failed > 0 {
        text.push_str(&format!(" ({failed} failed)"));
    }
    Ok(Saved::new(text, out_dir).next(if sounds > textures {
        NEXT_SOUND
    } else {
        NEXT_TEXTURE
    }))
}

/// Quick-export a file, package, single package export, or archive entry into
/// `exports_root` and return a [`Saved`] summary for the Output Log.
pub fn quick_export_asset(
    path: &Path,
    object: Option<&PackageEntry>,
    archive_entry: Option<&str>,
    exports_root: &Path,
) -> anyhow::Result<Saved> {
    if let Some(entry) = archive_entry {
        let loaded = loaders::load_asset_from_archive(path, entry)?;
        return export_loaded_asset(loaded, exports_root, &mut HashSet::new());
    }
    if object.is_some() {
        let loaded = loaders::load_asset(path, object)?;
        return export_loaded_asset(loaded, exports_root, &mut HashSet::new());
    }
    if loaders::is_expandable_package(path) {
        if let Ok(listing) = loaders::list_package(path) {
            let has_mesh_or_map = listing
                .viewable
                .iter()
                .any(|e| loaders::is_mesh_or_map_class(&e.class));
            let media_entries: Vec<&PackageEntry> = listing
                .viewable
                .iter()
                .filter(|e| {
                    loaders::is_material_or_texture_class(&e.class)
                        || matches!(
                            e.class.to_ascii_lowercase().as_str(),
                            "sound" | "soundnodewave" | "soundwave" | "music"
                        )
                })
                .collect();
            if !has_mesh_or_map && media_entries.len() >= 2 {
                let pkg_stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(|s| sanitize_file_stem(s, "package"))
                    .unwrap_or_else(|| "package".to_string());
                let assets = media_entries
                    .into_iter()
                    .map(|entry| loaders::load_asset(path, Some(entry)));
                return export_batch(exports_root, &pkg_stem, assets);
            }
        }
    }

    let loaded = loaders::load_asset(path, None)?;
    export_loaded_asset(loaded, exports_root, &mut HashSet::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use unrealizer_core::ir::material::BlendMode;

    use crate::anim::Pose;
    use crate::scene::{AssetKind, Surface, ViewMesh, ViewSection};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "unrealizer_viewer_export_{tag}_{}_{n}",
                std::process::id()
            ));
            std::fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn logo() -> LoadedAsset {
        LoadedAsset::Texture(loaders::ViewTexture {
            name: "Logo".into(),
            width: 1,
            height: 1,
            source: String::new(),
            format: "RGBA".into(),
            mips: vec![ViewImage {
                name: "Logo".into(),
                width: 1,
                height: 1,
                pixels: vec![255; 4],
            }],
            shader_summary: None,
        })
    }

    #[test]
    fn a23_quick_media_preserves_existing_files() {
        let dir = TempDir::new("media");
        let bell = LoadedAsset::Audio(loaders::ViewAudio {
            name: "Bell".into(),
            source: String::new(),
            format: "WAV".into(),
            extension: "wav".into(),
            bytes: vec![1, 2],
            playback_wav: None,
            sample_rate: None,
            channels: None,
            duration_secs: None,
            waveform: vec![],
        });
        for (asset, name, dest) in [
            (logo(), "Logo.png", "Logo_1.png"),
            (bell, "Bell.wav", "Bell_1.wav"),
        ] {
            let path = dir.0.join(name);
            std::fs::write(&path, b"edited").unwrap();
            let saved = export_loaded_asset(asset, &dir.0, &mut HashSet::new()).unwrap();
            assert_eq!(std::fs::read(path).unwrap(), b"edited");
            assert_eq!(saved.path, dir.0.join(dest));
            assert!(saved.path.is_file());
        }
    }

    #[test]
    fn a23_quick_models_get_a_new_folder() {
        let dir = TempDir::new("model");
        let old = dir.0.join("TestHero/TestHero.bin");
        std::fs::create_dir(old.parent().unwrap()).unwrap();
        std::fs::write(&old, b"edited").unwrap();
        let saved = export_loaded_asset(
            LoadedAsset::Mesh(test_mesh_with_overrides()),
            &dir.0,
            &mut HashSet::new(),
        )
        .unwrap();
        assert_eq!(std::fs::read(old).unwrap(), b"edited");
        assert_eq!(saved.path, dir.0.join("TestHero_1/TestHero.gltf"));
        assert!(saved.path.is_file());
    }

    #[test]
    fn a23_batch_counts_failed_reads_and_writes() {
        let dir = TempDir::new("batch");
        std::fs::create_dir(dir.0.join("Media")).unwrap();
        let LoadedAsset::Texture(mut bad) = logo() else {
            unreachable!()
        };
        bad.mips.clear();
        let saved = export_batch(
            &dir.0,
            "Media",
            [
                Ok(logo()),
                Err(anyhow!("read")),
                Ok(LoadedAsset::Texture(bad)),
                Ok(LoadedAsset::Script {
                    path: "note.uc".into(),
                    class: None,
                }),
            ],
        )
        .unwrap();
        assert!(saved.path.ends_with("Media_1"));
        assert!(saved.text.contains("1 asset(s)"));
        assert!(saved.text.ends_with("(2 failed)"));
    }

    fn test_mesh_with_overrides() -> ViewMesh {
        let tex = Arc::new(ViewImage {
            name: "CustomSkin".into(),
            width: 2,
            height: 2,
            pixels: [255, 0, 0, 255].repeat(4),
        });
        let mut mat0 = ViewMaterial::untextured("BodyOverride", 0);
        mat0.texture = Some(tex);
        mat0.base_color = [0.5, 0.75, 1.0, 1.0];
        mat0.blend_mode = BlendMode::Masked;
        mat0.masked = true;
        mat0.alpha_cutoff = 0.4;

        let mut mat1 = ViewMaterial::untextured("VisorGlow", 1);
        mat1.unlit = true;
        mat1.surface = Surface {
            emissive: [0.2, 0.8, 1.0],
            ..Surface::default()
        };

        ViewMesh {
            name: "TestHero".into(),
            kind: AssetKind::Character,
            source: "Test".into(),
            meters_per_unit: 0.01,
            positions: vec![
                [0.0, 0.0, 0.0],
                [100.0, 0.0, 0.0],
                [0.0, 100.0, 0.0],
                [0.0, 0.0, 50.0],
            ],
            normals: vec![[0.0, 0.0, 1.0]; 4],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]],
            indices: vec![0, 1, 2, 1, 2, 3],
            sections: vec![
                ViewSection {
                    material: 0,
                    first_index: 0,
                    index_count: 3,
                },
                ViewSection {
                    material: 1,
                    first_index: 3,
                    index_count: 3,
                },
            ],
            materials: vec![mat0, mat1],
            bones: Vec::new(),
            animation_names: Vec::new(),
            morph_target_count: 0,
            skin: None,
            spawns: Vec::new(),
            game: None,
        }
    }

    #[test]
    fn failed_scene_export_leaves_the_previous_files_intact() {
        let dir = TempDir::new("failed-scene");
        let mut scene = Scene::default();
        scene.set_single(test_mesh_with_overrides());
        let gltf = dir.0.join("prior.gltf");
        let bin = dir.0.join("prior.bin");
        std::fs::write(&gltf, b"old scene").unwrap();
        std::fs::write(&bin, b"old buffer").unwrap();
        // Block the texture directory after the document has been built.
        std::fs::write(dir.0.join("textures"), b"unrelated").unwrap();
        let error = export_scene_gltf(&scene, &dir.0, Some("prior")).unwrap_err();
        assert!(error.to_string().contains("texture folder"), "{error:#}");
        assert_eq!(std::fs::read(gltf).unwrap(), b"old scene");
        assert_eq!(std::fs::read(bin).unwrap(), b"old buffer");
        assert_eq!(std::fs::read(dir.0.join("textures")).unwrap(), b"unrelated");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    }

    #[test]
    fn export_scene_gltf_preserves_material_overrides_and_round_trips() {
        let dir = TempDir::new("overrides");
        let mut scene = Scene::default();
        let mut mesh = test_mesh_with_overrides();
        let packed = [5, 77, 203, 255];
        let glow = [231, 133, 17, 255];
        let map = |pixels: [u8; 4]| {
            Arc::new(ViewImage {
                name: "CustomSkin".into(),
                width: 1,
                height: 1,
                pixels: pixels.to_vec(),
            })
        };
        mesh.materials[0].surface.roughness = 0.5;
        mesh.materials[0].surface.metallic = 0.75;
        mesh.materials[0].surface.metal_rough_map = Some(map(packed));
        mesh.materials[1].surface.emissive_map = Some(map(glow));
        scene.set_single(mesh);

        let summary = export_scene_gltf(&scene, &dir.0, None).expect("export scene");
        assert!(summary.gltf_path.is_file());
        assert!(summary.bin_path.is_file());
        assert_eq!(summary.texture_count, 3);
        assert_eq!(summary.material_count, 2);
        assert_eq!(summary.vertex_count, 4);
        assert_eq!(summary.triangle_count, 2);

        let text = std::fs::read_to_string(&summary.gltf_path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        let mats = json["materials"].as_array().unwrap();
        assert_eq!(
            mats[0]["pbrMetallicRoughness"]["baseColorFactor"],
            serde_json::json!([0.5, 0.75, 1.0, 1.0])
        );
        assert_eq!(mats[0]["alphaMode"], "MASK");
        assert!((mats[0]["alphaCutoff"].as_f64().unwrap() - 0.4).abs() < 1e-6);
        assert_eq!(
            mats[1]["extras"]["unrealizerUnlit"]["glowRgb"],
            serde_json::json!([0.2, 0.8, 1.0])
        );

        let images = json["images"].as_array().unwrap();
        assert_eq!(images.len(), 4);
        for img in &images[..3] {
            let uri = img["uri"].as_str().unwrap();
            assert!(dir.0.join(uri).is_file(), "missing texture {uri}");
        }
        assert_eq!(images[3]["mimeType"], "image/png");
        assert!(images[3]["bufferView"].is_number());
        assert_eq!(mats[1]["emissiveTexture"]["index"], 3);

        let LoadedAsset::Mesh(reloaded) =
            loaders::load_asset(&summary.gltf_path, None).expect("reload exported glTF")
        else {
            panic!("expected mesh asset");
        };
        assert_eq!(reloaded.positions.len(), 4);
        assert_eq!(reloaded.materials.len(), 2);
        assert!(reloaded.materials[0].texture.is_some());
        assert_eq!(reloaded.materials[0].blend_mode, BlendMode::Masked);
        let surface = &reloaded.materials[0].surface;
        assert_eq!(surface.roughness, 0.5);
        assert_eq!(surface.metallic, 0.75);
        assert_eq!(surface.metal_rough_map.as_ref().unwrap().pixels, packed);
        assert!(reloaded.materials[1].unlit);
        assert_eq!(reloaded.materials[1].surface.emissive, [0.2, 0.8, 1.0]);
        assert_eq!(
            reloaded.materials[1]
                .surface
                .emissive_map
                .as_ref()
                .unwrap()
                .pixels,
            glow,
        );
    }

    #[test]
    fn export_scene_gltf_uses_active_pose_and_bakes_transforms() {
        let dir = TempDir::new("pose_xf");
        let mut scene = Scene::default();
        let mesh = test_mesh_with_overrides();
        let idx = scene.add(mesh, Mat4::from_translation(Vec3::new(10.0, 20.0, 30.0)));
        scene.set_pose(
            idx,
            Some(Pose {
                positions: vec![
                    [1.0, 2.0, 3.0],
                    [2.0, 2.0, 3.0],
                    [1.0, 5.0, 3.0],
                    [1.0, 2.0, 9.0],
                ],
                normals: vec![[0.0, 1.0, 0.0]; 4],
                bones: Vec::new(),
            }),
        );

        let summary = export_scene_gltf(&scene, &dir.0, Some("PosedHero")).unwrap();
        let LoadedAsset::Mesh(reloaded) = loaders::load_asset(&summary.gltf_path, None).unwrap()
        else {
            panic!("expected mesh asset");
        };
        // Pose [1,2,3] + translation [10,20,30] = [11, 22, 33] in Unreal units.
        let p0 = reloaded.positions[0];
        assert!((p0[0] - 11.0).abs() < 1e-3, "got {p0:?}");
        assert!((p0[1] - 22.0).abs() < 1e-3, "got {p0:?}");
        assert!((p0[2] - 33.0).abs() < 1e-3, "got {p0:?}");
    }

    #[test]
    fn a_saved_model_has_its_real_size() {
        let dir = TempDir::new("size");
        let mut mesh = test_mesh_with_overrides();
        mesh.meters_per_unit = unrealizer_core::ir::METERS_PER_UU_UE1_UE2;
        let mut scene = Scene::default();
        scene.set_single(mesh);
        let summary = export_scene_gltf(&scene, &dir.0, None).unwrap();
        let LoadedAsset::Mesh(reloaded) = loaders::load_asset(&summary.gltf_path, None).unwrap()
        else {
            panic!("expected mesh asset");
        };
        // 100 units of 1.905 cm.
        assert!((reloaded.positions[1][0] - 190.5).abs() < 1e-3);
    }
}
