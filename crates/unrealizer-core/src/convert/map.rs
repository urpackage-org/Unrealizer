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
use crate::error::{ParseError, Result};
use crate::ir::fidelity::FidelityReport;
use crate::ir::level::poly_flags;
use crate::ir::material::{translate_legacy_to_pbr, IrMaterial};
use crate::ir::{IrActor, IrBspPoly, IrLevel, IrMeshSection, IrSkeletalMesh, IrTexture, IrVertex};
use crate::package::{ObjectRef, Package};

/// File extensions the engine searches for a package name.
const PACKAGE_EXTENSIONS: [&str; 8] = ["utx", "u", "usx", "ukx", "unr", "ut2", "uax", "upk"];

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

    /// Load the package called `name` and hand it over (not cached).
    pub fn take(&mut self, name: &str) -> Option<(Package, Vec<u8>)> {
        self.get(name)?;
        self.cache.remove(&name.to_ascii_lowercase()).flatten()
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

pub(crate) fn find_package_file(dirs: &[PathBuf], name: &str) -> Option<PathBuf> {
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
    /// UE2 terrains (one mesh per `TerrainInfo`), in world space like `world`.
    pub terrains: Vec<IrSkeletalMesh>,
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

/// A standalone static mesh (UE2 `StaticMesh`: weapon pickups, 3rd-person
/// props) with its slot materials resolved the way a map's are.
pub struct StaticMeshClosure {
    pub mesh: IrSkeletalMesh,
    pub materials: Vec<Option<IrMaterial>>,
    pub textures: Vec<Option<IrTexture>>,
    /// `(texture name, resolved)` per slot, for the manifest.
    pub texture_status: Vec<(String, bool)>,
    /// Collision triangles (indices into `mesh.vertices`); empty when the
    /// source has none.
    pub collision: Vec<[u32; 3]>,
    /// Simple collision shapes (UE3 `RB_BodySetup` convex hulls and boxes).
    pub hulls: Vec<crate::assets::ue3::static_mesh::ConvexHull>,
}

/// Load the `StaticMesh` export `name` of `pkg`, following each section's
/// material (Shader, FinalBlend, ...) to a texture in `pkg` or in packages
/// found through `search`.
pub fn load_static_mesh(
    pkg: &Package,
    data: &[u8],
    name: &str,
    search: &mut PackageSearch,
) -> Result<StaticMeshClosure> {
    let index = pkg
        .exports
        .iter()
        .position(|e| {
            e.object_name.eq_ignore_ascii_case(name) && export_class_name(pkg, e) == "StaticMesh"
        })
        .ok_or_else(|| ParseError::MissingExport { name: name.into() })?;
    let mut slots = SlotTable::default();
    let mesh = load_placed_mesh(
        pkg,
        data,
        None,
        ObjectRef::Export(index as u32),
        search,
        &mut slots,
    )
    .ok_or_else(|| ParseError::InvalidData {
        offset: 0,
        message: format!("could not read StaticMesh {name}"),
    })?;
    Ok(StaticMeshClosure {
        mesh,
        materials: slots.materials,
        textures: slots.textures,
        texture_status: slots.status,
        collision: Vec::new(),
        hulls: Vec::new(),
    })
}

/// Resolve material references (raw object refs inside `pkg`, with poly
/// flags) to textures the way map slots are: imports are looked up through
/// `search`, and Shader/FinalBlend/Combiner chains are followed. Returns one
/// texture (or `None`) per input.
pub fn resolve_material_refs(
    pkg: &Package,
    data: &[u8],
    refs: &[(i32, u32)],
    search: &mut PackageSearch,
) -> Vec<Option<IrTexture>> {
    let mut slots = SlotTable::default();
    refs.iter()
        .map(|&(r, flags)| {
            let slot = slots.slot(None, ObjectRef::from_raw(r), flags, (pkg, data), search);
            slots.textures[slot].clone()
        })
        .collect()
}

/// Load the UE3 `StaticMesh` export `name` of `pkg` with its kDOP collision
/// triangles. Each section's material is followed to its diffuse texture,
/// in `pkg` or, for an import, in the package `search` finds by name.
pub fn load_ue3_static_mesh(
    pkg: &Package,
    data: &[u8],
    name: &str,
    search: &mut PackageSearch,
) -> Result<StaticMeshClosure> {
    use crate::assets::common::object_name;
    use crate::assets::ue3;

    let export = pkg
        .exports
        .iter()
        .find(|e| {
            e.object_name.eq_ignore_ascii_case(name) && export_class_name(pkg, e) == "StaticMesh"
        })
        .ok_or_else(|| ParseError::MissingExport { name: name.into() })?;
    let ue3::static_mesh::Ue3StaticMesh {
        mesh,
        collision,
        hulls,
    } = ue3::static_mesh::parse_static_mesh(pkg, export, data)?;
    let mut closure = StaticMeshClosure {
        mesh,
        materials: Vec::new(),
        textures: Vec::new(),
        texture_status: Vec::new(),
        collision,
        hulls,
    };
    for slot in &closure.mesh.materials {
        let material_name = object_name(pkg, ObjectRef::from_raw(slot.texture_ref));
        let (texture_name, resolved) =
            ue3_diffuse(ObjectRef::from_raw(slot.texture_ref), (pkg, data), search);
        closure.texture_status.push((
            texture_name.unwrap_or_else(|| material_name.clone()),
            resolved.is_some(),
        ));
        closure.materials.push(Some(translate_legacy_to_pbr(
            &material_name,
            resolved.clone(),
            None,
            None,
            0,
            false,
        )));
        closure.textures.push(resolved);
    }
    Ok(closure)
}

/// Follow UE3 material or texture reference `r` (in `map`) across packages
/// to a diffuse texture: `(texture name if one was named, decoded texture)`.
fn ue3_diffuse(
    r: ObjectRef,
    map: (&Package, &[u8]),
    search: &mut PackageSearch,
) -> (Option<String>, Option<IrTexture>) {
    let mut ctx: Option<String> = None;
    let mut r = r;
    let mut texture_name = None;
    for _ in 0..8 {
        let Some((owner, index)) = locate(ctx.as_deref(), r, map, search) else {
            break;
        };
        let Some((p, d)) = package_in(owner.as_deref(), map, search) else {
            break;
        };
        let export = &p.exports[index];
        if export_class_name(p, export).starts_with("Texture") {
            texture_name = Some(export.object_name.clone());
            return (texture_name, p.texture_by_name(&export.object_name, d).ok());
        }
        match crate::assets::ue3::material::diffuse_texture(p, d, index as i32 + 1) {
            Some(next) => {
                texture_name = Some(crate::assets::common::object_name(
                    p,
                    ObjectRef::from_raw(next),
                ));
                ctx = owner;
                r = ObjectRef::from_raw(next);
            }
            None => break,
        }
    }
    (texture_name, None)
}

/// Each simple collision shape of `closure` as an untextured mesh named
/// `<prefix>_NN`. Pass `UCX_<mesh>` for UE4/5 importers (FBX, glTF) and
/// `MCDCX_<mesh>` for UT2004's ASE importer; both read the prefix as a
/// convex collision hull.
pub fn collision_meshes(closure: &StaticMeshClosure, prefix: &str) -> Vec<IrSkeletalMesh> {
    closure
        .hulls
        .iter()
        .enumerate()
        .map(|(i, hull)| {
            let mut mesh = IrSkeletalMesh::new(format!("{prefix}_{i:02}"));
            for &p in &hull.vertices {
                mesh.add_vertex(IrVertex::new(p, [0.0, 0.0]));
            }
            mesh.indices = hull.triangles.iter().flatten().copied().collect();
            mesh.sections.push(IrMeshSection {
                material_index: -1,
                first_index: 0,
                index_count: mesh.indices.len() as u32,
            });
            mesh
        })
        .collect()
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
    let terrains = build_terrains(pkg, data, search, &mut slots, &mut report);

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
            // UE2 static mesh actors (`DrawType` 8, `DT_StaticMesh`).
            _ if actor.static_mesh.is_some()
                && !actor.hidden
                && actor.draw_type.is_none_or(|t| t == 8) =>
            {
                let mesh_ref = actor.static_mesh.unwrap_or(ObjectRef::Null);
                let key = (actor.static_mesh_package.clone(), mesh_ref.to_raw());
                *mesh_index.entry(key).or_insert_with(|| {
                    let ctx = actor.static_mesh_package.as_deref();
                    let mesh = load_placed_mesh(pkg, data, ctx, mesh_ref, search, &mut slots)?;
                    placed_meshes.push(mesh);
                    Some(placed_meshes.len() - 1)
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
            format!(
                "{missing} actor mesh(es) not found or not readable; those actors are empty nodes"
            ),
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
        terrains,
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
    /// The slot for material `r` (a reference inside package `ctx`, `None`
    /// for the map) drawn with `flags`.
    fn slot(
        &mut self,
        ctx: Option<&str>,
        r: ObjectRef,
        flags: u32,
        map: (&Package, &[u8]),
        search: &mut PackageSearch,
    ) -> usize {
        let located = locate(ctx, r, map, search);
        let (package_name, name) = match &located {
            Some((owner, i)) => (
                owner.clone().unwrap_or_default(),
                package_in(owner.as_deref(), map, search)
                    .and_then(|(p, _)| p.exports.get(*i))
                    .map(|e| e.object_name.clone())
                    .unwrap_or_default(),
            ),
            None => match r {
                ObjectRef::Import(i) => package_in(ctx, map, search)
                    .and_then(|(p, _)| import_path(p, i))
                    .unwrap_or_default(),
                _ => (String::new(), "Untextured".to_string()),
            },
        };
        let key = (package_name.to_ascii_lowercase(), name.clone(), flags);
        if let Some(&slot) = self.index.get(&key) {
            return slot;
        }
        let resolved = located.and_then(|(owner, i)| resolve_material(owner, i, map, search, 0));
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

/// Material properties followed, in order, to find the texture a UE2
/// material (`Shader`, `FinalBlend`, `Combiner`, ...) draws with.
const MATERIAL_TEXTURE_PROPS: [&str; 5] =
    ["Diffuse", "Material", "Material1", "Texture", "Material2"];

/// The texture behind export `index` of package `owner`: the export itself
/// when it is a texture, else the first texture reached through
/// [`MATERIAL_TEXTURE_PROPS`].
fn resolve_material(
    owner: Option<String>,
    index: usize,
    map: (&Package, &[u8]),
    search: &mut PackageSearch,
    depth: usize,
) -> Option<IrTexture> {
    let (pkg, data) = package_in(owner.as_deref(), map, search)?;
    let export = pkg.exports.get(index)?;
    if export_class_name(pkg, export).contains("Texture") {
        return crate::assets::read_texture(data, pkg, index).ok();
    }
    if depth >= 4 {
        return None;
    }
    let mut r = crate::assets::common::export_reader(pkg, export, data).ok()?;
    crate::assets::common::skip_state_frame(&mut r, export).ok()?;
    let props = crate::assets::common::read_property_list_ue12(&mut r, pkg).ok()?;
    for name in MATERIAL_TEXTURE_PROPS {
        let Some(next) = props
            .iter()
            .find(|p| p.name == name)
            .and_then(|p| p.as_object())
            .filter(|o| !o.is_null())
        else {
            continue;
        };
        if let Some((o, i)) = locate(owner.as_deref(), next, map, search) {
            if let Some(t) = resolve_material(o, i, map, search, depth + 1) {
                return Some(t);
            }
        }
    }
    None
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
            & (poly_flags::MASKED
                | poly_flags::TRANSLUCENT
                | poly_flags::TWO_SIDED
                | 0x40
                | 0x20000);
        let slot = slots.slot(None, poly.texture, material_flags, (pkg, data), search);
        let (w, h) = slots.textures[slot]
            .as_ref()
            .and_then(|t| t.base())
            .map(|m| (m.width as f32, m.height as f32))
            .unwrap_or((256.0, 256.0));

        let first = mesh.vertices.len() as u32;
        for p in &poly.vertices {
            let d = [
                p[0] - poly.base[0],
                p[1] - poly.base[1],
                p[2] - poly.base[2],
            ];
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
        report.preserve(format!(
            "{skipped_hidden} invisible/portal BSP polygons left out"
        ));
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

/// Build every visible UE2 `TerrainInfo` as a world-space mesh.
///
/// Heights come from the G16 `TerrainMap`: vertex `(x, y)` sits at
/// `Location + ((x - W/2) * Scale.X, (y - H/2) * Scale.Y, (h - 32768) * Scale.Z / 256)`.
/// glTF has no layer blending, so each quad takes the topmost layer whose
/// alpha map is over half at that quad; quads hidden in
/// `QuadVisibilityBitmap` are left out.
fn build_terrains(
    pkg: &Package,
    data: &[u8],
    search: &mut PackageSearch,
    slots: &mut SlotTable,
    report: &mut FidelityReport,
) -> Vec<IrSkeletalMesh> {
    let mut out = Vec::new();
    for export in pkg
        .exports
        .iter()
        .filter(|e| export_class_name(pkg, e) == "TerrainInfo")
    {
        match build_terrain(pkg, data, export, search, slots) {
            Some(mesh) => out.push(mesh),
            None => report.loss(
                crate::ir::fidelity::FidelitySeverity::Warning,
                export.object_name.clone(),
                "terrain could not be read (heightmap missing or not G16)",
            ),
        }
    }
    if !out.is_empty() {
        report.loss_lit(
            crate::ir::fidelity::FidelitySeverity::Info,
            "terrain",
            "terrain layers are not blended: each quad shows its topmost painted layer",
        );
    }
    out
}

fn build_terrain(
    pkg: &Package,
    data: &[u8],
    export: &crate::package::ExportEntry,
    search: &mut PackageSearch,
    slots: &mut SlotTable,
) -> Option<IrSkeletalMesh> {
    use crate::assets::common::{
        export_reader, read_property_list_ue12, skip_state_frame, PkgReader,
    };
    let map = (pkg, data);
    let mut r = export_reader(pkg, export, data).ok()?;
    skip_state_frame(&mut r, export).ok()?;
    let props = read_property_list_ue12(&mut r, pkg).ok()?;
    let prop = |name: &str| props.iter().find(|p| p.name == name);
    if prop("bHidden").is_some_and(|p| p.bool_value) {
        return None;
    }
    let scale = prop("TerrainScale")
        .and_then(|p| p.as_vec3())
        .unwrap_or([64.0; 3]);
    let location = prop("Location")
        .and_then(|p| p.as_vec3())
        .unwrap_or([0.0; 3]);

    let (owner, index) = locate(None, prop("TerrainMap")?.as_object()?, map, search)?;
    let (hpkg, hdata) = package_in(owner.as_deref(), map, search)?;
    let (w, h, heights) =
        crate::assets::texture::read_heightmap(hpkg, &hpkg.exports[index], hdata).ok()?;
    let (w, h) = (w as usize, h as usize);
    if w < 2 || h < 2 {
        return None;
    }

    // Visibility bits, one per heightmap sample (row-major), 1 = drawn.
    let visible: Option<Vec<u32>> = prop("QuadVisibilityBitmap").and_then(|p| {
        let mut r = PkgReader::new(&p.value, pkg);
        let n = usize::try_from(r.read_compact_index().ok()?).ok()?;
        (0..n).map(|_| r.read_u32().ok()).collect()
    });
    let quad_visible = |x: usize, y: usize| {
        let bit = y * w + x;
        visible
            .as_ref()
            .and_then(|v| v.get(bit / 32))
            .is_none_or(|word| word & (1 << (bit % 32)) != 0)
    };

    // Layers: (slot, uscale, vscale, alpha map as (width, height, rgba)).
    let mut layers: Vec<(usize, f32, f32, Option<(usize, usize, Vec<u8>)>)> = Vec::new();
    let mut layer_props: Vec<_> = props.iter().filter(|p| p.name == "Layers").collect();
    layer_props.sort_by_key(|p| p.array_index);
    for lp in layer_props {
        let mut r = PkgReader::new(&lp.value, pkg);
        let Ok(fields) = read_property_list_ue12(&mut r, pkg) else {
            continue;
        };
        let field = |name: &str| fields.iter().find(|f| f.name == name);
        let Some(texture) = field("Texture")
            .and_then(|f| f.as_object())
            .filter(|o| !o.is_null())
        else {
            continue;
        };
        let alpha = field("AlphaMap")
            .and_then(|f| f.as_object())
            .filter(|o| !o.is_null())
            .and_then(|a| locate(None, a, map, search))
            .and_then(|(o, i)| {
                let (p, d) = package_in(o.as_deref(), map, search)?;
                let t = crate::assets::read_texture(d, p, i).ok()?;
                let m = t.base()?;
                Some((m.width as usize, m.height as usize, m.pixels.clone()))
            });
        let slot = slots.slot(None, texture, 0, map, search);
        let uscale = field("UScale").and_then(|f| f.as_f32()).unwrap_or(1.0);
        let vscale = field("VScale").and_then(|f| f.as_f32()).unwrap_or(1.0);
        layers.push((slot, uscale, vscale, alpha));
    }
    if layers.is_empty() {
        return None;
    }

    let pos = |x: usize, y: usize| -> [f32; 3] {
        let s = heights[y * w + x] as f32;
        [
            location[0] + (x as f32 - (w / 2) as f32) * scale[0],
            location[1] + (y as f32 - (h / 2) as f32) * scale[1],
            location[2] + (s - 32768.0) * scale[2] / 256.0,
        ]
    };
    let normal = |x: usize, y: usize| -> [f32; 3] {
        let (x0, x1) = (x.saturating_sub(1), (x + 1).min(w - 1));
        let (y0, y1) = (y.saturating_sub(1), (y + 1).min(h - 1));
        let (a, b, c, d) = (pos(x0, y), pos(x1, y), pos(x, y0), pos(x, y1));
        let dx = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let dy = [d[0] - c[0], d[1] - c[1], d[2] - c[2]];
        let n = [
            dx[1] * dy[2] - dx[2] * dy[1],
            dx[2] * dy[0] - dx[0] * dy[2],
            dx[0] * dy[1] - dx[1] * dy[0],
        ];
        if n[2] < 0.0 {
            [-n[0], -n[1], -n[2]]
        } else {
            n
        }
    };
    let layer_at = |x: usize, y: usize| -> usize {
        let mut chosen = 0;
        for (k, (_, _, _, alpha)) in layers.iter().enumerate().skip(1) {
            let Some((aw, ah, px)) = alpha else { continue };
            let ax = ((x as f32 + 0.5) / w as f32 * *aw as f32) as usize;
            let ay = ((y as f32 + 0.5) / h as f32 * *ah as f32) as usize;
            if px
                .get((ay.min(ah - 1) * aw + ax.min(aw - 1)) * 4 + 3)
                .is_some_and(|&a| a > 127)
            {
                chosen = k;
            }
        }
        chosen
    };

    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());
    let mut vertex_of: HashMap<(usize, usize, usize), u32> = HashMap::new();
    let mut runs: Vec<Vec<u32>> = vec![Vec::new(); layers.len()];
    for y in 0..h - 1 {
        for x in 0..w - 1 {
            if !quad_visible(x, y) {
                continue;
            }
            let k = layer_at(x, y);
            let (slot, us, vs, _) = &layers[k];
            let (tw, th) = slots.textures[*slot]
                .as_ref()
                .and_then(|t| t.base())
                .map(|m| (m.width as f32, m.height as f32))
                .unwrap_or((256.0, 256.0));
            let mut corner = |cx: usize, cy: usize| -> u32 {
                *vertex_of.entry((cx, cy, k)).or_insert_with(|| {
                    let p = pos(cx, cy);
                    let mut v = IrVertex::new(p, [p[0] / (us * tw), p[1] / (vs * th)]);
                    let n = normal(cx, cy);
                    let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
                    v.normal = [n[0] / len, n[1] / len, n[2] / len];
                    mesh.vertices.push(v);
                    (mesh.vertices.len() - 1) as u32
                })
            };
            let (a, b, c, d) = (
                corner(x, y),
                corner(x + 1, y),
                corner(x, y + 1),
                corner(x + 1, y + 1),
            );
            // Front faces point up: in Unreal axes `(b - a) x (c - a)` must
            // point against the normal (see `build_world`).
            for tri in [[a, b, d], [a, d, c]] {
                let p = tri.map(|i| mesh.vertices[i as usize].position);
                let e1 = [p[1][0] - p[0][0], p[1][1] - p[0][1]];
                let e2 = [p[2][0] - p[0][0], p[2][1] - p[0][1]];
                let cross_z = e1[0] * e2[1] - e1[1] * e2[0];
                if cross_z < 0.0 {
                    runs[k].extend_from_slice(&tri);
                } else {
                    runs[k].extend_from_slice(&[tri[0], tri[2], tri[1]]);
                }
            }
        }
    }
    for (k, run) in runs.into_iter().enumerate() {
        if run.is_empty() {
            continue;
        }
        mesh.sections.push(IrMeshSection {
            material_index: layers[k].0 as i32,
            first_index: mesh.indices.len() as u32,
            index_count: run.len() as u32,
        });
        mesh.indices.extend(run);
    }
    Some(mesh)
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
/// `(owning package, export index)`. An import is looked up in the package
/// it comes from by name and class.
fn locate(
    ctx: Option<&str>,
    r: ObjectRef,
    map: (&Package, &[u8]),
    search: &mut PackageSearch,
) -> Option<(Option<String>, usize)> {
    match r {
        ObjectRef::Null => None,
        ObjectRef::Export(i) => Some((ctx.map(str::to_string), i as usize)),
        ObjectRef::Import(i) => {
            let (pkg, _) = package_in(ctx, map, search)?;
            let class_name = pkg.imports.get(i as usize)?.class_name.clone();
            let (package_name, name) = import_path(pkg, i)?;
            let (other, _) = search.get(&package_name)?;
            let index = other.exports.iter().position(|e| {
                e.object_name.eq_ignore_ascii_case(&name)
                    && if class_name.eq_ignore_ascii_case("Class") {
                        e.class.is_null()
                    } else {
                        export_class_name(other, e).eq_ignore_ascii_case(&class_name)
                    }
            })?;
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
        let Some((owner, index)) = locate(ctx.as_deref(), r, (pkg, data), search) else {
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

/// Load the mesh an actor draws (UE1 `LodMesh`/`Mesh` or UE2 `StaticMesh`,
/// a reference inside package `ctx`) as a static mesh (frame 0) with its
/// sections moved onto shared slots.
fn load_placed_mesh(
    pkg: &Package,
    data: &[u8],
    ctx: Option<&str>,
    mesh_ref: ObjectRef,
    search: &mut PackageSearch,
    slots: &mut SlotTable,
) -> Option<IrSkeletalMesh> {
    let (mesh_pkg_name, index) = locate(ctx, mesh_ref, (pkg, data), search)?;
    let (owner, owner_data) = package_in(mesh_pkg_name.as_deref(), (pkg, data), search)?;
    let export = &owner.exports[index];
    let class = export_class_name(owner, export);
    let mut mesh = if class == "StaticMesh" {
        crate::assets::ue2::read_static_mesh_export(owner, export, owner_data).ok()?
    } else if ue1::VERTEX_MESH_CLASSES.contains(&class.as_str()) {
        ue1::read_vertex_mesh_export(owner, export, owner_data).ok()?
    } else {
        return None;
    };
    mesh.morph_targets.clear();
    mesh.morph_sequences.clear();
    for v in &mut mesh.vertices {
        v.influences.clear();
    }
    let slot_map: Vec<usize> = mesh
        .materials
        .iter()
        .map(|m| {
            let r = ObjectRef::from_raw(m.texture_ref);
            slots.slot(
                mesh_pkg_name.as_deref(),
                r,
                m.poly_flags,
                (pkg, data),
                search,
            )
        })
        .collect();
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
    const GAME_DIRS: [&str; 6] = [
        "Textures",
        "System",
        "StaticMeshes",
        "Animations",
        "Meshes",
        "Sounds",
    ];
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
    // UE3 cooked content: every folder under the `Cooked*` ancestor
    // (`CookedPC/Environments`, `CookedPC/Characters`, ...).
    if let Some(cooked) = map_path.ancestors().find(|a| {
        a.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with("cooked"))
    }) {
        let mut stack = vec![cooked.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if !dirs.contains(&dir) {
                dirs.push(dir.clone());
            }
            if let Ok(entries) = std::fs::read_dir(&dir) {
                let mut sub: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect();
                sub.sort();
                stack.extend(sub.into_iter().rev());
            }
        }
    }
    dirs
}
