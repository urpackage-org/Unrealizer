// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Turn files on disk into [`ViewMesh`]es.
//!
//! Source packages go through the same `unrealizer-core` readers the CLI uses,
//! so the viewer shows exactly what a conversion would produce. Converted
//! glTF folders load through the `gltf` crate and are mapped back to Unreal
//! space (the exporter writes `(x, z, y) * 0.01`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context};
use glam::{Mat4, Vec3};
use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::{ue1, ue45::material::ResolvedMeshMaterials};
use unrealizer_core::convert::character::{load_ue2_closure_at, load_ue3_closure_at};
use unrealizer_core::ir::closure::CharacterSource;
use unrealizer_core::ir::{material::IrMaterial, IrCharacter, IrTexture};
use unrealizer_core::package::{EngineGeneration, ExportEntry, Package};

use crate::scene::{AssetKind, Surface, ViewBone, ViewImage, ViewMaterial, ViewMesh, ViewSection};

/// File extensions the content browser lists.
pub const BROWSABLE_EXTENSIONS: &[&str] = &[
    // Unreal packages & archives
    "u", "ucx", "ukx", "usx", "utx", "uax", "umx", "unr", "ut2", "un2", "upk", "udk", "ut3", "xxx",
    "uasset", "umap", "pak", "utoc", "uz", "uz2", "gem", // 3D
    "gltf", "glb", "3d", "mac", "psk", "psa", // Images
    "png", "tga", "jpg", "jpeg", "hdr", "exr", // Audio
    "wav", "ogg", "mp3", "flac", "opus", // Scripts & configs
    "uc", "uci", "ini", "int", "upl", "t3d", "json",
];

/// Export classes the viewer can open from inside a package.
const VIEWABLE_CLASSES: &[&str] = &[
    "SkeletalMesh",
    "ecaMesh", // UE2-era v83-94 licensee 4-14 player bodies
    "StaticMesh",
    "LodMesh",
    "Mesh",
    "Level",
    "Texture",
    "Texture2D",
    "TextureCube",
    "TextureCubeArray",
    "Texture2DArray",
    "Cubemap",
    "Material",
    "MaterialInstance",
    "MaterialInstanceConstant",
    "MaterialInstanceTimeVarying",
    "Shader",
    "FinalBlend",
    "Combiner",
    "ColorModifier",
    "ConstantColor",
    "FadeColor",
    "TexModifier",
    "TexPanner",
    "TexScaler",
    "TexRotator",
    "TexOscillator",
    "TexEnvMap",
    "VariableTexPanner",
    "MaterialSwitch",
    "MaterialSequence",
    "FallbackMaterial",
    "TexCoordSource",
    "TexMatrix",
    "ScriptedTexture",
    "WetTexture",
    "IceTexture",
    "Sound",
    "SoundNodeWave",
    "SoundWave",
    "Music",
    "Class",
];

pub(crate) fn is_mesh_or_map_class(class: &str) -> bool {
    matches!(
        class.to_ascii_lowercase().as_str(),
        "level" | "skeletalmesh" | "ecamesh" | "staticmesh" | "lodmesh" | "mesh"
    )
}

/// True when `class` is a texture export class.
pub fn is_texture_class(class: &str) -> bool {
    matches!(
        class.to_ascii_lowercase().as_str(),
        "texture" | "texture2d" | "texturecube" | "texturecubearray" | "texture2darray" | "cubemap"
    )
}

fn ue45_texture_label(pkg: &Package, exp: &unrealizer_core::package::ExportEntry) -> String {
    let gen = match pkg.header.generation {
        EngineGeneration::Ue5 => "UE5",
        _ => "UE4",
    };
    let class = export_class_name(pkg, exp);
    format!("{gen} {class}")
}

const MAX_UE1_WRAPPER_DEPTH: usize = 8;

fn is_ue1_procedural_wrapper(class: &str) -> bool {
    class.eq_ignore_ascii_case("ScriptedTexture")
        || class.eq_ignore_ascii_case("WetTexture")
        || class.eq_ignore_ascii_case("IceTexture")
}

enum Ue1Chain {
    Found(unrealizer_core::ir::IrTexture, String),
    Cycled,
    Missing,
}

/// Follow `SourceTexture` (and `GlassTexture` fallback for `IceTexture`) chains
/// on a UE1 `ScriptedTexture`, `WetTexture`, or `IceTexture` export, stopping
/// on cycles and returning the resolved backing texture and its display name.
fn resolve_ue1_procedural_texture(
    pkg: &Package,
    data: &[u8],
    start_idx: usize,
) -> Option<(unrealizer_core::ir::IrTexture, String)> {
    let mut visited = std::collections::HashSet::new();
    match resolve_ue1_procedural_inner(pkg, data, start_idx, 0, &mut visited) {
        Ue1Chain::Found(tex, name) => Some((tex, name)),
        Ue1Chain::Cycled | Ue1Chain::Missing => None,
    }
}

fn resolve_ue1_procedural_inner(
    pkg: &Package,
    data: &[u8],
    cur: usize,
    hop: usize,
    visited: &mut std::collections::HashSet<usize>,
) -> Ue1Chain {
    use unrealizer_core::assets::common::{
        export_reader, read_property_list_ue12, skip_state_frame,
    };
    use unrealizer_core::package::ObjectRef;

    let Some(exp) = pkg.exports.get(cur) else {
        return Ue1Chain::Missing;
    };
    if hop >= MAX_UE1_WRAPPER_DEPTH || !visited.insert(cur) {
        return Ue1Chain::Cycled;
    }
    let class = export_class_name(pkg, exp);
    let result = if !is_ue1_procedural_wrapper(&class) {
        if hop == 0 {
            Ue1Chain::Missing
        } else {
            match unrealizer_core::assets::read_texture(data, pkg, cur) {
                Ok(tex) => Ue1Chain::Found(tex, exp.object_name.clone()),
                Err(_) => Ue1Chain::Missing,
            }
        }
    } else {
        let mut refs = Vec::with_capacity(2);
        if let Ok(mut r) = export_reader(pkg, exp, data) {
            if skip_state_frame(&mut r, exp).is_ok() {
                if let Ok(props) = read_property_list_ue12(&mut r, pkg) {
                    let find_obj = |prop_name: &str| {
                        props
                            .iter()
                            .find(|p| p.name.eq_ignore_ascii_case(prop_name))?
                            .as_object()
                            .filter(|o| !o.is_null())
                    };
                    if let Some(src) = find_obj("SourceTexture") {
                        refs.push(src);
                    }
                    if class.eq_ignore_ascii_case("IceTexture") {
                        if let Some(glass) = find_obj("GlassTexture") {
                            refs.push(glass);
                        }
                    }
                }
            }
        }
        let mut hit_cycle = false;
        let mut found = None;
        for src in refs {
            // An ObjectRef::Import references an external package, never a local
            // export in `pkg`; treat it as Missing so IceTexture can still try
            // its local GlassTexture fallback instead of showing an unrelated
            // same-named local texture.
            let step = match src {
                ObjectRef::Export(i) => {
                    resolve_ue1_procedural_inner(pkg, data, i as usize, hop + 1, visited)
                }
                ObjectRef::Null | ObjectRef::Import(_) => Ue1Chain::Missing,
            };
            match step {
                Ue1Chain::Found(tex, name) => {
                    found = Some((tex, name));
                    break;
                }
                Ue1Chain::Cycled => hit_cycle = true,
                Ue1Chain::Missing => {}
            }
        }
        if let Some((tex, name)) = found {
            Ue1Chain::Found(tex, name)
        } else if hop > 0 && !hit_cycle {
            match unrealizer_core::assets::read_texture(data, pkg, cur) {
                Ok(tex) => Ue1Chain::Found(tex, exp.object_name.clone()),
                Err(_) => Ue1Chain::Missing,
            }
        } else if hit_cycle {
            Ue1Chain::Cycled
        } else {
            Ue1Chain::Missing
        }
    };
    visited.remove(&cur);
    result
}

/// True when `class` is a UE2/UE3/UE4/UE5 shader or material export class.
pub fn is_material_class(class: &str) -> bool {
    unrealizer_core::assets::ue2::material::is_ue2_material_class(class)
        || matches!(
            class.to_ascii_lowercase().as_str(),
            "material"
                | "materialinstance"
                | "materialinstanceconstant"
                | "materialinstancetimevarying"
        )
}

/// True when `class` can be assigned to a mesh material slot.
pub fn is_material_or_texture_class(class: &str) -> bool {
    is_texture_class(class) || is_material_class(class)
}

/// True when `path` is a loose image file supported by the viewer.
pub fn is_image_file(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "png" | "tga" | "jpg" | "jpeg" | "hdr" | "exr"
    )
}

/// True when `path` is a character or weapon mixer recipe (`.recipe.json`).
pub fn is_recipe_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().ends_with(".recipe.json"))
}

/// Which game family a file most likely belongs to, from its extension alone.
pub fn guess_family(path: &Path) -> &'static str {
    if is_recipe_file(path) {
        return "Recipe";
    }
    match extension(path).as_str() {
        "unr" | "3d" | "mac" => "UT99",
        "ukx" | "usx" | "ut2" | "un2" => "UT2004 / UC2",
        "upk" | "udk" | "ut3" | "xxx" => "UT3",
        "uasset" | "umap" | "pak" | "utoc" => "UE4 / UE5",
        "gem" => "Unreal II",
        "gltf" | "glb" => "Converted",
        "png" | "tga" | "jpg" | "jpeg" | "hdr" | "exr" => "Image",
        "wav" | "ogg" | "mp3" | "flac" | "opus" | "uax" | "umx" => "Audio",
        "uc" | "uci" => "Script",
        "ini" | "int" | "upl" | "t3d" | "json" => "Config",
        _ => "Unreal",
    }
}

/// Which game family a file belongs to. Packages are told apart by their
/// header, because games share extensions (a UC2 map is a `.unr` too);
/// everything else, and any package the header does not settle, goes by
/// extension.
pub fn file_family(path: &Path) -> &'static str {
    header_family(path).unwrap_or_else(|| guess_family(path))
}

/// Game family from the first few hundred bytes of a package (no table reads).
fn header_family(path: &Path) -> Option<&'static str> {
    use std::io::Read;
    use unrealizer_core::games::catalog::{identify_package, Title};
    if !is_expandable_package(path) {
        return None;
    }
    let mut buf = [0u8; 512];
    let n = std::fs::File::open(path).ok()?.read(&mut buf).ok()?;
    let mut r = unrealizer_core::binary::BinaryReader::new(&buf[..n]);
    let header = unrealizer_core::package::PackageHeader::parse(&mut r).ok()?;
    Some(match identify_package(&header, path).first()? {
        Title::Unreal => "Unreal",
        Title::Ut99 | Title::Ut99Dreamcast | Title::Ut99Ps2 => "UT99",
        Title::Ut2003 | Title::Ut2004 => "UT2004",
        Title::Uc1 | Title::Uc2 => "UC2",
        Title::Unreal2 => "Unreal II",
        Title::Ut3 | Title::Ut3Ps3 | Title::Ut3Xbox360 | Title::Udk => "UT3",
        Title::Ut4 | Title::Ue5 => "UE4 / UE5",
    })
}

/// True when `path` is a multi-export Unreal package (expandable in the tree).
pub fn is_expandable_package(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "u" | "ucx"
            | "ukx"
            | "usx"
            | "utx"
            | "uax"
            | "umx"
            | "unr"
            | "ut2"
            | "un2"
            | "upk"
            | "udk"
            | "ut3"
            | "xxx"
            | "uasset"
            | "umap"
            | "uz"
            | "uz2"
    )
}

/// A decoded texture ready for the 2D texture viewer.
#[derive(Debug, Clone)]
pub struct ViewTexture {
    pub name: String,
    pub source: String,
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub mips: Vec<ViewImage>,
    pub shader_summary: Option<String>,
}

/// Decoded/extracted audio payload ready for waveform display & playback.
#[derive(Debug, Clone)]
pub struct ViewAudio {
    pub name: String,
    pub source: String,
    pub format: String,
    pub extension: String,
    pub bytes: Vec<u8>,
    /// Optional PCM WAV bytes decoded off the UI thread when `bytes` is compressed or non-PCM.
    pub playback_wav: Option<Vec<u8>>,
    pub sample_rate: Option<u32>,
    pub channels: Option<u16>,
    pub duration_secs: Option<f32>,
    pub waveform: Vec<f32>,
}

/// Text / config / script content for the lightweight viewer/editor tab.
#[derive(Debug, Clone)]
pub struct ViewText {
    pub name: String,
    pub source: String,
    pub path: Option<PathBuf>,
    pub text: String,
    pub saved: String,
    pub language: String,
}

/// Any double-clicked or opened asset in the viewer.
#[derive(Debug, Clone)]
pub enum LoadedAsset {
    Mesh(ViewMesh),
    Texture(ViewTexture),
    Audio(ViewAudio),
    Text(ViewText),
    Script {
        path: PathBuf,
        class: Option<String>,
    },
}

/// True when `path` is a UE4/UE5 `.pak` or IoStore `.utoc` archive.
pub fn is_archive(path: &Path) -> bool {
    unrealizer_core::archive::vfs::is_archive(path)
}

static AES_KEY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Configure the AES-256 key used when browsing encrypted `.pak`/`.utoc` archives.
pub fn set_aes_key(key: Option<String>) {
    let clean = key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
    *AES_KEY.lock().unwrap_or_else(|e| e.into_inner()) = clean;
}

/// Active AES-256 key string (GUI setting or `UNREALIZER_AES_KEY`).
pub fn aes_key() -> Option<String> {
    AES_KEY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .or_else(|| {
            std::env::var("UNREALIZER_AES_KEY")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
}

fn parsed_aes_key() -> anyhow::Result<Option<unrealizer_core::archive::AesKey>> {
    match aes_key() {
        Some(raw) => Ok(Some(
            unrealizer_core::archive::AesKey::parse(&raw).map_err(|e| anyhow!("{e}"))?,
        )),
        None => Ok(None),
    }
}

/// Summary of `.uasset`/`.umap` entries inside a `.pak`/`.utoc` archive.
#[derive(Debug, Clone)]
pub struct ArchiveListing {
    pub archive_count: usize,
    pub ut4_detected: bool,
    pub entries: Vec<String>,
    pub entries_lower: Vec<String>,
}

static ARCHIVE_LOAD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct UeVersionGuard {
    prev: Option<unrealizer_core::package::ue_version::UeVersion>,
    applied: unrealizer_core::package::ue_version::UeVersion,
}

impl Drop for UeVersionGuard {
    fn drop(&mut self) {
        if unrealizer_core::package::ue_version::default_version() == Some(self.applied) {
            unrealizer_core::package::ue_version::set_default(self.prev);
        }
    }
}

/// List `.uasset` and `.umap` assets inside a `.pak` or `.utoc` container.
pub fn list_archive(path: &Path) -> anyhow::Result<ArchiveListing> {
    let key = parsed_aes_key()?;
    let vfs = unrealizer_core::archive::GameFiles::open(&[path.to_path_buf()], key)
        .map_err(|e| anyhow!("{e}"))?;
    let mut entries: Vec<String> = vfs.packages().into_iter().map(str::to_string).collect();
    entries.sort_by_key(|a| a.to_ascii_lowercase());
    let entries_lower = entries.iter().map(|s| s.to_ascii_lowercase()).collect();
    Ok(ArchiveListing {
        archive_count: vfs.archive_count(),
        ut4_detected: vfs.detect_ut4(),
        entries,
        entries_lower,
    })
}

/// Load a `.uasset` or `.umap` from inside a `.pak`/`.utoc` archive, resolving
/// referenced meshes, materials, and textures from sibling archives in the same container.
pub fn load_from_archive(archive_path: &Path, entry_path: &str) -> anyhow::Result<ViewMesh> {
    use unrealizer_core::package::ue_version;

    let _serial = ARCHIVE_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key = parsed_aes_key()?;
    let vfs = unrealizer_core::archive::GameFiles::open(&[archive_path.to_path_buf()], key)
        .map_err(|e| anyhow!("{e}"))?;

    let prev = ue_version::default_version();
    let _guard = if vfs.detect_ut4() && prev.is_none() {
        ue_version::set_default(Some(ue_version::UT4));
        Some(UeVersionGuard {
            prev,
            applied: ue_version::UT4,
        })
    } else {
        None
    };
    let lp = vfs
        .load_package(entry_path)
        .map_err(|e| anyhow!("failed to open {entry_path}: {e}"))?;
    let source = format!("{} · {entry_path}", file_label(archive_path));
    let ext_actors = archive_actors(&vfs, entry_path);
    load_ue45_loaded_with_actors(&lp, None, source, Some(&ext_actors), |rel| {
        vfs.load_package(rel)
    })
}

fn archive_actors(vfs: &unrealizer_core::archive::GameFiles, entry_path: &str) -> Vec<String> {
    vfs.external_actor_packages(entry_path)
        .into_iter()
        .map(str::to_string)
        .collect()
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// One openable object inside a package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageEntry {
    pub name: String,
    pub class: String,
    /// Where the package lists it. Groups can hold objects of the same name.
    pub export_index: Option<usize>,
}

impl PackageEntry {
    /// The listed export while it still fits, else the first with this name and class.
    fn find(&self, pkg: &Package) -> Option<usize> {
        let fits = |e: &ExportEntry| {
            e.object_name.eq_ignore_ascii_case(&self.name)
                && export_class_name(pkg, e).eq_ignore_ascii_case(&self.class)
        };
        self.export_index
            .filter(|&i| pkg.exports.get(i).is_some_and(fits))
            .or_else(|| pkg.exports.iter().position(fits))
    }
}

fn selects_map(object: Option<&PackageEntry>) -> bool {
    object.is_none_or(|o| {
        o.class.eq_ignore_ascii_case("Level")
            || (o.class.is_empty() && o.name.eq_ignore_ascii_case("PersistentLevel"))
    })
}

/// Summary of a package for the content browser.
#[derive(Debug, Clone)]
pub struct PackageListing {
    pub generation: String,
    pub export_count: usize,
    pub viewable: Vec<PackageEntry>,
}

/// List the exports of a package that the viewer can display.
pub fn list_package(path: &Path) -> anyhow::Result<PackageListing> {
    if ue1::unreal_resource::is_unreal_resource_path(path) {
        return list_unreal_resource(path);
    }
    let (pkg, _) =
        Package::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let mut viewable: Vec<PackageEntry> = pkg
        .exports
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let class = export_class_name(&pkg, e);
            VIEWABLE_CLASSES
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&class))
                .then(|| PackageEntry {
                    name: e.object_name.clone(),
                    class,
                    export_index: Some(i),
                })
        })
        .collect();
    // By name, as the tree shows them; export order is save order, which
    // reads as random.
    viewable.sort_by_key(|e| e.name.to_ascii_lowercase());
    Ok(PackageListing {
        generation: pkg.header.generation.to_string(),
        export_count: pkg.exports.len(),
        viewable,
    })
}

/// Load any file or archive asset into the right viewer representation
/// (3D mesh/map, 2D texture, audio clip, text/config, or UnrealScript editor).
pub fn load_asset(path: &Path, object: Option<&PackageEntry>) -> anyhow::Result<LoadedAsset> {
    let ext = extension(path);
    match ext.as_str() {
        "uc" | "uci" | "int" | "upl" | "ini" => Ok(LoadedAsset::Script {
            path: path.to_path_buf(),
            class: None,
        }),
        "t3d" | "json" => {
            let bytes = std::fs::read(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let (text, writable_path) = match std::str::from_utf8(&bytes) {
                Ok(s) => (s.to_owned(), Some(path.to_path_buf())),
                Err(_) => (String::from_utf8_lossy(&bytes).into_owned(), None),
            };
            Ok(LoadedAsset::Text(ViewText {
                name: file_label(path),
                source: format!("{} · {}", guess_family(path), file_label(path)),
                path: writable_path,
                saved: text.clone(),
                text,
                language: ext.to_ascii_uppercase(),
            }))
        }
        "png" | "tga" | "jpg" | "jpeg" | "hdr" | "exr" => load_image_asset(path, &ext),
        "wav" | "ogg" | "mp3" | "flac" | "opus" => load_audio_file_asset(path, &ext),
        "lin" if object.is_none() && unrealizer_core::assets::linear::is_ps2_linear_path(path) => {
            Ok(LoadedAsset::Mesh(load(path, object)?))
        }
        "gltf" | "glb" => Ok(LoadedAsset::Mesh(load_gltf(path)?)),
        "3d" | "mac" => Ok(LoadedAsset::Mesh(load_vertex_mesh(path, None)?)),
        "psk" | "psa" => Ok(LoadedAsset::Mesh(load_psk(path)?)),
        "gem" => Ok(LoadedAsset::Mesh(load_golem(
            path,
            object.map(|o| o.name.as_str()),
        )?)),
        _ if ue1::unreal_resource::is_unreal_resource_path(path) => {
            load_unreal_resource_asset(path, object)
        }
        _ => load_package_asset(path, object),
    }
}

/// Load a `.uasset` or `.umap` from inside a `.pak`/`.utoc` archive into the
/// right viewer representation (mesh/map, texture, material, or sound).
pub fn load_asset_from_archive(
    archive_path: &Path,
    entry_path: &str,
) -> anyhow::Result<LoadedAsset> {
    load_asset_from_archive_with_key(archive_path, entry_path, None)
}

pub(crate) fn load_asset_from_archive_with_key(
    archive_path: &Path,
    entry_path: &str,
    aes_key: Option<&str>,
) -> anyhow::Result<LoadedAsset> {
    use unrealizer_core::package::ue_version;

    let _serial = ARCHIVE_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key = match aes_key {
        Some(raw) => Some(unrealizer_core::archive::AesKey::parse(raw)?),
        None => parsed_aes_key()?,
    };
    let vfs = unrealizer_core::archive::GameFiles::open(&[archive_path.to_path_buf()], key)
        .map_err(|e| anyhow!("{e}"))?;

    let prev = ue_version::default_version();
    let _guard = if vfs.detect_ut4() && prev.is_none() {
        ue_version::set_default(Some(ue_version::UT4));
        Some(UeVersionGuard {
            prev,
            applied: ue_version::UT4,
        })
    } else {
        None
    };
    let lp = vfs
        .load_package(entry_path)
        .map_err(|e| anyhow!("failed to open {entry_path}: {e}"))?;
    let source = format!("{} · {entry_path}", file_label(archive_path));
    let ext_actors = archive_actors(&vfs, entry_path);
    load_ue45_asset_from_loaded(&lp, None, source, Some(&ext_actors), None, |rel| {
        vfs.load_package(rel)
    })
}

fn view_texture_from_ir(
    tex: &unrealizer_core::ir::IrTexture,
    source: String,
    format: String,
) -> anyhow::Result<ViewTexture> {
    let mips: Vec<ViewImage> = tex
        .mips
        .iter()
        .map(|m| ViewImage {
            name: tex.name.clone(),
            width: m.width,
            height: m.height,
            pixels: m.pixels.clone(),
        })
        .collect();
    let first = mips
        .first()
        .ok_or_else(|| anyhow!("texture {} has no decoded image mips", tex.name))?;
    Ok(ViewTexture {
        name: tex.name.clone(),
        source,
        width: first.width,
        height: first.height,
        format,
        mips,
        shader_summary: None,
    })
}

fn parse_wav_info(bytes: &[u8]) -> (Option<u32>, Option<u16>, Option<f32>, Vec<f32>) {
    if bytes.len() < 44 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return (None, None, None, Vec::new());
    }
    let mut pos = 12usize;
    let mut sample_rate = None;
    let mut channels = None;
    let mut bits_per_sample = 16u16;
    let mut audio_format = 1u16;
    let mut data_slice: Option<&[u8]> = None;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(bytes.len());
        if id == b"fmt " && payload_end - payload_start >= 16 {
            let p = &bytes[payload_start..payload_end];
            audio_format = u16::from_le_bytes([p[0], p[1]]);
            channels = Some(u16::from_le_bytes([p[2], p[3]]));
            sample_rate = Some(u32::from_le_bytes([p[4], p[5], p[6], p[7]]));
            bits_per_sample = u16::from_le_bytes([p[14], p[15]]);
        } else if id == b"data" {
            data_slice = Some(&bytes[payload_start..payload_end]);
        }
        let step = size + (size & 1);
        pos = match payload_start.checked_add(step) {
            Some(n) if n > pos => n,
            _ => break,
        };
    }

    let (Some(sr), Some(ch), Some(pcm)) = (sample_rate, channels, data_slice) else {
        return (sample_rate, channels, None, Vec::new());
    };
    if sr == 0 || ch == 0 || audio_format != 1 || !matches!(bits_per_sample, 8 | 16) {
        return (Some(sr), Some(ch), None, Vec::new());
    }
    let frame_bytes = (ch as usize) * (bits_per_sample as usize / 8);
    if frame_bytes == 0 || pcm.len() < frame_bytes {
        return (Some(sr), Some(ch), None, Vec::new());
    }
    let total_frames = pcm.len() / frame_bytes;
    let duration = total_frames as f32 / sr as f32;

    const BARS: usize = 160;
    let mut waveform = Vec::with_capacity(BARS);
    for bar in 0..BARS {
        let f0 = bar * total_frames / BARS;
        let f1 = ((bar + 1) * total_frames / BARS)
            .max(f0 + 1)
            .min(total_frames);
        let stride = ((f1 - f0) / 64).max(1);
        let mut peak = 0.0f32;
        let mut f = f0;
        while f < f1 {
            let off = f * frame_bytes;
            let amp = if bits_per_sample == 16 {
                let s = i16::from_le_bytes([pcm[off], pcm[off + 1]]);
                (s as f32 / 32768.0).abs()
            } else {
                ((pcm[off] as f32 - 128.0) / 128.0).abs()
            };
            if amp > peak {
                peak = amp;
            }
            f += stride;
        }
        waveform.push(peak.clamp(0.0, 1.0));
    }
    (Some(sr), Some(ch), Some(duration), waveform)
}

