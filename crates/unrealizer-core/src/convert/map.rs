//! Map conversion: a UE1 level's BSP, textures and actors resolved into
//! export-ready meshes and materials.
//!
//! Textures and meshes a map imports from other packages (`GenFluid.utx`,
//! `BotPack.u`, ...) are looked up by package name in caller-supplied search
//! directories, the same way the engine searches its `Paths`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::assets::common::export_class_name;
use crate::assets::{level, ue1};
use crate::error::Result;
use crate::ir::fidelity::FidelityReport;
use crate::ir::level::poly_flags;
use crate::ir::material::{translate_legacy_to_pbr, IrMaterial};
use crate::ir::{
    IrActor, IrBspPoly, IrLevel, IrMeshSection, IrSkeletalMesh, IrTexture, IrVertex,
};
use crate::package::{ObjectRef, Package};

/// File extensions the engine searches for a package name.
const PACKAGE_EXTENSIONS: [&str; 7] = ["utx", "u", "usx", "ukx", "unr", "ut2", "uax"];

/// Finds and caches packages by name across search directories.
pub struct PackageSearch {
    dirs: Vec<PathBuf>,
    cache: HashMap<String, Option<(Package, Vec<u8>)>>,
}

impl PackageSearch {
    pub fn new(dirs: Vec<PathBuf>) -> Self {
        PackageSearch {
            dirs,
            cache: HashMap::new(),
        }
    }

    /// Load (once) the package called `name`, or `None` when no search
    /// directory holds it or it fails to parse.
    pub fn get(&mut self, name: &str) -> Option<&(Package, Vec<u8>)> {
        let key = name.to_ascii_lowercase();
        if !self.cache.contains_key(&key) {
            let found = find_package_file(&self.dirs, name).and_then(|path| {
                let data = std::fs::read(path).ok()?;
                let pkg = Package::parse(&data).ok()?;
                Some((pkg, data))
            });
            self.cache.insert(key.clone(), found);
        }
        self.cache.get(&key).and_then(Option::as_ref)
    }
}

fn find_package_file(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let stem_matches = path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(name));
            let ext_matches = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| PACKAGE_EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)));
            if stem_matches && ext_matches && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// The outermost package name and object name of an import.
fn import_path(pkg: &Package, index: u32) -> Option<(String, String)> {
    let import = pkg.imports.get(index as usize)?;
    let mut outer = import.outer;
    let mut top = None;
    let mut guard = 0;
    while let ObjectRef::Import(i) = outer {
        let parent = pkg.imports.get(i as usize)?;
        top = Some(parent.object_name.clone());
        outer = parent.outer;
        guard += 1;
        if guard > 64 {
            return None;
        }
    }
    Some((top?, import.object_name.clone()))
}

/// A resolved map, ready for export.
pub struct MapClosure {
    pub level: IrLevel,
    /// World geometry (the BSP), sections indexing the shared slot lists.
    pub world: IrSkeletalMesh,
    /// Meshes drawn by actors (frame 0 / bind pose), sections indexing the
    /// shared slot lists.
    pub placed_meshes: Vec<IrSkeletalMesh>,
    /// Actors with the index of the placed mesh each one draws.
    pub actors: Vec<(IrActor, Option<usize>)>,
    pub materials: Vec<Option<IrMaterial>>,
    pub textures: Vec<Option<IrTexture>>,
    /// `(texture name, resolved)` per slot, for the manifest.
    pub texture_status: Vec<(String, bool)>,
    pub report: FidelityReport,
}

