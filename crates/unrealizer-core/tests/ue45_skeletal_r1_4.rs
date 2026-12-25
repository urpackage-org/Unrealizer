// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Integration tests for M2.2 (R1.4): Uncooked UE4.13+/UE5 `SoftVertices`
//! skeletal meshes, UE5.4+ class serialization control, pre-4.22 material
//! slots, glTF/FBX export parity, and local sample regression checks.

use std::path::Path;
use std::sync::Mutex;

use unrealizer_core::assets::common::export_class_name;
use unrealizer_core::assets::ue45::props::{
    skip_class_serialization_control, skip_object_guid, Ctx,
};
use unrealizer_core::assets::ue45::skeletal_mesh::read_skeletal_mesh;
use unrealizer_core::assets::ue45::skeleton::read_skeleton;
use unrealizer_core::binary::{BinaryReader, BinaryWriter};
use unrealizer_core::export::fbx::{export_mesh as export_fbx_ascii, export_mesh_as, FbxFormat};
use unrealizer_core::export::gltf::export_mesh as export_gltf_mesh;
use unrealizer_core::ir::IrSkeletalMesh;
use unrealizer_core::package::primitives::{write_fstring_fixed, FGuid};
use unrealizer_core::package::ue_version::{default_version, set_default, ue, UeVersion};
use unrealizer_core::package::{
    CustomVersion, EngineGeneration, ExportEntry, ImportEntry, NameTableEntry, ObjectRef, Package,
    PackageHeader, PACKAGE_FILE_TAG,
};

static UE_VER_LOCK: Mutex<()> = Mutex::new(());

const SKEL_GUID: FGuid = FGuid {
    a: 0xD78A_4A00,
    b: 0xE858_4697,
    c: 0xBAA8_19B5,
    d: 0x487D_46B4,
};
const EDITOR_GUID: FGuid = FGuid {
    a: 0xE4B0_68ED,
    b: 0xF494_42E9,
    c: 0xA231_DA0B,
    d: 0x2E46_BB41,
};
const CORE_GUID: FGuid = FGuid {
    a: 0x375E_C13C,
    b: 0x06E4_48FB,
    c: 0xB500_84F0,
    d: 0x262A_717E,
};
const RENDER_GUID: FGuid = FGuid {
    a: 0x12F8_8B9F,
    b: 0x8875_4AFC,
    c: 0xA67C_D90C,
    d: 0x383A_BD29,
};
const RECOMPUTE_GUID: FGuid = FGuid {
    a: 0x5579_F886,
    b: 0x933A_4C1F,
    c: 0x83BA_087B,
    d: 0x6361_B92F,
};
const ANIM_GUID: FGuid = FGuid {
    a: 0xAF43_A65D,
    b: 0x7FD3_4947,
    c: 0x9873_3E8E,
    d: 0xD9C1_BB05,
};
const OVERLAP_GUID: FGuid = FGuid {
    a: 0x612F_BE52,
    b: 0xDA53_400B,
    c: 0x910D_4F91,
    d: 0x9FB1_857C,
};
const RELEASE_GUID: FGuid = FGuid {
    a: 0x9C54_D522,
    b: 0xA826_4FBE,
    c: 0x9421_0746,
    d: 0x61B4_82D0,
};
const FORTNITE_GUID: FGuid = FGuid {
    a: 0x601D_1886,
    b: 0xAC64_4F84,
    c: 0xAA16_D3DE,
    d: 0x0DEA_C7D6,
};
const UE5_MAIN_GUID: FGuid = FGuid {
    a: 0x697D_D581,
    b: 0xE64F_41AB,
    c: 0xAA4A_51EC,
    d: 0xBEB7_B628,
};
const UE5_REL_GUID: FGuid = FGuid {
    a: 0xD89B_5E42,
    b: 0x24BD_4D46,
    c: 0x8412_ACA8,
    d: 0xDF64_1779,
};

fn cv(key: FGuid, version: i32) -> CustomVersion {
    CustomVersion { key, version }
}

fn write_fname(w: &mut BinaryWriter, idx: i32) {
    w.write_i32(idx);
    w.write_i32(0);
}

fn assert_valid_mesh_invariants(mesh: &IrSkeletalMesh, label: &str) {
    assert!(!mesh.vertices.is_empty(), "{label}: empty vertices");
    assert!(!mesh.indices.is_empty(), "{label}: empty indices");
    assert_eq!(mesh.indices.len() % 3, 0, "{label}: non-tri indices");
    assert!(!mesh.skeleton.bones.is_empty(), "{label}: empty skeleton");
    assert!(!mesh.sections.is_empty(), "{label}: empty sections");
    let vlen = mesh.vertices.len();
    let blen = mesh.skeleton.bones.len() as u32;
    assert!(
        mesh.indices.iter().all(|&i| (i as usize) < vlen),
        "{label}: index out of bounds"
    );
    for s in &mesh.sections {
        assert!(s.index_count > 0, "{label}: zero-index section");
        let end = s.first_index as usize + s.index_count as usize;
        assert!(
            end <= mesh.indices.len(),
            "{label}: section range out of bounds"
        );
    }
    for (vi, v) in mesh.vertices.iter().enumerate() {
        assert!(
            v.position.iter().all(|c| c.is_finite()),
            "{label}: non-finite pos at {vi}"
        );
        assert!(
            v.normal.iter().all(|c| c.is_finite()),
            "{label}: non-finite normal at {vi}"
        );
        assert!(
            v.uv.iter().all(|c| c.is_finite()),
            "{label}: non-finite uv at {vi}"
        );
        if !v.influences.is_empty() {
            let mut sum = 0.0f32;
            for inf in &v.influences {
                assert!(
                    inf.bone < blen,
                    "{label}: bone {} >= {blen} at vert {vi}",
                    inf.bone
                );
                assert!(
                    inf.weight.is_finite() && inf.weight >= 0.0,
                    "{label}: bad weight {} at vert {vi}",
                    inf.weight
                );
                sum += inf.weight;
            }
            assert!(
                (sum - 1.0).abs() < 0.01,
                "{label}: weight sum {sum} at vert {vi}"
            );
        }
    }
}

fn assert_exports_gltf_and_fbx(mesh: &IrSkeletalMesh, label: &str) {
    let doc = export_gltf_mesh(mesh, "mesh.bin").expect("export glTF");
    assert!(!doc.bin.is_empty(), "{label}: empty glTF bin");
    let json: serde_json::Value = serde_json::from_str(&doc.json).expect("valid glTF JSON");
    assert!(
        json["asset"]["version"].is_string(),
        "{label}: asset.version"
    );
    assert!(
        !json["meshes"].as_array().unwrap().is_empty(),
        "{label}: glTF meshes"
    );
    let prim = &json["meshes"][0]["primitives"][0];
    assert!(
        prim["attributes"]["POSITION"].is_u64(),
        "{label}: glTF POSITION"
    );
    assert!(
        prim["attributes"]["JOINTS_0"].is_u64() && prim["attributes"]["WEIGHTS_0"].is_u64(),
        "{label}: glTF JOINTS_0/WEIGHTS_0"
    );
    let fbx = export_mesh_as(mesh, FbxFormat::Binary).expect("export FBX");
    assert!(
        fbx.starts_with(b"Kaydara FBX Binary  \0"),
        "{label}: invalid binary FBX header"
    );
    assert!(fbx.len() > 128, "{label}: FBX too small");
}

fn open_skeletal(path: &Path) -> IrSkeletalMesh {
    let (pkg, data) =
        Package::open(path).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    let exp = pkg
        .exports
        .iter()
        .find(|e| export_class_name(&pkg, e) == "SkeletalMesh")
        .unwrap_or_else(|| panic!("no SkeletalMesh export in {}", path.display()));
    let ubulk = std::fs::read(path.with_extension("ubulk")).ok();
    read_skeletal_mesh(&pkg, exp, &data, ubulk.as_deref())
        .unwrap_or_else(|e| panic!("read SkeletalMesh {}: {e}", path.display()))
}

