// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Persistent user preferences for theme, 3D backdrop, and lighting clarity.

use std::path::{Path, PathBuf};

use eframe::egui;
use serde::{Deserialize, Serialize};

use crate::render::{
    BackdropPreset, LightingPreset, RenderOptions, ViewMode, DEFAULT_STUDIO_BG_SRGB,
};
use crate::theme::ThemeKind;

pub const MIN_EXPOSURE: f32 = 0.5;
pub const MAX_EXPOSURE: f32 = 2.5;
pub const MIN_UI_SCALE: f32 = 0.85;
pub const MAX_UI_SCALE: f32 = 1.40;
pub const MAX_RECENT_FILES: usize = 8;

/// Preset UI text sizes shown in `View > Text Size`.
pub const UI_SCALE_PRESETS: &[(&str, f32)] = &[
    ("Small (90%)", 0.90),
    ("Normal (100%)", 1.00),
    ("Large (115%)", 1.15),
    ("Extra Large (130%)", 1.30),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewerPrefs {
    pub theme: ThemeKind,
    pub backdrop: BackdropPreset,
    pub custom_bg_srgb: [u8; 3],
    pub lighting: LightingPreset,
    pub exposure: f32,
    pub view_mode: ViewMode,
    pub show_grid: bool,
    pub show_bones: bool,
    /// Show the bottom Activity / Output Log panel (hidden by default for a cleaner view).
    #[serde(default)]
    pub show_output_log: bool,
    /// UI zoom / text size multiplier (0.85..=1.40).
    #[serde(default = "default_ui_scale")]
    pub ui_scale: f32,
    /// Recently opened files, newest first.
    #[serde(default)]
    pub recent_files: Vec<PathBuf>,
    /// Ask GitHub once at startup whether a newer release exists.
    #[serde(default = "default_true")]
    pub check_updates_on_startup: bool,
    /// The Content Browser's folder when the viewer last ran.
    pub last_folder: Option<PathBuf>,
}

fn default_true() -> bool {
    true
}

fn default_ui_scale() -> f32 {
    1.0
}

impl Default for ViewerPrefs {
    fn default() -> Self {
        ViewerPrefs {
            theme: ThemeKind::Slate,
            backdrop: BackdropPreset::StudioGrey,
            custom_bg_srgb: DEFAULT_STUDIO_BG_SRGB,
            lighting: LightingPreset::StudioBright,
            exposure: 1.15,
            view_mode: ViewMode::Lit,
            show_grid: true,
            show_bones: false,
            show_output_log: false,
            ui_scale: 1.0,
            recent_files: Vec::new(),
            check_updates_on_startup: true,
            last_folder: None,
        }
    }
}

/// Result from rendering the shared look-settings controls.
#[derive(Debug, Clone, Copy, Default)]
pub struct LookUpdate {
    /// Any live option changed (update `RenderOptions` immediately).
    pub changed: bool,
    /// Discrete click or drag release completed (safe to flush to disk).
    pub commit: bool,
}

/// Base config directory (`%APPDATA%` -> `%USERPROFILE%\AppData\Roaming` ->
/// `XDG_CONFIG_HOME` -> `$HOME/.config` on Windows; XDG / HOME on Unix).
pub(crate) fn config_base_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("USERPROFILE")
                    .filter(|v| !v.is_empty())
                    .map(|p| PathBuf::from(p).join("AppData").join("Roaming"))
            })
            .or_else(|| {
                std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
            })
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })
    }
}

/// Parent directory only when non-empty (so bare relative filenames do not
/// pass `""` to `std::fs::create_dir_all`, which fails with `ENOENT`).
pub(crate) fn non_empty_parent(path: &Path) -> Option<&Path> {
    path.parent().filter(|p| !p.as_os_str().is_empty())
}

