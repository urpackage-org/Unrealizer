// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! "3D Print" window: a step-by-step flow from the open asset to a printable
//! file (pose → size → make printable → split → colour & save), with a
//! preview in the viewport that paints too-thin walls red.
//!
//! All the work happens in `unrealizer-print` on background threads; this
//! module only holds the form state and turns results into [`ViewMesh`]es.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui::{self, RichText};
use unrealizer_core::export::gltf::sanitize_file_stem;
use unrealizer_print::{
    color, pose, thickness, AnimationInfo, BaseOptions, BaseShape, ColorMode, Format, Pose,
    PrintJob, PrintOptions, PrintReport, Size, SolidMode, SolidOptions, Source, Split,
};

use crate::builder::ShownMix;
use crate::scene::{AssetKind, ViewMaterial, ViewMesh, ViewSection};
use crate::theme;

/// What the app should do after the panel ran.
pub enum PrintAction {
    /// Show this preview instead of the asset.
    ShowPreview(Box<ViewMesh>),
    /// Put the asset back.
    RestoreAsset,
    /// A line for the output log (ok, text).
    Log(bool, String),
    /// A file was written.
    Saved(crate::saved::Saved),
}

enum Msg {
    Staged(Source, anyhow::Result<(PathBuf, Vec<AnimationInfo>)>),
    Preview(anyhow::Result<(ViewMesh, Box<PrintReport>)>),
    Exported(anyhow::Result<PrintReport>),
}

const SIZES: [(&str, f32); 4] = [
    ("Tabletop miniature · 32 mm", 32.0),
    ("Action figure · 100 mm", 100.0),
    ("Display statue · 200 mm", 200.0),
    ("Custom", 0.0),
];

const BEDS: [(&str, [f32; 3]); 4] = [
    ("Bambu Lab / Prusa MK4 · 250×210×220", [250.0, 210.0, 220.0]),
    ("Ender 3 class · 220×220×250", [220.0, 220.0, 250.0]),
    ("Resin (Saturn class) · 218×123×250", [218.0, 123.0, 250.0]),
    ("Custom", [0.0; 3]),
];

#[derive(Clone, Copy, PartialEq)]
enum SplitChoice {
    None,
    Pieces,
    FitBed,
    CutAt,
}

pub struct PrintPanel {
    pub open: bool,
    source: Option<Source>,
    /// The mix `source` stands for, when it is not a file.
    mix: Option<ShownMix>,
    modified: Option<std::time::SystemTime>,
    request: u64,
    gltf: Option<PathBuf>,
    work: Option<PathBuf>,
    anims: Vec<AnimationInfo>,
    /// `None` = rest pose.
    anim: Option<usize>,
    frame: usize,
    size_preset: usize,
    height_mm: f32,
    resin: bool,
    base: Option<BaseShape>,
    solid: SolidMode,
    detail_mm: f32,
    auto_detail: bool,
    thicken_mm: f32,
    split: SplitChoice,
    bed_preset: usize,
    bed: [f32; 3],
    cut_height: f32,
    color: ColorMode,
    palette: u8,
    format: Format,
    output: String,
    suggested: Option<PathBuf>,
    pending_exports: Vec<(u64, PathBuf)>,
    busy: Option<&'static str>,
    previewing: bool,
    report: Option<PrintReport>,
    error: Option<String>,
    tx: mpsc::Sender<(u64, Msg)>,
    rx: mpsc::Receiver<(u64, Msg)>,
    picker: crate::file_dialog::InlinePicker,
}

impl Default for PrintPanel {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        PrintPanel {
            open: false,
            source: None,
            mix: None,
            modified: None,
            request: 0,
            gltf: None,
            work: None,
            anims: Vec::new(),
            anim: None,
            frame: 0,
            size_preset: 1,
            height_mm: 100.0,
            resin: false,
            base: Some(BaseShape::Round),
            solid: SolidMode::Auto,
            detail_mm: 0.25,
            auto_detail: true,
            thicken_mm: 0.0,
            split: SplitChoice::None,
            bed_preset: 0,
            bed: BEDS[0].1,
            cut_height: 50.0,
            color: ColorMode::Texture,
            palette: 4,
            format: Format::ThreeMf,
            output: String::new(),
            suggested: None,
            pending_exports: Vec::new(),
            busy: None,
            previewing: false,
            report: None,
            error: None,
            tx,
            rx,
            picker: crate::file_dialog::InlinePicker::default(),
        }
    }
}

impl Drop for PrintPanel {
    fn drop(&mut self) {
        if let Some(w) = self.work.take() {
            let _ = std::fs::remove_dir_all(w);
        }
    }
}

const SAVE_AS_SLOT: u64 = 1;

impl PrintPanel {
    fn invalidate_request(&mut self) {
        self.request = self.request.wrapping_add(1);
        self.busy = None;
    }

    /// Drop any active or pending preview when a different model or mix takes over.
    pub fn invalidate_preview(&mut self) {
        self.invalidate_request();
        self.picker.cancel(SAVE_AS_SLOT);
        self.previewing = false;
        self.source = None;
        self.mix = None;
        self.modified = None;
        self.gltf = None;
        self.anims.clear();
        self.anim = None;
        self.frame = 0;
        self.report = None;
        self.error = None;
    }

