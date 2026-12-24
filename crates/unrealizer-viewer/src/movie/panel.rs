// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The viewer's Movie tab: play a map's Matinee scenes or a shot file in the
//! viewport, drop camera keys from the current view, start from a preset,
//! and export a video in the background.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};

use eframe::egui::{self, RichText};
use glam::Vec3;
use unrealizer_core::assets::matinee::MatineeScene;

use super::presets::{self, Template};
use super::render::{default_loader, render_movie, MovieStage, Output, Progress, RenderOptions};
use super::{CameraKey, CameraTrack, Interp, Movie, Title};
use crate::camera::OrbitCamera;
use crate::photo::{self, PhotoRenderer};
use crate::scene::{AssetKind, Scene};
use crate::theme;
use crate::viewport::Viewport;

pub enum MovieEvent {
    Info(String),
    Saved(crate::saved::Saved),
    Error(String),
    /// Ask the viewer to open this file (the movie's map or character).
    Open(PathBuf),
}

/// Video sizes offered by Export.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ExportPreset {
    Draft720,
    Hd1080p30,
    Hd1080p60,
    Vertical9x16,
    Portrait4x5,
    Square1x1,
    Uhd4k30,
}

impl ExportPreset {
    const ALL: [ExportPreset; 7] = [
        ExportPreset::Draft720,
        ExportPreset::Hd1080p30,
        ExportPreset::Hd1080p60,
        ExportPreset::Vertical9x16,
        ExportPreset::Portrait4x5,
        ExportPreset::Square1x1,
        ExportPreset::Uhd4k30,
    ];
    fn label(self) -> &'static str {
        match self {
            ExportPreset::Draft720 => "Draft 720p 30",
            ExportPreset::Hd1080p30 => "YouTube 1080p 30",
            ExportPreset::Hd1080p60 => "YouTube 1080p 60",
            ExportPreset::Vertical9x16 => "Vertical 9:16 (1080×1920 30)",
            ExportPreset::Portrait4x5 => "Portrait 4:5 (1080×1350 30)",
            ExportPreset::Square1x1 => "Square 1:1 (1080×1080 30)",
            ExportPreset::Uhd4k30 => "Master 4K 30",
        }
    }
    /// (width, height, fps, supersample, draft)
    fn spec(self) -> (u32, u32, f32, u32, bool) {
        match self {
            ExportPreset::Draft720 => (1280, 720, 30.0, 1, true),
            ExportPreset::Hd1080p30 => (1920, 1080, 30.0, 2, false),
            ExportPreset::Hd1080p60 => (1920, 1080, 60.0, 2, false),
            ExportPreset::Vertical9x16 => (1080, 1920, 30.0, 2, false),
            ExportPreset::Portrait4x5 => (1080, 1350, 30.0, 2, false),
            ExportPreset::Square1x1 => (1080, 1080, 30.0, 2, false),
            ExportPreset::Uhd4k30 => (3840, 2160, 30.0, 1, false),
        }
    }
}

enum JobMsg {
    Progress(Progress),
    Done(anyhow::Result<Progress>),
}

struct ExportJob {
    rx: mpsc::Receiver<JobMsg>,
    cancel: Arc<AtomicBool>,
    progress: Progress,
    output: PathBuf,
}

type ScenesLoad = (PathBuf, anyhow::Result<Vec<MatineeScene>>);

const SAVE_AS_SLOT: u64 = 3;

pub struct MoviePanel {
    pub movie: Option<Movie>,
    active: bool,
    saved_keep_camera: Option<bool>,
    pub time: f32,
    pub playing: bool,
    looping: bool,
    /// The playhead moved while paused: show that moment once.
    seek: bool,
    scenes: Option<(PathBuf, Vec<MatineeScene>)>,
    scenes_rx: Option<mpsc::Receiver<ScenesLoad>>,
    selected_scene: Option<usize>,
    preset_seconds: f32,
    file: String,
    /// Write the shot file as soon as the Save As dialog picks a path.
    pending_save: bool,
    output: String,
    export: ExportPreset,
    job: Option<ExportJob>,
    picker: crate::file_dialog::InlinePicker,
    cast: super::cast::CastTools,
}