impl ViewerPrefs {
    /// Clamp numeric values and apply these preferences onto a viewport's [`RenderOptions`].
    pub fn apply_to_options(&mut self, opts: &mut RenderOptions) {
        self.exposure = self.exposure.clamp(MIN_EXPOSURE, MAX_EXPOSURE);
        self.ui_scale = self.ui_scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE);
        opts.mode = self.view_mode;
        opts.show_grid = self.show_grid;
        opts.show_bones = self.show_bones;
        opts.background = self.backdrop.linear_rgb(self.custom_bg_srgb);
        opts.lighting = self.lighting.rig();
        opts.exposure = self.exposure;
    }

    /// Record a recently opened file (newest first, deduplicated, capped).
    pub fn push_recent(&mut self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        self.recent_files.retain(|p| p != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(MAX_RECENT_FILES);
    }

    /// Remove all entries from the recent files list.
    pub fn clear_recent(&mut self) {
        self.recent_files.clear();
    }

    /// Draw shared Model Lighting, Brightness, Custom Backdrop, and Reset Look controls.
    pub fn draw_look_controls(&mut self, ui: &mut egui::Ui, active_theme: ThemeKind) -> LookUpdate {
        let mut out = LookUpdate::default();
        ui.label(egui::RichText::new("Model Lighting").strong());
        for preset in LightingPreset::ALL {
            if ui
                .radio_value(&mut self.lighting, preset, preset.label())
                .changed()
            {
                out.changed = true;
                out.commit = true;
            }
        }
        ui.separator();
        let l = ui.label("Brightness");
        let slider = ui
            .add(
                egui::Slider::new(&mut self.exposure, MIN_EXPOSURE..=MAX_EXPOSURE)
                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0)),
            )
            .labelled_by(l.id);
        if slider.changed() {
            out.changed = true;
        }
        if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
            out.commit = true;
        }
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Custom backdrop:");
            let picker = ui.color_edit_button_srgb(&mut self.custom_bg_srgb);
            if picker.changed() {
                self.backdrop = BackdropPreset::Custom;
                out.changed = true;
                out.commit = true;
            }
        });
        ui.add_space(4.0);
        if ui.button("Reset look").clicked() {
            let def = ViewerPrefs::default();
            self.backdrop = active_theme.default_backdrop();
            self.lighting = def.lighting;
            self.exposure = def.exposure;
            self.view_mode = def.view_mode;
            out.changed = true;
            out.commit = true;
        }
        out
    }

    pub fn config_path() -> Option<PathBuf> {
        Some(config_base_dir()?.join("unrealizer").join("viewer.json"))
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let mut prefs: Self = serde_json::from_str(&raw).unwrap_or_default();
        prefs.exposure = prefs.exposure.clamp(MIN_EXPOSURE, MAX_EXPOSURE);
        prefs.ui_scale = prefs.ui_scale.clamp(MIN_UI_SCALE, MAX_UI_SCALE);
        prefs.recent_files.truncate(MAX_RECENT_FILES);
        prefs
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = non_empty_parent(path) {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if let Err(e) = std::fs::write(&tmp, json) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }

    /// Load saved preferences, or return clean studio defaults on missing/bad JSON.
    pub fn load() -> Self {
        Self::config_path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(path) = Self::config_path() {
            if let Err(err) = self.save_to(&path) {
                tracing::warn!("failed to save viewer prefs to {}: {err}", path.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip_and_fill_missing_fields() {
        let prefs = ViewerPrefs {
            theme: ThemeKind::Light,
            backdrop: BackdropPreset::Custom,
            custom_bg_srgb: [210, 215, 220],
            lighting: LightingPreset::SoftEven,
            exposure: 1.5,
            view_mode: ViewMode::Clay,
            show_grid: false,
            show_bones: true,
            show_output_log: true,
            ui_scale: 1.15,
            recent_files: vec![PathBuf::from("/games/UT2004/Animations/HumanFemaleA.ukx")],
            check_updates_on_startup: false,
            last_folder: Some(PathBuf::from("/games/UT2004")),
        };
        let json = serde_json::to_string(&prefs).unwrap();
        let parsed: ViewerPrefs = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, prefs);
        assert!(!parsed.check_updates_on_startup);
        assert!(parsed.show_output_log);
        assert!((parsed.ui_scale - 1.15).abs() < 1e-6);

        let partial: ViewerPrefs = serde_json::from_str(r#"{"theme":"WarmPaper"}"#).unwrap();
        assert_eq!(partial.theme, ThemeKind::WarmPaper);
        assert_eq!(partial.backdrop, BackdropPreset::StudioGrey);
        assert_eq!(partial.lighting, LightingPreset::StudioBright);
        assert!(!partial.show_output_log);
        assert!((partial.ui_scale - 1.0).abs() < 1e-6);
        assert!(partial.recent_files.is_empty());
        // Old prefs files without the field keep update checks on.
        assert!(partial.check_updates_on_startup);
        assert!(ViewerPrefs::default().check_updates_on_startup);
        let off: ViewerPrefs =
            serde_json::from_str(r#"{"check_updates_on_startup":false}"#).unwrap();
        assert!(!off.check_updates_on_startup);
    }

    #[test]
    fn recent_files_dedupes_newest_first_and_caps() {
        let mut prefs = ViewerPrefs::default();
        for i in 0..12 {
            prefs.push_recent(Path::new(&format!("pkg_{i}.ukx")));
        }
        assert_eq!(prefs.recent_files.len(), MAX_RECENT_FILES);
        assert_eq!(prefs.recent_files[0], PathBuf::from("pkg_11.ukx"));
        prefs.push_recent(Path::new("pkg_5.ukx"));
        assert_eq!(prefs.recent_files[0], PathBuf::from("pkg_5.ukx"));
        assert_eq!(prefs.recent_files.len(), MAX_RECENT_FILES);
        prefs.clear_recent();
        assert!(prefs.recent_files.is_empty());
    }

    #[test]
    fn save_and_load_atomic_clamps_exposure() {
        let dir = std::env::temp_dir().join(format!("unrealizer_prefs_{}", std::process::id()));
        let path = dir.join("viewer.json");
        let _ = std::fs::remove_dir_all(&dir);

        let prefs = ViewerPrefs {
            theme: ThemeKind::WarmPaper,
            backdrop: BackdropPreset::Custom,
            custom_bg_srgb: [200, 210, 220],
            exposure: 9.0,
            ..ViewerPrefs::default()
        };
        prefs.save_to(&path).unwrap();
        let loaded = ViewerPrefs::load_from(&path);
        assert_eq!(loaded.theme, ThemeKind::WarmPaper);
        assert!((loaded.exposure - MAX_EXPOSURE).abs() < 1e-6);

        let mut opts = RenderOptions::default();
        let mut copy = loaded.clone();
        copy.apply_to_options(&mut opts);
        assert!((opts.exposure - MAX_EXPOSURE).abs() < 1e-6);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Where the viewer saves its own files by default:
/// `Documents/Unrealizer/<sub>` (Linux honours `XDG_DOCUMENTS_DIR`), so
/// saves don't depend on the folder the app was started from. Falls back to
/// the working directory when no home folder is known.
pub fn user_output_dir(sub: &str) -> std::path::PathBuf {
    documents_dir()
        .map(|d| d.join("Unrealizer"))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        .join(sub)
}

/// The user's home folder (`HOME`, or `USERPROFILE` on Windows).
pub fn home_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from)
}

fn documents_dir() -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let home = home_dir()?;
    if !cfg!(windows) {
        if let Some(dir) = std::env::var_os("XDG_DOCUMENTS_DIR") {
            return Some(PathBuf::from(dir));
        }
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        if let Ok(text) = std::fs::read_to_string(config.join("user-dirs.dirs")) {
            if let Some(dir) = parse_xdg_documents(&text, &home) {
                return Some(dir);
            }
        }
    }
    Some(home.join("Documents"))
}

/// `XDG_DOCUMENTS_DIR="$HOME/Docs"` from a `user-dirs.dirs` file.
fn parse_xdg_documents(text: &str, home: &std::path::Path) -> Option<std::path::PathBuf> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("XDG_DOCUMENTS_DIR="))?;
    let value = line["XDG_DOCUMENTS_DIR=".len()..].trim_matches('"');
    let path = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None => std::path::PathBuf::from(value),
    };
    // XDG uses $HOME itself to mean "no documents folder".
    (path != home && !value.is_empty()).then_some(path)
}

#[cfg(test)]
mod output_dir_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn reads_the_documents_folder_from_user_dirs() {
        let home = Path::new("/home/u");
        let text =
            "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\n";
        assert_eq!(
            parse_xdg_documents(text, home),
            Some(home.join("Dokumente"))
        );
        assert_eq!(
            parse_xdg_documents("XDG_DOCUMENTS_DIR=\"$HOME/\"", home),
            None
        );
        assert_eq!(
            parse_xdg_documents("XDG_DOCUMENTS_DIR=\"/data/docs\"", home),
            Some(Path::new("/data/docs").to_path_buf())
        );
        assert!(user_output_dir("renders").ends_with("renders"));
    }

    #[test]
    fn non_empty_parent_skips_bare_filename() {
        assert_eq!(non_empty_parent(Path::new("viewer-bridge.json")), None);
        assert_eq!(
            non_empty_parent(Path::new("nested/viewer-bridge.json")),
            Some(Path::new("nested"))
        );
    }
}