    fn back_to_asset(&mut self, actions: &mut Vec<PrintAction>) {
        self.invalidate_request();
        if self.previewing {
            self.previewing = false;
            actions.push(PrintAction::RestoreAsset);
        }
    }

    fn same_source(&self, source: &Source) -> bool {
        self.source.as_ref().is_some_and(|s| {
            s.path == source.path
                && s.asset == source.asset
                && s.export_index == source.export_index
        })
    }

    /// Open the window for `path` (and an object inside a package).
    pub fn open_for(&mut self, ctx: &egui::Context, path: &Path, object: Option<String>) {
        self.open_for_entry(ctx, path, object, None);
    }

    /// Open the window for `path` and an optional package export index.
    pub fn open_for_entry(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        object: Option<String>,
        export_index: Option<usize>,
    ) {
        self.open = true;
        let source = Source {
            path: path.to_path_buf(),
            asset: object,
            export_index,
            skins: Vec::new(),
        };
        if self.begin_stage(&source) {
            self.stage(ctx, source, None);
        }
    }

    /// Open the window for the mix a builder shows.
    pub fn open_for_mix(&mut self, ctx: &egui::Context, mix: &ShownMix) {
        self.open = true;
        let source = Source {
            asset: Some(mix.name.clone()),
            ..Default::default()
        };
        if self.same_source(&source)
            && self.mix.as_ref() == Some(mix)
            && (self.gltf.is_some() || self.busy.is_some())
        {
            return;
        }
        self.begin_stage(&source);
        self.mix = Some(mix.clone());
        self.stage(ctx, source, Some(mix.json.clone()));
    }

