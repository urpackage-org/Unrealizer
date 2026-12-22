// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Scripted click-through journeys: the whole viewer runs headless (no
//! window, no GPU) and each test clicks, types and presses keys the way a
//! user would, finding widgets by their label through AccessKit, then
//! checks what the screen says. They run in CI and gate releases through
//! `scripts/test-all` (step `journeys`).
//!
//! Each journey starts the app with a clean preferences folder, so the
//! update check stays off and nothing on this machine leaks in.

use std::path::PathBuf;
use std::sync::Once;

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use unrealizer_viewer::ViewerApp;

fn clean_profile() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let dir = std::env::temp_dir().join(format!("unrealizer-journeys-{}", std::process::id()));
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

fn app(start: Option<PathBuf>) -> Harness<'static, ViewerApp> {
    start_app(start, false)
}

/// `check_names`: fail when a widget on screen has no accessible name.
fn start_app(start: Option<PathBuf>, check_names: bool) -> Harness<'static, ViewerApp> {
    clean_profile();
    let mut h = Harness::builder()
        .with_size([1440.0, 900.0])
        .with_max_steps(400)
        .with_accessibility_check(check_names)
        .build_eframe(move |cc| ViewerApp::new(cc, start.clone()));
    h.run_ok();
    h
}

/// Run until the screen settles (loads and live previews may keep it busy).
fn settle(h: &mut Harness<'_, ViewerApp>) {
    for _ in 0..20 {
        h.step();
    }
    h.run_ok();
}

fn shows(h: &Harness<'_, ViewerApp>, text: &str) -> bool {
    h.query_by_label_contains(text).is_some()
}

#[test]
fn main_screen_and_action_search_name_every_widget() {
    let mut h = start_app(None, true);
    h.key_press_modifiers(Modifiers::COMMAND, Key::K);
    settle(&mut h);
    h.key_press(Key::Escape);
    settle(&mut h);
}

#[test]
fn map_builder_add_undo_redo() {
    let mut h = start_app(None, true);
    h.get_by_label_contains("Map Builder").click();
    settle(&mut h);
    assert!(shows(&h, "Items (15)"), "starter map has 15 items");

    h.get_by_label_contains("Block").click();
    settle(&mut h);
    assert!(shows(&h, "Items (16)"), "Block adds an item");

    h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
    settle(&mut h);
    assert!(shows(&h, "Items (15)"), "Ctrl+Z takes it back");

    h.get_by_label_contains("Redo").click();
    settle(&mut h);
    assert!(shows(&h, "Items (16)"), "Redo brings it back");

    // Esc drops the selection the new block got.
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(shows(&h, "Items (16)"));
}

#[test]
fn action_search_opens_a_tool_and_esc_returns() {
    let mut h = app(None);
    h.key_press_modifiers(Modifiers::COMMAND, Key::K);
    settle(&mut h);
    let search = h.get_by_label_contains("Search actions");
    assert!(search.is_focused(), "the search box takes the keys");
    search.type_text("photo");
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert!(
        h.query_by_label_contains("Search actions").is_none(),
        "the search closes after running"
    );
    assert!(
        !shows(&h, "Nothing selected"),
        "Photo Mode replaced Details"
    );

    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(shows(&h, "Nothing selected"), "Esc goes back to Details");
}

#[test]
fn action_search_esc_closes_without_running() {
    let mut h = app(None);
    h.key_press_modifiers(Modifiers::COMMAND, Key::K);
    settle(&mut h);
    h.get_by_label_contains("Search actions").type_text("map");
    settle(&mut h);
    h.key_press(Key::Escape);
    settle(&mut h);
    assert!(h.query_by_label_contains("Search actions").is_none());
    assert!(!shows(&h, "Items (15)"), "nothing ran");
}

#[test]
fn edit_menu_greys_out_undo_outside_the_builders() {
    let mut h = app(None);
    h.get_by_label("Edit").click();
    settle(&mut h);
    let undo = h.get_by_label_contains("Undo");
    assert!(
        undo.accesskit_node().is_disabled(),
        "nothing to undo on Details"
    );
    h.key_press(Key::Escape);
    settle(&mut h);

    h.get_by_label("Tools").click();
    settle(&mut h);
    h.get_by_role_and_label(egui::accesskit::Role::Button, "🔫 Weapon Builder")
        .click();
    settle(&mut h);
    assert!(shows(&h, "Weapons (0)"), "Tools › Weapon Builder opens it");
}

