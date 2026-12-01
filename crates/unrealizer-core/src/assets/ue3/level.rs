//! UE3 level placement reading: placed static-mesh actors (`StaticMeshActor`,
//! `InterpActor`, `KActor`, ...) and their `StaticMeshComponent` exports.
//!
//! Verified binary prefixes on UT3 PC (`v512`), PS3 (`v512` BE), and Xbox 360
//! (`v514` BE):
//! - Actors with `RF_HasStack` (`0x0200_0000_0000_0000`) serialize a 28-byte+
//!   `FStateFrame` before `NetIndex` (`i32`) and tagged properties.
//! - `UComponent` (`StaticMeshComponent`) serializes `TemplateOwnerClass`
//!   (`i32`), an 8-byte `TemplateName` (`FName`) when `RF_ArchetypeObject` /
//!   template subobject flag `0x0000_0004_0000_0000` is set, then `NetIndex`
//!   and tagged properties.

use std::collections::{HashMap, HashSet};

use crate::assets::common::{export_class_name, export_reader, PkgReader};
use crate::error::{ParseError, Result};
use crate::ir::math::{rotate_by_axes, rotator_axes};
use crate::ir::{IrActor, IrLevel};
use crate::package::{ExportEntry, ObjectRef, Package};

use super::props;

/// UE3 64-bit `RF_HasStack` (`1 << 57`): precedes `NetIndex` with `FStateFrame`.
const RF_HAS_STACK_UE3: u64 = 0x0200_0000_0000_0000;
/// UE3 `UComponent` template subobjects carry an extra `TemplateName` FName.
const RF_COMPONENT_TEMPLATE_NAME: u64 = 0x0000_0004_0000_0000;
const DEG_TO_ROT: f32 = 65536.0 / 360.0;

#[derive(Debug, Clone)]
struct ComponentProps {
    outer: ObjectRef,
    static_mesh: Option<ObjectRef>,
    materials: Vec<i32>,
    scale: f32,
    scale3d: [f32; 3],
    translation: [f32; 3],
    rotation: [i32; 3],
    hidden_game: bool,
}

impl Default for ComponentProps {
    fn default() -> Self {
        Self {
            outer: ObjectRef::Null,
            static_mesh: None,
            materials: Vec::new(),
            scale: 1.0,
            scale3d: [1.0; 3],
            translation: [0.0; 3],
            rotation: [0; 3],
            hidden_game: false,
        }
    }
}

#[derive(Debug, Clone)]
struct ActorProps {
    component_ref: Option<ObjectRef>,
    location: [f32; 3],
    rotation: [i32; 3],
    draw_scale: f32,
    draw_scale3d: [f32; 3],
    hidden: bool,
}

impl Default for ActorProps {
    fn default() -> Self {
        Self {
            component_ref: None,
            location: [0.0; 3],
            rotation: [0; 3],
            draw_scale: 1.0,
            draw_scale3d: [1.0; 3],
            hidden: false,
        }
    }
}

fn skip_state_frame_ue3(r: &mut PkgReader<'_>, export: &ExportEntry) -> Result<()> {
    if export.flags & RF_HAS_STACK_UE3 != 0 {
        let node = r.read_i32()?;
        let _state_node = r.read_i32()?;
        let _probe_mask = (r.read_u32()?, r.read_u32()?);
        let _latent_action = r.read_i32()?;
        let stack_count = r.read_i32()?;
        if !(0..=256).contains(&stack_count) {
            return Err(ParseError::InvalidData {
                offset: r.pos(),
                message: format!("implausible UE3 StateStack count {stack_count}"),
            });
        }
        r.skip(stack_count as u64 * 12)?;
        if node != 0 {
            let _offset = r.read_i32()?;
        }
    }
    props::skip_net_index(r)
}

fn skip_component_prefix_ue3(r: &mut PkgReader<'_>) -> Result<()> {
    let _template_owner_class = r.read_i32()?;
    props::skip_net_index(r)
}

fn read_vec3(r: &mut PkgReader<'_>) -> Result<[f32; 3]> {
    Ok([r.read_f32()?, r.read_f32()?, r.read_f32()?])
}

fn read_rot3(r: &mut PkgReader<'_>) -> Result<[i32; 3]> {
    Ok([r.read_i32()?, r.read_i32()?, r.read_i32()?])
}

