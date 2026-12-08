// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! FBX 7.4 export (binary or ASCII) for meshes and skinned characters.
//!
//! The document is built once as a node tree and then written as **binary**
//! (what Unreal, Blender and Maya all read; Blender refuses ASCII FBX) or
//! **ASCII** (readable, used by tests). A mesh with no skinning influences is
//! one `Mesh` model. A skinned mesh adds a `LimbNode` model (+ `NodeAttribute`)
//! per bone named after the bone, a `Skin` deformer, one `Cluster` per weighted
//! bone, and a `BindPose`.
//!
//! **Weights are written in full**: every influence of every vertex (duplicate
//! bones merged), with no 4-per-vertex cap. That is the reason to pick FBX over
//! glTF for Unreal Engine, whose glTF importer reads only `JOINTS_0`/`WEIGHTS_0`.
//!
//! Space matches the glTF exporter (Y/Z swap, same bone rotations, same UE2
//! upright tilt) but keeps Unreal **centimetres**: `GlobalSettings` declares
//! `UnitScaleFactor` 1 (= 1 cm), so positions are written exactly as stored.
//! The Y/Z swap turns Unreal's left-handed Z-up into FBX's right-handed Y-up.

use std::fmt::Write as _;
use std::io::Write as _;

use crate::error::{ParseError, Result};
use crate::export::gltf::{rotator_to_gltf_quat, transform_rotation};
use crate::ir::math::{compose, mat4_inverse, mat4_mul, quat_to_matrix, IDENTITY};
use crate::ir::{IrCharacter, IrSkeletalMesh, IrSkeleton};

/// How the FBX document is written to bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FbxFormat {
    /// Binary FBX 7.4: the form every DCC tool and Unreal Engine reads.
    Binary,
    /// ASCII FBX 7.4: human-readable; Blender cannot import it.
    Ascii,
}

/// Export a mesh (static or skinned) as FBX 7.4 ASCII text. A skinned mesh
/// uses its own embedded skeleton.
pub fn export_mesh(mesh: &IrSkeletalMesh) -> Result<String> {
    Ok(to_ascii(&mesh_document(mesh)?))
}

/// Export a mesh (static or skinned) as FBX 7.4 in the given format.
pub fn export_mesh_as(mesh: &IrSkeletalMesh, format: FbxFormat) -> Result<Vec<u8>> {
    Ok(serialize(&mesh_document(mesh)?, format))
}

/// Export a character's skinned mesh, skeleton, full skin weights and bind
/// pose. `material_names` names the material slots (missing entries become
/// `Mat<i>`). Animations are not written yet.
pub fn export_character(
    character: &IrCharacter,
    material_names: &[String],
    format: FbxFormat,
) -> Result<Vec<u8>> {
    let mesh = &character.mesh;
    let skeleton = is_skinned(mesh, &character.skeleton).then_some(&character.skeleton);
    // A UE2 RotOrigin tilt stands the model up. glTF puts it on the mesh node;
    // FBX bakes it into the vertices and every bone's bind transform instead.
    let upright = mesh
        .legacy_placement
        .and_then(|p| p.upright_rotator())
        .map(|r| quat_to_matrix(rotator_to_gltf_quat(r)));
    let doc = build_document(mesh, skeleton, upright, material_names)?;
    Ok(serialize(&doc, format))
}

fn mesh_document(mesh: &IrSkeletalMesh) -> Result<Vec<Node>> {
    let skeleton = is_skinned(mesh, &mesh.skeleton).then_some(&mesh.skeleton);
    build_document(mesh, skeleton, None, &[])
}

fn serialize(doc: &[Node], format: FbxFormat) -> Vec<u8> {
    match format {
        FbxFormat::Binary => to_binary(doc),
        FbxFormat::Ascii => to_ascii(doc).into_bytes(),
    }
}

/// Skinned when there is a skeleton and at least one positive weight.
fn is_skinned(mesh: &IrSkeletalMesh, skeleton: &IrSkeleton) -> bool {
    skeleton.bone_count() > 0
        && mesh
            .vertices
            .iter()
            .flat_map(|v| v.influences.iter())
            .any(|i| i.weight > 0.0)
}

// ---------------------------------------------------------------------------
// Node tree
// ---------------------------------------------------------------------------

/// One FBX property value. `F32`/`F32s` keep `f32` text in ASCII and are
/// written as doubles in binary (FBX geometry and matrices are doubles).
#[derive(Debug, Clone)]
enum Prop {
    Bool(bool),
    I32(i32),
    I64(i64),
    F32(f32),
    F64(f64),
    Str(String),
    I32s(Vec<i32>),
    F32s(Vec<f32>),
}

#[derive(Debug, Clone)]
struct Node {
    name: &'static str,
    props: Vec<Prop>,
    children: Vec<Node>,
}

impl Node {
    fn new(name: &'static str, props: Vec<Prop>) -> Self {
        Node {
            name,
            props,
            children: Vec::new(),
        }
    }
    fn with(mut self, children: Vec<Node>) -> Self {
        self.children = children;
        self
    }
}

fn s(v: impl Into<String>) -> Prop {
    Prop::Str(v.into())
}

fn leaf(name: &'static str, prop: Prop) -> Node {
    Node::new(name, vec![prop])
}

/// An object name: `Name\0\x01Class` in binary, `"Class::Name"` in ASCII.
fn object_name(name: &str, class: &str) -> Prop {
    s(format!("{name}\0\x01{class}"))
}

/// A `Properties70` `P` record.
fn p70(name: &str, ty: &str, label: &str, flags: &str, values: Vec<Prop>) -> Node {
    let mut props = vec![s(name), s(ty), s(label), s(flags)];
    props.extend(values);
    Node::new("P", props)
}

fn p_f32x3(name: &str, v: [f32; 3]) -> Node {
    p70(
        name,
        name,
        "",
        "A",
        v.iter().map(|&x| Prop::F32(x)).collect(),
    )
}

