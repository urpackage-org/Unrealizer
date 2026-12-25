// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Live end-to-end tests driving `ViewerApp`'s "Port to UT2004" tab against
//! real game packages (`test-assets/` and, when installed, a throwaway
//! symlinked UT2004 compile sandbox).

use std::path::{Path, PathBuf};
use std::sync::{Once, OnceLock};
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use unrealizer_core::games::{default_steam_roots, detect_installs, Game};
use unrealizer_viewer::ViewerApp;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Capture the real user home BEFORE `clean_profile()` redirects `HOME`.
fn real_home() -> Option<&'static PathBuf> {
    static REAL_HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    REAL_HOME
        .get_or_init(|| {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)
        })
        .as_ref()
}

fn clean_profile() -> PathBuf {
    let _ = real_home();
    static ONCE: Once = Once::new();
    let dir = std::env::temp_dir().join(format!("unrealizer-port-live-{}", std::process::id()));
    ONCE.call_once(|| {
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
    dir
}

fn detected_ut2004_root() -> Option<PathBuf> {
    let home = real_home()?;
    detect_installs(&default_steam_roots(home), &[])
        .into_iter()
        .find(|i| i.game == Game::Ut2004)
        .map(|i| i.root)
}

fn start_app(start: Option<PathBuf>) -> Harness<'static, ViewerApp> {
    clean_profile();
    let mut h = Harness::builder()
        .with_size([1440.0, 900.0])
        .with_max_steps(400)
        .with_accessibility_check(true)
        .build_eframe(move |cc| ViewerApp::new(cc, start.clone()));
    h.run_ok();
    h
}

fn settle(h: &mut Harness<'_, ViewerApp>) {
    for _ in 0..20 {
        h.step();
    }
    h.run_ok();
}

fn wait_for_port_finish(h: &mut Harness<'_, ViewerApp>, timeout: Duration) {
    let start = Instant::now();
    // Give the background thread a moment to start so busy=true is observed.
    for _ in 0..3 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    while start.elapsed() < timeout {
        h.step();
        if !h.state().port_panel.is_busy() {
            settle(h);
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("Port did not finish within {:?}", timeout);
}

fn set_text_input(h: &mut Harness<'_, ViewerApp>, label: &str, value: &str) {
    let node = h.get_by_role_and_label(Role::TextInput, label);
    node.focus();
    h.step();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.step();
    h.key_press(egui::Key::Backspace);
    h.step();
    h.get_by_role_and_label(Role::TextInput, label)
        .type_text(value);
    settle(h);
}

#[test]
fn live_e2e_uc2_k_female_auto_port_and_preview() {
    let source = repo_root().join("test-assets/K_Female.ukx");
    if !source.is_file() {
        eprintln!("skipping: missing local test asset {}", source.display());
        return;
    }
    let out_dir = clean_profile().join("out_k_female");
    let _ = std::fs::remove_dir_all(&out_dir);

    let mut h = start_app(Some(source));
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    h.run_ok();

    h.get_by_label("Port to UT2004").click();
    settle(&mut h);
    h.get_by_label("Use current").click();
    settle(&mut h);
    set_text_input(&mut h, "Output folder", &out_dir.display().to_string());

    h.get_by_role_and_label(Role::Button, "Run UT2004 port")
        .click();
    wait_for_port_finish(&mut h, Duration::from_secs(60));

    let report_path = out_dir.join("port_report.json");
    assert!(report_path.is_file(), "missing {}", report_path.display());
    let report_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    let preview_str = report_json["preview_glb"]
        .as_str()
        .expect("preview_glb should be written");
    assert!(
        Path::new(preview_str).is_file(),
        "preview glb missing: {preview_str}"
    );

    h.get_by_label("Preview ported mesh").click();
    for _ in 0..25 {
        h.step();
        std::thread::sleep(Duration::from_millis(20));
    }
    h.run_ok();
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn live_e2e_unreal2_aida_golem_bake_and_preview() {
    let source = repo_root().join("test-assets/Aida.gem");
    if !source.is_file() {
        eprintln!("skipping: missing local test asset {}", source.display());
        return;
    }
    let out_dir = clean_profile().join("out_aida_golem");
    let _ = std::fs::remove_dir_all(&out_dir);

    let mut h = start_app(None);
    h.get_by_label("Port to UT2004").click();
    settle(&mut h);

    set_text_input(&mut h, "Source file", &source.display().to_string());
    set_text_input(&mut h, "Target character name", "AidaLiveTest");
    set_text_input(&mut h, "Output folder", &out_dir.display().to_string());

    h.get_by_role_and_label(Role::ComboBox, "Pipeline mode")
        .click();
    settle(&mut h);
    h.get_by_label("Unreal II Golem Bake (.gem)").click();
    settle(&mut h);

    h.get_by_role_and_label(Role::Button, "Run UT2004 port")
        .click();
    wait_for_port_finish(&mut h, Duration::from_secs(240));
    if let Some(err) = h.state().port_panel.last_error() {
        panic!("Port compile failed with UI error: {err}");
    }

    let report_path = out_dir.join("port_report.json");
    assert!(report_path.is_file(), "missing {}", report_path.display());
    let report_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert!(report_json["preview_glb"].as_str().is_some());
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn live_e2e_ut3_krall_precision_port_if_ut2004_installed() {
    let Some(real_ut2004) = detected_ut2004_root() else {
        return;
    };
    if !real_ut2004.join("Animations/HumanMaleA.ukx").is_file() {
        return;
    }
    let source = repo_root().join("test-assets/CH_Krall_Cine.upk");
    if !source.is_file() {
        eprintln!("skipping: missing local test asset {}", source.display());
        return;
    }
    let out_dir = clean_profile().join("out_krall_precision");
    let _ = std::fs::remove_dir_all(&out_dir);

    let mut h = start_app(None);
    h.get_by_label("Port to UT2004").click();
    settle(&mut h);

    set_text_input(&mut h, "Source file", &source.display().to_string());
    set_text_input(&mut h, "Target character name", "KrallLiveTest");
    set_text_input(&mut h, "Output folder", &out_dir.display().to_string());

    h.get_by_role_and_label(Role::ComboBox, "Pipeline mode")
        .click();
    settle(&mut h);
    h.get_by_label("Precision (UE1–UE5)").click();
    settle(&mut h);

    set_text_input(
        &mut h,
        "UT2004 install folder",
        &real_ut2004.display().to_string(),
    );

    h.get_by_role_and_label(Role::Button, "Run UT2004 port")
        .click();
    wait_for_port_finish(&mut h, Duration::from_secs(240));
    if let Some(err) = h.state().port_panel.last_error() {
        panic!("Port compile failed with UI error: {err}");
    }

    let report_path = out_dir.join("port_report.json");
    assert!(report_path.is_file(), "missing {}", report_path.display());
    let report_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    assert_eq!(report_json["overall"], "PASS");
    assert!(report_json["preview_glb"].as_str().is_some());
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[cfg(unix)]
#[test]
fn live_e2e_sandboxed_ucc_compile_and_overwrite_guard() {
    use std::os::unix::fs::symlink;

    let Some(home) = real_home() else {
        return;
    };
    let native_ut2004 = home.join("Games/ut2004-3374");
    if !native_ut2004.join("System/ucc-bin-amd64").exists() {
        return;
    }
    let source = repo_root().join("test-assets/K_Female.ukx");
    if !source.is_file() {
        eprintln!("skipping: missing local test asset {}", source.display());
        return;
    }

    let sandbox = clean_profile().join("ut2004_ucc_sandbox");
    let _ = std::fs::remove_dir_all(&sandbox);
    std::fs::create_dir_all(sandbox.join("System")).unwrap();

    // Symlink top-level read-only asset folders; create real dirs for System/
    // and KarmaData/ so staged .upl/.ka/.u files never traverse symlinks.
    std::fs::create_dir_all(sandbox.join("KarmaData")).unwrap();
    for entry in std::fs::read_dir(&native_ut2004).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == "System" || name == "KarmaData" {
            continue;
        }
        let _ = symlink(entry.path(), sandbox.join(&name));
    }
    if let Ok(kd) = std::fs::read_dir(native_ut2004.join("KarmaData")) {
        for entry in kd.flatten() {
            let _ = symlink(
                entry.path(),
                sandbox.join("KarmaData").join(entry.file_name()),
            );
        }
    }
    for entry in std::fs::read_dir(native_ut2004.join("System")).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if lower == "ut2004.ini"
            || lower == "default.ini"
            || lower == "ucc"
            || lower == "ucc-bin"
            || lower == "ucc-bin-amd64"
        {
            std::fs::copy(entry.path(), sandbox.join("System").join(&name)).unwrap();
        } else if lower != "ucc.log" {
            let _ = symlink(entry.path(), sandbox.join("System").join(&name));
        }
    }

    let out_dir = clean_profile().join("out_k_female_compile");
    let _ = std::fs::remove_dir_all(&out_dir);

    let mut h = start_app(None);
    h.get_by_label("Port to UT2004").click();
    settle(&mut h);

    set_text_input(&mut h, "Source file", &source.display().to_string());
    set_text_input(&mut h, "Target character name", "KFemaleLiveCompile");
    set_text_input(&mut h, "Output folder", &out_dir.display().to_string());
    h.get_by_label("Compile with ucc make").click();
    settle(&mut h);
    set_text_input(
        &mut h,
        "UT2004 install folder",
        &sandbox.display().to_string(),
    );

    h.get_by_role_and_label(Role::Button, "Run UT2004 port")
        .click();
    wait_for_port_finish(&mut h, Duration::from_secs(240));
    if let Some(err) = h.state().port_panel.last_error() {
        panic!("Port compile failed with UI error: {err}");
    }

    let compiled_u = sandbox.join("System/KFemaleLiveCompile.u");
    assert!(
        compiled_u.is_file(),
        "expected compiled package at {}",
        compiled_u.display()
    );
    let report_path = out_dir.join("port_report.json");
    let report_json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&report_path).unwrap()).unwrap();
    eprintln!(
        "[K_Female ucc compile] overall={} compiled={}",
        report_json["overall"], report_json["compiled_output"]
    );
    assert!(report_json["compiled_output"].as_str().is_some());

    // Now test the overwrite guard: plant a non-Unrealizer mod in the sandbox.
    let foreign_uc = sandbox.join("ForeignMod/Classes/ForeignMod.uc");
    std::fs::create_dir_all(foreign_uc.parent().unwrap()).unwrap();
    std::fs::write(
        &foreign_uc,
        "// Hand-authored user mod\nclass ForeignMod extends Object;\n",
    )
    .unwrap();
    let out_dir_2 = clean_profile().join("out_foreign_guard");
    let _ = std::fs::remove_dir_all(&out_dir_2);

    set_text_input(&mut h, "Target character name", "ForeignMod");
    set_text_input(&mut h, "Output folder", &out_dir_2.display().to_string());
    h.get_by_role_and_label(Role::Button, "Run UT2004 port")
        .click();
    wait_for_port_finish(&mut h, Duration::from_secs(30));

    // The foreign mod file must remain untouched!
    let content = std::fs::read_to_string(&foreign_uc).unwrap();
    assert!(
        content.contains("Hand-authored user mod"),
        "overwrite guard failed to protect foreign .uc!"
    );

    let _ = std::fs::remove_dir_all(&sandbox);
    let _ = std::fs::remove_dir_all(&out_dir);
    let _ = std::fs::remove_dir_all(&out_dir_2);
}
