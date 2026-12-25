// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Loading meshes and map pieces from game packages, placing every item, and
//! assembling the whole map as one scene (for glTF and previews).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::assets::common::export_class_name;
use crate::assets::{ue1, ue2, ue3};
use crate::convert::character::load_ue2_closure;
use crate::convert::map::{default_search_dirs, load_map, PackageSearch};
use crate::files::write_atomic;
use crate::games::catalog::{identify_package, Title};
use crate::ir::closure::CharacterSource;
use crate::ir::level::IrActor;
use crate::ir::material::{translate_legacy_to_pbr, IrMaterial};
use crate::ir::math::{rotate_by_axes, rotator_axes};
use crate::ir::{IrSkeletalMesh, IrTexture};
use crate::package::{EngineGeneration, ObjectRef, Package};
use crate::{ParseError, Result};

use super::geometry::{
    add, append_polys, bounds, brush_polys, degrees_to_rotator, mesh_polys, scale, sub,
    transform_polys, Geometry, Linear, Slot,
};
use super::{pickup, CropBox, Csg, ItemKind, MapItem, MapProject, TargetGame};

/// A loaded mesh or map piece in its own coordinates.
#[derive(Debug, Clone)]
pub struct Piece {
    pub geometry: Geometry,
    pub is_map: bool,
    /// `StaticMesh'Pkg.Group.Name'` path when this is a UE2 static mesh,
    /// so a UT2004 map can place the original asset instead of a brush.
    pub static_mesh_path: Option<String>,
    /// The game whose packages hold this piece's textures (by engine).
    pub game: Option<TargetGame>,
    pub note: String,
}

/// Loads each distinct piece once.
#[derive(Default)]
pub struct PieceCache {
    pieces: HashMap<String, std::result::Result<Arc<Piece>, String>>,
}

fn crop_key(crop: &Option<CropBox>) -> String {
    crop.map(|c| format!("{:?}{:?}", c.min, c.max))
        .unwrap_or_default()
}

impl PieceCache {
    pub fn get(
        &mut self,
        package: &Path,
        object: Option<&str>,
        crop: &Option<CropBox>,
    ) -> std::result::Result<Arc<Piece>, String> {
        let key = format!(
            "{}|{}|{}",
            package.display(),
            object.unwrap_or(""),
            crop_key(crop)
        );
        self.pieces
            .entry(key)
            .or_insert_with(|| {
                load_piece(package, object, crop)
                    .map(Arc::new)
                    .map_err(|e| format!("{}: {e}", package.display()))
            })
            .clone()
    }
}

fn game_of(pkg: &Package, path: &Path) -> Option<TargetGame> {
    match pkg.header.generation {
        EngineGeneration::Ue1 => Some(TargetGame::Ut99),
        EngineGeneration::Ue2 if identify_package(&pkg.header, path).contains(&Title::Ut2004) => {
            Some(TargetGame::Ut2004)
        }
        _ => None,
    }
}

fn unsupported(msg: impl Into<String>) -> ParseError {
    ParseError::Unsupported(msg.into())
}

/// `Pkg.Group.Name` of export `index`.
fn export_path(pkg: &Package, index: usize, package_name: &str) -> String {
    let mut parts = vec![pkg.exports[index].object_name.clone()];
    let mut outer = pkg.exports[index].outer;
    let mut guard = 0;
    while let ObjectRef::Export(i) = outer {
        let Some(e) = pkg.exports.get(i as usize) else {
            break;
        };
        parts.push(e.object_name.clone());
        outer = e.outer;
        guard += 1;
        if guard > 16 {
            break;
        }
    }
    parts.push(package_name.to_string());
    parts.reverse();
    parts.join(".")
}