fn make_synthetic_pkg(
    names: &[&str],
    exports: Vec<(&str, &str, Vec<u8>)>,
    ue4: i32,
    ue5: i32,
    package_flags: u32,
    custom_versions: Vec<CustomVersion>,
) -> (Package, Vec<u8>) {
    let mut name_list: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
    let mut imports = Vec::new();
    let mut export_entries = Vec::new();
    let mut blob = Vec::new();

    for (class_name, obj_name, payload) in exports {
        if !name_list.iter().any(|n| n == class_name) {
            name_list.push(class_name.to_string());
        }
        let imp_idx = imports.len() as u32;
        imports.push(ImportEntry {
            class_package: "/Script/CoreUObject".into(),
            class_name: "Class".into(),
            outer: ObjectRef::Null,
            object_name: class_name.to_string(),
        });
        let serial_offset = blob.len() as i64;
        let serial_size = payload.len() as i64;
        blob.extend_from_slice(&payload);
        export_entries.push(ExportEntry {
            class: ObjectRef::Import(imp_idx),
            super_field: ObjectRef::Null,
            archetype: ObjectRef::Null,
            outer: ObjectRef::Null,
            object_name: obj_name.to_string(),
            flags: 0,
            serial_size,
            serial_offset,
        });
    }

    let pkg = Package {
        header: PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: if ue5 > 0 {
                EngineGeneration::Ue5
            } else {
                EngineGeneration::Ue4
            },
            version: if ue5 > 0 { ue5 } else { ue4 },
            licensee_version: 0,
            legacy_file_version: if ue5 >= 1016 {
                -9
            } else if ue5 > 0 {
                -8
            } else {
                -7
            },
            file_version_ue4: ue4,
            file_version_ue5: ue5,
            total_header_size: 0,
            custom_versions,
            folder_name: String::new(),
            package_flags,
            name_count: name_list.len() as i32,
            name_offset: 0,
            export_count: export_entries.len() as i32,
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
            unversioned: false,
            soft_object_path_count: 0,
        },
        names: name_list
            .into_iter()
            .map(|n| NameTableEntry {
                name: n,
                flags: 0,
                non_case_preserving_hash: 0,
                case_preserving_hash: 0,
            })
            .collect(),
        imports,
        exports: export_entries,
        reverse_bytes: false,
        source_dir: None,
    };
    (pkg, blob)
}

fn write_ref_skeleton(w: &mut BinaryWriter, bone_names: &[i32], editor_names: &[&str], lwc: bool) {
    w.write_i32(bone_names.len() as i32);
    for (i, &name_idx) in bone_names.iter().enumerate() {
        write_fname(w, name_idx);
        w.write_i32(if i == 0 { -1 } else { 0 });
        if let Some(ed_name) = editor_names.get(i) {
            write_fstring_fixed(w, ed_name);
        }
    }
    w.write_i32(bone_names.len() as i32);
    for i in 0..bone_names.len() {
        let tx = i as f64 * 10.0;
        let vals = [0.0, 0.0, 0.0, 1.0, tx, 0.0, 0.0, 1.0, 1.0, 1.0];
        for v in vals {
            if lwc {
                w.write_f64(v);
            } else {
                w.write_f32(v as f32);
            }
        }
    }
    w.write_i32(0); // FinalNameToIndexMap
}

#[derive(Clone, Copy)]
struct SoftVertFormat {
    high_prec_normals: bool,
    max_infl: usize,
    bone16: bool,
    weight16: bool,
}

fn write_soft_vertex(
    w: &mut BinaryWriter,
    pos: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    fmt: SoftVertFormat,
    influences: &[(u16, u16)],
) {
    for c in pos {
        w.write_f32(c);
    }
    if fmt.high_prec_normals {
        for c in [1.0f32, 0.0, 0.0, 0.0, 1.0, 0.0] {
            w.write_f32(c);
        }
        for c in [normal[0], normal[1], normal[2], 1.0] {
            w.write_f32(c);
        }
    } else {
        // 3 * FPackedNormal (TangentX, TangentY, TangentZ) pre-4.20: u8 = round(c * 127.5 + 128)
        w.write_bytes(&[255, 128, 128, 128]);
        w.write_bytes(&[128, 255, 128, 128]);
        let enc = |c: f32| -> u8 { (c.clamp(-1.0, 1.0) * 127.5 + 128.0).round() as u8 };
        w.write_bytes(&[enc(normal[0]), enc(normal[1]), enc(normal[2]), 255]);
    }
    w.write_f32(uv[0]);
    w.write_f32(uv[1]);
    for _ in 0..6 {
        w.write_f32(0.0); // UVs[1..4]
    }
    w.write_bytes(&[255, 255, 255, 255]); // FColor
    for i in 0..fmt.max_infl {
        let bone = influences.get(i).map_or(0, |x| x.0);
        if fmt.bone16 {
            w.write_u16(bone);
        } else {
            w.write_u8(bone as u8);
        }
    }
    for i in 0..fmt.max_infl {
        let wt = influences.get(i).map_or(0, |x| x.1);
        if fmt.weight16 {
            w.write_u16(wt);
        } else {
            w.write_u8(wt as u8);
        }
    }
}

// ------------------------------------------------------------ Real Local Assets

#[test]
fn real_local_ue57_female_common_skeletal_mesh_and_skeleton() {
    let Some(mesh_path) = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        "ue5/female_common.uasset",
    ) else {
        return;
    };
    let Some(skel_path) = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        "ue5/female_common_Skeleton.uasset",
    ) else {
        return;
    };

    // Verify female_common.uasset is genuinely uncooked UE5.7 with unstripped editor data.
    let (mpkg, mdata) = Package::open(&mesh_path).unwrap();
    let mctx = Ctx::new(&mpkg).unwrap();
    assert_eq!(
        mpkg.header.package_flags, 0,
        "female_common.uasset must be uncooked (package_flags == 0)"
    );
    assert!(
        mctx.editor_data(),
        "female_common.uasset must retain editor data"
    );
    let mexp = mpkg
        .exports
        .iter()
        .find(|e| export_class_name(&mpkg, e) == "SkeletalMesh")
        .unwrap();
    let mut mr = BinaryReader::new(&mdata);
    mr.seek(mexp.serial_offset as u64);
    skip_class_serialization_control(&mut mr, &mctx).unwrap();
    mctx.read_object_props(&mut mr, "SkeletalMesh").unwrap();
    skip_object_guid(&mut mr).unwrap();
    let mesh_strip = mr.read_bytes(2).unwrap();
    assert_eq!(
        mesh_strip[0] & 1,
        0,
        "female_common.uasset outer FStripDataFlags must not strip editor data"
    );

    let mesh = open_skeletal(&mesh_path);
    assert_eq!(mesh.vertices.len(), 1368);
    assert_eq!(mesh.indices.len(), 1980 * 3);
    assert_eq!(mesh.skeleton.bones.len(), 54);
    assert_eq!(mesh.sections.len(), 1);
    assert_eq!(mesh.materials.len(), 1);
    assert!(
        mesh.vertices.iter().all(|v| !v.influences.is_empty()),
        "female_common should have skin weights on all vertices"
    );
    assert_valid_mesh_invariants(&mesh, "female_common");
    assert_exports_gltf_and_fbx(&mesh, "female_common");

    let (spkg, sdata) = Package::open(&skel_path).unwrap();
    let sexp = spkg
        .exports
        .iter()
        .find(|e| export_class_name(&spkg, e) == "Skeleton")
        .unwrap();
    let skel = read_skeleton(&spkg, sexp, &sdata).unwrap();
    assert_eq!(skel.bones.len(), 54);
    assert_eq!(skel.bones[0].name, mesh.skeleton.bones[0].name);
    assert_eq!(skel.bones[53].name, mesh.skeleton.bones[53].name);
}

struct UeVersionGuard(Option<UeVersion>);

impl UeVersionGuard {
    fn set(ver: Option<UeVersion>) -> Self {
        let prev = default_version();
        set_default(ver);
        Self(prev)
    }
}

impl Drop for UeVersionGuard {
    fn drop(&mut self) {
        set_default(self.0);
    }
}

