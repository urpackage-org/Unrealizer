// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Headless live-bridge integration test driving a real `ViewerApp` over TCP.

use std::path::PathBuf;
use std::sync::Once;
use std::time::{Duration, Instant};

use egui_kittest::Harness;
use unrealizer_viewer::bridge::{self, BridgeCommand, ViewerStateSnapshot};
use unrealizer_viewer::render::ViewMode;
use unrealizer_viewer::ViewerApp;

fn isolated_profile() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-bridge-prof-{}", std::process::id()));
        let config = dir.join("config").join("unrealizer");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("viewer.json"),
            r#"{ "check_updates_on_startup": false }"#,
        )
        .unwrap();
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
        std::env::set_var("APPDATA", dir.join("config"));
        std::env::set_var("HOME", &dir);
        std::env::set_var("USERPROFILE", &dir);
        std::env::set_var("XDG_DOCUMENTS_DIR", dir.join("Documents"));
    });
}

fn two_slot_gltf(dir: &std::path::Path) -> PathBuf {
    let mut bin = Vec::new();
    for v in [
        [0.0f32, 0.0, 0.0],
        [100.0, 0.0, 0.0],
        [0.0, 100.0, 0.0],
        [100.0, 100.0, 0.0],
    ] {
        for c in v {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    for i in [0u16, 1, 2, 1, 3, 2] {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    std::fs::write(dir.join("DualSlot.bin"), &bin).unwrap();
    let gltf = r#"{
      "asset": {"version": "2.0"},
      "scene": 0,
      "scenes": [{"nodes": [0]}],
      "nodes": [{"mesh": 0, "name": "DualSlot"}],
      "materials": [
        { "name": "SlotZero", "pbrMetallicRoughness": { "baseColorFactor": [1, 0, 0, 1] } },
        { "name": "SlotOne",  "pbrMetallicRoughness": { "baseColorFactor": [0, 0, 1, 1] } }
      ],
      "meshes": [{
        "name": "DualSlot",
        "primitives": [
          { "attributes": {"POSITION": 0}, "indices": 1, "material": 0 },
          { "attributes": {"POSITION": 0}, "indices": 2, "material": 1 }
        ]
      }],
      "buffers": [{"uri": "DualSlot.bin", "byteLength": 60}],
      "bufferViews": [
        {"buffer": 0, "byteOffset": 0, "byteLength": 48},
        {"buffer": 0, "byteOffset": 48, "byteLength": 6},
        {"buffer": 0, "byteOffset": 54, "byteLength": 6}
      ],
      "accessors": [
        {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3",
         "min": [0, 0, 0], "max": [100, 100, 0]},
        {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"},
        {"bufferView": 2, "componentType": 5123, "count": 3, "type": "SCALAR"}
      ]
    }"#;
    let path = dir.join("DualSlot.gltf");
    std::fs::write(&path, gltf).unwrap();
    path
}

#[test]
fn live_viewer_bridge_controls_open_camera_view_and_materials() {
    isolated_profile();
    let dir = std::env::temp_dir().join(format!("unrealizer-bridge-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bridge_file = dir.join("viewer-bridge.json");
    let gltf_path = two_slot_gltf(&dir);
    let ukx_path = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/TriangleMan.ukx"
    ));

    let bridge_path_init = bridge_file.clone();
    let mut h = Harness::builder()
        .with_size([1280.0, 800.0])
        .with_max_steps(400)
        .build_eframe(move |cc| {
            let mut app = ViewerApp::new(cc, None);
            app.enable_bridge(&cc.egui_ctx, Some(bridge_path_init.clone()))
                .expect("start bridge");
            app
        });
    h.run_ok();

    let gltf_str = gltf_path.display().to_string();
    let ukx_str = ukx_path.display().to_string();
    let client_bridge_file = bridge_file.clone();

    let worker = std::thread::spawn(move || {
        let info = bridge::read_bridge_info(Some(&client_bridge_file)).unwrap();

        let status =
            bridge::send_command(&info, BridgeCommand::Status, Duration::from_secs(5)).unwrap();
        assert!(status.ok);
        let snap: ViewerStateSnapshot = serde_json::from_value(status.data.unwrap()).unwrap();
        assert!(snap.running);
        assert!(snap.scene.is_none());

        // Open 2-slot glTF mesh
        let open_gltf = bridge::send_command(
            &info,
            BridgeCommand::Open {
                path: gltf_str,
                object: None,
                class: None,
                archive_entry: None,
                ue: None,
                usmap: None,
                aes_key: None,
            },
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(open_gltf.ok, "open failed: {:?}", open_gltf.error);
        let snap: ViewerStateSnapshot = serde_json::from_value(open_gltf.data.unwrap()).unwrap();
        let scene = snap.scene.expect("loaded gltf scene");
        assert_eq!(scene.materials.len(), 2);

        // Adjust camera preset + explicit overrides
        let cam = bridge::send_command(
            &info,
            BridgeCommand::Camera {
                action: None,
                preset: Some("front".into()),
                yaw_deg: Some(45.0),
                pitch_deg: Some(20.0),
                distance: Some(250.0),
                fov_deg: Some(50.0),
                target: None,
                orbit_deg: None,
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(cam.ok, "camera failed: {:?}", cam.error);
        let cam_json = cam.data.unwrap();
        assert!((cam_json["distance"].as_f64().unwrap() - 250.0).abs() < 1e-3);
        assert!((cam_json["yaw_deg"].as_f64().unwrap() - 45.0).abs() < 1e-3);

        // Adjust view mode & bones
        let view = bridge::send_command(
            &info,
            BridgeCommand::View {
                shading: Some("wireframe".into()),
                backdrop: Some("midnight".into()),
                lighting: Some("dramatic_rim".into()),
                exposure: Some(1.6),
                show_grid: Some(false),
                show_bones: Some(true),
                tab: None,
                clear: None,
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(view.ok, "view failed: {:?}", view.error);

        // Edit material slot 0 inline, then reset it back
        let mat_edit = bridge::send_command(
            &info,
            BridgeCommand::SetMaterial {
                slot: 0,
                path: None,
                object: None,
                class: None,
                archive_entry: None,
                reset: None,
                base_color: Some([0.2, 0.8, 0.4, 1.0]),
                blend_mode: Some("masked".into()),
                alpha_cutoff: Some(0.35),
                unlit: Some(true),
                roughness: Some(0.15),
                metallic: Some(0.9),
                emissive: Some([0.1, 0.2, 0.3]),
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(mat_edit.ok, "mat_edit failed: {:?}", mat_edit.error);
        let mat_json = mat_edit.data.unwrap();
        assert_eq!(mat_json["unlit"], true);
        assert_eq!(mat_json["blend_mode"], "masked");

        let mat_reset = bridge::send_command(
            &info,
            BridgeCommand::SetMaterial {
                slot: 0,
                path: None,
                object: None,
                class: None,
                archive_entry: None,
                reset: Some(true),
                base_color: None,
                blend_mode: None,
                alpha_cutoff: None,
                unlit: None,
                roughness: None,
                metallic: None,
                emissive: None,
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(mat_reset.ok);
        assert_eq!(mat_reset.data.unwrap()["unlit"], false);

        // Open skeletal UE2 fixture & scrub animation
        let open_ukx = bridge::send_command(
            &info,
            BridgeCommand::Open {
                path: ukx_str,
                object: Some("MyMesh".into()),
                class: Some("SkeletalMesh".into()),
                archive_entry: None,
                ue: None,
                usmap: None,
                aes_key: None,
            },
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(open_ukx.ok, "open ukx failed: {:?}", open_ukx.error);

        let anim = bridge::send_command(
            &info,
            BridgeCommand::Animation {
                animation: None,
                index: Some(0),
                stop: None,
                time: Some(0.05),
                frame: None,
                playing: None,
                speed: Some(1.5),
                looping: Some(false),
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(anim.ok, "anim failed: {:?}", anim.error);
        let anim_data = anim.data.unwrap();
        assert_eq!(anim_data["current_index"], 0);
        assert_eq!(anim_data["playing"], false);
    });

    let deadline = Instant::now() + Duration::from_secs(15);
    while !worker.is_finished() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for viewer bridge client thread"
        );
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    worker.join().unwrap();
    h.step();

    // Verify viewer state directly as well.
    assert_eq!(h.state().viewport.options.mode, ViewMode::Wireframe);
    assert!(h.state().viewport.options.show_bones);
    assert!(!h.state().viewport.options.show_grid);
    assert!((h.state().viewport.camera.yaw.to_degrees() - 45.0).abs() < 1e-3);

    drop(h);
    assert!(
        !bridge_file.exists(),
        "BridgeServer Drop removed discovery file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