/// Load `package` (one named mesh, or the whole/cropped map) as polygons.
pub fn load_piece(package: &Path, object: Option<&str>, crop: &Option<CropBox>) -> Result<Piece> {
    let (pkg, data) = Package::open(package)?;
    let stem = package
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_map = pkg
        .exports
        .iter()
        .any(|e| export_class_name(&pkg, e).eq_ignore_ascii_case("Level"));
    let mut piece = if is_map && object.is_none() {
        map_piece(package, &pkg, &data)?
    } else {
        mesh_piece(package, &pkg, &data, object, &stem)?
    };
    piece.game = game_of(&pkg, package);
    if let Some(c) = crop {
        let before = piece.geometry.polys.len();
        piece
            .geometry
            .polys
            .retain_mut(|p| clip_to_box(&mut p.verts, c));
        let centre = scale(add(c.min, c.max), 0.5);
        for p in &mut piece.geometry.polys {
            for v in &mut p.verts {
                *v = sub(*v, centre);
            }
            p.origin = sub(p.origin, centre);
        }
        piece.static_mesh_path = None;
        piece.note = format!(
            "{} (crop kept {} of {} polygons)",
            piece.note,
            piece.geometry.polys.len(),
            before
        );
    }
    Ok(piece)
}

// Clip each convex face in source space. Its texture axes and origin still apply.
fn clip_to_box(verts: &mut Vec<[f32; 3]>, crop: &CropBox) -> bool {
    if verts.len() < 3 {
        return false;
    }
    for k in 0..3 {
        for (bound, sign) in [(crop.min[k], 1.0), (crop.max[k], -1.0)] {
            let distance = |p: [f32; 3]| (p[k] - bound) * sign;
            if verts.iter().all(|&v| distance(v) >= 0.0) {
                continue;
            }
            let mut a = verts[verts.len() - 1];
            for b in std::mem::take(verts) {
                let (da, db) = (distance(a), distance(b));
                if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
                    let mut hit = add(a, scale(sub(b, a), da / (da - db)));
                    hit[k] = bound;
                    verts.push(hit);
                }
                if db >= 0.0 {
                    verts.push(b);
                }
                a = b;
            }
            if verts.len() < 3 {
                return false;
            }
        }
    }
    true
}

fn map_piece(path: &Path, pkg: &Package, data: &[u8]) -> Result<Piece> {
    let mut search = PackageSearch::new(default_search_dirs(path, &[]));
    let map = load_map(&path.display().to_string(), pkg, data, &mut search)?;
    let slots: Vec<Slot> = map
        .texture_status
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            let bare = name.rsplit('.').next().unwrap_or(name).to_string();
            Slot {
                name: (!bare.is_empty() && bare != "Untextured").then_some(bare),
                label: name.clone(),
                texture: map.textures.get(i).cloned().flatten(),
            }
        })
        .collect();
    let size = |s: usize| slots.get(s).map(Slot::size).unwrap_or((256.0, 256.0));
    let mut polys = mesh_polys(&map.world, 0, size);
    for t in &map.terrains {
        polys.extend(mesh_polys(t, 0, size));
    }
    let mut placed = 0;
    for (actor, mesh) in &map.actors {
        let Some(mesh) = mesh.and_then(|i| map.placed_meshes.get(i)) else {
            continue;
        };
        if is_gameplay_actor(&actor.class) {
            continue;
        }
        let axes = rotator_axes(actor.rotation[0], actor.rotation[1], actor.rotation[2]);
        let d = actor.draw_scale3d.map(|k| k * actor.draw_scale);
        let mut moved = mesh.clone();
        for v in &mut moved.vertices {
            let p = v.position;
            v.position = add(
                rotate_by_axes(&axes, [p[0] * d[0], p[1] * d[1], p[2] * d[2]]),
                actor.location,
            );
        }
        if d.iter().filter(|k| **k < 0.0).count() % 2 == 1 {
            for tri in moved.indices.as_chunks_mut::<3>().0 {
                tri.swap(1, 2);
            }
        }
        let local = mesh_polys(&moved, 0, size);
        polys.extend(local);
        placed += 1;
    }
    Ok(Piece {
        geometry: Geometry { polys, slots },
        is_map: true,
        static_mesh_path: None,
        game: None,
        note: format!(
            "map {} with {} placed meshes",
            path.file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default(),
            placed
        ),
    })
}

