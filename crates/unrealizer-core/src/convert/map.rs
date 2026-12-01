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
    let mut class_memo: HashMap<i32, level::ClassDefaults> = HashMap::new();
    let level = level::read_level_with_defaults(pkg, data, &mut |class| {
        class_memo
            .entry(class.to_raw())
            .or_insert_with(|| class_defaults(pkg, data, class, search))
            .clone()
    })?;
    let mut report = FidelityReport::new(source.to_string(), "gltf");
    let mut slots = SlotTable::default();

    let world = build_world(&level.bsp, pkg, data, search, &mut slots, &mut report);

    let mut placed_meshes = Vec::new();
    let mut mesh_index: HashMap<(Option<String>, i32), Option<usize>> = HashMap::new();
    let mut actors = Vec::with_capacity(level.actors.len());
    let mut missing = 0usize;
    for actor in &level.actors {
        let drawn = match actor.mesh {
            // Movers (and other non-CSG brush actors) draw their own brush
            // model, in coordinates relative to `PrePivot`.
            _ if actor.draw_type == Some(3) && actor.class != "Brush" && !actor.hidden => {
                load_brush_model(pkg, data, actor, search, &mut slots).map(|mesh| {
                    placed_meshes.push(mesh);
                    placed_meshes.len() - 1
                })
            }
            Some(mesh_ref) if !actor.hidden && actor.draw_type.is_none_or(|t| t == 2) => {
                let key = (actor.mesh_package.clone(), mesh_ref.to_raw());
                let drawn = *mesh_index.entry(key).or_insert_with(|| {
                    let ctx = actor.mesh_package.as_deref();
                    let mesh = load_placed_mesh(pkg, data, ctx, mesh_ref, search, &mut slots)?;
                    placed_meshes.push(mesh);
                    Some(placed_meshes.len() - 1)
                });
                missing += usize::from(drawn.is_none());
                drawn
            }
            _ => None,
        };
        actors.push((actor.clone(), drawn));
    }
    if missing > 0 {
        report.loss(
            crate::ir::fidelity::FidelitySeverity::Warning,
            "actors",
            format!("{missing} actor mesh(es) not found or not readable; those actors are empty nodes"),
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

/// A mover's brush model as a mesh in actor space (pivot at the origin).
fn load_brush_model(
    pkg: &Package,
    data: &[u8],
    actor: &IrActor,
    search: &mut PackageSearch,
    slots: &mut SlotTable,
) -> Option<IrSkeletalMesh> {
    let ObjectRef::Export(i) = actor.brush? else {
        return None;
    };
    let polys = level::read_model_polys(pkg, pkg.exports.get(i as usize)?, data).ok()?;
    let mut scratch = FidelityReport::new(String::new(), "gltf");
    let mut mesh = build_world(&polys, pkg, data, search, slots, &mut scratch);
    if mesh.sections.is_empty() {
        return None;
    }
    mesh.name = actor.name.clone();
    for v in &mut mesh.vertices {
        for k in 0..3 {
            v.position[k] -= actor.pre_pivot[k];
        }
    }
    Some(mesh)
}

/// The package `ctx` names, or the map itself for `None`.
fn package_in<'a>(
    ctx: Option<&str>,
    map: (&'a Package, &'a [u8]),
    search: &'a mut PackageSearch,
) -> Option<(&'a Package, &'a [u8])> {
    match ctx {
        None => Some(map),
        Some(name) => search.get(name).map(|(p, d)| (p, d.as_slice())),
    }
}

/// Follow `r` (a reference inside package `ctx`) to the export it names:
/// `(owning package, export index)`. Imports are looked up by name in the
/// package they come from, among exports that pass `want`.
fn locate(
    ctx: Option<&str>,
    r: ObjectRef,
    map: (&Package, &[u8]),
    search: &mut PackageSearch,
    want: impl Fn(&Package, &crate::package::ExportEntry) -> bool,
) -> Option<(Option<String>, usize)> {
    match r {
        ObjectRef::Null => None,
        ObjectRef::Export(i) => Some((ctx.map(str::to_string), i as usize)),
        ObjectRef::Import(i) => {
            let (pkg, _) = package_in(ctx, map, search)?;
            let (package_name, name) = import_path(pkg, i)?;
            let (other, _) = search.get(&package_name)?;
            let index = other
                .exports
                .iter()
                .position(|e| e.object_name.eq_ignore_ascii_case(&name) && want(other, e))?;
            Some((Some(package_name), index))
        }
    }
}

/// Default properties of `class` (a reference in the map) and its super
/// classes, root class first. Classes in packages the search cannot find
/// end the chain.
fn class_defaults(
    pkg: &Package,
    data: &[u8],
    class: ObjectRef,
    search: &mut PackageSearch,
) -> level::ClassDefaults {
    let mut chain = Vec::new();
    let (mut ctx, mut r) = (None::<String>, class);
    for _ in 0..32 {
        let Some((owner, index)) =
            locate(ctx.as_deref(), r, (pkg, data), search, |_, e| e.class.is_null())
        else {
            break;
        };
        let Some((owner_pkg, owner_data)) = package_in(owner.as_deref(), (pkg, data), search)
        else {
            break;
        };
        let export = &owner_pkg.exports[index];
        r = export.super_field;
        if let Some(props) = level::read_class_defaults(owner_pkg, export, owner_data) {
            chain.push((owner.clone(), props));
        }
        ctx = owner;
    }
    chain
        .into_iter()
        .rev()
        .flat_map(|(owner, props)| props.into_iter().map(move |p| (owner.clone(), p)))
        .collect()
}

/// Load the mesh an actor draws (UE1 `LodMesh`/`Mesh`, a reference inside
/// package `ctx`) as a static frame-0 mesh with its sections moved onto
/// shared slots.
fn load_placed_mesh(
    pkg: &Package,
    data: &[u8],
    ctx: Option<&str>,
    mesh_ref: ObjectRef,
    search: &mut PackageSearch,
    slots: &mut SlotTable,
) -> Option<IrSkeletalMesh> {
    let (mesh_pkg_name, index) = locate(ctx, mesh_ref, (pkg, data), search, |p, e| {
        ue1::VERTEX_MESH_CLASSES.contains(&export_class_name(p, e).as_str())
    })?;
    let (owner, owner_data) = package_in(mesh_pkg_name.as_deref(), (pkg, data), search)?;
    let mesh = ue1::read_vertex_mesh_export(owner, &owner.exports[index], owner_data).ok()?;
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

/// Search directories for a map: the extras, the map's own folder, then the
/// game folders beside it (`Textures`, `System`, `StaticMeshes`, ...).
pub fn default_search_dirs(map_path: &Path, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = extra.to_vec();
    let Some(maps_dir) = map_path.parent() else {
        return dirs;
    };
    dirs.push(maps_dir.to_path_buf());
    // The game folders next to `Maps/` (any letter case, as UT2004 uses
    // lowercase names on Linux installs).
    const GAME_DIRS: [&str; 6] = ["Textures", "System", "StaticMeshes", "Animations", "Meshes", "Sounds"];
    if let Some(Ok(entries)) = maps_dir.parent().map(std::fs::read_dir) {
        let mut found: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_dir()
                    && p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| GAME_DIRS.iter().any(|g| g.eq_ignore_ascii_case(n)))
            })
            .collect();
        found.sort();
        dirs.extend(found);
    }
    dirs
}
