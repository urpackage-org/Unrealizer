// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Map Builder: lay out a map from simple brushes, meshes and map pieces of
//! any supported Unreal game, plus player starts, pickups and lights, and
//! export it as an UnrealEd `.t3d` (UT99 / UT2004) and a glTF scene. The
//! data model and writers are `unrealizer_core::mapbuild`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use crate::builder::{KnownFile, Unsaved};
use eframe::egui::{self, RichText};
use glam::{Mat4, Vec3};
use unrealizer_core::files::write_atomic;
use unrealizer_core::ir::IrSkeletalMesh;
use unrealizer_core::mapbuild::geometry::append_polys;
use unrealizer_core::mapbuild::pieces::export_gltf;
use unrealizer_core::mapbuild::textures::{unknown_textures, TextureCheck, TextureIndex};
use unrealizer_core::mapbuild::{
    item_geometry, t3d, BrushShape, CropBox, Csg, ItemKind, MapItem, MapProject, PieceCache,
    TargetGame, PICKUPS,
};

use unrealizer_core::games::{identify, Game};

use crate::history::{self, History, Step};
use crate::loaders::PackageEntry;
use crate::scene::{AssetKind, ViewMesh};
use crate::theme;

/// What the map builder asks the app to do.
pub enum MapEvent {
    /// Replace the viewport scene with these meshes (world transforms).
    Show(Vec<(Arc<ViewMesh>, Mat4)>),
    /// Point the camera at one item (double-click in the Items list).
    Focus(Arc<ViewMesh>, Mat4),
    Info(String),
    Saved(crate::saved::Saved),
    Error(String),
}

pub struct MapBuilder {
    pub project: MapProject,
    selected: Option<usize>,
    cache: PieceCache,
    /// Preview mesh per item, keyed by everything but the location.
    previews: HashMap<String, Arc<ViewMesh>>,
    project_file: String,
    confirmed_file: String,
    unsaved: Unsaved<MapProject>,
    known_file: KnownFile,
    export_dir: String,
    picker: crate::file_dialog::InlinePicker,
    snap: bool,
    pickup_pick: usize,
    last_steps: Option<String>,
    last_warnings: Vec<String>,
    dirty: bool,
    history: History<MapProject>,
    textures: TextureLookup,
}

/// The target game's texture names, read once per game in the background.
#[derive(Default)]
struct TextureLookup {
    game: Option<TargetGame>,
    pending: Option<Receiver<Option<TextureIndex>>>,
    /// `None` when the game is not installed (nothing to check against).
    index: Option<Arc<TextureIndex>>,
}

impl TextureLookup {
    /// The index for `game`, starting a scan when the game changes.
    fn get(&mut self, game: TargetGame, ctx: &egui::Context) -> Option<Arc<TextureIndex>> {
        if self.game != Some(game) {
            self.game = Some(game);
            self.index = None;
            let (tx, rx) = mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let index = find_install(game)
                    .map(|root| TextureIndex::scan(&root))
                    .filter(|ix| !ix.is_empty());
                let _ = tx.send(index);
                ctx.request_repaint();
            });
            self.pending = Some(rx);
        }
        if let Some(rx) = &self.pending {
            if let Ok(index) = rx.try_recv() {
                self.index = index.map(Arc::new);
                self.pending = None;
            }
        }
        self.index.clone()
    }
}

/// Where `game` is installed, if Unrealizer can find it.
fn find_install(game: TargetGame) -> Option<PathBuf> {
    let want = match game {
        TargetGame::Ut99 => Game::Ut99,
        TargetGame::Ut2004 => Game::Ut2004,
    };
    crate::builder::detect_viewer_installs()
        .into_iter()
        .map(|i| (i.game, i.root))
        .chain(
            crate::browser::detect_game_installs()
                .into_iter()
                .filter_map(|(_, root)| Some((identify(&root)?, root))),
        )
        .find(|(g, _)| *g == want)
        .map(|(_, root)| root)
}

impl Default for MapBuilder {
    fn default() -> Self {
        let out = crate::prefs::user_output_dir("maps");
        let project = MapProject::starter("DM-MyFirstMap", TargetGame::Ut2004);
        let mut unsaved = Unsaved::default();
        unsaved.saved(project.clone());
        MapBuilder {
            project,
            unsaved,
            known_file: KnownFile::default(),
            selected: None,
            cache: PieceCache::default(),
            previews: HashMap::new(),
            project_file: out.join("DM-MyFirstMap.map.json").display().to_string(),
            confirmed_file: out.join("DM-MyFirstMap.map.json").display().to_string(),
            export_dir: out.display().to_string(),
            picker: crate::file_dialog::InlinePicker::default(),
            snap: true,
            pickup_pick: 0,
            last_steps: None,
            last_warnings: Vec::new(),
            dirty: true,
            history: History::default(),
            textures: TextureLookup::default(),
        }
    }
}

const ADD_COLOR: [f32; 4] = [0.55, 0.62, 0.72, 1.0];
const SUB_COLOR: [f32; 4] = [0.72, 0.60, 0.45, 1.0];
const SELECT_COLOR: [f32; 4] = [1.0, 0.65, 0.0, 1.0];

/// Marker shape and colour for a gameplay actor.
fn marker(kind: &ItemKind) -> Option<(BrushShape, [f32; 4])> {
    let cube = |s: f32| BrushShape::Box { x: s, y: s, z: s };
    match kind {
        ItemKind::PlayerStart { team } => Some((
            BrushShape::Box {
                x: 48.0,
                y: 32.0,
                z: 88.0,
            },
            match team {
                Some(0) => [0.9, 0.25, 0.2, 1.0],
                Some(1) => [0.25, 0.45, 0.95, 1.0],
                _ => [0.35, 0.85, 0.35, 1.0],
            },
        )),
        ItemKind::Light {
            hue, saturation, ..
        } => {
            let rgb = hue_rgb(*hue, *saturation);
            Some((cube(24.0), [rgb[0], rgb[1], rgb[2], 1.0]))
        }
        ItemKind::Pickup { pickup } => {
            let def = unrealizer_core::mapbuild::pickup(pickup);
            let color = match def {
                Some(d) if d.weapon => [0.3, 0.85, 0.95, 1.0],
                Some(d) if d.id.starts_with("health") => [0.3, 0.5, 1.0, 1.0],
                Some(d) if d.id.ends_with("_ammo") => [0.75, 0.75, 0.75, 1.0],
                _ => [0.95, 0.85, 0.25, 1.0],
            };
            Some((cube(28.0), color))
        }
        _ => None,
    }
}

/// UnrealEd light hue/saturation (0-255; saturation 255 = white) as RGB.
fn hue_rgb(hue: u8, saturation: u8) -> [f32; 3] {
    unrealizer_core::ir::math::ue_light_hsv_to_rgb(hue, saturation)
}