#[test]
fn real_local_ue418_cooked_codevein_regression() {
    let _g = UE_VER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _ver = UeVersionGuard::set(Some(ue(4, 18)));
    let Some(p) = unrealizer_core::test_support::test_asset(
        env!("CARGO_MANIFEST_DIR"),
        "ue4/cooked/CodeVein/SK_Inner_Female1.uasset",
    ) else {
        return;
    };
    let mesh = open_skeletal(&p);
    assert_eq!(mesh.vertices.len(), 18843);
    assert_eq!(mesh.indices.len(), 27679 * 3);
    assert_eq!(mesh.skeleton.bones.len(), 81);
    assert_valid_mesh_invariants(&mesh, "CodeVein");
}

// ------------------------------------------------------------ Synthetic Fixtures

#[test]
fn synthetic_presplit_sv5_ue415_uncooked_with_and_without_render_vb() {
    let names = ["None", "Root", "Child", "MatSlot", "MatImp"];
    let cvs = vec![
        cv(SKEL_GUID, 5),
        cv(EDITOR_GUID, 9),
        cv(CORE_GUID, 0),
        cv(RENDER_GUID, 12),
        cv(RECOMPUTE_GUID, 1),
    ];

    let build_base = |include_render_vb: bool, stripped_vb: bool| -> Vec<u8> {
        let mut w = BinaryWriter::new();
        write_fname(&mut w, 0); // props: None
        w.write_i32(0); // ObjectGuid absent
        w.write_bytes(&[0, 0]); // outer FStripDataFlags (editor present)
        for _ in 0..7 {
            w.write_f32(10.0); // ImportedBounds
        }
        // 1 material (UE4.15 uncooked: ImportedMaterialSlotName without bool32!)
        w.write_i32(1);
        w.write_i32(0); // MaterialInterface
        write_fname(&mut w, 3); // MaterialSlotName
        write_fname(&mut w, 4); // ImportedMaterialSlotName (unconditional)
        w.write_bytes(&[0u8; 24]); // FMeshUVChannelInfo

        write_ref_skeleton(&mut w, &[1, 2], &["Root", "Child"], false);

        // sv = 5 < 12 -> NumLODs = 1
        w.write_i32(1);
        w.write_bytes(&[0, 0]); // LOD0 FStripDataFlags
                                // 1 section
        w.write_i32(1);
        w.write_bytes(&[0, 0]); // sstrip
        w.write_i16(0); // material
        w.write_i32(0); // BaseIndex
        w.write_i32(1); // NumTriangles
        w.write_u8(0); // TriangleSorting
        w.write_i32(0); // bLegacyClothingSection (sv < 15)
        w.write_i16(-1); // CorrespondClothSectionIndex (sv < 14)
        w.write_u8(0); // bEnableClothLOD
        w.write_i32(0); // bRecomputeTangent
        w.write_i32(1); // bCastShadow
        w.write_u32(0); // BaseVertexIndex
                        // SoftVertices (3 verts, 76B each)
        w.write_i32(3);
        let verts = [
            ([0.0, 0.0, 0.0], [0.0, 0.0]),
            ([10.0, 0.0, 0.0], [1.0, 0.0]),
            ([0.0, 10.0, 0.0], [0.0, 1.0]),
        ];
        for (p, uv) in verts {
            write_soft_vertex(
                &mut w,
                p,
                [0.0, 0.0, 1.0],
                uv,
                SoftVertFormat {
                    high_prec_normals: false,
                    max_infl: 8,
                    bone16: false,
                    weight16: false,
                },
                &[(0, 153), (1, 102)],
            );
        }
        w.write_i32(2); // BoneMap: [0, 1]
        w.write_u16(0);
        w.write_u16(1);
        w.write_i32(3); // SaveNumVertices
        w.write_i32(2); // MaxBoneInfluences
        w.write_i32(0); // ClothMappingData
        w.write_i32(0); // PhysicalMeshVertices
        w.write_i32(0); // PhysicalMeshNormals
        w.write_i16(-1); // CorrespondClothAssetIndex
        w.write_bytes(&[0u8; 2]); // ClothAssetSubmeshIndex (sv < 8)

        // FMultisizeIndexContainer (u16, 3 indices)
        w.write_u8(2);
        w.write_i32(2);
        w.write_i32(3);
        w.write_u16(0);
        w.write_u16(1);
        w.write_u16(2);

        // ActiveBoneIndices
        w.write_i32(2);
        w.write_u16(0);
        w.write_u16(1);
        w.write_i32(0); // Size
        w.write_i32(3); // NumVertices
        w.write_i32(2); // RequiredBones
        w.write_u16(0);
        w.write_u16(1);
        // RawPointIndices (FByteBulkData flags = 0x10 unused, 0 elems, 0 size, 0 offset)
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i64(0);
        w.write_i32(0); // MeshToImportVertexMap
        w.write_i32(-1); // MaxImportVertex
        w.write_i32(1); // NumTexCoords

        if include_render_vb {
            if stripped_vb {
                w.write_bytes(&[2, 0]); // audio/visual stripped -> fallback to SoftVertices!
            } else {
                w.write_bytes(&[0, 0]); // FSkeletalMeshVertexBuffer strip
                w.write_i32(1); // uv_sets
                w.write_i32(1); // full_uvs = true
                w.write_i32(1); // extra = true (8 infl, sv < 7)
                for _ in 0..6 {
                    w.write_f32(0.0); // MeshExtension + MeshOrigin
                }
                // bulk_array: 3 verts x (8 + 16 + 12 + 8 = 44B)
                w.write_i32(44);
                w.write_i32(3);
                for (p, uv) in verts {
                    w.write_bytes(&[255, 128, 128, 128]);
                    w.write_bytes(&[128, 128, 255, 255]); // TangentZ
                    w.write_bytes(&[0, 1, 0, 0, 0, 0, 0, 0]);
                    w.write_bytes(&[153, 102, 0, 0, 0, 0, 0, 0]);
                    for c in p {
                        w.write_f32(c);
                    }
                    w.write_f32(uv[0]);
                    w.write_f32(uv[1]);
                }
            }
        }
        w.into_bytes()
    };

    for (include_vb, stripped_vb) in [(true, false), (true, true), (false, false)] {
        let payload = build_base(include_vb, stripped_vb);
        let (pkg, data) = make_synthetic_pkg(
            &names,
            vec![("SkeletalMesh", "PreSplitMesh", payload)],
            511,
            0,
            0,
            cvs.clone(),
        );
        let mesh = read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
        assert_eq!(mesh.vertices.len(), 3);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.skeleton.bones.len(), 2);
        assert_valid_mesh_invariants(&mesh, "presplit_sv5");
        assert!((mesh.vertices[0].influences[0].weight - 0.6).abs() < 0.01);
        assert!((mesh.vertices[0].influences[1].weight - 0.4).abs() < 0.01);
    }
}