/// Load a map package's level and resolve its textures and actor meshes.
pub fn load_map(
    source: &str,
    pkg: &Package,
    data: &[u8],
    search: &mut PackageSearch,
) -> Result<MapClosure> {
    let level = level::read_level(pkg, data)?;
    let mut report = FidelityReport::new(source.to_string(), "gltf");
    let mut slots = SlotTable::default();

    let world = build_world(&level.bsp, pkg, data, search, &mut slots, &mut report);

    let mut placed_meshes = Vec::new();
    let mut mesh_index: HashMap<i32, Option<usize>> = HashMap::new();
    let mut actors = Vec::with_capacity(level.actors.len());
    let mut no_mesh_default = 0usize;
    for actor in &level.actors {
        let drawn = match actor.mesh {
            Some(mesh_ref) if !actor.hidden && actor.draw_type.is_none_or(|t| t == 2) => {
                *mesh_index.entry(mesh_ref.to_raw()).or_insert_with(|| {
                    let mesh = load_placed_mesh(pkg, data, mesh_ref, search, &mut slots)?;
                    placed_meshes.push(mesh);
                    Some(placed_meshes.len() - 1)
                })
            }
            _ => None,
        };
        if drawn.is_none() && actor.mesh.is_none() && is_pickup_or_decoration(&actor.class) {
            no_mesh_default += 1;
        }
        actors.push((actor.clone(), drawn));
    }
    if no_mesh_default > 0 {
        report.loss_lit(
            crate::ir::fidelity::FidelitySeverity::Warning,
            "actors",
            "actors whose mesh comes from class defaults (pickups, decorations) are exported as empty nodes",
        );
    }
    report.preserve(format!(
        "{} BSP polygons, {} actors, {} placed meshes",
        level.bsp.len(),
        level.actors.len(),
        placed_meshes.len()
    ));
    report.defaulted("roughness 0.8");
    report.defaulted("metallic 0.0");

    Ok(MapClosure {
        level,
        world,
        placed_meshes,
        actors,
        materials: slots.materials,
        textures: slots.textures,
        texture_status: slots.status,
        report,
    })
}

fn is_pickup_or_decoration(class: &str) -> bool {
    !matches!(
        class,
        "Brush" | "Light" | "PathNode" | "PlayerStart" | "ZoneInfo" | "LevelInfo" | "Camera"
    )
}

/// Shared material slot list for the whole map, deduplicated by
/// `(package name, texture name, poly flags)`.
#[derive(Default)]
struct SlotTable {
    index: HashMap<(String, String, u32), usize>,
    materials: Vec<Option<IrMaterial>>,
    textures: Vec<Option<IrTexture>>,
    status: Vec<(String, bool)>,
}

impl SlotTable {
    /// The slot for `texture` (a reference inside `pkg`) drawn with `flags`.
    fn slot(
        &mut self,
        pkg: &Package,
        data: &[u8],
        texture: ObjectRef,
        flags: u32,
        search: &mut PackageSearch,
    ) -> usize {
        let (package_name, name) = texture_path(pkg, texture);
        self.slot_with(package_name, name, flags, || {
            resolve_texture(pkg, data, texture, search)
        })
    }

    fn slot_with(
        &mut self,
        package_name: String,
        name: String,
        flags: u32,
        resolve: impl FnOnce() -> Option<IrTexture>,
    ) -> usize {
        let key = (package_name.to_ascii_lowercase(), name.clone(), flags);
        if let Some(&slot) = self.index.get(&key) {
            return slot;
        }
        let resolved = resolve();
        let material = translate_legacy_to_pbr(&name, resolved.clone(), None, None, flags, false);
        let slot = self.materials.len();
        self.status.push((
            if package_name.is_empty() {
                name.clone()
            } else {
                format!("{package_name}.{name}")
            },
            resolved.is_some(),
        ));
        self.materials.push(Some(material));
        self.textures.push(resolved);
        self.index.insert(key, slot);
        slot
    }
}

/// `(package name, object name)` of a texture reference; the package name is
/// empty for objects inside `pkg` itself.
fn texture_path(pkg: &Package, texture: ObjectRef) -> (String, String) {
    match texture {
        ObjectRef::Null => (String::new(), "Untextured".to_string()),
        ObjectRef::Export(i) => (
            String::new(),
            pkg.exports
                .get(i as usize)
                .map(|e| e.object_name.clone())
                .unwrap_or_default(),
        ),
        ObjectRef::Import(i) => import_path(pkg, i).unwrap_or_default(),
    }
}

