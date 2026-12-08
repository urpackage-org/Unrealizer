// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Floating picker window and async loader for choosing textures, shaders,
//! and materials per model slot.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui::{self, RichText};

use crate::loaders::{self, PackageEntry, ResolvedSlotMaterial};
use crate::scene::ViewMaterial;
use crate::theme;

/// Events emitted by [`MaterialPicker`] when a texture, shader, or material
/// finishes loading (or fails).
pub enum MaterialPickerEvent {
    Apply {
        slot: usize,
        material: ViewMaterial,
        summary: Option<String>,
        source_label: String,
    },
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ClassFilter {
    #[default]
    All,
    Materials,
    Textures,
}

impl ClassFilter {
    fn label(self) -> &'static str {
        match self {
            ClassFilter::All => "All",
            ClassFilter::Materials => "Shaders / Materials",
            ClassFilter::Textures => "Textures",
        }
    }

    fn matches(self, class: &str) -> bool {
        match self {
            ClassFilter::All => true,
            ClassFilter::Materials => loaders::is_material_class(class),
            ClassFilter::Textures => loaders::is_texture_class(class),
        }
    }
}

struct CandidateResult {
    gen: u64,
    packages: Vec<PathBuf>,
}

struct ListResult {
    path: PathBuf,
    result: Result<Vec<PackageEntry>, String>,
}

struct ApplyResult {
    scope_gen: u64,
    slot_gen: u64,
    slot: usize,
    source_label: String,
    result: Result<ResolvedSlotMaterial, String>,
}

/// Interactive texture / shader / material picker + async slot assignment
/// worker.
pub struct MaterialPicker {
    pub open: bool,
    target_slot: usize,
    source_model_path: Option<PathBuf>,
    packages: Vec<PathBuf>,
    selected_package: Option<PathBuf>,
    pkg_filter: String,
    entry_filter: String,
    class_filter: ClassFilter,
    custom_path: String,
    cand_tx: mpsc::Sender<CandidateResult>,
    cand_rx: mpsc::Receiver<CandidateResult>,
    cand_gen: u64,
    pending_candidates: bool,
    listings: HashMap<PathBuf, Result<Vec<PackageEntry>, String>>,
    pending_lists: HashSet<PathBuf>,
    list_tx: mpsc::Sender<ListResult>,
    list_rx: mpsc::Receiver<ListResult>,
    apply_tx: mpsc::Sender<ApplyResult>,
    apply_rx: mpsc::Receiver<ApplyResult>,
    scope_gen: u64,
    apply_gen: u64,
    slot_gens: HashMap<usize, u64>,
    pending_slots: HashMap<usize, String>,
    loading_label: Option<String>,
    last_error: Option<String>,
}

impl Default for MaterialPicker {
    fn default() -> Self {
        let (cand_tx, cand_rx) = mpsc::channel();
        let (list_tx, list_rx) = mpsc::channel();
        let (apply_tx, apply_rx) = mpsc::channel();
        Self {
            open: false,
            target_slot: 0,
            source_model_path: None,
            packages: Vec::new(),
            selected_package: None,
            pkg_filter: String::new(),
            entry_filter: String::new(),
            class_filter: ClassFilter::default(),
            custom_path: String::new(),
            cand_tx,
            cand_rx,
            cand_gen: 0,
            pending_candidates: false,
            listings: HashMap::new(),
            pending_lists: HashSet::new(),
            list_tx,
            list_rx,
            apply_tx,
            apply_rx,
            scope_gen: 0,
            apply_gen: 0,
            slot_gens: HashMap::new(),
            pending_slots: HashMap::new(),
            loading_label: None,
            last_error: None,
        }
    }
}

impl MaterialPicker {
    /// Cancel any in-flight slot material applies (call whenever the active
    /// scene or model changes so late results never land on a new model).
    pub fn invalidate_pending(&mut self) {
        self.scope_gen = self.scope_gen.wrapping_add(1);
        self.slot_gens.clear();
        self.pending_slots.clear();
        self.loading_label = None;
    }