/// Pickups, weapons and their bases draw meshes in a map but are gameplay,
/// not architecture: a map piece leaves them out (place pickups instead).
fn is_gameplay_actor(class: &str) -> bool {
    const PARTS: [&str; 12] = [
        "pickup", "ammo", "health", "armor", "shield", "weapon", "vial", "medbox", "udamage",
        "belt", "thighpad", "flag",
    ];
    let c = class.to_ascii_lowercase();
    PARTS.iter().any(|p| c.contains(p))
        || super::PICKUPS.iter().any(|d| {
            [d.ut99, d.ut2004].into_iter().flatten().any(|full| {
                full.rsplit('.')
                    .next()
                    .is_some_and(|n| n.eq_ignore_ascii_case(class))
            })
        })
}

fn mesh_piece(
    path: &Path,
    pkg: &Package,
    data: &[u8],
    object: Option<&str>,
    stem: &str,
) -> Result<Piece> {
    let named = |class: &str| {
        pkg.exports.iter().position(|e| {
            export_class_name(pkg, e).eq_ignore_ascii_case(class)
                && object.is_none_or(|o| e.object_name.eq_ignore_ascii_case(o))
        })
    };
    let generation = pkg.header.generation;
    let (mesh, textures, static_mesh_path, kind): (IrSkeletalMesh, Vec<Option<IrTexture>>, _, _) =
        match generation {
            EngineGeneration::Ue2 => {
                let wants_static = named("StaticMesh")
                    .filter(|_| object.is_some() || named("SkeletalMesh").is_none());
                if let Some(i) = wants_static {
                    let mesh = ue2::read_static_mesh_export(pkg, &pkg.exports[i], data)?;
                    (
                        mesh,
                        Vec::new(),
                        Some(export_path(pkg, i, stem)),
                        "static mesh",
                    )
                } else {
                    let closure = load_ue2_closure(
                        CharacterSource::Ue2Package {
                            path: path.display().to_string(),
                            package_name: stem.to_string(),
                            object_name: object.map(String::from),
                        },
                        pkg,
                        data,
                        object,
                        &[(pkg, data)],
                    )?;
                    (
                        closure.character.mesh,
                        closure.textures,
                        None,
                        "skeletal mesh",
                    )
                }
            }
            EngineGeneration::Ue1 => {
                if let Some(i) = named("SkeletalMesh") {
                    let mesh = ue1::read_static_skeletal_mesh_export(pkg, &pkg.exports[i], data)?;
                    (mesh, Vec::new(), None, "skeletal mesh")
                } else {
                    let export = ue1::find_vertex_mesh(pkg, object)?;
                    (
                        ue1::read_vertex_mesh_export(pkg, export, data)?,
                        Vec::new(),
                        None,
                        "mesh",
                    )
                }
            }
            // Only the mesh: a map piece does not play the package's animations.
            EngineGeneration::Ue3 => {
                let i = named("SkeletalMesh").ok_or_else(|| ParseError::MissingExport {
                    name: object.unwrap_or("SkeletalMesh").into(),
                })?;
                (
                    ue3::read_skeletal_mesh_export(pkg, &pkg.exports[i], data)?,
                    Vec::new(),
                    None,
                    "mesh",
                )
            }
            other => return Err(unsupported(format!("{other} meshes cannot be read yet"))),
        };
    let mut mesh = mesh;
    crate::convert::map::bake_legacy_mesh_placement(&mut mesh);
    let slot_count = mesh
        .sections
        .iter()
        .map(|s| s.material_index.max(0) as usize + 1)
        .max()
        .unwrap_or(1)
        .max(textures.len());
    let slots: Vec<Slot> = (0..slot_count)
        .map(|i| {
            let texture = textures.get(i).cloned().flatten();
            Slot {
                name: texture.as_ref().map(|t| t.name.clone()),
                label: texture
                    .as_ref()
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| format!("{}_{i}", mesh.name)),
                texture,
            }
        })
        .collect();
    let polys = mesh_polys(&mesh, 0, |s| {
        slots.get(s).map(Slot::size).unwrap_or((256.0, 256.0))
    });
    Ok(Piece {
        geometry: Geometry { polys, slots },
        is_map: false,
        static_mesh_path,
        game: None,
        note: format!("{kind} {}", mesh.name),
    })
}

