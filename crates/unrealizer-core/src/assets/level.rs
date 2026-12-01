//! UE1/UE2 level (map) reading: the `Level` export's actor list, its world
//! `Model` (BSP) and each actor's transform properties.
//!
//! Layout: SurrealEngine `ULevelBase::Load`, `ULevel::Load`, `UModel::Load`
//! (UE1, package version > 61). The BSP is drawn the way the engine draws
//! it: one convex polygon per BSP node, `Points[Verts[iVertPool + i].pVertex]`,
//! mapped by its surface (`FBspSurf`).

use crate::assets::common::{
    ensure_count, export_class_name, export_reader, read_fbox, read_fsphere,
    read_property_list_ue12, skip_state_frame, PkgReader, Ue12Property,
};
use crate::error::{ParseError, Result};
use crate::ir::{IrActor, IrBspPoly, IrLevel};
use crate::package::{EngineGeneration, ExportEntry, ObjectRef, Package};

/// Default properties of an actor class, root class first, each tagged with
/// the package whose tables its object references index (`None` for the
/// level's own package).
pub type ClassDefaults = Vec<(Option<String>, Ue12Property)>;

/// Read the package's `Level` export (UE1 or UE2), ignoring class
/// defaults: actors carry only the properties set on the instance.
pub fn read_level(pkg: &Package, data: &[u8]) -> Result<IrLevel> {
    read_level_with_defaults(pkg, data, &mut |_| Vec::new())
}

/// Like [`read_level`], with each actor's class defaults (from
/// `defaults(class ref)`) applied before its instance properties.
pub fn read_level_with_defaults(
    pkg: &Package,
    data: &[u8],
    defaults: &mut dyn FnMut(ObjectRef) -> ClassDefaults,
) -> Result<IrLevel> {
    if !matches!(
        pkg.header.generation,
        EngineGeneration::Ue1 | EngineGeneration::Ue2
    ) {
        return Err(ParseError::NotImplemented {
            offset: 0,
            message: format!(
                "map conversion is implemented for UE1/UE2 levels; this package is {}",
                pkg.header.generation
            ),
        });
    }
    if pkg.header.version <= 61 {
        return Err(ParseError::NotImplemented {
            offset: 0,
            message: format!(
                "pre-release UE1 levels (version {} <= 61) keep BSP arrays in separate objects; not supported yet",
                pkg.header.version
            ),
        });
    }
    let level_export = pkg
        .exports
        .iter()
        .find(|e| export_class_name(pkg, e).eq_ignore_ascii_case("Level"))
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: "no Level export in package".into(),
        })?;

    let mut r = export_reader(pkg, level_export, data)?;
    skip_state_frame(&mut r, level_export)?;
    let _props = read_property_list_ue12(&mut r, pkg)?;

    // ULevelBase: TTransArray<AActor*> (i32 count, i32 max), URL, then ULevel.
    let count = ensure_count(r.read_i32()?, "actors")?;
    let _max = r.read_i32()?;
    let mut actor_refs = Vec::with_capacity(count);
    for _ in 0..count {
        actor_refs.push(ObjectRef::from_raw(r.read_compact_index()?));
    }
    for _ in 0..4 {
        r.read_fstring()?; // Protocol, Host, Map, Portal
    }
    let options = ensure_count(r.read_compact_index()?, "url options")?;
    for _ in 0..options {
        r.read_fstring()?;
    }
    let _port = r.read_i32()?;
    let _valid = r.read_i32()?;
    let model = ObjectRef::from_raw(r.read_compact_index()?);

    let mut level = IrLevel {
        name: level_export.object_name.clone(),
        ..Default::default()
    };
    if let ObjectRef::Export(i) = model {
        let export = &pkg.exports[i as usize];
        level.bsp = read_model_polys(pkg, export, data)?;
    }
    for actor in actor_refs {
        if let ObjectRef::Export(i) = actor {
            let export = &pkg.exports[i as usize];
            // An actor that fails to parse is skipped rather than failing the
            // whole map; callers see it missing from `actors`.
            if let Ok(a) = read_actor(pkg, export, data, defaults(export.class)) {
                level.actors.push(a);
            }
        }
    }
    Ok(level)
}

/// Read one actor's class, name and transform/visual properties: its class
/// `defaults` (root class first) and then the instance's own properties.
pub fn read_actor(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
    defaults: ClassDefaults,
) -> Result<IrActor> {
    let mut r = export_reader(pkg, export, data)?;
    skip_state_frame(&mut r, export)?;
    let props = read_property_list_ue12(&mut r, pkg)?;
    let mut a = IrActor::new(export.object_name.clone(), export_class_name(pkg, export));

    for (package, p) in &defaults {
        apply_actor_prop(&mut a, package.as_deref(), p);
    }
    for p in &props {
        apply_actor_prop(&mut a, None, p);
    }
    Ok(a)
}