// ---------------------------------------------------------------------------
// Document
// ---------------------------------------------------------------------------

fn build_document(
    mesh: &IrSkeletalMesh,
    skeleton: Option<&IrSkeleton>,
    upright: Option<[f32; 16]>,
    material_names: &[String],
) -> Result<Vec<Node>> {
    let bones = skeleton.map_or(0, |s| s.bone_count());
    let globals = skeleton
        .map(|s| bind_globals(s, upright))
        .unwrap_or_default();
    let clusters = skeleton
        .map(|s| cluster_weights(mesh, s.bone_count()))
        .unwrap_or_default();
    let weighted: Vec<usize> = (0..clusters.len())
        .filter(|&b| !clusters[b].0.is_empty())
        .collect();

    // Object ids: sequential, deterministic.
    let mut next = 0i64;
    let mut alloc = || {
        next += 1;
        next
    };
    let mesh_model = alloc();
    let geometry = alloc();
    let bone_models: Vec<i64> = (0..bones).map(|_| alloc()).collect();
    let bone_attrs: Vec<i64> = (0..bones).map(|_| alloc()).collect();
    let skin = alloc();
    let cluster_ids: Vec<i64> = weighted.iter().map(|_| alloc()).collect();
    let pose = alloc();
    let materials: Vec<i64> = (0..mesh.materials.len()).map(|_| alloc()).collect();

    let mut objects = vec![
        geometry_node(geometry, mesh, upright)?,
        mesh_model_node(mesh_model, &mesh.name),
    ];
    let mut links: Vec<(i64, i64)> = vec![(mesh_model, 0), (geometry, mesh_model)];
    if let Some(skeleton) = skeleton {
        for (i, bone) in skeleton.bones.iter().enumerate() {
            let parent =
                (bone.parent >= 0 && (bone.parent as usize) < i).then_some(bone.parent as usize);
            let local = match parent {
                Some(p) => mat4_mul(mat4_inverse(globals[p]), globals[i]),
                None => globals[i],
            };
            objects.push(bone_model_node(bone_models[i], &bone.name, &local));
            objects.push(
                Node::new(
                    "NodeAttribute",
                    vec![
                        Prop::I64(bone_attrs[i]),
                        object_name("", "NodeAttribute"),
                        s("LimbNode"),
                    ],
                )
                .with(vec![leaf("TypeFlags", s("Skeleton"))]),
            );
            links.push((bone_models[i], parent.map_or(0, |p| bone_models[p])));
            links.push((bone_attrs[i], bone_models[i]));
        }
        objects.push(
            Node::new(
                "Deformer",
                vec![Prop::I64(skin), object_name("Skin", "Deformer"), s("Skin")],
            )
            .with(vec![
                leaf("Version", Prop::I32(101)),
                leaf("Link_DeformAcuracy", Prop::F64(50.0)),
                leaf("SkinningType", s("Linear")),
            ]),
        );
        links.push((skin, geometry));
        for (k, &b) in weighted.iter().enumerate() {
            let name = fbx_name(&skeleton.bones[b].name, "Bone");
            let (indexes, weights) = &clusters[b];
            // `TransformLink` is the bone's global bind matrix. `Transform` is
            // the mesh's bind matrix in that bone's space (the file stores
            // inverse(TransformLink) * mesh; the mesh sits at the origin), i.e.
            // the inverse bind matrix, as Blender's exporter and ufbx read it.
            objects.push(
                Node::new(
                    "Deformer",
                    vec![
                        Prop::I64(cluster_ids[k]),
                        object_name(&name, "SubDeformer"),
                        s("Cluster"),
                    ],
                )
                .with(vec![
                    leaf("Version", Prop::I32(100)),
                    Node::new("UserData", vec![s(""), s("")]),
                    leaf("Indexes", Prop::I32s(indexes.clone())),
                    leaf("Weights", Prop::F32s(weights.clone())),
                    leaf("Transform", Prop::F32s(mat4_inverse(globals[b]).to_vec())),
                    leaf("TransformLink", Prop::F32s(globals[b].to_vec())),
                ]),
            );
            links.push((cluster_ids[k], skin));
            links.push((bone_models[b], cluster_ids[k]));
        }
        let mut pose_nodes = vec![
            leaf("Type", s("BindPose")),
            leaf("Version", Prop::I32(100)),
            leaf("NbPoseNodes", Prop::I32(1 + bones as i32)),
        ];
        let pose_node = |id: i64, m: &[f32; 16]| {
            Node::new("PoseNode", vec![]).with(vec![
                leaf("Node", Prop::I64(id)),
                leaf("Matrix", Prop::F32s(m.to_vec())),
            ])
        };
        pose_nodes.push(pose_node(mesh_model, &IDENTITY));
        for (b, m) in bone_models.iter().zip(&globals) {
            pose_nodes.push(pose_node(*b, m));
        }
        objects.push(
            Node::new(
                "Pose",
                vec![
                    Prop::I64(pose),
                    object_name("BindPose", "Pose"),
                    s("BindPose"),
                ],
            )
            .with(pose_nodes),
        );
    }
    for (i, &id) in materials.iter().enumerate() {
        let fallback = format!("Mat{i}");
        let name = fbx_name(
            material_names
                .get(i)
                .map_or(fallback.as_str(), |s| s.as_str()),
            &fallback,
        );
        objects.push(material_node(id, &name));
        links.push((id, mesh_model));
    }

    let connections = links
        .into_iter()
        .map(|(child, parent)| Node::new("C", vec![s("OO"), Prop::I64(child), Prop::I64(parent)]))
        .collect();
    Ok(vec![
        header_node(),
        global_settings_node(),
        Node::new("Documents", vec![]).with(vec![
            leaf("Count", Prop::I32(1)),
            Node::new("Document", vec![Prop::I64(1000), s(""), s("Scene")]).with(vec![
                Node::new("Properties70", vec![]),
                leaf("RootNode", Prop::I64(0)),
            ]),
        ]),
        Node::new("References", vec![]),
        definitions_node(
            bones,
            weighted.len(),
            mesh.materials.len(),
            skeleton.is_some(),
        ),
        Node::new("Objects", vec![]).with(objects),
        Node::new("Connections", vec![]).with(connections),
    ])
}