/// An item's polygons, placed (rotated/scaled) around its location but not
/// yet moved there.
#[derive(Debug, Clone, Default)]
pub struct ItemGeometry {
    pub geometry: Geometry,
    pub csg: Option<Csg>,
    pub piece: Option<Arc<Piece>>,
}

/// Geometry for a brush or mesh item; empty for actors.
pub fn item_geometry(
    item: &MapItem,
    cache: &mut PieceCache,
) -> std::result::Result<ItemGeometry, String> {
    let lin = Linear::of(item);
    match &item.kind {
        ItemKind::Brush {
            shape,
            csg,
            texture,
        } => {
            let mut polys = brush_polys(shape);
            transform_polys(&mut polys, &lin, true);
            let name = texture.clone().filter(|t| !t.trim().is_empty());
            Ok(ItemGeometry {
                geometry: Geometry {
                    polys,
                    slots: vec![Slot {
                        label: name.clone().unwrap_or_else(|| "Default".into()),
                        name,
                        texture: None,
                    }],
                },
                csg: Some(*csg),
                piece: None,
            })
        }
        ItemKind::Mesh {
            package,
            object,
            crop,
        } => {
            let piece = cache.get(package, object.as_deref(), crop)?;
            let mut geometry = piece.geometry.clone();
            transform_polys(&mut geometry.polys, &lin, false);
            Ok(ItemGeometry {
                geometry,
                csg: Some(Csg::Add),
                piece: Some(piece),
            })
        }
        _ => Ok(ItemGeometry::default()),
    }
}

/// The class a gameplay item becomes in `game`, or `None` when the game has
/// no equivalent. Weapons in UT2004 return `xWeaponBase` (see `weapon_type`).
pub fn actor_class(item: &MapItem, game: TargetGame) -> Option<String> {
    match &item.kind {
        ItemKind::PlayerStart { .. } => Some("PlayerStart".into()),
        ItemKind::Light { .. } => Some("Light".into()),
        ItemKind::Pickup { pickup: id } => {
            let def = pickup(id)?;
            match game {
                TargetGame::Ut99 => def.ut99.map(String::from),
                TargetGame::Ut2004 if def.weapon => def.ut2004.map(|_| "xWeaponBase".into()),
                TargetGame::Ut2004 => def.ut2004.map(String::from),
            }
        }
        _ => None,
    }
}

/// The whole map as one mesh plus actors, for glTF and previews.
pub struct BuiltScene {
    /// Brushes and pieces, carved brushes drawn inside-out (as seen from
    /// the room). No CSG is evaluated: overlaps show both surfaces.
    pub world: IrSkeletalMesh,
    pub materials: Vec<Option<IrMaterial>>,
    pub textures: Vec<Option<IrTexture>>,
    /// Gameplay actors with the target game's class names.
    pub actors: Vec<IrActor>,
    pub warnings: Vec<String>,
}

pub fn build_scene(project: &MapProject, cache: &mut PieceCache) -> BuiltScene {
    let mut world = IrSkeletalMesh::new(project.name.clone());
    world.meters_per_uu = crate::ir::METERS_PER_UU_UE1_UE2;
    let mut slots: Vec<Slot> = Vec::new();
    let mut actors = Vec::new();
    let mut warnings = Vec::new();
    for (index, item) in project.items.iter().enumerate() {
        match item_geometry(item, cache) {
            Ok(g) if !g.geometry.polys.is_empty() => {
                let base = slots.len();
                let mut polys = g.geometry.polys;
                for p in &mut polys {
                    p.slot += base;
                }
                slots.extend(g.geometry.slots);
                let inside_out = g.csg == Some(Csg::Subtract);
                append_polys(&mut world, &polys, &slots, item.location, inside_out);
            }
            Ok(_) => {}
            Err(e) => warnings.push(format!("{}: {e}", item.display_name())),
        }
        if let Some(class) = actor_class(item, project.game) {
            let r = item.rotation.map(degrees_to_rotator);
            let mut actor = IrActor::new(format!("{}{index}", class), class);
            actor.location = item.location;
            actor.rotation = r;
            actors.push(actor);
        }
    }
    let materials = slots
        .iter()
        .map(|s| {
            Some(translate_legacy_to_pbr(
                &s.label,
                s.texture.clone(),
                None,
                None,
                0,
                false,
            ))
        })
        .collect();
    let textures = slots.into_iter().map(|s| s.texture).collect();
    BuiltScene {
        world,
        materials,
        textures,
        actors,
        warnings,
    }
}