/// Apply one property; object references other than `Mesh`/`StaticMesh` are kept only
/// when they index the level's own package (`package` is `None`).
fn apply_actor_prop(a: &mut IrActor, package: Option<&str>, p: &Ue12Property) {
    let local = package.is_none();
    match p.name.as_str() {
        "Location" => a.location = p.as_vec3().unwrap_or(a.location),
        "Rotation" => a.rotation = p.as_rotator().unwrap_or(a.rotation),
        "DrawScale" => a.draw_scale = p.as_f32().unwrap_or(a.draw_scale),
        "DrawScale3D" => a.draw_scale3d = p.as_vec3().unwrap_or(a.draw_scale3d),
        "Mesh" => {
            a.mesh = p.as_object().filter(|o| !o.is_null());
            a.mesh_package = package.map(str::to_string);
        }
        "Brush" if local => a.brush = p.as_object().filter(|o| !o.is_null()),
        "PrePivot" => a.pre_pivot = p.as_vec3().unwrap_or(a.pre_pivot),
        "StaticMesh" => {
            a.static_mesh = p.as_object().filter(|o| !o.is_null());
            a.static_mesh_package = package.map(str::to_string);
        }
        "Skin" if local => a.skin = p.as_object().filter(|o| !o.is_null()),
        "Skins" if local => {
            a.skins = object_array(p);
            if a.skin.is_none() {
                a.skin = a.skins.iter().find(|(i, _)| *i == 0).map(|(_, o)| *o);
            }
        }
        "MultiSkins" if local => {
            if let Some(o) = p.as_object().filter(|o| !o.is_null()) {
                a.skins.retain(|(i, _)| *i != p.array_index);
                a.skins.push((p.array_index, o));
            }
        }
        "DrawType" => a.draw_type = p.as_u8(),
        "bHidden" => a.hidden = p.bool_value,
        _ => {}
    }
}

/// The non-null entries of an object property as `(slot, object)`: a UE2
/// dynamic array (type 9: count, then object references) or one
/// static-array element.
fn object_array(p: &Ue12Property) -> Vec<(u32, ObjectRef)> {
    const PROP_ARRAY: u8 = 9;
    if p.type_id != PROP_ARRAY {
        return p
            .as_object()
            .filter(|o| !o.is_null())
            .map(|o| vec![(p.array_index, o)])
            .unwrap_or_default();
    }
    let mut r = crate::binary::BinaryReader::new(&p.value);
    let read = |r: &mut crate::binary::BinaryReader| {
        if p.int32_indices {
            r.read_i32().ok()
        } else {
            crate::package::compact_index::read_compact_index(r).ok()
        }
    };
    let Some(count) = read(&mut r) else {
        return Vec::new();
    };
    (0..count.clamp(0, 64) as u32)
        .map_while(|i| read(&mut r).map(|raw| (i, ObjectRef::from_raw(raw))))
        .filter(|(_, o)| !o.is_null())
        .collect()
}