fn resolve_texture(
    pkg: &Package,
    data: &[u8],
    texture: ObjectRef,
    search: &mut PackageSearch,
) -> Option<IrTexture> {
    match texture {
        ObjectRef::Null => None,
        ObjectRef::Export(i) => crate::assets::read_texture(data, pkg, i as usize).ok(),
        ObjectRef::Import(i) => {
            let (package_name, name) = import_path(pkg, i)?;
            let (other, other_data) = search.get(&package_name)?;
            let index = other.exports.iter().position(|e| {
                e.object_name.eq_ignore_ascii_case(&name)
                    && export_class_name(other, e).contains("Texture")
            })?;
            crate::assets::read_texture(other_data, other, index).ok()
        }
    }
}

/// Fan-triangulate the drawable BSP polygons into one static mesh, one
/// section per material slot.
fn build_world(
    polys: &[IrBspPoly],
    pkg: &Package,
    data: &[u8],
    search: &mut PackageSearch,
    slots: &mut SlotTable,
    report: &mut FidelityReport,
) -> IrSkeletalMesh {
    let mut by_slot: HashMap<usize, Vec<u32>> = HashMap::new();
    let mut order = Vec::new();
    let mut mesh = IrSkeletalMesh::new("BSP");
    let (mut skipped_hidden, mut skipped_sky) = (0usize, 0usize);
    for poly in polys {
        if poly.poly_flags & (poly_flags::INVISIBLE | poly_flags::PORTAL) != 0 {
            skipped_hidden += 1;
            continue;
        }
        if poly.poly_flags & poly_flags::FAKE_BACKDROP != 0 {
            skipped_sky += 1;
            continue;
        }
        // Only the flags that change the material split slots.
        let material_flags = poly.poly_flags
            & (poly_flags::MASKED | poly_flags::TRANSLUCENT | poly_flags::TWO_SIDED | 0x40 | 0x20000);
        let slot = slots.slot(pkg, data, poly.texture, material_flags, search);
        let (w, h) = slots.textures[slot]
            .as_ref()
            .and_then(|t| t.base())
            .map(|m| (m.width as f32, m.height as f32))
            .unwrap_or((256.0, 256.0));

        let first = mesh.vertices.len() as u32;
        for p in &poly.vertices {
            let d = [p[0] - poly.base[0], p[1] - poly.base[1], p[2] - poly.base[2]];
            let u = (dot(d, poly.u_vec) + poly.pan_u) / w;
            let v = (dot(d, poly.v_vec) + poly.pan_v) / h;
            let mut vertex = IrVertex::new(*p, [u, v]);
            vertex.normal = poly.normal;
            mesh.vertices.push(vertex);
        }
        // Orient each triangle so it faces along the surface normal once the
        // exporter swaps Y/Z (a handedness flip): in Unreal axes that means
        // `(b - a) x (c - a)` points against the normal.
        // Newell's method: BSP polygons often start with collinear corners,
        // so the first triangle's cross product is not a reliable winding.
        let n = newell_normal(&poly.vertices);
        let flip = dot(n, poly.normal) > 0.0;
        let run = by_slot.entry(slot).or_insert_with(|| {
            order.push(slot);
            Vec::new()
        });
        for k in 1..poly.vertices.len() as u32 - 1 {
            // BSP cuts leave collinear corners; skip the zero-area fan slivers.
            let tri = [0, k as usize, k as usize + 1].map(|i| poly.vertices[i]);
            if newell_normal(&tri).iter().all(|c| c.abs() < 1e-4) {
                continue;
            }
            if flip {
                run.extend_from_slice(&[first, first + k + 1, first + k]);
            } else {
                run.extend_from_slice(&[first, first + k, first + k + 1]);
            }
        }
    }
    for slot in order {
        let run = by_slot.remove(&slot).unwrap_or_default();
        mesh.sections.push(IrMeshSection {
            material_index: slot as i32,
            first_index: mesh.indices.len() as u32,
            index_count: run.len() as u32,
        });
        mesh.indices.extend(run);
    }
    if skipped_hidden > 0 {
        report.preserve(format!("{skipped_hidden} invisible/portal BSP polygons left out"));
    }
    if skipped_sky > 0 {
        report.loss_lit(
            crate::ir::fidelity::FidelitySeverity::Info,
            "BSP",
            "fake-backdrop (sky window) polygons left out; add a sky in the target engine",
        );
    }
    mesh
}