    /// Open the picker window targeting `slot`, refreshing candidate packages
    /// asynchronously if the active model changed.
    pub fn open_for_slot(&mut self, ctx: &egui::Context, slot: usize, model_path: Option<&Path>) {
        self.open = true;
        self.target_slot = slot;
        self.last_error = None;

        let next_path = model_path.map(Path::to_path_buf);
        if self.source_model_path != next_path {
            self.source_model_path = next_path.clone();
            self.packages.clear();
            self.selected_package = None;
            self.cand_gen = self.cand_gen.wrapping_add(1);
            if let Some(path) = next_path {
                self.pending_candidates = true;
                let gen = self.cand_gen;
                let tx = self.cand_tx.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let packages = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        loaders::candidate_material_packages(&path)
                    }))
                    .unwrap_or_default();
                    let _ = tx.send(CandidateResult { gen, packages });
                    ctx.request_repaint();
                });
            } else {
                self.pending_candidates = false;
            }
        } else if let Some(pkg) = self.selected_package.clone() {
            self.ensure_listed(ctx, &pkg);
        }
    }

    /// Load a texture, shader, material, or loose image in the background and
    /// emit [`MaterialPickerEvent::Apply`] when ready.
    pub fn assign(
        &mut self,
        ctx: &egui::Context,
        slot: usize,
        path: PathBuf,
        object: Option<PackageEntry>,
        archive_entry: Option<String>,
    ) {
        self.apply_gen = self.apply_gen.wrapping_add(1);
        let slot_gen = self.apply_gen;
        let scope_gen = self.scope_gen;
        let source_label = match (&archive_entry, &object) {
            (Some(entry), _) => format!("{} › {entry}", file_name(&path)),
            (None, Some(obj)) => format!("{} › {}", file_name(&path), obj.name),
            (None, None) => file_name(&path),
        };
        self.slot_gens.insert(slot, slot_gen);
        self.pending_slots.insert(slot, source_label.clone());
        self.loading_label = Some(format!("Loading {source_label}…"));
        self.last_error = None;

        let tx = self.apply_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match archive_entry {
                    Some(entry) => loaders::load_slot_material_from_archive(&path, &entry),
                    None => loaders::load_slot_material(&path, object.as_ref()),
                }
                .map_err(|e| format!("{e:#}"))
            })) {
                Ok(r) => r,
                Err(_) => Err("internal panic while loading material".into()),
            };
            let _ = tx.send(ApplyResult {
                scope_gen,
                slot_gen,
                slot,
                source_label,
                result: res,
            });
            ctx.request_repaint();
        });
    }

    /// Drain background candidate scans, package listings, and material-load
    /// results. Call every frame so right-click Content Browser and 2D-view
    /// assignments complete even while the picker window is closed.
    pub fn poll(&mut self, ctx: &egui::Context) -> Vec<MaterialPickerEvent> {
        while let Ok(cand) = self.cand_rx.try_recv() {
            if cand.gen != self.cand_gen {
                continue;
            }
            self.pending_candidates = false;
            for p in cand.packages {
                if !self.packages.contains(&p) {
                    self.packages.push(p);
                }
            }
            if self.selected_package.is_none() {
                self.selected_package = self
                    .packages
                    .iter()
                    .find(|p| {
                        p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("utx"))
                    })
                    .cloned()
                    .or_else(|| self.packages.first().cloned());
                if let Some(pkg) = self.selected_package.clone() {
                    self.ensure_listed(ctx, &pkg);
                }
            }
        }

        while let Ok(item) = self.list_rx.try_recv() {
            self.pending_lists.remove(&item.path);
            self.listings.insert(item.path, item.result);
        }

        let mut events = Vec::new();
        while let Ok(done) = self.apply_rx.try_recv() {
            if done.scope_gen != self.scope_gen
                || self.slot_gens.get(&done.slot) != Some(&done.slot_gen)
            {
                continue;
            }
            self.slot_gens.remove(&done.slot);
            self.pending_slots.remove(&done.slot);
            self.loading_label = self
                .pending_slots
                .values()
                .next()
                .map(|lbl| format!("Loading {lbl}…"));

            match done.result {
                Ok(resolved) => {
                    self.last_error = None;
                    events.push(MaterialPickerEvent::Apply {
                        slot: done.slot,
                        material: resolved.material,
                        summary: resolved.summary,
                        source_label: done.source_label,
                    });
                }
                Err(err) => {
                    let msg = format!("{}: {err}", done.source_label);
                    self.last_error = Some(msg.clone());
                    events.push(MaterialPickerEvent::Error(msg));
                }
            }
        }
        events
    }

    pub fn is_loading(&self) -> bool {
        self.pending_candidates || self.loading_label.is_some() || !self.pending_lists.is_empty()
    }

    fn ensure_listed(&mut self, ctx: &egui::Context, path: &Path) {
        if self.listings.contains_key(path) || self.pending_lists.contains(path) {
            return;
        }
        let path_buf = path.to_path_buf();
        self.pending_lists.insert(path_buf.clone());
        let tx = self.list_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                loaders::list_package_materials(&path_buf).map_err(|e| format!("{e:#}"))
            })) {
                Ok(r) => r,
                Err(_) => Err("internal panic while listing package materials".into()),
            };
            let _ = tx.send(ListResult {
                path: path_buf,
                result,
            });
            ctx.request_repaint();
        });
    }

    fn select_or_add_custom(&mut self, ctx: &egui::Context) {
        let trimmed = self.custom_path.trim().trim_matches('"');
        if trimmed.is_empty() {
            return;
        }
        let path = PathBuf::from(trimmed);
        if !path.is_file() {
            self.last_error = Some(format!("File not found: {}", path.display()));
            return;
        }
        if loaders::is_image_file(&path) {
            self.assign(ctx, self.target_slot, path, None, None);
            return;
        }
        if !loaders::is_expandable_package(&path) {
            self.last_error = Some(format!(
                "Unsupported file type for material picking: {}",
                file_name(&path)
            ));
            return;
        }
        if !self.packages.contains(&path) {
            self.packages.insert(0, path.clone());
        }
        self.selected_package = Some(path.clone());
        self.listings.remove(&path);
        self.ensure_listed(ctx, &path);
        self.last_error = None;
    }

    /// Draw the floating picker window when `self.open` is true.
    pub fn ui(&mut self, ctx: &egui::Context, slot_names: &[String]) -> Vec<MaterialPickerEvent> {
        let mut events = Vec::new();
        if !self.open {
            return events;
        }
        if slot_names.is_empty() {
            self.open = false;
            return events;
        }
        if self.target_slot >= slot_names.len() {
            self.target_slot = 0;
        }

        let mut open = self.open;
        let mut clicked_package: Option<PathBuf> = None;
        let mut clicked_entry: Option<(PathBuf, PackageEntry)> = None;
        let mut load_custom = false;

        egui::Window::new("Choose Texture / Shader")
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_width(680.0)
            .default_height(460.0)
            .min_width(480.0)
            .min_height(320.0)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Target slot:");
                    let current_name = slot_names
                        .get(self.target_slot)
                        .map(String::as_str)
                        .unwrap_or("Slot");
                    egui::ComboBox::from_id_salt("material_picker_slot")
                        .selected_text(format!("Slot {} · {current_name}", self.target_slot))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for (i, name) in slot_names.iter().enumerate() {
                                ui.selectable_value(
                                    &mut self.target_slot,
                                    i,
                                    format!("Slot {i} · {name}"),
                                );
                            }
                        });
                    if let Some(loading) = &self.loading_label {
                        ui.label(RichText::new(loading).size(11.0).color(theme::text_dim()));
                    } else if let Some(err) = &self.last_error {
                        ui.label(RichText::new(err).size(11.0).color(theme::error()));
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.custom_path)
                            .desired_width(ui.available_width() - 56.0)
                            .hint_text("Path to .utx / .upk / .uasset / .png / .tga…"),
                    );
                    if (edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))
                        || ui.button("Load").clicked()
                    {
                        load_custom = true;
                    }
                });

                ui.separator();

                let body_h = (ui.available_height() - 26.0).max(160.0);
                let pkg_filter = self.pkg_filter.to_ascii_lowercase();
                let entry_filter = self.entry_filter.to_ascii_lowercase();

                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), body_h),
                    egui::Layout::left_to_right(egui::Align::Min),
                    |ui| {
                        // Left column: nearby / loaded packages.
                        ui.vertical(|ui| {
                            ui.set_width(230.0);
                            ui.label(RichText::new("Packages").strong().color(theme::text_bright()));
                            ui.add(
                                egui::TextEdit::singleline(&mut self.pkg_filter)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("🔍 Filter packages"),
                            );
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .id_salt("material_picker_packages")
                                .max_height(body_h - 48.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    if self.pending_candidates {
                                        ui.label(
                                            RichText::new("Scanning nearby packages…")
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                        );
                                    } else if self.packages.is_empty() {
                                        ui.label(
                                            RichText::new(
                                                "No sibling packages found. Paste a package or image path above.",
                                            )
                                            .size(11.0)
                                            .color(theme::text_dim()),
                                        );
                                    }
                                    for pkg in &self.packages {
                                        let label = file_name(pkg);
                                        if !pkg_filter.is_empty()
                                            && !label.to_ascii_lowercase().contains(&pkg_filter)
                                        {
                                            continue;
                                        }
                                        let selected = self.selected_package.as_ref() == Some(pkg);
                                        let resp = ui
                                            .selectable_label(selected, &label)
                                            .on_hover_text(pkg.display().to_string());
                                        if resp.clicked() {
                                            clicked_package = Some(pkg.clone());
                                        }
                                    }
                                });
                        });

                        ui.separator();

                        // Right column: textures, shaders, and materials inside the chosen package.
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                for cf in [
                                    ClassFilter::All,
                                    ClassFilter::Materials,
                                    ClassFilter::Textures,
                                ] {
                                    ui.selectable_value(&mut self.class_filter, cf, cf.label());
                                }
                            });
                            ui.add(
                                egui::TextEdit::singleline(&mut self.entry_filter)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("🔍 Filter textures & shaders"),
                            );
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .id_salt("material_picker_entries")
                                .max_height(body_h - 54.0)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let Some(pkg) = &self.selected_package else {
                                        ui.label(
                                            RichText::new("Select a package on the left.")
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                        );
                                        return;
                                    };
                                    if self.pending_lists.contains(pkg) {
                                        ui.label(
                                            RichText::new("Reading package exports…")
                                                .size(11.0)
                                                .color(theme::text_dim()),
                                        );
                                        return;
                                    }
                                    match self.listings.get(pkg) {
                                        Some(Ok(entries)) => {
                                            let mut shown = 0usize;
                                            for entry in entries {
                                                if !self.class_filter.matches(&entry.class) {
                                                    continue;
                                                }
                                                if !entry_filter.is_empty()
                                                    && !entry
                                                        .name
                                                        .to_ascii_lowercase()
                                                        .contains(&entry_filter)
                                                    && !entry
                                                        .class
                                                        .to_ascii_lowercase()
                                                        .contains(&entry_filter)
                                                {
                                                    continue;
                                                }
                                                shown += 1;
                                                let icon = if loaders::is_texture_class(&entry.class) {
                                                    "🖼"
                                                } else {
                                                    "🎨"
                                                };
                                                let r = ui.horizontal(|ui| {
                                                    let btn = ui.selectable_label(
                                                        false,
                                                        format!("{icon} {}", entry.name),
                                                    );
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(&entry.class)
                                                                    .size(11.0)
                                                                    .color(theme::text_dim()),
                                                            );
                                                        },
                                                    );
                                                    btn
                                                });
                                                if r.inner.clicked() {
                                                    clicked_entry =
                                                        Some((pkg.clone(), entry.clone()));
                                                }
                                            }
                                            if shown == 0 {
                                                ui.label(
                                                    RichText::new(
                                                        "No matching textures or shaders in this package.",
                                                    )
                                                    .size(11.0)
                                                    .color(theme::text_dim()),
                                                );
                                            }
                                        }
                                        Some(Err(err)) => {
                                            ui.label(
                                                RichText::new(err).size(11.0).color(theme::error()),
                                            );
                                        }
                                        None => {}
                                    }
                                });
                        });
                    },
                );

                ui.separator();
                ui.label(
                    RichText::new(
                        "Tip: you can also right-click any texture, shader, or image in the Content Browser to apply it to a slot.",
                    )
                    .size(11.0)
                    .color(theme::text_dim()),
                );
            });

        self.open = open;

        if load_custom {
            self.select_or_add_custom(ctx);
        }
        if let Some(pkg) = clicked_package {
            self.selected_package = Some(pkg.clone());
            self.ensure_listed(ctx, &pkg);
        }
        if let Some((pkg, entry)) = clicked_entry {
            self.assign(ctx, self.target_slot, pkg, Some(entry), None);
        }

        events.extend(self.poll(ctx));
        events
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_filter_distinguishes_materials_and_textures() {
        assert!(ClassFilter::All.matches("Texture"));
        assert!(ClassFilter::All.matches("Shader"));
        assert!(ClassFilter::Materials.matches("Shader"));
        assert!(ClassFilter::Materials.matches("FinalBlend"));
        assert!(ClassFilter::Materials.matches("Combiner"));
        assert!(!ClassFilter::Materials.matches("Texture2D"));
        assert!(ClassFilter::Textures.matches("Texture"));
        assert!(ClassFilter::Textures.matches("Texture2D"));
        assert!(!ClassFilter::Textures.matches("Shader"));
    }
}