fn view_audio_from_ir(sound: unrealizer_core::ir::sound::IrSound, source: String) -> ViewAudio {
    use unrealizer_core::ir::sound::AudioFormat;
    let format_label = format!("{:?}", sound.format).to_ascii_uppercase();
    // Decode compressed/ADPCM audio to PCM WAV so it gets a waveform and plays
    // (and saves) with any player.
    let should_decode = matches!(
        sound.format,
        AudioFormat::Ogg | AudioFormat::Adpcm | AudioFormat::Opus | AudioFormat::Binka
    ) || (sound.format == AudioFormat::Wav
        && unrealizer_core::codecs::audio::parse_wav(&sound.data).is_ok_and(|i| i.format_tag != 1));
    let decoded = should_decode
        .then(|| unrealizer_core::codecs::audio::to_wav(&sound).ok())
        .flatten();
    let (ext, bytes) = match decoded {
        Some(wav) => ("wav".to_string(), wav),
        None => (sound.format.extension().to_string(), sound.data),
    };
    let (sample_rate, channels, duration_secs, waveform) = parse_wav_info(&bytes);
    ViewAudio {
        name: sound.name,
        source,
        format: format_label,
        extension: ext,
        bytes,
        playback_wav: None,
        sample_rate,
        channels,
        duration_secs,
        waveform,
    }
}

fn load_image_asset(path: &Path, ext: &str) -> anyhow::Result<LoadedAsset> {
    let dyn_img =
        image::open(path).with_context(|| format!("failed to open image {}", path.display()))?;
    let rgba = dyn_img.to_rgba8();
    let (width, height) = rgba.dimensions();
    let name = file_label(path);
    Ok(LoadedAsset::Texture(ViewTexture {
        name: name.clone(),
        source: format!("Image · {name}"),
        width,
        height,
        format: ext.to_ascii_uppercase(),
        mips: vec![ViewImage {
            name,
            width,
            height,
            pixels: rgba.into_raw(),
        }],
        shader_summary: None,
    }))
}

fn load_audio_file_asset(path: &Path, ext: &str) -> anyhow::Result<LoadedAsset> {
    let bytes =
        std::fs::read(path).with_context(|| format!("failed to read audio {}", path.display()))?;
    let name = file_label(path);
    let is_pcm_wav = ext.eq_ignore_ascii_case("wav")
        && unrealizer_core::codecs::audio::parse_wav(&bytes).is_ok_and(|i| i.format_tag == 1);
    let playback_wav = (!is_pcm_wav)
        .then(|| {
            let sound =
                unrealizer_core::ir::sound::IrSound::new(name.clone(), "Sound", bytes.clone());
            unrealizer_core::codecs::audio::to_wav(&sound).ok()
        })
        .flatten();
    let (sample_rate, channels, duration_secs, waveform) = playback_wav
        .as_deref()
        .map(parse_wav_info)
        .filter(|(_, _, _, w)| !w.is_empty())
        .unwrap_or_else(|| parse_wav_info(&bytes));
    Ok(LoadedAsset::Audio(ViewAudio {
        name: name.clone(),
        source: format!("Audio · {name}"),
        format: ext.to_ascii_uppercase(),
        extension: ext.to_string(),
        bytes,
        playback_wav,
        sample_rate,
        channels,
        duration_secs,
        waveform,
    }))
}

fn load_golem(path: &Path, asset: Option<&str>) -> anyhow::Result<ViewMesh> {
    let raw = std::fs::read(path).with_context(|| format!("failed to read {}", path.display()))?;
    let search_dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
    let closure = unrealizer_core::convert::character::load_golem_closure(
        path,
        &raw,
        asset,
        &[],
        &[],
        &search_dirs,
    )
    .map_err(|e| anyhow!("failed to decode {}: {e}", path.display()))?;
    let mut view = from_character(
        &closure.character,
        AssetKind::Character,
        format!("Unreal II · {}", file_label(path)),
        &closure.textures,
    );
    view.apply_ir_materials(&closure.materials, &closure.textures);
    view.game = Some(unrealizer_core::games::catalog::Title::Unreal2);
    Ok(view)
}

/// A loose ActorX `.psk` mesh with the `.psa` animations next to it. A `.psa`
/// opens the `.psk` of the same name.
fn load_psk(path: &Path) -> anyhow::Result<ViewMesh> {
    let mesh_path = if extension(path) == "psa" {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        let sibling = format!("{stem}.psk");
        path.parent()
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .and_then(|entries| {
                entries.flatten().map(|e| e.path()).find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.eq_ignore_ascii_case(&sibling))
                })
            })
            .ok_or_else(|| {
                anyhow!(
                    "{} holds animations only; open it with its mesh ({sibling}) in the same folder",
                    path.display()
                )
            })?
    } else {
        path.to_path_buf()
    };
    let character = unrealizer_core::assets::psk::load_psk_character(&mesh_path, None, &[])
        .with_context(|| format!("failed to open ActorX mesh {}", mesh_path.display()))?;
    let slots = ue1::psk_script_skins(&mesh_path, &character.mesh);
    Ok(from_character_turned(
        &character,
        AssetKind::Character,
        format!("ActorX · {}", file_label(&mesh_path)),
        &slots,
        stand_up_turn(&character.skeleton),
    ))
}

/// A resolved texture, shader, or material ready to assign to a model slot.
#[derive(Debug, Clone)]
pub struct ResolvedSlotMaterial {
    pub material: ViewMaterial,
    pub summary: Option<String>,
}

fn view_material_from_ir_parts(
    fallback_name: &str,
    ir_mat: &unrealizer_core::ir::material::IrMaterial,
    tex: Option<&unrealizer_core::ir::IrTexture>,
    emissive: Option<&unrealizer_core::ir::IrTexture>,
    reflection: Option<&unrealizer_core::ir::IrReflection>,
    summary: Option<String>,
) -> ResolvedSlotMaterial {
    use unrealizer_core::ir::material::BlendMode;

    let image = tex.and_then(ViewImage::from_ir).map(Arc::new);
    let name = if ir_mat.name.is_empty() {
        fallback_name.to_string()
    } else {
        ir_mat.name.clone()
    };
    let mut surface = Surface {
        roughness: ir_mat.roughness,
        metallic: ir_mat.metallic,
        ..Surface::default()
    };
    if let Some(em_img) = emissive.and_then(ViewImage::from_ir) {
        surface.emissive = if ir_mat.emissive_color[..3] != [0.0; 3] {
            [
                ir_mat.emissive_color[0],
                ir_mat.emissive_color[1],
                ir_mat.emissive_color[2],
            ]
        } else {
            [1.0; 3]
        };
        surface.emissive_map = Some(Arc::new(em_img));
    }
    if let Some(r) = reflection {
        if let (Some(env), Some(mask)) = (ViewImage::from_ir(&r.env), ViewImage::from_ir(&r.mask)) {
            surface.reflection = Some(Arc::new(env));
            surface.reflection_mask = Some(Arc::new(mask));
        }
    }
    ResolvedSlotMaterial {
        material: ViewMaterial {
            name,
            base_color: ir_mat.base_color_tint,
            texture: image,
            normal_map: None,
            masked: ir_mat.blend_mode == BlendMode::Masked,
            blend_mode: ir_mat.blend_mode,
            alpha_cutoff: ir_mat.alpha_cutoff,
            unlit: ir_mat.unlit,
            one_sided: false,
            surface,
        },
        summary,
    }
}

fn ue3_slot_material(
    name: &str,
    res: unrealizer_core::convert::map::ResolvedUe3Material,
) -> ResolvedSlotMaterial {
    let mut slot = view_material_from_ir_parts(
        name,
        &res.material,
        res.diffuse.as_ref(),
        res.emissive.as_ref(),
        None,
        Some(res.summary),
    );
    slot.material.normal_map = res
        .normal
        .and_then(|n| n.to_gltf_normal())
        .as_ref()
        .and_then(ViewImage::from_ir)
        .map(Arc::new);
    slot
}

fn view_material_from_legacy_texture(
    tex: &unrealizer_core::ir::IrTexture,
    summary: Option<String>,
) -> anyhow::Result<ResolvedSlotMaterial> {
    use unrealizer_core::ir::material::{legacy_blend_mode, BlendMode};

    let image = ViewImage::from_ir(tex)
        .ok_or_else(|| anyhow!("texture {} has no decoded image mips", tex.name))?;
    let blend_mode = legacy_blend_mode(Some(tex), 0);
    Ok(ResolvedSlotMaterial {
        material: ViewMaterial {
            name: tex.name.clone(),
            base_color: [1.0; 4],
            texture: Some(Arc::new(image)),
            normal_map: None,
            masked: blend_mode == BlendMode::Masked,
            blend_mode,
            alpha_cutoff: 0.5,
            unlit: false,
            one_sided: false,
            surface: Surface::default(),
        },
        summary,
    })
}

fn ue45_slot_material(
    name: &str,
    resolved: &ResolvedMeshMaterials,
) -> anyhow::Result<ResolvedSlotMaterial> {
    let m = resolved
        .materials
        .first()
        .context("material slot is missing")?;
    let mut summary = format!(
        "UE4/5 Material blend={:?} two_sided={} unlit={} clip={:.2}",
        m.blend_mode, m.two_sided, m.unlit, m.alpha_cutoff
    );
    for warning in &resolved.warnings {
        summary.push_str(&format!(" ({warning})"));
    }
    let mut slot = view_material_from_ir_parts(
        name,
        m,
        resolved.diffuse_textures.first().and_then(Option::as_ref),
        resolved.emissive_textures.first().and_then(Option::as_ref),
        None,
        Some(summary),
    );
    slot.material.normal_map = resolved
        .normal_textures
        .first()
        .and_then(Option::as_ref)
        .and_then(ViewImage::from_ir)
        .map(Arc::new);
    if slot.material.surface.emissive_map.is_none() && m.emissive_map.is_none() {
        slot.material
            .surface
            .emissive
            .copy_from_slice(&m.emissive_color[..3]);
    }
    Ok(slot)
}

fn load_ue45_slot_material<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    mut load_pkg: F,
) -> anyhow::Result<ResolvedSlotMaterial>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    use unrealizer_core::assets::ue45;
    use unrealizer_core::ir::material::BlendMode;

    let find_by_class = |want_classes: &[&str]| {
        let fits = |e: &ExportEntry| {
            let class = export_class_name(&lp.package, e);
            want_classes.iter().any(|w| class.eq_ignore_ascii_case(w))
                && object.is_none_or(|o| e.object_name.eq_ignore_ascii_case(&o.name))
        };
        object
            .and_then(|o| o.export_index)
            .and_then(|i| lp.package.exports.get(i))
            .filter(|e| fits(e))
            .or_else(|| lp.package.exports.iter().find(|e| fits(e)))
    };

    let resolve_mat =
        |export_name: Option<&str>, load_pkg: &mut F| -> anyhow::Result<ResolvedSlotMaterial> {
            let res = ue45::material::resolve_material_slot(lp, export_name, load_pkg)
                .map_err(|e| anyhow!("failed to read material: {e}"))?;
            ue45_slot_material(export_name.unwrap_or("Material"), &res)
        };

    if let Some(obj) = object {
        if is_texture_class(&obj.class) {
            let exp = find_by_class(&[
                "Texture2D",
                "TextureCube",
                "TextureCubeArray",
                "Texture2DArray",
                "Cubemap",
                "Texture",
            ])
            .with_context(|| format!("texture {} not found", obj.name))?;
            let tex = lp.read_texture(exp)?;
            let image = ViewImage::from_ir(&tex)
                .ok_or_else(|| anyhow!("texture {} has no decoded image mips", tex.name))?;
            return Ok(ResolvedSlotMaterial {
                material: ViewMaterial {
                    name: tex.name,
                    base_color: [1.0; 4],
                    texture: Some(Arc::new(image)),
                    normal_map: None,
                    masked: false,
                    blend_mode: BlendMode::Opaque,
                    alpha_cutoff: 0.5,
                    unlit: false,
                    one_sided: false,
                    surface: Surface::default(),
                },
                summary: Some(format!("UE4/5 {}", obj.class)),
            });
        }
        if is_material_class(&obj.class) {
            return resolve_mat(Some(&obj.name), &mut load_pkg);
        }
        bail!("{} ({}) is not a texture or material", obj.name, obj.class);
    }

    if let Some(exp) = find_by_class(&[
        "Texture2D",
        "TextureCube",
        "TextureCubeArray",
        "Texture2DArray",
        "Cubemap",
        "Texture",
    ]) {
        let tex = lp.read_texture(exp)?;
        let image = ViewImage::from_ir(&tex)
            .ok_or_else(|| anyhow!("texture {} has no decoded image mips", tex.name))?;
        return Ok(ResolvedSlotMaterial {
            material: ViewMaterial {
                name: tex.name,
                base_color: [1.0; 4],
                texture: Some(Arc::new(image)),
                normal_map: None,
                masked: false,
                blend_mode: BlendMode::Opaque,
                alpha_cutoff: 0.5,
                unlit: false,
                one_sided: false,
                surface: Surface::default(),
            },
            summary: Some("UE4/5 Texture".into()),
        });
    }
    if let Some(exp) = find_by_class(&[
        "Material",
        "MaterialInstanceConstant",
        "MaterialInstanceTimeVarying",
    ]) {
        let name = exp.object_name.clone();
        return resolve_mat(Some(&name), &mut load_pkg);
    }
    bail!("package has no texture or material export")
}

/// Load a texture, shader, material, or image file as a [`ViewMaterial`] for a
/// mesh slot.
pub fn load_slot_material(
    path: &Path,
    object: Option<&PackageEntry>,
) -> anyhow::Result<ResolvedSlotMaterial> {
    use unrealizer_core::ir::material::BlendMode;

    if is_image_file(path) {
        const MAX_IMAGE_DIM: u32 = 4096;
        let dyn_img = image::open(path)
            .with_context(|| format!("failed to open image {}", path.display()))?;
        let dyn_img = if dyn_img.width() > MAX_IMAGE_DIM || dyn_img.height() > MAX_IMAGE_DIM {
            dyn_img.resize(
                MAX_IMAGE_DIM,
                MAX_IMAGE_DIM,
                image::imageops::FilterType::Triangle,
            )
        } else {
            dyn_img
        };
        let rgba = dyn_img.to_rgba8();
        let (width, height) = rgba.dimensions();
        let name = file_label(path);
        return Ok(ResolvedSlotMaterial {
            material: ViewMaterial {
                name: name.clone(),
                base_color: [1.0; 4],
                texture: Some(Arc::new(ViewImage {
                    name,
                    width,
                    height,
                    pixels: rgba.into_raw(),
                })),
                normal_map: None,
                masked: false,
                blend_mode: BlendMode::Opaque,
                alpha_cutoff: 0.5,
                unlit: false,
                one_sided: false,
                surface: Surface::default(),
            },
            summary: Some(format!("Image {}×{}", width, height)),
        });
    }

    let (pkg, data) =
        Package::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let generation = pkg.header.generation;
    if matches!(generation, EngineGeneration::Ue4 | EngineGeneration::Ue5) {
        let _serial = ARCHIVE_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let lp = unrealizer_core::archive::LoadedPackage::open(path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let content_root = path.ancestors().find(|a| {
            a.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("content"))
        });
        return load_ue45_slot_material(&lp, object, |rel| {
            unrealizer_core::convert::character::open_relative_content_package(content_root, rel)
        });
    }

    let (idx, obj_name, obj_class) = if let Some(obj) = object {
        if !is_material_or_texture_class(&obj.class) {
            bail!("{} ({}) is not a texture or material", obj.name, obj.class);
        }
        let idx = obj.find(&pkg).with_context(|| {
            format!(
                "{} ({}) not found in {}",
                obj.name,
                obj.class,
                path.display()
            )
        })?;
        (idx, obj.name.clone(), obj.class.clone())
    } else {
        pkg.exports
            .iter()
            .enumerate()
            .find_map(|(i, e)| {
                let class = export_class_name(&pkg, e);
                is_texture_class(&class).then(|| (i, e.object_name.clone(), class))
            })
            .or_else(|| {
                pkg.exports.iter().enumerate().find_map(|(i, e)| {
                    let class = export_class_name(&pkg, e);
                    is_material_class(&class).then(|| (i, e.object_name.clone(), class))
                })
            })
            .with_context(|| format!("no texture or material export in {}", path.display()))?
    };

    if generation == EngineGeneration::Ue1 && is_ue1_procedural_wrapper(&obj_class) {
        if let Some((tex, src_name)) = resolve_ue1_procedural_texture(&pkg, &data, idx) {
            let mut resolved = view_material_from_legacy_texture(
                &tex,
                Some(format!("UE1 {obj_class} -> {src_name}")),
            )?;
            resolved.material.name = obj_name;
            return Ok(resolved);
        }
    }

    if generation == EngineGeneration::Ue2
        && unrealizer_core::assets::ue2::material::is_ue2_material_class(&obj_class)
    {
        let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
        let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
        if let Some(res) = unrealizer_core::convert::map::resolve_ue2_material_export(
            &pkg,
            &data,
            idx,
            &mut search,
        ) {
            let tex = res.diffuse.as_ref().or(res.emissive.as_ref());
            let emissive = if res.diffuse.is_some() {
                res.emissive.as_ref()
            } else {
                None
            };
            return Ok(view_material_from_ir_parts(
                &obj_name,
                &res.material,
                tex,
                emissive,
                res.reflection.as_ref(),
                Some(res.summary),
            ));
        }
    }

    if generation == EngineGeneration::Ue3 && is_material_class(&obj_class) {
        let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
        let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
        if let Some(res) = unrealizer_core::convert::map::resolve_ue3_material_export(
            &pkg,
            &data,
            idx,
            &mut search,
        ) {
            return Ok(ue3_slot_material(&obj_name, res));
        }
    }

    if is_texture_class(&obj_class) {
        let tex = unrealizer_core::assets::read_texture(&data, &pkg, idx)?;
        return view_material_from_legacy_texture(&tex, Some(format!("{generation} {obj_class}")));
    }

    if let Ok(tex) = unrealizer_core::assets::read_texture(&data, &pkg, idx)
        .or_else(|_| pkg.texture_by_name(&obj_name, &data))
    {
        return view_material_from_legacy_texture(&tex, Some(format!("{generation} {obj_class}")));
    }

    bail!("could not resolve {obj_name} ({obj_class}) to a displayable material")
}

/// Load a `.uasset` texture or material from inside a `.pak`/`.utoc` archive
/// for assignment to a mesh slot.
pub fn load_slot_material_from_archive(
    archive_path: &Path,
    entry_path: &str,
) -> anyhow::Result<ResolvedSlotMaterial> {
    use unrealizer_core::package::ue_version;

    let _serial = ARCHIVE_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let key = parsed_aes_key()?;
    let vfs = unrealizer_core::archive::GameFiles::open(&[archive_path.to_path_buf()], key)
        .map_err(|e| anyhow!("{e}"))?;

    let prev = ue_version::default_version();
    let _guard = if vfs.detect_ut4() && prev.is_none() {
        ue_version::set_default(Some(ue_version::UT4));
        Some(UeVersionGuard {
            prev,
            applied: ue_version::UT4,
        })
    } else {
        None
    };
    let lp = vfs
        .load_package(entry_path)
        .map_err(|e| anyhow!("failed to open {entry_path}: {e}"))?;
    load_ue45_slot_material(&lp, None, |rel| vfs.load_package(rel))
}

/// List all texture, shader, and material exports inside a package.
pub fn list_package_materials(path: &Path) -> anyhow::Result<Vec<PackageEntry>> {
    let listing = list_package(path)?;
    Ok(listing
        .viewable
        .into_iter()
        .filter(|e| is_material_or_texture_class(&e.class))
        .collect())
}

/// Fast list of nearby texture/material packages for `model_path` without
/// parsing sibling files. Starts with `model_path` itself (if expandable) and
/// its imported `.utx` packages, followed by sibling/Textures folder candidates.
pub fn candidate_material_packages(model_path: &Path) -> Vec<PathBuf> {
    const MAX_CANDIDATES: usize = 2048;
    const MAT_EXTS: &[&str] = &["utx", "upk", "ukx", "usx", "u", "uasset"];

    let mut out: Vec<PathBuf> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let push_unique = |out: &mut Vec<PathBuf>, seen: &mut Vec<PathBuf>, p: PathBuf| {
        if out.len() >= MAX_CANDIDATES {
            return;
        }
        let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
        if !seen.contains(&canon) {
            seen.push(canon);
            out.push(p);
        }
    };

    if is_expandable_package(model_path) {
        push_unique(&mut out, &mut seen, model_path.to_path_buf());
        if let Ok((pkg, _)) = Package::open(model_path) {
            for imp in imported_texture_packages(model_path, &pkg) {
                push_unique(&mut out, &mut seen, imp);
            }
        }
    }

    if let Some(dir) = model_path.parent() {
        let mut siblings: Vec<PathBuf> = Vec::new();
        for folder in [
            dir.to_path_buf(),
            dir.join("../Textures"),
            dir.join("../textures"),
        ] {
            let Ok(entries) = std::fs::read_dir(&folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() && MAT_EXTS.contains(&extension(&p).as_str()) {
                    siblings.push(p);
                }
            }
        }
        siblings.sort_by_key(|p| {
            (
                file_label(p).to_ascii_lowercase(),
                p.to_string_lossy().to_ascii_lowercase(),
            )
        });
        for p in siblings {
            push_unique(&mut out, &mut seen, p);
            if out.len() >= MAX_CANDIDATES {
                break;
            }
        }
    }
    out
}

fn load_ue45_material_asset<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    export_name: Option<&str>,
    source: String,
    mut load_pkg: F,
) -> anyhow::Result<LoadedAsset>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    use unrealizer_core::assets::ue45;

    let res = ue45::material::read_material(lp, export_name, &mut load_pkg)
        .map_err(|e| anyhow!("failed to read material in {source}: {e}"))?;
    if let Some(pkg_path) = &res.diffuse_package {
        if let Ok(tp) = load_pkg(pkg_path) {
            if let Some(exp) = tp.package.exports.iter().find(|e| {
                let c = export_class_name(&tp.package, e);
                is_texture_class(&c)
                    && res
                        .material
                        .base_color_map
                        .as_deref()
                        .is_none_or(|o| e.object_name.eq_ignore_ascii_case(o))
            }) {
                if let Ok(tex) = tp.read_texture(exp) {
                    let mut vt = view_texture_from_ir(
                        &tex,
                        format!("{source} › {}", res.material.name),
                        ue45_texture_label(&tp.package, exp),
                    )?;
                    let m = &res.material;
                    vt.shader_summary = Some(format!(
                        "UE4/5 Material blend={:?} two_sided={} unlit={} clip={:.2} rough={:.2} metal={:.2}",
                        m.blend_mode,
                        m.two_sided,
                        m.unlit,
                        m.alpha_cutoff,
                        m.roughness,
                        m.metallic
                    ));
                    return Ok(LoadedAsset::Texture(vt));
                }
            }
        }
    }
    let m = &res.material;
    let summary = format!(
        "Material: {}\nSource: {}\nBlendMode: {:?}\nTwoSided: {}\nBaseColorTint: [{:.3}, {:.3}, {:.3}, {:.3}]\nRoughness: {:.3}\nMetallic: {:.3}\nBaseColorMap: {}\nNormalMap: {}\nEmissiveMap: {}\nOpacityMap: {}\nDiffusePackage: {}\nNormalPackage: {}\n",
        m.name,
        m.source_name,
        m.blend_mode,
        m.two_sided,
        m.base_color_tint[0],
        m.base_color_tint[1],
        m.base_color_tint[2],
        m.base_color_tint[3],
        m.roughness,
        m.metallic,
        m.base_color_map.as_deref().unwrap_or("(none)"),
        m.normal_map.as_deref().unwrap_or("(none)"),
        m.emissive_map.as_deref().unwrap_or("(none)"),
        m.opacity_map.as_deref().unwrap_or("(none)"),
        res.diffuse_package.as_deref().unwrap_or("(none)"),
        res.normal_package.as_deref().unwrap_or("(none)"),
    );
    Ok(LoadedAsset::Text(ViewText {
        name: m.name.clone(),
        source,
        path: None,
        saved: summary.clone(),
        text: summary,
        language: "Material".into(),
    }))
}