impl Default for MoviePanel {
    fn default() -> Self {
        let dir = crate::prefs::user_output_dir("movies");
        MoviePanel {
            movie: None,
            active: false,
            saved_keep_camera: None,
            time: 0.0,
            playing: false,
            looping: false,
            seek: false,
            scenes: None,
            scenes_rx: None,
            selected_scene: None,
            preset_seconds: 8.0,
            file: String::new(),
            pending_save: false,
            output: dir.join("movie.mp4").display().to_string(),
            export: ExportPreset::Hd1080p30,
            job: None,
            picker: crate::file_dialog::InlinePicker::default(),
            cast: super::cast::CastTools::default(),
        }
    }
}

fn is_map(scene: &Scene) -> bool {
    scene
        .models()
        .first()
        .is_some_and(|m| m.mesh.kind == AssetKind::Map)
}

fn fmt_time(t: f32) -> String {
    let m = (t / 60.0).floor() as u32;
    format!("{m}:{:05.2}", t - m as f32 * 60.0)
}

impl MoviePanel {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_exporting(&self) -> bool {
        self.job.is_some()
    }

    /// Enter or leave the Movie tab. The viewport keeps its camera while a
    /// movie drives it, and gets its own behaviour back afterwards.
    pub fn set_active(&mut self, active: bool, viewport: &mut Viewport) {
        if active == self.active {
            return;
        }
        self.active = active;
        if active {
            self.saved_keep_camera = Some(viewport.keep_camera);
            viewport.keep_camera = true;
        } else {
            self.playing = false;
            if let Some(k) = self.saved_keep_camera.take() {
                viewport.keep_camera = k;
            }
        }
    }

    /// Per-frame work: read the open map's scenes, advance playback, poll
    /// the export. `source` is the file the viewer has open.
    pub fn sync(
        &mut self,
        ctx: &egui::Context,
        scene: &Scene,
        source: Option<&Path>,
        viewport: &mut Viewport,
        dt: f32,
    ) -> Vec<MovieEvent> {
        let mut events = Vec::new();
        self.poll_scenes(ctx, scene, source);
        self.poll_job(ctx, &mut events);
        if !self.active {
            return events;
        }
        let Some(movie) = &self.movie else {
            return events;
        };
        let duration = movie.duration();
        if self.playing {
            self.time += dt;
            if self.time >= duration {
                if self.looping {
                    self.time = 0.0;
                } else {
                    self.time = duration;
                    self.playing = false;
                }
            }
            ctx.request_repaint();
        }
        if self.playing || self.seek {
            self.seek = false;
            if let Some(cam) = self.camera_at(scene, self.time) {
                viewport.camera = cam;
            }
        }
        events
    }

    fn camera_at(&self, scene: &Scene, t: f32) -> Option<OrbitCamera> {
        let movie = self.movie.as_ref()?;
        let state = movie.camera_at(t)?;
        let depth = if is_map(scene) {
            scene.bounds().map_or(1000.0, |(lo, hi)| {
                ((hi - lo).length() / 40.0).clamp(400.0, 2000.0)
            })
        } else {
            state.focus.unwrap_or_else(|| {
                scene.bounds().map_or(300.0, |(lo, hi)| {
                    state.eye.distance((lo + hi) * 0.5).max(30.0)
                })
            })
        };
        Some(state.orbit(depth))
    }