/// Bone bind transforms in FBX space (column-major, cm): the glTF exporter's
/// local TRS chain without its metre scale, then the upright tilt.
fn bind_globals(skeleton: &IrSkeleton, upright: Option<[f32; 16]>) -> Vec<[f32; 16]> {
    let mut global = vec![IDENTITY; skeleton.bone_count()];
    for (i, bone) in skeleton.bones.iter().enumerate() {
        let local = compose(
            transform_position(&bone.bind_translation),
            transform_rotation(bone.bind_rotation, i == 0),
            [1.0, 1.0, 1.0],
        );
        let parent = if bone.parent >= 0 && (bone.parent as usize) < i {
            global[bone.parent as usize]
        } else {
            upright.unwrap_or(IDENTITY)
        };
        global[i] = mat4_mul(parent, local);
    }
    global
}

/// Per bone: the vertices it moves and their weights. Duplicate influences on
/// one vertex are merged; zero weights are dropped; nothing is capped.
fn cluster_weights(mesh: &IrSkeletalMesh, bones: usize) -> Vec<(Vec<i32>, Vec<f32>)> {
    let mut per_bone = vec![(Vec::new(), Vec::new()); bones];
    for (vi, v) in mesh.vertices.iter().enumerate() {
        let mut merged: Vec<(u32, f32)> = Vec::with_capacity(v.influences.len());
        for inf in &v.influences {
            match merged.iter_mut().find(|(b, _)| *b == inf.bone) {
                Some(e) => e.1 += inf.weight,
                None => merged.push((inf.bone, inf.weight)),
            }
        }
        for (bone, w) in merged {
            if w > 0.0 {
                if let Some((idx, ws)) = per_bone.get_mut(bone as usize) {
                    idx.push(vi as i32);
                    ws.push(w);
                }
            }
        }
    }
    per_bone
}

fn header_node() -> Node {
    let stamp = [
        ("Version", 1000),
        ("Year", 2026),
        ("Month", 1),
        ("Day", 1),
        ("Hour", 0),
        ("Minute", 0),
        ("Second", 0),
        ("Millisecond", 0),
    ]
    .into_iter()
    .map(|(k, v)| leaf(k, Prop::I32(v)))
    .collect();
    Node::new("FBXHeaderExtension", vec![]).with(vec![
        leaf("FBXHeaderVersion", Prop::I32(1003)),
        leaf("FBXVersion", Prop::I32(FBX_VERSION as i32)),
        leaf("EncryptionType", Prop::I32(0)),
        Node::new("CreationTimeStamp", vec![]).with(stamp),
        leaf("Creator", s("unrealizer")),
    ])
}

fn global_settings_node() -> Node {
    let int = |name: &str, v: i32| p70(name, "int", "Integer", "", vec![Prop::I32(v)]);
    let num = |name: &str, v: f64| p70(name, "double", "Number", "", vec![Prop::F64(v)]);
    Node::new("GlobalSettings", vec![]).with(vec![
        leaf("Version", Prop::I32(1000)),
        Node::new("Properties70", vec![]).with(vec![
            int("UpAxis", 1),
            int("UpAxisSign", 1),
            int("FrontAxis", 2),
            int("FrontAxisSign", 1),
            int("CoordAxis", 0),
            int("CoordAxisSign", 1),
            // 1.0 = centimetres: positions are Unreal units unchanged.
            num("UnitScaleFactor", 1.0),
            num("OriginalUnitScaleFactor", 1.0),
        ]),
    ])
}

fn definitions_node(bones: usize, clusters: usize, materials: usize, skinned: bool) -> Node {
    let mut types: Vec<(&str, usize)> =
        vec![("GlobalSettings", 1), ("Model", 1 + bones), ("Geometry", 1)];
    if materials > 0 {
        types.push(("Material", materials));
    }
    if skinned {
        types.push(("NodeAttribute", bones));
        types.push(("Deformer", 1 + clusters));
        types.push(("Pose", 1));
    }
    let total = types.iter().map(|t| t.1).sum::<usize>() as i32;
    let mut children = vec![
        leaf("Version", Prop::I32(100)),
        leaf("Count", Prop::I32(total)),
    ];
    for (name, count) in types {
        children.push(
            Node::new("ObjectType", vec![s(name)])
                .with(vec![leaf("Count", Prop::I32(count as i32))]),
        );
    }
    Node::new("Definitions", vec![]).with(children)
}