fn load_ue45_asset_from_loaded<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    source: String,
    external_actors: Option<&[String]>,
    anims: Option<Ue45Anims<'_>>,
    load_pkg: F,
) -> anyhow::Result<LoadedAsset>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    use unrealizer_core::assets::ue45;

    let find_by_class = |want_classes: &[&str]| {
        let fits = |e: &ExportEntry| {
            let class = export_class_name(&lp.package, e);
            want_classes.iter().any(|w| class.eq_ignore_ascii_case(w))
                && object.is_none_or(|o| e.object_name.eq_ignore_ascii_case(&o.name))
        };
        object
            .and_then(|o| o.export_index)
            .and_then(|i| lp.package.exports.get(i))
            .filter(|e| fits(e))
            .or_else(|| lp.package.exports.iter().find(|e| fits(e)))
    };

    if let Some(obj) = object {
        if obj.class.eq_ignore_ascii_case("Class") {
            return Err(anyhow!(
                "cooked UE4/UE5 packages do not contain UnrealScript source"
            ));
        }
        if is_texture_class(&obj.class) {
            let exp = find_by_class(&[
                "Texture2D",
                "TextureCube",
                "TextureCubeArray",
                "Texture2DArray",
                "Cubemap",
                "Texture",
            ])
            .with_context(|| format!("texture {} not found in {source}", obj.name))?;
            let tex = lp.read_texture(exp)?;
            return Ok(LoadedAsset::Texture(view_texture_from_ir(
                &tex,
                source,
                ue45_texture_label(&lp.package, exp),
            )?));
        }
        if is_material_class(&obj.class) {
            return load_ue45_material_asset(lp, Some(&obj.name), source, load_pkg);
        }
        if obj.class.eq_ignore_ascii_case("SoundWave") {
            let exp = find_by_class(&["SoundWave"])
                .with_context(|| format!("SoundWave {} not found in {source}", obj.name))?;
            let snd = ue45::sound::read_sound_wave(&lp.package, exp, &lp.data, lp.bulk.as_deref())?;
            return Ok(LoadedAsset::Audio(view_audio_from_ir(snd, source)));
        }
    }

    let has_mesh_or_map = object.is_some()
        || lp.package.exports.iter().any(|e| {
            let c = export_class_name(&lp.package, e);
            c.eq_ignore_ascii_case("Level")
                || c.eq_ignore_ascii_case("SkeletalMesh")
                || c.eq_ignore_ascii_case("StaticMesh")
        });
    if has_mesh_or_map {
        return Ok(LoadedAsset::Mesh(load_ue45_inner(
            lp,
            object,
            source,
            external_actors,
            load_pkg,
            anims,
        )?));
    }
    if let Some(exp) = find_by_class(&[
        "Texture2D",
        "TextureCube",
        "TextureCubeArray",
        "Texture2DArray",
        "Cubemap",
        "Texture",
    ]) {
        let tex = lp.read_texture(exp)?;
        return Ok(LoadedAsset::Texture(view_texture_from_ir(
            &tex,
            source,
            ue45_texture_label(&lp.package, exp),
        )?));
    }
    if let Some(exp) = find_by_class(&[
        "Material",
        "MaterialInstanceConstant",
        "MaterialInstanceTimeVarying",
    ]) {
        return load_ue45_material_asset(lp, Some(&exp.object_name), source, load_pkg);
    }
    if let Some(exp) = find_by_class(&["SoundWave"]) {
        let snd = ue45::sound::read_sound_wave(&lp.package, exp, &lp.data, lp.bulk.as_deref())?;
        return Ok(LoadedAsset::Audio(view_audio_from_ir(snd, source)));
    }
    bail!(
        "{source} holds {} objects, but none is a model, map, texture, material or sound the viewer can open",
        lp.package.exports.len()
    )
}

fn load_package_asset(path: &Path, object: Option<&PackageEntry>) -> anyhow::Result<LoadedAsset> {
    let (pkg, data) =
        Package::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let generation = pkg.header.generation;
    let source = format!("{generation} · {}", file_label(path));
    if matches!(generation, EngineGeneration::Ue4 | EngineGeneration::Ue5) {
        let _serial = ARCHIVE_LOAD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let lp = unrealizer_core::archive::LoadedPackage::open(path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let content_root = path.ancestors().find(|a| {
            a.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("content"))
        });
        let mut anims = loose_ue45_anims(content_root, |root, skeleton| {
            content_animations(&lp, object, root, skeleton)
        });
        return load_ue45_asset_from_loaded(&lp, object, source, None, Some(&mut anims), |rel| {
            unrealizer_core::convert::character::open_relative_content_package(content_root, rel)
        });
    }

    if let Some(obj) = object {
        let lower = obj.class.to_ascii_lowercase();
        match lower.as_str() {
            "class" => {
                return Ok(LoadedAsset::Script {
                    path: path.to_path_buf(),
                    class: Some(obj.name.clone()),
                });
            }
            "texture" | "texture2d" | "texturecube" | "cubemap" => {
                let idx = obj
                    .find(&pkg)
                    .with_context(|| format!("texture {} not found in {source}", obj.name))?;
                let tex = unrealizer_core::assets::read_texture(&data, &pkg, idx)?;
                return Ok(LoadedAsset::Texture(view_texture_from_ir(
                    &tex,
                    format!("{source} › {}", obj.name),
                    format!("{generation} {}", obj.class),
                )?));
            }
            "sound" | "soundnodewave" | "soundwave" | "music" => {
                let idx = obj
                    .find(&pkg)
                    .with_context(|| format!("sound {} not found in {source}", obj.name))?;
                let snd =
                    unrealizer_core::assets::sound::read_sound_export(&pkg, idx, &data, None)?;
                return Ok(LoadedAsset::Audio(view_audio_from_ir(
                    snd,
                    format!("{source} › {}", obj.name),
                )));
            }
            c if is_material_class(c) => {
                if generation == EngineGeneration::Ue1 && is_ue1_procedural_wrapper(c) {
                    if let Some(idx) = obj.find(&pkg) {
                        let class_label = export_class_name(&pkg, &pkg.exports[idx]);
                        if let Some((tex, src_name)) =
                            resolve_ue1_procedural_texture(&pkg, &data, idx)
                        {
                            let mut vt = view_texture_from_ir(
                                &tex,
                                format!("{source} › {}", obj.name),
                                format!("{generation} {class_label}"),
                            )?;
                            vt.shader_summary = Some(format!("UE1 {class_label} -> {src_name}"));
                            return Ok(LoadedAsset::Texture(vt));
                        }
                    }
                }
                if generation == EngineGeneration::Ue2 {
                    if let Some(idx) = obj.find(&pkg) {
                        let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
                        let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
                        if let Some(res) =
                            unrealizer_core::convert::map::resolve_ue2_material_export(
                                &pkg,
                                &data,
                                idx,
                                &mut search,
                            )
                        {
                            let summary = res.summary.clone();
                            if let Some(tex) = res.diffuse.or(res.emissive) {
                                let mut vt = view_texture_from_ir(
                                    &tex,
                                    format!("{source} › {}", obj.name),
                                    format!("{generation} {}", obj.class),
                                )?;
                                vt.shader_summary = Some(summary);
                                return Ok(LoadedAsset::Texture(vt));
                            }
                            let text = format!(
                                "Material: {}\nClass: {}\nSummary: {}\nBlend: {:?}\nUnlit: {}\nTwo-sided: {}\n",
                                obj.name,
                                obj.class,
                                summary,
                                res.material.blend_mode,
                                res.material.unlit,
                                res.material.two_sided
                            );
                            return Ok(LoadedAsset::Text(ViewText {
                                name: obj.name.clone(),
                                source,
                                path: None,
                                saved: text.clone(),
                                text,
                                language: obj.class.clone(),
                            }));
                        }
                    }
                }
                if generation == EngineGeneration::Ue3 {
                    if let Some(idx) = obj.find(&pkg) {
                        let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
                        let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
                        if let Some(res) =
                            unrealizer_core::convert::map::resolve_ue3_material_export(
                                &pkg,
                                &data,
                                idx,
                                &mut search,
                            )
                        {
                            let summary = res.summary.clone();
                            if let Some(tex) = res.diffuse {
                                let mut vt = view_texture_from_ir(
                                    &tex,
                                    format!("{source} › {}", obj.name),
                                    format!("{generation} {}", obj.class),
                                )?;
                                vt.shader_summary = Some(summary);
                                return Ok(LoadedAsset::Texture(vt));
                            }
                            let text = format!(
                                "Material: {}\nClass: {}\nSummary: {}\nBlend: {:?}\nUnlit: {}\nTwo-sided: {}\n",
                                obj.name,
                                obj.class,
                                summary,
                                res.material.blend_mode,
                                res.material.unlit,
                                res.material.two_sided
                            );
                            return Ok(LoadedAsset::Text(ViewText {
                                name: obj.name.clone(),
                                source,
                                path: None,
                                saved: text.clone(),
                                text,
                                language: obj.class.clone(),
                            }));
                        }
                    }
                }
                let fallback_tex = obj
                    .find(&pkg)
                    .and_then(|idx| unrealizer_core::assets::read_texture(&data, &pkg, idx).ok())
                    .or_else(|| pkg.texture_by_name(&obj.name, &data).ok());
                if let Some(tex) = fallback_tex {
                    return Ok(LoadedAsset::Texture(view_texture_from_ir(
                        &tex,
                        format!("{source} › {}", obj.name),
                        format!("{generation} {}", obj.class),
                    )?));
                }
                let summary = format!(
                    "Material: {}\nClass: {}\nPackage: {}\n",
                    obj.name,
                    obj.class,
                    path.display()
                );
                return Ok(LoadedAsset::Text(ViewText {
                    name: obj.name.clone(),
                    source,
                    path: None,
                    saved: summary.clone(),
                    text: summary,
                    language: obj.class.clone(),
                }));
            }
            _ => return Ok(LoadedAsset::Mesh(load_package(path, Some(obj))?)),
        }
    }

    // Default double-click on a UE1–UE3 package: pick the richest viewer automatically.
    let has_mesh_or_map = pkg
        .exports
        .iter()
        .any(|e| is_mesh_or_map_class(&export_class_name(&pkg, e)));
    if has_mesh_or_map {
        return Ok(LoadedAsset::Mesh(load_package(path, None)?));
    }
    if let Some((idx, class, name)) = pkg.exports.iter().enumerate().find_map(|(i, e)| {
        let c = export_class_name(&pkg, e);
        matches!(
            c.to_ascii_lowercase().as_str(),
            "texture" | "texture2d" | "texturecube" | "cubemap"
        )
        .then(|| (i, c, e.object_name.clone()))
    }) {
        let tex = unrealizer_core::assets::read_texture(&data, &pkg, idx)?;
        return Ok(LoadedAsset::Texture(view_texture_from_ir(
            &tex,
            format!("{source} › {name}"),
            format!("{generation} {class}"),
        )?));
    }
    if generation == EngineGeneration::Ue2 {
        let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
        let mut search = unrealizer_core::convert::map::PackageSearch::new(dirs);
        for (idx, e) in pkg.exports.iter().enumerate() {
            let class = export_class_name(&pkg, e);
            if unrealizer_core::assets::ue2::material::is_ue2_material_class(&class) {
                if let Some(res) = unrealizer_core::convert::map::resolve_ue2_material_export(
                    &pkg,
                    &data,
                    idx,
                    &mut search,
                ) {
                    let summary = res.summary.clone();
                    if let Some(tex) = res.diffuse.or(res.emissive) {
                        let mut vt = view_texture_from_ir(
                            &tex,
                            format!("{source} › {}", e.object_name),
                            format!("{generation} {class}"),
                        )?;
                        vt.shader_summary = Some(summary);
                        return Ok(LoadedAsset::Texture(vt));
                    }
                }
            }
        }
    }
    if let Some(idx) = pkg
        .exports
        .iter()
        .position(|e| unrealizer_core::assets::sound::is_sound_export(&pkg, e))
    {
        let name = pkg.exports[idx].object_name.clone();
        let snd = unrealizer_core::assets::sound::read_sound_export(&pkg, idx, &data, None)?;
        return Ok(LoadedAsset::Audio(view_audio_from_ir(
            snd,
            format!("{source} › {name}"),
        )));
    }
    if pkg
        .exports
        .iter()
        .any(|e| export_class_name(&pkg, e).eq_ignore_ascii_case("Class"))
    {
        return Ok(LoadedAsset::Script {
            path: path.to_path_buf(),
            class: None,
        });
    }
    bail!(
        "{source} holds {} objects, but none is a model, texture, sound or script class the viewer can open",
        pkg.exports.len()
    )
}

/// Load a file (optionally one named object inside a package) for 3D mesh display.
pub fn load(path: &Path, object: Option<&PackageEntry>) -> anyhow::Result<ViewMesh> {
    match extension(path).as_str() {
        "gltf" | "glb" => load_gltf(path),
        "3d" => load_vertex_mesh(path, None),
        "mac" => load_vertex_mesh(path, object.map(|o| o.name.as_str())),
        "psk" | "psa" => load_psk(path),
        "gem" => load_golem(path, object.map(|o| o.name.as_str())),
        "lin" if object.is_none() && unrealizer_core::assets::linear::is_ps2_linear_path(path) => {
            use unrealizer_core::convert::map::{
                default_search_dirs, load_linear_map, PackageSearch,
            };
            let data = std::fs::read(path)
                .with_context(|| format!("failed to read {}", path.display()))?;
            let mut search = PackageSearch::new(default_search_dirs(path, &[]));
            let map = load_linear_map(&path.display().to_string(), &data, &mut search)
                .context("failed to load PS2 linear-load map")?;
            Ok(view_map(path, map, file_label(path)))
        }
        _ if ue1::unreal_resource::is_unreal_resource_path(path) => {
            load_vertex_mesh(path, object.map(|o| o.name.as_str()))
        }
        _ => load_package(path, object),
    }
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A character closure (e.g. a mixer result) as a textured, animated mesh.
pub fn view_closure(
    closure: &unrealizer_core::ir::CharacterClosure,
    source: impl Into<String>,
) -> ViewMesh {
    let mut view = from_character(
        &closure.character,
        AssetKind::Character,
        source.into(),
        &closure.textures,
    );
    view.apply_ir_materials(&closure.materials, &closure.textures);
    view.apply_slot_maps(
        &closure.materials,
        &closure.normal_textures,
        &closure.emissive_textures,
    );
    view.apply_reflections(&closure.reflections);
    view
}

fn from_character(
    character: &IrCharacter,
    kind: AssetKind,
    source: String,
    textures: &[Option<unrealizer_core::ir::IrTexture>],
) -> ViewMesh {
    from_character_turned(character, kind, source, textures, Mat4::IDENTITY)
}

/// The half turn about Z that shows a mesh stored facing -Y from the front.
fn half_turn() -> Mat4 {
    Mat4::from_rotation_z(std::f32::consts::PI)
}

/// The display turn for a loose rigged model that lies down: stand it on its
/// feet (head above the root bone) and face it front (toes toward +Y). A
/// loose `.psk` has no placement of its own; bodies exported from a Y-up
/// tool lie on their back until an import script turns them. Identity when
/// the head is already above the root, or the skeleton has no `head` bone.
fn stand_up_turn(skeleton: &unrealizer_core::ir::IrSkeleton) -> Mat4 {
    let at = crate::scene::bind_positions(skeleton);
    let find = |tail: &str| {
        skeleton
            .bones
            .iter()
            .position(|b| b.name.trim().to_ascii_lowercase().ends_with(tail))
    };
    let (Some(head), Some(&root)) = (find("head"), at.first()) else {
        return Mat4::IDENTITY;
    };
    // The main axis of `v` as a signed unit vector.
    let main_axis = |v: Vec3| {
        let a = v.abs();
        if a.x >= a.y && a.x >= a.z {
            Vec3::X * v.x.signum()
        } else if a.y >= a.z {
            Vec3::Y * v.y.signum()
        } else {
            Vec3::Z * v.z.signum()
        }
    };
    let up = main_axis(at[head] - root);
    if up.z != 0.0 {
        return Mat4::IDENTITY;
    }
    let stand = Mat4::from_quat(glam::Quat::from_rotation_arc(up, Vec3::Z));
    let toe = skeleton.bones.iter().enumerate().find_map(|(i, b)| {
        let parent = usize::try_from(b.parent).ok().filter(|&p| p != i)?;
        let from = *at.get(parent)?;
        b.name
            .trim()
            .to_ascii_lowercase()
            .ends_with("toe")
            .then(|| stand.transform_vector3(at[i] - from))
    });
    let flat = toe
        .map(|t| Vec3::new(t.x, t.y, 0.0))
        .filter(|t| t.length() > 1e-3);
    let face = match flat.map(main_axis) {
        Some(f) if f == Vec3::NEG_Y => half_turn(),
        Some(f) if f.z == 0.0 && f != Vec3::Y => {
            Mat4::from_quat(glam::Quat::from_rotation_arc(f, Vec3::Y))
        }
        _ => Mat4::IDENTITY,
    };
    face * stand
}

/// `turn` spins the model for display after its own placement (a loose model
/// that needs a [`stand_up_turn`]).
fn from_character_turned(
    character: &IrCharacter,
    kind: AssetKind,
    source: String,
    textures: &[Option<unrealizer_core::ir::IrTexture>],
    turn: Mat4,
) -> ViewMesh {
    let mut view = ViewMesh::from_ir(&character.mesh, kind, source, textures);
    view.animation_names = character
        .animations
        .iter()
        .map(|a| a.name.clone())
        .collect();
    // UE2 RotOrigin tilt (pitch/roll): stand the mesh up like the engine and
    // the glTF export do.
    let base = character
        .mesh
        .legacy_placement
        .and_then(|p| p.upright_rotator())
        .map_or(Mat4::IDENTITY, |[pitch, yaw, roll]| {
            let [x, y, z] = unrealizer_core::ir::math::rotator_axes(pitch, yaw, roll);
            Mat4::from_cols(
                Vec3::from(x).extend(0.0),
                Vec3::from(y).extend(0.0),
                Vec3::from(z).extend(0.0),
                glam::Vec4::W,
            )
        });
    let base = turn * base;
    if base != Mat4::IDENTITY {
        for p in &mut view.positions {
            *p = base.transform_point3(Vec3::from(*p)).to_array();
        }
        for n in &mut view.normals {
            *n = base.transform_vector3(Vec3::from(*n)).to_array();
        }
        for b in &mut view.bones {
            b.position = base.transform_point3(b.position);
        }
    }
    view.skin =
        crate::anim::Skin::from_ir(&character.mesh, &character.skeleton, &character.animations)
            .map(|skin| Arc::new(skin.with_base(base)));
    if character.animations.is_empty() {
        name_vertex_animations(&mut view);
    }
    view
}

/// List a vertex mesh's frame sequences as its animations.
fn name_vertex_animations(view: &mut ViewMesh) {
    if let Some(skin) = &view.skin {
        view.animation_names = skin.animations.iter().map(|a| a.name.clone()).collect();
    }
}

fn load_package(path: &Path, object: Option<&PackageEntry>) -> anyhow::Result<ViewMesh> {
    let (pkg, data) =
        Package::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let generation = pkg.header.generation;
    let game = unrealizer_core::games::catalog::identify_package(&pkg.header, path)
        .first()
        .copied();
    let source = format!("{generation} · {}", file_label(path));
    let is_map = pkg
        .exports
        .iter()
        .any(|e| export_class_name(&pkg, e).eq_ignore_ascii_case("Level"));
    let ue45 = matches!(generation, EngineGeneration::Ue4 | EngineGeneration::Ue5);
    if is_map && selects_map(object) && !ue45 {
        let mut view = load_map(path, &pkg, &data, source)?;
        view.game = game;
        return Ok(view);
    }
    let wants_static = object.is_some_and(|o| o.class.eq_ignore_ascii_case("StaticMesh"));

    let mut view = match generation {
        EngineGeneration::Ue1 => {
            use unrealizer_core::convert::character::{
                load_ue1_skeletal_closure, load_ue1_vertex_closure,
            };

            let skins: Vec<(Package, Vec<u8>)> = imported_texture_packages(path, &pkg)
                .iter()
                .filter_map(|p| Package::open(p).ok())
                .collect();
            let mut skin_refs: Vec<(&Package, &[u8])> = vec![(&pkg, data.as_slice())];
            skin_refs.extend(skins.iter().map(|(p, d)| (p, d.as_slice())));
            let src = CharacterSource::Ue1Package {
                path: path.display().to_string(),
                package_name: file_label(path),
                object_name: object.map(|o| o.name.clone()),
            };
            let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
            let obj_name = object.map(|o| o.name.as_str());
            let skeletal = ue1::has_skeletal_mesh(&pkg, obj_name);
            let mut closure = if skeletal {
                load_ue1_skeletal_closure(src, &pkg, &data, obj_name, &skin_refs, &dirs)
            } else {
                load_ue1_vertex_closure(src, &pkg, &data, obj_name, &skin_refs, &dirs)
            }
            .with_context(|| format!("no readable mesh in {}", path.display()))?;
            if !skeletal {
                // A vertex mesh comes placed as the engine draws it (`RotOrigin`
                // baked in), facing +X.
                turn_vertex_mesh(&mut closure.character.mesh, quarter_turn);
            }
            let mut view = from_character(
                &closure.character,
                AssetKind::Character,
                source,
                &closure.textures,
            );
            view.apply_ir_materials(&closure.materials, &closure.textures);
            // UE1 packages have no separate normal/emissive slot maps (`apply_slot_maps` skipped).
            Ok(view)
        }
        EngineGeneration::Ue2 if wants_static => load_ue2_static(path, &pkg, &data, object, source),
        EngineGeneration::Ue2 => {
            // Characters first, with skins resolved from the package itself and
            // from imported texture packages found next to it (the CLI's
            // `--skins`, discovered automatically), then the static mesh.
            let skins: Vec<(Package, Vec<u8>)> = imported_texture_packages(path, &pkg)
                .iter()
                .filter_map(|p| Package::open(p).ok())
                .collect();
            let mut skin_refs: Vec<(&Package, &[u8])> = vec![(&pkg, data.as_slice())];
            skin_refs.extend(skins.iter().map(|(p, d)| (p, d.as_slice())));
            let closure = load_ue2_closure_at(
                CharacterSource::Ue2Package {
                    path: path.display().to_string(),
                    package_name: file_label(path),
                    object_name: object.map(|o| o.name.clone()),
                },
                &pkg,
                &data,
                object.map(|o| o.name.as_str()),
                object.and_then(|o| o.export_index),
                &skin_refs,
            );
            match closure {
                Ok(mut c) => {
                    let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
                    unrealizer_core::convert::character::resolve_ue2_slots_from_search(
                        &mut c, &pkg, &data, &dirs,
                    );
                    let mut view =
                        from_character(&c.character, AssetKind::Character, source, &c.textures);
                    view.apply_ir_materials(&c.materials, &c.textures);
                    view.apply_slot_maps(&c.materials, &c.normal_textures, &c.emissive_textures);
                    view.apply_reflections(&c.reflections);
                    Ok(view)
                }
                // Neither kind of mesh: keep the character error in the chain
                // so callers can tell "nothing here" from a failed read.
                Err(char_err) if static_mesh_index(&pkg, object).is_none() => {
                    Err(anyhow::Error::new(char_err)
                        .context(format!("no readable mesh in {}", path.display())))
                }
                Err(char_err) => {
                    load_ue2_static(path, &pkg, &data, object, source).map_err(|sm_err| {
                        anyhow!("no readable skeletal or static mesh: {char_err}; {sm_err}")
                    })
                }
            }
        }
        EngineGeneration::Ue3 if wants_static => load_ue3_static(path, &pkg, &data, object, source),
        EngineGeneration::Ue3 => {
            use unrealizer_core::convert::character::resolve_ue3_slots_from_search;
            let src = CharacterSource::Ue3Package {
                path: path.display().to_string(),
                package_name: file_label(path),
                object_name: object.map(|o| o.name.clone()),
            };
            let closure = load_ue3_closure_at(
                src,
                &pkg,
                &data,
                object.map(|o| o.name.as_str()),
                object.and_then(|o| o.export_index),
            );
            match closure {
                Ok(mut c) => {
                    let dirs = unrealizer_core::convert::map::default_search_dirs(path, &[]);
                    resolve_ue3_slots_from_search(&mut c, &pkg, &data, &dirs);
                    let mut view =
                        from_character(&c.character, AssetKind::Character, source, &c.textures);
                    view.apply_ir_materials(&c.materials, &c.textures);
                    view.apply_slot_maps(&c.materials, &c.normal_textures, &c.emissive_textures);
                    Ok(view)
                }
                // Neither kind of mesh: keep the character error in the chain
                // so callers can tell "nothing here" from a failed read.
                Err(char_err) if static_mesh_index(&pkg, object).is_none() => {
                    Err(anyhow::Error::new(char_err)
                        .context(format!("no readable mesh in {}", path.display())))
                }
                Err(char_err) => {
                    load_ue3_static(path, &pkg, &data, object, source).map_err(|sm_err| {
                        anyhow!(
                            "no readable mesh in {}: {char_err}; {sm_err}",
                            path.display()
                        )
                    })
                }
            }
        }
        EngineGeneration::Ue4 | EngineGeneration::Ue5 => load_ue45(path, object, source),
    }?;
    if view.game.is_none() {
        view.game = game;
    }
    Ok(view)
}

/// The static mesh `object` stands for, or the package's first one.
fn static_mesh_index(pkg: &Package, object: Option<&PackageEntry>) -> Option<usize> {
    let is_static = |e: &ExportEntry| export_class_name(pkg, e).eq_ignore_ascii_case("StaticMesh");
    object
        .and_then(|o| o.find(pkg))
        .filter(|&i| is_static(&pkg.exports[i]))
        .or_else(|| {
            pkg.exports.iter().position(|e| {
                is_static(e) && object.is_none_or(|o| e.object_name.eq_ignore_ascii_case(&o.name))
            })
        })
}

fn load_ue2_static(
    path: &Path,
    pkg: &Package,
    data: &[u8],
    object: Option<&PackageEntry>,
    source: String,
) -> anyhow::Result<ViewMesh> {
    use unrealizer_core::convert::map::{default_search_dirs, load_static_mesh_at, PackageSearch};

    let index = static_mesh_index(pkg, object)
        .ok_or_else(|| anyhow!("no StaticMesh export in {}", path.display()))?;
    let name = &pkg.exports[index].object_name;
    let mut search = PackageSearch::new(default_search_dirs(path, &[]));
    let closure = load_static_mesh_at(pkg, data, index, &mut search)
        .with_context(|| format!("failed to load StaticMesh {name}"))?;
    let mut view = ViewMesh::from_ir(
        &closure.mesh,
        AssetKind::StaticMesh,
        source,
        &closure.textures,
    );
    view.apply_ir_materials(&closure.materials, &closure.textures);
    Ok(view)
}

fn load_ue3_static(
    path: &Path,
    pkg: &Package,
    data: &[u8],
    object: Option<&PackageEntry>,
    source: String,
) -> anyhow::Result<ViewMesh> {
    use unrealizer_core::convert::map::{
        default_search_dirs, load_ue3_static_mesh_at, PackageSearch,
    };

    let index = static_mesh_index(pkg, object)
        .ok_or_else(|| anyhow!("no StaticMesh export in {}", path.display()))?;
    let name = &pkg.exports[index].object_name;
    let mut search = PackageSearch::new(default_search_dirs(path, &[]));
    let closure = load_ue3_static_mesh_at(pkg, data, index, &mut search)
        .with_context(|| format!("failed to read StaticMesh {name} in {}", path.display()))?;
    let mut view = ViewMesh::from_ir(
        &closure.mesh,
        AssetKind::StaticMesh,
        source,
        &closure.textures,
    );
    view.apply_ir_materials(&closure.materials, &closure.textures);
    view.apply_slot_maps(
        &closure.materials,
        &closure.normal_textures,
        &closure.emissive_textures,
    );
    Ok(view)
}

/// A cooked UE4/UE5 map, static mesh, or skeletal mesh from an already-loaded
/// package, resolving materials and referenced assets through `load_pkg`.
pub fn load_ue45_loaded<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    source: String,
    load_pkg: F,
) -> anyhow::Result<ViewMesh>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    load_ue45_loaded_with_actors(lp, object, source, None, load_pkg)
}