    fn poll_scenes(&mut self, ctx: &egui::Context, scene: &Scene, source: Option<&Path>) {
        if let Some(rx) = &self.scenes_rx {
            if let Ok((path, result)) = rx.try_recv() {
                self.scenes_rx = None;
                self.selected_scene = None;
                self.scenes = Some((path, result.unwrap_or_default()));
            }
            return;
        }
        let Some(path) = source.filter(|_| is_map(scene)) else {
            return;
        };
        if self.scenes.as_ref().is_some_and(|(p, _)| p == path) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let path = path.to_path_buf();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let (pkg, data) = unrealizer_core::package::Package::open(&path)?;
                Ok(unrealizer_core::assets::matinee::read_scenes(&pkg, &data)?)
            })();
            let _ = tx.send((path, result));
            ctx.request_repaint();
        });
        self.scenes_rx = Some(rx);
    }

    fn poll_job(&mut self, ctx: &egui::Context, events: &mut Vec<MovieEvent>) {
        let Some(job) = &mut self.job else { return };
        let mut finished = None;
        while let Ok(msg) = job.rx.try_recv() {
            match msg {
                JobMsg::Progress(p) => job.progress = p,
                JobMsg::Done(r) => finished = Some(r),
            }
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
        if let Some(result) = finished {
            let output = job.output.clone();
            self.job = None;
            match result {
                Ok(p) => events.push(MovieEvent::Saved(
                    crate::saved::Saved::new(
                        format!(
                            "Exported {} ({} frames in {:.0}s)",
                            output.display(),
                            p.done,
                            p.elapsed_s
                        ),
                        output,
                    )
                    .next(crate::saved::NEXT_MOVIE),
                )),
                Err(e) => events.push(MovieEvent::Error(format!("Movie export failed: {e:#}"))),
            }
        }
    }

    fn set_movie(
        &mut self,
        movie: Movie,
        events: &mut Vec<MovieEvent>,
        label: &str,
        clear_file: bool,
    ) {
        if clear_file {
            self.file.clear();
        }
        events.push(MovieEvent::Info(format!(
            "{label}: {} ({})",
            movie.title,
            fmt_time(movie.duration())
        )));
        self.movie = Some(movie);
        self.time = 0.0;
        self.seek = true;
    }

    /// Bake scene `i` of the open map and start playing it.
    fn play_scene(&mut self, i: usize, events: &mut Vec<MovieEvent>) {
        let Some((path, scenes)) = &self.scenes else {
            return;
        };
        let Some(s) = scenes.get(i) else { return };
        let movie = super::matinee::bake(s, path, super::matinee::BAKE_RATE);
        self.selected_scene = Some(i);
        self.set_movie(movie, events, "Matinee scene", true);
        self.playing = true;
    }

    /// Keyboard: Space plays/pauses, Home rewinds, K drops a camera key,
    /// M sends the picked actor to the view's centre, G makes it fire,
    /// P previews the moment.
    pub fn shortcuts(
        &mut self,
        ctx: &egui::Context,
        scene: &Scene,
        viewport: &Viewport,
    ) -> Vec<MovieEvent> {
        let mut events = Vec::new();
        if !self.active || ctx.egui_wants_keyboard_input() {
            return events;
        }
        let (space, home, k, m, f, p) = ctx.input(|i| {
            let plain = |key| i.key_pressed(key) && i.modifiers.is_none();
            (
                i.key_pressed(egui::Key::Space),
                i.key_pressed(egui::Key::Home),
                plain(egui::Key::K),
                plain(egui::Key::M),
                plain(egui::Key::G),
                plain(egui::Key::P),
            )
        });
        let picked = self.cast.selected;
        if let (Some(movie), Some(i)) = (self.movie.as_mut(), picked) {
            let msg = if m {
                super::cast::move_here(movie, i, self.time, super::Gait::Run, scene, viewport)
            } else if f {
                super::cast::fire(movie, i, self.time, scene)
            } else {
                None
            };
            if let Some(msg) = msg {
                events.push(MovieEvent::Info(msg));
            }
        }
        if p {
            if let Some(movie) = &self.movie {
                self.cast.preview(movie, self.time);
            }
        }
        if space {
            self.toggle_play();
        }
        if home {
            self.time = 0.0;
            self.seek = true;
        }
        if k {
            self.add_key(scene, viewport, &mut events);
        }
        events
    }

    fn toggle_play(&mut self) {
        if let Some(m) = &self.movie {
            if !self.playing && self.time >= m.duration() {
                self.time = 0.0;
            }
            self.playing = !self.playing;
        }
    }

    /// Esc: stop playback first; returns false when there was nothing to stop.
    pub fn escape(&mut self) -> bool {
        if self.playing {
            self.playing = false;
            return true;
        }
        false
    }

    /// Add a key from the viewport camera at the playhead (to the movie's
    /// own "main" camera, made on first use).
    fn add_key(&mut self, scene: &Scene, viewport: &Viewport, events: &mut Vec<MovieEvent>) {
        let cam = viewport.camera;
        if self.movie.is_none() {
            self.file.clear();
        }
        let movie = self.movie.get_or_insert_with(|| Movie {
            title: "New movie".into(),
            source: Some("Keys from the viewer".into()),
            ..Default::default()
        });
        if movie.map.is_none() && movie.actors.is_empty() && is_map(scene) {
            if let Some((p, _)) = &self.scenes {
                movie.map = Some(p.clone());
            }
        }
        // Keys go on the camera live at the playhead when it is editable;
        // baked Matinee tracks get a separate "main" camera instead.
        let live = movie
            .live_camera(self.time)
            .map(|c| c.id.clone())
            .filter(|id| id != "matinee");
        let id = live.unwrap_or_else(|| "main".into());
        if !movie.cameras.iter().any(|c| c.id == id) {
            movie.cameras.push(CameraTrack {
                id: id.clone(),
                interp: Interp::Smooth,
                keys: Vec::new(),
            });
            movie.cuts.push(super::Cut {
                t: self.time,
                camera: id.clone(),
            });
            movie.normalize();
        }
        let eye = cam.eye();
        let f = (cam.target - eye).normalize_or(Vec3::X);
        let key = CameraKey {
            t: self.time,
            pos: eye.to_array(),
            rot: Some([f.z.asin().to_degrees(), f.y.atan2(f.x).to_degrees(), 0.0]),
            fov: Some(super::vertical_to_unreal_fov(cam.fov_y)),
            focus: Some(cam.distance),
            ..Default::default()
        };
        let track = movie
            .cameras
            .iter_mut()
            .find(|c| c.id == id)
            .expect("track");
        track.keys.retain(|k| (k.t - self.time).abs() > 1e-3);
        track.keys.push(key);
        track.keys.sort_by(|a, b| a.t.total_cmp(&b.t));
        if movie.duration.is_some_and(|d| d < self.time) {
            movie.duration = Some(self.time);
        }
        events.push(MovieEvent::Info(format!(
            "Camera key at {} ({} keys on \"{id}\")",
            fmt_time(self.time),
            track.keys.len()
        )));
    }

    fn make_preset(
        &mut self,
        template: Template,
        scene: &Scene,
        source: Option<&Path>,
        object: Option<&str>,
        events: &mut Vec<MovieEvent>,
    ) {
        let Some(path) = source else { return };
        let movie = match template {
            Template::Flythrough => {
                let Some(model) = scene.models().first() else {
                    return;
                };
                presets::flythrough(path, &model.mesh.spawns, scene.bounds(), 450.0)
            }
            Template::Orbit | Template::Dolly => {
                let Some((lo, hi)) = scene.bounds() else {
                    return;
                };
                let height = hi.z - lo.z;
                let anim = scene
                    .models()
                    .first()
                    .and_then(|m| m.mesh.skin.as_ref())
                    .and_then(|s| {
                        s.animations
                            .iter()
                            .find(|a| a.name.to_ascii_lowercase().starts_with("idle"))
                            .or(s.animations.first())
                    })
                    .map(|a| a.name.clone());
                let mut m = if template == Template::Orbit {
                    presets::orbit(
                        path,
                        object,
                        anim.as_deref(),
                        height,
                        self.preset_seconds,
                        1.0,
                    )
                } else {
                    presets::dolly(path, object, anim.as_deref(), height, self.preset_seconds)
                };
                // The viewer shows the mesh as it is (no turn, feet where
                // they are): stand the actor the same way and move the
                // cameras to match.
                let feet = Vec3::new((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, lo.z);
                m.actors[0].position = feet.to_array();
                m.actors[0].yaw = photo::MESH_FORWARD_YAW.to_degrees();
                presets::relocate(&mut m, feet, photo::MESH_FORWARD_YAW);
                m
            }
        };
        self.set_movie(movie, events, template.label(), true);
        self.playing = true;
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        scene: &Scene,
        viewport: &Viewport,
        source: Option<&Path>,
        object: Option<&str>,
    ) -> Vec<MovieEvent> {
        let mut events = Vec::new();
        if let Some(path) = self.picker.poll_slot(ui.ctx(), SAVE_AS_SLOT) {
            self.file = path.display().to_string();
            if self.pending_save {
                self.pending_save = false;
                self.save_file(&mut events);
            }
        }
        ui.heading("Movie");
        ui.label(
            RichText::new(
                "Play a map's Matinee scenes, or build your own shots, then export a video.",
            )
            .color(theme::text_dim()),
        );
        ui.add_space(6.0);

        // ── Matinee scenes of the open map ─────────────────────────────
        ui.label(RichText::new("Matinee scenes in this map").strong());
        match (&self.scenes, is_map(scene)) {
            (_, false) => {
                ui.label(
                    RichText::new(
                        "Open a UT99, UT2004, UC2 or Unreal II map to see its cutscenes.",
                    )
                    .color(theme::text_dim()),
                );
            }
            (None, true) => {
                ui.spinner();
            }
            (Some((_, list)), true) if list.is_empty() => {
                ui.label(
                    RichText::new("This map has no Matinee scenes. Try a preset below.")
                        .color(theme::text_dim()),
                );
            }
            (Some((_, list)), true) => {
                let mut play = None;
                let mut save = None;
                for (i, s) in list.iter().enumerate() {
                    let label = format!(
                        "{}  ·  {}  ·  {} actions{}",
                        s.tag.as_deref().unwrap_or(&s.name),
                        fmt_time(s.total_time()),
                        s.actions.len(),
                        if s.affects_actor {
                            "  (moves an actor)"
                        } else {
                            ""
                        }
                    );
                    let r = ui
                        .selectable_label(self.selected_scene == Some(i), label)
                        .on_hover_text(
                            "Double-click to play it in the viewport. Right-click for more.",
                        );
                    if r.double_clicked() {
                        play = Some(i);
                    } else if r.clicked() {
                        self.selected_scene = Some(i);
                    }
                    r.context_menu(|ui| {
                        if ui.button("▶ Play in the viewport").clicked() {
                            play = Some(i);
                            ui.close();
                        }
                        if ui.button("💾 Save as shot file").on_hover_text("Bake it to a .movie.json you can edit and render").clicked() {
                            save = Some(i);
                            ui.close();
                        }
                        if ui.button("📋 Copy render command").clicked() {
                            if let Some((p, _)) = &self.scenes {
                                ui.ctx().copy_text(format!(
                                    "unrealizer movie import \"{}\" --scene {} -o scene.movie.json && unrealizer movie render scene.movie.json -o scene.mp4",
                                    p.display(),
                                    s.tag.as_deref().unwrap_or(&s.name)
                                ));
                            }
                            ui.close();
                        }
                    });
                }
                if let Some(i) = play {
                    self.play_scene(i, &mut events);
                }
                if let Some(i) = save {
                    self.play_scene(i, &mut events);
                    self.playing = false;
                    self.save_or_prompt(ui.ctx(), &mut events);
                }
            }
        }
        ui.add_space(8.0);

        // ── Presets ────────────────────────────────────────────────────
        ui.label(RichText::new("Start from a preset").strong());
        let has_skin = scene
            .models()
            .first()
            .is_some_and(|m| m.mesh.kind != AssetKind::Map && !scene.models().is_empty());
        ui.horizontal_wrapped(|ui| {
            for t in Template::ALL {
                let ok = match t {
                    Template::Flythrough => is_map(scene),
                    _ => has_skin,
                };
                let r = ui
                    .add_enabled(ok, egui::Button::new(t.label()))
                    .on_hover_text(t.hint())
                    .on_disabled_hover_text(match t {
                        Template::Flythrough => "Open a map first",
                        _ => "Open a character first",
                    });
                if r.clicked() {
                    self.make_preset(t, scene, source, object, &mut events);
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("Length");
            ui.add(
                egui::DragValue::new(&mut self.preset_seconds)
                    .range(2.0..=60.0)
                    .suffix(" s")
                    .speed(0.2),
            )
            .on_hover_text("How long the orbit and dolly presets run");
        });
        ui.add_space(8.0);

        // ── Timeline ───────────────────────────────────────────────────
        ui.label(RichText::new("Timeline").strong());
        let Some(duration) = self.movie.as_ref().map(Movie::duration) else {
            ui.label(RichText::new("Nothing loaded yet. Double-click a scene, pick a preset, open a shot file, or press K to add a camera key from the current view.").color(theme::text_dim()));
            self.file_row(ui, &mut events);
            if ui
                .button("➕ Add camera key here (K)")
                .on_hover_text(
                    "Start a new movie with the viewport's current view as its first key",
                )
                .clicked()
            {
                self.add_key(scene, viewport, &mut events);
            }
            ui.add_space(8.0);
            self.cast_section(ui, scene, viewport, source, &mut events);
            return events;
        };
        if let Some(m) = &self.movie {
            ui.label(RichText::new(&m.title).color(theme::text_dim()));
        }
        ui.horizontal(|ui| {
            if ui
                .button("⏮")
                .on_hover_text("Back to the start (Home)")
                .clicked()
            {
                self.time = 0.0;
                self.seek = true;
            }
            let icon = if self.playing { "⏸" } else { "▶" };
            if ui
                .button(icon)
                .on_hover_text("Play / pause (Space)")
                .clicked()
            {
                self.toggle_play();
            }
            ui.checkbox(&mut self.looping, "Loop")
                .on_hover_text("Start again at the end");
            ui.label(format!("{} / {}", fmt_time(self.time), fmt_time(duration)));
        });
        ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(80.0);
        let r = ui
            .add(egui::Slider::new(&mut self.time, 0.0..=duration.max(0.01)).show_value(false))
            .on_hover_text("Drag to scrub through the movie");
        if r.dragged() || r.changed() {
            self.playing = false;
            self.seek = true;
        }
        ui.horizontal(|ui| {
            if ui
                .button("➕ Key (K)")
                .on_hover_text("Save the viewport's current view as a camera key at the playhead")
                .clicked()
            {
                self.add_key(scene, viewport, &mut events);
            }
            let keys = self
                .movie
                .as_ref()
                .map_or(0, |m| m.cameras.iter().map(|c| c.keys.len()).sum::<usize>());
            ui.label(RichText::new(format!("{keys} keys")).color(theme::text_dim()));
            if ui
                .button("🗑 Key here")
                .on_hover_text("Remove the camera key nearest the playhead (within 0.25 s)")
                .clicked()
            {
                if let Some(m) = &mut self.movie {
                    for c in m.cameras.iter_mut().filter(|c| c.id != "matinee") {
                        c.keys.retain(|k| (k.t - self.time).abs() > 0.25);
                    }
                }
            }
        });
        if let Some(m) = &mut self.movie {
            if m.titles.is_empty() {
                m.titles.push(Title {
                    text: String::new(),
                    ..Default::default()
                });
            }
            let title = &mut m.titles[0];
            ui.horizontal(|ui| {
                ui.label("Title");
                ui.add(
                    egui::TextEdit::singleline(&mut title.text)
                        .hint_text("text shown on screen")
                        .desired_width(f32::INFINITY),
                );
            });
            ui.horizontal(|ui| {
                ui.label("from");
                ui.add(
                    egui::DragValue::new(&mut title.start)
                        .range(0.0..=duration)
                        .suffix(" s")
                        .speed(0.05)
                        .max_decimals(2),
                );
                ui.label("to");
                ui.add(
                    egui::DragValue::new(&mut title.end)
                        .range(0.0..=duration)
                        .suffix(" s")
                        .speed(0.05)
                        .max_decimals(2),
                );
            });
        }
        ui.add_space(8.0);
        self.file_row(ui, &mut events);
        ui.add_space(8.0);
        self.cast_section(ui, scene, viewport, source, &mut events);
        ui.add_space(8.0);

        // ── Export ─────────────────────────────────────────────────────
        ui.label(RichText::new("Export video").strong());
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("movie_export")
                .selected_text(self.export.label())
                .show_ui(ui, |ui| {
                    for p in ExportPreset::ALL {
                        ui.selectable_value(&mut self.export, p, p.label());
                    }
                })
                .response
                .on_hover_text("Size, frame rate and quality of the video");
        });
        ui.horizontal(|ui| {
            self.picker.save_file_button(
                ui,
                2,
                &mut self.output,
                "Export Movie",
                &[("Video", &["mp4", "mov", "webm", "gif"])],
                "Choose where to save the video (.mp4, .mov, .webm or .gif)",
            );
            ui.add(egui::TextEdit::singleline(&mut self.output).desired_width(f32::INFINITY));
        });
        if let Some(job) = &self.job {
            let p = job.progress;
            let frac = if p.total > 0 { p.done as f32 / p.total as f32 } else { 0.0 };
            ui.add(egui::ProgressBar::new(frac).text(format!(
                "frame {}/{}  ·  about {:.0}s left",
                p.done,
                p.total,
                p.eta_s()
            )));
            if ui.button("✖ Cancel").on_hover_text("Stop; the video keeps the frames done so far").clicked() {
                job.cancel.store(true, Ordering::Relaxed);
            }
        } else if ui
            .add(egui::Button::new(RichText::new("🎬 Export video").strong()).min_size(egui::vec2(ui.available_width(), 30.0)))
            .on_hover_text("Render every frame with Photo mode quality and save the video. The viewer stays usable.")
            .clicked()
        {
            self.start_export(&mut events);
        }
        events
    }

    fn cast_section(
        &mut self,
        ui: &mut egui::Ui,
        scene: &Scene,
        viewport: &Viewport,
        source: Option<&Path>,
        events: &mut Vec<MovieEvent>,
    ) {
        let out = self.cast.ui(
            ui,
            &mut self.movie,
            self.time,
            scene,
            viewport,
            source,
            events,
        );
        if let Some(m) = out.new_movie {
            if let Some(path) = &m.map {
                let p = path
                    .with_extension("")
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned());
                if let Some(name) = p {
                    let dir = crate::prefs::user_output_dir("movies");
                    self.output = dir.join(format!("duel-{name}.mp4")).display().to_string();
                }
            }
            self.set_movie(m, events, "Duel", true);
            self.playing = true;
        }
    }

    fn file_row(&mut self, ui: &mut egui::Ui, events: &mut Vec<MovieEvent>) {
        ui.label(RichText::new("Shot file").strong());
        ui.horizontal(|ui| {
            self.picker.save_file_button(
                ui,
                1,
                &mut self.file,
                "Shot File",
                &[("Unrealizer movie", &["json"])],
                "Choose a .movie.json to open or save",
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.file)
                    .hint_text("path/to/shot.movie.json")
                    .desired_width(f32::INFINITY),
            );
        });
        let has_file = !self.file.trim().is_empty();
        ui.horizontal(|ui| {
            if ui
                .add_enabled(has_file, egui::Button::new("📂 Open"))
                .on_hover_text("Load this shot file and open its map or character")
                .clicked()
            {
                match Movie::load(Path::new(self.file.trim())) {
                    Ok(m) => {
                        if let Some(set) = m.map.clone().or_else(|| m.actors.first().map(|a| a.source.clone())) {
                            events.push(MovieEvent::Open(set));
                        }
                        self.set_movie(m, events, "Opened", false);
                    }
                    Err(e) => events.push(MovieEvent::Error(format!("{e:#}"))),
                }
            }
            if ui
                .add_enabled(self.movie.is_some(), egui::Button::new("💾 Save"))
                .on_hover_text("Save the movie as a .movie.json (render it later with `unrealizer movie render`)")
                .clicked()
            {
                self.save_or_prompt(ui.ctx(), events);
            }
        });
    }

    fn save_or_prompt(&mut self, ctx: &egui::Context, events: &mut Vec<MovieEvent>) {
        let Some(m) = &self.movie else { return };
        if self.file.trim().is_empty() {
            let dir = crate::prefs::user_output_dir("movies");
            let stem = unrealizer_core::export::gltf::sanitize_file_stem(&m.title, "shot");
            let default_name = format!("{stem}.movie.json");
            if self.picker.start_save_file(
                ctx,
                SAVE_AS_SLOT,
                "Save Shot File",
                Some(&dir),
                Some(&default_name),
                &[("Unrealizer movie", &["json"])],
            ) {
                self.pending_save = true;
            }
            return;
        }
        self.save_file(events);
    }

    fn save_file(&mut self, events: &mut Vec<MovieEvent>) {
        let Some(m) = &self.movie else { return };
        let trimmed = self.file.trim();
        if trimmed.is_empty() {
            events.push(MovieEvent::Error(
                "Choose a shot file path before saving".into(),
            ));
            return;
        }
        let path = PathBuf::from(trimmed);
        match m.save(&path) {
            Ok(()) => events.push(MovieEvent::Saved(
                crate::saved::Saved::new(format!("Saved shot file {}", path.display()), path)
                    .next(crate::saved::NEXT_MOVIE_FILE),
            )),
            Err(e) => events.push(MovieEvent::Error(format!("{e:#}"))),
        }
    }

    fn start_export(&mut self, events: &mut Vec<MovieEvent>) {
        let Some(mut movie) = self.movie.clone() else {
            events.push(MovieEvent::Error("Nothing to export yet".into()));
            return;
        };
        let (w, h, fps, ss, draft) = self.export.spec();
        movie.width = w;
        movie.height = h;
        movie.fps = fps;
        movie.supersample = ss;
        let output = PathBuf::from(self.output.trim());
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let out_bg = output.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let mut stage = MovieStage::load(&movie, &default_loader)?;
                let (device, queue) = photo::headless_device()?;
                let mut gpu = PhotoRenderer::new(&device, &queue);
                let tx_p = tx.clone();
                render_movie(
                    &movie,
                    &mut stage,
                    &mut gpu,
                    &device,
                    &queue,
                    &Output::from_path(&out_bg),
                    &RenderOptions {
                        draft,
                        ..Default::default()
                    },
                    &cancel_bg,
                    &mut |p| {
                        let _ = tx_p.send(JobMsg::Progress(p));
                    },
                )
            })();
            let _ = tx.send(JobMsg::Done(result));
        });
        events.push(MovieEvent::Info(format!(
            "Exporting {} ({}) in the background",
            output.display(),
            self.export.label()
        )));
        self.job = Some(ExportJob {
            rx,
            cancel,
            progress: Progress::default(),
            output,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_new_movie_clears_loaded_shot_file_path() {
        let mut panel = MoviePanel {
            file: "/existing/opened.movie.json".into(),
            ..Default::default()
        };
        let mut events = Vec::new();

        // Opening a shot file keeps its path.
        panel.set_movie(Movie::default(), &mut events, "Opened", false);
        assert_eq!(panel.file, "/existing/opened.movie.json");

        // Starting a new movie (preset / cutscene) clears the save path.
        panel.set_movie(Movie::default(), &mut events, "Orbit", true);
        assert!(panel.file.is_empty());

        // Calling save_file with an empty path errors instead of writing.
        events.clear();
        panel.save_file(&mut events);
        assert!(events.iter().any(|e| matches!(e, MovieEvent::Error(_))));
    }

    #[test]
    fn default_panel_and_add_key_do_not_prefill_or_reuse_shot_file_path() {
        let mut panel = MoviePanel::default();
        assert!(panel.file.is_empty());

        // Even if a path was typed before creating a movie with K, starting a
        // new movie clears it so Save asks for a fresh destination.
        panel.file = "/existing/old.movie.json".into();
        let scene = Scene::default();
        let viewport = Viewport::default();
        let mut events = Vec::new();
        panel.add_key(&scene, &viewport, &mut events);
        assert!(panel.movie.is_some());
        assert!(panel.file.is_empty());
    }
}