/// A one-triangle glTF, so a real file opens without any game data.
fn triangle_gltf() -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("unrealizer-journey-assets-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut bin = Vec::new();
    for v in [[0.0f32, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]] {
        for c in v {
            bin.extend_from_slice(&c.to_le_bytes());
        }
    }
    for i in [0u16, 1, 2] {
        bin.extend_from_slice(&i.to_le_bytes());
    }
    bin.extend_from_slice(&[0, 0]);
    std::fs::write(dir.join("Triangle.bin"), &bin).unwrap();
    let gltf = r#"{
      "asset": {"version": "2.0"},
      "scene": 0,
      "scenes": [{"nodes": [0]}],
      "nodes": [{"mesh": 0, "name": "Triangle"}],
      "meshes": [{"name": "Triangle", "primitives": [{"attributes": {"POSITION": 0}, "indices": 1}]}],
      "buffers": [{"uri": "Triangle.bin", "byteLength": 44}],
      "bufferViews": [
        {"buffer": 0, "byteOffset": 0, "byteLength": 36},
        {"buffer": 0, "byteOffset": 36, "byteLength": 6}
      ],
      "accessors": [
        {"bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3",
         "min": [0, 0, 0], "max": [100, 100, 0]},
        {"bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR"}
      ]
    }"#;
    let path = dir.join("Triangle.gltf");
    std::fs::write(&path, gltf).unwrap();
    path
}

#[test]
fn open_a_file_then_frame_and_clear_it() {
    let mut h = app(Some(triangle_gltf()));
    // The load runs on a worker thread.
    for _ in 0..200 {
        h.step();
        if !h.state().scene.models().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    settle(&mut h);
    assert_eq!(h.state().scene.models().len(), 1, "the file opened");
    assert!(shows(&h, "Triangles"), "Details lists the mesh");

    // View › Frame asset is enabled with something on screen.
    h.get_by_label("View").click();
    settle(&mut h);
    let frame = h.get_by_label_contains("Frame asset");
    assert!(!frame.accesskit_node().is_disabled());
    frame.click();
    settle(&mut h);

    h.get_by_label("File").click();
    settle(&mut h);
    h.get_by_label_contains("Clear viewport").click();
    settle(&mut h);
    assert!(h.state().scene.models().is_empty(), "File › Clear viewport");
    assert!(shows(&h, "Nothing selected"));
}

/// A folder holding a tiny UE2 package: one skeletal mesh (`MyMesh`, one
/// triangle, one bone) and its animation. Built by the synthetic package in
/// `unrealizer-core/tests/ue2_character.rs`; no game data.
fn mesh_package_folder(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-journey-pkg-{tag}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/TriangleMan.ukx"
        ),
        dir.join("TriangleMan.ukx"),
    )
    .unwrap();
    dir
}