fn payload_end(r: &PkgReader<'_>, tag: &props::PropTag) -> Result<u64> {
    if tag.size < 0 {
        return Err(ParseError::InvalidData {
            offset: r.pos(),
            message: format!("negative property size {} for {}", tag.size, tag.name),
        });
    }
    r.pos()
        .checked_add(tag.size as u64)
        .ok_or_else(|| ParseError::InvalidData {
            offset: r.pos(),
            message: "property size overflow".into(),
        })
}

fn read_component_props(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<ComponentProps> {
    let mut r = export_reader(pkg, export, data)?;
    skip_component_prefix_ue3(&mut r)?;
    let mut out = ComponentProps {
        outer: export.outer,
        ..Default::default()
    };
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.is_type("BoolProperty") {
            if tag.name.eq_ignore_ascii_case("HiddenGame") {
                out.hidden_game = props::read_bool_value(&tag)?;
            }
            continue;
        }
        let end = payload_end(&r, &tag)?;
        if tag.name.eq_ignore_ascii_case("StaticMesh") && tag.size == 4 {
            let raw = r.read_i32()?;
            if raw != 0 {
                out.static_mesh = Some(ObjectRef::from_raw(raw));
            }
        } else if tag.name.eq_ignore_ascii_case("Materials") && tag.is_type("ArrayProperty") {
            out.materials = props::read_obj_array(&mut r, &tag)?;
        } else if tag.name.eq_ignore_ascii_case("Scale") && tag.size == 4 {
            out.scale = r.read_f32()?;
        } else if tag.name.eq_ignore_ascii_case("Scale3D") && tag.size == 12 {
            out.scale3d = read_vec3(&mut r)?;
        } else if tag.name.eq_ignore_ascii_case("Translation") && tag.size == 12 {
            out.translation = read_vec3(&mut r)?;
        } else if tag.name.eq_ignore_ascii_case("Rotation") && tag.size == 12 {
            out.rotation = read_rot3(&mut r)?;
        }
        r.seek(end)?;
    }
    Ok(out)
}

fn read_actor_props(pkg: &Package, export: &ExportEntry, data: &[u8]) -> Result<ActorProps> {
    let mut r = export_reader(pkg, export, data)?;
    skip_state_frame_ue3(&mut r, export)?;
    let mut out = ActorProps::default();
    while let Some(tag) = props::read_tag(&mut r, pkg)? {
        if tag.is_type("BoolProperty") {
            if tag.name.eq_ignore_ascii_case("bHidden") {
                out.hidden = props::read_bool_value(&tag)?;
            }
            continue;
        }
        let end = payload_end(&r, &tag)?;
        if tag.name.eq_ignore_ascii_case("StaticMeshComponent") && tag.size == 4 {
            let raw = r.read_i32()?;
            if raw != 0 {
                out.component_ref = Some(ObjectRef::from_raw(raw));
            }
        } else if tag.name.eq_ignore_ascii_case("Location") && tag.size == 12 {
            out.location = read_vec3(&mut r)?;
        } else if tag.name.eq_ignore_ascii_case("Rotation") && tag.size == 12 {
            out.rotation = read_rot3(&mut r)?;
        } else if tag.name.eq_ignore_ascii_case("DrawScale") && tag.size == 4 {
            out.draw_scale = r.read_f32()?;
        } else if tag.name.eq_ignore_ascii_case("DrawScale3D") && tag.size == 12 {
            out.draw_scale3d = read_vec3(&mut r)?;
        }
        r.seek(end)?;
    }
    Ok(out)
}

fn compose_rotators(parent: [i32; 3], child: [i32; 3]) -> [i32; 3] {
    if child == [0, 0, 0] {
        return parent;
    }
    if parent == [0, 0, 0] {
        return child;
    }
    let pa = rotator_axes(parent[0], parent[1], parent[2]);
    let ca = rotator_axes(child[0], child[1], child[2]);
    let combined = ca.map(|row| rotate_by_axes(&pa, row));
    let (xa, ya, za) = (combined[0], combined[1], combined[2]);
    let pitch = xa[2]
        .atan2((xa[0] * xa[0] + xa[1] * xa[1]).sqrt())
        .to_degrees();
    let yaw = xa[1].atan2(xa[0]).to_degrees();
    let to_rot = |deg: f32| (deg * DEG_TO_ROT).round() as i32;
    let sy = rotator_axes(to_rot(pitch), to_rot(yaw), 0)[1];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let roll = dot(za, sy).atan2(dot(ya, sy)).to_degrees();
    [to_rot(pitch), to_rot(yaw), to_rot(roll)]
}

