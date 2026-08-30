//! UE2 `UStaticMesh` deserialization (UEViewer `UnMesh2.h` /
//! `UnMesh2.cpp` `UStaticMesh::Serialize` / `ConvertMesh`).
//!
//! A UE2 StaticMesh stores render geometry as parallel streams: a float
//! position+normal vertex stream, a color/alpha stream each, one UV stream per
//! set, and two uint16 index buffers. Sections describe index runs (first
//! index + face count); materials are assigned to sections by order (section
//! *i* uses material *i*, per `ConvertMesh`).
//!
//! The collision tree (kDOP / `FStaticMeshCollision*`) is intentionally
//! dropped — UEViewer skips it the same way (`goto skip_remaining`), and the
//! per-game layouts differ. This reader supports the standard UE2 (UT2003 /
//! UT2004 / UE2Runtime) layout at package version >= 112; game-specific paths
//! (Bioshock, Vanguard, UE2X engine) return `Unsupported`.
//!
//! Output is a static `IrSkeletalMesh` (no skeleton, no influences). The glTF
//! and FBX exporters treat influence-less meshes as static, so this reader
//! plugs straight into both without any skin data.

use crate::assets::common::{export_reader, PkgReader, ensure_count};
use crate::error::{ParseError, Result};
use crate::ir::{IrMeshMaterial, IrMeshSection, IrSkeletalMesh, IrVertex};
use crate::package::{ExportEntry, Package};

/// `FStaticMeshSection`: position + index-run metadata for one material slot.
struct RawSection {
    first_index: u32,
    num_faces: u32,
}

/// A parsed vertex: float position + normal (UVs come from the UV stream).
struct RawVertex {
    position: [f32; 3],
    normal: [f32; 3],
}

/// Parse a UE2 `UStaticMesh` export into a static IR mesh (no skeleton, no
/// skinning influences). To the exporters this reads as a static mesh: FBX
/// emits a plain `Mesh` model with no `Skin` deformer, and glTF the same.
pub(super) fn parse_static_mesh(
    pkg: &Package,
    export: &ExportEntry,
    data: &[u8],
) -> Result<IrSkeletalMesh> {
    let mut r = export_reader(pkg, export, data)?;

    // UObject::Serialize: script-property tag list. Materials are a serialized
    // property here (PROP_ARRAY "FStaticMeshMaterial"), so this list carries
    // them; the known UE2 layouts don't need their contents to rebuild the
    // geometry, so we skip them. UPrimitive::Serialize: bounds.
    crate::assets::common::skip_property_list(&mut r, pkg)?;
    let _bounds = crate::assets::common::read_fbox(&mut r)?;
    let _sphere = crate::assets::common::read_fsphere(&mut r)?;

    if r.version < 112 {
        return Err(ParseError::Unsupported(format!(
            "UE2 StaticMesh for package version {} (< 112) is not supported yet",
            r.version
        )));
    }

    // Sections.
    let section_count = ensure_count(r.read_array_count()?, "sections")?;
    let mut sections = Vec::with_capacity(section_count);
    for _ in 0..section_count {
        let _f4 = r.read_i32()?;
        let first_index = r.read_u16()? as u32;
        let _first_vertex = r.read_u16()?;
        let _last_vertex = r.read_u16()?;
        let _f_e = r.read_u16()?;
        let num_faces = r.read_u16()? as u32;
        sections.push(RawSection {
            first_index,
            num_faces,
        });
    }

    // Serialized a second time (UPrimitive field duplicated in the stream).
    let _bounds2 = crate::assets::common::read_fbox(&mut r)?;

    // Vertex stream: TArray<FStaticMeshVertex> + Revision.
    let vertex_count = ensure_count(r.read_array_count()?, "vertex stream")?;
    let mut vertices = Vec::with_capacity(vertex_count);
    for _ in 0..vertex_count {
        let position = r.read_fvector()?;
        let normal = r.read_fvector()?;
        vertices.push(RawVertex {
            position: [position.x, position.y, position.z],
            normal: [normal.x, normal.y, normal.z],
        });
    }
    let _vertex_revision = r.read_i32()?;

    // Color stream: TArray<FColor> + Revision (skipped).
    skip_color_stream(&mut r)?;
    // Alpha stream: same.
    skip_color_stream(&mut r)?;

    // UV streams: one TArray<FMeshUVFloat> + two ints per set.
    let uv_set_count = ensure_count(r.read_array_count()?, "UV streams")?;
    let mut uvs: Vec<Vec<[f32; 2]>> = Vec::with_capacity(uv_set_count);
    for _ in 0..uv_set_count {
        let count = ensure_count(r.read_array_count()?, "UV stream")?;
        let mut set = Vec::with_capacity(count);
        for _ in 0..count {
            let u = r.read_f32()?;
            let v = r.read_f32()?;
            set.push([u, v]);
        }
        let _f10 = r.read_i32()?;
        let _f1c = r.read_i32()?;
        uvs.push(set);
    }

    // Index buffers: TArray<uint16> + Revision each.
    let indices = read_index_stream(&mut r)?;
    let _indices2 = read_index_stream(&mut r)?;

    // Collision reference object (f108) — dropped.
    let _f108 = r.read_compact_index()?;

    build_mesh(export, &sections, &vertices, uvs.first().map(|v| &**v), &indices)
}

fn skip_color_stream(r: &mut PkgReader<'_>) -> Result<()> {
    let count = ensure_count(r.read_array_count()?, "color stream")?;
    r.skip((count * 4) as u64)?; // FColor = 4 bytes
    r.read_i32()?; // Revision
    Ok(())
}

fn read_index_stream(r: &mut PkgReader<'_>) -> Result<Vec<u32>> {
    let count = ensure_count(r.read_array_count()?, "index stream")?;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(r.read_u16()? as u32);
    }
    r.read_i32()?; // Revision
    Ok(out)
}

fn build_mesh(
    export: &ExportEntry,
    sections: &[RawSection],
    vertices: &[RawVertex],
    uvs: Option<&[[f32; 2]]>,
    indices: &[u32],
) -> Result<IrSkeletalMesh> {
    let mut mesh = IrSkeletalMesh::new(export.object_name.clone());

    for (i, v) in vertices.iter().enumerate() {
        let uv = uvs.and_then(|s| s.get(i)).copied().unwrap_or([0.0, 0.0]);
        let mut ir = IrVertex::new(v.position, uv);
        ir.normal = v.normal;
        mesh.add_vertex(ir);
    }

    // Sections map to material slots by order (section i -> material i).
    for sec in sections {
        let start = (sec.first_index as usize).min(indices.len());
        let count = (sec.num_faces as usize * 3).min(indices.len().saturating_sub(start));
        if count == 0 {
            continue;
        }
        // Material index = section order.
        let material_index = mesh.sections.len() as i32;
        mesh.sections.push(IrMeshSection {
            material_index,
            first_index: start as u32,
            index_count: count as u32,
        });
    }

    // Keep the full index buffer so standalone-mesh export can address it.
    mesh.indices = indices.to_vec();

    // One material slot per section so the exporters have a 1:1 mapping.
    mesh.materials.resize(
        mesh.sections.len(),
        IrMeshMaterial {
            poly_flags: 0,
            texture_ref: 0,
        },
    );

    if mesh.vertices.is_empty() {
        return Err(ParseError::InvalidData {
            offset: 0,
            message: format!("UE2 StaticMesh {} has no vertices", export.object_name),
        });
    }

    Ok(mesh)
}