    /// Make the model of `source`, or of `recipe` when there is one, in a new work folder.
    fn stage(&mut self, ctx: &egui::Context, source: Source, recipe: Option<String>) {
        if let Some(w) = self.work.take() {
            let _ = std::fs::remove_dir_all(w);
        }
        let work = match unrealizer_print::work_dir() {
            Ok(w) => w,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        self.work = Some(work.clone());
        self.busy = Some("Reading the asset…");
        let request = self.request;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut from = source.clone();
                if let Some(json) = recipe {
                    from = Source {
                        path: work.join("shown.recipe.json"),
                        ..Default::default()
                    };
                    std::fs::write(&from.path, json)?;
                }
                let g = unrealizer_print::stage::to_gltf(&from, &work)?;
                let anims = pose::list_animations(&g)?;
                Ok((g, anims))
            })) {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("internal print worker panic")),
            };
            let _ = tx.send((request, Msg::Staged(source, result)));
            ctx.request_repaint();
        });
    }

    fn begin_stage(&mut self, source: &Source) -> bool {
        let path = &source.path;
        let modified = path.metadata().and_then(|m| m.modified()).ok();
        if self.same_source(source) {
            if self.modified == modified
                && modified.is_some()
                && (self.gltf.is_some() || self.busy.is_some())
            {
                return false;
            }
        } else {
            let stem = source
                .asset
                .as_ref()
                .map(|name| sanitize_file_stem(name, "print"))
                .or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "print".into());
            let suggested = crate::prefs::user_output_dir("prints")
                .join(format!("{stem}-print.{}", self.format.extension()));
            self.output = suggested.display().to_string();
            self.suggested = Some(suggested);
            self.picker.cancel(SAVE_AS_SLOT);
        }
        self.invalidate_request();
        self.modified = modified;
        self.source = Some(source.clone());
        self.gltf = None;
        self.anims.clear();
        self.anim = None;
        self.frame = 0;
        self.report = None;
        self.error = None;
        true
    }

    fn options(&self) -> PrintOptions {
        PrintOptions {
            size: Size::HeightMm(self.height_mm.max(1.0)),
            solid: if self.thicken_mm > 0.0 {
                SolidMode::Always
            } else {
                self.solid
            },
            solid_options: SolidOptions {
                voxel_mm: (!self.auto_detail).then_some(self.detail_mm),
                thicken_mm: self.thicken_mm,
                ..Default::default()
            },
            min_wall_mm: if self.resin { 0.4 } else { 0.8 },
            base: self.base.map(|shape| BaseOptions {
                shape,
                ..Default::default()
            }),
            split: match self.split {
                SplitChoice::None => Split::None,
                SplitChoice::Pieces => Split::Pieces,
                SplitChoice::FitBed => Split::FitBed(self.bed),
                SplitChoice::CutAt => Split::Planes(vec![(2, self.cut_height)]),
            },
            color: match self.color {
                ColorMode::Palette(_) => ColorMode::Palette(self.palette),
                c => c,
            },
        }
    }

    fn pose(&self) -> Pose {
        match self.anim {
            Some(i) => match self.anims.get(i) {
                // Unnamed entry = raw vertex-animation frames.
                Some(a) if a.name.is_empty() => Pose {
                    animation: None,
                    frame: Some(self.frame),
                    time: None,
                },
                Some(a) => Pose {
                    animation: Some(
                        if self.anims[..i]
                            .iter()
                            .any(|earlier| earlier.name.eq_ignore_ascii_case(&a.name))
                        {
                            // The pose loader tries clip names before numeric indices.
                            let mut index = i.to_string();
                            while self.anims.iter().any(|clip| clip.name == index) {
                                index.insert(0, '0');
                            }
                            index
                        } else {
                            a.name.clone()
                        },
                    ),
                    frame: Some(self.frame),
                    time: None,
                },
                None => Pose::default(),
            },
            None => Pose::default(),
        }
    }

    fn run_preview(&mut self, ctx: &egui::Context) {
        let Some(gltf) = self.gltf.clone() else {
            return;
        };
        let (pose, opts) = (self.pose(), self.options());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.busy = Some("Building the printable model…");
        let request = self.request;
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let model = pose::load_posed(&gltf, &pose)?;
                let (job, report) = unrealizer_print::prepare(model, &opts)?;
                Ok((
                    preview_mesh(&job, opts.min_wall_mm, opts.color),
                    Box::new(report),
                ))
            })) {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("internal print preview panic")),
            };
            let _ = tx.send((request, Msg::Preview(result)));
            ctx.request_repaint();
        });
    }

    fn output_changed(&mut self) {
        self.suggested = None;
        if let Some(format) = Format::from_path(Path::new(self.output.trim())) {
            self.format = format;
        }
    }

    fn export_path(&mut self) -> std::io::Result<PathBuf> {
        let Some(path) = &self.suggested else {
            return Ok(self.output.trim().into());
        };
        let stem = path.file_stem().unwrap_or_default().to_string_lossy();
        let mut names = Vec::new();
        if let Some(dir) = path.parent() {
            // An export may still be writing after the window was reopened.
            for (_, pending) in &self.pending_exports {
                if pending.parent() == Some(dir) {
                    names.push(
                        pending
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase(),
                    );
                }
            }
            match std::fs::read_dir(dir) {
                Ok(entries) => {
                    for entry in entries {
                        names.push(entry?.file_name().to_string_lossy().to_lowercase());
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let mut candidate = stem.to_string();
        let mut n = 1;
        loop {
            let lower = candidate.to_lowercase();
            if !names.iter().any(|name| {
                name.strip_prefix(&lower)
                    .is_some_and(|rest| rest.starts_with(['.', '_']))
            }) {
                let free = path.with_file_name(format!("{candidate}.{}", self.format.extension()));
                self.output = free.display().to_string();
                return Ok(free);
            }
            n += 1;
            candidate = format!("{stem}-{n}");
        }
    }

    fn run_export(&mut self, ctx: &egui::Context) {
        let Some(gltf) = self.gltf.clone() else {
            return;
        };
        let (pose, opts) = (self.pose(), self.options());
        let out = match self.export_path() {
            Ok(out) => out,
            Err(e) => {
                self.error = Some(format!("Could not check the print folder: {e}"));
                return;
            }
        };
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.busy = Some("Writing the print file…");
        let request = self.request;
        self.pending_exports.push((request, out.clone()));
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
                    std::fs::create_dir_all(dir)?;
                }
                let model = pose::load_posed(&gltf, &pose)?;
                let (job, mut report) = unrealizer_print::prepare(model, &opts)?;
                report.files = unrealizer_print::write::write(&job, &out, opts.color)?;
                Ok(report)
            })) {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("internal print export panic")),
            };
            let _ = tx.send((request, Msg::Exported(result)));
            ctx.request_repaint();
        });
    }

    /// Draw the window (if open) and return what the app should do.
    pub fn ui(&mut self, ctx: &egui::Context) -> Vec<PrintAction> {
        let mut actions = Vec::new();
        while let Ok((request, msg)) = self.rx.try_recv() {
            let current = request == self.request;
            if matches!(&msg, Msg::Exported(_)) {
                self.pending_exports.retain(|(id, _)| *id != request);
            }
            // An old export still says what it wrote, or why it failed.
            if !current && !matches!(&msg, Msg::Exported(_)) {
                continue;
            }
            if matches!(&msg, Msg::Staged(source, _) if !self.same_source(source)) {
                continue;
            }
            if current {
                self.busy = None;
            }
            match msg {
                Msg::Staged(_, result) => match result {
                    Ok((g, anims)) => {
                        self.gltf = Some(g);
                        self.anims = anims;
                    }
                    Err(e) => self.error = Some(format!("{e:#}")),
                },
                Msg::Preview(_) if !self.open => continue,
                Msg::Preview(result) => match result {
                    Ok((mesh, report)) => {
                        self.error = None;
                        actions.push(PrintAction::Log(true, summary(&report)));
                        self.report = Some(*report);
                        self.previewing = true;
                        actions.push(PrintAction::ShowPreview(Box::new(mesh)));
                    }
                    Err(e) => self.error = Some(format!("{e:#}")),
                },
                Msg::Exported(result) => match result {
                    Ok(report) => {
                        for f in &report.files {
                            actions.push(PrintAction::Saved(
                                crate::saved::Saved::new(
                                    format!("3D print saved: {}", f.display()),
                                    f.clone(),
                                )
                                .next(crate::saved::NEXT_PRINT),
                            ));
                        }
                        if current {
                            self.error = None;
                            self.report = Some(report);
                        }
                    }
                    Err(e) => {
                        actions.push(PrintAction::Log(false, format!("3D print failed: {e:#}")));
                        if current {
                            self.error = Some(format!("{e:#}"));
                        }
                    }
                },
            }
        }
        if !self.open {
            return actions;
        }
        // Esc closes the window like its × does.
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && ctx.memory(|m| m.focused().is_none())
            && !egui::Popup::is_any_open(ctx);
        let mut open = self.open && !esc;
        egui::Window::new("⬇ 3D Print")
            .open(&mut open)
            .default_width(360.0)
            .default_height(760.0)
            .default_pos([8.0, 70.0])
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| self.form(ui, &mut actions));
            });
        if !open {
            self.open = false;
            self.back_to_asset(&mut actions);
        }
        actions
    }

    fn form(&mut self, ui: &mut egui::Ui, actions: &mut Vec<PrintAction>) {
        let ctx = ui.ctx().clone();
        let Some(source) = &self.source else {
            ui.label("Open a character, weapon or other model first, then choose File › 3D Print.");
            return;
        };
        let title = source.asset.clone().unwrap_or_else(|| {
            source
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        ui.label(
            RichText::new(title)
                .strong()
                .size(15.0)
                .color(theme::text_bright()),
        );
        if let Some(e) = &self.error {
            ui.colored_label(theme::error(), e);
        }
        if self.gltf.is_none() {
            if self.busy.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(self.busy.unwrap_or(""));
                });
            }
            return;
        }

        step(ui, "1", "Pose");
        if self.anims.is_empty() {
            ui.label(
                RichText::new("No animations: prints in its rest pose.").color(theme::text_dim()),
            );
        } else {
            let label = |a: &AnimationInfo| {
                if a.name.is_empty() {
                    "Vertex animation frames".to_string()
                } else {
                    a.name.clone()
                }
            };
            let current = self
                .anim
                .and_then(|i| self.anims.get(i))
                .map(label)
                .unwrap_or_else(|| "Rest pose".into());
            egui::ComboBox::from_id_salt("print_anim")
                .selected_text(current)
                .width(240.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.anim, None, "Rest pose");
                    for (i, a) in self.anims.iter().enumerate() {
                        ui.selectable_value(&mut self.anim, Some(i), label(a));
                    }
                });
            if let Some(a) = self.anim.and_then(|i| self.anims.get(i)) {
                let last = a.frames.saturating_sub(1);
                self.frame = self.frame.min(last);
                if last > 0 {
                    ui.add(egui::Slider::new(&mut self.frame, 0..=last).text("frame"));
                }
            }
        }

        step(ui, "2", "Size");
        egui::ComboBox::from_id_salt("print_size")
            .selected_text(SIZES[self.size_preset].0)
            .width(240.0)
            .show_ui(ui, |ui| {
                for (i, (name, h)) in SIZES.iter().enumerate() {
                    if ui
                        .selectable_value(&mut self.size_preset, i, *name)
                        .clicked()
                        && *h > 0.0
                    {
                        self.height_mm = *h;
                    }
                }
            });
        ui.add(
            egui::Slider::new(&mut self.height_mm, 10.0..=500.0)
                .text("mm tall")
                .logarithmic(true),
        );
        ui.horizontal(|ui| {
            ui.label("Printer:");
            ui.radio_value(&mut self.resin, false, "Filament (FDM)");
            ui.radio_value(&mut self.resin, true, "Resin");
        });

        step(ui, "3", "Make it printable");
        ui.horizontal(|ui| {
            ui.label("Base:");
            ui.radio_value(&mut self.base, None, "None");
            ui.radio_value(&mut self.base, Some(BaseShape::Round), "Round");
            ui.radio_value(&mut self.base, Some(BaseShape::Square), "Square");
        });
        egui::ComboBox::from_id_salt("print_solid")
            .selected_text(match self.solid {
                SolidMode::Auto => "Repair automatically (recommended)",
                SolidMode::Always => "Always rebuild as one solid",
                SolidMode::Never => "Keep original surface",
            })
            .width(260.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.solid, SolidMode::Auto, "Repair automatically (recommended)")
                    .on_hover_text("Closes holes and fixes faces; rebuilds as one watertight solid only when needed");
                ui.selectable_value(&mut self.solid, SolidMode::Always, "Always rebuild as one solid")
                    .on_hover_text("Merges overlapping pieces into one watertight shell");
                ui.selectable_value(&mut self.solid, SolidMode::Never, "Keep original surface");
            });
        ui.collapsing("Advanced", |ui| {
            ui.checkbox(&mut self.auto_detail, "Automatic solid detail");
            ui.add_enabled(
                !self.auto_detail,
                egui::Slider::new(&mut self.detail_mm, 0.1..=2.0).text("mm detail"),
            );
            ui.add(egui::Slider::new(&mut self.thicken_mm, 0.0..=2.0).text("mm thicken walls"));
        });

        step(ui, "4", "Split into parts");
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut self.split, SplitChoice::None, "One piece");
            ui.radio_value(&mut self.split, SplitChoice::Pieces, "Separate pieces");
            ui.radio_value(&mut self.split, SplitChoice::FitBed, "Fit my printer");
            ui.radio_value(&mut self.split, SplitChoice::CutAt, "Cut at height");
        });
        match self.split {
            SplitChoice::FitBed => {
                egui::ComboBox::from_id_salt("print_bed")
                    .selected_text(BEDS[self.bed_preset].0)
                    .width(260.0)
                    .show_ui(ui, |ui| {
                        for (i, (name, bed)) in BEDS.iter().enumerate() {
                            if ui
                                .selectable_value(&mut self.bed_preset, i, *name)
                                .clicked()
                                && bed[0] > 0.0
                            {
                                self.bed = *bed;
                            }
                        }
                    });
                if BEDS[self.bed_preset].1[0] == 0.0 {
                    ui.horizontal(|ui| {
                        for v in &mut self.bed {
                            ui.add(egui::DragValue::new(v).range(20.0..=1000.0).suffix(" mm"));
                        }
                    });
                }
            }
            SplitChoice::CutAt => {
                let max = self.height_mm.max(1.0);
                ui.add(
                    egui::Slider::new(&mut self.cut_height, 0.0..=max).text("mm from the bottom"),
                );
            }
            _ => {}
        }

        step(ui, "5", "Colour and file");
        ui.horizontal(|ui| {
            let is_pal = matches!(self.color, ColorMode::Palette(_));
            if ui
                .radio(self.color == ColorMode::Texture, "Full colour")
                .clicked()
            {
                self.color = ColorMode::Texture;
            }
            if ui.radio(is_pal, "Filament colours").clicked() {
                self.color = ColorMode::Palette(self.palette);
            }
            if ui.radio(self.color == ColorMode::None, "None").clicked() {
                self.color = ColorMode::None;
            }
        });
        if matches!(self.color, ColorMode::Palette(_)) {
            ui.add(egui::Slider::new(&mut self.palette, 1..=16).text("colours (AMS / MMU slots)"));
        }
        let before = self.format;
        egui::ComboBox::from_id_salt("print_format")
            .selected_text(self.format.label())
            .width(260.0)
            .show_ui(ui, |ui| {
                for f in Format::ALL {
                    ui.selectable_value(&mut self.format, f, f.label());
                }
            });
        if before != self.format {
            self.output = Path::new(&self.output)
                .with_extension(self.format.extension())
                .display()
                .to_string();
        }
        ui.horizontal(|ui| {
            let picked = self.picker.save_file_button(
                ui,
                SAVE_AS_SLOT,
                &mut self.output,
                "Save 3D Print Model",
                crate::file_dialog::PRINT_FILTERS,
                "Choose where to save the printable model",
            );
            let edit =
                ui.add(egui::TextEdit::singleline(&mut self.output).desired_width(f32::INFINITY));
            if picked || edit.changed() {
                self.output_changed();
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let idle = self.busy.is_none();
            if ui
                .add_enabled(idle, egui::Button::new("👁 Preview"))
                .on_hover_text("Show the printable model in the viewport; red = walls too thin")
                .clicked()
            {
                self.run_preview(&ctx);
            }
            if ui
                .add_enabled(
                    idle && !self.output.trim().is_empty(),
                    egui::Button::new("💾 Export"),
                )
                .clicked()
            {
                self.run_export(&ctx);
            }
            if self.previewing && ui.button("↩ Back to asset").clicked() {
                self.back_to_asset(actions);
            }
            if let Some(b) = self.busy {
                ui.spinner();
                ui.label(b);
            }
        });

        if let Some(r) = &self.report {
            ui.separator();
            report_ui(ui, r);
        }
    }
}