/// Read a UE1 `Class` export's default properties.
///
/// `UClass::Serialize` ends with the class defaults as a tagged property
/// list, but reaching it from the front means walking compiled bytecode.
/// Instead this searches from the back: a start offset `x` is accepted when
/// a property list parses from `x` to exactly the end of the export *and*
/// the bytes before `x` parse as the fixed UClass tail that precedes the
/// defaults (UE1 `UClass::Serialize`, SurrealEngine `UClass::Load`):
///
/// ```text
/// ClassFlags u32, ClassGuid 16 bytes,
/// Dependencies: count, { Class (object), Deep u32 (0 or 1), ScriptTextCRC u32 },
/// PackageImports: count, { FName },
/// ClassWithin (object, version >= 62), ClassConfigName (FName)
/// ```
pub fn read_class_defaults(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Option<Vec<Ue12Property>> {
    // The tail check below is the UE1/UE2 `UClass` layout.
    if !matches!(
        pkg.header.generation,
        EngineGeneration::Ue1 | EngineGeneration::Ue2
    ) {
        return None;
    }
    let start = export.serial_offset.max(0) as usize;
    let end = start.checked_add(export.serial_size.max(0) as usize)?;
    let bytes = data.get(start..end)?;
    let lowest = bytes.len().saturating_sub(64 * 1024);
    for x in (lowest..bytes.len()).rev() {
        let mut r = PkgReader::new(&bytes[x..], pkg);
        let Ok(props) = read_property_list_ue12(&mut r, pkg) else {
            continue;
        };
        if r.pos() as usize + x != bytes.len() {
            continue;
        }
        if class_tail_ends_at(pkg, bytes, x) {
            return Some(props);
        }
    }
    None
}

/// Whether some offset before `x` parses as the UClass fields that precede
/// the defaults and ends exactly at `x`.
fn class_tail_ends_at(pkg: &Package, bytes: &[u8], x: usize) -> bool {
    let valid_object = |v: i32| match ObjectRef::from_raw(v) {
        ObjectRef::Null => true,
        ObjectRef::Import(i) => (i as usize) < pkg.imports.len(),
        ObjectRef::Export(i) => (i as usize) < pkg.exports.len(),
    };
    let valid_name = |v: i32| v >= 0 && (v as usize) < pkg.names.len();
    let lowest = x.saturating_sub(4096);
    'candidate: for y in (lowest..x.saturating_sub(20)).rev() {
        let mut r = PkgReader::new(&bytes[y..x], pkg);
        if r.skip(4 + 16).is_err() {
            continue;
        }
        let Ok(deps) = r.read_compact_index() else {
            continue;
        };
        if !(1..=512).contains(&deps) {
            continue;
        }
        for _ in 0..deps {
            let Ok(class) = r.read_compact_index() else {
                continue 'candidate;
            };
            let Ok(deep) = r.read_u32() else {
                continue 'candidate;
            };
            if r.read_u32().is_err() || !valid_object(class) || class == 0 || deep > 1 {
                continue 'candidate;
            }
        }
        let Ok(imports) = r.read_compact_index() else {
            continue;
        };
        if !(0..=512).contains(&imports) {
            continue;
        }
        for _ in 0..imports {
            match r.read_compact_index() {
                Ok(n) if valid_name(n) => {}
                _ => continue 'candidate,
            }
        }
        if r.version >= 62 {
            match r.read_compact_index() {
                Ok(w) if valid_object(w) => {}
                _ => continue,
            }
        }
        match r.read_compact_index() {
            Ok(n) if valid_name(n) => {}
            _ => continue,
        }
        if y + r.pos() as usize == x {
            return true;
        }
        // UE2 appends FName arrays (HideCategories, ...) after the config
        // name; accept up to two of them.
        if pkg.header.generation == EngineGeneration::Ue2 {
            for _ in 0..2 {
                let Ok(count) = r.read_compact_index() else {
                    continue 'candidate;
                };
                if !(0..=256).contains(&count) {
                    continue 'candidate;
                }
                for _ in 0..count {
                    match r.read_compact_index() {
                        Ok(n) if valid_name(n) => {}
                        _ => continue 'candidate,
                    }
                }
                if y + r.pos() as usize == x {
                    return true;
                }
            }
        }
    }
    false
}

struct BspNode {
    i_vert_pool: i32,
    i_surf: i32,
    num_vertices: u8,
}

struct BspSurf {
    texture: ObjectRef,
    poly_flags: u32,
    p_base: i32,
    v_normal: i32,
    v_texture_u: i32,
    v_texture_v: i32,
    pan_u: i16,
    pan_v: i16,
}