/// [`load_ue45_loaded`] for a skeletal mesh, with the animations `anims`
/// returns for its skeleton.
pub fn load_ue45_loaded_animated<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    source: String,
    load_pkg: F,
    anims: Ue45Anims<'_>,
) -> anyhow::Result<ViewMesh>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    load_ue45_inner(lp, object, source, None, load_pkg, Some(anims))
}

/// Like [`load_ue45_loaded`], with explicit World Partition `__ExternalActors__`
/// package paths (`Some(...)` for `.pak`/`.utoc` archives; `None` for loose
/// disk `.umap`s to walk `__ExternalActors__` on disk).
pub fn load_ue45_loaded_with_actors<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    source: String,
    external_actors: Option<&[String]>,
    load_pkg: F,
) -> anyhow::Result<ViewMesh>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    load_ue45_inner(lp, object, source, external_actors, load_pkg, None)
}

/// Supplies a skeletal mesh's animations once its skeleton is read.
pub type Ue45Anims<'a> =
    &'a mut dyn FnMut(&unrealizer_core::ir::IrSkeleton) -> Vec<unrealizer_core::ir::IrAnimSequence>;

fn ue45_character(
    mesh: unrealizer_core::ir::IrSkeletalMesh,
    anims: Option<Ue45Anims<'_>>,
) -> IrCharacter {
    let mut character = IrCharacter::new(mesh.name.clone());
    character.skeleton = mesh.skeleton.clone();
    character.mesh = mesh;
    if let Some(anims) = anims {
        character.animations = anims(&character.skeleton);
    }
    character
}

fn load_ue45_inner<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    source: String,
    external_actors: Option<&[String]>,
    mut load_pkg: F,
    anims: Option<Ue45Anims<'_>>,
) -> anyhow::Result<ViewMesh>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    use unrealizer_core::assets::ue45;

    let game =
        unrealizer_core::games::catalog::identify_package(&lp.package.header, Path::new(&lp.path))
            .first()
            .copied();

    let is_map = selects_map(object)
        && lp
            .package
            .exports
            .iter()
            .any(|e| export_class_name(&lp.package, e).eq_ignore_ascii_case("Level"));
    if is_map {
        let mut view = load_ue45_map(lp, source, external_actors, &mut load_pkg)?;
        view.game = game;
        return Ok(view);
    }

    let fits_mesh = |e: &ExportEntry| {
        let class = export_class_name(&lp.package, e);
        let is_mesh =
            class.eq_ignore_ascii_case("StaticMesh") || class.eq_ignore_ascii_case("SkeletalMesh");
        is_mesh
            && object.is_none_or(|o| {
                e.object_name.eq_ignore_ascii_case(&o.name)
                    && (o.class.is_empty() || class.eq_ignore_ascii_case(&o.class))
            })
    };
    let export = object
        .and_then(|o| o.export_index)
        .and_then(|i| lp.package.exports.get(i))
        .filter(|e| fits_mesh(e))
        .or_else(|| lp.package.exports.iter().find(|e| fits_mesh(e)))
        .with_context(|| format!("no static or skeletal mesh in {source}"))?;

    let is_skeletal = export_class_name(&lp.package, export).eq_ignore_ascii_case("SkeletalMesh");
    let mesh = if is_skeletal {
        ue45::skeletal_mesh::read_skeletal_mesh(&lp.package, export, &lp.data, lp.bulk.as_deref())?
    } else {
        ue45::static_mesh::read_static_mesh(&lp.package, export, &lp.data, lp.bulk.as_deref())?
    };

    let mut mat_cache = ue45::material::MaterialCache::default();
    let res =
        ue45::material::resolve_mesh_materials_cached(lp, &mesh, &mut mat_cache, &mut load_pkg);

    let mut view = if is_skeletal {
        let character = ue45_character(mesh, anims);
        from_character(
            &character,
            AssetKind::Character,
            source,
            &res.diffuse_textures,
        )
    } else {
        ViewMesh::from_ir(&mesh, AssetKind::StaticMesh, source, &res.diffuse_textures)
    };
    apply_ue45_materials(&mut view, &res);
    view.game = game;
    Ok(view)
}

fn apply_ue45_materials(view: &mut ViewMesh, resolved: &ResolvedMeshMaterials) {
    use unrealizer_core::ir::material::BlendMode;
    for (slot, ir_mat) in resolved.materials.iter().enumerate() {
        if let Some(vm) = view.materials.get_mut(slot) {
            if !ir_mat.name.is_empty() {
                vm.name = ir_mat.name.clone();
            }
            vm.base_color = ir_mat.base_color_tint;
            vm.blend_mode = ir_mat.blend_mode;
            vm.masked = matches!(ir_mat.blend_mode, BlendMode::Masked);
            vm.alpha_cutoff = ir_mat.alpha_cutoff;
            vm.unlit = ir_mat.unlit;
            if (ir_mat.roughness - 0.8).abs() > 1e-4 {
                vm.surface.roughness = ir_mat.roughness.clamp(0.04, 1.0);
            }
            if ir_mat.metallic > 0.0 {
                vm.surface.metallic = ir_mat.metallic.clamp(0.0, 1.0);
            }
            if ir_mat.emissive_color[..3] != [0.0; 3] {
                vm.surface.emissive = [
                    ir_mat.emissive_color[0],
                    ir_mat.emissive_color[1],
                    ir_mat.emissive_color[2],
                ];
            }
        }
    }
    for (vm, tex) in view.materials.iter_mut().zip(&resolved.normal_textures) {
        vm.normal_map = tex.as_ref().and_then(ViewImage::from_ir).map(Arc::new);
    }
    for (vm, tex) in view.materials.iter_mut().zip(&resolved.emissive_textures) {
        if let Some(img) = tex.as_ref().and_then(ViewImage::from_ir) {
            if vm.surface.emissive == [0.0; 3] {
                vm.surface.emissive = [1.0; 3];
            }
            vm.surface.emissive_map = Some(Arc::new(img));
        }
    }
}

/// Short material names repeat across packages. Deduplicate only slots whose
/// surface settings and all decoded texture channels match.
fn map_slot(
    dedup: &mut HashMap<String, Vec<usize>>,
    merged: &mut ResolvedMeshMaterials,
    mat: IrMaterial,
    [diffuse, normal, emissive]: [Option<IrTexture>; 3],
) -> usize {
    fn image(t: &Option<IrTexture>) -> Option<(u32, u32, &[u8])> {
        let mip = t.as_ref()?.base()?;
        Some((mip.width, mip.height, &mip.pixels))
    }
    let same = dedup.entry(format!("{mat:?}")).or_default();
    if let Some(&i) = same.iter().find(|&&i| {
        image(&merged.diffuse_textures[i]) == image(&diffuse)
            && image(&merged.normal_textures[i]) == image(&normal)
            && image(&merged.emissive_textures[i]) == image(&emissive)
    }) {
        return i;
    }
    let slot = merged.materials.len();
    same.push(slot);
    merged.materials.push(mat);
    merged.diffuse_textures.push(diffuse);
    merged.normal_textures.push(normal);
    merged.emissive_textures.push(emissive);
    slot
}

fn load_ue45_map<F>(
    lp: &unrealizer_core::archive::LoadedPackage,
    source: String,
    external_actors: Option<&[String]>,
    load_pkg: &mut F,
) -> anyhow::Result<ViewMesh>
where
    F: FnMut(&str) -> unrealizer_core::Result<unrealizer_core::archive::LoadedPackage>,
{
    use unrealizer_core::assets::ue45;
    use unrealizer_core::ir::math::rotator_axes;
    use unrealizer_core::ir::IrSkeletalMesh;

    let mut level = ue45::level::read_level(&lp.package, &lp.data)
        .with_context(|| format!("failed to read level {source}"))?;
    let from_disk = external_actors.is_none();
    match external_actors {
        Some(paths) => {
            for ext_path in paths {
                if let Ok(ext) = load_pkg(ext_path) {
                    if let Ok(sub) = ue45::level::read_level(&ext.package, &ext.data) {
                        level.extend(sub, Some((ext_path, &ext.package)));
                    }
                }
            }
        }
        None if !lp.path.is_empty() => {
            for ext_file in ue45::level::external_actor_files_on_disk(Path::new(&lp.path)) {
                let label = ext_file.display().to_string();
                if let Ok(ext) = unrealizer_core::archive::LoadedPackage::open(&ext_file) {
                    if let Ok(sub) = ue45::level::read_level(&ext.package, &ext.data) {
                        level.extend(sub, Some((&label, &ext.package)));
                    }
                }
            }
        }
        None => {}
    }
    let map_name = Path::new(&lp.path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Map".into());
    let mut merged = IrSkeletalMesh::new(map_name);
    let mut merged_slots = ResolvedMeshMaterials::default();
    let mut mat_cache = ue45::material::MaterialCache::default();

    for tile in &level.landscapes {
        let hm = if let Some(exp_idx) = tile.heightmap_export {
            lp.package
                .exports
                .get(exp_idx)
                .and_then(|e| lp.read_texture(e).ok())
        } else if let Some((ref pkg_path, ref obj_name)) = tile.heightmap_package {
            let loaded = if from_disk && Path::new(pkg_path).is_file() {
                unrealizer_core::archive::LoadedPackage::open(Path::new(pkg_path)).ok()
            } else {
                load_pkg(pkg_path).ok()
            };
            loaded.and_then(|hp| {
                let exp = hp.package.exports.iter().find(|e| {
                    export_class_name(&hp.package, e).eq_ignore_ascii_case("Texture2D")
                        && e.object_name.eq_ignore_ascii_case(obj_name)
                })?;
                hp.read_texture(exp).ok()
            })
        } else {
            None
        };
        if let Some(tex) = hm {
            if let Some(mut lmesh) = ue45::level::build_landscape_mesh(tile, &tex) {
                let base = merged_slots.materials.len();
                merged_slots
                    .materials
                    .push(IrMaterial::new(tile.name.clone()));
                merged_slots.diffuse_textures.push(None);
                merged_slots.normal_textures.push(None);
                merged_slots.emissive_textures.push(None);
                for s in &mut lmesh.sections {
                    s.material_index = base as i32;
                }
                append_mesh(&mut merged, &lmesh, Mat4::IDENTITY);
            }
        }
    }

    const MAX_VIEWER_MAP_VERTS: usize = 4_000_000;
    let mut slot_dedup = HashMap::new();
    let mut mesh_cache: HashMap<(String, String), Option<IrSkeletalMesh>> = HashMap::new();
    for p in &level.placements {
        if p.actor.hidden {
            continue;
        }
        let key = (
            p.mesh_package.to_ascii_lowercase(),
            p.mesh_name.to_ascii_lowercase(),
        );
        if !mesh_cache.contains_key(&key) {
            let decoded = load_pkg(&p.mesh_package).ok().and_then(|mlp| {
                let export = mlp
                    .package
                    .exports
                    .iter()
                    .find(|e| {
                        let class = export_class_name(&mlp.package, e);
                        let is_mesh = class.eq_ignore_ascii_case("StaticMesh")
                            || class.eq_ignore_ascii_case("SkeletalMesh");
                        is_mesh
                            && (p.mesh_name.is_empty()
                                || e.object_name.eq_ignore_ascii_case(&p.mesh_name))
                    })
                    .or_else(|| {
                        if p.mesh_name.is_empty() {
                            mlp.package.exports.iter().find(|e| {
                                let class = export_class_name(&mlp.package, e);
                                class.eq_ignore_ascii_case("StaticMesh")
                                    || class.eq_ignore_ascii_case("SkeletalMesh")
                            })
                        } else {
                            None
                        }
                    })?;
                let mut m = if export_class_name(&mlp.package, export)
                    .eq_ignore_ascii_case("SkeletalMesh")
                {
                    ue45::skeletal_mesh::read_skeletal_mesh(
                        &mlp.package,
                        export,
                        &mlp.data,
                        mlp.bulk.as_deref(),
                    )
                    .ok()?
                } else {
                    ue45::static_mesh::read_static_mesh(
                        &mlp.package,
                        export,
                        &mlp.data,
                        mlp.bulk.as_deref(),
                    )
                    .ok()?
                };
                let mut res = ue45::material::resolve_mesh_materials_cached(
                    &mlp,
                    &m,
                    &mut mat_cache,
                    load_pkg,
                );
                let needed = m
                    .sections
                    .iter()
                    .filter_map(|s| usize::try_from(s.material_index).ok())
                    .max()
                    .map_or(0, |idx| idx + 1)
                    .max(res.materials.len())
                    .max(1);
                while res.materials.len() < needed {
                    res.materials
                        .push(IrMaterial::new(format!("Slot{}", res.materials.len())));
                }
                res.diffuse_textures.resize(needed, None);
                res.normal_textures.resize(needed, None);
                res.emissive_textures.resize(needed, None);
                let textures = res
                    .diffuse_textures
                    .into_iter()
                    .zip(res.normal_textures)
                    .zip(res.emissive_textures);
                let slot_remap: Vec<_> = res
                    .materials
                    .into_iter()
                    .zip(textures)
                    .map(|(mat, ((diffuse, normal), emissive))| {
                        map_slot(
                            &mut slot_dedup,
                            &mut merged_slots,
                            mat,
                            [diffuse, normal, emissive],
                        )
                    })
                    .collect();
                for s in &mut m.sections {
                    let local = usize::try_from(s.material_index).unwrap_or(0);
                    let mapped = slot_remap.get(local).copied().unwrap_or(local);
                    s.material_index = mapped as i32;
                }
                m.materials.clear();
                Some(m)
            });
            mesh_cache.insert(key.clone(), decoded);
        }
        if let Some(Some(mesh)) = mesh_cache.get(&key) {
            if merged.vertices.len().saturating_add(mesh.vertices.len()) > MAX_VIEWER_MAP_VERTS {
                tracing::warn!(
                    "viewer map {source} hit vertex cap ({MAX_VIEWER_MAP_VERTS}); stopping remaining placements"
                );
                break;
            }
            let [x, y, z] = rotator_axes(
                p.actor.rotation[0],
                p.actor.rotation[1],
                p.actor.rotation[2],
            );
            let scale = Vec3::from(p.actor.draw_scale3d) * p.actor.draw_scale;
            let xf = Mat4::from_translation(Vec3::from(p.actor.location))
                * Mat4::from_cols(
                    Vec3::from(x).extend(0.0),
                    Vec3::from(y).extend(0.0),
                    Vec3::from(z).extend(0.0),
                    glam::Vec4::W,
                )
                * Mat4::from_scale(scale);
            append_mesh(&mut merged, mesh, xf);
        }
    }
    for v in &mut merged.vertices {
        v.influences.clear();
    }
    if merged.vertices.is_empty() {
        bail!("no placed meshes decoded from {source}");
    }
    merged.materials.clear();
    let mut view = ViewMesh::from_ir(
        &merged,
        AssetKind::Map,
        source,
        &merged_slots.diffuse_textures,
    );
    apply_ue45_materials(&mut view, &merged_slots);
    Ok(view)
}

fn loose_ue45_anims<'a>(
    root: Option<&'a Path>,
    mut search: impl FnMut(&Path, &unrealizer_core::ir::IrSkeleton) -> Vec<unrealizer_core::ir::IrAnimSequence>
        + 'a,
) -> impl FnMut(&unrealizer_core::ir::IrSkeleton) -> Vec<unrealizer_core::ir::IrAnimSequence> + 'a {
    move |skeleton| root.map_or_else(Vec::new, |dir| search(dir, skeleton))
}

fn content_animations(
    lp: &unrealizer_core::archive::LoadedPackage,
    object: Option<&PackageEntry>,
    root: &Path,
    skeleton: &unrealizer_core::ir::IrSkeleton,
) -> Vec<unrealizer_core::ir::IrAnimSequence> {
    use unrealizer_core::convert::character::{load_ue45_content_animations, UE45_AUTO_ANIMATIONS};
    let name = object.map(|o| o.name.as_str());
    load_ue45_content_animations(lp, name, root, skeleton, None, UE45_AUTO_ANIMATIONS).0
}

/// A cooked UE4/UE5 static or skeletal mesh (the named export, else the
/// first mesh). Unversioned files need UNREALIZER_UE_VERSION (and
/// UNREALIZER_USMAP for unversioned properties).
fn load_ue45(
    path: &Path,
    object: Option<&PackageEntry>,
    source: String,
) -> anyhow::Result<ViewMesh> {
    let lp = unrealizer_core::archive::LoadedPackage::open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let content_root = path.ancestors().find(|a| {
        a.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("content"))
    });
    use unrealizer_core::convert::character::open_relative_content_package;
    let mut anims = loose_ue45_anims(content_root, |root, skeleton| {
        content_animations(&lp, object, root, skeleton)
    });
    load_ue45_loaded_animated(
        &lp,
        object,
        source,
        |rel| open_relative_content_package(content_root, rel),
        &mut anims,
    )
}

/// `.utx` files for the packages `pkg` imports, looked up in the package's
/// own folder and the game's sibling `Textures` folder.
pub(crate) fn imported_texture_packages(path: &Path, pkg: &Package) -> Vec<PathBuf> {
    let Some(dir) = path.parent() else {
        return Vec::new();
    };
    let mut wanted: Vec<String> = pkg
        .imports
        .iter()
        .filter(|i| i.class_name.eq_ignore_ascii_case("Package"))
        .map(|i| format!("{}.utx", i.object_name.to_ascii_lowercase()))
        .collect();
    // UC2 meshes import no skins: the game sets them in code.
    if pkg.header.is_uc2() {
        let file = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        wanted.extend(
            unrealizer_core::assets::ue2::uc2_skins::skin_packages(file)
                .into_iter()
                .map(str::to_ascii_lowercase),
        );
    }
    let mut found = Vec::new();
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
                    .any(|f: &PathBuf| f.file_name() == Some(&entry.file_name()))
            {
                found.push(entry.path());
            }
        }
    }
    found.truncate(16);
    found
}

/// Packages that `path` takes textures or materials from and that aren't
/// beside it or in its game's texture folders, with the game it is from.
/// Shown with Unreal Archive links when a mesh has no skin.
pub(crate) fn missing_material_packages(
    path: &Path,
) -> (Option<unrealizer_core::games::Game>, Vec<String>) {
    use unrealizer_core::package::ObjectRef;
    let Ok((pkg, _)) = Package::open(path) else {
        return (None, Vec::new());
    };
    let game = unrealizer_core::games::package_game(path);
    let found: Vec<String> = imported_texture_packages(path, &pkg)
        .iter()
        .filter_map(|p| p.file_stem())
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .collect();
    let own = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    for import in &pkg.imports {
        let class = import.class_name.to_ascii_lowercase();
        let is_material = [
            "texture", "material", "shader", "blend", "combiner", "panner",
        ]
        .iter()
        .any(|k| class.contains(k));
        if !is_material {
            continue;
        }
        // Walk out to the top-level package (bounded against loops).
        let mut root = import;
        for _ in 0..32 {
            match root.outer {
                ObjectRef::Import(i) => match pkg.imports.get(i as usize) {
                    Some(o) => root = o,
                    None => break,
                },
                _ => break,
            }
        }
        let name = root.object_name.clone();
        let lower = name.to_ascii_lowercase();
        if lower == own
            || found.contains(&lower)
            || out.iter().any(|o| o.eq_ignore_ascii_case(&name))
        {
            continue;
        }
        out.push(name);
    }
    out.truncate(8);
    (game, out)
}

/// A level: BSP world, terrains and every actor's mesh merged into one
/// mesh in world space, sharing the map's texture slots (so each texture
/// uploads once however many actors use it).
fn load_map(path: &Path, pkg: &Package, data: &[u8], source: String) -> anyhow::Result<ViewMesh> {
    use unrealizer_core::convert::map::{default_search_dirs, load_map, PackageSearch};

    let mut search = PackageSearch::new(default_search_dirs(path, &[]));
    let map = load_map(&path.display().to_string(), pkg, data, &mut search)
        .context("failed to load map")?;
    Ok(view_map(path, map, source))
}

