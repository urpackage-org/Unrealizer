//! End-to-end tests for the `unrealizer` binary: command wiring for `info`,
//! `list`, and `export`, exercised against a synthetic package.

use std::path::PathBuf;
use std::process::Command;

use unrealizer_core::binary::BinaryWriter;
use unrealizer_core::package::compact_index::write_compact_index;
use unrealizer_core::package::primitives::write_fstring_compact;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_unrealizer"))
}

fn temp_file(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-cli-test-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Minimal UE1 package: header + one import (class "Texture") + one export
/// ("MyTex"). Enough for `info`/`list` and to exercise `export`'s
/// dispatch-and-fail path without a full character payload.
fn minimal_ue1_package() -> Vec<u8> {
    let names = ["None", "Engine", "Class", "Texture", "MyTex"];

    let mut w = BinaryWriter::new();
    w.write_u32(0x9E2A_83C1); // tag
    w.write_u16(68); // version -> UE1
    w.write_u16(0); // licensee
    write_fstring_compact(&mut w, "None");
    w.write_u32(0); // package flags
    w.write_i32(names.len() as i32); // name count
    let name_offset_pos = w.position();
    w.write_i32(0);
    w.write_i32(1); // export count
    let export_offset_pos = w.position();
    w.write_i32(0);
    w.write_i32(1); // import count
    let import_offset_pos = w.position();
    w.write_i32(0);

    // UE1 tail: guid + generation count.
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0);
    w.write_u32(0);
    w.write_i32(0);

    let import_offset = w.position();
    write_compact_index(&mut w, 1); // class_package -> "Engine"
    write_compact_index(&mut w, 2); // class_name -> "Class"
    write_compact_index(&mut w, 0); // outer
    write_compact_index(&mut w, 3); // object_name -> "Texture"

    let name_offset = w.position();
    for name in names {
        write_fstring_compact(&mut w, name);
        w.write_u32(0); // name flags
    }

    let export_offset = w.position();
    write_compact_index(&mut w, -1); // class -> import 0
    write_compact_index(&mut w, 0); // super
    write_compact_index(&mut w, 0); // outer
    write_compact_index(&mut w, 4); // object_name -> "MyTex"
    w.write_u32(0); // object flags
    write_compact_index(&mut w, 0); // serial size (0 -> no offset field)

    w.patch_bytes(name_offset_pos, &(name_offset as i32).to_le_bytes());
    w.patch_bytes(export_offset_pos, &(export_offset as i32).to_le_bytes());
    w.patch_bytes(import_offset_pos, &(import_offset as i32).to_le_bytes());

    w.into_bytes()
}

#[test]
fn info_prints_package_metadata() {
    let path = temp_file("info.u");
    std::fs::write(&path, minimal_ue1_package()).unwrap();

    let out = Command::new(bin())
        .arg("info")
        .arg(&path)
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Generation: UE1"));
    assert!(stdout.contains("Names: 5"));
    assert!(stdout.contains("Exports: 1"));
    assert!(stdout.contains("Imports: 1"));
}

#[test]
fn list_prints_exports_with_resolved_class_names() {
    let path = temp_file("list.u");
    std::fs::write(&path, minimal_ue1_package()).unwrap();

    let out = Command::new(bin())
        .arg("list")
        .arg(&path)
        .output()
        .unwrap();

    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("MyTex"));
    assert!(stdout.contains("Texture"));
}

#[test]
fn export_missing_package_fails() {
    let out = Command::new(bin())
        .arg("export")
        .arg("/nonexistent/definitely-missing.u")
        .arg("-o")
        .arg(temp_file("out.gltf"))
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("failed to open"));
}

#[test]
fn export_package_without_skeletal_mesh_fails_cleanly() {
    let path = temp_file("no-mesh.u");
    std::fs::write(&path, minimal_ue1_package()).unwrap();

    let out = Command::new(bin())
        .arg("export")
        .arg(&path)
        .arg("-o")
        .arg(temp_file("no-mesh.gltf"))
        .output()
        .unwrap();

    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("no SkeletalMesh export found"));
}