/// Right-click `MyMesh` in the Content Browser and pick `item`, then wait
/// for the load to finish.
fn use_mesh_in(h: &mut Harness<'_, ViewerApp>, item: &str) {
    // Folder and package listings load on worker threads: keep expanding
    // collapsed rows (folder, then package) until the mesh is listed.
    for _ in 0..500 {
        if h.query_all_by_label_contains("MyMesh").next().is_some() {
            break;
        }
        let clicked = match h.query_all_by_label("⏵").next() {
            Some(arrow) => {
                arrow.click();
                true
            }
            None => false,
        };
        if clicked {
            // Let the click land before looking for another arrow.
            settle(h);
        }
        h.step();
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    settle(h);
    // The tree row comes first; Details and the builders may name it too.
    h.get_all_by_label_contains("MyMesh")
        .next()
        .expect("MyMesh row")
        .click_secondary();
    settle(h);
    h.get_by_label_contains(item).click();
    for _ in 0..300 {
        h.step();
        if !h.state().scene.models().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    settle(h);
}

#[test]
fn photo_mode_names_every_widget() {
    let mut h = start_app(None, true);
    h.get_by_label("Photo Mode").click();
    settle(&mut h);
    assert!(
        !shows(&h, "Nothing selected"),
        "Photo Mode tab replaced Details"
    );

    // Open collapsed sections and add overlays so hidden controls are checked too.
    h.get_by_label_contains("Pose").click_accesskit();
    h.get_by_label_contains("Map backdrop").click_accesskit();
    h.get_by_label("Depth of field (bokeh)").click_accesskit();
    h.get_by_label("➕ Title").click_accesskit();
    h.get_by_label("➕ Logo").click_accesskit();
    settle(&mut h);
    assert!(shows(&h, "Bind pose"));
}

#[test]
fn use_in_character_builder_adds_the_mesh() {
    let mut h = start_app(Some(mesh_package_folder("char")), true);
    use_mesh_in(&mut h, "Use in Character Builder");
    assert!(shows(&h, "Sources (1)"), "the mesh is a source");

    // Asking again doesn't add a second copy.
    use_mesh_in(&mut h, "Use in Character Builder");
    assert!(shows(&h, "Sources (1)"));

    // Open the nudge editor and build to check Export + Install widgets too.
    h.get_all_by_label("⚙")
        .next()
        .expect("nudge button")
        .click_accesskit();
    h.get_by_label_contains("Build character").click_accesskit();
    settle(&mut h);
    assert!(shows(&h, "Nudge: Head"));
    assert!(shows(&h, "Install into game"));
}

#[test]
fn use_in_weapon_builder_adds_the_mesh() {
    let mut h = start_app(Some(mesh_package_folder("weapon")), true);
    use_mesh_in(&mut h, "Use in Weapon Builder");
    assert!(shows(&h, "Weapons (1)"), "the mesh is a weapon source");

    // Open the nudge editor, enable a fire override, and build to check Export + Install widgets.
    h.get_all_by_label("⚙")
        .next()
        .expect("nudge button")
        .click_accesskit();
    h.get_all_by_label("Speed")
        .next()
        .expect("Speed override checkbox")
        .click_accesskit();
    h.get_by_label_contains("Build weapon").click_accesskit();
    settle(&mut h);
    assert!(shows(&h, "Install into game"));
}

#[test]
fn use_in_map_builder_adds_the_mesh() {
    let mut h = start_app(Some(mesh_package_folder("map")), true);
    use_mesh_in(&mut h, "Use in Map Builder");
    assert!(
        shows(&h, "Items (16)"),
        "the mesh joins the 15 starter items"
    );

    // Select a Light and a Pickup so their Selected-item controls are checked too.
    h.get_all_by_label("💡 Light")
        .next()
        .expect("Add Light button")
        .click_accesskit();
    settle(&mut h);
    assert!(h
        .query_by_role_and_label(Role::Slider, "Brightness")
        .is_some());
    h.get_by_label("➕ Pickup").click_accesskit();
    settle(&mut h);
    assert!(shows(&h, "Pickup item"));
}

#[test]
fn map_export_log_says_what_to_do_next() {
    let mut h = start_app(None, true);
    h.get_by_label_contains("Map Builder").click();
    settle(&mut h);
    h.get_by_label_contains("Build & export").click();
    settle(&mut h);
    // The button sits below the fold of the builder panel.
    h.get_by_label_contains("Export UT2004 map")
        .click_accesskit();
    settle(&mut h);
    assert!(shows(&h, "Exported map to"), "the export is logged");
    assert!(
        shows(&h, "Next: follow the \"To play it\" steps"),
        "the log line says what to do next"
    );
}

#[test]
fn home_screen_and_collapsible_activity_log_work() {
    let mut h = app(None);
    assert!(
        shows(&h, "Welcome to Unrealizer"),
        "Home screen greets the user when nothing is open"
    );
    assert!(
        shows(&h, "Open File"),
        "Home screen exposes a primary Open File button"
    );
    assert!(
        !shows(&h, "Activity Log"),
        "Activity Log is hidden by default to maximize viewport space"
    );

    h.get_by_label("📋 Log").click();
    settle(&mut h);
    assert!(
        shows(&h, "Activity Log"),
        "Clicking the status-bar Log button opens the Activity Log"
    );

    h.get_by_label("📋 Log").click();
    settle(&mut h);
    assert!(
        !shows(&h, "Activity Log"),
        "Clicking Log again collapses the Activity Log"
    );
}

#[test]
fn browser_deep_search_finds_file_in_closed_subfolder() {
    let dir = std::env::temp_dir().join(format!(
        "unrealizer-journey-deepsearch-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let sub = dir.join("HiddenCharacters");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::copy(
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/TriangleMan.ukx"
        ),
        sub.join("TriangleMan.ukx"),
    )
    .unwrap();

    let mut h = app(Some(dir.clone()));
    let search = h.get_by_label("Search assets");
    search.click();
    search.type_text("triangle");
    // Allow the 180 ms search debounce + background walk to complete.
    for _ in 0..80 {
        h.step();
        if shows(&h, "TriangleMan.ukx") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
    settle(&mut h);
    assert!(
        shows(&h, "TriangleMan.ukx"),
        "Subfolder search finds TriangleMan.ukx without manually expanding HiddenCharacters"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn right_tabs_remain_reachable_at_narrow_width_and_large_ui_scale() {
    clean_profile();
    let mut h = Harness::builder()
        .with_size([1000.0, 700.0])
        .with_max_steps(400)
        .with_accessibility_check(false)
        .build_eframe(|cc| {
            let mut app = ViewerApp::new(cc, None);
            app.set_ui_scale(&cc.egui_ctx, 1.30);
            app
        });
    h.run_ok();
    h.get_by_label("Photo Mode").click();
    settle(&mut h);
    assert!(
        !shows(&h, "Nothing selected"),
        "Photo Mode tab stays clickable at 1000x700 and 130% UI Scale"
    );
    let ctx = h.ctx.clone();
    h.state_mut().set_ui_scale_auto(&ctx);
}

/// UI Scale: pick a size from the View menu, step it with the keyboard,
/// reset it, and go back to Auto. Everything, not just text, follows.
#[test]
fn ui_scale_menu_and_shortcuts() {
    let mut h = app(None);
    let zoom = |h: &Harness<'_, ViewerApp>| (h.ctx.zoom_factor() * 100.0).round() as i32;
    // Journeys share one prefs folder, so start from Auto.
    let ctx = h.ctx.clone();
    h.state_mut().set_ui_scale_auto(&ctx);
    settle(&mut h);
    assert_eq!(
        zoom(&h),
        100,
        "the test window reports no monitor, so Auto is 100%"
    );

    h.get_by_label("View").click();
    settle(&mut h);
    h.get_by_label("UI Scale (Auto, 100%)").click();
    settle(&mut h);
    h.get_by_label("150%").click();
    settle(&mut h);
    assert_eq!(zoom(&h), 150);

    h.key_press_modifiers(Modifiers::COMMAND, Key::Equals);
    settle(&mut h);
    assert_eq!(zoom(&h), 175);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Minus);
    h.key_press_modifiers(Modifiers::COMMAND, Key::Minus);
    settle(&mut h);
    assert_eq!(zoom(&h), 125);

    // The main screen still fits at 150% in a 1440x900 window.
    h.key_press_modifiers(Modifiers::COMMAND, Key::Equals);
    settle(&mut h);
    h.get_by_label("Photo Mode").click();
    settle(&mut h);
    assert!(
        !shows(&h, "Nothing selected"),
        "Photo Mode tab reachable at 150%"
    );

    h.key_press_modifiers(Modifiers::COMMAND, Key::Num0);
    settle(&mut h);
    assert_eq!(zoom(&h), 100);

    h.get_by_label("View").click();
    settle(&mut h);
    h.get_by_label("UI Scale (100%)").click();
    settle(&mut h);
    h.get_by_label_contains("Auto (").click();
    settle(&mut h);
    // The test window reports no monitor, so Auto means 100%.
    assert_eq!(zoom(&h), 100);
    h.get_by_label("View").click();
    settle(&mut h);
    assert!(shows(&h, "UI Scale (Auto, 100%)"));
}

/// A YouTube viewer reported that clicking the AES key box closed the
/// UE4/5 menu, so no key could be typed.
#[test]
fn ue45_menu_stays_open_while_typing_an_aes_key() {
    const KEY: &str = "0x00112233445566778899AABBCCDDEEFF00112233445566778899AABBCCDDEEFF";
    let mut h = app(None);
    h.get_by_label("UE4/5").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "AES key:").click();
    settle(&mut h);
    let field = h
        .query_by_role_and_label(Role::TextInput, "AES key:")
        .expect("clicking the AES key box keeps the menu open");
    assert!(field.is_focused(), "the AES key box takes the keys");
    field.type_text(KEY);
    settle(&mut h);
    assert!(shows(&h, "AES key:"), "typing keeps the menu open");

    h.get_by_label("Apply").click();
    settle(&mut h);
    assert_eq!(unrealizer_viewer::loaders::aes_key().as_deref(), Some(KEY));
    assert!(
        h.query_by_label("AES key:").is_none(),
        "Apply closes the menu"
    );
    unrealizer_viewer::loaders::set_aes_key(None);

    // Enter in the box applies too.
    h.get_by_label("UE4/5").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::TextInput, "AES key:").click();
    settle(&mut h);
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_eq!(
        unrealizer_viewer::loaders::aes_key().as_deref(),
        Some(KEY),
        "Enter applies the key"
    );
    assert!(
        h.query_by_role_and_label(Role::TextInput, "AES key:")
            .is_none(),
        "Enter closes the menu"
    );
    unrealizer_viewer::loaders::set_aes_key(None);
}

/// The brightness slider's number can be clicked to type a value; that
/// click must not close the View or Model Lighting menu.
#[test]
fn view_menu_stays_open_when_clicking_the_brightness_value() {
    let mut h = app(None);
    h.get_by_label("View").click();
    settle(&mut h);
    h.get_by_label("Model Lighting").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::SpinButton, "Brightness")
        .click();
    settle(&mut h);
    assert!(
        h.query_by_label("Reset look").is_some(),
        "clicking the slider keeps the View > Model Lighting menu open"
    );
}

/// Regression test for GitHub #122: at high UI Scale (e.g. 200% on 720p),
/// View > UI Scale and bottom View items must stay reachable without getting
/// cut off below the window.
#[test]
fn view_menu_submenus_stay_inside_window_at_high_ui_scale() {
    clean_profile();
    let mut h = Harness::builder()
        .with_size([1280.0, 720.0])
        .with_max_steps(400)
        .with_accessibility_check(false)
        .build_eframe(|cc| {
            let mut app = ViewerApp::new(cc, None);
            app.set_ui_scale(&cc.egui_ctx, 2.0);
            app
        });
    settle(&mut h);

    h.get_by_label("View").click();
    settle(&mut h);

    let win_bottom = h.ctx.content_rect().max.y;
    for label in [
        "Shading",
        "Backdrop",
        "Model Lighting",
        "UI Scale (200%)",
        "Grid",
        "Skeleton",
        "📋 Activity Log",
    ] {
        let item = if matches!(label, "Shading" | "Backdrop") {
            h.get_by_role_and_label(Role::Button, label)
        } else {
            h.get_by_label(label)
        };
        let logical_bottom = item.rect().max.y;
        assert!(
            logical_bottom <= win_bottom + 1.0,
            "{label} cut off below viewport (bottom={logical_bottom:.1}, win_bottom={win_bottom:.1})"
        );
    }

    // Verify Shading submenu opens, runs an action, and updates viewport options.
    h.get_by_role_and_label(Role::Button, "Shading").click();
    settle(&mut h);
    h.get_by_label("Shading: Wireframe").click();
    settle(&mut h);
    assert_eq!(
        h.state().viewport.options.mode,
        unrealizer_viewer::render::ViewMode::Wireframe
    );

    // Verify Backdrop submenu opens and Custom backdrop picker changes color without closing View.
    let bg_before = h.state().viewport.options.background;
    h.get_by_label("View").click();
    settle(&mut h);
    h.get_by_role_and_label(Role::Button, "Backdrop").click();
    settle(&mut h);
    assert!(shows(&h, "Backdrop: Studio Grey (Default)"));
    h.get_by_label("Custom backdrop…").click();
    settle(&mut h);
    h.query_all_by_role(Role::SpinButton)
        .last()
        .expect("Custom backdrop SpinButton")
        .click();
    settle(&mut h);
    h.key_press_modifiers(Modifiers::COMMAND, Key::A);
    h.query_all_by_role(Role::SpinButton)
        .last()
        .expect("Custom backdrop SpinButton")
        .type_text("220");
    h.key_press(Key::Enter);
    settle(&mut h);
    assert_ne!(
        h.state().viewport.options.background,
        bg_before,
        "editing Custom backdrop color updates viewport background"
    );
    assert!(
        shows(&h, "Custom backdrop…") && shows(&h, "Backdrop: Studio Grey (Default)"),
        "interacting inside Custom backdrop color picker must keep Backdrop and View open"
    );

    // Reopen View > Model Lighting, pick Dramatic Rim, click Brightness, and Reset look.
    h.get_by_label("View").click();
    settle(&mut h);
    h.get_by_label("View").click();
    settle(&mut h);
    h.get_by_label("Model Lighting").click();
    settle(&mut h);
    let light_before = h.state().viewport.options.lighting.key_yaw;
    h.get_by_label("Dramatic Rim").click();
    settle(&mut h);
    assert_ne!(
        h.state().viewport.options.lighting.key_yaw,
        light_before,
        "Dramatic Rim changes key light"
    );
    h.get_by_role_and_label(Role::SpinButton, "Brightness")
        .click();
    settle(&mut h);
    assert!(
        h.query_by_label("Reset look").is_some(),
        "clicking Brightness SpinButton keeps Model Lighting open"
    );
    h.get_by_label("Reset look").click();
    settle(&mut h);
    assert_eq!(
        h.state().viewport.options.mode,
        unrealizer_viewer::render::ViewMode::Lit
    );
    assert_eq!(
        h.state().viewport.options.lighting.key_yaw,
        unrealizer_viewer::render::LightingPreset::StudioBright
            .rig()
            .key_yaw
    );
    assert_eq!(h.state().viewport.options.background, bg_before);

    // Verify UI Scale submenu stays scrollable inside the window and scales back to 100%.
    h.get_by_label("UI Scale (200%)").click();
    settle(&mut h);
    let pct_100 = h.get_by_label("100%");
    assert!(
        pct_100.rect().max.y <= win_bottom + 1.0,
        "100% UI Scale option cut off (bottom={:.1}, win_bottom={win_bottom:.1})",
        pct_100.rect().max.y
    );
    pct_100.click();
    settle(&mut h);
    assert_eq!((h.ctx.zoom_factor() * 100.0).round() as i32, 100);

    // Test 250% UI Scale on 720p (288pt logical height): View + UI Scale remain reachable via scroll.
    let ctx = h.ctx.clone();
    h.state_mut().set_ui_scale(&ctx, 2.5);
    settle(&mut h);
    let win_bottom_250 = h.ctx.content_rect().max.y;
    h.get_by_label("View").click();
    settle(&mut h);
    let scale_btn_250 = h.get_by_label("UI Scale (250%)");
    assert!(
        scale_btn_250.rect().max.y <= win_bottom_250 + 1.0,
        "UI Scale (250%) cut off on 720p (bottom={:.1}, win_bottom={win_bottom_250:.1})",
        scale_btn_250.rect().max.y
    );
    scale_btn_250.click();
    settle(&mut h);
    assert!(shows(&h, "Auto ("));
    h.get_by_label("100%").click();
    settle(&mut h);
    assert_eq!((h.ctx.zoom_factor() * 100.0).round() as i32, 100);

    // Restore defaults cleanly so shared journeys profile isn't mutated.
    h.state_mut().set_ui_scale_auto(&ctx);
}

#[test]
fn port_panel_names_every_widget_and_validates_inputs() {
    let mut h = start_app(None, true);
    h.get_by_label("Port to UT2004").click();
    settle(&mut h);
    assert!(h
        .query_by_role_and_label(Role::ComboBox, "Pipeline mode")
        .is_some());

    // Toggle pipeline modes through AccessKit so Precision-only controls are checked too.
    h.get_by_role_and_label(Role::ComboBox, "Pipeline mode")
        .click();
    settle(&mut h);
    h.get_by_label("Precision (UE1–UE5)").click();
    settle(&mut h);
    assert!(h
        .query_by_role_and_label(Role::ComboBox, "Retarget mode")
        .is_some());
    assert!(h
        .query_by_role_and_label(Role::TextInput, "UT2004 install folder")
        .is_some());

    h.get_by_role_and_label(Role::ComboBox, "Retarget mode")
        .click();
    settle(&mut h);
    h.get_by_label("Rebind to target (B1)").click();
    settle(&mut h);

    h.get_by_role_and_label(Role::ComboBox, "Pipeline mode")
        .click();
    settle(&mut h);
    h.get_by_label("Unreal II Golem Bake (.gem)").click();
    settle(&mut h);

    // Toggle checkboxes.
    h.get_by_label("Align weapon grip to UT2004 stock").click();
    h.get_by_label("Fix foot slide & footsteps").click();
    h.get_by_label("Generate seated vehicle animation").click();
    h.get_by_label("Also export preview .glb").click();
    h.get_by_label("Compile with ucc make").click();
    settle(&mut h);
    assert!(h
        .query_by_role_and_label(Role::TextInput, "UT2004 install folder")
        .is_some());

    // Clicking the Port action button with empty source shows an inline validation error.
    h.get_by_role_and_label(Role::Button, "Run UT2004 port")
        .click();
    settle(&mut h);
    assert!(shows(&h, "Choose a source character file first."));
}