fn view_map(
    path: &Path,
    map: unrealizer_core::convert::map::MapClosure,
    source: String,
) -> ViewMesh {
    use unrealizer_core::ir::math::rotator_axes;
    let mut merged = map.world.clone();
    merged.name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| map.world.name.clone());
    merged.skeleton = Default::default();
    merged.morph_targets.clear();
    for terrain in &map.terrains {
        append_mesh(&mut merged, terrain, Mat4::IDENTITY);
    }
    let mut placed = 0;
    for (actor, mesh) in &map.actors {
        let Some(mesh) = mesh.and_then(|i| map.placed_meshes.get(i)) else {
            continue;
        };
        let [x, y, z] = rotator_axes(actor.rotation[0], actor.rotation[1], actor.rotation[2]);
        let scale = Vec3::from(actor.draw_scale3d) * actor.draw_scale;
        let xf = Mat4::from_translation(Vec3::from(actor.location))
            * Mat4::from_cols(
                Vec3::from(x).extend(0.0),
                Vec3::from(y).extend(0.0),
                Vec3::from(z).extend(0.0),
                glam::Vec4::W,
            )
            * Mat4::from_scale(scale);
        append_mesh(&mut merged, mesh, xf);
        placed += 1;
    }
    for v in &mut merged.vertices {
        v.influences.clear();
    }
    let mut view = ViewMesh::from_ir(&merged, AssetKind::Map, source, &map.textures);
    view.apply_ir_materials(&map.materials, &map.textures);
    view.apply_slot_maps(&map.materials, &map.normal_textures, &map.emissive_textures);
    view.spawns = map
        .actors
        .iter()
        .filter(|(a, _)| a.class.contains("PlayerStart"))
        .map(|(a, _)| crate::scene::Spawn {
            position: Vec3::from(a.location),
            yaw: a.rotation[1] as f32 * std::f32::consts::TAU / 65536.0,
        })
        .collect();
    // Name slots after their textures even when the texture didn't resolve.
    for (slot, (name, _)) in map.texture_status.iter().enumerate() {
        if let Some(m) = view.materials.get_mut(slot) {
            m.name = name.clone();
        }
    }
    tracing::info!(
        "map {}: {} actors, {} placed meshes, {}/{} textures resolved",
        view.name,
        map.actors.len(),
        placed,
        map.texture_status.iter().filter(|(_, ok)| *ok).count(),
        map.texture_status.len()
    );
    view
}

/// Append `src` to `dst` transformed by `xf`, keeping its section slots.
fn append_mesh(
    dst: &mut unrealizer_core::ir::IrSkeletalMesh,
    src: &unrealizer_core::ir::IrSkeletalMesh,
    xf: Mat4,
) {
    let base = dst.vertices.len() as u32;
    let first = dst.indices.len() as u32;
    let nxf = xf.inverse().transpose();
    for v in &src.vertices {
        let mut v = v.clone();
        v.position = xf.transform_point3(Vec3::from(v.position)).to_array();
        v.normal = nxf
            .transform_vector3(Vec3::from(v.normal))
            .normalize_or(Vec3::Z)
            .to_array();
        dst.vertices.push(v);
    }
    dst.indices.extend(src.indices.iter().map(|i| i + base));
    if xf.determinant() < 0.0 {
        for tri in dst.indices[first as usize..].as_chunks_mut::<3>().0 {
            tri.swap(1, 2);
        }
    }
    if src.sections.is_empty() {
        dst.sections.push(unrealizer_core::ir::IrMeshSection {
            material_index: 0,
            first_index: first,
            index_count: src.indices.len() as u32,
        });
    } else {
        dst.sections.extend(
            src.sections
                .iter()
                .map(|s| unrealizer_core::ir::IrMeshSection {
                    first_index: s.first_index + first,
                    ..*s
                }),
        );
    }
    if dst.materials.len() < src.materials.len() {
        dst.materials
            .extend_from_slice(&src.materials[dst.materials.len()..]);
    }
}

/// Engine front (+X) to the viewer's front (+Y), where rigged characters
/// face. Display only: exports stay in engine space.
fn quarter_turn(p: &mut [f32; 3]) {
    *p = [-p[1], p[0], p[2]];
}

/// Turn a UE1 vertex mesh (bind frame, normals and every animation frame).
fn turn_vertex_mesh(mesh: &mut unrealizer_core::ir::IrSkeletalMesh, turn: fn(&mut [f32; 3])) {
    mesh.vertices.iter_mut().for_each(|v| {
        turn(&mut v.position);
        turn(&mut v.normal);
    });
    for t in &mut mesh.morph_targets {
        t.position_deltas.iter_mut().for_each(turn);
    }
}

/// Models and textures of a 1995 "Unreal Resource" file.
fn list_unreal_resource(path: &Path) -> anyhow::Result<PackageListing> {
    use ue1::unreal_resource::{type_name, ResourceFile, RES_MESH, RES_TEXTURE};
    let data = std::fs::read(path).with_context(|| format!("failed to open {}", path.display()))?;
    let file =
        ResourceFile::parse(&data).with_context(|| format!("failed to open {}", path.display()))?;
    let mut viewable: Vec<PackageEntry> = file
        .resources
        .iter()
        .filter(|r| matches!(r.type_id, RES_MESH | RES_TEXTURE))
        .map(|r| PackageEntry {
            name: r.name.clone(),
            class: type_name(r.type_id).to_string(),
            export_index: None,
        })
        .collect();
    viewable.sort_by_key(|e| e.name.to_ascii_lowercase());
    Ok(PackageListing {
        generation: "Unreal Resource (1995)".into(),
        export_count: file.resources.len(),
        viewable,
    })
}

/// One model or texture of a 1995 "Unreal Resource" file.
fn load_unreal_resource_asset(
    path: &Path,
    object: Option<&PackageEntry>,
) -> anyhow::Result<LoadedAsset> {
    let Some(entry) = object.filter(|o| o.class == "Texture") else {
        let name = object.map(|o| o.name.as_str());
        return Ok(LoadedAsset::Mesh(load_vertex_mesh(path, name)?));
    };
    let mut textures = ue1::unreal_resource::load_resource_textures(path, Some(&entry.name))
        .with_context(|| format!("failed to read {} from {}", entry.name, path.display()))?;
    let tex = textures.remove(0);
    Ok(LoadedAsset::Texture(ViewTexture {
        name: tex.name.clone(),
        source: format!("Unreal Resource (1995) · {}", file_label(path)),
        width: tex.width,
        height: tex.height,
        format: "P8".into(),
        mips: tex
            .mips
            .into_iter()
            .map(|m| ViewImage {
                name: tex.name.clone(),
                width: m.width,
                height: m.height,
                pixels: m.pixels,
            })
            .collect(),
        shader_summary: None,
    }))
}

fn load_vertex_mesh(path: &Path, asset: Option<&str>) -> anyhow::Result<ViewMesh> {
    let model = ue1::load_loose_asset(path, asset)
        .with_context(|| format!("failed to open UE1 vertex mesh {}", path.display()))?;
    let label = model
        .script
        .as_ref()
        .unwrap_or(&model.data_path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut mesh = model.mesh;
    // A scripted model is placed as the engine draws it, facing +X. With no
    // script, assume Epic's usual `MESH ORIGIN ... YAW=64` (another quarter
    // turn) so the model does not show its back.
    let turn: fn(&mut [f32; 3]) = if model.script.is_some() {
        quarter_turn
    } else {
        |p| *p = [-p[0], -p[1], p[2]]
    };
    turn_vertex_mesh(&mut mesh, turn);
    let mut view = ViewMesh::from_ir(
        &mesh,
        AssetKind::VertexMesh,
        format!("UE1 · {label}"),
        &model.slot_textures,
    );
    view.game = Some(unrealizer_core::games::catalog::Title::Ut99);
    view.skin = crate::anim::Skin::from_ir(&mesh, &mesh.skeleton, &[]).map(Arc::new);
    name_vertex_animations(&mut view);
    Ok(view)
}

/// glTF (Y-up, metres, right-handed) → Unreal (Z-up, cm): swap Y/Z, ×100.
fn gltf_to_unreal(p: Vec3) -> Vec3 {
    Vec3::new(p.x, p.z, p.y) * 100.0
}

fn load_gltf(path: &Path) -> anyhow::Result<ViewMesh> {
    let (doc, buffers, images) =
        gltf::import(path).with_context(|| format!("failed to import {}", path.display()))?;
    let json = doc.into_json();
    let unrealizer_export = json.asset.generator.as_deref() == Some("unrealizer");
    let doc = gltf::Document::from_json_without_validation(json);

    // Name each image after its texture (its own name, else its file name,
    // as Unrealizer's exports write them) for the Details panel.
    let names: Vec<String> = doc
        .images()
        .map(|im| {
            let from_uri = match im.source() {
                gltf::image::Source::Uri { uri, .. } if !uri.starts_with("data:") => Path::new(uri)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned()),
                _ => None,
            };
            im.name()
                .filter(|n| !n.is_empty())
                .map(str::to_string)
                .or(from_uri)
                .unwrap_or_else(|| format!("Image {}", im.index()))
        })
        .collect();
    let images: Vec<Option<Arc<ViewImage>>> = images
        .into_iter()
        .enumerate()
        .map(|(i, img)| {
            let name = names
                .get(i)
                .cloned()
                .unwrap_or_else(|| format!("Image {i}"));
            gltf_image_rgba(img, name).map(Arc::new)
        })
        .collect();

    let texture_sources: Vec<_> = doc.textures().map(|t| t.source().index()).collect();
    let mut material_uv_sets = Vec::new();
    let materials: Vec<ViewMaterial> = doc
        .materials()
        .enumerate()
        .map(|(i, m)| {
            let pbr = m.pbr_metallic_roughness();
            let base_color = pbr.base_color_texture();
            let normal = m.normal_texture();
            let metal_rough = pbr.metallic_roughness_texture();
            let emissive = m.emissive_texture();
            // The renderer has one UV set per vertex. Prefer the base map's UVs,
            // then UV0 if a secondary map uses it, then the first secondary set.
            let base_uv = base_color.as_ref().map(|t| t.tex_coord());
            let secondary_uvs = [
                normal.as_ref().map(|t| t.tex_coord()),
                metal_rough.as_ref().map(|t| t.tex_coord()),
                emissive.as_ref().map(|t| t.tex_coord()),
            ];
            let uv_set = base_uv.unwrap_or_else(|| {
                if secondary_uvs.contains(&Some(0)) {
                    0
                } else {
                    secondary_uvs.into_iter().flatten().next().unwrap_or(0)
                }
            });
            if secondary_uvs.into_iter().flatten().any(|set| set != uv_set) {
                tracing::warn!(
                    file = %path.display(),
                    material = i,
                    "glTF material uses multiple UV sets; using TEXCOORD_{uv_set} for all its maps"
                );
            }
            material_uv_sets.push(uv_set);
            let mut base_color_factor = pbr.base_color_factor();
            let raw_emissive_factor = m.emissive_factor();
            let emissive_strength = m.emissive_strength().unwrap_or(1.0);
            let mut emissive_factor = raw_emissive_factor.map(|c| c * emissive_strength);
            // Unrealizer keeps the base map for alpha and sends the visible
            // colour through emission. Restore the saved slots for unedited exports.
            let unlit_layout = unrealizer_export
                && base_color_factor[..3] == [0.0; 3]
                && pbr.metallic_factor() == 1.0
                && metal_rough.is_none();
            let same_image =
                base_color
                    .as_ref()
                    .zip(emissive.as_ref())
                    .is_some_and(|(base, glow)| {
                        base.texture().index() == glow.texture().index()
                            && base.tex_coord() == glow.tex_coord()
                    });
            let image_of = |i: usize| images.get(i).cloned().flatten();
            let image_for_texture =
                |i: u32| texture_sources.get(i as usize).copied().and_then(image_of);
            let unlit_source = if unlit_layout && uv_set == 0 {
                m.extras().as_ref().and_then(|extras| {
                    let extras: unrealizer_core::export::gltf::GltfMaterialExtras =
                        serde_json::from_str(extras.get()).ok()?;
                    let source = extras.unrealizer_unlit;
                    let exported = &source.exported_emission;
                    let glow = emissive.as_ref()?;
                    if glow.tex_coord() != 0
                        || glow.texture().index() != exported.texture as usize
                        || raw_emissive_factor != exported.factor
                        || emissive_strength != exported.strength
                        || same_image != source.glow_texture.is_none()
                        || !(0.0..=1.0).contains(&source.metallic_factor)
                        || source
                            .base_rgb
                            .into_iter()
                            .chain(source.glow_rgb)
                            .any(|c| !c.is_finite() || c < 0.0)
                    {
                        return None;
                    }
                    let original_glow = match source.glow_texture {
                        Some(index) if index != exported.texture => Some(image_for_texture(index)?),
                        Some(_) => return None,
                        None => None,
                    };
                    Some((source, original_glow))
                })
            } else {
                None
            };
            let legacy_unlit =
                unlit_layout && same_image && m.extras().is_none() && emissive_factor != [0.0; 3];
            let unlit = legacy_unlit || unlit_source.is_some();
            if let Some((source, _)) = &unlit_source {
                base_color_factor[..3].copy_from_slice(&source.base_rgb);
                emissive_factor = source.glow_rgb;
            } else if legacy_unlit {
                base_color_factor[..3].copy_from_slice(&emissive_factor);
                emissive_factor = [0.0; 3];
            }
            let texture = base_color.and_then(|t| image_of(t.texture().source().index()));
            let normal_map = normal.and_then(|t| image_of(t.texture().source().index()));
            let surface = crate::scene::Surface {
                roughness: pbr.roughness_factor(),
                metallic: unlit_source
                    .as_ref()
                    .map_or(pbr.metallic_factor(), |(source, _)| source.metallic_factor),
                metal_rough_map: if let Some((source, _)) = &unlit_source {
                    source.metal_rough_texture.and_then(image_for_texture)
                } else {
                    metal_rough.and_then(|t| image_of(t.texture().source().index()))
                },
                emissive: emissive_factor,
                emissive_map: if let Some((_, original_glow)) = unlit_source {
                    original_glow
                } else {
                    emissive
                        .filter(|_| !unlit)
                        .and_then(|t| image_of(t.texture().source().index()))
                },
                single_sided: !m.double_sided(),
                ..Default::default()
            };
            ViewMaterial {
                name: m
                    .name()
                    .map(String::from)
                    .unwrap_or_else(|| format!("Material {i}")),
                base_color: base_color_factor,
                texture,
                normal_map,
                blend_mode: match m.alpha_mode() {
                    gltf::material::AlphaMode::Opaque => {
                        unrealizer_core::ir::material::BlendMode::Opaque
                    }
                    gltf::material::AlphaMode::Mask => {
                        unrealizer_core::ir::material::BlendMode::Masked
                    }
                    gltf::material::AlphaMode::Blend => {
                        unrealizer_core::ir::material::BlendMode::Translucent
                    }
                },
                masked: matches!(m.alpha_mode(), gltf::material::AlphaMode::Mask),
                alpha_cutoff: m.alpha_cutoff().unwrap_or(0.5),
                unlit,
                one_sided: false,
                surface,
            }
        })
        .collect();
    let default_material = materials.len();

    // World matrices of every node.
    let mut world: HashMap<usize, Mat4> = HashMap::new();
    let mut parent_of: HashMap<usize, usize> = HashMap::new();
    let scene = doc
        .default_scene()
        .or_else(|| doc.scenes().next())
        .ok_or_else(|| anyhow!("glTF has no scene"))?;
    let mut stack: Vec<(gltf::Node, Mat4)> = scene.nodes().map(|n| (n, Mat4::IDENTITY)).collect();
    while let Some((node, parent)) = stack.pop() {
        let m = parent * Mat4::from_cols_array_2d(&node.transform().matrix());
        if world.insert(node.index(), m).is_some() {
            bail!("glTF node hierarchy is cyclic or shared");
        }
        for child in node.children() {
            parent_of.insert(child.index(), node.index());
            stack.push((child, m));
        }
    }

    let mut out = ViewMesh {
        name: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        kind: AssetKind::Gltf,
        game: None,
        source: format!("glTF · {}", file_label(path)),
        meters_per_unit: 0.01,
        positions: Vec::new(),
        normals: Vec::new(),
        uvs: Vec::new(),
        indices: Vec::new(),
        sections: Vec::new(),
        materials,
        bones: Vec::new(),
        spawns: Vec::new(),
        animation_names: doc
            .animations()
            .enumerate()
            .map(|(i, a)| {
                a.name()
                    .map(String::from)
                    .unwrap_or_else(|| format!("Anim {i}"))
            })
            .collect(),
        morph_target_count: 0,
        skin: None,
    };
    let nodes: Vec<_> = doc.nodes().collect();
    // The skins drawn in this scene.
    let mut skins: Vec<gltf::Skin> = Vec::new();
    for node in &nodes {
        if !world.contains_key(&node.index()) || node.mesh().is_none() {
            continue;
        }
        if let Some(skin) = node.skin() {
            if !skins.iter().any(|s| s.index() == skin.index()) {
                skins.push(skin);
            }
        }
    }
    if skins.is_empty() {
        skins.extend(doc.skins().next());
    }
    let all_joints: HashSet<usize> = skins
        .iter()
        .flat_map(|s| s.joints().map(|j| j.index()))
        .collect();
    let is_top = |mut i: usize| loop {
        let Some(&p) = parent_of.get(&i) else {
            break true;
        };
        if all_joints.contains(&p) {
            break false;
        }
        i = p;
    };
    let above = |i: usize| {
        parent_of
            .get(&i)
            .and_then(|p| world.get(p))
            .copied()
            .unwrap_or(Mat4::IDENTITY)
    };
    // Joints inherit the transform of their non-joint ancestors (an armature
    // object's tilt, or Unrealizer's UE2 RotOrigin tilt on the mesh node);
    // glTF draws the skinned mesh with it, so the bind pose takes it too.
    let roots: Vec<Mat4> = skins
        .iter()
        .map(|s| {
            let top = s.joints().map(|j| j.index()).find(|&j| is_top(j));
            top.map_or(Mat4::IDENTITY, above)
        })
        .collect();
    let first_root = roots.first().copied().unwrap_or(Mat4::IDENTITY);
    let shared_root = all_joints
        .iter()
        .all(|&j| !is_top(j) || above(j).abs_diff_eq(first_root, 1e-4));
    // Rigs placed differently keep their armatures as bones instead.
    let skin_root = if shared_root {
        first_root
    } else {
        Mat4::IDENTITY
    };

    // Per skin: the bone of each of its joints, and its armature transform.
    let mut skin_slots: HashMap<usize, (Vec<usize>, Mat4)> = HashMap::new();
    let mut joints: Vec<gltf::Node> = Vec::new();
    let mut inverse_bind: Vec<Mat4> = Vec::new();
    let mut joint_slot: HashMap<usize, usize> = HashMap::new();
    for (skin, &root) in skins.iter().zip(&roots) {
        let reader = skin.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
        let mut matrices: Vec<Mat4> = reader
            .read_inverse_bind_matrices()
            .map(|it| it.map(|m| Mat4::from_cols_array_2d(&m)).collect())
            .unwrap_or_default();
        matrices.resize(skin.joints().count(), Mat4::IDENTITY);
        let rebase = if shared_root {
            Mat4::IDENTITY
        } else {
            root.inverse()
        };
        let start = joints.len();
        let mut slots = Vec::new();
        for (joint, matrix) in skin.joints().zip(matrices) {
            let matrix = matrix * rebase;
            // Skins of one armature (body, head) share its bones.
            let shared = joint_slot
                .get(&joint.index())
                .copied()
                .filter(|&s| s < start && inverse_bind[s].abs_diff_eq(matrix, 1e-5));
            slots.push(shared.unwrap_or_else(|| {
                joint_slot.insert(joint.index(), joints.len());
                joints.push(joint);
                inverse_bind.push(matrix);
                joints.len() - 1
            }));
        }
        skin_slots.insert(skin.index(), (slots, root));
    }
    // Keep helpers between joints in the animated hierarchy.
    for slot in 0..joints.len() {
        let mut helpers = Vec::new();
        let mut ancestor = parent_of.get(&joints[slot].index());
        while let Some(&idx) = ancestor {
            if joint_slot.contains_key(&idx) {
                break;
            }
            helpers.push(idx);
            ancestor = parent_of.get(&idx);
        }
        if ancestor.is_none() && shared_root {
            continue;
        }
        for idx in helpers {
            joint_slot.insert(idx, joints.len());
            joints.push(nodes[idx].clone());
            inverse_bind.push(Mat4::IDENTITY);
        }
    }
    let joint_count = joints.len();
    let mut needs_default_material = false;
    let mut generated_normals = Vec::new();
    let mut vertex_sets = HashMap::new();
    let mut vertex_influences: Vec<Vec<(usize, f32)>> = Vec::new();
    let mut imported_morphs: Vec<(crate::anim::GltfMorphTarget, usize, usize)> = Vec::new();

    for node in &nodes {
        let Some(&node_world) = world.get(&node.index()) else {
            continue;
        };
        let Some(mesh) = node.mesh() else { continue };
        let skin = node.skin().and_then(|s| skin_slots.get(&s.index()));
        // Skinned meshes are drawn in bind pose, placed by the armature;
        // rigid meshes take the node transform.
        let xf = skin.map_or(node_world, |&(_, root)| root);
        let nxf = xf.inverse().transpose();
        for prim in mesh.primitives() {
            if prim.mode() != gltf::mesh::Mode::Triangles {
                continue;
            }
            let reader = prim.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
            // Primitives often share one vertex set (the Unrealizer exporter
            // writes one per mesh); upload each set once per node.
            use gltf::Semantic;
            let material_index = prim.material().index();
            let uv_set = material_index
                .map(|index| material_uv_sets[index])
                .unwrap_or(0);
            let accessor = |semantic| prim.get(&semantic).map(|a| a.index());
            let normal = accessor(Semantic::Normals);
            let key = (
                node.index(),
                accessor(Semantic::Positions),
                normal,
                uv_set,
                accessor(Semantic::TexCoords(uv_set)),
                accessor(Semantic::Joints(0)),
                accessor(Semantic::Weights(0)),
            );
            let base = match vertex_sets.get(&key) {
                Some(&(base, _)) => base,
                None => {
                    let Some(positions) = reader.read_positions() else {
                        continue;
                    };
                    let base = out.positions.len() as u32;
                    let positions: Vec<Vec3> = positions.map(Vec3::from).collect();
                    let count = positions.len();
                    out.positions.extend(
                        positions
                            .iter()
                            .map(|p| gltf_to_unreal(xf.transform_point3(*p)).to_array()),
                    );
                    match reader.read_normals() {
                        Some(n) => out.normals.extend(n.map(|n| {
                            let n = nxf.transform_vector3(Vec3::from(n)).normalize_or_zero();
                            [n.x, n.z, n.y]
                        })),
                        None => {
                            generated_normals.push(out.normals.len()..out.normals.len() + count);
                            out.normals.extend(std::iter::repeat_n([0.0; 3], count));
                        }
                    }
                    if out.normals.len() != out.positions.len() {
                        bail!("glTF normal count differs from position count");
                    }
                    match reader.read_tex_coords(uv_set) {
                        Some(uv) => out.uvs.extend(uv.into_f32()),
                        None => out.uvs.extend(std::iter::repeat_n([0.0, 0.0], count)),
                    }
                    if let Some((slots, _)) = skin {
                        let joints_it = reader.read_joints(0).map(|j| j.into_u16());
                        let weights_it = reader.read_weights(0).map(|w| w.into_f32());
                        if let (Some(ji), Some(wi)) = (joints_it, weights_it) {
                            for (js, ws) in ji.zip(wi) {
                                let pairs: Vec<(usize, f32)> = js
                                    .into_iter()
                                    .zip(ws)
                                    .filter(|&(j, w)| w > 0.0 && (j as usize) < slots.len())
                                    .map(|(j, w)| (slots[j as usize], w))
                                    .collect();
                                vertex_influences.push(pairs);
                            }
                        }
                        vertex_influences.resize_with(base as usize + count, Vec::new);
                    } else {
                        vertex_influences.extend(std::iter::repeat_n(Vec::new(), count));
                    }
                    vertex_sets.insert(key, (base, count as u32));
                    base
                }
            };
            let count = vertex_sets[&key].1;
            if prim.morph_targets().count() > 0 {
                imported_morphs.push((
                    crate::anim::GltfMorphTarget {
                        node_index: node.index(),
                        mesh_index: mesh.index(),
                        prim_index: prim.index(),
                    },
                    base as usize,
                    count as usize,
                ));
            }
            let first_index = out.indices.len() as u32;
            match reader.read_indices() {
                Some(idx) => {
                    for i in idx.into_u32() {
                        if i >= count {
                            bail!("glTF triangle index out of bounds");
                        }
                        out.indices.push(i + base);
                    }
                }
                None => out.indices.extend((0..count).map(|i| i + base)),
            }
            // A mirrored node turns its triangles inside out.
            if xf.determinant() < 0.0 {
                for tri in out.indices[first_index as usize..].as_chunks_mut::<3>().0 {
                    tri.swap(1, 2);
                }
            }
            if normal.is_none() {
                // Swapping Y and Z reversed the winding, hence c before b.
                for tri in out.indices[first_index as usize..].as_chunks::<3>().0 {
                    let [a, b, c] = tri.map(|i| Vec3::from(out.positions[i as usize]));
                    let face = (c - a).cross(b - a);
                    for &i in tri {
                        let n = &mut out.normals[i as usize];
                        *n = (Vec3::from(*n) + face).to_array();
                    }
                }
            }
            let material = material_index.unwrap_or_else(|| {
                needs_default_material = true;
                default_material
            });
            out.sections.push(ViewSection {
                material,
                first_index,
                index_count: out.indices.len() as u32 - first_index,
            });
        }
    }
    if needs_default_material {
        let mut material = ViewMaterial::untextured("Default", default_material);
        material.surface.single_sided = true;
        out.materials.push(material);
    }
    if out.positions.is_empty() {
        bail!("glTF has no triangle meshes");
    }
    for range in generated_normals {
        for n in &mut out.normals[range] {
            *n = Vec3::from(*n).normalize_or(Vec3::Z).to_array();
        }
    }

    let mut anim_indices = Vec::new();
    if joint_count > 0 {
        let mut parents = Vec::with_capacity(joint_count);
        let mut bind_local = Vec::with_capacity(joint_count);
        for j in &joints {
            let parent = parent_of
                .get(&j.index())
                .and_then(|p| joint_slot.get(p).copied());
            parents.push(parent);
            let m = world.get(&j.index()).copied().unwrap_or(Mat4::IDENTITY);
            out.bones.push(ViewBone {
                name: j.name().unwrap_or("bone").to_string(),
                parent,
                position: gltf_to_unreal(m.w_axis.truncate()),
            });
            let (t, r, s) = j.transform().decomposed();
            bind_local.push((Vec3::from(t), safe_quat(r), Vec3::from(s)));
        }
        let mut anims = Vec::new();
        for (ai, anim) in doc.animations().enumerate() {
            let name = anim
                .name()
                .map(String::from)
                .unwrap_or_else(|| format!("Anim {ai}"));
            let mut tracks: Vec<Option<crate::anim::RawTrack>> = vec![None; joint_count];
            let mut any = false;
            for ch in anim.channels() {
                let Some(&bone) = joint_slot.get(&ch.target().node().index()) else {
                    continue;
                };
                let interp = ch.sampler().interpolation();
                let is_step = interp == gltf::animation::Interpolation::Step;
                let is_cubic = interp == gltf::animation::Interpolation::CubicSpline;
                let creader = ch.reader(|b| buffers.get(b.index()).map(|d| &d.0[..]));
                let Some(inputs) = creader.read_inputs() else {
                    continue;
                };
                let mut times: Vec<f32> = inputs.collect();
                if times.is_empty() {
                    continue;
                }
                let Some(outputs) = creader.read_outputs() else {
                    continue;
                };
                let entry = tracks[bone].get_or_insert_with(Default::default);
                match outputs {
                    gltf::animation::util::ReadOutputs::Rotations(r) => {
                        let mut rots: Vec<_> = gltf_keys(&mut times, r.into_f32(), is_cubic)
                            .into_iter()
                            .map(safe_quat)
                            .collect();
                        let n = times.len().min(rots.len());
                        times.truncate(n);
                        rots.truncate(n);
                        if n > 0 {
                            entry.rot_times = times;
                            entry.rotations = rots;
                            entry.rot_step = is_step;
                            any = true;
                        }
                    }
                    gltf::animation::util::ReadOutputs::Translations(t) => {
                        let mut trans: Vec<_> = gltf_keys(&mut times, t, is_cubic)
                            .into_iter()
                            .map(Vec3::from)
                            .collect();
                        let n = times.len().min(trans.len());
                        times.truncate(n);
                        trans.truncate(n);
                        if n > 0 {
                            entry.trans_times = times;
                            entry.translations = trans;
                            entry.trans_step = is_step;
                            any = true;
                        }
                    }
                    gltf::animation::util::ReadOutputs::Scales(values) => {
                        let scales: Vec<Vec3> = gltf_keys(&mut times, values, is_cubic)
                            .into_iter()
                            .take(times.len())
                            .map(|[x, y, z]| Vec3::new(x, z, y))
                            .collect();
                        if !scales.is_empty() {
                            times.truncate(scales.len());
                            entry.scale_times = times;
                            entry.scales = scales;
                            entry.scale_step = is_step;
                            any = true;
                        }
                    }
                    _ => {}
                }
            }
            if any {
                for (slot, node) in joints.iter().enumerate() {
                    let source = joint_slot[&node.index()];
                    if slot != source {
                        tracks[slot] = tracks[source].clone();
                    }
                }
                anim_indices.push(ai);
                anims.push(crate::anim::ViewAnimation::from_raw_tracks(name, tracks));
            }
        }
        out.skin = crate::anim::Skin::from_gltf(
            parents,
            bind_local,
            inverse_bind,
            vertex_influences,
            anims,
        )
        .map(|sk| Arc::new(sk.with_base(skin_root)));
        if let Some(sk) = &out.skin {
            out.animation_names = sk.animations.iter().map(|a| a.name.clone()).collect();
        }
    }
    let morph_target = imported_morphs
        .into_iter()
        .find(|&(_, base, count)| base == 0 && count == out.positions.len())
        .map(|(target, _, _)| target);
    if out.skin.is_none() && doc.animations().next().is_some() {
        if let Some(target) = morph_target {
            let base = world
                .get(&target.node_index)
                .copied()
                .unwrap_or(Mat4::IDENTITY);
            let prev_names = std::mem::take(&mut out.animation_names);
            out.skin = Some(Arc::new(crate::anim::Skin::for_gltf_morph(base)));
            if crate::anim::load_gltf_morphs(&mut out, &doc, &buffers, target, &[]).is_none() {
                out.skin = None;
                out.animation_names = prev_names;
            }
        }
    } else if let Some(target) = morph_target {
        crate::anim::load_gltf_morphs(&mut out, &doc, &buffers, target, &anim_indices);
    }
    Ok(out)
}

