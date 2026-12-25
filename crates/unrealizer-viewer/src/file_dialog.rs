// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Non-blocking native OS file and folder pickers (Windows Explorer, Linux
//! XDG desktop portal, macOS Finder) backed by `rfd`.
//!
//! Dialogs run on a short-lived worker thread wrapped in `catch_unwind` and
//! wake the UI via `egui::Context::request_repaint`, so the 3D viewport never
//! stalls while the user browses and backend failures surface as warnings.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui;

/// File filters for opening any asset Unrealizer understands.
pub const UNREAL_ASSET_FILTERS: &[(&str, &[&str])] = &[
    (
        "Unreal Assets & Packages",
        &[
            "u", "utx", "ukx", "usx", "uax", "umx", "unr", "ut2", "ut3", "un2", "upk", "xxx",
            "pak", "utoc", "umod", "ut4mod", "umd", "uasset", "umap", "gltf", "glb", "psk", "psa",
            "gem", "3d", "mac", "lin", "dat", "pvr", "adx", "json", "png", "tga", "jpg", "jpeg",
            "dds", "wav", "ogg", "mp3", "uc", "ini", "int",
        ],
    ),
    (
        "3D Models (glTF / PSK / GEM)",
        &["gltf", "glb", "psk", "gem", "3d", "mac"],
    ),
    ("Recipes (.recipe.json)", &["json"]),
];

/// File filter for UE4/UE5 `.usmap` mapping files.
pub const USMAP_FILTERS: &[(&str, &[&str])] = &[("Unreal Mappings (.usmap)", &["usmap"])];

/// File filter for PNG / image renders.
pub const IMAGE_FILTERS: &[(&str, &[&str])] =
    &[("Images", &["png", "tga", "jpg", "jpeg", "hdr", "exr"])];

/// File filter for 3D printable exports.
pub const PRINT_FILTERS: &[(&str, &[&str])] = &[("3D Print Models", &["3mf", "stl", "obj"])];

/// What `ViewerApp` should do with a path picked from the app-level picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    OpenFile,
    OpenFolder,
    UsmapFile,
}

/// Outcome of a finished background OS dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialogOutcome {
    Picked(DialogKind, PathBuf),
    Failed(String),
}

type DialogResult = Result<Option<PathBuf>, String>;

/// App-level asynchronous file/folder picker (one dialog in flight at a time).
#[derive(Default)]
pub struct FilePicker {
    pending: Option<(DialogKind, mpsc::Receiver<DialogResult>)>,
}

impl FilePicker {
    pub fn is_busy(&self) -> bool {
        self.pending.is_some()
    }