fn centered_crop(mut vertices: impl Iterator<Item = [f32; 3]>) -> CropBox {
    let first = Vec3::from(vertices.next().unwrap_or_default());
    let (lo, hi) = vertices.fold((first, first), |(lo, hi), v| {
        (lo.min(v.into()), hi.max(v.into()))
    });
    let center = (lo + hi) * 0.5;
    CropBox {
        min: (center - Vec3::splat(1024.0)).into(),
        max: (center + Vec3::splat(1024.0)).into(),
    }
}

fn preview_key(item: &MapItem, selected: bool) -> String {
    let mut at_origin = item.clone();
    at_origin.location = [0.0; 3];
    at_origin.label.clear();
    format!(
        "{}|{selected}",
        serde_json::to_string(&at_origin).unwrap_or_default()
    )
}

impl MapBuilder {
    /// Preview mesh for one item (around its location), or `None` when it
    /// has nothing to draw.
    fn preview(&mut self, index: usize) -> Result<Option<Arc<ViewMesh>>, String> {
        let item = &self.project.items[index];
        let selected = self.selected == Some(index);
        let key = preview_key(item, selected);
        if let Some(mesh) = self.previews.get(&key) {
            return Ok(Some(mesh.clone()));
        }
        let (geometry_item, color) = match marker(&item.kind) {
            Some((shape, color)) => {
                let mut m = item.clone();
                m.kind = ItemKind::Brush {
                    shape,
                    csg: Csg::Add,
                    texture: None,
                };
                m.scale = [1.0; 3];
                (m, Some(color))
            }
            None => (item.clone(), None),
        };
        let g = item_geometry(&geometry_item, &mut self.cache)?;
        if g.geometry.polys.is_empty() {
            return Ok(None);
        }
        let inside_out = g.csg == Some(Csg::Subtract);
        let mut mesh = IrSkeletalMesh::new(item.display_name());
        mesh.meters_per_uu = unrealizer_core::ir::METERS_PER_UU_UE1_UE2;
        append_polys(
            &mut mesh,
            &g.geometry.polys,
            &g.geometry.slots,
            [0.0; 3],
            inside_out,
        );
        let textures: Vec<_> = g.geometry.slots.iter().map(|s| s.texture.clone()).collect();
        let mut view = ViewMesh::from_ir(&mesh, AssetKind::Map, "Map Builder", &textures);
        let is_brush = matches!(item.kind, ItemKind::Brush { .. });
        for (slot, m) in view.materials.iter_mut().enumerate() {
            if let Some(s) = g.geometry.slots.get(slot) {
                m.name = s.label.clone();
            }
            m.one_sided = is_brush;
            let tint = if selected {
                Some(SELECT_COLOR)
            } else if let Some(c) = color {
                Some(c)
            } else if is_brush {
                Some(if inside_out { SUB_COLOR } else { ADD_COLOR })
            } else {
                None
            };
            if let Some(c) = tint {
                if m.texture.is_none() || selected {
                    m.base_color = c;
                }
            }
        }
        let view = Arc::new(view);
        // Keep the cache bounded: drop stale previews of edited items.
        if self.previews.len() > 256 {
            self.previews.clear();
        }
        self.previews.insert(key, view.clone());
        Ok(Some(view))
    }

    fn scene_event(&mut self) -> MapEvent {
        let mut out = Vec::new();
        let mut errors = Vec::new();
        for i in 0..self.project.items.len() {
            match self.preview(i) {
                Ok(Some(mesh)) => {
                    let at = Vec3::from(self.project.items[i].location);
                    out.push((mesh, Mat4::from_translation(at)));
                }
                Ok(None) => {}
                Err(e) => errors.push(e),
            }
        }
        // Items that fail to load stay in the list (so they can be fixed or
        // removed) and are listed under Build & export.
        self.last_warnings = errors;
        MapEvent::Show(out)
    }

    /// Show the layout again (e.g. after previewing another asset).
    pub fn refresh(&mut self) {
        self.dirty = true;
    }

    /// Drop the selection (Esc).
    pub fn deselect(&mut self) {
        if self.selected.take().is_some() {
            self.dirty = true;
        }
    }

    fn focus_event(&mut self, index: usize) -> Option<MapEvent> {
        let mesh = self.preview(index).ok()??;
        let at = Vec3::from(self.project.items[index].location);
        Some(MapEvent::Focus(mesh, Mat4::from_translation(at)))
    }