// Viewer tracks interpolate linearly. Sample each cubic Hermite segment
// before converting axes or normalizing quaternion values.
fn gltf_keys<const N: usize>(
    times: &mut Vec<f32>,
    values: impl Iterator<Item = [f32; N]>,
    cubic: bool,
) -> Vec<[f32; N]> {
    if !cubic {
        return values.take(times.len()).collect();
    }
    let raw: Vec<_> = values.collect();
    let keys = raw.as_chunks::<3>().0;
    let mut out = Vec::new();
    let input = std::mem::take(times);
    for (i, (&time, key)) in input.iter().zip(keys).enumerate() {
        times.push(time);
        out.push(key[1]);
        let (Some(next), Some(end)) = (keys.get(i + 1), input.get(i + 1)) else {
            break;
        };
        let dt = end - time;
        for step in 1..8 {
            let u = step as f32 / 8.0;
            let v = 1.0 - u;
            times.push(time + u * dt);
            out.push(std::array::from_fn(|c| {
                v * v * (1.0 + 2.0 * u) * key[1][c]
                    + u * u * (1.0 + 2.0 * v) * next[1][c]
                    + dt * u * v * (v * key[2][c] - u * next[0][c])
            }));
        }
    }
    out
}

fn safe_quat(q: [f32; 4]) -> glam::Quat {
    if q.iter().all(|v| v.is_finite()) {
        let quat = glam::Quat::from_array(q);
        if quat.length_squared() > 1e-12 {
            return quat.normalize();
        }
    }
    glam::Quat::IDENTITY
}