fn step(ui: &mut egui::Ui, n: &str, title: &str) {
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        theme::badge(ui, n, theme::accent_warm());
        ui.label(RichText::new(title).strong().color(theme::text_bright()));
    });
}

fn summary(r: &PrintReport) -> String {
    let s = r.result.size_mm;
    format!(
        "3D print preview: {:.0}×{:.0}×{:.0} mm, {} part(s), watertight: {}, {:.1}% thin walls",
        s[0],
        s[1],
        s[2],
        r.parts.len(),
        if r.result.watertight { "yes" } else { "no" },
        r.thickness.thin_area_percent
    )
}

fn report_ui(ui: &mut egui::Ui, r: &PrintReport) {
    let s = r.result.size_mm;
    let good = |ok: bool| if ok { theme::ok() } else { theme::warn() };
    ui.label(format!(
        "Size {:.1} × {:.1} × {:.1} mm · {:.1} cm³",
        s[0],
        s[1],
        s[2],
        r.result.volume_mm3 / 1000.0
    ));
    ui.colored_label(
        good(r.result.watertight),
        if r.result.watertight {
            "✔ Watertight and manifold".to_string()
        } else {
            format!(
                "⚠ {} open / {} non-manifold edges",
                r.result.open_edges, r.result.non_manifold_edges
            )
        },
    );
    ui.colored_label(good(r.thickness.ok()), wall_text(&r.thickness));
    if r.parts.len() > 1 {
        ui.label(format!("{} parts", r.parts.len()));
    }
    for w in &r.warnings {
        ui.colored_label(theme::warn(), format!("⚠ {w}"));
    }
    for t in &r.tips {
        ui.label(RichText::new(format!("💡 {t}")).color(theme::text_dim()));
    }
    for f in &r.files {
        ui.colored_label(theme::ok(), format!("Saved {}", f.display()));
    }
}