    /// Go one step back or forward in the project's history.
    pub fn step(&mut self, step: Step) -> bool {
        let restored = match step {
            Step::Undo => self.history.undo(&self.project),
            Step::Redo => self.history.redo(&self.project),
        };
        let Some(project) = restored else {
            return false;
        };
        self.selected = self.selected.and_then(|i| {
            let item = self.project.items.get(i)?;
            if project.items.get(i) == Some(item) {
                return Some(i);
            }
            project
                .items
                .iter()
                .position(|other| other == item)
                .or_else(|| (project.items.len() == self.project.items.len()).then_some(i))
        });
        self.project = project;
        self.dirty = true;
        true
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo(&self.project)
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    fn open_project_file(&mut self, path: &Path) -> anyhow::Result<String> {
        self.project_file.clone_from(&self.confirmed_file);
        let path = std::path::absolute(path)?;
        let text = std::fs::read_to_string(&path)?;
        let mut project = MapProject::from_json(&text)?;
        if let Some(dir) = path.parent() {
            for item in &mut project.items {
                if let ItemKind::Mesh { package, .. } = &mut item.kind {
                    if package.is_relative() {
                        *package = dir.join(&*package);
                    }
                }
            }
        }
        let note = format!("Opened map {}", project.name);
        self.confirmed_file = path.display().to_string();
        self.project_file.clone_from(&self.confirmed_file);
        self.project = project;
        self.unsaved.saved(self.project.clone());
        self.known_file.note(&path);
        self.cache = PieceCache::default();
        self.previews.clear();
        self.last_steps = None;
        self.selected = None;
        self.history.clear();
        self.dirty = true;
        Ok(note)
    }

    fn project_json(&self, path: &Path) -> std::io::Result<String> {
        let path = std::path::absolute(path)?;
        let mut project = self.project.clone();
        if let Some(dir) = path.parent() {
            for item in &mut project.items {
                if let ItemKind::Mesh { package, .. } = &mut item.kind {
                    if let Ok(rel) = package.strip_prefix(dir) {
                        *package = rel.to_path_buf();
                    }
                }
            }
        }
        serde_json::to_string_pretty(&project).map_err(std::io::Error::other)
    }

    fn save_project_file(&mut self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = crate::prefs::non_empty_parent(path) {
            std::fs::create_dir_all(dir)?;
        }
        write_atomic(path, self.project_json(path)?.as_bytes())?;
        self.confirmed_file = path.display().to_string();
        self.unsaved.saved(self.project.clone());
        self.known_file.note(path);
        Ok(())
    }

    /// Save, but ask once before replacing a file not seen here.
    fn save_or_ask(&mut self, path: &Path) -> std::io::Result<()> {
        let json = self.project_json(path)?;
        self.known_file.check(path, json.as_bytes())?;
        self.save_project_file(path)
    }

    fn may_replace(&mut self, target: &str, events: &mut Vec<MapEvent>) -> bool {
        let ok = self.unsaved.may_replace(self.project.clone(), target);
        if !ok {
            events.push(MapEvent::Error(
                "There are unsaved changes. Open again to drop them.".into(),
            ));
        }
        ok
    }

    fn add(&mut self, mut item: MapItem) {
        // Drop new things in front of the last selected one, or at the origin.
        if let Some(sel) = self.selected.and_then(|i| self.project.items.get(i)) {
            item.location[0] += sel.location[0] + 128.0;
            item.location[1] += sel.location[1];
        }
        self.project.items.push(item);
        self.selected = Some(self.project.items.len() - 1);
        self.dirty = true;
    }

    fn brush(shape: BrushShape, csg: Csg, z: f32) -> MapItem {
        MapItem::new(
            ItemKind::Brush {
                shape,
                csg,
                texture: None,
            },
            [0.0, 0.0, z],
        )
    }

    /// Draw the panel. `selection` is the Content Browser selection (for
    /// adding meshes and map pieces).
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        selection: Option<(&Path, Option<&PackageEntry>)>,
    ) -> Vec<MapEvent> {
        let mut events = Vec::new();
        let ctx = ui.ctx().clone();
        let clicked = history::buttons(ui, self.can_undo(), self.can_redo());
        if let Some(step) = history::shortcut(&ctx).or(clicked) {
            self.step(step);
        }
        ui.label(
            RichText::new(
                "Carve rooms out of solid space, add solid shapes, drop in models or \
                 pieces of maps from any game, then place starts, pickups and lights.",
            )
            .size(11.0)
            .color(theme::text_dim()),
        );
        ui.add_space(4.0);
        self.map_ui(ui, &mut events);
        self.add_ui(ui, selection, &mut events);
        if ui
            .button("👁 Show map in viewport")
            .on_hover_text("After previewing another asset")
            .clicked()
        {
            self.dirty = true;
        }
        self.items_ui(ui, &mut events);
        self.selected_ui(ui, selection);
        self.export_ui(ui, &mut events);
        if history::settled(&ctx) {
            self.history.record(&self.project);
        }
        if self.dirty {
            self.dirty = false;
            events.push(self.scene_event());
        }
        events
    }