fn geometry_node(id: i64, mesh: &IrSkeletalMesh, upright: Option<[f32; 16]>) -> Result<Node> {
    let place = |p: [f32; 3]| upright.map_or(p, |u| apply(&u, p));

    let mut verts = Vec::with_capacity(mesh.vertices.len() * 3);
    for v in &mesh.vertices {
        verts.extend_from_slice(&place(transform_position(&v.position)));
    }
    let poly: Vec<i32> = mesh
        .indices
        .iter()
        .enumerate()
        .map(|(i, &idx)| {
            if i % 3 == 2 {
                -(idx as i32) - 1
            } else {
                idx as i32
            }
        })
        .collect();

    // Meshes without stored normals (UE2 skeletal) get smooth ones, as in glTF.
    let fallback_normals = crate::ir::mesh::has_placeholder_normals(mesh)
        .then(|| crate::ir::mesh::smooth_vertex_normals(mesh));
    let mut normals = Vec::with_capacity(mesh.indices.len() * 3);
    let mut uvs = Vec::with_capacity(mesh.indices.len() * 2);
    for idx in &mesh.indices {
        let v = vert(mesh, *idx)?;
        let n = fallback_normals
            .as_ref()
            .map_or(v.normal, |calc| calc[*idx as usize]);
        normals.extend_from_slice(&place(transform_normal(&n)));
        // Some shipped meshes carry NaN UVs.
        uvs.extend(v.uv.map(|c| if c.is_finite() { c } else { 0.0 }));
    }

    let triangles = mesh.indices.len() / 3;
    let mats: Vec<i32> = (0..triangles)
        .map(|tri| {
            let start = tri * 3;
            mesh.sections
                .iter()
                .find(|s| {
                    (s.first_index as usize) <= start
                        && start < (s.first_index as usize + s.index_count as usize)
                })
                .map_or(0, |s| s.material_index)
        })
        .collect();

    let layer_element =
        |kind: &'static str, name: &str, mapping: &str, reference: &str, data: Node| {
            Node::new(kind, vec![Prop::I32(0)]).with(vec![
                leaf("Version", Prop::I32(101)),
                leaf("Name", s(name)),
                leaf("MappingInformationType", s(mapping)),
                leaf("ReferenceInformationType", s(reference)),
                data,
            ])
        };
    let layer_ref = |kind: &str| {
        Node::new("LayerElement", vec![]).with(vec![
            leaf("Type", s(kind)),
            leaf("TypedIndex", Prop::I32(0)),
        ])
    };
    Ok(Node::new(
        "Geometry",
        vec![
            Prop::I64(id),
            object_name(&fbx_name(&mesh.name, "Mesh"), "Geometry"),
            s("Mesh"),
        ],
    )
    .with(vec![
        leaf("Vertices", Prop::F32s(verts)),
        leaf("PolygonVertexIndex", Prop::I32s(poly)),
        leaf("GeometryVersion", Prop::I32(124)),
        layer_element(
            "LayerElementNormal",
            "",
            "ByPolygonVertex",
            "Direct",
            leaf("Normals", Prop::F32s(normals)),
        ),
        layer_element(
            "LayerElementUV",
            "UVMap",
            "ByPolygonVertex",
            "Direct",
            leaf("UV", Prop::F32s(uvs)),
        ),
        layer_element(
            "LayerElementMaterial",
            "",
            "ByPolygon",
            "IndexToDirect",
            leaf("Materials", Prop::I32s(mats)),
        ),
        Node::new("Layer", vec![Prop::I32(0)]).with(vec![
            leaf("Version", Prop::I32(100)),
            layer_ref("LayerElementNormal"),
            layer_ref("LayerElementMaterial"),
            layer_ref("LayerElementUV"),
        ]),
    ]))
}

fn model_node(id: i64, name: &str, kind: &str, translation: [f32; 3], rotation: [f64; 3]) -> Node {
    Node::new(
        "Model",
        vec![Prop::I64(id), object_name(name, "Model"), s(kind)],
    )
    .with(vec![
        leaf("Version", Prop::I32(232)),
        Node::new("Properties70", vec![]).with(vec![
            p_f32x3("Lcl Translation", translation),
            p70(
                "Lcl Rotation",
                "Lcl Rotation",
                "",
                "A",
                rotation.iter().map(|&x| Prop::F64(x)).collect(),
            ),
            p_f32x3("Lcl Scaling", [1.0, 1.0, 1.0]),
        ]),
        leaf("Shading", Prop::Bool(true)),
        leaf("Culling", s("CullingOff")),
    ])
}

fn mesh_model_node(id: i64, name: &str) -> Node {
    model_node(id, &fbx_name(name, "Mesh"), "Mesh", [0.0; 3], [0.0; 3])
}

/// A bone: its bind pose as local translation + Euler XYZ rotation (degrees),
/// the form FBX's default rotation order (`eEulerXYZ`) expects.
fn bone_model_node(id: i64, name: &str, local: &[f32; 16]) -> Node {
    model_node(
        id,
        &fbx_name(name, "Bone"),
        "LimbNode",
        [local[12], local[13], local[14]],
        matrix_to_euler_xyz_deg(local),
    )
}

fn material_node(id: i64, name: &str) -> Node {
    Node::new(
        "Material",
        vec![Prop::I64(id), object_name(name, "Material"), s("")],
    )
    .with(vec![
        leaf("Version", Prop::I32(102)),
        leaf("ShadingModel", s("phong")),
        leaf("MultiLayer", Prop::I32(0)),
        Node::new("Properties70", vec![]).with(vec![
            p70(
                "DiffuseColor",
                "Color",
                "",
                "A",
                vec![Prop::F64(0.8), Prop::F64(0.8), Prop::F64(0.8)],
            ),
            p70(
                "DiffuseFactor",
                "double",
                "Number",
                "",
                vec![Prop::F64(1.0)],
            ),
        ]),
    ])
}

// ---------------------------------------------------------------------------
// Writers
// ---------------------------------------------------------------------------

const FBX_VERSION: u32 = 7400;

fn to_ascii(doc: &[Node]) -> String {
    let mut out = String::from("; FBX 7.4.0 project file\n");
    for node in doc {
        ascii_node(&mut out, node, 0);
    }
    out
}

fn ascii_node(out: &mut String, node: &Node, depth: usize) {
    let indent = "\t".repeat(depth);
    if let ([array @ (Prop::I32s(_) | Prop::F32s(_))], true) =
        (node.props.as_slice(), node.children.is_empty())
    {
        let (len, values) = match array {
            Prop::I32s(v) => (v.len(), join(v)),
            Prop::F32s(v) => (v.len(), join(v)),
            _ => unreachable!(),
        };
        let _ = writeln!(
            out,
            "{indent}{}: *{len} {{\n{indent}\ta: {values}\n{indent}}}",
            node.name
        );
        return;
    }
    let _ = write!(out, "{indent}{}: ", node.name);
    for (i, prop) in node.props.iter().enumerate() {
        let text = match prop {
            Prop::Bool(b) => (if *b { "T" } else { "F" }).to_string(),
            Prop::I32(v) => v.to_string(),
            Prop::I64(v) => v.to_string(),
            Prop::F32(v) => v.to_string(),
            Prop::F64(v) => v.to_string(),
            Prop::Str(v) => match v.split_once("\0\x01") {
                Some((name, class)) => format!("\"{class}::{name}\""),
                None => format!("\"{v}\""),
            },
            Prop::I32s(v) => join(v),
            Prop::F32s(v) => join(v),
        };
        if i > 0 {
            out.push_str(if matches!(prop, Prop::Str(_)) {
                ", "
            } else {
                ","
            });
        }
        out.push_str(&text);
    }
    if node.children.is_empty() && !node.props.is_empty() {
        out.push('\n');
        return;
    }
    out.push_str(" {\n");
    for child in &node.children {
        ascii_node(out, child, depth + 1);
    }
    let _ = writeln!(out, "{indent}}}");
}