#[test]
fn synthetic_postsplit_sv15_ue420_uncooked() {
    let names = ["None", "Root", "BoneA", "MatSlot", "MatImp"];
    let cvs = vec![
        cv(SKEL_GUID, 15),
        cv(EDITOR_GUID, 23),
        cv(CORE_GUID, 2),
        cv(RENDER_GUID, 26),
        cv(RECOMPUTE_GUID, 1),
        cv(ANIM_GUID, 2),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 12),
    ];

    let mut w = BinaryWriter::new();
    write_fname(&mut w, 0);
    w.write_i32(0); // ObjectGuid
    w.write_bytes(&[0, 0]); // outer_strip
    for _ in 0..7 {
        w.write_f32(10.0);
    }
    w.write_i32(1); // 1 material (FCoreObjectVersion=2 < 3 -> unconditional ImportedMaterialSlotName)
    w.write_i32(0);
    write_fname(&mut w, 3);
    write_fname(&mut w, 4);
    w.write_bytes(&[0u8; 24]);

    write_ref_skeleton(&mut w, &[1, 2], &["Root", "BoneA"], false);

    // sv = 15 >= 12, FFortnite = 0 < 22 -> no inner model stripflags
    w.write_i32(1); // LODModels count
    w.write_bytes(&[0, 0]); // lod_strip
    w.write_i32(1); // 1 section
    w.write_bytes(&[0, 0]); // sstrip
    w.write_i16(0); // material
    w.write_i32(0); // BaseIndex
    w.write_i32(1); // NumTriangles
                    // sv = 15 >= 13 (no TriangleSorting), >= 15 (no bLegacyClothingSection), >= 14 (no CorrespondClothSectionIndex)
    w.write_u8(0); // bEnableClothLOD (< 18)
    w.write_i32(0); // bRecomputeTangent
    w.write_i32(1); // bCastShadow
    w.write_u32(0); // BaseVertexIndex
    w.write_i32(3); // 3 SoftVertices (104B each: high_prec_normals=true, bone16=false, weight16=false, max_infl=8)
    for p in [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [0.0, 5.0, 0.0]] {
        write_soft_vertex(
            &mut w,
            p,
            [0.0, 0.0, 1.0],
            [0.25, 0.75],
            SoftVertFormat {
                high_prec_normals: true,
                max_infl: 8,
                bone16: false,
                weight16: false,
            },
            &[(0, 200), (1, 55)],
        );
    }
    w.write_i32(2); // BoneMap
    w.write_u16(0);
    w.write_u16(1);
    w.write_i32(3); // SaveNumVertices
    w.write_i32(2); // MaxBoneInfluences
    w.write_i32(0); // ClothMappingData
    w.write_i16(-1); // CorrespondClothAssetIndex
    w.write_bytes(&[0u8; 20]); // ClothingData
    w.write_i32(0); // OverlappingVertices
    w.write_i32(0); // bDisabled

    // IndexBuffer (TArray<u32>)
    w.write_i32(3);
    w.write_u32(0);
    w.write_u32(1);
    w.write_u32(2);
    w.write_i32(0); // ActiveBoneIndices
    w.write_i32(0); // Size
    w.write_i32(3); // NumVertices
    w.write_i32(0); // RequiredBones

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "Ue420Mesh", w.into_bytes())],
        516,
        0,
        0,
        cvs,
    );
    let mesh = read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    assert_valid_mesh_invariants(&mesh, "ue420_sv15");
    assert!((mesh.vertices[0].uv[0] - 0.25).abs() < 1e-6);
}

#[test]
fn synthetic_postsplit_sv18_ue425_disabled_section_and_lod_material_map() {
    let names = [
        "None",
        "LODInfo",
        "ArrayProperty",
        "StructProperty",
        "SkeletalMeshLODInfo",
        "LODMaterialMap",
        "IntProperty",
        "Root",
        "BoneA",
        "Slot0",
        "Slot1",
    ];
    let cvs = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 37),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 40),
        cv(RECOMPUTE_GUID, 1),
        cv(ANIM_GUID, 5),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 20),
        cv(FORTNITE_GUID, 22),
    ];

    let mut w = BinaryWriter::new();
    // Tagged property: LODInfo[0].LODMaterialMap = [1, 0] (remaps section 0 from slot 0 -> slot 1!)
    write_fname(&mut w, 1); // LODInfo
    write_fname(&mut w, 2); // ArrayProperty
    let mut arr_buf = BinaryWriter::new();
    arr_buf.write_i32(1); // 1 LODInfo
    write_fname(&mut arr_buf, 1);
    write_fname(&mut arr_buf, 3); // StructProperty
    arr_buf.write_i32(0); // size placeholder
    arr_buf.write_i32(0);
    write_fname(&mut arr_buf, 4); // SkeletalMeshLODInfo
    FGuid::default().write(&mut arr_buf);
    arr_buf.write_u8(0); // PropertyGuid = 0
                         // Inside FSkeletalMeshLODInfo: LODMaterialMap : ArrayProperty(IntProperty)
    write_fname(&mut arr_buf, 5);
    write_fname(&mut arr_buf, 2);
    arr_buf.write_i32(12); // 4 + 2*4
    arr_buf.write_i32(0);
    write_fname(&mut arr_buf, 6);
    arr_buf.write_u8(0);
    arr_buf.write_i32(2);
    arr_buf.write_i32(1); // remap sec 0 -> mat 1
    arr_buf.write_i32(0); // remap sec 1 -> mat 0
    write_fname(&mut arr_buf, 0); // None (end struct)
    let arr_bytes = arr_buf.into_bytes();
    w.write_i32(arr_bytes.len() as i32);
    w.write_i32(0);
    write_fname(&mut w, 3); // StructProperty
    w.write_u8(0);
    w.write_bytes(&arr_bytes);
    write_fname(&mut w, 0); // None (end SkeletalMesh props)

    w.write_i32(0); // ObjectGuid
    w.write_bytes(&[0, 0]); // outer_strip
    for _ in 0..7 {
        w.write_f32(10.0);
    }
    // 2 materials (FCoreObjectVersion=4 >= 3)
    w.write_i32(2);
    for slot_idx in [9, 10] {
        w.write_i32(0);
        write_fname(&mut w, slot_idx);
        w.write_i32(0); // bHasImported = false
        w.write_bytes(&[0u8; 24]);
    }
    write_ref_skeleton(&mut w, &[7, 8], &["Root", "BoneA"], false);

    // FSkeletalMeshModel (FFortnite >= 22)
    w.write_bytes(&[0, 0]); // _stripflags
    w.write_i32(1); // LODModels count
    w.write_bytes(&[0, 0]); // lod_strip
    w.write_i32(2); // 2 sections: sec 0 enabled, sec 1 disabled!

    for (sec_idx, disabled) in [(0usize, false), (1usize, true)] {
        w.write_bytes(&[0, 0]);
        w.write_i16(0); // material before LODMaterialMap remap
        w.write_i32(if sec_idx == 0 { 0 } else { 3 });
        w.write_i32(1); // 1 tri each
        w.write_i32(0); // bRecomputeTangent
        w.write_i32(1); // bCastShadow
        w.write_u32(sec_idx as u32 * 3); // BaseVertexIndex
        w.write_i32(3); // 3 SoftVertices (124B each: u16[12] bones, u8[12] weights)
        for p in [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [0.0, 5.0, 0.0]] {
            write_soft_vertex(
                &mut w,
                p,
                [0.0, 0.0, 1.0],
                [0.5, 0.5],
                SoftVertFormat {
                    high_prec_normals: true,
                    max_infl: 12,
                    bone16: true,
                    weight16: false,
                },
                &[(0, 255)],
            );
        }
        w.write_i32(0); // bUse16BitBoneIndex
        w.write_i32(1); // BoneMap: [0]
        w.write_u16(0);
        w.write_i32(3); // SaveNumVertices
        w.write_i32(1); // MaxBoneInfluences
        w.write_i32(0); // ClothMappingData
        w.write_i16(-1);
        w.write_bytes(&[0u8; 20]);
        w.write_i32(0); // OverlappingVertices
        w.write_i32(i32::from(disabled)); // bDisabled
        w.write_i32(-1); // GenerateUpToLodIndex
        w.write_i32(sec_idx as i32); // OriginalDataSectionIndex
        w.write_i32(-1); // ChunkedParentSectionIndex
    }
    // UserSectionsData (TMap<i32, FSkelMeshSourceSectionUserData>, 2 entries)
    w.write_i32(2);
    for (sec_idx, disabled) in [(0i32, false), (1i32, true)] {
        w.write_i32(sec_idx);
        w.write_bytes(&[0, 0]);
        w.write_i32(0); // bRecomputeTangent
        w.write_i32(1); // bCastShadow
        w.write_i32(i32::from(disabled)); // bDisabled
        w.write_i32(-1); // GenerateUpToLodIndex
        w.write_i16(-1); // CorrespondClothAssetIndex
        w.write_bytes(&[0u8; 20]); // ClothingData
    }
    // IndexBuffer (TArray<u32>, 6 indices)
    w.write_i32(6);
    for i in [0u32, 1, 2, 3, 4, 5] {
        w.write_u32(i);
    }
    w.write_i32(0); // ActiveBoneIndices
    w.write_i32(0); // Size
    w.write_i32(6); // NumVertices
    w.write_i32(0); // RequiredBones

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "Ue425Mesh", w.into_bytes())],
        518,
        0,
        0,
        cvs,
    );
    let mesh = read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    // Disabled section 1 must be omitted from mesh.sections, and section 0 remapped 0 -> 1!
    assert_eq!(mesh.sections.len(), 1);
    assert_eq!(mesh.sections[0].material_index, 1);
    assert_eq!(mesh.materials.len(), 2);
    assert_valid_mesh_invariants(&mesh, "ue425_sv18");
}