/// Read a UE1 (version > 61) or UE2 `UModel` and return its node polygons.
pub fn read_model_polys(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<Vec<IrBspPoly>> {
    let mut r = export_reader(pkg, export, data)?;
    skip_state_frame(&mut r, export)?;
    let _props = read_property_list_ue12(&mut r, pkg)?;
    // UPrimitive
    let _bbox = read_fbox(&mut r)?;
    let _sphere = read_fsphere(&mut r)?;

    let vectors = read_vector_array(&mut r)?;
    let points = read_vector_array(&mut r)?;

    let node_count = ensure_count(r.read_compact_index()?, "bsp nodes")?;
    let mut nodes = Vec::with_capacity(node_count);
    let ue2 = pkg.header.generation == EngineGeneration::Ue2;
    for _ in 0..node_count {
        r.skip(16 + 8 + 1)?; // FPlane, ZoneMask (QWORD), NodeFlags
        let i_vert_pool = r.read_compact_index()?;
        let i_surf = r.read_compact_index()?;
        for _ in 0..5 {
            r.read_compact_index()?; // iBack, iFront, iPlane, iCollisionBound, iRenderBound
        }
        if ue2 {
            r.skip(16)?; // ExclusiveSphereBound
        }
        if pkg.header.is_unreal2() {
            r.skip(16)?; // Unreal II: 16 more bytes (zero in the samples)
        }
        r.skip(2)?; // iZone[2] (bytes)
        let num_vertices = r.read_u8()?;
        r.skip(8)?; // iLeaf[2]
        if ue2 {
            r.skip(12)?; // iSection, iFirstVertex, iLightMap
        }
        nodes.push(BspNode {
            i_vert_pool,
            i_surf,
            num_vertices,
        });
    }

    let surf_count = ensure_count(r.read_compact_index()?, "bsp surfs")?;
    let mut surfs = Vec::with_capacity(surf_count);
    for _ in 0..surf_count {
        let texture = ObjectRef::from_raw(r.read_compact_index()?);
        let poly_flags = r.read_u32()?;
        let p_base = r.read_compact_index()?;
        let v_normal = r.read_compact_index()?;
        let v_texture_u = r.read_compact_index()?;
        let v_texture_v = r.read_compact_index()?;
        let (pan_u, pan_v);
        if ue2 {
            // UE2: no iLightMap or panning; Plane and LightMapScale follow.
            let _i_brush_poly = r.read_compact_index()?;
            let _actor = r.read_compact_index()?;
            r.skip(16 + 4)?;
            (pan_u, pan_v) = (0, 0);
        } else {
            let _i_light_map = r.read_compact_index()?;
            let _i_brush_poly = r.read_compact_index()?;
            pan_u = r.read_i16()?;
            pan_v = r.read_i16()?;
            let _actor = r.read_compact_index()?;
        }
        surfs.push(BspSurf {
            texture,
            poly_flags,
            p_base,
            v_normal,
            v_texture_u,
            v_texture_v,
            pan_u,
            pan_v,
        });
    }

    let vert_count = ensure_count(r.read_compact_index()?, "bsp verts")?;
    let mut vert_points = Vec::with_capacity(vert_count);
    for _ in 0..vert_count {
        vert_points.push(r.read_compact_index()?);
        let _side = r.read_compact_index()?;
    }

    let at = |list: &[[f32; 3]], i: i32, what: &str| -> Result<[f32; 3]> {
        usize::try_from(i)
            .ok()
            .and_then(|i| list.get(i).copied())
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("BSP {what} index {i} out of range ({})", list.len()),
            })
    };

    let mut polys = Vec::with_capacity(nodes.len());
    for node in &nodes {
        if node.num_vertices < 3 {
            continue;
        }
        let surf = usize::try_from(node.i_surf)
            .ok()
            .and_then(|i| surfs.get(i))
            .ok_or_else(|| ParseError::InvalidData {
                offset: 0,
                message: format!("BSP surf index {} out of range", node.i_surf),
            })?;
        let mut vertices = Vec::with_capacity(node.num_vertices as usize);
        for k in 0..node.num_vertices as i32 {
            let vp = node.i_vert_pool + k;
            let point = usize::try_from(vp)
                .ok()
                .and_then(|i| vert_points.get(i).copied())
                .ok_or_else(|| ParseError::InvalidData {
                    offset: 0,
                    message: format!("BSP vert pool index {vp} out of range"),
                })?;
            vertices.push(at(&points, point, "point")?);
        }
        polys.push(IrBspPoly {
            vertices,
            normal: at(&vectors, surf.v_normal, "normal")?,
            texture: surf.texture,
            poly_flags: surf.poly_flags,
            base: at(&points, surf.p_base, "base")?,
            u_vec: at(&vectors, surf.v_texture_u, "texture U")?,
            v_vec: at(&vectors, surf.v_texture_v, "texture V")?,
            pan_u: surf.pan_u as f32,
            pan_v: surf.pan_v as f32,
        });
    }
    Ok(polys)
}

fn read_vector_array(r: &mut PkgReader<'_>) -> Result<Vec<[f32; 3]>> {
    let n = ensure_count(r.read_compact_index()?, "vectors")?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let v = r.read_fvector()?;
        out.push([v.x, v.y, v.z]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_array_decodes_compact_and_int32_dynamic_arrays() {
        let compact = Ue12Property {
            name: "Skins".into(),
            type_id: 9,
            struct_name: None,
            array_index: 0,
            // count=2, refs=[0 (null), -5 (0x85)]
            value: vec![0x02, 0x00, 0x85],
            bool_value: false,
            int32_indices: false,
        };
        assert_eq!(object_array(&compact), vec![(1, ObjectRef::from_raw(-5))]);

        let mut i32_bytes = Vec::new();
        i32_bytes.extend_from_slice(&2i32.to_le_bytes());
        i32_bytes.extend_from_slice(&(-12i32).to_le_bytes());
        i32_bytes.extend_from_slice(&300i32.to_le_bytes());
        let uc2 = Ue12Property {
            value: i32_bytes,
            int32_indices: true,
            ..compact
        };
        assert_eq!(
            object_array(&uc2),
            vec![(0, ObjectRef::from_raw(-12)), (1, ObjectRef::from_raw(300)),]
        );
    }
}