    fn map_ui(&mut self, ui: &mut egui::Ui, events: &mut Vec<MapEvent>) {
        egui::CollapsingHeader::new("Map")
            .default_open(true)
            .show(ui, |ui| {
                egui::Grid::new("map_props").num_columns(2).show(ui, |ui| {
                    let l = ui.label("Name");
                    ui.text_edit_singleline(&mut self.project.name)
                        .labelled_by(l.id)
                        .on_hover_text(
                            "File name; the prefix picks the game type (DM-, CTF-, ...)",
                        );
                    ui.end_row();
                    let l = ui.label("Title");
                    ui.text_edit_singleline(&mut self.project.title)
                        .labelled_by(l.id);
                    ui.end_row();
                    let l = ui.label("Author");
                    ui.text_edit_singleline(&mut self.project.author)
                        .labelled_by(l.id);
                    ui.end_row();
                    ui.label("Game");
                    let before = self.project.game;
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.project.game, TargetGame::Ut2004, "UT2004");
                        ui.selectable_value(&mut self.project.game, TargetGame::Ut99, "UT99");
                    });
                    if before != self.project.game {
                        self.dirty = true;
                    }
                    ui.end_row();
                });
                ui.horizontal(|ui| {
                    if ui
                        .button("✨ Starter map")
                        .on_hover_text(
                            "A carved room with a platform, ramp, starts, lights and pickups",
                        )
                        .clicked()
                    {
                        self.project =
                            MapProject::starter(self.project.name.clone(), self.project.game);
                        self.last_steps = None;
                        self.selected = None;
                        self.dirty = true;
                    }
                    if ui.button("🗋 Empty").clicked() {
                        self.project =
                            MapProject::new(self.project.name.clone(), self.project.game);
                        self.last_steps = None;
                        self.selected = None;
                        self.dirty = true;
                    }
                });
                let r = ui.add(
                    egui::TextEdit::singleline(&mut self.project_file)
                        .desired_width(ui.available_width()),
                );
                crate::viewport::name_widget(&r, egui::Role::TextInput, "Project file");
                ui.horizontal(|ui| {
                    if ui.button("📂 Open").clicked() {
                        let path = PathBuf::from(self.project_file.trim());
                        if self.may_replace(&crate::builder::path_target_key(&path), events) {
                            match self.open_project_file(&path) {
                                Ok(note) => events.push(MapEvent::Info(note)),
                                Err(e) => {
                                    events.push(MapEvent::Error(format!("Open failed: {e:#}")))
                                }
                            }
                        }
                    }
                    if ui.button("💾 Save").clicked() {
                        let path = PathBuf::from(self.project_file.trim());
                        match self.save_or_ask(&path) {
                            Ok(()) => events.push(MapEvent::Saved(
                                crate::saved::Saved::new(
                                    format!("Saved {}", path.display()),
                                    path.clone(),
                                )
                                .next(crate::saved::NEXT_MAP_PROJECT),
                            )),
                            Err(e) => events.push(MapEvent::Error(format!("Save failed: {e}"))),
                        }
                    }
                });
            });
    }

    fn add_ui(
        &mut self,
        ui: &mut egui::Ui,
        selection: Option<(&Path, Option<&PackageEntry>)>,
        events: &mut Vec<MapEvent>,
    ) {
        egui::CollapsingHeader::new("Add")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .button("➖ Carve room")
                        .on_hover_text("Subtract brush: hollows out space to play in")
                        .clicked()
                    {
                        self.add(Self::brush(
                            BrushShape::Box {
                                x: 1024.0,
                                y: 1024.0,
                                z: 512.0,
                            },
                            Csg::Subtract,
                            256.0,
                        ));
                    }
                    if ui.button("■ Block").on_hover_text("Solid box").clicked() {
                        self.add(Self::brush(
                            BrushShape::Box {
                                x: 256.0,
                                y: 256.0,
                                z: 256.0,
                            },
                            Csg::Add,
                            128.0,
                        ));
                    }
                    if ui.button("Pillar").clicked() {
                        self.add(Self::brush(
                            BrushShape::Cylinder {
                                radius: 64.0,
                                height: 512.0,
                                sides: 12,
                            },
                            Csg::Add,
                            256.0,
                        ));
                    }
                    if ui.button("Ramp").clicked() {
                        self.add(Self::brush(
                            BrushShape::Ramp {
                                x: 512.0,
                                y: 256.0,
                                z: 128.0,
                            },
                            Csg::Add,
                            64.0,
                        ));
                    }
                    if ui.button("Stairs").clicked() {
                        self.add(Self::brush(
                            BrushShape::Stairs {
                                steps: 8,
                                width: 256.0,
                                step_depth: 32.0,
                                step_height: 16.0,
                            },
                            Csg::Add,
                            64.0,
                        ));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("🏃 Player start").clicked() {
                        self.add(MapItem::new(ItemKind::PlayerStart { team: None }, [0.0, 0.0, 64.0]));
                    }
                    if ui.button("💡 Light").clicked() {
                        self.add(MapItem::new(
                            ItemKind::Light {
                                radius: 64.0,
                                brightness: 160.0,
                                hue: 0,
                                saturation: 255,
                            },
                            [0.0, 0.0, 384.0],
                        ));
                    }
                });
                ui.horizontal(|ui| {
                    let combo = egui::ComboBox::from_id_salt("pickup_pick")
                        .selected_text(PICKUPS[self.pickup_pick].label)
                        .width(170.0)
                        .show_ui(ui, |ui| {
                            for (i, p) in PICKUPS.iter().enumerate() {
                                ui.selectable_value(&mut self.pickup_pick, i, p.label);
                            }
                        });
                    crate::viewport::name_combo(&combo.response, "Pickup to add");
                    if ui.button("➕ Pickup").clicked() {
                        self.add(MapItem::new(
                            ItemKind::Pickup {
                                pickup: PICKUPS[self.pickup_pick].id.to_string(),
                            },
                            [0.0, 0.0, 40.0],
                        ));
                    }
                });
                ui.separator();
                let label = match selection {
                    Some((p, Some(o))) => format!(
                        "➕ Add {} from {}",
                        o.name,
                        p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                    ),
                    Some((p, None)) => format!(
                        "➕ Add {}",
                        p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default()
                    ),
                    None => "➕ Add selected asset".into(),
                };
                let can_add = selection.is_some();
                if ui
                    .add_enabled(can_add, egui::Button::new(label))
                    .on_hover_text(
                        "A model from any game, or a whole map. Pick it in the Content Browser first.",
                    )
                    .clicked()
                {
                    if let Some((path, obj)) = selection {
                        self.add_asset(path, obj.map(|o| o.name.clone()), None, events);
                    }
                }
                let is_map = selection.is_some_and(|(p, o)| {
                    o.is_none()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| ["unr", "ut2", "un2"].contains(&e.to_ascii_lowercase().as_str()))
                });
                if is_map
                    && ui
                        .button("✂ Add a 2048-unit piece of this map")
                        .on_hover_text(
                            "Crops the map around its centre; edit the crop box under Selected to move it",
                        )
                        .clicked()
                {
                    if let Some((path, _)) = selection {
                        match self.cache.get(path, None, &None) {
                            Ok(piece) => {
                                let crop = centered_crop(piece.geometry.polys.iter().flat_map(|p| p.verts.iter().copied()));
                                self.add_asset(path, None, Some(crop), events);
                            }
                            Err(e) => events.push(MapEvent::Error(format!("Map Builder: {e}"))),
                        }
                    }
                }
            });
    }

    /// Add a Content Browser pick ("Use in Map Builder") as a new item.
    /// Returns the log line: `Ok` for a note, `Err` for a failure.
    pub fn add_from_browser(
        &mut self,
        path: &Path,
        object: Option<&str>,
    ) -> Result<String, String> {
        let mut events = Vec::new();
        self.add_asset(path, object.map(str::to_string), None, &mut events);
        match events.pop() {
            Some(MapEvent::Error(e)) => Err(e),
            Some(MapEvent::Info(note)) => Ok(note),
            _ => Ok(String::new()),
        }
    }

    fn add_asset(
        &mut self,
        path: &Path,
        object: Option<String>,
        crop: Option<CropBox>,
        events: &mut Vec<MapEvent>,
    ) {
        match self.cache.get(path, object.as_deref(), &crop) {
            Ok(piece) => {
                events.push(MapEvent::Info(format!(
                    "Added {} ({} polygons)",
                    piece.note,
                    piece.geometry.polys.len()
                )));
                self.add(MapItem::new(
                    ItemKind::Mesh {
                        package: path.to_path_buf(),
                        object,
                        crop,
                    },
                    [0.0; 3],
                ));
            }
            Err(e) => events.push(MapEvent::Error(format!("Map Builder: {e}"))),
        }
    }

    fn items_ui(&mut self, ui: &mut egui::Ui, events: &mut Vec<MapEvent>) {
        // Delete removes the selected item when no text field has the keys.
        if let Some(i) = self.selected.filter(|i| *i < self.project.items.len()) {
            let delete = ui.ctx().memory(|m| m.focused().is_none())
                && ui.input(|inp| inp.key_pressed(egui::Key::Delete));
            if delete {
                self.project.items.remove(i);
                self.selected = None;
                self.dirty = true;
            }
        }
        egui::CollapsingHeader::new(format!("Items ({})", self.project.items.len()))
            .default_open(true)
            .show(ui, |ui| {
                // 0 select, 1 duplicate, -1 delete, 2 focus, 3 up, 4 down.
                let mut action: Option<(usize, i32)> = None;
                let mut step = None;
                let (can_undo, can_redo) = (self.can_undo(), self.can_redo());
                let count = self.project.items.len();
                for (i, item) in self.project.items.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let icon = match &item.kind {
                            ItemKind::Brush {
                                csg: Csg::Subtract, ..
                            } => "➖",
                            ItemKind::Brush { .. } => "■",
                            ItemKind::Mesh { .. } => "📦",
                            ItemKind::PlayerStart { .. } => "🏃",
                            ItemKind::Light { .. } => "💡",
                            ItemKind::Pickup { .. } => "✚",
                        };
                        let sel = self.selected == Some(i);
                        // Buttons first from the right; the name takes what's left.
                        // Only the selected row shows them, so the list stays
                        // calm; every row has them on right-click.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if sel {
                                if ui.small_button("✖").on_hover_text("Delete (Del)").clicked() {
                                    action = Some((i, -1));
                                }
                                if ui
                                    .small_button("Duplicate")
                                    .on_hover_text("Add a copy next to it")
                                    .clicked()
                                {
                                    action = Some((i, 1));
                                }
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let r = ui
                                        .add(
                                            egui::Button::selectable(
                                                sel,
                                                format!("{icon} {}", item.display_name()),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(format!(
                                            "{}\nClick to select. Double-click to look at it. \
                                             Right-click for more.",
                                            item.display_name()
                                        ));
                                    if r.double_clicked() {
                                        action = Some((i, 2));
                                    } else if r.clicked() {
                                        action = Some((i, 0));
                                    }
                                    r.context_menu(|ui| {
                                        let label = if sel { "Deselect (Esc)" } else { "Select" };
                                        if ui.button(label).clicked() {
                                            action = Some((i, 0));
                                        }
                                        if ui.button("🔍 Look at it").clicked() {
                                            action = Some((i, 2));
                                        }
                                        ui.separator();
                                        if ui.button("Duplicate").clicked() {
                                            action = Some((i, 1));
                                        }
                                        if ui
                                            .add_enabled(i > 0, egui::Button::new("Move up"))
                                            .clicked()
                                        {
                                            action = Some((i, 3));
                                        }
                                        if ui
                                            .add_enabled(
                                                i + 1 < count,
                                                egui::Button::new("Move down"),
                                            )
                                            .clicked()
                                        {
                                            action = Some((i, 4));
                                        }
                                        ui.separator();
                                        if ui.button("✖ Delete").clicked() {
                                            action = Some((i, -1));
                                        }
                                        ui.separator();
                                        history::menu_items(ui, can_undo, can_redo, &mut step);
                                    });
                                },
                            );
                        });
                    });
                }
                match action {
                    Some((i, 0)) => {
                        self.selected = if self.selected == Some(i) {
                            None
                        } else {
                            Some(i)
                        };
                        self.dirty = true;
                    }
                    Some((i, 2)) => {
                        if self.selected != Some(i) {
                            self.selected = Some(i);
                            self.dirty = true;
                        }
                        events.extend(self.focus_event(i));
                    }
                    Some((i, d @ (3 | 4))) => {
                        let j = if d == 3 { i - 1 } else { i + 1 };
                        self.project.items.swap(i, j);
                        self.selected = match self.selected {
                            Some(s) if s == i => Some(j),
                            Some(s) if s == j => Some(i),
                            s => s,
                        };
                        self.dirty = true;
                    }
                    Some((i, -1)) => {
                        self.project.items.remove(i);
                        self.selected = None;
                        self.dirty = true;
                    }
                    Some((i, _)) => {
                        let mut copy = self.project.items[i].clone();
                        copy.location[0] += 128.0;
                        self.project.items.insert(i + 1, copy);
                        self.selected = Some(i + 1);
                        self.dirty = true;
                    }
                    None => {}
                }
                if let Some(step) = step {
                    self.step(step);
                }
                ui.checkbox(&mut self.snap, "Snap to 16-unit grid");
            });
    }

    fn selected_ui(
        &mut self,
        ui: &mut egui::Ui,
        selection: Option<(&Path, Option<&PackageEntry>)>,
    ) {
        let Some(i) = self.selected.filter(|i| *i < self.project.items.len()) else {
            return;
        };
        let snap = self.snap;
        let game = self.project.game;
        let textures = self.textures.get(game, ui.ctx());
        let item = &mut self.project.items[i];
        let before = item.clone();
        egui::CollapsingHeader::new("Selected")
            .default_open(true)
            .show(ui, |ui| {
                egui::Grid::new("item_props").num_columns(2).show(ui, |ui| {
                    let l = ui.label("Label");
                    ui.text_edit_singleline(&mut item.label).labelled_by(l.id);
                    ui.end_row();
                    ui.label("Location");
                    vec3_ui(ui, &mut item.location, if snap { 16.0 } else { 1.0 });
                    ui.end_row();
                    ui.label("Rotation °");
                    ui.horizontal(|ui| {
                        for (k, name) in ["Pitch", "Yaw", "Roll"].iter().enumerate() {
                            let r = ui
                                .add(
                                    egui::DragValue::new(&mut item.rotation[k])
                                        .speed(1.0)
                                        .suffix("°"),
                                )
                                .on_hover_text(*name);
                            crate::viewport::name_widget(&r, egui::Role::SpinButton, name);
                        }
                    });
                    ui.end_row();
                    if matches!(item.kind, ItemKind::Brush { .. } | ItemKind::Mesh { .. }) {
                        ui.label("Scale");
                        ui.horizontal(|ui| {
                            for (axis, v) in ["X", "Y", "Z"].iter().zip(&mut item.scale) {
                                let r = ui.add(egui::DragValue::new(v).speed(0.01));
                                crate::viewport::name_widget(
                                    &r,
                                    egui::Role::SpinButton,
                                    &format!("Scale {axis}"),
                                );
                            }
                        });
                        ui.end_row();
                    }
                    kind_ui(
                        ui,
                        &mut item.kind,
                        picked_texture(selection),
                        textures.as_deref().map(|ix| (game, ix)),
                    );
                });
            });
        if snap && item.location != before.location {
            item.location = item.location.map(|v| (v / 16.0).round() * 16.0);
        }
        if *item != before {
            self.dirty = true;
        }
    }

    fn export_ui(&mut self, ui: &mut egui::Ui, events: &mut Vec<MapEvent>) {
        egui::CollapsingHeader::new("Build & export")
            .default_open(true)
            .show(ui, |ui| {
                let mut problems = self.project.check();
                if let Some(ix) = self.textures.get(self.project.game, ui.ctx()) {
                    problems.extend(unknown_textures(&self.project, &ix));
                }
                for problem in problems {
                    ui.label(
                        RichText::new(format!("⚠ {problem}"))
                            .color(theme::warn())
                            .size(11.0),
                    );
                }
                ui.horizontal(|ui| {
                    let l = ui.label("Folder");
                    self.picker.pick_folder_button(
                        ui,
                        1,
                        &mut self.export_dir,
                        "Choose Map Export Folder",
                        "Choose an export folder",
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.export_dir)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(l.id);
                });
                let label = format!("🗺 Export {} map (.t3d + glTF)", self.project.game.label());
                let button = egui::Button::new(RichText::new(label).color(theme::text_bright()))
                    .fill(theme::accent());
                if ui.add(button).clicked() {
                    match self.export() {
                        Ok((dir, steps, warnings)) => {
                            events.push(MapEvent::Saved(
                                crate::saved::Saved::new(
                                    format!("Exported map to {}", dir.display()),
                                    dir.clone(),
                                )
                                .next(crate::saved::NEXT_MAP),
                            ));
                            for w in &warnings {
                                events.push(MapEvent::Error(format!("Map: {w}")));
                            }
                            self.last_steps = Some(steps);
                            self.last_warnings = warnings;
                        }
                        Err(e) => events.push(MapEvent::Error(format!("Map export failed: {e:#}"))),
                    }
                }
                if let Some(steps) = &self.last_steps {
                    ui.label(RichText::new("To play it:").color(theme::text_bright()));
                    ui.label(RichText::new(steps).size(11.0));
                }
                for w in &self.last_warnings {
                    ui.label(
                        RichText::new(format!("⚠ {w}"))
                            .color(theme::warn())
                            .size(11.0),
                    );
                }
            });
    }

    /// Write `<folder>/<Map>/<Map>.t3d`, `<Map>.map.json` and `gltf/`.
    fn export(&mut self) -> anyhow::Result<(PathBuf, String, Vec<String>)> {
        let safe_name =
            unrealizer_core::export::gltf::sanitize_file_stem(&self.project.name, "Map");
        let dir = PathBuf::from(self.export_dir.trim()).join(&safe_name);
        std::fs::create_dir_all(&dir)?;
        let out = t3d::write(&self.project, &mut self.cache);
        let t3d_name = format!("{safe_name}.t3d");
        let json_path = dir.join(format!("{safe_name}.map.json"));
        let json = self.project_json(&json_path)?;
        write_atomic(&dir.join(&t3d_name), out.text.as_bytes())?;
        write_atomic(&json_path, json.as_bytes())?;
        export_gltf(&self.project, &mut self.cache, &dir.join("gltf"))?;
        Ok((
            dir,
            t3d::how_to_play(&self.project, &t3d_name),
            out.warnings,
        ))
    }
}