#[test]
fn synthetic_postsplit_ue5_uncooked_morph_and_6_influences_gltf_fbx() {
    let names = [
        "None",
        "bHasVertexColors",
        "BoolProperty",
        "BaseSkelMesh",
        "ObjectProperty",
        "Root",
        "B1",
        "B2",
        "B3",
        "B4",
        "B5",
        "B6",
        "Slot0",
    ];
    let cvs = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 40),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 49),
        cv(RECOMPUTE_GUID, 2),
        cv(ANIM_GUID, 15),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 44),
        cv(FORTNITE_GUID, 225),
        cv(UE5_MAIN_GUID, 121),
        cv(UE5_REL_GUID, 61),
    ];

    let mut mw = BinaryWriter::new();
    // EClassSerializationControlExtension = 0x02 + EOverriddenPropertyOperation = 0x00
    mw.write_u8(0x02);
    mw.write_u8(0x00);
    // bHasVertexColors = true (UE5.4+ complete type tree)
    write_fname(&mut mw, 1);
    write_fname(&mut mw, 2);
    mw.write_i32(0); // 0 inner
    mw.write_i32(0); // size
    mw.write_u8(0x10); // BoolProperty true flag
    write_fname(&mut mw, 0); // None

    mw.write_i32(0); // ObjectGuid
    mw.write_bytes(&[0, 0]); // outer_strip
    for _ in 0..7 {
        mw.write_f64(10.0); // LWC ImportedBounds
    }
    // 1 material (UE5.7 with OverlayMaterialInterface)
    mw.write_i32(1);
    mw.write_i32(0);
    write_fname(&mut mw, 12);
    mw.write_i32(0); // bHasImported = false
    mw.write_bytes(&[0u8; 24]); // FMeshUVChannelInfo
    mw.write_i32(0); // OverlayMaterialInterface

    write_ref_skeleton(
        &mut mw,
        &[5, 6, 7, 8, 9, 10, 11],
        &["Root", "B1", "B2", "B3", "B4", "B5", "B6"],
        true,
    );

    // FSkeletalMeshModel
    mw.write_bytes(&[0, 0]); // _stripflags
    mw.write_i32(1); // NumLODs
    mw.write_bytes(&[0, 0]); // lod_strip
    mw.write_i32(1); // 1 section
    mw.write_bytes(&[0, 0]); // sstrip
    mw.write_i16(0); // material
    mw.write_i32(0); // BaseIndex
    mw.write_i32(1); // NumTriangles
    mw.write_i32(0); // bRecomputeTangent
    mw.write_u8(3); // RecomputeTangentsVertexMaskChannel
    mw.write_i32(1); // bCastShadow
    mw.write_i32(1); // bVisibleInRayTracing
    mw.write_u32(0); // BaseVertexIndex

    // 3 SoftVertices (136B each), vertex 0 has 6 distinct bone influences!
    mw.write_i32(3);
    let infl6 = [
        (0u16, 20000u16),
        (1, 15000),
        (2, 12000),
        (3, 9000),
        (4, 6000),
        (5, 3535),
    ];
    let ue5_fmt = SoftVertFormat {
        high_prec_normals: true,
        max_infl: 12,
        bone16: true,
        weight16: true,
    };
    write_soft_vertex(
        &mut mw,
        [0.0, 0.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.0, 0.0],
        ue5_fmt,
        &infl6,
    );
    for p in [[10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
        write_soft_vertex(
            &mut mw,
            p,
            [0.0, 0.0, 1.0],
            [1.0, 0.0],
            ue5_fmt,
            &[(0, 65535)],
        );
    }
    mw.write_i32(1); // bUse16BitBoneIndex = true
    mw.write_i32(6); // BoneMap: 0..6
    for b in 0..6u16 {
        mw.write_u16(b);
    }
    w_write_section_tail_ue57(&mut mw, 3);
    // UserSectionsData
    mw.write_i32(1);
    mw.write_i32(0);
    mw.write_bytes(&[0, 0]);
    mw.write_i32(0);
    mw.write_u8(3);
    mw.write_i32(1);
    mw.write_i32(1);
    mw.write_i32(0);
    mw.write_i32(-1);
    mw.write_i16(-1);
    mw.write_bytes(&[0u8; 20]);
    // IndexBuffer (TArray<u32>)
    mw.write_i32(3);
    mw.write_u32(0);
    mw.write_u32(1);
    mw.write_u32(2);
    mw.write_i32(0); // ActiveBoneIndices
    mw.write_i32(0); // ImportedMeshInfos
    mw.write_i32(0); // Size
    mw.write_i32(3); // NumVertices
    mw.write_i32(0); // RequiredBones

    // MorphTarget export (tests skip_class_serialization_control in read_morph_targets!)
    let mut tw = BinaryWriter::new();
    tw.write_u8(0x00); // EClassSerializationControlExtension
    write_fname(&mut tw, 3); // BaseSkelMesh
    write_fname(&mut tw, 4); // ObjectProperty
    tw.write_i32(0);
    tw.write_i32(4);
    tw.write_u8(0);
    tw.write_i32(1); // export[0] (1-based = 1)
    write_fname(&mut tw, 0); // None
    tw.write_i32(0); // ObjectGuid
    tw.write_bytes(&[0, 0]); // Morph strip
    tw.write_i32(1); // MorphLODModels count
    tw.write_i32(1); // 1 delta
    tw.write_f32(0.5);
    tw.write_f32(-0.25);
    tw.write_f32(1.0);
    tw.write_f32(0.0);
    tw.write_f32(0.0);
    tw.write_f32(0.0);
    tw.write_u32(0); // vertex 0

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![
            ("SkeletalMesh", "Ue57Mesh", mw.into_bytes()),
            ("MorphTarget", "Smile", tw.into_bytes()),
        ],
        522,
        1018,
        0,
        cvs,
    );
    let mesh = read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.vertices[0].influences.len(), 6);
    assert_eq!(mesh.morph_targets.len(), 1);
    assert_eq!(mesh.morph_targets[0].position_deltas[0], [0.5, -0.25, 1.0]);
    assert_valid_mesh_invariants(&mesh, "ue57_6infl");
    assert_exports_gltf_and_fbx(&mesh, "ue57_6infl");

    // glTF truncates to top 4 influences and renormalizes weights to 1.0
    let gltf = export_gltf_mesh(&mesh, "mesh.bin").unwrap();
    let json: serde_json::Value = serde_json::from_str(&gltf.json).unwrap();
    let prim = &json["meshes"][0]["primitives"][0];
    let w_acc = prim["attributes"]["WEIGHTS_0"].as_u64().unwrap() as usize;
    let w_bv = json["accessors"][w_acc]["bufferView"].as_u64().unwrap() as usize;
    let w_off = json["bufferViews"][w_bv]["byteOffset"].as_u64().unwrap() as usize;
    let mut top4_sum = 0.0f32;
    for k in 0..4 {
        let s = w_off + k * 4;
        top4_sum += f32::from_le_bytes(gltf.bin[s..s + 4].try_into().unwrap());
    }
    assert!(
        (top4_sum - 1.0).abs() < 1e-5,
        "glTF top-4 weights should renormalize to 1.0, got {top4_sum}"
    );

    // FBX preserves all 6 bone clusters for vertex 0!
    let fbx_ascii = export_fbx_ascii(&mesh).unwrap();
    let cluster_count = fbx_ascii.matches("\"Cluster\"").count();
    assert_eq!(
        cluster_count, 6,
        "FBX should preserve all 6 weighted bone clusters without 4-bone truncation"
    );
}

fn w_write_section_tail_ue57(w: &mut BinaryWriter, num_verts: i32) {
    w.write_i32(num_verts); // SaveNumVertices
    w.write_i32(6); // MaxBoneInfluences
    w.write_i32(1); // ClothMappingDataLODs: 1 LOD bias array (empty)
    w.write_i32(0);
    w.write_i16(-1); // CorrespondClothAssetIndex
    w.write_bytes(&[0u8; 20]); // FClothingSectionData
    w.write_i32(0); // OverlappingVertices
    w.write_i32(0); // bDisabled
    w.write_i32(-1); // GenerateUpToLodIndex
    w.write_i32(0); // OriginalDataSectionIndex
    w.write_i32(-1); // ChunkedParentSectionIndex
}