    /// Return the picked path or error if the background OS dialog finished.
    pub fn poll(&mut self) -> Option<DialogOutcome> {
        let (kind, rx) = self.pending.as_ref()?;
        let kind = *kind;
        match rx.try_recv() {
            Ok(Ok(Some(path))) => {
                self.pending = None;
                Some(DialogOutcome::Picked(kind, path))
            }
            Ok(Ok(None)) => {
                self.pending = None;
                None
            }
            Ok(Err(err)) => {
                self.pending = None;
                Some(DialogOutcome::Failed(err))
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                Some(DialogOutcome::Failed(
                    "File dialog closed unexpectedly; paste or drag-and-drop a path instead."
                        .into(),
                ))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }

    pub fn pick_file(
        &mut self,
        ctx: &egui::Context,
        kind: DialogKind,
        title: &str,
        start_dir: Option<&Path>,
        filters: &[(&str, &[&str])],
    ) {
        if self.is_busy() {
            return;
        }
        let rx = spawn_pick_file(ctx.clone(), title, start_dir, filters);
        self.pending = Some((kind, rx));
    }

    pub fn pick_folder(
        &mut self,
        ctx: &egui::Context,
        kind: DialogKind,
        title: &str,
        start_dir: Option<&Path>,
    ) {
        if self.is_busy() {
            return;
        }
        let rx = spawn_pick_folder(ctx.clone(), title, start_dir);
        self.pending = Some((kind, rx));
    }
}

/// Reusable inline Browse picker for sub-panels (builders, photo mode, print).
///
/// Tracks one in-flight OS dialog tagged by a caller-chosen slot ID so any
/// panel can attach a `📂` Browse button next to its path text boxes without
/// blocking the UI thread. Unclaimed results expire after one frame so a
/// result cannot silently rewrite a field after switching tabs and back.
#[derive(Default)]
pub struct InlinePicker {
    pending: Option<(u64, mpsc::Receiver<DialogResult>)>,
    ready: Option<(u64, PathBuf, u64)>,
}

impl InlinePicker {
    /// Discard the result when the document that requested it has changed.
    pub fn cancel(&mut self, slot: u64) {
        if self.pending.as_ref().is_some_and(|(id, _)| *id == slot) {
            self.pending = None;
        }
        if self.ready.as_ref().is_some_and(|(id, _, _)| *id == slot) {
            self.ready = None;
        }
    }

    fn poll_internal(&mut self, frame_nr: u64) {
        if let Some((_, _, born)) = self.ready {
            if frame_nr > born.saturating_add(1) {
                self.ready = None;
            }
        }
        let Some((id, rx)) = self.pending.as_ref() else {
            return;
        };
        let id = *id;
        match rx.try_recv() {
            Ok(Ok(Some(path))) => {
                self.pending = None;
                self.ready = Some((id, path, frame_nr));
            }
            Ok(Ok(None)) => {
                self.pending = None;
            }
            Ok(Err(err)) => {
                tracing::warn!("Inline file picker unavailable: {err}");
                self.pending = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn take_ready(&mut self, slot: u64, frame_nr: u64) -> Option<PathBuf> {
        self.poll_internal(frame_nr);
        if self.ready.as_ref().is_some_and(|(id, _, _)| *id == slot) {
            self.ready.take().map(|(_, p, _)| p)
        } else {
            None
        }
    }

    /// Open a save-file dialog programmatically on `slot` (if no dialog is in flight).
    pub fn start_save_file(
        &mut self,
        ctx: &egui::Context,
        slot: u64,
        title: &str,
        start_dir: Option<&Path>,
        default_name: Option<&str>,
        filters: &[(&str, &[&str])],
    ) -> bool {
        if self.pending.is_some() {
            return false;
        }
        let rx = spawn_save_file(ctx.clone(), title, start_dir, default_name, filters);
        self.pending = Some((slot, rx));
        true
    }

    /// Take a finished dialog result for `slot`, if one arrived this frame.
    pub fn poll_slot(&mut self, ctx: &egui::Context, slot: u64) -> Option<PathBuf> {
        self.take_ready(slot, ctx.cumulative_frame_nr())
    }

    #[cfg(test)]
    pub(crate) fn queue_test_result(&mut self, slot: u64, path: PathBuf) {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(Ok(Some(path)));
        self.pending = Some((slot, rx));
    }

    /// Draw a compact `📂` button that picks a folder and writes it into `target`.
    /// Returns `true` on the frame `target` was updated.
    pub fn pick_folder_button(
        &mut self,
        ui: &mut egui::Ui,
        slot: u64,
        target: &mut String,
        title: &str,
        tip: &str,
    ) -> bool {
        let mut updated = false;
        let frame_nr = ui.ctx().cumulative_frame_nr();
        if let Some(path) = self.take_ready(slot, frame_nr) {
            *target = path.display().to_string();
            updated = true;
        }
        let btn = ui
            .add_enabled(self.pending.is_none(), egui::Button::new("📂"))
            .on_hover_text(tip);
        if btn.clicked() {
            let start = existing_dir_hint(target);
            let rx = spawn_pick_folder(ui.ctx().clone(), title, start.as_deref());
            self.pending = Some((slot, rx));
        }
        updated
    }

    /// Draw a compact `📂` button that picks a save destination and writes it into `target`.
    /// Returns `true` on the frame `target` was updated.
    pub fn save_file_button(
        &mut self,
        ui: &mut egui::Ui,
        slot: u64,
        target: &mut String,
        title: &str,
        filters: &[(&str, &[&str])],
        tip: &str,
    ) -> bool {
        let mut updated = false;
        let frame_nr = ui.ctx().cumulative_frame_nr();
        if let Some(path) = self.take_ready(slot, frame_nr) {
            *target = path.display().to_string();
            updated = true;
        }
        let btn = ui
            .add_enabled(self.pending.is_none(), egui::Button::new("📂"))
            .on_hover_text(tip);
        if btn.clicked() {
            let start = existing_dir_hint(target);
            let name = Path::new(target.trim())
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            let rx = spawn_save_file(
                ui.ctx().clone(),
                title,
                start.as_deref(),
                name.as_deref(),
                filters,
            );
            self.pending = Some((slot, rx));
        }
        updated
    }

    /// Like [`Self::save_file_button`] but picks an existing file to open.
    pub fn open_file_button(
        &mut self,
        ui: &mut egui::Ui,
        slot: u64,
        target: &mut String,
        title: &str,
        filters: &[(&str, &[&str])],
        tip: &str,
    ) -> bool {
        let mut updated = false;
        let frame_nr = ui.ctx().cumulative_frame_nr();
        if let Some(path) = self.take_ready(slot, frame_nr) {
            *target = path.display().to_string();
            updated = true;
        }
        let btn = ui
            .add_enabled(self.pending.is_none(), egui::Button::new("📂"))
            .on_hover_text(tip);
        if btn.clicked() {
            let start = existing_dir_hint(target);
            let rx = spawn_pick_file(ui.ctx().clone(), title, start.as_deref(), filters);
            self.pending = Some((slot, rx));
        }
        updated
    }
}

/// Resolve an existing directory to start the OS dialog in from a path string
/// (using the parent when the string points to a file or non-existent leaf).
pub(crate) fn existing_dir_hint(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_dir() {
        return Some(path);
    }
    path.parent()
        .filter(|p| !p.as_os_str().is_empty() && p.is_dir())
        .map(Path::to_path_buf)
}

fn owned_filters(filters: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    filters
        .iter()
        .map(|(name, exts)| {
            (
                (*name).to_string(),
                exts.iter().map(|e| (*e).to_string()).collect(),
            )
        })
        .collect()
}

/// Normalize a dialog start directory to an existing absolute path without a
/// Windows verbatim (`\\?\`) prefix, because both XDG Desktop Portal on Linux
/// and `SHCreateItemFromParsingName` on Windows reject relative paths.
pub(crate) fn normalize_dialog_dir(dir: &Path) -> Option<PathBuf> {
    let abs = if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(dir)
    };
    if !abs.is_dir() {
        return None;
    }
    #[cfg(windows)]
    {
        if let Some(s) = abs.to_str() {
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                return Some(PathBuf::from(stripped));
            }
        }
    }
    Some(abs)
}

fn build_dialog(
    title: String,
    start_dir: Option<PathBuf>,
    filters: Vec<(String, Vec<String>)>,
) -> rfd::FileDialog {
    let mut dlg = rfd::FileDialog::new().set_title(title);
    if let Some(dir) = start_dir.and_then(|d| normalize_dialog_dir(&d)) {
        dlg = dlg.set_directory(dir);
    }
    for (name, exts) in &filters {
        let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
        dlg = dlg.add_filter(name, &refs);
    }
    dlg
}

fn run_dialog_safely(f: impl FnOnce() -> Option<PathBuf>) -> DialogResult {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|_| {
        "System file picker is not available here — paste a path or drag and drop a file instead."
            .to_string()
    })
}

fn spawn_pick_file(
    ctx: egui::Context,
    title: &str,
    start_dir: Option<&Path>,
    filters: &[(&str, &[&str])],
) -> mpsc::Receiver<DialogResult> {
    let (tx, rx) = mpsc::channel();
    let title = title.to_string();
    let start_dir = start_dir.map(Path::to_path_buf);
    let filters = owned_filters(filters);
    std::thread::spawn(move || {
        let res = run_dialog_safely(|| build_dialog(title, start_dir, filters).pick_file());
        let _ = tx.send(res);
        ctx.request_repaint();
    });
    rx
}

fn spawn_save_file(
    ctx: egui::Context,
    title: &str,
    start_dir: Option<&Path>,
    default_name: Option<&str>,
    filters: &[(&str, &[&str])],
) -> mpsc::Receiver<DialogResult> {
    let (tx, rx) = mpsc::channel();
    let title = title.to_string();
    let start_dir = start_dir.map(Path::to_path_buf);
    let default_name = default_name.map(str::to_string);
    let filters = owned_filters(filters);
    std::thread::spawn(move || {
        let res = run_dialog_safely(|| {
            let mut dlg = build_dialog(title, start_dir, filters);
            if let Some(name) = default_name.filter(|n| !n.is_empty()) {
                dlg = dlg.set_file_name(name);
            }
            dlg.save_file()
        });
        let _ = tx.send(res);
        ctx.request_repaint();
    });
    rx
}

fn spawn_pick_folder(
    ctx: egui::Context,
    title: &str,
    start_dir: Option<&Path>,
) -> mpsc::Receiver<DialogResult> {
    let (tx, rx) = mpsc::channel();
    let title = title.to_string();
    let start_dir = start_dir.map(Path::to_path_buf);
    std::thread::spawn(move || {
        let res = run_dialog_safely(|| build_dialog(title, start_dir, Vec::new()).pick_folder());
        let _ = tx.send(res);
        ctx.request_repaint();
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_dir_hint_uses_parent_for_files_and_none_for_missing() {
        let dir = std::env::temp_dir().join(format!("unrealizer-fd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.ukx");
        std::fs::write(&file, b"").unwrap();

        assert_eq!(
            existing_dir_hint(&dir.display().to_string()),
            Some(dir.clone())
        );
        assert_eq!(
            existing_dir_hint(&file.display().to_string()),
            Some(dir.clone())
        );
        assert_eq!(
            existing_dir_hint(&dir.join("new_file.json").display().to_string()),
            Some(dir.clone())
        );
        assert_eq!(existing_dir_hint(""), None);
        assert_eq!(existing_dir_hint("   "), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_picker_polls_result_and_clears_busy() {
        let mut picker = FilePicker::default();
        assert!(!picker.is_busy());
        assert_eq!(picker.poll(), None);

        let (tx, rx) = mpsc::channel();
        picker.pending = Some((DialogKind::OpenFile, rx));
        assert!(picker.is_busy());
        assert_eq!(picker.poll(), None);

        let target = std::env::temp_dir().join("picked.ukx");
        tx.send(Ok(Some(target.clone()))).unwrap();
        assert_eq!(
            picker.poll(),
            Some(DialogOutcome::Picked(DialogKind::OpenFile, target))
        );
        assert!(!picker.is_busy());
    }

    #[test]
    fn a23_cancel_discards_late_and_ready_save_paths() {
        let mut picker = InlinePicker::default();
        let (tx, rx) = mpsc::channel();
        picker.pending = Some((3, rx));
        picker.cancel(3);
        assert!(tx.send(Ok(Some("old.movie".into()))).is_err());
        picker.ready = Some((3, "old.movie".into(), 10));
        picker.cancel(3);
        assert_eq!(picker.take_ready(3, 10), None);
    }

    #[test]
    fn inline_picker_delivers_only_to_matching_slot_and_expires_unclaimed() {
        let mut picker = InlinePicker::default();
        let (tx, rx) = mpsc::channel();
        picker.pending = Some((42, rx));
        let path = std::env::temp_dir().join("out");
        tx.send(Ok(Some(path.clone()))).unwrap();

        assert_eq!(picker.take_ready(99, 10), None);
        assert_eq!(picker.take_ready(42, 10), Some(path.clone()));
        assert_eq!(picker.take_ready(42, 11), None);

        // Unclaimed results expire if the original panel is not drawn within a frame.
        let (tx2, rx2) = mpsc::channel();
        picker.pending = Some((42, rx2));
        tx2.send(Ok(Some(path))).unwrap();
        assert_eq!(picker.take_ready(99, 20), None);
        assert_eq!(picker.take_ready(42, 22), None);
    }

    #[test]
    fn run_dialog_safely_catches_panics() {
        let res = run_dialog_safely(|| panic!("simulated portal failure"));
        assert!(res.is_err());
    }
}