fn gltf_image_rgba(img: gltf::image::Data, name: String) -> Option<ViewImage> {
    use gltf::image::Format;
    let pixels = match img.format {
        Format::R16 | Format::R16G16 | Format::R16G16B16 | Format::R16G16B16A16 => {
            let format = match img.format {
                Format::R16 => Format::R8,
                Format::R16G16 => Format::R8G8,
                Format::R16G16B16 => Format::R8G8B8,
                _ => Format::R8G8B8A8,
            };
            let pixels = img
                .pixels
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&p| (u16::from_ne_bytes(p) >> 8) as u8)
                .collect();
            return gltf_image_rgba(
                gltf::image::Data {
                    format,
                    pixels,
                    ..img
                },
                name,
            );
        }
        Format::R8G8B8A8 => img.pixels,
        Format::R8G8B8 => img
            .pixels
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        Format::R8 => img.pixels.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        Format::R8G8 => img
            .pixels
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        _ => return None,
    };
    Some(ViewImage {
        name,
        width: img.width,
        height: img.height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(rel: &str) -> Option<PathBuf> {
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), rel)
    }

    #[test]
    fn a23_loose_ue45_resolves_clips_for_the_mesh_skeleton() {
        use unrealizer_core::ir::{IrAnimSequence, IrBone, IrSkeletalMesh};
        let mut mesh = IrSkeletalMesh::new("Hero");
        mesh.skeleton.add_bone(IrBone::new("root", -1));
        let mut resolve = loose_ue45_anims(Some(Path::new("Content")), |root, sk| {
            assert_eq!(root, Path::new("Content"));
            assert_eq!(sk.bones[0].name, "root");
            vec![IrAnimSequence::new("Walk")]
        });
        let character = ue45_character(mesh, Some(&mut resolve));
        let view = from_character(&character, AssetKind::Character, String::new(), &[]);
        assert_eq!(view.animation_names, ["Walk"]);
    }

    #[test]
    fn a23_ecamesh_takes_priority_over_media() {
        assert_eq!(
            ["Texture", "ecaMesh", "Texture"]
                .into_iter()
                .find(|c| is_mesh_or_map_class(c)),
            Some("ecaMesh")
        );
    }

    #[test]
    fn a23_linear_maps_reach_the_ps2_decoder() {
        let dir = std::env::temp_dir().join(format!("linear-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("truncated.lin");
        std::fs::write(&path, 0x1611_fce0u32.to_le_bytes()).unwrap();
        let err = load_asset(&path, None).err().unwrap();
        assert_eq!(err.to_string(), "failed to load PS2 linear-load map");
        assert_eq!(err.to_string(), load(&path, None).unwrap_err().to_string());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a23_mirrored_placements_keep_winding() {
        use unrealizer_core::ir::{IrSkeletalMesh, IrVertex};
        let mut src = IrSkeletalMesh::new("tri");
        src.vertices = [Vec3::ZERO, Vec3::X, Vec3::Y]
            .map(|p| IrVertex::new(p.to_array(), [0.; 2]))
            .into();
        src.indices = vec![0, 1, 2];
        let mut dst = IrSkeletalMesh::new("map");
        append_mesh(&mut dst, &src, Mat4::IDENTITY);
        append_mesh(&mut dst, &src, Mat4::from_scale(Vec3::new(-1., 1., 1.)));
        assert_eq!(dst.indices, [0, 1, 2, 3, 5, 4]);
    }

    fn pixel(rgba: [u8; 4]) -> unrealizer_core::ir::IrTexture {
        let mut tex = unrealizer_core::ir::IrTexture::new("T_Wall");
        tex.push_mip(unrealizer_core::ir::IrTextureMip::new(1, 1, rgba.to_vec()).unwrap())
            .unwrap();
        tex
    }

    #[test]
    fn a23_map_slots_distinguish_images_and_surface_settings() {
        let mut mat = IrMaterial::new("M_Wall");
        let red = pixel([255, 0, 0, 255]);
        let blue = pixel([0, 0, 255, 255]);
        let mut dedup = HashMap::new();
        let mut merged = ResolvedMeshMaterials::default();
        let mut slot = |mat: &IrMaterial, maps: [Option<&IrTexture>; 3]| {
            map_slot(
                &mut dedup,
                &mut merged,
                mat.clone(),
                maps.map(|image| image.cloned()),
            )
        };
        assert_eq!(slot(&mat, [Some(&red), None, None]), 0);
        assert_eq!(slot(&mat, [Some(&red), None, None]), 0);
        assert_eq!(slot(&mat, [Some(&blue), None, None]), 1);
        assert_eq!(slot(&mat, [Some(&red), Some(&blue), None]), 2);
        assert_eq!(slot(&mat, [Some(&red), None, Some(&blue)]), 3);
        assert_eq!(slot(&mat, [Some(&red), Some(&blue), Some(&red)]), 4);
        assert_eq!(slot(&mat, [Some(&red), Some(&blue), Some(&blue)]), 5);
        mat.metallic = 0.42;
        assert_eq!(slot(&mat, [Some(&red), None, None]), 6);

        let mesh = unrealizer_core::ir::IrSkeletalMesh::new("Placed");
        let mut view = ViewMesh::from_ir(&mesh, AssetKind::Map, "", &merged.diffuse_textures);
        apply_ue45_materials(&mut view, &merged);
        assert!(view.materials[0].normal_map.is_none());
        assert!(view.materials[0].surface.emissive_map.is_none());
        assert_eq!(
            view.materials[4].normal_map.as_ref().unwrap().pixels,
            [0, 0, 255, 255]
        );
        assert_eq!(
            view.materials[4]
                .surface
                .emissive_map
                .as_ref()
                .unwrap()
                .pixels,
            [255, 0, 0, 255]
        );
    }

    #[test]
    fn ue45_manual_material_slot_keeps_normal_and_emissive_images() {
        let mut mat = IrMaterial::new("M_Wall");
        mat.emissive_color = [0.5, 0.25, 0.125, 1.0];
        let resolved = ResolvedMeshMaterials {
            materials: vec![mat],
            diffuse_textures: vec![Some(pixel([10, 20, 30, 255]))],
            normal_textures: vec![Some(pixel([128, 175, 250, 255]))],
            emissive_textures: vec![Some(pixel([30, 40, 50, 255]))],
            warnings: vec![],
        };
        let applied = ue45_slot_material("Wall", &resolved).unwrap().material;
        assert_eq!(applied.texture.unwrap().pixels, [10, 20, 30, 255]);
        assert_eq!(applied.normal_map.unwrap().pixels, [128, 175, 250, 255]);
        assert_eq!(
            applied.surface.emissive_map.unwrap().pixels,
            [30, 40, 50, 255]
        );
        assert_eq!(applied.surface.emissive, [0.5, 0.25, 0.125]);
    }

    #[test]
    fn ue45_manual_material_slot_distinguishes_constant_glow_from_a_missing_mask() {
        let mut mat = IrMaterial::new("M_Sign");
        mat.unlit = true;
        mat.base_color_tint = [0.25, 0.5, 0.75, 0.6];
        mat.emissive_color = [2.0, 0.25, 0.125, 1.0];
        let mut resolved = ResolvedMeshMaterials {
            materials: vec![mat],
            diffuse_textures: vec![Some(pixel([10, 20, 30, 255]))],
            emissive_textures: vec![None],
            ..Default::default()
        };

        let constant = ue45_slot_material("Sign", &resolved).unwrap().material;
        assert!(constant.surface.emissive_map.is_none());
        assert_eq!(constant.surface.emissive, [2.0, 0.25, 0.125]);

        resolved.materials[0].emissive_map = Some("T_Mask".into());
        let missing_mask = ue45_slot_material("Sign", &resolved).unwrap().material;
        assert!(missing_mask.surface.emissive_map.is_none());
        assert_eq!(missing_mask.surface.emissive, [0.0; 3]);
        assert!(missing_mask.unlit);
        assert_eq!(missing_mask.base_color, [0.25, 0.5, 0.75, 0.6]);
        assert_eq!(missing_mask.texture, constant.texture);
    }

    #[test]
    fn a23_ue3_slot_keeps_normal_and_glow() {
        let res = unrealizer_core::convert::map::ResolvedUe3Material {
            material: unrealizer_core::ir::material::IrMaterial::new("Wall"),
            diffuse: Some(pixel([1, 2, 3, 255])),
            normal: Some(pixel([128, 80, 250, 255])),
            emissive: Some(pixel([30, 40, 50, 255])),
            tex_label: None,
            summary: String::new(),
        };
        let mat = ue3_slot_material("Wall", res).material;
        assert_eq!(mat.texture.unwrap().pixels, [1, 2, 3, 255]);
        assert_eq!(mat.normal_map.unwrap().pixels[1], 175);
        assert_eq!(mat.surface.emissive_map.unwrap().pixels, [30, 40, 50, 255]);
    }

    #[test]
    fn level_rows_select_the_map_but_mesh_rows_do_not() {
        let selects = |name: &str, class: &str| {
            selects_map(Some(&PackageEntry {
                name: name.into(),
                class: class.into(),
                export_index: None,
            }))
        };
        assert!(selects_map(None));
        assert!(selects("PersistentLevel", ""));
        assert!(selects("MyLevel", "level"));
        assert!(!selects("Crate", "StaticMesh"));
        assert!(!selects("PersistentLevel", "StaticMesh"));
    }

    #[test]
    fn families_follow_extensions() {
        assert_eq!(guess_family(Path::new("DM-Deck16.unr")), "UT99");
        assert_eq!(guess_family(Path::new("HumanFemaleA.ukx")), "UT2004 / UC2");
        assert_eq!(guess_family(Path::new("Foo.UPK")), "UT3");
        assert_eq!(guess_family(Path::new("Game.pak")), "UE4 / UE5");
        assert_eq!(
            guess_family(Path::new("pakchunk0-Windows.utoc")),
            "UE4 / UE5"
        );
        assert!(is_archive(Path::new("Game.PAK")));
        assert!(is_archive(Path::new("Game.utoc")));
        assert!(!is_archive(Path::new("Mesh.uasset")));
    }

    #[test]
    fn package_listing_is_sorted_by_name() {
        let Some(path) = asset("HumanFemaleA.ukx") else {
            return;
        };
        let listing = list_package(&path).unwrap();
        let names: Vec<String> = listing
            .viewable
            .iter()
            .map(|e| e.name.to_ascii_lowercase())
            .collect();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        assert!(listing.viewable.len() < listing.export_count);
    }

    #[test]
    fn every_row_of_one_name_opens_its_own_object() {
        use unrealizer_core::codecs::audio::write_pcm_wav;
        use unrealizer_core::convert::write::uax::{write_uax, UaxSound, UaxTarget};
        let wavs = [10, 200].map(|v| write_pcm_wav(1, 11025, 8, &[v; 8]));
        let sounds = [("BoomA", &wavs[0]), ("BoomB", &wavs[1])].map(|(name, wav)| UaxSound {
            name,
            wav: wav.as_slice(),
        });
        let mut data = write_uax(UaxTarget::Ut99, None, &sounds).unwrap();
        // Give both the same name, as groups allow.
        let at = data.windows(5).position(|w| w == b"BoomB").unwrap();
        data[at + 4] = b'A';
        let path = std::env::temp_dir().join(format!("twins-{}.uax", std::process::id()));
        std::fs::write(&path, data).unwrap();
        let rows = list_package(&path).unwrap().viewable;
        assert_eq!(rows.len(), 2);
        let played = rows.iter().map(|row| match load_asset(&path, Some(row)) {
            Ok(LoadedAsset::Audio(a)) => a.bytes,
            other => panic!("expected a sound, got {other:?}"),
        });
        assert_eq!(played.collect::<Vec<_>>(), wavs);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn package_family_comes_from_the_header_not_the_extension() {
        // DM-Praxis.unr is an Unreal Championship 2 map; `.unr` alone says UT99.
        let Some(praxis) = asset("DM-Praxis.unr") else {
            return;
        };
        assert_eq!(file_family(&praxis), "UC2");
        // Unreadable packages and other files fall back to the extension.
        assert_eq!(file_family(Path::new("missing/DM-Deck16.unr")), "UT99");
        assert_eq!(file_family(Path::new("missing/shot.png")), "Image");
    }

    #[test]
    fn list_archive_rejects_invalid_pak() {
        let tmp =
            std::env::temp_dir().join(format!("unrealizer-bad-pak-{}.pak", std::process::id()));
        std::fs::write(&tmp, b"not a pak archive").unwrap();
        let err = list_archive(&tmp).unwrap_err();
        let _ = std::fs::remove_file(&tmp);
        assert!(!err.to_string().is_empty());
    }

    use serde_json::{json, Value};

    // One triangle, with optional attributes and animation keys.
    fn triangle() -> Value {
        json!({
            "nodes": [{"mesh":0}], "scenes":[{"nodes":[0]}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]
        })
    }

    fn import_fixture(mut doc: Value) -> anyhow::Result<ViewMesh> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "gltf-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir)?;
        let mut bin = Vec::new();
        let mut views = vec![];
        let mut accessors = vec![];
        let mut push = |kind: &str, count: usize, bytes: Vec<u8>, component: u32| {
            accessors.push(json!({"bufferView":views.len(),"componentType":component,"type":kind,"count":count}));
            views.push(json!({"buffer":0,"byteOffset":bin.len(),"byteLength":bytes.len()}));
            bin.extend(bytes);
        };
        let floats = |data: &[f32]| data.iter().flat_map(|x| x.to_le_bytes()).collect();
        push(
            "VEC3",
            3,
            floats(&[0., 0., 0., 1., 0., 0., 0., 1., 0.]),
            5126,
        );
        push("VEC3", 3, floats(&[1., 0., 0.].repeat(3)), 5126);
        push("VEC2", 3, floats(&[0., 0., 1., 0., 0., 1.]), 5126);
        push("VEC4", 3, vec![0; 12], 5121);
        push("VEC4", 3, floats(&[1., 0., 0., 0.].repeat(3)), 5126);
        push("SCALAR", 2, floats(&[0., 1.]), 5126);
        push("VEC3", 2, floats(&[0., 0., 0., 2., 0., 0.]), 5126);
        let mut cubic = [0.; 18];
        cubic[6] = 4.;
        push("VEC3", 6, floats(&cubic), 5126);
        push("VEC2", 3, floats(&[0.25, 0.5].repeat(3)), 5126);
        accessors[0]["min"] = json!([0, 0, 0]);
        accessors[0]["max"] = json!([1, 1, 0]);
        doc["asset"]["version"] = json!("2.0");
        doc["buffers"] = json!([{"uri":"mesh.bin","byteLength":bin.len()}]);
        doc["bufferViews"] = views.into();
        doc["accessors"] = accessors.into();
        std::fs::write(dir.join("mesh.bin"), bin)?;
        std::fs::write(dir.join("scene.gltf"), doc.to_string())?;
        if doc.get("images").is_some() {
            image::RgbaImage::from_pixel(1, 1, image::Rgba([255; 4])).save(dir.join("base.png"))?;
        }
        let result = load_gltf(&dir.join("scene.gltf"));
        std::fs::remove_dir_all(dir)?;
        result
    }

    #[test]
    fn a23_gltf_rejects_cycles() {
        for nodes in [
            json!([{"children":[0]}]),
            json!([{"children":[1]},{"children":[0]}]),
        ] {
            let mut doc = triangle();
            doc["nodes"] = nodes;
            assert!(import_fixture(doc)
                .unwrap_err()
                .to_string()
                .contains("cyclic"));
        }
    }

    #[test]
    fn a23_gltf_only_loads_the_selected_scene() {
        let mut doc = triangle();
        doc["nodes"] = json!([{"mesh":0},{"mesh":0,"translation":[2,0,0]}]);
        doc["scenes"] = json!([{"nodes":[0]},{"nodes":[1]}]);
        doc["scene"] = json!(1);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.positions[0], [200., 0., 0.]);
    }

    #[test]
    fn a23_gltf_keeps_distinct_vertex_attributes() {
        let mut doc = triangle();
        doc["meshes"][0]["primitives"] = json!([
            {"attributes":{"POSITION":0}}, {"attributes":{"POSITION":0,"TEXCOORD_0":2}},
            {"attributes":{"POSITION":0,"TEXCOORD_0":2}}
        ]);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.indices, [0, 1, 2, 3, 4, 5, 3, 4, 5]);
        assert_eq!(mesh.uvs[1], [0., 0.]);
        assert_eq!(mesh.uvs[4], [1., 0.]);
    }

    #[test]
    fn a23_gltf_uses_base_color_uv_set_with_mixed_channels() {
        let mut doc = triangle();
        doc["images"] = json!([{"uri":"base.png"}]);
        doc["textures"] = json!([{"source":0}]);
        doc["materials"] = json!([{
            "pbrMetallicRoughness":{"baseColorTexture":{"index":0,"texCoord":1}},
            "normalTexture":{"index":0,"texCoord":0}
        }]);
        doc["meshes"][0]["primitives"] =
            json!([{"attributes":{"POSITION":0,"TEXCOORD_0":8,"TEXCOORD_1":2},"material":0}]);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.uvs, [[0., 0.], [1., 0.], [0., 1.]]);
    }

    #[test]
    fn gltf_uses_non_base_texture_uv_set() {
        for material in [
            json!({"emissiveTexture":{"index":0,"texCoord":1}}),
            json!({"normalTexture":{"index":0,"texCoord":1}}),
            json!({"pbrMetallicRoughness":{"metallicRoughnessTexture":{"index":0,"texCoord":1}}}),
        ] {
            let mut doc = triangle();
            doc["images"] = json!([{"uri":"base.png"}]);
            doc["textures"] = json!([{"source":0}]);
            doc["materials"] = json!([material]);
            doc["meshes"][0]["primitives"] =
                json!([{"attributes":{"POSITION":0,"TEXCOORD_0":8,"TEXCOORD_1":2},"material":0}]);
            let mesh = import_fixture(doc).unwrap();
            assert_eq!(mesh.uvs, [[0., 0.], [1., 0.], [0., 1.]]);
        }
    }

    #[test]
    fn gltf_prefers_uv0_with_mixed_secondary_channels() {
        let mut doc = triangle();
        doc["images"] = json!([{"uri":"base.png"}]);
        doc["textures"] = json!([{"source":0}]);
        doc["materials"] = json!([{
            "normalTexture":{"index":0,"texCoord":1},
            "pbrMetallicRoughness":{"metallicRoughnessTexture":{"index":0}},
            "emissiveTexture":{"index":0}
        }]);
        doc["meshes"][0]["primitives"] =
            json!([{"attributes":{"POSITION":0,"TEXCOORD_0":2,"TEXCOORD_1":8},"material":0}]);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.uvs, [[0., 0.], [1., 0.], [0., 1.]]);
    }

    #[test]
    fn gltf_import_keeps_single_image_unlit_export_visible_in_unlit_preview() {
        let mut doc = triangle();
        doc["images"] = json!([{"uri":"base.png"}]);
        doc["textures"] = json!([{"source":0}]);
        doc["extensionsUsed"] = json!(["KHR_materials_emissive_strength"]);
        doc["materials"] = json!([{
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.0, 0.0, 0.0, 0.75],
                "baseColorTexture": {"index":0},
                "metallicFactor": 1.0
            },
            "emissiveTexture": {"index":0},
            "emissiveFactor": [0.25, 1.0, 0.125],
            "extensions": {"KHR_materials_emissive_strength":{"emissiveStrength":2.0}},
            "alphaMode": "MASK"
        }]);
        doc["meshes"][0]["primitives"][0]["material"] = json!(0);
        doc["asset"] = json!({"generator":"unrealizer"});
        let mesh = import_fixture(doc.clone()).unwrap();
        let material = &mesh.materials[0];
        assert!(material.unlit && material.masked);
        assert!(material.texture.is_some());
        assert_eq!(material.base_color, [0.5, 2.0, 0.25, 0.75]);
        assert_eq!(material.surface.emissive, [0.0; 3]);
        assert!(material.surface.emissive_map.is_none());

        let mut packed = doc.clone();
        packed["images"] = json!([
            {"uri":"base.png", "name":"panel"},
            {"uri":"base.png", "name":"orm"}
        ]);
        packed["textures"] = json!([{"source":0}, {"source":1}]);
        packed["materials"][0]["extras"] = json!({"unrealizerUnlit": {
            "baseRgb": [0.5, 2.0, 0.25],
            "glowRgb": [0.0, 0.0, 0.0],
            "metallicFactor": 0.25,
            "metalRoughTexture": 1,
            "exportedEmission": {"texture":0, "factor":[0.25, 1.0, 0.125], "strength":2.0}
        }});
        let mesh = import_fixture(packed.clone()).unwrap();
        let material = &mesh.materials[0];
        assert!(material.unlit && material.masked);
        assert_eq!(material.base_color, [0.5, 2.0, 0.25, 0.75]);
        assert_eq!(material.surface.metallic, 0.25);
        assert_eq!(
            material.surface.metal_rough_map.as_ref().unwrap().name,
            "orm"
        );

        packed["materials"][0]["emissiveFactor"] = json!([0.5, 1.0, 0.125]);
        let mesh = import_fixture(packed).unwrap();
        let material = &mesh.materials[0];
        assert!(!material.unlit);
        assert_eq!(material.surface.emissive, [1.0, 2.0, 0.25]);
        assert!(material.surface.emissive_map.is_some());

        doc["asset"]["generator"] = json!("third-party exporter");
        let mesh = import_fixture(doc).unwrap();
        let material = &mesh.materials[0];
        assert!(!material.unlit);
        assert_eq!(material.base_color, [0.0, 0.0, 0.0, 0.75]);
        assert_eq!(material.surface.emissive, [0.5, 2.0, 0.25]);
        assert!(material.surface.emissive_map.is_some());
    }

    #[test]
    fn gltf_restores_original_unlit_slots_only_for_unrealizer_exports() {
        let mut doc = triangle();
        doc["asset"] = json!({"generator":"unrealizer"});
        doc["images"] = json!([{"uri":"base.png", "name":"panel"}, {"uri":"base.png", "name":"mask"},
            {"uri":"base.png", "name":"composed"}, {"uri":"base.png", "name":"orm"}]);
        doc["textures"] = json!([{"source":0}, {"source":1}, {"source":2}, {"source":3}]);
        doc["extensionsUsed"] = json!(["KHR_materials_emissive_strength"]);
        doc["materials"] = json!([{
            "pbrMetallicRoughness": {
                "baseColorFactor": [0.0, 0.0, 0.0, 0.75],
                "baseColorTexture": {"index":0},
                "metallicFactor": 1.0
            },
            "emissiveTexture": {"index":2},
            "emissiveFactor": [1.0, 1.0, 1.0],
            "alphaMode": "MASK",
            "extras": {"unrealizerUnlit": {
                "baseRgb": [0.0, 0.0, 0.5],
                "glowRgb": [2.0, 0.0, 0.0],
                "glowTexture": 1,
                "metallicFactor": 0.25,
                "metalRoughTexture": 3,
                "exportedEmission": {"texture":2, "factor":[1.0, 1.0, 1.0], "strength":1.0}
            }}
        }]);
        doc["meshes"][0]["primitives"][0]["material"] = json!(0);
        let mesh = import_fixture(doc.clone()).unwrap();
        let material = &mesh.materials[0];
        assert!(material.unlit && material.masked);
        assert_eq!(material.base_color, [0.0, 0.0, 0.5, 0.75]);
        assert_eq!(material.texture.as_ref().unwrap().name, "panel");
        assert_eq!(material.surface.emissive_map.as_ref().unwrap().name, "mask");
        assert_eq!(material.surface.emissive, [2.0, 0.0, 0.0]);
        assert_eq!(material.surface.metallic, 0.25);
        assert_eq!(
            material.surface.metal_rough_map.as_ref().unwrap().name,
            "orm"
        );

        let mut edited_strength = doc.clone();
        edited_strength["materials"][0]["extensions"] =
            json!({"KHR_materials_emissive_strength":{"emissiveStrength":2.0}});
        let mesh = import_fixture(edited_strength).unwrap();
        let material = &mesh.materials[0];
        assert!(!material.unlit);
        assert_eq!(material.surface.emissive, [2.0; 3]);
        assert_eq!(
            material.surface.emissive_map.as_ref().unwrap().name,
            "composed"
        );

        let mut edited_texture = doc.clone();
        edited_texture["materials"][0]["emissiveTexture"]["index"] = json!(1);
        let mesh = import_fixture(edited_texture).unwrap();
        let material = &mesh.materials[0];
        assert!(!material.unlit);
        assert_eq!(material.surface.emissive, [1.0; 3]);
        assert_eq!(material.surface.emissive_map.as_ref().unwrap().name, "mask");

        let mut incompatible = doc.clone();
        incompatible["materials"][0]["emissiveTexture"]["texCoord"] = json!(1);
        let mesh = import_fixture(incompatible).unwrap();
        assert!(!mesh.materials[0].unlit);
        assert_eq!(
            mesh.materials[0]
                .surface
                .emissive_map
                .as_ref()
                .unwrap()
                .name,
            "composed"
        );

        doc["asset"]["generator"] = json!("third-party exporter");
        let mesh = import_fixture(doc).unwrap();
        let material = &mesh.materials[0];
        assert!(!material.unlit);
        assert_eq!(material.base_color, [0.0, 0.0, 0.0, 0.75]);
        assert_eq!(
            material.surface.emissive_map.as_ref().unwrap().name,
            "composed"
        );
    }

    #[test]
    fn a23_gltf_generates_only_missing_normals() {
        let mut doc = triangle();
        doc["nodes"] = json!([{"mesh":0},{"mesh":0,"scale":[-1,1,1]}]);
        doc["scenes"] = json!([{"nodes":[0,1]}]);
        doc["meshes"][0]["primitives"] = json!([
            {"attributes":{"POSITION":0,"NORMAL":1}}, {"attributes":{"POSITION":0}}
        ]);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.normals[0], Vec3::X.to_array());
        assert_eq!(mesh.normals[3], Vec3::Y.to_array());
        assert_eq!(mesh.normals[6], Vec3::NEG_X.to_array());
        assert_eq!(mesh.normals[9], Vec3::Y.to_array());
        // The mirrored node's triangles stay wound like the others.
        for tri in mesh.indices.as_chunks::<3>().0 {
            let [a, b, c] = tri.map(|i| Vec3::from(mesh.positions[i as usize]));
            assert!((c - a).cross(b - a).y > 0.0);
        }
    }

    #[test]
    fn a23_gltf_preserves_material_sidedness() {
        let mut doc = triangle();
        doc["materials"] = json!([{"doubleSided":false},{"doubleSided":true}]);
        doc["meshes"][0]["primitives"] = json!([
            {"attributes":{"POSITION":0},"material":0},
            {"attributes":{"POSITION":0},"material":1},
            {"attributes":{"POSITION":0}}
        ]);
        let mut scene = crate::Scene::default();
        scene.set_single(import_fixture(doc).unwrap());
        let dir = std::env::temp_dir().join(format!("sided-{}", std::process::id()));
        let saved = crate::export::export_scene_gltf(&scene, &dir, None).unwrap();
        let result: Value =
            serde_json::from_slice(&std::fs::read(saved.gltf_path).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let materials = &result["materials"];
        assert_eq!(materials[0]["doubleSided"], false);
        assert_eq!(materials[1]["doubleSided"], true);
        assert_eq!(materials[2]["doubleSided"], false);
    }

    #[test]
    fn a23_gltf_converts_16_bit_samples() {
        use gltf::image::{Data, Format::*};
        for (format, channels, expected) in [
            (R16, 1, [255, 255, 255, 255]),
            (R16G16, 2, [255, 255, 255, 128]),
            (R16G16B16, 3, [255, 128, 0, 255]),
            (R16G16B16A16, 4, [255, 128, 0, 64]),
        ] {
            let pixels = [65535u16, 32768, 0, 16384]
                .into_iter()
                .take(channels)
                .flat_map(u16::to_ne_bytes)
                .collect();
            let data = Data {
                pixels,
                format,
                width: 1,
                height: 1,
            };
            assert_eq!(
                gltf_image_rgba(data, "image".into()).unwrap().pixels,
                expected
            );
        }
    }

    fn rigged_triangle() -> Value {
        let mut doc = triangle();
        doc["meshes"][0]["primitives"][0]["attributes"] =
            json!({"POSITION":0,"JOINTS_0":3,"WEIGHTS_0":4});
        doc["nodes"] = json!([{"mesh":0,"skin":0},{}]);
        doc["scenes"] = json!([{"nodes":[0,1]}]);
        doc["skins"] = json!([{"joints":[1]}]);
        doc["animations"] = json!([{"samplers":[{"input":5,"output":6}],
            "channels":[{"sampler":0,"target":{"node":1,"path":"translation"}}]}]);
        doc
    }

    fn posed(mesh: &ViewMesh, time: f32) -> crate::anim::Pose {
        let skin = mesh.skin.as_ref().unwrap();
        skin.pose(&skin.animations[0], time, &mesh.positions, &mesh.normals)
    }

    #[test]
    fn a23_gltf_poses_each_skin_independently() {
        let mut doc = rigged_triangle();
        doc["nodes"] = json!([{"mesh":0,"skin":0},{},{"mesh":0,"skin":1},{}]);
        doc["scenes"] = json!([{"nodes":[0,1,2,3]}]);
        doc["skins"] = json!([{"joints":[1]},{"joints":[3]}]);
        doc["animations"][0]["channels"][0]["target"]["node"] = json!(3);
        let mesh = import_fixture(doc).unwrap();
        let pose = posed(&mesh, 1.);
        assert_eq!(pose.positions[0], [0.; 3]);
        assert_eq!(pose.positions[3], [200., 0., 0.]);
    }

    #[test]
    fn a23_gltf_skins_of_one_armature_share_bones() {
        let mut doc = rigged_triangle();
        doc["nodes"] = json!([{"mesh":0,"skin":0},{},{"mesh":0,"skin":1}]);
        doc["scenes"] = json!([{"nodes":[0,1,2]}]);
        doc["skins"] = json!([{"joints":[1]},{"joints":[1]}]);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.bones.len(), 1);
        let pose = posed(&mesh, 1.);
        assert_eq!(pose.positions[0], [200., 0., 0.]);
        assert_eq!(pose.positions[3], [200., 0., 0.]);
    }

    #[test]
    fn a23_gltf_places_rigs_under_their_own_armatures() {
        let mut doc = rigged_triangle();
        doc["nodes"] = json!([{"mesh":0,"skin":0},{},{"mesh":0,"skin":1},
            {"translation":[0,0,3],"children":[4]},{}]);
        doc["scenes"] = json!([{"nodes":[0,1,2,3]}]);
        doc["skins"] = json!([{"joints":[1]},{"joints":[4]}]);
        let mesh = import_fixture(doc).unwrap();
        let pose = posed(&mesh, 0.);
        assert_eq!(mesh.positions[3], [0., 300., 0.]);
        assert_eq!(pose.positions[0], [0.; 3]);
        assert_eq!(pose.positions[3], [0., 300., 0.]);
    }

    #[test]
    fn a23_gltf_keeps_helpers_between_joints() {
        let mut doc = rigged_triangle();
        doc["nodes"] = json!([{"mesh":0,"skin":0},{"children":[2]},
            {"translation":[1,0,0],"children":[3]},{}]);
        doc["skins"] = json!([{"joints":[3,1]}]);
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(mesh.bones[0].parent, Some(2));
        assert_eq!(posed(&mesh, 1.).positions[0], [300., 0., 0.]);
    }

    #[test]
    fn a23_gltf_default_pose_survives_reset() {
        let mut doc = rigged_triangle();
        doc["nodes"][1] = json!({"translation":[1,0,0]});
        doc["animations"] = json!([]);
        let mut scene = crate::Scene::default();
        scene.set_single(import_fixture(doc).unwrap());
        for _ in 0..2 {
            let model = &scene.models()[0];
            let pose = model.pose.as_ref().unwrap();
            assert_eq!(model.mesh.positions[0], [0.; 3]);
            assert_eq!(pose.positions[0], [100., 0., 0.]);
            assert_eq!(pose.bones[0], Vec3::X * 100.);
            scene.set_pose(0, None);
        }
    }

    #[test]
    fn a23_gltf_samples_cubic_tangents() {
        let mut doc = rigged_triangle();
        doc["animations"][0]["samplers"][0] =
            json!({"input":5,"output":7,"interpolation":"CUBICSPLINE"});
        let mesh = import_fixture(doc).unwrap();
        assert_eq!(posed(&mesh, 0.5).positions[0], [50., 0., 0.]);
    }

    #[test]
    fn gltf_axes_map_back_to_unreal() {
        assert_eq!(
            gltf_to_unreal(Vec3::new(0.01, 0.02, 0.03)),
            Vec3::new(1.0, 3.0, 2.0)
        );
    }

    #[test]
    fn loads_ue1_vertex_mesh_sample() {
        let Some(path) = asset("ue1/Marine_d.3d") else {
            return;
        };
        let mesh = load(&path, None).unwrap();
        assert!(mesh.triangle_count() > 0);
        assert_eq!(mesh.normals.len(), mesh.positions.len());
    }

    #[test]
    fn loads_cooked_ue4_skeletal_mesh() {
        let Some(path) = asset("ue4/cooked/CodeVein/SK_Inner_Female1.uasset") else {
            return;
        };
        use unrealizer_core::package::ue_version::{set_default, ue};
        set_default(Some(ue(4, 18)));
        let view = load(&path, None).unwrap();
        assert!(view.skin.is_some());
    }

    #[test]
    fn loads_ut99_map_as_one_merged_mesh() {
        let Some(path) = asset("ue1/UT-Logo-Map.unr") else {
            return;
        };
        let mesh = load(&path, None).unwrap();
        assert_eq!(mesh.kind, AssetKind::Map);
        assert!(mesh.triangle_count() > 0);
        assert!(mesh.materials.iter().any(|m| m.name.contains("UTLogo")));
    }

    #[test]
    fn loads_ue2_static_mesh_sample() {
        let Some(path) = asset("ue2/GeneralStatic.usx") else {
            return;
        };
        let mesh = load(&path, None).unwrap();
        assert_eq!(mesh.kind, AssetKind::StaticMesh);
        assert!(mesh.triangle_count() > 0);
    }

    #[test]
    fn round_trips_a_converted_gltf() {
        // Export a vertex mesh with the core glTF writer, then load it back.
        let (Some(data_path), Some(anim_path)) =
            (asset("ue1/Marine_d.3d"), asset("ue1/Marine_a.3d"))
        else {
            return;
        };
        let direct = load(&data_path, None).unwrap();
        let data = std::fs::read(&data_path).unwrap();
        let anim = std::fs::read(&anim_path).unwrap();
        let ir = ue1::read_vertex_mesh(&data, &anim).unwrap();
        let dir = std::env::temp_dir().join(format!("unrealizer-viewer-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Physical default: glTF stores true meters (`ir.meters_per_uu`), so
        //    re-importing into metric cm scales raw UE1 bounds by `meters_per_uu * 100`.
        let doc = unrealizer_core::export::gltf::export_mesh(&ir, "m.bin").unwrap();
        std::fs::write(dir.join("m.gltf"), &doc.json).unwrap();
        std::fs::write(dir.join("m.bin"), &doc.bin).unwrap();
        let back_phys = load(&dir.join("m.gltf"), None).unwrap();

        // 2. RawUu mode: 1 UU = 1 cm round-trips raw bounds 1:1.
        let doc_raw = unrealizer_core::export::gltf::export_mesh_with_scale(
            &ir,
            "m_raw.bin",
            unrealizer_core::ir::ExportScaleMode::RawUu,
        )
        .unwrap();
        std::fs::write(dir.join("m_raw.gltf"), &doc_raw.json).unwrap();
        std::fs::write(dir.join("m_raw.bin"), &doc_raw.bin).unwrap();
        let back_raw = load(&dir.join("m_raw.gltf"), None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(back_phys.positions.len(), direct.positions.len());
        assert_eq!(back_raw.positions.len(), direct.positions.len());
        // A script-less pair is shown turned half way round to face the
        // viewer (see `load_vertex_mesh`); the export keeps the raw mesh.
        let (lo_a, hi_a) = direct.bounds().unwrap();
        let (lo_a, hi_a) = (
            Vec3::new(-hi_a.x, -hi_a.y, lo_a.z),
            Vec3::new(-lo_a.x, -lo_a.y, hi_a.z),
        );
        let cm_scale = ir.meters_per_uu * 100.0;
        let (lo_p, hi_p) = back_phys.bounds().unwrap();
        assert!((lo_a * cm_scale - lo_p).length() < 0.2 && (hi_a * cm_scale - hi_p).length() < 0.2);
        let (lo_r, hi_r) = back_raw.bounds().unwrap();
        assert!((lo_a - lo_r).length() < 0.1 && (hi_a - hi_r).length() < 0.1);
    }

    #[test]
    fn round_trips_animated_skeletal_gltf() {
        let Some(path) = asset("HumanFemaleA.ukx") else {
            return;
        };
        let (pkg, data) = Package::open(&path).unwrap();
        let ch =
            unrealizer_core::assets::ue2::read_character_named(&pkg, &data, Some("MercFemaleB"))
                .unwrap();
        assert!(!ch.animations.is_empty());
        let doc = unrealizer_core::export::gltf::export_character(&ch, "m.bin").unwrap();
        let dir = std::env::temp_dir().join(format!("unrealizer-anim-gltf-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.gltf"), &doc.json).unwrap();
        std::fs::write(dir.join("m.bin"), &doc.bin).unwrap();
        let back = load(&dir.join("m.gltf"), None).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let skin = back.skin.as_ref().expect("skinned glTF should load Skin");
        assert!(!skin.animations.is_empty());
        assert_eq!(back.animation_names.len(), skin.animations.len());
        let pose = skin.pose(&skin.animations[0], 0.1, &back.positions, &back.normals);
        assert_eq!(pose.positions.len(), back.positions.len());
        assert!(pose.positions.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn a_loose_rigged_model_lying_down_is_stood_up_facing_front() {
        use unrealizer_core::ir::{IrBone, IrSkeleton};
        // Root at the origin; (name, parent, offset from the parent).
        let skeleton = |bones: &[(&str, i32, [f32; 3])]| {
            let mut s = IrSkeleton::new();
            for &(name, parent, offset) in bones {
                let mut b = IrBone::new(name, parent);
                b.bind_translation = offset;
                s.add_bone(b);
            }
            s
        };
        // Lying on its back: head toward +Y, toes pointing up (+Z).
        let lying = skeleton(&[
            ("pelvis", -1, [0.0; 3]),
            ("head", 0, [0.0, 6.0, 0.5]),
            ("l_ankle", 0, [1.0, -9.0, 0.0]),
            ("l_toe", 2, [0.0, 0.0, 2.0]),
        ]);
        let turn = stand_up_turn(&lying);
        let head = turn.transform_vector3(Vec3::new(0.0, 6.0, 0.5));
        let toe = turn.transform_vector3(Vec3::new(0.0, 0.0, 2.0));
        assert!(head.abs_diff_eq(Vec3::new(0.0, 0.5, 6.0), 1e-4), "{head}");
        assert!(toe.abs_diff_eq(Vec3::new(0.0, 2.0, 0.0), 1e-4), "{toe}");
        // Standing (head above the root) and headless skeletons are left alone.
        let standing = skeleton(&[("Bip01", -1, [0.0; 3]), ("Bip01 Head", 0, [0.0, 1.0, 60.0])]);
        assert_eq!(stand_up_turn(&standing), Mat4::IDENTITY);
        let prop = skeleton(&[("Root", -1, [0.0; 3]), ("Barrel", 0, [0.0, 40.0, 0.0])]);
        assert_eq!(stand_up_turn(&prop), Mat4::IDENTITY);
    }

    #[test]
    fn loads_a_loose_psk_and_explains_a_lone_psa() {
        use unrealizer_core::ir::{
            IrBone, IrInfluence, IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrSkeleton,
            IrVertex,
        };
        let mut sk = IrSkeleton::new();
        sk.add_bone(IrBone::new("Root", -1));
        let mut mesh = IrSkeletalMesh::new("Body");
        for p in [[0.0, 0.0, 0.0], [0.0, 0.0, 10.0], [10.0, 0.0, 0.0]] {
            let mut v = IrVertex::new(p, [0.0, 0.0]);
            v.influences.push(IrInfluence {
                bone: 0,
                weight: 1.0,
            });
            mesh.add_vertex(v);
        }
        mesh.indices = vec![0, 1, 2];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        mesh.materials.push(IrMeshMaterial::default());
        mesh.skeleton = sk;
        let bytes = unrealizer_core::export::psk::export_psk(&mesh, &["Skin".into()]).unwrap();

        let dir = std::env::temp_dir().join(format!("unrealizer-psk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let psk = dir.join("Body.PSK");
        std::fs::write(&psk, bytes).unwrap();
        let lone = dir.join("Solo.psa");
        std::fs::write(&lone, b"ANIMHEAD").unwrap();

        let view = load(&psk, None).unwrap();
        let lone_error = load(&lone, None).unwrap_err().to_string();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(view.triangle_count(), 1);
        assert_eq!(view.bones.len(), 1);
        assert_eq!(view.kind, AssetKind::Character);
        assert!(lone_error.contains("Solo.psk"), "{lone_error}");
    }

    #[test]
    fn an_import_script_opens_the_mesh_named() {
        let dir = std::env::temp_dir().join(format!("unrealizer-mac-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // One triangle, three vertices, one frame.
        let mut data = vec![0u8; 48];
        data[0] = 1;
        data[2] = 3;
        data.extend_from_slice(&[0, 0, 1, 0, 2, 0, 0, 0, 0, 0, 255, 0, 0, 255, 0, 0]);
        let mut anim = vec![1, 0, 12, 0];
        anim.extend_from_slice(&[8, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0x40, 0]);
        for name in ["vase", "lamp"] {
            std::fs::write(dir.join(format!("{name}_d.3d")), &data).unwrap();
            std::fs::write(dir.join(format!("{name}_a.3d")), &anim).unwrap();
            std::fs::write(
                dir.join(format!("{name}.mac")),
                format!("MESH IMPORT MESH={name}1 ANIVFILE={name}_a.3d DATAFILE={name}_d.3d\n"),
            )
            .unwrap();
        }
        let all = dir.join("all.mac");
        std::fs::write(&all, "MACRO PLAY FILE=vase.mac\nMACRO PLAY FILE=lamp.mac\n").unwrap();

        let entry = |name: &str| PackageEntry {
            name: name.into(),
            class: "Mesh".into(),
            export_index: None,
        };
        assert_eq!(load(&all, Some(&entry("lamp1"))).unwrap().name, "lamp1");
        let err = format!("{:#}", load(&all, None).unwrap_err());
        assert!(err.contains("vase.mac") && err.contains("lamp1"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_asset_routes_loose_files_to_matching_viewers() {
        let dir = std::env::temp_dir().join(format!("unrealizer-assets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let uc = dir.join("Sample.uc");
        std::fs::write(&uc, b"class Sample extends Actor;").unwrap();
        assert!(matches!(
            load_asset(&uc, None).unwrap(),
            LoadedAsset::Script { .. }
        ));

        let json = dir.join("recipe.json");
        std::fs::write(&json, b"{\"name\":\"ok\"}").unwrap();
        match load_asset(&json, None).unwrap() {
            LoadedAsset::Text(t) => {
                assert!(t.text.contains("\"ok\""));
                assert_eq!(t.path.as_deref(), Some(json.as_path()));
            }
            other => panic!("expected Text, got {other:?}"),
        }

        let t3d = dir.join("legacy.t3d");
        std::fs::write(&t3d, b"Begin Actor Name=Test\xFF\nEnd Actor\n").unwrap();
        match load_asset(&t3d, None).unwrap() {
            LoadedAsset::Text(t) => assert!(t.path.is_none()),
            other => panic!("expected Text, got {other:?}"),
        }

        let png = dir.join("tex.png");
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([255, 0, 0, 255]));
        img.save(&png).unwrap();
        match load_asset(&png, None).unwrap() {
            LoadedAsset::Texture(t) => {
                assert_eq!((t.width, t.height), (4, 4));
                assert_eq!(t.mips.len(), 1);
            }
            other => panic!("expected Texture, got {other:?}"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_slot_material_supports_png_ue2_textures_and_shaders() {
        use unrealizer_core::ir::material::BlendMode;

        if let Some(png) = asset("ue1/JMarine7.png") {
            let mat = load_slot_material(&png, None).unwrap();
            assert!(mat.material.texture.is_some());
            assert_eq!(mat.material.blend_mode, BlendMode::Opaque);
            assert!(!mat.material.masked);
        }

        if let Some(utx) = asset("ue2/ServerIcons.utx") {
            let entries = list_package_materials(&utx).unwrap();
            assert!(!entries.is_empty());
            let tex_entry = entries
                .iter()
                .find(|e| is_texture_class(&e.class))
                .expect("ServerIcons.utx should have a Texture");
            let mat = load_slot_material(&utx, Some(tex_entry)).unwrap();
            assert!(mat.material.texture.is_some());
            assert_eq!(mat.material.name, tex_entry.name);
        }

        if let Some(mat_utx) = asset("T_CharacterSkins.utx") {
            let entries = list_package_materials(&mat_utx).unwrap();
            let shader_entry = entries
                .iter()
                .find(|e| is_material_class(&e.class))
                .expect("T_CharacterSkins.utx should have a UE2 material export");
            let mat = load_slot_material(&mat_utx, Some(shader_entry)).unwrap();
            assert!(
                mat.summary.is_some(),
                "resolved UE2 shader should provide a summary"
            );
        }

        if let Some(ukx) = asset("HumanFemaleA.ukx") {
            let candidates = candidate_material_packages(&ukx);
            assert!(candidates.contains(&ukx));
            assert!(candidates.len() > 1);
        }
    }

    #[test]
    fn texture_classes_include_cube_cube_array_and_2d_array() {
        for cls in [
            "Texture",
            "Texture2D",
            "TextureCube",
            "TextureCubeArray",
            "Texture2DArray",
            "Cubemap",
        ] {
            assert!(is_texture_class(cls), "{cls}");
            assert!(VIEWABLE_CLASSES.contains(&cls), "{cls}");
        }
    }

    #[test]
    fn load_gltf_loads_unskinned_morph_only_animation() {
        use base64::Engine as _;
        // 3 vertices (triangle), 1 morph target shifting vertex 0 by +2.0 Y (=> +200 Z in UE).
        let mut bin = Vec::new();
        for f in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
            bin.extend(f.to_le_bytes());
        }
        let delta_off = bin.len();
        for f in [0.0f32, 2.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0] {
            bin.extend(f.to_le_bytes());
        }
        let idx_off = bin.len();
        for i in [0u16, 1, 2] {
            bin.extend(i.to_le_bytes());
        }
        bin.resize(bin.len().next_multiple_of(4), 0);
        let time_off = bin.len();
        for f in [0.0f32, 0.1] {
            bin.extend(f.to_le_bytes());
        }
        let weight_off = bin.len();
        for f in [0.0f32, 1.0] {
            bin.extend(f.to_le_bytes());
        }
        let uri = format!(
            "data:application/octet-stream;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bin)
        );
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "uri": uri, "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": 36 },
                { "buffer": 0, "byteOffset": delta_off, "byteLength": 36 },
                { "buffer": 0, "byteOffset": idx_off, "byteLength": 6 },
                { "buffer": 0, "byteOffset": time_off, "byteLength": 8 },
                { "buffer": 0, "byteOffset": weight_off, "byteLength": 8 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [1, 1, 0] },
                { "bufferView": 1, "componentType": 5126, "count": 3, "type": "VEC3", "min": [0, 0, 0], "max": [0, 2, 0] },
                { "bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR" },
                { "bufferView": 3, "componentType": 5126, "count": 2, "type": "SCALAR", "min": [0], "max": [0.1] },
                { "bufferView": 4, "componentType": 5126, "count": 2, "type": "SCALAR", "min": [0], "max": [1] }
            ],
            "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 2, "targets": [{ "POSITION": 1 }] }] }],
            "nodes": [{ "mesh": 0 }],
            "scenes": [{ "nodes": [0] }],
            "scene": 0,
            "animations": [{
                "name": "Wave",
                "samplers": [{ "input": 3, "output": 4, "interpolation": "LINEAR" }],
                "channels": [{ "sampler": 0, "target": { "node": 0, "path": "weights" } }]
            }]
        });
        let dir =
            std::env::temp_dir().join(format!("gltf-morph-only-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("morph.gltf");
        std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let view = load_gltf(&path).unwrap();
        assert_eq!(view.animation_names, ["Wave"]);
        let skin = view
            .skin
            .as_ref()
            .expect("unskinned morph gets identity skin");
        let posed = skin.pose(&skin.animations[0], 0.1, &view.positions, &view.normals);
        assert!(
            (posed.positions[0][2] - 200.0).abs() < 1e-2,
            "{:?}",
            posed.positions[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_gltf_preserves_lossless_skeletal_and_morph_animation() {
        use unrealizer_core::export::gltf::export_character_glb_with_scale;
        use unrealizer_core::ir::scale::ExportScaleMode;
        use unrealizer_core::ir::{
            IrAnimSequence, IrBone, IrBoneTrack, IrCharacter, IrInfluence, IrMeshSection,
            IrMorphSequence, IrMorphTarget, IrVertex,
        };
        let mut ch = IrCharacter::new("lossless");
        ch.skeleton.bones.push(IrBone::new("root", -1));
        let mut v = IrVertex::new([0.0, 0.0, 10.0], [0.0, 0.0]);
        v.influences = vec![IrInfluence {
            bone: 0,
            weight: 1.0,
        }];
        ch.mesh.vertices.push(v);
        ch.mesh.indices = vec![0, 0, 0];
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let mut up = IrMorphTarget::new("up");
        up.position_deltas = vec![[0.0, 0.0, 4.0]];
        ch.mesh.morph_targets.push(up);
        ch.mesh.morph_sequences.push(IrMorphSequence {
            name: "Jump".into(),
            start_frame: 0,
            num_frames: 2,
            rate: 10.0,
        });
        let mut seq = IrAnimSequence::new("Jump");
        let mut track = IrBoneTrack::new(0);
        track.times = vec![0.0, 0.1];
        track.rotations = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        track.translations = vec![[0.0, 0.0, 0.0], [0.0, 0.0, 20.0]];
        seq.tracks.push(track);
        ch.animations.push(seq);
        let glb = export_character_glb_with_scale(&ch, ExportScaleMode::RawUu).unwrap();
        let dir = std::env::temp_dir().join(format!("gltf-lossless-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lossless.glb");
        std::fs::write(&path, glb).unwrap();
        let view = load_gltf(&path).unwrap();
        assert_eq!(view.animation_names, ["Jump"]);
        let skin = view.skin.as_ref().unwrap();
        assert_eq!(skin.animations.len(), 1);
        let posed = skin.pose(&skin.animations[0], 0.1, &view.positions, &view.normals);
        // Base z=10, bone moves +20, morph target adds +4 => z=34.
        assert!(
            (posed.positions[0][2] - 34.0).abs() < 1e-2,
            "{:?}",
            posed.positions[0]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_audio_file_asset_prepares_playback_wav_off_ui_thread() {
        use unrealizer_core::codecs::audio::{parse_wav, write_pcm_wav};
        let dir = std::env::temp_dir().join(format!("audio-prep-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();

        // PCM WAV needs no duplicate playback buffer.
        let pcm = write_pcm_wav(1, 8000, 16, &[0, 0, 10, 0]);
        let pcm_path = dir.join("pcm.wav");
        std::fs::write(&pcm_path, &pcm).unwrap();
        let LoadedAsset::Audio(pcm_view) = load_audio_file_asset(&pcm_path, "wav").unwrap() else {
            panic!("expected audio");
        };
        assert!(pcm_view.playback_wav.is_none());

        // MS-ADPCM WAV is decoded once on the loader thread while preserving original bytes.
        let mut adpcm = write_pcm_wav(1, 8000, 4, &[0u8; 8]);
        adpcm[20..22].copy_from_slice(&2u16.to_le_bytes()); // WAVE_FORMAT_MS_ADPCM
        adpcm[28..32].copy_from_slice(&16000u32.to_le_bytes());
        adpcm[32..34].copy_from_slice(&8u16.to_le_bytes());
        let mut extra = vec![0u8, 0];
        extra.extend(4u16.to_le_bytes());
        extra.extend(7u16.to_le_bytes());
        for (a, b) in [
            (256i16, 0i16),
            (512, -256),
            (0, 0),
            (192, 64),
            (240, 0),
            (460, -208),
            (392, -232),
        ] {
            extra.extend(a.to_le_bytes());
            extra.extend(b.to_le_bytes());
        }
        extra[0] = (extra.len() - 2) as u8;
        adpcm[16..20].copy_from_slice(&(16 + extra.len() as u32).to_le_bytes());
        adpcm.splice(36..36, extra);
        let riff_size = adpcm.len() as u32 - 8;
        adpcm[4..8].copy_from_slice(&riff_size.to_le_bytes());
        let adpcm_path = dir.join("adpcm.wav");
        std::fs::write(&adpcm_path, &adpcm).unwrap();
        let LoadedAsset::Audio(adpcm_view) = load_audio_file_asset(&adpcm_path, "wav").unwrap()
        else {
            panic!("expected audio");
        };
        assert_eq!(adpcm_view.bytes, adpcm);
        let prepared = adpcm_view
            .playback_wav
            .as_deref()
            .expect("loader must pre-decode non-PCM WAV");
        assert_eq!(parse_wav(prepared).unwrap().format_tag, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_ue45_asset_from_loaded_prefers_export_index_on_duplicate_names() {
        use unrealizer_core::archive::LoadedPackage;
        use unrealizer_core::package::fixtures::minimal_ue4_5_package;
        use unrealizer_core::package::{ExportEntry, ObjectRef};
        let bytes = minimal_ue4_5_package(-7, 522, 0, "SoundWave", "Dup");
        let mut pkg = Package::parse(&bytes).unwrap();
        let mut second = pkg.exports[0].clone();
        second.outer = ObjectRef::Export(99);
        second.object_name = "Dup".into();
        // Make export 0 fail with negative offset so choosing index 1 produces a distinct error.
        pkg.exports[0].serial_offset = -1;
        pkg.exports[0].serial_size = 10;
        let mut third: ExportEntry = second;
        third.serial_offset = 0;
        third.serial_size = 10;
        pkg.exports.push(third);
        let lp = LoadedPackage {
            path: "Dup.uasset".into(),
            package: pkg,
            data: bytes,
            bulk: None,
            optional: None,
            legacy_offset_delta: 0,
            zen: false,
            slot_materials: Vec::new(),
        };
        let entry0 = PackageEntry {
            name: "Dup".into(),
            class: "SoundWave".into(),
            export_index: Some(0),
        };
        let err0 = load_ue45_asset_from_loaded(
            &lp,
            Some(&entry0),
            "Dup.uasset".into(),
            None,
            None,
            |_| Err(unrealizer_core::error::ParseError::MissingExport { name: "x".into() }),
        )
        .unwrap_err()
        .to_string();
        assert!(err0.contains("negative serial offset"), "err0: {err0}");
        let entry1 = PackageEntry {
            name: "Dup".into(),
            class: "SoundWave".into(),
            export_index: Some(1),
        };
        let err1 = load_ue45_asset_from_loaded(
            &lp,
            Some(&entry1),
            "Dup.uasset".into(),
            None,
            None,
            |_| Err(unrealizer_core::error::ParseError::MissingExport { name: "x".into() }),
        )
        .unwrap_err()
        .to_string();
        assert!(!err1.contains("negative serial offset"), "err1: {err1}");
    }

    #[test]
    fn load_gltf_ignores_morph_mesh_outside_default_scene() {
        use unrealizer_core::ir::{
            ExportScaleMode, IrCharacter, IrMeshSection, IrMorphSequence, IrMorphTarget, IrVertex,
        };
        let mut ch = IrCharacter::new("morph");
        ch.mesh.vertices = vec![
            IrVertex::new([0.0, 0.0, 0.0], [0.0, 0.0]),
            IrVertex::new([1.0, 0.0, 0.0], [1.0, 0.0]),
            IrVertex::new([0.0, 1.0, 0.0], [0.0, 1.0]),
        ];
        ch.mesh.indices = vec![0, 1, 2];
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let mut up = IrMorphTarget::new("up");
        up.position_deltas = vec![[0.0, 0.0, 4.0]; 3];
        ch.mesh.morph_targets.push(up);
        ch.mesh.morph_sequences.push(IrMorphSequence {
            name: "Blink".into(),
            start_frame: 0,
            num_frames: 2,
            rate: 10.0,
        });
        let glb = unrealizer_core::export::gltf::export_character_glb_with_scale(
            &ch,
            ExportScaleMode::RawUu,
        )
        .unwrap();
        let json_len = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
        let mut json: serde_json::Value = serde_json::from_slice(&glb[20..20 + json_len]).unwrap();
        let bin = &glb[20 + json_len + 8..];

        // Node 0 stays outside the default scene with morph targets; node 1 is the
        // visible non-morph mesh with the exact same vertex count.
        let mut plain_prim = json["meshes"][0]["primitives"][0].clone();
        plain_prim.as_object_mut().unwrap().remove("targets");
        json["meshes"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": "Visible",
                "primitives": [plain_prim]
            }));
        json["nodes"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::json!({
                "name": "Visible",
                "mesh": 1
            }));
        json["scenes"][0]["nodes"] = serde_json::json!([1]);

        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while !json_bytes.len().is_multiple_of(4) {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut rebuilt = Vec::with_capacity(total);
        rebuilt.extend_from_slice(b"glTF");
        rebuilt.extend_from_slice(&2u32.to_le_bytes());
        rebuilt.extend_from_slice(&(total as u32).to_le_bytes());
        rebuilt.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(b"JSON");
        rebuilt.extend_from_slice(&json_bytes);
        rebuilt.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        rebuilt.extend_from_slice(b"BIN\0");
        rebuilt.extend_from_slice(bin);

        let dir = std::env::temp_dir().join(format!("gltf-morph-scene-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("scene.glb");
        std::fs::write(&path, rebuilt).unwrap();
        let mesh = load_gltf(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(mesh.morph_target_count, 0);
        assert!(mesh.skin.is_none());
    }

    #[test]
    fn resolve_ue1_procedural_texture_follows_chains_same_names_and_breaks_cycles() {
        use unrealizer_core::binary::BinaryWriter;
        use unrealizer_core::package::compact_index::write_compact_index;
        use unrealizer_core::package::fixtures::minimal_compact_package;
        use unrealizer_core::package::{ImportEntry, NameTableEntry, ObjectRef};

        let mut data = minimal_compact_package(69, false, "Texture", "Water");
        *data.last_mut().unwrap() = 18;
        let mut offset = BinaryWriter::new();
        write_compact_index(&mut offset, data.len() as i32 + 2);
        data.extend(offset.into_bytes());
        data.extend([0, 1, 0, 0, 0, 0, 1, 200]);
        data.extend(1_i32.to_le_bytes().repeat(2));
        data.extend([0, 0]);

        let mut pkg = Package::parse(&data).unwrap();
        let base_export = pkg.exports[0].clone();
        let base_mip = data[base_export.serial_offset as usize + 1..].to_vec();

        let add_name = |p: &mut Package, s: &str| -> u8 {
            let idx = p.names.len() as u8;
            p.names.push(NameTableEntry {
                name: s.to_string(),
                ..p.names[0].clone()
            });
            idx
        };
        let src_prop = add_name(&mut pkg, "SourceTexture");
        let glass_prop = add_name(&mut pkg, "GlassTexture");

        let add_class = |p: &mut Package, cls: &str| -> ObjectRef {
            let idx = p.imports.len() as u32;
            p.imports.push(ImportEntry {
                class_package: "Core".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Null,
                object_name: cls.into(),
            });
            ObjectRef::Import(idx)
        };
        let wet_cls = add_class(&mut pkg, "WetTexture");
        let ice_cls = add_class(&mut pkg, "IceTexture");

        let mut push_wrapper = |cls: ObjectRef, name: &str, prop_idx: u8, target_ref: u8| {
            let off = data.len() as i64;
            data.extend([prop_idx, 5, target_ref, 0]);
            let mut dummy_mip = base_mip.clone();
            dummy_mip[6] = 0;
            data.extend_from_slice(&dummy_mip);
            let mut exp = base_export.clone();
            exp.class = cls;
            exp.object_name = name.into();
            exp.serial_offset = off;
            exp.serial_size = data.len() as i64 - off;
            pkg.exports.push(exp);
        };
        // Export 1 (idx 1): WetTexture also named "Water" -> Export 1 (`Texture "Water"` at idx 0)
        push_wrapper(wet_cls, "Water", src_prop, 1);
        // Export 2 (idx 2): IceTexture -> Export 1 (`Texture "Water"`) via GlassTexture
        push_wrapper(ice_cls, "Glaze", glass_prop, 1);
        // Export 3 (idx 3): WetTexture -> IceTexture "Glaze" (3, 1-based) -> Texture "Water"
        push_wrapper(wet_cls, "ChainWet", src_prop, 3);
        // Exports 4 & 5 (idx 4, 5): CycleA (5) <-> CycleB (6)
        push_wrapper(wet_cls, "CycleA", src_prop, 6);
        push_wrapper(wet_cls, "CycleB", src_prop, 5);

        let (same_tex, same_name) =
            resolve_ue1_procedural_texture(&pkg, &data, 1).expect("same-name target resolves");
        assert_eq!(same_name, "Water");
        assert_eq!(same_tex.base().unwrap().pixels[0], 200);

        let (chain_tex, chain_name) =
            resolve_ue1_procedural_texture(&pkg, &data, 3).expect("2-hop chain resolves");
        assert_eq!(chain_name, "Water");
        assert_eq!(chain_tex.base().unwrap().pixels[0], 200);

        assert!(resolve_ue1_procedural_texture(&pkg, &data, 4).is_none());

        // Export 6 (idx 6): IceTexture whose SourceTexture points to a cycle (export 5)
        // must still fall back to its valid GlassTexture (export 1 = Texture "Water").
        let off = data.len() as i64;
        data.extend([src_prop, 5, 5, glass_prop, 5, 1, 0]);
        let mut dummy_mip = base_mip.clone();
        dummy_mip[6] = 0;
        data.extend_from_slice(&dummy_mip);
        let mut exp = base_export.clone();
        exp.class = ice_cls;
        exp.object_name = "CyclicSrcIce".into();
        exp.serial_offset = off;
        exp.serial_size = data.len() as i64 - off;
        pkg.exports.push(exp);
        let (fallback_tex, fallback_name) = resolve_ue1_procedural_texture(&pkg, &data, 6)
            .expect("ice falls back to GlassTexture when SourceTexture cycles");
        assert_eq!(fallback_name, "Water");
        assert_eq!(fallback_tex.base().unwrap().pixels[0], 200);

        // Export 7 (idx 7): Local Texture "GlassReal" (px=180).
        // Export 8 (idx 8): IceTexture importing external "Water" (must NOT pick local
        // Texture "Water" at idx 0) with valid local GlassTexture -> "GlassReal" (export 8).
        let off_g = data.len() as i64;
        data.push(0); // None terminator
        let mut glass_mip = base_mip.clone();
        glass_mip[6] = 180;
        data.extend_from_slice(&glass_mip);
        let mut exp_g = base_export.clone();
        exp_g.object_name = "GlassReal".into();
        exp_g.serial_offset = off_g;
        exp_g.serial_size = data.len() as i64 - off_g;
        pkg.exports.push(exp_g);
        let glass_export_ref = pkg.exports.len() as u8;

        let _ext_water_imp = add_class(&mut pkg, "Water");
        let ext_water_ref = 0x80u8 | (pkg.imports.len() as u8);
        let off_i = data.len() as i64;
        data.extend([
            src_prop,
            5,
            ext_water_ref,
            glass_prop,
            5,
            glass_export_ref,
            0,
        ]);
        let mut dummy_i = base_mip.clone();
        dummy_i[6] = 0;
        data.extend_from_slice(&dummy_i);
        let mut exp_i = base_export.clone();
        exp_i.class = ice_cls;
        exp_i.object_name = "ExtSrcIce".into();
        exp_i.serial_offset = off_i;
        exp_i.serial_size = data.len() as i64 - off_i;
        pkg.exports.push(exp_i);
        let ext_ice_idx = pkg.exports.len() - 1;
        let (ext_tex, ext_name) = resolve_ue1_procedural_texture(&pkg, &data, ext_ice_idx)
            .expect("external import falls through to local GlassTexture");
        assert_eq!(ext_name, "GlassReal");
        assert_eq!(ext_tex.base().unwrap().pixels[0], 180);

        // Nested wrapper with missing external source and valid stored pixels (px=77)
        // falls back to its own pixels when referenced by an outer wrapper.
        let off_n = data.len() as i64;
        data.extend([src_prop, 5, ext_water_ref, 0]);
        let mut nested_mip = base_mip.clone();
        nested_mip[6] = 77;
        data.extend_from_slice(&nested_mip);
        let mut exp_n = base_export.clone();
        exp_n.class = wet_cls;
        exp_n.object_name = "NestedMissingWet".into();
        exp_n.serial_offset = off_n;
        exp_n.serial_size = data.len() as i64 - off_n;
        pkg.exports.push(exp_n);
        let nested_ref = pkg.exports.len() as u8;

        let off_o = data.len() as i64;
        data.extend([src_prop, 5, nested_ref, 0]);
        let mut outer_mip = base_mip.clone();
        outer_mip[6] = 0;
        data.extend_from_slice(&outer_mip);
        let mut exp_o = base_export.clone();
        exp_o.class = wet_cls;
        exp_o.object_name = "OuterWet".into();
        exp_o.serial_offset = off_o;
        exp_o.serial_size = data.len() as i64 - off_o;
        pkg.exports.push(exp_o);
        let outer_idx = pkg.exports.len() - 1;
        let (nested_tex, nested_name) = resolve_ue1_procedural_texture(&pkg, &data, outer_idx)
            .expect("nested wrapper with missing import falls back to own pixels");
        assert_eq!(nested_name, "NestedMissingWet");
        assert_eq!(nested_tex.base().unwrap().pixels[0], 77);
    }
}