/// Load the mesh an actor draws (UE1 `LodMesh`/`Mesh`) as a static frame-0
/// mesh with its sections moved onto shared slots.
fn load_placed_mesh(
    pkg: &Package,
    data: &[u8],
    mesh_ref: ObjectRef,
    search: &mut PackageSearch,
    slots: &mut SlotTable,
) -> Option<IrSkeletalMesh> {
    let (mesh, mesh_pkg_name) = match mesh_ref {
        ObjectRef::Export(i) => {
            let export = pkg.exports.get(i as usize)?;
            (ue1::read_vertex_mesh_export(pkg, export, data).ok()?, None)
        }
        ObjectRef::Import(i) => {
            let (package_name, name) = import_path(pkg, i)?;
            let (other, other_data) = search.get(&package_name)?;
            let export = ue1::find_vertex_mesh(other, Some(&name)).ok()?;
            (
                ue1::read_vertex_mesh_export(other, export, other_data).ok()?,
                Some(package_name),
            )
        }
        ObjectRef::Null => return None,
    };
    let mut mesh = mesh;
    mesh.morph_targets.clear();
    mesh.morph_sequences.clear();
    for v in &mut mesh.vertices {
        v.influences.clear();
    }
    let slot_map: Vec<usize> = match &mesh_pkg_name {
        None => mesh
            .materials
            .iter()
            .map(|m| slots.slot(pkg, data, ObjectRef::from_raw(m.texture_ref), m.poly_flags, search))
            .collect(),
        Some(name) => {
            // Texture refs index the mesh's own package. Resolve them there
            // first (holding that package borrowed), then fill the slots.
            let mut resolved = Vec::new();
            if let Some((other, other_data)) = search.get(name) {
                for m in &mesh.materials {
                    let texture = ObjectRef::from_raw(m.texture_ref);
                    let (mut package_name, tex_name) = texture_path(other, texture);
                    if package_name.is_empty() && !texture.is_null() {
                        package_name = name.clone();
                    }
                    let tex = match texture {
                        ObjectRef::Export(i) => {
                            crate::assets::read_texture(other_data, other, i as usize).ok()
                        }
                        _ => None,
                    };
                    resolved.push((package_name, tex_name, m.poly_flags, tex));
                }
            }
            resolved
                .into_iter()
                // Imports from the mesh package (rare) stay unresolved.
                .map(|(package_name, tex_name, flags, tex)| {
                    slots.slot_with(package_name, tex_name, flags, || tex)
                })
                .collect()
        }
    };
    for section in &mut mesh.sections {
        if let Some(&slot) = usize::try_from(section.material_index)
            .ok()
            .and_then(|i| slot_map.get(i))
        {
            section.material_index = slot as i32;
        }
    }
    Some(mesh)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Area-weighted polygon normal, sign following the corner order
/// (right-hand rule in the coordinates given).
fn newell_normal(points: &[[f32; 3]]) -> [f32; 3] {
    let mut n = [0.0f32; 3];
    for (i, a) in points.iter().enumerate() {
        let b = points[(i + 1) % points.len()];
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
    }
    n
}

/// Search directories for a map: the map's own folder plus any extras.
pub fn default_search_dirs(map_path: &Path, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = extra.to_vec();
    if let Some(parent) = map_path.parent() {
        dirs.push(parent.to_path_buf());
    }
    dirs
}