// Binary FBX 7.4 layout, byte-for-byte the way Blender's exporter writes it
// (io_scene_fbx/encode_bin.py), which Autodesk's FBX SDK reads.
const HEAD_MAGIC: &[u8] = b"Kaydara FBX Binary\x20\x20\x00\x1a\x00";
// A FileId/CreationTime pair the FBX SDK accepts (from Blender).
const FILE_ID: &[u8] = b"\x28\xb3\x2a\xeb\xb6\x24\xcc\xc2\xbf\xc8\xb0\x2a\xa9\x2b\xfc\xf1";
const TIME_ID: &str = "1970-01-01 10:00:00:000";
const FOOT_ID: &[u8] = b"\xfa\xbc\xab\x09\xd0\xc8\xd4\x66\xb1\x76\xfb\x83\x1c\xf7\x26\x7e";
const FOOT_MAGIC: &[u8] = b"\xf8\x5a\x8c\x6a\xde\xf5\xd9\x7e\xec\xe9\x0c\xe3\x75\x8f\x29\x0b";
/// End-of-children marker for FBX < 7500: a node header of zeros.
const SENTINEL: [u8; 13] = [0; 13];
/// Arrays at least this many bytes long are zlib-compressed.
const COMPRESS_FROM: usize = 128;

fn to_binary(doc: &[Node]) -> Vec<u8> {
    let mut nodes: Vec<Node> = doc.to_vec();
    // The binary header carries file id, time and creator at top level.
    let at = nodes
        .iter()
        .position(|n| n.name == "FBXHeaderExtension")
        .map_or(0, |i| i + 1);
    nodes.splice(
        at..at,
        [
            Node::new("FileId", vec![]),
            leaf("CreationTime", s(TIME_ID)),
            leaf("Creator", s("unrealizer")),
        ],
    );

    let mut out = Vec::with_capacity(1 << 16);
    out.extend_from_slice(HEAD_MAGIC);
    out.extend_from_slice(&FBX_VERSION.to_le_bytes());
    let last = nodes.len() - 1;
    for (i, node) in nodes.iter().enumerate() {
        binary_node(&mut out, node, i == last);
    }
    out.extend_from_slice(&SENTINEL);

    out.extend_from_slice(FOOT_ID);
    out.extend_from_slice(&[0; 4]);
    let pad = match out.len() % 16 {
        0 => 16,
        r => 16 - r,
    };
    out.resize(out.len() + pad, 0);
    out.extend_from_slice(&FBX_VERSION.to_le_bytes());
    out.resize(out.len() + 120, 0);
    out.extend_from_slice(FOOT_MAGIC);
    out
}

fn binary_node(out: &mut Vec<u8>, node: &Node, is_last: bool) {
    let start = out.len();
    out.extend_from_slice(&[0; 12]); // end offset, property count, property bytes
    out.push(node.name.len() as u8);
    out.extend_from_slice(node.name.as_bytes());
    let props_start = out.len();
    let mut props = node.props.len();
    if node.name == "FileId" {
        out.push(b'R');
        out.extend_from_slice(&(FILE_ID.len() as u32).to_le_bytes());
        out.extend_from_slice(FILE_ID);
        props = 1;
    }
    for prop in &node.props {
        binary_prop(out, prop);
    }
    let props_len = out.len() - props_start;
    if !node.children.is_empty() {
        let last = node.children.len() - 1;
        for (i, child) in node.children.iter().enumerate() {
            binary_node(out, child, i == last);
        }
        out.extend_from_slice(&SENTINEL);
    } else if props == 0 && !is_last {
        out.extend_from_slice(&SENTINEL);
    }
    let end = out.len() as u32;
    out[start..start + 4].copy_from_slice(&end.to_le_bytes());
    out[start + 4..start + 8].copy_from_slice(&(props as u32).to_le_bytes());
    out[start + 8..start + 12].copy_from_slice(&(props_len as u32).to_le_bytes());
}