/// Write `<dir>/<name>.gltf`, `.bin` and `textures/*.png`. Returns the glTF
/// path and any warnings.
pub fn export_gltf(
    project: &MapProject,
    cache: &mut PieceCache,
    dir: &Path,
) -> Result<(PathBuf, Vec<String>)> {
    let scene = build_scene(project, cache);
    std::fs::create_dir_all(dir.join("textures"))?;
    let stem = crate::export::gltf::sanitize_file_stem(&project.name, "Map");
    let bin = format!("{stem}.bin");
    let meters_per_uu = scene.world.meters_per_uu;
    let world = (!scene.world.indices.is_empty()).then_some(scene.world);
    let doc = crate::export::gltf::export_resolved_level_with_scale(
        &project.name,
        world.as_slice(),
        &[],
        &scene
            .actors
            .iter()
            .map(|a| (a.clone(), None))
            .collect::<Vec<_>>(),
        &[],
        &scene.materials,
        &scene.textures,
        &[],
        &bin,
        "textures",
        meters_per_uu,
        crate::ir::ExportScaleMode::Physical,
    )?;
    let path = dir.join(format!("{stem}.gltf"));
    write_atomic(&path, doc.json.as_bytes())?;
    write_atomic(&dir.join(&bin), &doc.bin)?;
    for (file, texture) in
        crate::export::gltf::slot_texture_files(scene.materials.len(), &scene.textures, &[])
    {
        let png = crate::export::encode_texture_png(texture)?;
        write_atomic(&dir.join("textures").join(file), &png)?;
    }
    Ok((path, scene.warnings))
}