#[test]
fn synthetic_sv12_stripped_lod_models_falls_through_to_bcooked() {
    let names = ["None", "Root", "Slot0"];
    let cvs = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 40),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 49),
        cv(RECOMPUTE_GUID, 2),
        cv(ANIM_GUID, 15),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 44),
        cv(FORTNITE_GUID, 225),
        cv(UE5_MAIN_GUID, 121),
        cv(UE5_REL_GUID, 61),
    ];

    let mut w = BinaryWriter::new();
    w.write_u8(0); // EClassSerializationControlExtension
    write_fname(&mut w, 0); // None
    w.write_i32(0); // ObjectGuid
    w.write_bytes(&[0, 0]); // outer_strip: bit 0 is CLEAR -> FSkeletalMeshModel present!
    for _ in 0..7 {
        w.write_f64(10.0);
    }
    w.write_i32(1); // 1 material
    w.write_i32(0);
    write_fname(&mut w, 2);
    w.write_i32(0);
    w.write_bytes(&[0u8; 24]);
    w.write_i32(0); // OverlayMaterialInterface
    write_ref_skeleton(&mut w, &[1], &["Root"], true);

    // FSkeletalMeshModel with stripped editor data inside LODModels[0]
    w.write_bytes(&[1, 0]); // model_strip: editor stripped!
    w.write_i32(1); // 1 LODModel
    w.write_bytes(&[1, 0]); // lod_strip: ed_stripped = true, av_stripped = false
    w.write_i32(1); // 1 section (with sstrip[0] = 1 -> no SoftVertices!)
    w.write_bytes(&[1, 0]); // sstrip: editor stripped
    w.write_i16(0);
    w.write_i32(0);
    w.write_i32(1);
    w.write_i32(0);
    w.write_u8(3);
    w.write_i32(1);
    w.write_i32(1);
    w.write_u32(0);
    // NO SoftVertices because sstrip[0] & 1 != 0!
    w.write_i32(0); // bUse16BitBoneIndex
    w.write_i32(1); // BoneMap
    w.write_u16(0);
    w.write_i32(3);
    w.write_i32(1);
    w.write_i32(0); // ClothMappingDataLODs
    w.write_i16(-1);
    w.write_bytes(&[0u8; 20]);
    w.write_i32(0); // OverlappingVertices
    w.write_i32(0); // bDisabled
    w.write_i32(-1);
    w.write_i32(0);
    w.write_i32(-1);
    // ed_stripped == true && av_stripped == false -> UserSectionsData, IndexBuffer, ImportedMeshInfos omitted!
    w.write_i32(0); // ActiveBoneIndices
    w.write_i32(0); // Size
    w.write_i32(3); // NumVertices
    w.write_i32(0); // RequiredBones
                    // ed_stripped == true -> skips RawPointIndices & RawSkeletalMeshBulkDataID!
    w.write_i32(0); // MeshToImportVertexMap
    w.write_i32(-1); // MaxImportVertex
    w.write_i32(1); // NumTexCoords
    w.write_i32(0); // SkinWeightProfiles
    FGuid::default().write(&mut w); // SkeletalMeshModelGUID
    w.write_i32(0); // bGuidIsHash
                    // model_editor_stripped == true -> skips InlineReductionCacheDatas!

    // Now bCooked == 1 + cooked LODRenderData (UE5.7)
    w.write_i32(1); // cooked = true
    w.write_i32(1); // 1 render LOD
    w.write_bytes(&[0, 0]); // render lod strip
    w.write_i32(0); // cooked_out = false
    w.write_i32(1); // inlined = true
    w.write_i32(0); // RequiredBones
    w.write_i32(1); // 1 render section
    w.write_bytes(&[1, 1]); // strip[1] = 1 (DupVert stripped)
    w.write_i16(0); // material
    w.write_i32(0); // first_index
    w.write_i32(1); // tris
    w.write_i32(0); // bRecomputeTangent
    w.write_u8(0); // mask channel
    w.write_i32(1); // bCastShadow
    w.write_i32(1); // bVisibleInRayTracing
    w.write_u32(0); // base_vertex
    w.write_i32(0); // ClothMappingDataLODs
    w.write_i32(1); // BoneMap
    w.write_u16(0);
    w.write_i32(3); // vertices
    w.write_i32(1); // MaxBoneInfluences
    w.write_i16(-1);
    w.write_bytes(&[0u8; 20]);
    w.write_i32(0); // bDisabled
    w.write_i32(0); // ActiveBoneIndices
    w.write_i32(0); // BuffersSize
    w.write_bytes(&[0, 0]); // inline buffers strip
                            // FMultisizeIndexContainer
    w.write_u8(2);
    w.write_i32(2);
    w.write_i32(3);
    w.write_u16(0);
    w.write_u16(1);
    w.write_u16(2);
    // PositionVertexBuffer
    w.write_i32(12);
    w.write_i32(3);
    w.write_i32(12);
    w.write_i32(3);
    for p in [[0.0f32, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]] {
        for c in p {
            w.write_f32(c);
        }
    }
    // StaticMeshVertexBuffer
    w.write_bytes(&[0, 0]);
    w.write_i32(1); // num_tex_coords
    w.write_i32(3); // num_vertices
    w.write_i32(1); // full_uvs = true
    w.write_i32(0); // high (full_tangents) = false
    w.write_i32(8);
    w.write_i32(3);
    for _ in 0..3 {
        w.write_bytes(&[127, 0, 0, 0]);
        w.write_bytes(&[0, 0, 127, 127]);
    }
    w.write_i32(8);
    w.write_i32(3);
    for _ in 0..3 {
        w.write_f32(0.0);
        w.write_f32(0.0);
    }
    // SkinWeightVertexBuffer (UE5.2+)
    w.write_bytes(&[0, 0]);
    w.write_i32(0); // variable = false
    w.write_i32(1); // max_infl = 1
    w.write_i32(1); // num_bones
    w.write_i32(3); // vertices = 3
    w.write_i32(0); // bone16 = false
    w.write_i32(0); // weight16 = false
    w.write_i32(2); // bulk_array elem=2, n=3 -> 6 bytes
    w.write_i32(3);
    for _ in 0..3 {
        w.write_u8(0);
        w.write_u8(255);
    }
    w.write_bytes(&[2, 0]); // lookup stripped
    w.write_i32(0);

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "FallthroughCookedMesh", w.into_bytes())],
        522,
        1018,
        0,
        cvs,
    );
    let mesh = read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.indices, vec![0, 1, 2]);
    assert_valid_mesh_invariants(&mesh, "stripped_lodmodels_fallthrough");
}