fn vec3_ui(ui: &mut egui::Ui, v: &mut [f32; 3], speed: f32) {
    ui.horizontal(|ui| {
        for (k, axis) in ["X", "Y", "Z"].iter().enumerate() {
            ui.add(
                egui::DragValue::new(&mut v[k])
                    .speed(speed)
                    .prefix(format!("{axis} ")),
            );
        }
    });
}

/// Warn under the Texture field that the game has no texture by that name,
/// with a one-click fix when a close name exists.
fn texture_warning_ui(
    ui: &mut egui::Ui,
    texture: &mut Option<String>,
    name: &str,
    game: TargetGame,
    suggestion: Option<String>,
) {
    let game = game.label();
    ui.label(
        RichText::new(format!("⚠ {game} has no texture named {name}"))
            .color(theme::warn())
            .size(10.5),
    )
    .on_hover_text(format!(
        "Not found in {game}'s Textures folder. UnrealEd uses its default texture for \
         names it can't find. If {name} is in another package, open that package in \
         UnrealEd's Texture Browser before you import the map."
    ));
    if let Some(s) = suggestion {
        if ui
            .button(format!("Use {s}"))
            .on_hover_text(format!("Change the texture to {s}"))
            .clicked()
        {
            *texture = Some(s);
        }
    }
}