/// Overall bounds of placed polygons (world space), for framing.
pub fn scene_bounds(scene: &BuiltScene) -> Option<([f32; 3], [f32; 3])> {
    (!scene.world.vertices.is_empty())
        .then(|| bounds(scene.world.vertices.iter().map(|v| v.position)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("map-{name}-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    fn export(project: &MapProject, cache: &mut PieceCache, dir: &Path) -> serde_json::Value {
        let (path, warnings) = export_gltf(project, cache, dir).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(path.parent(), Some(dir));
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    fn cached_piece(name: &str, is_map: bool) -> (MapProject, PieceCache) {
        let mut project = MapProject::new("Test", TargetGame::Ut2004);
        let mut cache = PieceCache::default();
        let mut slots = vec![];
        let mut polys = vec![];
        for i in 0..2 {
            let mut texture = IrTexture::new(name);
            texture
                .push_mip(crate::ir::IrTextureMip::new(1, 1, vec![i, 0, 0, 255]).unwrap())
                .unwrap();
            slots.push(Slot {
                label: name.into(),
                texture: Some(texture),
                ..Default::default()
            });
            polys.push(
                super::super::Poly::new(
                    vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                    i as usize,
                )
                .unwrap(),
            );
        }
        let piece = Piece {
            geometry: Geometry { polys, slots },
            is_map,
            static_mesh_path: None,
            game: None,
            note: String::new(),
        };
        cache
            .pieces
            .insert("Decor.usx||".into(), Ok(Arc::new(piece)));
        project.items.push(MapItem::new(
            ItemKind::Mesh {
                package: "Decor.usx".into(),
                object: None,
                crop: None,
            },
            [0.0; 3],
        ));
        (project, cache)
    }

    #[test]
    fn namesake_images_match_their_gltf_slots() {
        let dir = temp("slots");
        let (project, mut cache) = cached_piece("Wall", false);
        let doc = export(&project, &mut cache, &dir);
        assert_eq!(doc["images"].as_array().unwrap().len(), 2);
        for i in 0..2 {
            let path = dir.join(doc["images"][i]["uri"].as_str().unwrap());
            assert_eq!(image::open(path).unwrap().to_rgba8().as_raw()[0], i as u8);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn texture_names_cannot_escape_textures() {
        let dir = temp("textures");
        let sentinel = dir.join("Wall.png");
        std::fs::write(&sentinel, b"keep").unwrap();
        let (project, mut cache) = cached_piece("../Wall", false);
        let doc = export(&project, &mut cache, &dir);
        assert_eq!(std::fs::read(sentinel).unwrap(), b"keep");
        let path = dir.join(doc["images"][0]["uri"].as_str().unwrap());
        assert!(path.is_file() && path.parent().unwrap() == dir.join("textures"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_name_stays_inside_export_folder() {
        let dir = temp("project");
        let out = dir.join("gltf");
        let project = MapProject::starter("../Map", TargetGame::Ut99);
        let doc = export(&project, &mut PieceCache::default(), &out);
        let bin = out.join(doc["buffers"][0]["uri"].as_str().unwrap());
        assert!(bin.is_file() && bin.parent() == Some(out.as_path()));
        assert!(!dir.join("Map.gltf").exists() && !dir.join("Map.bin").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn empty_maps_keep_actors_without_empty_buffers() {
        let dir = temp("empty");
        let mut project = MapProject::new("Empty", TargetGame::Ut99);
        for n in 0..=1 {
            let doc = export(&project, &mut PieceCache::default(), &dir);
            for key in ["meshes", "accessors", "bufferViews", "buffers"] {
                assert!(doc.get(key).is_none(), "{key}");
            }
            if n == 1 {
                assert_eq!(doc["nodes"][1]["extras"]["class"], "PlayerStart");
                assert!(
                    (doc["nodes"][1]["translation"][0].as_f64().unwrap() - 9.525).abs() < 0.001
                );
            }
            project.items.push(MapItem::new(
                ItemKind::PlayerStart { team: None },
                [500.0, 0.0, 0.0],
            ));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rooms_and_actors_use_legacy_units() {
        let dir = temp("scale");
        for game in [TargetGame::Ut99, TargetGame::Ut2004] {
            let project = MapProject::starter("Test", game);
            let doc = export(&project, &mut PieceCache::default(), &dir);
            let index = doc["meshes"][0]["primitives"][0]["attributes"]["POSITION"]
                .as_u64()
                .unwrap() as usize;
            let xmax = doc["accessors"][index]["max"][0].as_f64().unwrap();
            let start = doc["nodes"][2]["translation"][0].as_f64().unwrap();
            assert!((xmax - 1024.0 * 0.01905).abs() < 0.001);
            assert!((start + 768.0 * 0.01905).abs() < 0.001);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn crop_clips_crossing_faces_on_both_sides() {
        let crop = CropBox {
            min: [-1.0; 3],
            max: [1.0; 3],
        };
        for x in [90.0, 120.0] {
            let mut verts = vec![[-90.0, 0.0, 0.0], [x, -3.0, 0.0], [0.0, 3.0, 0.0]];
            assert!(clip_to_box(&mut verts, &crop));
            assert!(verts.len() >= 3 && verts.iter().flatten().all(|v| v.abs() <= 1.0));
        }
    }

    #[test]
    fn only_loaded_map_pieces_carve_space() {
        for is_map in [false, true] {
            let (project, mut cache) = cached_piece("Wall", is_map);
            let out = super::super::t3d::write(&project, &mut cache);
            assert_eq!(out.text.contains("CSG_Subtract"), is_map);
            assert_eq!(
                out.warnings.iter().any(|s| s.contains("No carved")),
                !is_map
            );
        }
    }

    #[test]
    fn foreign_static_mesh_is_written_as_geometry() {
        let (project, mut cache) = cached_piece("Wall", false);
        let mut pkg = Package::parse(&crate::package::fixtures::minimal_compact_package(
            128,
            false,
            "StaticMesh",
            "Box",
        ))
        .unwrap();
        pkg.header.version = 110;
        pkg.header.licensee_version = 2481;
        let piece = Arc::make_mut(
            cache
                .pieces
                .get_mut("Decor.usx||")
                .unwrap()
                .as_mut()
                .unwrap(),
        );
        piece.game = game_of(&pkg, Path::new("Decor.usx"));
        piece.static_mesh_path = Some("Decor.Box".into());
        let out = super::super::t3d::write(&project, &mut cache);
        assert!(!out.text.contains("StaticMeshActor"));
        assert_eq!(out.brushes, 1);
    }

    #[test]
    fn skeletal_piece_bakes_game_scale_and_yaw() {
        let bytes =
            crate::package::fixtures::minimal_compact_package(69, false, "SkeletalMesh", "Body");
        let mut pkg = Package::parse(&bytes).unwrap();
        let data = crate::package::fixtures::ue1_skeletal_mesh_body();
        pkg.exports[0].serial_offset = 0;
        pkg.exports[0].serial_size = data.len() as i64;
        let piece = mesh_piece(Path::new("Test.u"), &pkg, &data, Some("Body"), "Test").unwrap();
        let verts = &piece.geometry.polys[0].verts;
        assert!(verts
            .iter()
            .any(|v| (v[0] - 4.).abs() < 1e-4 && v[1].abs() < 1e-4));
        assert!(verts.iter().any(|v| (v[2] - 40.).abs() < 1e-4));
    }

    #[test]
    fn named_mesh_reads_the_requested_export() {
        use crate::package::fixtures::{minimal_compact_package, minimal_ue3_package};
        for data in [
            minimal_compact_package(69, false, "SkeletalMesh", "First"),
            minimal_ue3_package(512, "SkeletalMesh", "First"),
        ] {
            let mut pkg = Package::parse(&data).unwrap();
            // Distinct out-of-range offsets identify the export the reader opened.
            let mut second = pkg.exports[0].clone();
            second.object_name = "Second".into();
            second.serial_offset = 12345;
            pkg.exports.push(second);
            let read = |name| mesh_piece(Path::new("P"), &pkg, &data, Some(name), "P");
            assert!(matches!(
                read("Second"),
                Err(ParseError::UnexpectedEof { offset: 12345, .. })
            ));
            assert!(read("Missing").is_err());
        }
    }

    #[test]
    fn pickups_are_not_architecture() {
        for class in [
            "MedBox",
            "xWeaponBase",
            "ShockRifle",
            "UT_Eightball",
            "SuperShieldPack",
        ] {
            assert!(is_gameplay_actor(class), "{class}");
        }
        for class in ["StaticMeshActor", "Mover", "Tree5", "Brush"] {
            assert!(!is_gameplay_actor(class), "{class}");
        }
    }

    #[test]
    fn static_mesh_piece_keeps_its_asset_path() {
        let Some(path) =
            crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "ue2/GeneralStatic.usx")
        else {
            eprintln!("skipping: test-assets/ue2/GeneralStatic.usx not present");
            return;
        };
        let piece = load_piece(&path, Some("SkyBoxCylinder"), &None).unwrap();
        assert_eq!(
            piece.static_mesh_path.as_deref(),
            Some("GeneralStatic.SkyBoxes.SkyBoxCylinder")
        );
        assert!(!piece.geometry.polys.is_empty());
        assert_eq!(piece.game, Some(TargetGame::Ut2004));
    }

    #[test]
    fn ue1_map_piece_crops_and_recentres() {
        let Some(path) =
            crate::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "ue1/UT-Logo-Map.unr")
        else {
            eprintln!("skipping: test-assets/ue1/UT-Logo-Map.unr not present");
            return;
        };
        let whole = load_piece(&path, None, &None).unwrap();
        assert!(!whole.geometry.polys.is_empty());
        let (lo, hi) = bounds(
            whole
                .geometry
                .polys
                .iter()
                .flat_map(|p| p.verts.iter().copied()),
        );
        let crop = Some(CropBox { min: lo, max: hi });
        let cropped = load_piece(&path, None, &crop).unwrap();
        assert_eq!(cropped.geometry.polys.len(), whole.geometry.polys.len());
        let (clo, chi) = bounds(
            cropped
                .geometry
                .polys
                .iter()
                .flat_map(|p| p.verts.iter().copied()),
        );
        for k in 0..3 {
            assert!((clo[k] + chi[k]).abs() < 1.0, "not centred on axis {k}");
        }
    }
}