#[test]
fn synthetic_soft_vertices_rejects_corrupt_bounds_and_non_finite() {
    let names = ["None", "Root", "Slot0"];
    let cvs = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 40),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 49),
        cv(RECOMPUTE_GUID, 2),
        cv(ANIM_GUID, 15),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 44),
        cv(FORTNITE_GUID, 225),
        cv(UE5_MAIN_GUID, 121),
        cv(UE5_REL_GUID, 61),
    ];

    let build_corrupt = |base_vert: u32, bad_pos: f32, bad_idx: u32| -> Vec<u8> {
        let mut w = BinaryWriter::new();
        w.write_u8(0);
        write_fname(&mut w, 0);
        w.write_i32(0);
        w.write_bytes(&[0, 0]);
        for _ in 0..7 {
            w.write_f64(10.0);
        }
        w.write_i32(1);
        w.write_i32(0);
        write_fname(&mut w, 2);
        w.write_i32(0);
        w.write_bytes(&[0u8; 24]);
        w.write_i32(0);
        write_ref_skeleton(&mut w, &[1], &["Root"], true);
        w.write_bytes(&[0, 0]);
        w.write_i32(1);
        w.write_bytes(&[0, 0]);
        w.write_i32(1);
        w.write_bytes(&[0, 0]);
        w.write_i16(0);
        w.write_i32(0);
        w.write_i32(1);
        w.write_i32(0);
        w.write_u8(3);
        w.write_i32(1);
        w.write_i32(1);
        w.write_u32(base_vert);
        w.write_i32(3);
        let ue5_fmt = SoftVertFormat {
            high_prec_normals: true,
            max_infl: 12,
            bone16: true,
            weight16: true,
        };
        write_soft_vertex(
            &mut w,
            [bad_pos, 0.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0],
            ue5_fmt,
            &[(0, 65535)],
        );
        for p in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            write_soft_vertex(
                &mut w,
                p,
                [0.0, 0.0, 1.0],
                [0.0, 0.0],
                ue5_fmt,
                &[(0, 65535)],
            );
        }
        w.write_i32(1);
        w.write_i32(1);
        w.write_u16(0);
        w_write_section_tail_ue57(&mut w, 3);
        w.write_i32(0); // UserSectionsData
        w.write_i32(3); // IndexBuffer
        w.write_u32(0);
        w.write_u32(1);
        w.write_u32(bad_idx);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(3); // NumVertices
        w.write_i32(0);
        w.into_bytes()
    };

    for (bv, bp, bi, desc) in [
        (500, 0.0, 2, "out-of-bounds base_vertex"),
        (0, f32::NAN, 2, "NaN vertex position"),
        (0, 0.0, 99, "out-of-bounds index"),
    ] {
        let payload = build_corrupt(bv, bp, bi);
        let (pkg, data) = make_synthetic_pkg(
            &names,
            vec![("SkeletalMesh", "CorruptMesh", payload)],
            522,
            1018,
            0,
            cvs.clone(),
        );
        assert!(
            read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).is_err(),
            "expected error for {desc}"
        );
    }
}

#[test]
fn synthetic_soft_vertices_rejects_huge_num_vertices_without_oom() {
    // H1: NumVertices = i32::MAX with matching huge base_vertex must fail cleanly without OOM.
    let names = ["None", "Root", "Slot0"];
    let cvs_ue5 = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 40),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 49),
        cv(RECOMPUTE_GUID, 2),
        cv(ANIM_GUID, 15),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 44),
        cv(FORTNITE_GUID, 225),
        cv(UE5_MAIN_GUID, 121),
        cv(UE5_REL_GUID, 61),
    ];

    let mut w = BinaryWriter::new();
    w.write_u8(0);
    write_fname(&mut w, 0);
    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    for _ in 0..7 {
        w.write_f64(10.0);
    }
    w.write_i32(1);
    w.write_i32(0);
    write_fname(&mut w, 2);
    w.write_i32(0);
    w.write_bytes(&[0u8; 24]);
    w.write_i32(0);
    write_ref_skeleton(&mut w, &[1], &["Root"], true);
    w.write_bytes(&[0, 0]);
    w.write_i32(1);
    w.write_bytes(&[0, 0]);
    w.write_i32(1);
    w.write_bytes(&[0, 0]);
    w.write_i16(0);
    w.write_i32(0);
    w.write_i32(1);
    w.write_i32(0);
    w.write_u8(3);
    w.write_i32(1);
    w.write_i32(1);
    w.write_u32(i32::MAX as u32 - 3); // matching huge base_vertex!
    w.write_i32(3);
    let ue5_fmt = SoftVertFormat {
        high_prec_normals: true,
        max_infl: 12,
        bone16: true,
        weight16: true,
    };
    for p in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        write_soft_vertex(
            &mut w,
            p,
            [0.0, 0.0, 1.0],
            [0.0, 0.0],
            ue5_fmt,
            &[(0, 65535)],
        );
    }
    w.write_i32(1);
    w.write_i32(1);
    w.write_u16(0);
    w_write_section_tail_ue57(&mut w, 3);
    w.write_i32(0); // UserSectionsData
    w.write_i32(3); // IndexBuffer
    w.write_u32(0);
    w.write_u32(1);
    w.write_u32(2);
    w.write_i32(0); // ActiveBoneIndices
    w.write_i32(0); // ImportedMeshInfos
    w.write_i32(0); // Size
    w.write_i32(i32::MAX); // NumVertices = i32::MAX!
    w.write_i32(0); // RequiredBones

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "OomPostSplit", w.into_bytes())],
        522,
        1018,
        0,
        cvs_ue5,
    );
    assert!(
        read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).is_err(),
        "post-split NumVertices = i32::MAX must return Err without OOM"
    );

    // Also test read_lod_presplit path with stripped VB + NumVertices = i32::MAX
    let cvs_pre = vec![
        cv(SKEL_GUID, 5),
        cv(EDITOR_GUID, 9),
        cv(CORE_GUID, 0),
        cv(RENDER_GUID, 12),
        cv(RECOMPUTE_GUID, 1),
    ];
    let mut pw = BinaryWriter::new();
    write_fname(&mut pw, 0);
    pw.write_i32(0);
    pw.write_bytes(&[0, 0]);
    for _ in 0..7 {
        pw.write_f32(10.0);
    }
    pw.write_i32(1);
    pw.write_i32(0);
    write_fname(&mut pw, 2);
    write_fname(&mut pw, 2);
    pw.write_bytes(&[0u8; 24]);
    write_ref_skeleton(&mut pw, &[1], &["Root"], false);
    pw.write_i32(1); // NumLODs
    pw.write_bytes(&[0, 0]);
    pw.write_i32(1); // 1 section
    pw.write_bytes(&[0, 0]);
    pw.write_i16(0);
    pw.write_i32(0);
    pw.write_i32(1);
    pw.write_u8(0);
    pw.write_i32(0);
    pw.write_i16(-1);
    pw.write_u8(0);
    pw.write_i32(0);
    pw.write_i32(1);
    pw.write_u32(i32::MAX as u32 - 3);
    pw.write_i32(3);
    let pre_fmt = SoftVertFormat {
        high_prec_normals: false,
        max_infl: 8,
        bone16: false,
        weight16: false,
    };
    for p in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        write_soft_vertex(
            &mut pw,
            p,
            [0.0, 0.0, 1.0],
            [0.0, 0.0],
            pre_fmt,
            &[(0, 255)],
        );
    }
    pw.write_i32(1);
    pw.write_u16(0);
    pw.write_i32(3);
    pw.write_i32(1);
    pw.write_i32(0);
    pw.write_i32(0);
    pw.write_i32(0);
    pw.write_i16(-1);
    pw.write_bytes(&[0u8; 2]);
    pw.write_u8(2);
    pw.write_i32(2);
    pw.write_i32(3);
    pw.write_u16(0);
    pw.write_u16(1);
    pw.write_u16(2);
    pw.write_i32(0);
    pw.write_i32(0);
    pw.write_i32(i32::MAX); // NumVertices = i32::MAX!
    pw.write_i32(0);
    pw.write_i32(0);
    pw.write_i32(0);
    pw.write_i32(0);
    pw.write_i64(0);
    pw.write_i32(0);
    pw.write_i32(-1);
    pw.write_i32(1);
    pw.write_bytes(&[2, 0]); // stripped render VB -> assemble_soft_lod

    let (ppkg, pdata) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "OomPreSplit", pw.into_bytes())],
        511,
        0,
        0,
        cvs_pre,
    );
    assert!(
        read_skeletal_mesh(&ppkg, &ppkg.exports[0], &pdata, None).is_err(),
        "pre-split NumVertices = i32::MAX must return Err without OOM"
    );
}