fn wall_text(t: &thickness::ThicknessReport) -> String {
    let mark = if t.ok() { "✔" } else { "⚠" };
    if t.min_wall_mm <= 0.0 {
        "Wall check off".into()
    } else if t.thinnest_mm == 0.0 {
        // Rays stop at four times the minimum, so nothing was measured.
        let limit = 4.0 * t.min_wall_mm;
        format!("{mark} No wall thinner than {limit:.2} mm")
    } else {
        format!(
            "{mark} Thinnest wall {:.2} mm ({:.1}% under {:.1} mm)",
            t.thinnest_mm, t.thin_area_percent, t.min_wall_mm
        )
    }
}

/// The prepared parts as one viewer mesh: filament-style colours, thin walls
/// in red. Print space (mm, Z up, right-handed) maps to Unreal space with a
/// Y flip, matching how the glTF loader maps converted files.
fn preview_mesh(job: &PrintJob, min_wall: f32, color: ColorMode) -> ViewMesh {
    let mut all = unrealizer_print::Mesh::default();
    let mut thin = Vec::new();
    for p in &job.parts {
        let offset = all.triangles.len() as u32;
        thin.extend(
            thickness::check(&p.mesh, min_wall)
                .thin_triangles
                .iter()
                .map(|t| t + offset),
        );
        all.append(&p.mesh, 0);
    }
    let count = if let ColorMode::Palette(n) = color {
        n
    } else {
        12
    };
    let (pal, idx) = color::palette(&all, &job.materials, count);
    let red = pal.len();
    let mut class: Vec<usize> = idx.iter().map(|&i| i as usize).collect();
    for t in thin {
        class[t as usize] = red;
    }
    let mut order: Vec<usize> = (0..all.triangles.len()).collect();
    order.sort_by_key(|&t| class[t]);

    let mut materials: Vec<ViewMaterial> = pal
        .iter()
        .enumerate()
        .map(|(i, c)| ViewMaterial {
            name: format!("Colour {}", i + 1),
            base_color: [
                c[0] as f32 / 255.0,
                c[1] as f32 / 255.0,
                c[2] as f32 / 255.0,
                1.0,
            ],
            texture: None,
            normal_map: None,
            masked: false,
            blend_mode: unrealizer_core::ir::material::BlendMode::Opaque,
            alpha_cutoff: 0.5,
            unlit: false,
            one_sided: false,
            surface: Default::default(),
        })
        .collect();
    materials.push(ViewMaterial {
        name: "Too thin".into(),
        base_color: [0.9, 0.15, 0.15, 1.0],
        texture: None,
        normal_map: None,
        masked: false,
        blend_mode: unrealizer_core::ir::material::BlendMode::Opaque,
        alpha_cutoff: 0.5,
        unlit: false,
        one_sided: false,
        surface: Default::default(),
    });

    // Flat shading: three vertices per triangle.
    let mut positions = Vec::with_capacity(order.len() * 3);
    let mut normals = Vec::with_capacity(order.len() * 3);
    let mut sections: Vec<ViewSection> = Vec::new();
    for (k, &t) in order.iter().enumerate() {
        let n = all.normal(t);
        for c in 0..3 {
            let p = all.corner(t, c);
            positions.push([p.x, -p.y, p.z]);
            normals.push([n.x, -n.y, n.z]);
        }
        match sections.last_mut() {
            Some(s) if s.material == class[t] => s.index_count += 3,
            _ => sections.push(ViewSection {
                material: class[t],
                first_index: (k * 3) as u32,
                index_count: 3,
            }),
        }
    }
    let count = positions.len() as u32;
    ViewMesh {
        name: format!("{} (print)", job.name),
        kind: AssetKind::StaticMesh,
        source: "3D print preview · 1 unit = 1 mm".into(),
        meters_per_unit: 0.001,
        uvs: vec![[0.0, 0.0]; positions.len()],
        positions,
        normals,
        indices: (0..count).collect(),
        sections,
        materials,
        bones: Vec::new(),
        animation_names: Vec::new(),
        morph_target_count: 0,
        skin: None,
        spawns: Vec::new(),
        game: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str) -> Source {
        Source {
            path: path.into(),
            ..Default::default()
        }
    }

    fn late_preview() -> Msg {
        Msg::Preview(Ok((
            ViewMesh::from_ir(
                &unrealizer_core::ir::IrSkeletalMesh::new("old"),
                AssetKind::StaticMesh,
                "",
                &[],
            ),
            Box::default(),
        )))
    }

    fn frame(panel: &mut PrintPanel) -> Vec<PrintAction> {
        let ctx = egui::Context::default();
        let mut actions = Vec::new();
        let mut out = ctx.run_ui(Default::default(), |_| actions.extend(panel.ui(&ctx)));
        out.textures_delta.clear();
        actions
    }

    #[test]
    fn reopened_panel_only_logs_old_exports() {
        let mut panel = PrintPanel::default();
        panel.begin_stage(&source("A.glb"));
        let old = panel.request;
        panel.back_to_asset(&mut Vec::new());
        panel.open = true;
        panel.begin_stage(&source("B.glb"));
        panel.busy = Some("B");
        panel.report = Some(PrintReport {
            name: "B".into(),
            ..Default::default()
        });
        panel.tx.send((old, late_preview())).unwrap();
        let report = PrintReport {
            files: vec!["A.3mf".into()],
            ..Default::default()
        };
        panel.tx.send((old, Msg::Exported(Ok(report)))).unwrap();
        panel
            .tx
            .send((old, Msg::Exported(Err(anyhow::anyhow!("old error")))))
            .unwrap();
        assert!(matches!(
            frame(&mut panel).as_slice(),
            [PrintAction::Saved(_), PrintAction::Log(false, _)]
        ));
        assert_eq!(panel.busy, Some("B"));
        assert_eq!(panel.report.as_ref().unwrap().name, "B");
        assert!(!panel.previewing && panel.error.is_none());
    }

    #[test]
    fn close_and_reopen_ignores_old_preview() {
        let mut panel = PrintPanel::default();
        let dir = unrealizer_print::work_dir().unwrap();
        let path = dir.join("A.glb");
        std::fs::write(&path, "model").unwrap();
        panel.open = true;
        panel.begin_stage(&Source {
            path: path.clone(),
            ..Default::default()
        });
        panel.gltf = Some(path.clone());
        panel.busy = Some("Preview");
        let old = panel.request;
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |_| {
            panel.ui(&ctx);
        });
        out.textures_delta.clear();
        assert!(!panel.open);
        panel.open_for(&ctx, &path, None);
        panel.tx.send((old, late_preview())).unwrap();
        assert!(frame(&mut panel).is_empty());
        assert!(!panel.previewing && panel.busy.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn back_to_asset_invalidates_pending_preview() {
        let mut panel = PrintPanel::default();
        panel.open = true;
        panel.previewing = true;
        let old = panel.request;
        let mut actions = Vec::new();
        panel.back_to_asset(&mut actions);
        assert!(matches!(actions.as_slice(), [PrintAction::RestoreAsset]));
        panel.tx.send((old, late_preview())).unwrap();
        assert!(frame(&mut panel).is_empty());
        assert!(!panel.previewing);
    }

    #[test]
    fn returning_to_same_asset_rejects_first_stage() {
        let mut panel = PrintPanel::default();
        let a = source("A.glb");
        panel.begin_stage(&a);
        let old = panel.request;
        panel.begin_stage(&source("B.glb"));
        panel.begin_stage(&a);
        panel.busy = Some("Reading");
        panel
            .tx
            .send((old, Msg::Staged(a.clone(), Err(anyhow::anyhow!("old")))))
            .unwrap();
        panel.ui(&egui::Context::default());
        assert!(panel.busy.is_some() && panel.error.is_none());
        for (id, file) in [(panel.request, "new.gltf"), (old, "old.gltf")] {
            panel
                .tx
                .send((id, Msg::Staged(a.clone(), Ok((file.into(), vec![])))))
                .unwrap();
        }
        panel.ui(&egui::Context::default());
        assert_eq!(panel.gltf.as_deref(), Some(Path::new("new.gltf")));
    }

    #[test]
    fn restage_changed_or_failed_source_keeps_destination() {
        let mut panel = PrintPanel::default();
        let dir = unrealizer_print::work_dir().unwrap();
        let source = Source {
            path: dir.join("A.recipe.json"),
            ..Default::default()
        };
        std::fs::write(&source.path, "{}").unwrap();
        assert!(panel.begin_stage(&source));
        panel.output = "custom.stl".into();
        panel.output_changed();
        panel.gltf = Some("A.gltf".into());
        assert!(!panel.begin_stage(&source));
        panel.modified = Some(std::time::SystemTime::UNIX_EPOCH);
        assert!(panel.begin_stage(&source));
        assert!(panel.gltf.is_none());
        panel.error = Some("failed".into());
        assert!(panel.begin_stage(&source));
        assert!(panel.error.is_none());
        assert_eq!(panel.output, "custom.stl");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn invalidate_preview_drops_pending_preview_and_restore() {
        let mut panel = PrintPanel::default();
        panel.open = true;
        panel.previewing = true;
        panel.source = Some(source("Hero.ukx"));
        panel.gltf = Some("Hero.gltf".into());
        panel.busy = Some("Preview");
        let old = panel.request;
        panel.tx.send((old, late_preview())).unwrap();
        panel.invalidate_preview();
        let actions = frame(&mut panel);
        assert!(!actions
            .iter()
            .any(|a| matches!(a, PrintAction::ShowPreview(_) | PrintAction::RestoreAsset)));
        assert!(!panel.previewing);
        assert!(panel.source.is_none() && panel.gltf.is_none());
    }

    #[test]
    fn a_changed_mix_is_made_again() {
        let mut panel = PrintPanel::default();
        let ctx = egui::Context::default();
        let mut mix = ShownMix {
            name: "Red/Blue".into(),
            json: "{}".into(),
        };
        panel.open_for_mix(&ctx, &mix);
        assert!(panel.open && panel.busy.is_some());
        assert!(panel.output.ends_with("Red_Blue-print.3mf"));
        panel.output = "custom.stl".into();
        let first = panel.request;
        panel.open_for_mix(&ctx, &mix);
        assert_eq!(panel.request, first);
        mix.json = "[]".into();
        panel.open_for_mix(&ctx, &mix);
        assert_ne!(panel.request, first);
        assert_eq!(panel.output, "custom.stl");
    }

    #[test]
    fn suggested_print_avoids_existing_parts_and_textures() {
        let dir = unrealizer_print::work_dir().unwrap();
        let mut panel = PrintPanel::default();
        let path = dir.join("Hero-print.3mf");
        panel.suggested = Some(path.clone());
        assert_eq!(panel.export_path().unwrap(), path);
        for name in [
            "Hero-print.3mf",
            "Hero-print-2_01_base.stl",
            "Hero-print-3.mtl",
            "Hero-print-4_textures",
        ] {
            std::fs::write(dir.join(name), "keep").unwrap();
        }
        let free = dir.join("Hero-print-5.3mf");
        assert_eq!(panel.export_path().unwrap(), free);
        assert_eq!(Path::new(&panel.output), free);
        panel.pending_exports.push((0, free));
        assert_eq!(panel.export_path().unwrap(), dir.join("Hero-print-6.3mf"));
        panel.output = path.display().to_string();
        panel.output_changed();
        assert_eq!(panel.export_path().unwrap(), path);
        assert_eq!(std::fs::read(path).unwrap(), b"keep");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicate_clip_uses_selected_index() {
        let mut panel = PrintPanel::default();
        panel.anims = ["Walk", "WALK", "Idle"]
            .map(|name| AnimationInfo {
                name: name.into(),
                frames: 2,
                duration: 1.,
            })
            .into();
        panel.anim = Some(0);
        assert_eq!(panel.pose().animation.as_deref(), Some("Walk"));
        panel.anim = Some(1);
        assert_eq!(panel.pose().animation.as_deref(), Some("1"));
        panel.anims[2].name = "1".into();
        assert_eq!(panel.pose().animation.as_deref(), Some("01"));
    }

    #[test]
    fn edited_extension_updates_format() {
        let mut panel = PrintPanel::default();
        panel.output = "model.STL".into();
        panel.output_changed();
        assert_eq!(panel.format, Format::Stl);
        panel.output = "model.obj".into();
        panel.output_changed();
        assert_eq!(panel.format, Format::Obj);
    }

    #[test]
    fn preview_respects_filament_count() {
        let mesh = unrealizer_print::Mesh {
            positions: vec![
                [0., 0., 0.].into(),
                [1., 0., 0.].into(),
                [0., 1., 0.].into(),
                [1., 1., 0.].into(),
            ],
            triangles: vec![[0, 1, 2], [1, 3, 2]],
            material: vec![0, 0],
            colors: vec![[0, 255, 0, 255], [0, 0, 255, 255]],
            ..Default::default()
        };
        let job = PrintJob {
            name: "test".into(),
            parts: vec![unrealizer_print::Part {
                name: "body".into(),
                mesh,
            }],
            materials: vec![],
        };
        let preview = preview_mesh(&job, 0., ColorMode::Palette(1));
        assert_eq!(preview.sections.len(), 1);
        assert_eq!(preview.materials.len(), 2);
        assert_eq!(preview.materials[1].name, "Too thin");
        assert_eq!(
            preview_mesh(&job, 0., ColorMode::Palette(2)).sections.len(),
            2
        );
    }

    #[test]
    fn stale_stage_cannot_replace_another_object_in_the_same_package() {
        let source = |asset: &str| Source {
            path: "Models.ukx".into(),
            asset: Some(asset.into()),
            export_index: None,
            skins: Vec::new(),
        };
        let mut panel = PrintPanel::default();
        panel.source.replace(source("B"));
        panel.busy = Some("Reading");
        panel
            .tx
            .send((
                panel.request,
                Msg::Staged(source("A"), Ok(("A.gltf".into(), Vec::new()))),
            ))
            .unwrap();
        let ctx = egui::Context::default();
        panel.ui(&ctx);
        assert!(panel.gltf.is_none());
        assert!(panel.busy.is_some());
        panel
            .tx
            .send((
                panel.request,
                Msg::Staged(source("B"), Ok(("B.gltf".into(), Vec::new()))),
            ))
            .unwrap();
        panel.ui(&ctx);
        assert_eq!(panel.gltf.as_deref(), Some(Path::new("B.gltf")));
        assert!(panel.busy.is_none());
    }

    #[test]
    fn closed_panel_discards_late_preview() {
        let mesh = ViewMesh::from_ir(
            &unrealizer_core::ir::IrSkeletalMesh::new("preview"),
            AssetKind::StaticMesh,
            "",
            &[],
        );
        let mut panel = PrintPanel::default();
        panel
            .tx
            .send((panel.request, Msg::Preview(Ok((mesh, Box::default())))))
            .unwrap();
        assert!(panel.ui(&egui::Context::default()).is_empty());
        assert!(!panel.previewing);
    }

    #[test]
    fn switching_source_or_invalidating_preview_cancels_save_as_picker() {
        let mut panel = PrintPanel::default();
        let ctx = egui::Context::default();
        assert!(panel.begin_stage(&source("A.ukx")));
        panel.output = "B-print.3mf".into();
        panel
            .picker
            .queue_test_result(SAVE_AS_SLOT, PathBuf::from("stale-A.3mf"));
        panel.invalidate_preview();
        assert_eq!(panel.picker.poll_slot(&ctx, SAVE_AS_SLOT), None);

        panel
            .picker
            .queue_test_result(SAVE_AS_SLOT, PathBuf::from("stale-A2.3mf"));
        assert!(panel.begin_stage(&source("B.ukx")));
        assert_eq!(panel.picker.poll_slot(&ctx, SAVE_AS_SLOT), None);
    }
}
