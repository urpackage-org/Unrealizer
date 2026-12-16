// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UTX build 763 prototype bodies: a synthetic version-94 package holding an
//! `ecaSkin` (two triangles as a strip, two bones), an `ecaMesh` naming it,
//! and an `ecaAnim` with one two-key sequence, read through the UE1 entry
//! points the CLI and viewer use.

use unrealizer_core::assets::ue1;
use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::package::compact_index::write_compact_index;
use unrealizer_core::package::Package;

fn ci(b: &mut Vec<u8>, v: i32) {
    let mut w = BinaryWriter::new();
    write_compact_index(&mut w, v);
    b.extend_from_slice(&w.into_bytes());
}
fn i32(b: &mut Vec<u8>, v: i32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn u16(b: &mut Vec<u8>, v: u16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn i16(b: &mut Vec<u8>, v: i16) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn f32(b: &mut Vec<u8>, v: f32) {
    b.extend_from_slice(&v.to_le_bytes());
}
fn fstring(b: &mut Vec<u8>, s: &str) {
    ci(b, s.len() as i32 + 1);
    b.extend_from_slice(s.as_bytes());
    b.push(0);
}

const NAMES: &[&str] = &[
    "None",             // 0
    "Engine",           // 1
    "Class",            // 2
    "ecaSkin",          // 3
    "ecaMesh",          // 4
    "ecaAnim",          // 5
    "mTest",            // 6
    "models\\Test.PSK", // 7
    "TestAnims",        // 8
    "Bip01",            // 9
    "Bip01 Head",       // 10
    "Run",              // 11
];

/// Packed bone: name, flags, quat * 16383, position * 100, ?, parent, key offset.
fn bone(b: &mut Vec<u8>, name: i32, flags: i32, q: [i16; 4], p: [i16; 3], parent: i16, key: u16) {
    ci(b, name);
    i32(b, flags);
    q.iter().for_each(|&c| i16(b, c));
    p.iter().for_each(|&c| i16(b, c));
    i32(b, 0);
    i16(b, parent);
    u16(b, key);
}

fn skin_data() -> Vec<u8> {
    let mut b = Vec::new();
    ci(&mut b, 0); // properties: None
    i32(&mut b, 4); // points
    i32(&mut b, 4); // wedges
    ci(&mut b, 2);
    bone(&mut b, 9, 0, [0, 0, 0, 16383], [0, 0, 10000], 0, 0);
    bone(&mut b, 10, 0, [0, 0, 0, 16383], [0, 0, 5000], 0, 0);
    ci(&mut b, 1); // one strip section on material 0
    u16(&mut b, 0);
    i32(&mut b, 0);
    u16(&mut b, 0);
    ci(&mut b, 4);
    [0u16, 1, 2, 3].iter().for_each(|&i| u16(&mut b, i));
    i32(&mut b, 2); // primitives
    i32(&mut b, 3); // strip
    i32(&mut b, 0);
    ci(&mut b, 0); // inverse bind matrices
    ci(&mut b, 4); // points: position + normal
    for (x, z) in [(0.0, 100.0), (10.0, 100.0), (0.0, 150.0), (10.0, 150.0)] {
        [x, 0.0, z, 0.0, -1.0, 0.0]
            .iter()
            .for_each(|&c| f32(&mut b, c));
    }
    ci(&mut b, 5); // influences (point, bone, weight)
    for (p, bn, w) in [
        (0, 0, 1.0),
        (1, 0, 1.0),
        (2, 1, 1.0),
        (3, 0, 0.25),
        (3, 1, 0.75),
    ] {
        u16(&mut b, p);
        u16(&mut b, bn);
        f32(&mut b, w);
    }
    i32(&mut b, 0);
    ci(&mut b, 4); // wedges (u, v, point)
    for p in 0..4u16 {
        f32(&mut b, f32::from(p) * 0.25);
        f32(&mut b, 0.5);
        u16(&mut b, p);
    }
    ci(&mut b, 0); // point faces
    ci(&mut b, 0); // edges
    b
}

fn mesh_data(skin_ref: i32, anim_ref: i32) -> Vec<u8> {
    let mut b = Vec::new();
    ci(&mut b, 0);
    (0..6).for_each(|_| f32(&mut b, 0.0)); // bounding box
    b.push(1);
    (0..4).for_each(|_| f32(&mut b, 0.0)); // bounding sphere
    ci(&mut b, 1);
    ci(&mut b, skin_ref);
    ci(&mut b, anim_ref);
    ci(&mut b, anim_ref);
    [0.0, 0.0, 99.0, 1.1, 1.1, 1.1]
        .iter()
        .for_each(|&c| f32(&mut b, c));
    [0, -16384, 0].iter().for_each(|&c| i32(&mut b, c));
    ci(&mut b, 0); // extra objects
    ci(&mut b, 0); // attachments
    ci(&mut b, skin_ref);
    b
}

fn anim_data() -> Vec<u8> {
    let mut b = Vec::new();
    ci(&mut b, 0);
    ci(&mut b, 2);
    // Root: rotation + position (14 bytes); head: rotation only (8 bytes).
    bone(&mut b, 9, 0, [0, 0, 0, 16383], [0, 0, 10000], 0, 0);
    bone(&mut b, 10, 1, [0, 0, 0, 16383], [0, 0, 5000], 0, 14);
    ci(&mut b, 1);
    u16(&mut b, 0); // first key
    u16(&mut b, 2); // keys
    f32(&mut b, 10.0); // rate
    ci(&mut b, 3); // key times (fractions) + loop sentinel
    [0.0, 0.5, 1.1].iter().for_each(|&c| f32(&mut b, c));
    ci(&mut b, 11); // "Run"
    ci(&mut b, 0); // group None
    f32(&mut b, 10.0); // frames
    let mut keys = Vec::new();
    for k in 0..2i16 {
        [0, 0, 0, 16383, 0, 0, 9000 + k * 100]
            .iter()
            .for_each(|&c| i16(&mut keys, c));
        [0, 0, 11585 * k, 16383 - 4798 * k]
            .iter()
            .for_each(|&c| i16(&mut keys, c));
    }
    ci(&mut b, keys.len() as i32);
    b.extend_from_slice(&keys);
    i32(&mut b, 22); // key record size
    b
}

fn build_package() -> Vec<u8> {
    let classes = [3, 4, 5]; // imports 0..3: ecaSkin, ecaMesh, ecaAnim
    let skin = skin_data();
    let mesh = mesh_data(1, 3); // export 0 = skin, export 2 = anim
    let anim = anim_data();

    let mut h = Vec::new();
    u32(&mut h, 0x9E2A83C1);
    u16(&mut h, 94);
    u16(&mut h, 14);
    u32(&mut h, 0);
    i32(&mut h, NAMES.len() as i32);
    let name_offset_pos = h.len();
    u32(&mut h, 0);
    i32(&mut h, 3);
    let export_offset_pos = h.len();
    u32(&mut h, 0);
    i32(&mut h, classes.len() as i32);
    let import_offset_pos = h.len();
    u32(&mut h, 0);
    (0..4).for_each(|_| u32(&mut h, 0)); // GUID
    i32(&mut h, 0); // generations

    let mut imports = Vec::new();
    for name in classes {
        ci(&mut imports, 1);
        ci(&mut imports, 2);
        i32(&mut imports, 0);
        ci(&mut imports, name);
    }
    let mut name_table = Vec::new();
    for name in NAMES {
        fstring(&mut name_table, name);
        u32(&mut name_table, 0);
    }
    let import_offset = h.len();
    let name_offset = import_offset + imports.len();
    let mut offset = name_offset + name_table.len();
    let mut exports = Vec::new();
    let mut bodies = Vec::new();
    for (class, name, body) in [(-1, 7, &skin), (-2, 6, &mesh), (-3, 8, &anim)] {
        ci(&mut exports, class);
        ci(&mut exports, 0);
        i32(&mut exports, 0);
        ci(&mut exports, name);
        u32(&mut exports, 0);
        ci(&mut exports, body.len() as i32);
        ci(&mut exports, offset as i32);
        offset += body.len();
        bodies.extend_from_slice(body);
    }
    let mut out = h;
    out[name_offset_pos..name_offset_pos + 4].copy_from_slice(&(name_offset as u32).to_le_bytes());
    out[export_offset_pos..export_offset_pos + 4].copy_from_slice(&(offset as u32).to_le_bytes());
    out[import_offset_pos..import_offset_pos + 4]
        .copy_from_slice(&(import_offset as u32).to_le_bytes());
    out.extend_from_slice(&imports);
    out.extend_from_slice(&name_table);
    out.extend_from_slice(&bodies);
    out.extend_from_slice(&exports);
    out
}

#[test]
fn reads_eca_mesh_skin_and_anim() {
    let data = build_package();
    let pkg = Package::parse(&data).expect("parse");
    assert!(ue1::has_skeletal_mesh(&pkg, Some("mTest")));
    assert!(ue1::has_skeletal_mesh(&pkg, None));
    let c = ue1::read_character_named(&pkg, &data, Some("mTest")).expect("read");

    assert_eq!(c.name, "mTest");
    let names: Vec<&str> = c.skeleton.bones.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(names, ["Bip01", "Bip01 Head"]);
    assert_eq!(c.skeleton.bones[0].parent, -1);
    assert_eq!(c.skeleton.bones[1].parent, 0);
    assert_eq!(c.skeleton.bones[0].bind_translation, [0.0, 0.0, 100.0]);
    assert_eq!(c.skeleton.bones[0].bind_rotation, [0.0, 0.0, 0.0, 1.0]);

    let mesh = &c.mesh;
    assert_eq!(mesh.vertices.len(), 4);
    assert_eq!(mesh.vertices[3].position, [10.0, 0.0, 150.0]);
    assert_eq!(mesh.vertices[3].normal, [0.0, -1.0, 0.0]);
    assert_eq!(mesh.vertices[1].uv, [0.25, 0.5]);
    // Strip 0 1 2 3: the odd triangle swaps its first two corners.
    assert_eq!(mesh.indices, vec![0, 1, 2, 2, 1, 3]);
    assert_eq!(mesh.sections.len(), 1);
    assert_eq!(mesh.materials.len(), 1);
    let w: Vec<(u32, f32)> = mesh.vertices[3]
        .influences
        .iter()
        .map(|i| (i.bone, i.weight))
        .collect();
    assert_eq!(w, vec![(1, 0.75), (0, 0.25)]);
    let placement = mesh.legacy_placement.expect("placement");
    assert_eq!(placement.origin, [0.0, 0.0, 99.0]);
    assert_eq!(placement.rotation, [0, -16384, 0]);

    // Same-package animation: two keys at 0 and 0.5 s (0.5 of 10 frames / 10 fps).
    assert_eq!(c.animations.len(), 1);
    let run = &c.animations[0];
    assert_eq!(
        (run.name.as_str(), run.num_frames, run.rate),
        ("Run", 10, 10.0)
    );
    assert_eq!(run.tracks.len(), 2);
    let root = &run.tracks[0];
    assert_eq!(root.times, vec![0.0, 0.5]);
    assert_eq!(root.translations, vec![[0.0, 0.0, 90.0], [0.0, 0.0, 91.0]]);
    let head = &run.tracks[1];
    assert_eq!(head.bone, 1);
    assert!(head.translations.is_empty());
    // Child bone (bone 1) is un-conjugated into Standard IR.
    let q = head.rotations[1];
    assert!(
        (q[2] + std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3
            && (q[3] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-3,
        "{q:?}"
    );
}