fn is_placed_actor_class(class: &str) -> bool {
    class.eq_ignore_ascii_case("StaticMeshActor")
        || class.eq_ignore_ascii_case("InterpActor")
        || class.eq_ignore_ascii_case("KActor")
        || class.eq_ignore_ascii_case("DynamicSMActor")
        || class.eq_ignore_ascii_case("FracturedStaticMeshActor")
}

/// Read all placed UE3 static-mesh actors from a map package.
///
/// Only the actors' transforms, `StaticMesh` references, and per-instance
/// `Materials` overrides are extracted (`bsp` stays empty until UE3 world
/// BSP/terrain support is implemented).
pub fn read_level(pkg: &Package, data: &[u8]) -> Result<IrLevel> {
    let mut components: HashMap<i32, ComponentProps> = HashMap::new();
    let mut by_outer: HashMap<usize, i32> = HashMap::new();
    let mut candidate_actors: HashSet<usize> = HashSet::new();

    for (idx, export) in pkg.exports.iter().enumerate() {
        let class = export_class_name(pkg, export);
        if class.eq_ignore_ascii_case("StaticMeshComponent") {
            if export.flags & RF_COMPONENT_TEMPLATE_NAME != 0 {
                continue;
            }
            match read_component_props(pkg, export, data) {
                Ok(comp) => {
                    if comp.static_mesh.is_none() || comp.hidden_game {
                        continue;
                    }
                    let raw_ref = idx as i32 + 1;
                    if let ObjectRef::Export(outer_idx) = comp.outer {
                        let outer_i = outer_idx as usize;
                        if let Some(outer_exp) = pkg.exports.get(outer_i) {
                            let outer_cls = export_class_name(pkg, outer_exp);
                            if is_placed_actor_class(&outer_cls)
                                || outer_cls.to_ascii_lowercase().ends_with("actor")
                            {
                                by_outer.entry(outer_i).or_insert(raw_ref);
                                candidate_actors.insert(outer_i);
                            }
                        }
                    }
                    components.insert(raw_ref, comp);
                }
                Err(e) => {
                    tracing::warn!(
                        component = %export.object_name,
                        error = %e,
                        "failed to parse UE3 StaticMeshComponent"
                    );
                }
            }
        } else if is_placed_actor_class(&class) {
            candidate_actors.insert(idx);
        }
    }

    let mut actor_indices: Vec<usize> = candidate_actors.into_iter().collect();
    actor_indices.sort_unstable();

    let mut actors = Vec::new();
    for idx in actor_indices {
        let Some(export) = pkg.exports.get(idx) else {
            continue;
        };
        if export.object_name.starts_with("Default__") {
            continue;
        }
        let class = export_class_name(pkg, export);
        if class.eq_ignore_ascii_case("Class") {
            continue;
        }
        let actor_props = match read_actor_props(pkg, export, data) {
            Ok(props) => props,
            Err(e) => {
                tracing::warn!(
                    actor = %export.object_name,
                    class = %class,
                    error = %e,
                    "failed to parse UE3 actor properties"
                );
                continue;
            }
        };
        if actor_props.hidden {
            continue;
        }
        let comp_raw = actor_props
            .component_ref
            .and_then(|r| match r {
                ObjectRef::Export(i) => Some(i as i32 + 1),
                _ => None,
            })
            .or_else(|| by_outer.get(&idx).copied());
        let Some(comp) = comp_raw.and_then(|raw| components.get(&raw)) else {
            continue;
        };
        let Some(mesh_ref) = comp.static_mesh.filter(|r| !r.is_null()) else {
            continue;
        };

        let mut actor = IrActor::new(export.object_name.clone(), class);
        let mut location = actor_props.location;
        if comp.translation != [0.0; 3] {
            let scaled = [0, 1, 2].map(|k| {
                comp.translation[k] * actor_props.draw_scale * actor_props.draw_scale3d[k]
            });
            let axes = rotator_axes(
                actor_props.rotation[0],
                actor_props.rotation[1],
                actor_props.rotation[2],
            );
            let rotated = rotate_by_axes(&axes, scaled);
            for k in 0..3 {
                location[k] += rotated[k];
            }
        }
        actor.location = location;
        actor.rotation = compose_rotators(actor_props.rotation, comp.rotation);
        // glTF nodes represent TRS without shear, so non-uniform parent scale
        // combined with non-zero component rotation approximates scale along axes.
        actor.draw_scale = actor_props.draw_scale * comp.scale;
        actor.draw_scale3d = [0, 1, 2].map(|k| actor_props.draw_scale3d[k] * comp.scale3d[k]);
        actor.static_mesh = Some(mesh_ref);
        actor.draw_type = Some(8);
        actor.skins = comp
            .materials
            .iter()
            .enumerate()
            .filter_map(|(slot, &raw)| {
                let obj = ObjectRef::from_raw(raw);
                (!obj.is_null()).then_some((slot as u32, obj))
            })
            .collect();
        actors.push(actor);
    }

    let name = pkg
        .exports
        .iter()
        .find(|e| export_class_name(pkg, e).eq_ignore_ascii_case("World"))
        .map(|e| e.object_name.clone())
        .unwrap_or_else(|| "PersistentLevel".into());

    Ok(IrLevel {
        name,
        bsp: Vec::new(),
        actors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binary::{BinaryWriter, Endianness};
    use crate::package::{
        EngineGeneration, ImportEntry, NameTableEntry, PackageHeader, PACKAGE_FILE_TAG,
    };

    fn write_fname(w: &mut BinaryWriter, index: i32) {
        w.write_i32(index);
        w.write_i32(0);
    }

    fn build_synthetic_map(endianness: Endianness, version: i32) -> (Package, Vec<u8>) {
        // Names:
        // 0=None 1=StaticMeshActor 2=StaticMeshComponent 3=ObjectProperty
        // 4=Location 5=StructProperty 6=Vector 7=Rotation 8=Rotator
        // 9=DrawScale 10=FloatProperty 11=StaticMesh 12=Materials 13=ArrayProperty
        let ns: Vec<NameTableEntry> = [
            "None",
            "StaticMeshActor",
            "StaticMeshComponent",
            "ObjectProperty",
            "Location",
            "StructProperty",
            "Vector",
            "Rotation",
            "Rotator",
            "DrawScale",
            "FloatProperty",
            "StaticMesh",
            "Materials",
            "ArrayProperty",
        ]
        .iter()
        .map(|s| NameTableEntry {
            name: (*s).into(),
            ..Default::default()
        })
        .collect();

        // Imports:
        // -1: StaticMeshActor class
        // -2: StaticMeshComponent class
        // -3: Mesh_SM (StaticMesh ref)
        // -4: OverrideMat (MaterialInstanceConstant ref)
        let imports = vec![
            ImportEntry {
                class_package: "Core".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Null,
                object_name: "StaticMeshActor".into(),
            },
            ImportEntry {
                class_package: "Core".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Null,
                object_name: "StaticMeshComponent".into(),
            },
            ImportEntry {
                class_package: "Engine".into(),
                class_name: "StaticMesh".into(),
                outer: ObjectRef::Null,
                object_name: "SM_Box".into(),
            },
            ImportEntry {
                class_package: "Engine".into(),
                class_name: "Material".into(),
                outer: ObjectRef::Null,
                object_name: "M_Override".into(),
            },
        ];

        let mut w = BinaryWriter::with_endianness(endianness);

        // Export 0 (ref 1): StaticMeshActor with RF_HasStack
        let actor_off = w.position();
        // FStateFrame (28 bytes): node=-1, state_node=-1, probe_mask=0, latent=0, stack=0, code_off=-1
        w.write_i32(-1);
        w.write_i32(-1);
        w.write_u64(u64::MAX);
        w.write_i32(0);
        w.write_i32(0); // StateStack empty
        w.write_i32(-1); // offset (since node != 0)
        w.write_i32(1); // NetIndex
        write_fname(&mut w, 2); // StaticMeshComponent
        write_fname(&mut w, 3); // ObjectProperty
        w.write_i32(4);
        w.write_i32(0);
        w.write_i32(2); // Export 1 (ref 2)
        write_fname(&mut w, 4); // Location
        write_fname(&mut w, 5); // StructProperty
        w.write_i32(12);
        w.write_i32(0);
        write_fname(&mut w, 6); // Vector
        w.write_f32(100.0);
        w.write_f32(200.0);
        w.write_f32(300.0);
        write_fname(&mut w, 7); // Rotation
        write_fname(&mut w, 5); // StructProperty
        w.write_i32(12);
        w.write_i32(0);
        write_fname(&mut w, 8); // Rotator
        w.write_i32(0);
        w.write_i32(16384);
        w.write_i32(0);
        write_fname(&mut w, 9); // DrawScale
        write_fname(&mut w, 10); // FloatProperty
        w.write_i32(4);
        w.write_i32(0);
        w.write_f32(2.0);
        write_fname(&mut w, 0); // None
        let actor_len = w.position() - actor_off;

        // Export 1 (ref 2): StaticMeshComponent owned by Export 0
        let comp_off = w.position();
        w.write_i32(0); // TemplateOwnerClass
        w.write_i32(2); // NetIndex
        write_fname(&mut w, 11); // StaticMesh
        write_fname(&mut w, 3); // ObjectProperty
        w.write_i32(4);
        w.write_i32(0);
        w.write_i32(-3); // Import 2 (SM_Box)
        write_fname(&mut w, 12); // Materials
        write_fname(&mut w, 13); // ArrayProperty
        w.write_i32(8);
        w.write_i32(0);
        w.write_i32(1); // array count
        w.write_i32(-4); // Import 3 (M_Override)
        write_fname(&mut w, 0); // None
        let comp_len = w.position() - comp_off;

        let data = w.into_bytes();
        let pkg = Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue3,
                version,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: "None".into(),
                package_flags: 0,
                name_count: ns.len() as i32,
                name_offset: 0,
                export_count: 2,
                export_offset: 0,
                import_count: imports.len() as i32,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                soft_object_path_count: 0,
                unversioned: false,
            },
            names: ns,
            imports,
            exports: vec![
                ExportEntry {
                    class: ObjectRef::Import(0),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "StaticMeshActor_0".into(),
                    flags: RF_HAS_STACK_UE3,
                    serial_size: actor_len as i64,
                    serial_offset: actor_off as i64,
                },
                ExportEntry {
                    class: ObjectRef::Import(1),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Export(0),
                    object_name: "StaticMeshComponent_0".into(),
                    flags: 0,
                    serial_size: comp_len as i64,
                    serial_offset: comp_off as i64,
                },
            ],
            reverse_bytes: endianness == Endianness::Big,
            source_dir: None,
        };
        (pkg, data)
    }

    #[test]
    fn reads_le_and_be_ue3_static_mesh_actors() {
        for (endianness, ver) in [(Endianness::Little, 512), (Endianness::Big, 514)] {
            let (pkg, data) = build_synthetic_map(endianness, ver);
            let level = read_level(&pkg, &data).unwrap();
            assert_eq!(level.actors.len(), 1);
            let actor = &level.actors[0];
            assert_eq!(actor.name, "StaticMeshActor_0");
            assert_eq!(actor.class, "StaticMeshActor");
            assert_eq!(actor.location, [100.0, 200.0, 300.0]);
            assert_eq!(actor.rotation, [0, 16384, 0]);
            assert_eq!(actor.draw_scale, 2.0);
            assert_eq!(actor.static_mesh, Some(ObjectRef::Import(2)));
            assert_eq!(actor.skins, vec![(0, ObjectRef::Import(3))]);
        }
    }

    #[test]
    fn skips_state_stack_node_zero_and_composes_component_transforms() {
        // 0=None 1=StaticMeshActor 2=StaticMeshComponent 3=ObjectProperty
        // 4=Rotation 5=StructProperty 6=Rotator 7=StaticMesh
        // 8=Translation 9=Vector
        let ns: Vec<NameTableEntry> = [
            "None",
            "StaticMeshActor",
            "StaticMeshComponent",
            "ObjectProperty",
            "Rotation",
            "StructProperty",
            "Rotator",
            "StaticMesh",
            "Translation",
            "Vector",
        ]
        .iter()
        .map(|s| NameTableEntry {
            name: (*s).into(),
            ..Default::default()
        })
        .collect();
        let imports = vec![
            ImportEntry {
                class_package: "Core".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Null,
                object_name: "StaticMeshActor".into(),
            },
            ImportEntry {
                class_package: "Core".into(),
                class_name: "Class".into(),
                outer: ObjectRef::Null,
                object_name: "StaticMeshComponent".into(),
            },
            ImportEntry {
                class_package: "Engine".into(),
                class_name: "StaticMesh".into(),
                outer: ObjectRef::Null,
                object_name: "SM_Prop".into(),
            },
        ];
        let mut w = BinaryWriter::new();
        let actor_off = w.position();
        // FStateFrame with node=0 (no code_off) and 1 StateStack entry (12 bytes)
        w.write_i32(0); // node
        w.write_i32(0); // state_node
        w.write_u64(0); // probe_mask
        w.write_i32(0); // latent_action
        w.write_i32(1); // StateStack count = 1
        w.write_bytes(&[0u8; 12]);
        w.write_i32(1); // NetIndex
        write_fname(&mut w, 4); // Rotation: pitch +90 deg (gimbal lock), yaw 16384
        write_fname(&mut w, 5);
        w.write_i32(12);
        w.write_i32(0);
        write_fname(&mut w, 6);
        w.write_i32(16384);
        w.write_i32(16384);
        w.write_i32(0);
        write_fname(&mut w, 0); // None
        let actor_len = w.position() - actor_off;

        let comp_off = w.position();
        w.write_i32(0); // TemplateOwnerClass
        w.write_i32(2); // NetIndex
        write_fname(&mut w, 7); // StaticMesh
        write_fname(&mut w, 3);
        w.write_i32(4);
        w.write_i32(0);
        w.write_i32(-3);
        write_fname(&mut w, 8); // Translation
        write_fname(&mut w, 5);
        w.write_i32(12);
        w.write_i32(0);
        write_fname(&mut w, 9);
        w.write_f32(10.0);
        w.write_f32(0.0);
        w.write_f32(0.0);
        write_fname(&mut w, 4); // Rotation: +90 deg yaw
        write_fname(&mut w, 5);
        w.write_i32(12);
        w.write_i32(0);
        write_fname(&mut w, 6);
        w.write_i32(0);
        w.write_i32(16384);
        w.write_i32(0);
        write_fname(&mut w, 0); // None
        let comp_len = w.position() - comp_off;

        let data = w.into_bytes();
        let pkg = Package {
            header: PackageHeader {
                tag: PACKAGE_FILE_TAG,
                generation: EngineGeneration::Ue3,
                version: 512,
                licensee_version: 0,
                legacy_file_version: 0,
                file_version_ue4: 0,
                file_version_ue5: 0,
                total_header_size: 0,
                custom_versions: Vec::new(),
                folder_name: "None".into(),
                package_flags: 0,
                name_count: ns.len() as i32,
                name_offset: 0,
                export_count: 2,
                export_offset: 0,
                import_count: imports.len() as i32,
                import_offset: 0,
                depends_offset: None,
                guid: None,
                generations: Vec::new(),
                engine_version: None,
                cooker_version: None,
                compression_flags: None,
                compressed_chunks: Vec::new(),
                bulk_data_start_offset: 0,
                soft_object_path_count: 0,
                unversioned: false,
            },
            names: ns,
            imports,
            exports: vec![
                ExportEntry {
                    class: ObjectRef::Import(0),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: "ActorPitch90".into(),
                    flags: RF_HAS_STACK_UE3,
                    serial_size: actor_len as i64,
                    serial_offset: actor_off as i64,
                },
                ExportEntry {
                    class: ObjectRef::Import(1),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Export(0),
                    object_name: "SMC".into(),
                    flags: 0,
                    serial_size: comp_len as i64,
                    serial_offset: comp_off as i64,
                },
            ],
            reverse_bytes: false,
            source_dir: None,
        };
        let level = read_level(&pkg, &data).unwrap();
        assert_eq!(level.actors.len(), 1);
        let a = &level.actors[0];
        // Parent pitch +90 deg maps local +X=[10,0,0] straight up to world +Z=10.
        assert!((a.location[2] - 10.0).abs() < 1e-3, "loc={:?}", a.location);
        // Combined rotation forward axis matches expected rotator axes (no NaN / wild drift).
        let composed = rotator_axes(a.rotation[0], a.rotation[1], a.rotation[2]);
        let expected_fwd =
            rotate_by_axes(&rotator_axes(16384, 16384, 0), rotator_axes(0, 16384, 0)[0]);
        for k in 0..3 {
            assert!((composed[0][k] - expected_fwd[k]).abs() < 1e-3);
        }
    }
}