#[test]
fn synthetic_user_sections_data_matches_original_data_section_index() {
    // M2: sections[0] has OriginalDataSectionIndex = 1 and sections[1] has OriginalDataSectionIndex = 0.
    // UserSectionsData[1] has bDisabled = true and UserSectionsData[0] has bDisabled = false,
    // so sections[0] must be disabled and sections[1] must be kept!
    let names = ["None", "Root", "Slot0", "Slot1"];
    let cvs = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 37),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 40),
        cv(RECOMPUTE_GUID, 1),
        cv(ANIM_GUID, 5),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 20),
        cv(FORTNITE_GUID, 22),
    ];

    let mut w = BinaryWriter::new();
    write_fname(&mut w, 0); // props: None
    w.write_i32(0); // ObjectGuid
    w.write_bytes(&[0, 0]); // outer_strip
    for _ in 0..7 {
        w.write_f32(10.0);
    }
    w.write_i32(2); // 2 materials
    for slot_idx in [2, 3] {
        w.write_i32(0);
        write_fname(&mut w, slot_idx);
        w.write_i32(0);
        w.write_bytes(&[0u8; 24]);
    }
    write_ref_skeleton(&mut w, &[1], &["Root"], false);

    w.write_bytes(&[0, 0]); // model _stripflags
    w.write_i32(1); // LODModels count
    w.write_bytes(&[0, 0]); // lod_strip
    w.write_i32(2); // 2 sections

    // sections[0] -> material 0, OriginalDataSectionIndex = 1
    // sections[1] -> material 1, OriginalDataSectionIndex = 0
    for (sec_idx, orig_idx, mat) in [(0usize, 1i32, 0i16), (1usize, 0i32, 1i16)] {
        w.write_bytes(&[0, 0]);
        w.write_i16(mat);
        w.write_i32((sec_idx * 3) as i32); // BaseIndex
        w.write_i32(1); // 1 tri
        w.write_i32(0); // bRecomputeTangent
        w.write_i32(1); // bCastShadow
        w.write_u32((sec_idx * 3) as u32); // BaseVertexIndex
        w.write_i32(3); // 3 SoftVertices
        for p in [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [0.0, 5.0, 0.0]] {
            write_soft_vertex(
                &mut w,
                p,
                [0.0, 0.0, 1.0],
                [0.5, 0.5],
                SoftVertFormat {
                    high_prec_normals: true,
                    max_infl: 12,
                    bone16: true,
                    weight16: false,
                },
                &[(0, 255)],
            );
        }
        w.write_i32(0); // bUse16BitBoneIndex
        w.write_i32(1); // BoneMap
        w.write_u16(0);
        w.write_i32(3); // SaveNumVertices
        w.write_i32(1); // MaxBoneInfluences
        w.write_i32(0); // ClothMappingData
        w.write_i16(-1);
        w.write_bytes(&[0u8; 20]);
        w.write_i32(0); // OverlappingVertices
        w.write_i32(0); // bDisabled = false on section itself
        w.write_i32(-1); // GenerateUpToLodIndex
        w.write_i32(orig_idx); // OriginalDataSectionIndex
        w.write_i32(-1); // ChunkedParentSectionIndex
    }
    // UserSectionsData: key 0 -> bDisabled = false, key 1 -> bDisabled = true
    w.write_i32(2);
    for (key, disabled) in [(0i32, false), (1i32, true)] {
        w.write_i32(key);
        w.write_bytes(&[0, 0]);
        w.write_i32(0);
        w.write_i32(1);
        w.write_i32(i32::from(disabled));
        w.write_i32(-1);
        w.write_i16(-1);
        w.write_bytes(&[0u8; 20]);
    }
    w.write_i32(6);
    for i in [0u32, 1, 2, 3, 4, 5] {
        w.write_u32(i);
    }
    w.write_i32(0); // ActiveBoneIndices
    w.write_i32(0); // Size
    w.write_i32(6); // NumVertices
    w.write_i32(0); // RequiredBones

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "ChunkedOrigIdxMesh", w.into_bytes())],
        518,
        0,
        0,
        cvs,
    );
    let mesh = read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).unwrap();
    assert_eq!(mesh.sections.len(), 1);
    assert_eq!(
        mesh.sections[0].material_index, 1,
        "sections[1] (OriginalDataSectionIndex=0, bDisabled=false) must be kept"
    );
    assert_eq!(mesh.sections[0].first_index, 0);
    assert_eq!(mesh.indices, [3, 4, 5]);
    assert_valid_mesh_invariants(&mesh, "orig_data_section_index");
}

#[test]
fn synthetic_lod_material_map_rejects_out_of_bounds_index() {
    // L3: out-of-bounds LODMaterialMap entry must return Err instead of silently clamping.
    let names = [
        "None",
        "LODInfo",
        "ArrayProperty",
        "StructProperty",
        "SkeletalMeshLODInfo",
        "LODMaterialMap",
        "IntProperty",
        "Root",
        "Slot0",
    ];
    let cvs = vec![
        cv(SKEL_GUID, 18),
        cv(EDITOR_GUID, 37),
        cv(CORE_GUID, 4),
        cv(RENDER_GUID, 40),
        cv(RECOMPUTE_GUID, 1),
        cv(ANIM_GUID, 5),
        cv(OVERLAP_GUID, 1),
        cv(RELEASE_GUID, 20),
        cv(FORTNITE_GUID, 22),
    ];

    let mut w = BinaryWriter::new();
    write_fname(&mut w, 1); // LODInfo
    write_fname(&mut w, 2); // ArrayProperty
    let mut arr_buf = BinaryWriter::new();
    arr_buf.write_i32(1);
    write_fname(&mut arr_buf, 1);
    write_fname(&mut arr_buf, 3);
    arr_buf.write_i32(0);
    arr_buf.write_i32(0);
    write_fname(&mut arr_buf, 4);
    FGuid::default().write(&mut arr_buf);
    arr_buf.write_u8(0);
    write_fname(&mut arr_buf, 5); // LODMaterialMap
    write_fname(&mut arr_buf, 2);
    arr_buf.write_i32(8); // 4 + 1*4
    arr_buf.write_i32(0);
    write_fname(&mut arr_buf, 6); // IntProperty
    arr_buf.write_u8(0);
    arr_buf.write_i32(1);
    arr_buf.write_i32(99); // OOB for 1 material!
    write_fname(&mut arr_buf, 0);
    let arr_bytes = arr_buf.into_bytes();
    w.write_i32(arr_bytes.len() as i32);
    w.write_i32(0);
    write_fname(&mut w, 3);
    w.write_u8(0);
    w.write_bytes(&arr_bytes);
    write_fname(&mut w, 0);

    w.write_i32(0);
    w.write_bytes(&[0, 0]);
    for _ in 0..7 {
        w.write_f32(10.0);
    }
    w.write_i32(1); // 1 material
    w.write_i32(0);
    write_fname(&mut w, 8);
    w.write_i32(0);
    w.write_bytes(&[0u8; 24]);
    write_ref_skeleton(&mut w, &[7], &["Root"], false);

    w.write_bytes(&[0, 0]);
    w.write_i32(1);
    w.write_bytes(&[0, 0]);
    w.write_i32(1);
    w.write_bytes(&[0, 0]);
    w.write_i16(0);
    w.write_i32(0);
    w.write_i32(1);
    w.write_i32(0);
    w.write_i32(1);
    w.write_u32(0);
    w.write_i32(3);
    for p in [[0.0, 0.0, 0.0], [5.0, 0.0, 0.0], [0.0, 5.0, 0.0]] {
        write_soft_vertex(
            &mut w,
            p,
            [0.0, 0.0, 1.0],
            [0.5, 0.5],
            SoftVertFormat {
                high_prec_normals: true,
                max_infl: 12,
                bone16: true,
                weight16: false,
            },
            &[(0, 255)],
        );
    }
    w.write_i32(0);
    w.write_i32(1);
    w.write_u16(0);
    w.write_i32(3);
    w.write_i32(1);
    w.write_i32(0);
    w.write_i16(-1);
    w.write_bytes(&[0u8; 20]);
    w.write_i32(0);
    w.write_i32(0);
    w.write_i32(-1);
    w.write_i32(0);
    w.write_i32(-1);
    w.write_i32(0); // UserSectionsData
    w.write_i32(3);
    for i in [0u32, 1, 2] {
        w.write_u32(i);
    }
    w.write_i32(0);
    w.write_i32(0);
    w.write_i32(3);
    w.write_i32(0);

    let (pkg, data) = make_synthetic_pkg(
        &names,
        vec![("SkeletalMesh", "OobMatMapMesh", w.into_bytes())],
        518,
        0,
        0,
        cvs,
    );
    assert!(
        read_skeletal_mesh(&pkg, &pkg.exports[0], &data, None).is_err(),
        "out-of-bounds LODMaterialMap index must return Err"
    );
}