/// The texture selected in the Content Browser, as (name, package file name).
fn picked_texture<'a>(
    selection: Option<(&'a Path, Option<&'a PackageEntry>)>,
) -> Option<(&'a str, String)> {
    let (path, obj) = selection?;
    let obj = obj?;
    let class = obj.class.to_ascii_lowercase();
    if !class.contains("texture") || class == "texturecube" {
        return None;
    }
    let file = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some((obj.name.as_str(), file))
}

fn kind_ui(
    ui: &mut egui::Ui,
    kind: &mut ItemKind,
    picked: Option<(&str, String)>,
    textures: Option<(TargetGame, &TextureIndex)>,
) {
    match kind {
        ItemKind::Brush {
            shape,
            csg,
            texture,
        } => {
            ui.label("CSG");
            ui.horizontal(|ui| {
                ui.selectable_value(csg, Csg::Subtract, "Carve (subtract)");
                ui.selectable_value(csg, Csg::Add, "Solid (add)");
            });
            ui.end_row();
            let drag = |ui: &mut egui::Ui, v: &mut f32, name: &str| {
                ui.add(
                    egui::DragValue::new(v)
                        .speed(8.0)
                        .range(1.0..=65536.0)
                        .prefix(format!("{name} ")),
                );
            };
            ui.label("Size");
            ui.horizontal(|ui| match shape {
                BrushShape::Box { x, y, z } | BrushShape::Ramp { x, y, z } => {
                    drag(ui, x, "X");
                    drag(ui, y, "Y");
                    drag(ui, z, "Z");
                }
                BrushShape::Cylinder {
                    radius,
                    height,
                    sides,
                } => {
                    drag(ui, radius, "R");
                    drag(ui, height, "H");
                    ui.add(egui::DragValue::new(sides).range(3..=16).prefix("sides "));
                }
                BrushShape::Stairs {
                    steps,
                    width,
                    step_depth,
                    step_height,
                } => {
                    ui.add(egui::DragValue::new(steps).range(1..=64).prefix("steps "));
                    drag(ui, width, "W");
                    drag(ui, step_depth, "D");
                    drag(ui, step_height, "H");
                }
            });
            ui.end_row();
            let l = ui.label("Texture");
            ui.vertical(|ui| {
                let mut text = texture.clone().unwrap_or_default();
                if ui
                    .add(
                        egui::TextEdit::singleline(&mut text)
                            .hint_text("editor default")
                            .desired_width(160.0),
                    )
                    .labelled_by(l.id)
                    .on_hover_text(
                        "Texture name in the game, e.g. Wal2 (UT99). Empty = editor default. \
                         Or click a texture in the Content Browser and press Use.",
                    )
                    .changed()
                {
                    *texture = (!text.trim().is_empty()).then_some(text);
                }
                if let (Some(name), Some((game, index))) = (texture.clone(), textures) {
                    if let TextureCheck::Unknown { suggestion } = index.check(&name) {
                        texture_warning_ui(ui, texture, &name, game, suggestion);
                    }
                }
                match picked {
                    Some((name, file)) => {
                        if ui
                            .button(format!("🖼 Use {name}"))
                            .on_hover_text(format!(
                                "Put this brush's texture to {name} from {file}. Before you \
                                 import the map, open {file} in UnrealEd's Texture Browser."
                            ))
                            .clicked()
                        {
                            *texture = Some(name.to_string());
                        }
                    }
                    None => {
                        ui.label(
                            RichText::new("Tip: click a texture in the Content Browser to use it.")
                                .size(10.5)
                                .color(theme::text_dim()),
                        );
                    }
                }
            });
            ui.end_row();
        }
        ItemKind::Mesh {
            package,
            object,
            crop,
        } => {
            ui.label("From");
            ui.label(
                RichText::new(format!(
                    "{}{}",
                    package.display(),
                    object
                        .as_deref()
                        .map(|o| format!(" › {o}"))
                        .unwrap_or_default()
                ))
                .size(10.5),
            );
            ui.end_row();
            if let Some(c) = crop {
                ui.label("Crop min");
                vec3_ui(ui, &mut c.min, 16.0);
                ui.end_row();
                ui.label("Crop max");
                vec3_ui(ui, &mut c.max, 16.0);
                ui.end_row();
            }
        }
        ItemKind::PlayerStart { team } => {
            ui.label("Team");
            ui.horizontal(|ui| {
                ui.selectable_value(team, None, "Any");
                ui.selectable_value(team, Some(0), "Red");
                ui.selectable_value(team, Some(1), "Blue");
            });
            ui.end_row();
        }
        ItemKind::Light {
            radius,
            brightness,
            hue,
            saturation,
        } => {
            let l = ui.label("Brightness");
            ui.add(egui::Slider::new(brightness, 0.0..=255.0))
                .labelled_by(l.id);
            ui.end_row();
            let l = ui.label("Radius");
            ui.add(egui::Slider::new(radius, 1.0..=255.0))
                .labelled_by(l.id);
            ui.end_row();
            let l = ui.label("Hue");
            ui.add(egui::Slider::new(hue, 0..=255)).labelled_by(l.id);
            ui.end_row();
            let l = ui.label("Saturation");
            ui.add(egui::Slider::new(saturation, 0..=255))
                .labelled_by(l.id)
                .on_hover_text("255 = white light (UnrealEd convention)");
            ui.end_row();
        }
        ItemKind::Pickup { pickup } => {
            ui.label("Pickup");
            let current =
                unrealizer_core::mapbuild::pickup(pickup).map_or(pickup.as_str(), |p| p.label);
            let combo = egui::ComboBox::from_id_salt("item_pickup")
                .selected_text(current.to_string())
                .show_ui(ui, |ui| {
                    for p in PICKUPS {
                        if ui
                            .selectable_label(p.id == pickup.as_str(), p.label)
                            .clicked()
                        {
                            *pickup = p.id.to_string();
                        }
                    }
                });
            crate::viewport::name_combo(&combo.response, "Pickup item");
            ui.end_row();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_selected_texture_can_be_picked() {
        let pkg = Path::new("/games/UT99/Textures/GenFluid.utx");
        let tex = PackageEntry {
            name: "Wal2".into(),
            class: "Texture".into(),
            export_index: None,
        };
        let mesh = PackageEntry {
            name: "Soldier".into(),
            class: "LodMesh".into(),
            export_index: None,
        };
        assert_eq!(
            picked_texture(Some((pkg, Some(&tex)))),
            Some(("Wal2", "GenFluid.utx".to_string()))
        );
        assert_eq!(picked_texture(Some((pkg, Some(&mesh)))), None);
        assert_eq!(picked_texture(Some((pkg, None))), None);
        assert_eq!(picked_texture(None), None);
    }

    #[test]
    fn starter_previews_every_item() {
        let mut b = MapBuilder::default();
        let MapEvent::Show(models) = b.scene_event() else {
            panic!("expected a scene");
        };
        assert_eq!(models.len(), b.project.items.len());
        // The carved room is drawn inside-out in the subtract colour.
        assert_eq!(models[0].0.materials[0].base_color, SUB_COLOR);
        assert!(b.last_warnings.is_empty());
    }

    fn frame(ctx: &egui::Context, b: &mut MapBuilder, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            b.ui(ui, None);
        });
        out.textures_delta.clear();
    }

    fn ctrl_key(key: egui::Key, shift: bool) -> egui::Event {
        let mut modifiers = egui::Modifiers::COMMAND;
        modifiers.shift = shift;
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn ctrl_z_undoes_and_ctrl_shift_z_redoes_an_edit() {
        let ctx = egui::Context::default();
        let mut b = MapBuilder::default();
        let start = b.project.items.len();
        frame(&ctx, &mut b, vec![]);
        b.add(MapBuilder::brush(
            BrushShape::Box {
                x: 64.0,
                y: 64.0,
                z: 64.0,
            },
            Csg::Add,
            0.0,
        ));
        frame(&ctx, &mut b, vec![]);
        assert_eq!(b.project.items.len(), start + 1);
        frame(&ctx, &mut b, vec![ctrl_key(egui::Key::Z, false)]);
        assert_eq!(b.project.items.len(), start);
        assert_eq!(b.selected, None, "selection of a removed item is dropped");
        frame(&ctx, &mut b, vec![ctrl_key(egui::Key::Z, true)]);
        assert_eq!(b.project.items.len(), start + 1);
        frame(&ctx, &mut b, vec![ctrl_key(egui::Key::Z, false)]);
        frame(&ctx, &mut b, vec![ctrl_key(egui::Key::Y, false)]);
        assert_eq!(b.project.items.len(), start + 1);
    }

    #[test]
    fn unknown_texture_name_warns_and_offers_the_close_one() {
        use egui_kittest::kittest::Queryable;

        let mut b = MapBuilder::default();
        let mut ix = TextureIndex::default();
        ix.add("GenFluid", "Wal2");
        b.textures = TextureLookup {
            game: Some(b.project.game),
            pending: None,
            index: Some(Arc::new(ix)),
        };
        b.add(MapBuilder::brush(
            BrushShape::Box {
                x: 64.0,
                y: 64.0,
                z: 64.0,
            },
            Csg::Add,
            0.0,
        ));
        b.project.items.last_mut().unwrap().kind = ItemKind::Brush {
            shape: BrushShape::Box {
                x: 64.0,
                y: 64.0,
                z: 64.0,
            },
            csg: Csg::Add,
            texture: Some("Wall2".into()),
        };

        let mut h = egui_kittest::Harness::builder()
            .with_size([480.0, 2400.0])
            .with_accessibility_check(false)
            .build_ui_state(
                |ui, b: &mut MapBuilder| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        b.ui(ui, None);
                    });
                },
                b,
            );
        h.run_ok();
        h.get_by_label("⚠ UT2004 has no texture named Wall2");
        assert!(h
            .query_by_label_contains(
                "has no texture named Wall2, so UnrealEd will use its default. Did you mean Wal2?"
            )
            .is_some());
        h.get_by_label("Use Wal2").click();
        h.run_ok();
        let ItemKind::Brush { texture, .. } = &h.state().project.items.last().unwrap().kind else {
            panic!("not a brush");
        };
        assert_eq!(texture.as_deref(), Some("Wal2"));
        assert!(h.query_by_label_contains("has no texture named").is_none());
    }

    #[test]
    fn white_light_is_white() {
        assert_eq!(hue_rgb(0, 255), [1.0, 1.0, 1.0]);
        assert_eq!(hue_rgb(0, 0), [1.0, 0.0, 0.0]);
    }

    #[test]
    fn undo_tracks_selected_item_through_reorder_and_removal() {
        let mut b = MapBuilder::default();
        b.history.record(&b.project);
        b.project.items.swap(0, 1);
        b.selected = Some(0);
        assert!(b.step(Step::Undo));
        assert_eq!(b.selected, Some(1));
        assert!(b.step(Step::Redo));
        assert_eq!(b.selected, Some(0));
        b.project.items[0].label = "Edited".into();
        assert!(b.step(Step::Undo));
        assert_eq!(b.selected, Some(0));
        b.project.items.insert(
            0,
            MapItem::new(ItemKind::PlayerStart { team: None }, [999.0; 3]),
        );
        assert!(b.step(Step::Undo));
        assert_eq!(b.selected, None);
    }

    #[test]
    fn crop_uses_uncropped_bounds() {
        let crop = centered_crop([[4000., -20., -50.], [6000., 60., 50.]].into_iter());
        assert_eq!(crop.min, [3976., -1004., -1024.]);
        assert_eq!(crop.max, [6024., 1044., 1024.]);
    }

    fn map_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("map-{tag}-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn failed_open_restores_last_map_destination() {
        let dir = map_dir("failed-open");
        let good = dir.join("A.json");
        let bad = dir.join("B.json");
        let mut b = MapBuilder::default();
        b.save_project_file(&good).unwrap();
        std::fs::write(&bad, "broken").unwrap();
        b.project_file = bad.display().to_string();
        assert!(b.open_project_file(&bad).is_err());
        let dest = PathBuf::from(&b.project_file);
        assert_eq!(dest, good);
        b.save_project_file(&dest).unwrap();
        assert_eq!(std::fs::read(&bad).unwrap(), b"broken");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_map_replaces_file_without_truncating_previous_copy() {
        let dir = map_dir("atomic");
        let path = dir.join("map.json");
        let old = dir.join("original");
        std::fs::write(&path, "sentinel").unwrap();
        std::fs::hard_link(&path, &old).unwrap();
        MapBuilder::default().save_project_file(&path).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"sentinel");
        MapProject::from_json(&std::fs::read_to_string(path).unwrap()).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saving_over_another_map_needs_a_second_save() {
        let dir = map_dir("other");
        let path = dir.join("map.json");
        // The last session's map.
        MapBuilder::default().save_or_ask(&path).unwrap();
        let mut b = MapBuilder::default();
        b.project.name = "DM-Other".into();
        assert!(b.save_or_ask(&path).is_err());
        assert!(!std::fs::read_to_string(&path).unwrap().contains("DM-Other"));
        b.save_or_ask(&path).unwrap();
        // An opened map saves without a question.
        let mut b = MapBuilder::default();
        b.open_project_file(&path).unwrap();
        assert_eq!(b.project.name, "DM-Other");
        b.project.name = "DM-Third".into();
        b.save_or_ask(&path).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn relative_map_package_round_trips() {
        let dir = map_dir("relative");
        let file = dir.join("map.json");
        let mut project = MapProject::new("DM-Test", TargetGame::Ut2004);
        project.items.push(MapItem::new(
            ItemKind::Mesh {
                package: "Meshes/A.usx".into(),
                object: None,
                crop: None,
            },
            [0.; 3],
        ));
        std::fs::write(&file, project.to_json()).unwrap();
        let mut b = MapBuilder::default();
        b.open_project_file(&file).unwrap();
        assert!(
            matches!(&b.project.items[0].kind, ItemKind::Mesh{package,..} if package == &dir.join("Meshes/A.usx"))
        );
        b.save_project_file(&file).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), project.to_json());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_map_retries_cached_failures() {
        let dir = map_dir("cache");
        let path = dir.join("missing.usx");
        let mut b = MapBuilder::default();
        let missing = b.cache.get(&path, None, &None).unwrap_err();
        b.preview(0).unwrap();
        assert!(!b.previews.is_empty());
        std::fs::write(&path, "invalid package").unwrap();
        let file = dir.join("project.json");
        b.save_project_file(&file).unwrap();
        b.open_project_file(&file).unwrap();
        assert!(b.previews.is_empty());
        let error = b.cache.get(&path, None, &None).unwrap_err();
        assert_ne!(error, missing);
        assert_eq!(
            error,
            PieceCache::default().get(&path, None, &None).unwrap_err()
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_map_clears_play_instructions() {
        let dir = map_dir("steps");
        let file = dir.join("B.json");
        std::fs::write(&file, MapProject::new("B", TargetGame::Ut2004).to_json()).unwrap();
        let mut b = MapBuilder {
            last_steps: Some("Import A in UT99".into()),
            ..Default::default()
        };
        b.open_project_file(&file).unwrap();
        assert!(b.last_steps.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn export_sanitizes_traversal_and_illegal_map_names() {
        let root = std::env::temp_dir().join(format!(
            "unrealizer-mapbuilder-export-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let export_root = root.join("exports");
        std::fs::create_dir_all(&export_root).unwrap();

        for bad in ["../../pwn", r"C:\pwn", "DM:Test?"] {
            let mut b = MapBuilder {
                export_dir: export_root.display().to_string(),
                ..Default::default()
            };
            b.project.name = bad.into();
            let (dir, _, _) = b.export().expect("sanitized export succeeds");
            assert!(
                dir.starts_with(&export_root),
                "map export escaped root for {bad}: {}",
                dir.display()
            );
            let stem = dir.file_name().unwrap().to_str().unwrap();
            assert!(dir.join(format!("{stem}.t3d")).is_file());
            assert!(dir.join(format!("{stem}.map.json")).is_file());
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn open_project_clears_history() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-mapbuilder-history-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("DM-Loaded.map.json");
        let loaded = MapProject::new("DM-Loaded", TargetGame::Ut2004);
        std::fs::write(&file, loaded.to_json()).unwrap();

        let mut b = MapBuilder::default();
        b.history.record(&b.project);
        b.project.name = "DM-PreviousEdited".into();
        b.history.record(&b.project);
        assert!(b.can_undo());

        b.open_project_file(&file).unwrap();
        assert_eq!(b.project.name, "DM-Loaded");
        assert!(!b.can_undo());
        assert!(!b.can_redo());
        // Loaded or saved projects open at once; edited ones ask first per target.
        assert!(b.may_replace("file:/a.map.json", &mut Vec::new()));
        b.project.name = "Edited".into();
        assert!(!b.may_replace("file:/a.map.json", &mut Vec::new()));
        assert!(!b.may_replace("file:/b.map.json", &mut Vec::new()));
        assert!(b.may_replace("file:/b.map.json", &mut Vec::new()));
        b.save_project_file(&file).unwrap();
        assert!(b.may_replace("file:/c.map.json", &mut Vec::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