fn binary_prop(out: &mut Vec<u8>, prop: &Prop) {
    match prop {
        Prop::Bool(b) => out.extend_from_slice(&[b'C', u8::from(*b)]),
        Prop::I32(v) => {
            out.push(b'I');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::I64(v) => {
            out.push(b'L');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::F32(v) => {
            out.push(b'D');
            out.extend_from_slice(&f64::from(*v).to_le_bytes());
        }
        Prop::F64(v) => {
            out.push(b'D');
            out.extend_from_slice(&v.to_le_bytes());
        }
        Prop::Str(v) => {
            out.push(b'S');
            out.extend_from_slice(&(v.len() as u32).to_le_bytes());
            out.extend_from_slice(v.as_bytes());
        }
        Prop::I32s(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            binary_array(out, b'i', v.len(), raw);
        }
        Prop::F32s(v) => {
            let raw: Vec<u8> = v.iter().flat_map(|x| f64::from(*x).to_le_bytes()).collect();
            binary_array(out, b'd', v.len(), raw);
        }
    }
}

fn binary_array(out: &mut Vec<u8>, kind: u8, count: usize, raw: Vec<u8>) {
    let (encoding, data) = if raw.len() >= COMPRESS_FROM {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        // Writing into a Vec cannot fail.
        let _ = z.write_all(&raw);
        (1u32, z.finish().unwrap_or_default())
    } else {
        (0u32, raw)
    };
    out.push(kind);
    out.extend_from_slice(&(count as u32).to_le_bytes());
    out.extend_from_slice(&encoding.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
}

// ---------------------------------------------------------------------------
// Math & helpers
// ---------------------------------------------------------------------------

/// Euler angles (degrees) for FBX `eEulerXYZ`: `R = Rz(z) * Ry(y) * Rx(x)`.
fn matrix_to_euler_xyz_deg(m: &[f32; 16]) -> [f64; 3] {
    let at = |r: usize, c: usize| f64::from(m[c * 4 + r]);
    let sy = (-at(2, 0)).clamp(-1.0, 1.0);
    let y = sy.asin();
    let (x, z) = if sy.abs() < 0.999_999 {
        (at(2, 1).atan2(at(2, 2)), at(1, 0).atan2(at(0, 0)))
    } else {
        // Gimbal lock: only x - z (or x + z) is defined; put it all on x.
        ((-at(1, 2)).atan2(at(1, 1)), 0.0)
    };
    [x.to_degrees(), y.to_degrees(), z.to_degrees()]
}

fn apply(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|r| m[r] * p[0] + m[4 + r] * p[1] + m[8 + r] * p[2])
}

/// Names go inside `"Class::<name>"`; FBX has no escape for `"`, and the
/// binary form uses `\0\x01` as the name/class separator.
fn fbx_name(name: &str, fallback: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| if c == '"' || c.is_control() { '_' } else { c })
        .collect();
    if n.is_empty() {
        fallback.to_string()
    } else {
        n
    }
}

fn join<T: std::fmt::Display>(data: &[T]) -> String {
    let mut buf = String::new();
    for (i, v) in data.iter().enumerate() {
        if i > 0 {
            buf.push(',');
        }
        let _ = write!(buf, "{v}");
    }
    buf
}

fn vert(mesh: &IrSkeletalMesh, idx: u32) -> Result<&crate::ir::IrVertex> {
    mesh.vertices
        .get(idx as usize)
        .ok_or_else(|| ParseError::InvalidData {
            offset: 0,
            message: format!(
                "mesh index {idx} out of range ({} vertices)",
                mesh.vertices.len()
            ),
        })
}

/// Unreal (cm, Z-up, left-handed) -> FBX (cm, Y-up, right-handed): swap Y/Z.
fn transform_position(p: &[f32; 3]) -> [f32; 3] {
    [p[0], p[2], p[1]]
}

fn transform_normal(n: &[f32; 3]) -> [f32; 3] {
    [n[0], n[2], n[1]]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{IrBone, IrInfluence, IrMeshSection, IrSkeleton, IrVertex};

    fn static_mesh() -> IrSkeletalMesh {
        let mut mesh = IrSkeletalMesh::new("Quad");
        // A unit quad: 4 vertices, 6 indices, one section.
        for (p, uv) in [
            ([0.0, 0.0, 0.0], [0.0, 0.0]),
            ([100.0, 0.0, 0.0], [1.0, 0.0]),
            ([100.0, 100.0, 0.0], [1.0, 1.0]),
            ([0.0, 100.0, 0.0], [0.0, 1.0]),
        ] {
            let mut v = IrVertex::new(p, uv);
            v.normal = [0.0, 0.0, 1.0];
            mesh.add_vertex(v);
        }
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 6,
        });
        mesh.materials.push(crate::ir::IrMeshMaterial {
            poly_flags: 0,
            texture_ref: 0,
            skin_index: 0,
        });
        mesh
    }

    fn skinned_mesh() -> IrSkeletalMesh {
        let mut mesh = static_mesh();
        let mut skeleton = IrSkeleton::new();
        skeleton.add_bone(IrBone::new("root", -1));
        let mut child = IrBone::new("Bip01 L Thigh", 0);
        child.bind_translation = [10.0, 0.0, 50.0];
        skeleton.add_bone(child);
        mesh.skeleton = skeleton;
        mesh.vertices[0].influences = vec![IrInfluence {
            bone: 0,
            weight: 1.0,
        }];
        mesh.vertices[1].influences = vec![IrInfluence {
            bone: 1,
            weight: 1.0,
        }];
        mesh
    }

    /// The text between `a: ` and the next newline after `marker`.
    fn array_after<'a>(fbx: &'a str, marker: &str) -> &'a str {
        let at = fbx.find(marker).expect(marker);
        let rest = &fbx[at..];
        let a = rest.find("\ta: ").unwrap() + 4; // array rows are tab-indented `a: `
        rest[a..].lines().next().unwrap()
    }

    #[test]
    fn exports_static_mesh_fbx() {
        let mesh = static_mesh();
        let fbx = export_mesh(&mesh).expect("export");
        assert!(fbx.starts_with("; FBX 7.4.0 project file"));
        assert!(fbx.contains("\"Mesh\""));
        assert!(fbx.contains("PolygonVertexIndex"));
        assert!(fbx.contains("LayerElementNormal"));
        assert!(fbx.contains("LayerElementUV"));
        assert!(!fbx.contains("\"Skin\""));
        assert!(fbx.contains("\"Geometry::Quad\", \"Mesh\""));
        assert!(fbx.contains("Model::Quad"));
    }

    #[test]
    fn positions_stay_in_unreal_centimetres() {
        let fbx = export_mesh(&static_mesh()).expect("export");
        // (100, 100, 0) cm, Z-up -> (100, 0, 100) Y-up; UnitScaleFactor 1 = cm.
        assert_eq!(
            array_after(&fbx, "Vertices:"),
            "0,0,0,100,0,0,100,0,100,0,0,100"
        );
        assert!(fbx.contains("\"UnitScaleFactor\", \"double\", \"Number\", \"\",1\n"));
    }

    #[test]
    fn exports_skinned_mesh_with_bone_names_and_bind_pose() {
        let fbx = export_mesh(&skinned_mesh()).expect("export");
        assert!(fbx.contains("\"Model::root\", \"LimbNode\""));
        assert!(fbx.contains("\"Model::Bip01 L Thigh\", \"LimbNode\""));
        assert!(fbx.contains("\"SubDeformer::Bip01 L Thigh\", \"Cluster\""));
        assert!(fbx.contains("\"Pose::BindPose\", \"BindPose\""));
        assert!(fbx.contains("NbPoseNodes: 3"));
        assert!(fbx.contains("TypeFlags: \"Skeleton\""));
        // Child bone sits at (10, 50, 0) cm in FBX space (Y/Z swapped).
        assert!(fbx.contains("\"Lcl Translation\", \"\", \"A\",10,50,0\n"));
        let link = array_after(&fbx, "\"SubDeformer::Bip01 L Thigh\"");
        assert_eq!(link, "1", "the thigh moves vertex 1 only");
        let tl = fbx.rfind("TransformLink").unwrap();
        assert!(array_after(&fbx[tl..], "TransformLink").ends_with("10,50,0,1"));
        // `Transform` is the inverse bind matrix: Transform * TransformLink = I.
        let parse = |t: &str| -> [f32; 16] {
            let v: Vec<f32> = t.split(',').map(|x| x.parse().unwrap()).collect();
            v.try_into().unwrap()
        };
        let at = fbx.find("\"SubDeformer::Bip01 L Thigh\"").unwrap();
        let t = parse(array_after(&fbx[at..], "Transform:"));
        let l = parse(array_after(&fbx[at..], "TransformLink"));
        let product = mat4_mul(t, l);
        assert!(
            product
                .iter()
                .zip(IDENTITY)
                .all(|(a, b)| (a - b).abs() < 1e-5),
            "{product:?}"
        );
    }

    #[test]
    fn skin_links_point_the_right_way() {
        let fbx = export_mesh(&skinned_mesh()).expect("export");
        // ids: mesh 1, geometry 2, bones 3-4, attrs 5-6, skin 7, clusters 8-9.
        for line in [
            "C: \"OO\",7,2", // skin -> geometry
            "C: \"OO\",8,7", // cluster -> skin
            "C: \"OO\",3,8", // bone -> cluster
            "C: \"OO\",4,3", // child bone -> parent bone
            "C: \"OO\",5,3", // node attribute -> bone
        ] {
            assert!(fbx.contains(line), "missing {line}");
        }
        assert!(
            !fbx.contains("C: \"OO\",1,7"),
            "mesh model must not link to the skin"
        );
    }

    #[test]
    fn keeps_every_influence_and_merges_duplicates() {
        let mut mesh = skinned_mesh();
        let mut skeleton = IrSkeleton::new();
        for i in 0..6 {
            skeleton.add_bone(IrBone::new(format!("b{i}"), i - 1));
        }
        mesh.skeleton = skeleton;
        mesh.vertices[2].influences = [
            (0, 0.3),
            (1, 0.2),
            (2, 0.2),
            (3, 0.1),
            (4, 0.1),
            (5, 0.05),
            (5, 0.05),
        ]
        .iter()
        .map(|&(bone, weight)| IrInfluence { bone, weight })
        .collect();
        let fbx = export_mesh(&mesh).expect("export");
        // Six bones carry vertex 2; b5's two entries merge into one 0.1.
        for b in 0..6 {
            let idx = array_after(&fbx, &format!("\"SubDeformer::b{b}\""));
            assert!(
                idx.split(',').any(|i| i == "2"),
                "b{b} lost vertex 2: {idx}"
            );
        }
        let at = fbx.find("\"SubDeformer::b5\"").unwrap();
        assert_eq!(array_after(&fbx[at..], "Weights"), "0.1");
    }

    #[test]
    fn euler_xyz_rebuilds_the_rotation() {
        let euler_to_matrix = |e: [f64; 3]| {
            let [x, y, z] = e.map(f64::to_radians);
            let (sx, cx, sy, cy, sz, cz) = (x.sin(), x.cos(), y.sin(), y.cos(), z.sin(), z.cos());
            // Rz * Ry * Rx, row-major.
            [
                [cz * cy, cz * sy * sx - sz * cx, cz * sy * cx + sz * sx],
                [sz * cy, sz * sy * sx + cz * cx, sz * sy * cx - cz * sx],
                [-sy, cy * sx, cy * cx],
            ]
        };
        for q in [
            [0.0, 0.0, 0.0, 1.0],
            [0.3, -0.2, 0.5, 0.787_4],
            [
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
                0.0,
                std::f32::consts::FRAC_1_SQRT_2,
            ], // y = 90: gimbal lock
            [-0.6, 0.1, 0.2, 0.765_5],
        ] {
            let n = q.iter().map(|v: &f32| v * v).sum::<f32>().sqrt();
            let m = quat_to_matrix(q.map(|v| v / n));
            let back = euler_to_matrix(matrix_to_euler_xyz_deg(&m));
            for r in 0..3 {
                for c in 0..3 {
                    let want = f64::from(m[c * 4 + r]);
                    assert!(
                        (back[r][c] - want).abs() < 1e-5,
                        "{q:?} [{r}][{c}] {} vs {want}",
                        back[r][c]
                    );
                }
            }
        }
    }

    /// A node read back from binary FBX: name, flattened property text, children.
    #[derive(Debug, PartialEq)]
    struct Read {
        name: String,
        props: Vec<String>,
        children: Vec<Read>,
    }

    /// Minimal binary FBX 7.4 reader: checks every end offset and inflates arrays.
    fn read_binary(buf: &[u8]) -> Vec<Read> {
        fn u32_at(b: &[u8], at: usize) -> usize {
            u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as usize
        }
        fn node(b: &[u8], at: &mut usize) -> Option<Read> {
            let end = u32_at(b, *at);
            let count = u32_at(b, *at + 4);
            let props_len = u32_at(b, *at + 8);
            if end == 0 {
                *at += 13;
                return None;
            }
            let name_len = b[*at + 12] as usize;
            let name = String::from_utf8(b[*at + 13..*at + 13 + name_len].to_vec()).unwrap();
            *at += 13 + name_len;
            let props_start = *at;
            let mut props = Vec::new();
            for _ in 0..count {
                let kind = b[*at];
                *at += 1;
                let text = match kind {
                    b'C' => {
                        *at += 1;
                        (if b[*at - 1] != 0 { "T" } else { "F" }).to_string()
                    }
                    b'I' => {
                        *at += 4;
                        i32::from_le_bytes(b[*at - 4..*at].try_into().unwrap()).to_string()
                    }
                    b'L' => {
                        *at += 8;
                        i64::from_le_bytes(b[*at - 8..*at].try_into().unwrap()).to_string()
                    }
                    b'D' => {
                        *at += 8;
                        (f64::from_le_bytes(b[*at - 8..*at].try_into().unwrap()) as f32).to_string()
                    }
                    b'S' | b'R' => {
                        let n = u32_at(b, *at);
                        *at += 4 + n;
                        let v = String::from_utf8_lossy(&b[*at - n..*at]).into_owned();
                        match v.split_once("\0\x01") {
                            Some((name, class)) => format!("\"{class}::{name}\""),
                            None => format!("\"{v}\""),
                        }
                    }
                    b'i' | b'd' => {
                        let (n, enc, len) =
                            (u32_at(b, *at), u32_at(b, *at + 4), u32_at(b, *at + 8));
                        *at += 12 + len;
                        let raw = &b[*at - len..*at];
                        let data = if enc == 1 {
                            let mut v = Vec::new();
                            std::io::Read::read_to_end(
                                &mut flate2::read::ZlibDecoder::new(raw),
                                &mut v,
                            )
                            .unwrap();
                            v
                        } else {
                            raw.to_vec()
                        };
                        let vals: Vec<String> = if kind == b'i' {
                            data.chunks(4)
                                .map(|c| i32::from_le_bytes(c.try_into().unwrap()).to_string())
                                .collect()
                        } else {
                            data.chunks(8)
                                .map(|c| {
                                    (f64::from_le_bytes(c.try_into().unwrap()) as f32).to_string()
                                })
                                .collect()
                        };
                        assert_eq!(vals.len(), n);
                        vals.join(",")
                    }
                    other => panic!("unknown property type {other}"),
                };
                props.push(text);
            }
            assert_eq!(*at - props_start, props_len, "{name} property bytes");
            let mut children = Vec::new();
            while *at < end {
                if let Some(child) = node(b, at) {
                    children.push(child);
                }
            }
            assert_eq!(*at, end, "{name} end offset");
            Some(Read {
                name,
                props,
                children,
            })
        }
        assert!(buf.starts_with(HEAD_MAGIC));
        assert!(buf.ends_with(FOOT_MAGIC));
        let mut at = HEAD_MAGIC.len() + 4;
        let mut out = Vec::new();
        while let Some(n) = node(buf, &mut at) {
            out.push(n);
        }
        assert_eq!(
            &buf[at..at + 16],
            FOOT_ID,
            "footer follows the top-level null record"
        );
        out
    }

    /// The same view of an in-memory node, formatted like `read_binary`.
    fn as_read(n: &Node) -> Read {
        let props = n
            .props
            .iter()
            .map(|p| match p {
                Prop::Bool(b) => (if *b { "T" } else { "F" }).to_string(),
                Prop::I32(v) => v.to_string(),
                Prop::I64(v) => v.to_string(),
                Prop::F32(v) => v.to_string(),
                Prop::F64(v) => (*v as f32).to_string(),
                Prop::Str(v) => match v.split_once("\0\x01") {
                    Some((name, class)) => format!("\"{class}::{name}\""),
                    None => format!("\"{v}\""),
                },
                Prop::I32s(v) => join(v),
                Prop::F32s(v) => join(v),
            })
            .collect();
        Read {
            name: n.name.to_string(),
            props,
            children: n.children.iter().map(as_read).collect(),
        }
    }

    #[test]
    fn binary_round_trips_the_document() {
        for mesh in [static_mesh(), skinned_mesh()] {
            let doc = mesh_document(&mesh).expect("doc");
            let back = read_binary(&export_mesh_as(&mesh, FbxFormat::Binary).expect("binary"));
            let names: Vec<&str> = back.iter().map(|n| n.name.as_str()).collect();
            assert_eq!(
                &names[..4],
                ["FBXHeaderExtension", "FileId", "CreationTime", "Creator"]
            );
            let rest: Vec<Read> = doc.iter().skip(1).map(as_read).collect();
            assert_eq!(back[4..], rest[..], "binary body matches the node tree");
        }
    }

    #[test]
    fn binary_keeps_every_weight() {
        let mut mesh = skinned_mesh();
        mesh.vertices[2].influences = (0..2)
            .map(|bone| IrInfluence { bone, weight: 0.5 })
            .collect();
        let back = read_binary(&export_mesh_as(&mesh, FbxFormat::Binary).expect("binary"));
        let objects = back.iter().find(|n| n.name == "Objects").unwrap();
        let thigh = objects
            .children
            .iter()
            .find(|n| {
                n.props
                    .get(1)
                    .is_some_and(|p| p == "\"SubDeformer::Bip01 L Thigh\"")
            })
            .expect("thigh cluster");
        let field = |name: &str| {
            &thigh
                .children
                .iter()
                .find(|c| c.name == name)
                .unwrap()
                .props[0]
        };
        assert_eq!(field("Indexes"), "1,2");
        assert_eq!(field("Weights"), "1,0.5");
    }

    #[test]
    fn polygon_indices_negate_last_vertex() {
        let mesh = static_mesh();
        let fbx = export_mesh(&mesh).expect("export");
        // Triangle 0: last index 2 -> -(2+1) = -3; triangle 1: 3 -> -4.
        assert!(fbx.contains("a: 0,1,-3,0,2,-4"));
    }
}
