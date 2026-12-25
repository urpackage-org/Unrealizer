// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The viewer's Photo Mode tab: settings on the right, a live preview over
//! the viewport (the viewport camera is the photo camera), PNG export.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};

use eframe::egui::{self, Color32, RichText};

use super::{
    cinematic, clear_backdrop, focal_to_fov, place_on_map, shot_camera, Anchor, Background,
    CameraShot, LightPreset, Look, MapBackdrop, Overlay, PhotoRenderer, PhotoSettings, PoseChoice,
    Rgb, Shot, ToneMap, STYLES,
};
use crate::anim::AnimPlayer;
use crate::camera::OrbitCamera;
use crate::scene::{Scene, ViewMesh};
use crate::theme;
use crate::viewport::Viewport;

/// Longest side of the live preview, in pixels.
const PREVIEW_MAX: f32 = 1280.0;
/// While the camera or a setting keeps changing, the preview is drawn at
/// this fraction of its size (a quarter of the pixels), so orbiting and
/// slider drags stay smooth.
const DRAFT_SCALE: f32 = 0.5;
/// How long nothing must change before the full-size preview is drawn.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(150);

pub enum PhotoEvent {
    Info(String),
    Saved(crate::saved::Saved),
    Error(String),
}

type MapLoad = (PathBuf, anyhow::Result<ViewMesh>);

/// A Render button press running on a worker thread. The panel's renderer
/// travels with it and comes back when the PNG is written.
struct ExportJob {
    rx: mpsc::Receiver<(PhotoRenderer, anyhow::Result<PathBuf>)>,
    started: std::time::Instant,
    size: [u32; 2],
}

#[derive(Clone, PartialEq)]
struct PreviewKey {
    settings: PhotoSettings,
    camera: OrbitCamera,
    scene: (u64, u64),
    size: [u32; 2],
}

pub struct PhotoPanel {
    pub settings: PhotoSettings,
    active: bool,
    /// The viewport's own lens and auto-framing, given back on exit.
    saved_view: Option<(f32, bool)>,
    /// Scene revision the photo camera was last framed for.
    framed: Option<u64>,
    renderer: Option<PhotoRenderer>,
    preview: Option<egui::TextureHandle>,
    preview_key: Option<PreviewKey>,
    preview_error: Option<String>,
    /// When the shot (camera, settings or scene) last changed.
    preview_changed_at: Option<std::time::Instant>,
    map: Option<(PathBuf, Arc<ViewMesh>)>,
    map_rx: Option<mpsc::Receiver<MapLoad>>,
    export_job: Option<ExportJob>,
    placed: Option<MapBackdrop>,
    map_starts: usize,
    pending_pose: Option<PoseChoice>,
    pending_camera: bool,
    map_edit: String,
    bg_edit: String,
    output: String,
    recipe: String,
    known_file: crate::builder::KnownFile,
    picker: crate::file_dialog::InlinePicker,
}

impl Default for PhotoPanel {
    fn default() -> Self {
        PhotoPanel {
            settings: PhotoSettings::default(),
            active: false,
            saved_view: None,
            framed: None,
            renderer: None,
            preview: None,
            preview_key: None,
            preview_error: None,
            preview_changed_at: None,
            map: None,
            map_rx: None,
            export_job: None,
            placed: None,
            map_starts: 0,
            pending_pose: None,
            pending_camera: false,
            map_edit: String::new(),
            bg_edit: String::new(),
            output: crate::prefs::user_output_dir("renders")
                .join("showcase.png")
                .display()
                .to_string(),
            recipe: crate::prefs::user_output_dir("renders")
                .join("showcase.json")
                .display()
                .to_string(),
            known_file: Default::default(),
            picker: crate::file_dialog::InlinePicker::default(),
        }
    }
}

/// The player's current frame as a recipe pose.
pub fn current_pose(scene: &Scene, player: &AnimPlayer) -> PoseChoice {
    let name = scene
        .models()
        .first()
        .and_then(|m| m.mesh.skin.clone())
        .and_then(|skin| {
            player
                .current
                .and_then(|i| skin.animations.get(i).map(|a| a.name.clone()))
        });
    PoseChoice {
        animation: name,
        time: player.time,
        frame: None,
    }
}

/// `path`, or `name-2`, `name-3`, ... when something is already there.
pub(crate) fn unique_path(path: &Path) -> PathBuf {
    free_path(path, false)
}

fn free_path(path: &Path, with_recipe: bool) -> PathBuf {
    let free = |p: &Path| !p.exists() && (!with_recipe || !p.with_extension("json").exists());
    if free(path) {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "render".into());
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "png".into());
    (2..)
        .map(|n| path.with_file_name(format!("{stem}-{n}.{ext}")))
        .find(|p| free(p))
        .expect("some free name")
}

impl PhotoPanel {
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Enter or leave photo mode. The viewport takes the photo lens while
    /// active and gets its own back afterwards.
    pub fn set_active(&mut self, active: bool, viewport: &mut Viewport) {
        if active == self.active {
            return;
        }
        self.active = active;
        if active {
            self.saved_view = Some((viewport.camera.fov_y, viewport.keep_camera));
            // Photo mode frames shots itself (see `sync`).
            viewport.keep_camera = true;
            self.framed = None;
            set_fov(
                &mut viewport.camera,
                focal_to_fov(self.settings.camera.focal_mm),
            );
        } else if let Some((fov, keep)) = self.saved_view.take() {
            set_fov(&mut viewport.camera, fov);
            viewport.keep_camera = keep;
        }
    }

    fn frame_shot(&self, scene: &Scene, viewport: &mut Viewport) {
        let aspect = self.settings.width as f32 / self.settings.height.max(1) as f32;
        let shot = CameraShot {
            exact: None,
            ..self.settings.camera.clone()
        };
        viewport.camera = shot_camera(scene, &shot, aspect);
    }

    /// A dropped picture becomes the background (.hdr/.exr as an HDRI).
    pub fn set_background_file(&mut self, path: &Path) {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        self.bg_edit = path.display().to_string();
        self.settings.background = if matches!(ext.as_str(), "hdr" | "exr") {
            Background::Hdri {
                path: path.to_path_buf(),
                rotation: 0.0,
                exposure: 0.0,
                light_from_hdri: true,
            }
        } else {
            Background::Image {
                path: path.to_path_buf(),
                blur: 0.0,
            }
        };
    }

    /// Save, but ask once before replacing a file not seen here.
    fn save_recipe(&mut self, settings: &PhotoSettings) -> anyhow::Result<()> {
        let path = Path::new(self.recipe.trim());
        self.known_file
            .check(path, &serde_json::to_vec_pretty(settings)?)?;
        settings.save(path)?;
        self.known_file.note(path);
        Ok(())
    }

    fn load_recipe(
        &mut self,
        ctx: &egui::Context,
        loaded: PhotoSettings,
        scene: &Scene,
        viewport: &mut Viewport,
    ) {
        self.bg_edit = match &loaded.background {
            Background::Image { path, .. } | Background::Hdri { path, .. } => {
                path.display().to_string()
            }
            _ => String::new(),
        };
        self.map_rx = None;
        if let Some(m) = &loaded.map {
            self.map_edit = m.path.display().to_string();
            self.load_map(ctx, m.path.clone());
            self.placed = None;
        }
        self.pending_pose = Some(loaded.pose.clone());
        self.pending_camera = true;
        self.settings = loaded;
        self.apply_recipe_camera(scene, viewport);
    }

    fn apply_recipe_camera(&self, scene: &Scene, viewport: &mut Viewport) {
        let aspect = self.settings.width as f32 / self.settings.height.max(1) as f32;
        viewport.camera = shot_camera(scene, &self.settings.camera, aspect);
    }

    /// Per frame, after animation ticks: finish map loads, keep the map
    /// backdrop in the scene while photo mode is on, and frame the shot when
    /// the subject changes.
    pub fn sync(
        &mut self,
        scene: &mut Scene,
        player: &mut AnimPlayer,
        viewport: &mut Viewport,
    ) -> Vec<PhotoEvent> {
        let mut events = Vec::new();
        self.poll_export(&mut events);
        if let Some(pose) = self.pending_pose.take() {
            player.stop();
            match super::resolve_pose(scene, &pose) {
                Ok(Some((i, time))) => {
                    player.current = Some(i);
                    player.time = time;
                }
                Ok(None) => {}
                Err(e) => events.push(PhotoEvent::Error(format!("Photo pose: {e:#}"))),
            }
            player.adopt_scene(scene);
            player.tick(0.0, scene);
        }
        if let Some(rx) = &self.map_rx {
            if let Ok((path, result)) = rx.try_recv() {
                self.map_rx = None;
                match result {
                    Ok(mesh) => {
                        events.push(PhotoEvent::Info(format!(
                            "Photo backdrop {}: {} triangles, {} player starts",
                            mesh.name,
                            mesh.triangle_count(),
                            mesh.spawns.len()
                        )));
                        self.map = Some((path, Arc::new(mesh)));
                        self.placed = None;
                    }
                    Err(e) => {
                        events.push(PhotoEvent::Error(format!("Photo backdrop: {e:#}")));
                        self.settings.map = None;
                    }
                }
            }
        }
        let want = self
            .settings
            .map
            .clone()
            .filter(|_| self.active)
            .and_then(|m| {
                let (path, mesh) = self.map.as_ref()?;
                (*path == m.path).then(|| (m, mesh.clone()))
            });
        let has_backdrop = scene.models().iter().any(|m| m.backdrop);
        match want {
            Some((m, mesh))
                if !scene.models().is_empty()
                    && (!has_backdrop || self.placed.as_ref() != Some(&m)) =>
            {
                self.map_starts = place_on_map(scene, mesh, &m);
                player.adopt_scene(scene);
                self.placed = Some(m);
            }
            None => {
                if has_backdrop {
                    clear_backdrop(scene);
                    player.adopt_scene(scene);
                }
                self.placed = None;
            }
            _ => {}
        }
        if self.active && !scene.models().is_empty() {
            match self.framed {
                _ if self.pending_camera && self.map_rx.is_none() => {
                    self.apply_recipe_camera(scene, viewport);
                    self.pending_camera = false;
                    self.framed = Some(scene.revision());
                }
                // Entering photo mode keeps the user's framing.
                None => self.framed = Some(scene.revision()),
                Some(r) if r != scene.revision() => {
                    self.frame_shot(scene, viewport);
                    self.framed = Some(scene.revision());
                }
                _ => {}
            }
        }
        events
    }

    fn load_map(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.settings.map = Some(MapBackdrop {
            path: path.clone(),
            ..Default::default()
        });
        if self.map.as_ref().is_some_and(|(p, _)| *p == path) {
            self.map_rx = None;
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.map_rx = Some(rx);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = crate::loaders::load(&path, None);
            if let Ok(mesh) = &result {
                crate::render::prepare_textures(mesh);
            }
            let _ = tx.send((path, result));
            ctx.request_repaint();
        });
    }

    /// Collect a finished Render button job.
    fn poll_export(&mut self, events: &mut Vec<PhotoEvent>) {
        let Some(job) = &self.export_job else {
            return;
        };
        let (renderer, result) = match job.rx.try_recv() {
            Ok(done) => done,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                // The worker panicked; its renderer is gone, a new one is
                // made on the next use.
                self.export_job = None;
                events.push(PhotoEvent::Error(
                    "Render failed: the render thread stopped".into(),
                ));
                return;
            }
        };
        let took = job.started.elapsed();
        self.export_job = None;
        self.renderer = Some(renderer);
        match result {
            Ok(path) => events.push(PhotoEvent::Saved(
                crate::saved::Saved::new(
                    format!(
                        "Rendered {} in {:.1} s (recipe beside it: {})",
                        path.display(),
                        took.as_secs_f32(),
                        path.with_extension("json").display()
                    ),
                    path.clone(),
                )
                .next(crate::saved::NEXT_RENDER),
            )),
            Err(e) => events.push(PhotoEvent::Error(format!("Render failed: {e:#}"))),
        }
    }

    /// True while a Render button job runs.
    pub fn rendering(&self) -> bool {
        self.export_job.is_some()
    }

    fn renderer(&mut self, state: &eframe::egui_wgpu::RenderState) -> &mut PhotoRenderer {
        self.renderer
            .get_or_insert_with(|| PhotoRenderer::new(&state.device, &state.queue))
    }

    /// Paint the live preview over the viewport rect.
    pub fn preview_ui(
        &mut self,
        ui: &egui::Ui,
        frame: &eframe::Frame,
        rect: egui::Rect,
        scene: &Scene,
        camera: &OrbitCamera,
    ) {
        let Some(state) = frame.wgpu_render_state() else {
            return;
        };
        if scene.models().is_empty() {
            return;
        }
        let aspect = self.settings.width as f32 / self.settings.height.max(1) as f32;
        let room = rect.shrink(16.0);
        let fit = if room.width() / room.height() > aspect {
            egui::vec2(room.height() * aspect, room.height())
        } else {
            egui::vec2(room.width(), room.width() / aspect)
        };
        let shown = egui::Rect::from_center_size(room.center(), fit);
        let ppp = ui.ctx().pixels_per_point();
        let scale = (PREVIEW_MAX / (fit.x.max(fit.y) * ppp)).min(1.0) * ppp;
        let full = [fit.x * scale, fit.y * scale];
        let mut key = PreviewKey {
            settings: self.settings.clone(),
            camera: *camera,
            scene: (scene.revision(), scene.pose_revision()),
            size: full.map(|v| v.round().max(16.0) as u32),
        };
        // A new shot soon after the last one means the user is dragging (the
        // camera or a slider): draw a smaller draft, then the full size once
        // nothing has changed for SETTLE.
        let now = std::time::Instant::now();
        let last = self.preview_key.as_ref();
        let shot_changed = last.is_none_or(|k| {
            k.settings != key.settings || k.camera != key.camera || k.scene != key.scene
        });
        let since_change = self.preview_changed_at.map(|t| now.duration_since(t));
        let moving = since_change.is_some_and(|d| d < SETTLE);
        if shot_changed {
            if moving {
                key.size = full.map(|v| (v * DRAFT_SCALE).round().max(16.0) as u32);
                ui.ctx().request_repaint_after(SETTLE);
            }
        } else if let (true, Some(k), Some(d)) = (moving, last, since_change) {
            // Keep the draft on screen until the shot settles.
            key.size = k.size;
            ui.ctx().request_repaint_after(SETTLE - d);
        }
        // The renderer is busy with a Render button job: keep the last
        // preview on screen until it comes back.
        let busy = self.export_job.is_some();
        if !busy && self.preview_key.as_ref() != Some(&key) {
            let settings = self.settings.clone();
            let started = std::time::Instant::now();
            let result = self.renderer(state).render(
                &state.device,
                &state.queue,
                scene,
                &settings,
                camera,
                key.size,
                1,
            );
            tracing::debug!(
                "photo preview {}x{} in {:?}",
                key.size[0],
                key.size[1],
                started.elapsed()
            );
            if shot_changed {
                // Timed from the end of the render, so a machine slower than
                // SETTLE per frame still gets drafts while dragging.
                self.preview_changed_at = Some(std::time::Instant::now());
            }
            match result {
                Ok(img) => {
                    let color = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width() as usize, img.height() as usize],
                        img.as_raw(),
                    );
                    match &mut self.preview {
                        Some(tex) => tex.set(color, egui::TextureOptions::LINEAR),
                        None => {
                            self.preview = Some(ui.ctx().load_texture(
                                "photo-preview",
                                color,
                                egui::TextureOptions::LINEAR,
                            ))
                        }
                    }
                    self.preview_error = None;
                }
                Err(e) => self.preview_error = Some(format!("{e:#}")),
            }
            self.preview_key = Some(key);
        }

        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_black_alpha(200));
        if matches!(self.settings.background, Background::Transparent) {
            checkerboard(&painter, shown);
        }
        if let Some(tex) = &self.preview {
            painter.image(
                tex.id(),
                shown,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        painter.rect_stroke(
            shown,
            0.0,
            egui::Stroke::new(1.0, theme::bg_hover()),
            egui::StrokeKind::Outside,
        );
        let label = match &self.preview_error {
            Some(e) => RichText::new(format!("⚠ {e}")).color(theme::error()),
            None => RichText::new(format!(
                "📷 Photo preview · {}×{} · drag to orbit, wheel to zoom",
                self.settings.width, self.settings.height
            ))
            .color(theme::text_dim()),
        };
        painter.text(
            rect.left_top() + egui::vec2(10.0, 8.0),
            egui::Align2::LEFT_TOP,
            label.text(),
            egui::FontId::proportional(11.5),
            if self.preview_error.is_some() {
                theme::error()
            } else {
                theme::text_dim()
            },
        );
    }

    fn can_export(&self, scene: &Scene) -> bool {
        !scene.models().is_empty() && self.map_rx.is_none() && self.settings.map == self.placed
    }

    /// Render at full size and write the image plus its recipe on a worker
    /// thread, so the window stays responsive; [`Self::sync`] collects it.
    fn start_export(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        scene: &Scene,
        camera: &OrbitCamera,
        pose: PoseChoice,
    ) -> anyhow::Result<()> {
        let output = PathBuf::from(self.output.trim());
        super::picture_format(&output)?;
        let state = frame
            .wgpu_render_state()
            .ok_or_else(|| anyhow::anyhow!("no GPU renderer"))?;
        let mut settings = self.settings.clone();
        settings.camera.exact = Some(camera.into());
        settings.pose = pose;
        self.renderer(state);
        let mut renderer = self.renderer.take().expect("renderer just made");
        let (device, queue) = (state.device.clone(), state.queue.clone());
        // Scene models share their meshes and textures, so this copy is cheap.
        let (scene, camera) = (scene.clone(), *camera);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("photo-render".into())
            .spawn(move || {
                let result = (|| {
                    let image = renderer.render(
                        &device,
                        &queue,
                        &scene,
                        &settings,
                        &camera,
                        [settings.width, settings.height],
                        settings.supersample,
                    )?;
                    let path = free_path(&output, true);
                    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                        std::fs::create_dir_all(dir)?;
                    }
                    super::save_picture(&image, &path)?;
                    settings.save(&path.with_extension("json"))?;
                    Ok(path)
                })();
                let _ = tx.send((renderer, result));
                ctx.request_repaint();
            })?;
        self.export_job = Some(ExportJob {
            rx,
            started: std::time::Instant::now(),
            size: [self.settings.width, self.settings.height],
        });
        Ok(())
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        scene: &mut Scene,
        viewport: &mut Viewport,
        player: &AnimPlayer,
    ) -> Vec<PhotoEvent> {
        self.settings_ui(ui, scene, viewport, player);
        ui.add_space(6.0);
        ui.separator();
        self.actions_ui(ui, frame, scene, viewport, player)
    }

    /// The look, output, camera, pose, background, lighting and effects
    /// controls: everything but the buttons that act on them.
    pub fn settings_ui(
        &mut self,
        ui: &mut egui::Ui,
        scene: &Scene,
        viewport: &mut Viewport,
        player: &AnimPlayer,
    ) {
        let ctx = ui.ctx().clone();
        ui.label(
            RichText::new(
                "Frame your shot in the viewport, pick a look, then render. \
                 Pause the animation bar on the pose you want.",
            )
            .size(11.0)
            .color(theme::text_dim()),
        );
        ui.add_space(4.0);

        // Quick looks.
        ui.horizontal_wrapped(|ui| {
            for style in STYLES {
                let label = format!("{}{}", style[..1].to_uppercase(), &style[1..]);
                if ui.button(label).clicked() {
                    let _ = self.settings.apply_style(style);
                    set_fov(
                        &mut viewport.camera,
                        focal_to_fov(self.settings.camera.focal_mm),
                    );
                }
            }
        });
        ui.add_space(4.0);

        let s = &mut self.settings;
        egui::CollapsingHeader::new("📐 Output")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (label, w, h) in [
                        ("1080p", 1920, 1080),
                        ("1440p", 2560, 1440),
                        ("4K", 3840, 2160),
                        ("Square", 2048, 2048),
                        ("4:5", 1080, 1350),
                        ("Story", 1080, 1920),
                        ("Banner", 3000, 1000),
                    ] {
                        if ui
                            .selectable_label(s.width == w && s.height == h, label)
                            .clicked()
                        {
                            s.width = w;
                            s.height = h;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::DragValue::new(&mut s.width)
                            .range(16..=16384)
                            .suffix(" px"),
                    );
                    crate::viewport::name_widget(&r, egui::Role::SpinButton, "Width");
                    ui.label("×");
                    let r = ui.add(
                        egui::DragValue::new(&mut s.height)
                            .range(16..=16384)
                            .suffix(" px"),
                    );
                    crate::viewport::name_widget(&r, egui::Role::SpinButton, "Height");
                    let combo = egui::ComboBox::from_id_salt("photo_ss")
                        .selected_text(format!("{}× AA", s.supersample))
                        .width(64.0)
                        .show_ui(ui, |ui| {
                            for n in 1..=4 {
                                ui.selectable_value(&mut s.supersample, n, format!("{n}×"));
                            }
                        });
                    crate::viewport::name_combo(&combo.response, "Supersampling");
                });
            });

        let mut shot_clicked = false;
        egui::CollapsingHeader::new("🎥 Camera")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for shot in Shot::ALL {
                        if ui.button(shot.label()).clicked() {
                            s.camera.shot = shot;
                            shot_clicked = true;
                        }
                    }
                });
                let before = s.camera.focal_mm;
                ui.add(
                    egui::Slider::new(&mut s.camera.focal_mm, 14.0..=200.0)
                        .logarithmic(true)
                        .suffix(" mm")
                        .text("Lens"),
                );
                if s.camera.focal_mm != before {
                    set_fov(&mut viewport.camera, focal_to_fov(s.camera.focal_mm));
                }
                ui.checkbox(&mut s.camera.dof.enabled, "Depth of field (bokeh)");
                if s.camera.dof.enabled {
                    ui.add(
                        egui::Slider::new(&mut s.camera.dof.fstop, 1.4..=16.0)
                            .logarithmic(true)
                            .custom_formatter(|v, _| format!("f/{v:.1}"))
                            .text("Aperture"),
                    );
                    ui.add(
                        egui::Slider::new(&mut s.camera.dof.focus_offset, -50.0..=50.0)
                            .suffix(" u")
                            .text("Focus shift"),
                    );
                    let (_, label) =
                        cinematic::auto_focus_distance(scene, &viewport.camera, s.camera.shot);
                    ui.label(
                        RichText::new(format!("Auto focus: {label}"))
                            .size(10.5)
                            .color(theme::text_dim()),
                    );
                }
            });

        if shot_clicked {
            self.frame_shot(scene, viewport);
        }
        let s = &mut self.settings;
        egui::CollapsingHeader::new("🏃 Pose")
            .default_open(false)
            .show(ui, |ui| {
                let pose = current_pose(scene, player);
                let text = match &pose.animation {
                    Some(a) => format!("{a} at {:.2}s", pose.time),
                    None => "Bind pose".into(),
                };
                ui.label(RichText::new(text).color(theme::text_bright()));
                ui.label(
                    RichText::new("Use the animation bar under the viewport: pick, pause, scrub.")
                        .size(10.5)
                        .color(theme::text_dim()),
                );
            });

        egui::CollapsingHeader::new("🖼 Background")
            .default_open(true)
            .show(ui, |ui| {
                let current = s.background.kind_label();
                let combo = egui::ComboBox::from_id_salt("photo_bg")
                    .selected_text(current)
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        let path = PathBuf::from(self.bg_edit.trim());
                        let options = [
                            Background::Radial {
                                center: Rgb::hex(0x3a4a60),
                                edge: Rgb::hex(0x0b0d12),
                            },
                            Background::Gradient {
                                top: Rgb::hex(0x2b1d4a),
                                bottom: Rgb::hex(0xf08a4b),
                            },
                            Background::Solid {
                                color: Rgb::hex(0x202428),
                            },
                            Background::Image {
                                path: path.clone(),
                                blur: 0.0,
                            },
                            Background::Hdri {
                                path,
                                rotation: 0.0,
                                exposure: 0.0,
                                light_from_hdri: true,
                            },
                            Background::Transparent,
                        ];
                        for option in options {
                            let label = option.kind_label();
                            if ui.selectable_label(current == label, label).clicked()
                                && current != label
                            {
                                s.background = option;
                            }
                        }
                    });
                crate::viewport::name_combo(&combo.response, "Background");
                match &mut s.background {
                    Background::Solid { color } => color_row(ui, "Colour", color),
                    Background::Gradient { top, bottom } => {
                        color_row(ui, "Top", top);
                        color_row(ui, "Bottom", bottom);
                    }
                    Background::Radial { center, edge } => {
                        color_row(ui, "Centre", center);
                        color_row(ui, "Edge", edge);
                    }
                    Background::Image { path, blur } => {
                        path_row(
                            ui,
                            &mut self.bg_edit,
                            path,
                            "Picture file (or drop one here)",
                        );
                        ui.add(egui::Slider::new(blur, 0.0..=40.0).text("Blur"));
                    }
                    Background::Hdri {
                        path,
                        rotation,
                        exposure,
                        light_from_hdri,
                    } => {
                        path_row(ui, &mut self.bg_edit, path, "Panorama .hdr / .exr / .jpg");
                        ui.add(
                            egui::Slider::new(rotation, -180.0..=180.0)
                                .suffix("°")
                                .text("Turn"),
                        );
                        ui.add(egui::Slider::new(exposure, -4.0..=4.0).text("Exposure"));
                        ui.checkbox(light_from_hdri, "Light the subject from it");
                    }
                    Background::Transparent => {
                        ui.label(
                            RichText::new("PNG keeps an alpha channel")
                                .size(10.5)
                                .color(theme::text_dim()),
                        );
                    }
                }
            });

        egui::CollapsingHeader::new("🗺 Map backdrop")
            .default_open(false)
            .show(ui, |ui| {
                ui.label(
                    RichText::new("Stand your character in a level (UT99 .unr) at a player start.")
                        .size(10.5)
                        .color(theme::text_dim()),
                );
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.map_edit)
                            .hint_text("Map file")
                            .desired_width(ui.available_width() - 70.0),
                    );
                    crate::viewport::name_widget(&r, egui::Role::TextInput, "Map backdrop file");
                    if ui.button("Load").clicked() && !self.map_edit.trim().is_empty() {
                        let path = PathBuf::from(self.map_edit.trim());
                        self.load_map(&ctx, path);
                    }
                });
                if self.map_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading map…");
                    });
                }
                if let Some(m) = self.settings.map.as_mut() {
                    // The count is only this map's once it is placed; a range
                    // from an unknown count would overwrite a recipe's spawn.
                    let starts = self.map_starts;
                    let known = starts > 0
                        && self.map_rx.is_none()
                        && self.placed.as_ref().is_some_and(|p| p.path == m.path);
                    ui.horizontal(|ui| {
                        let l = ui.label(format!("Player start ({starts} found)"));
                        let mut drag = egui::DragValue::new(&mut m.spawn);
                        if known {
                            drag = drag.range(0..=starts - 1);
                        }
                        ui.add_enabled(known, drag).labelled_by(l.id);
                        if ui
                            .add_enabled(known, egui::Button::new("Next").small())
                            .clicked()
                        {
                            m.spawn = (m.spawn + 1) % starts;
                        }
                    });
                    ui.add(
                        egui::Slider::new(&mut m.turn, -180.0..=180.0)
                            .suffix("°")
                            .text("Turn"),
                    );
                    ui.horizontal(|ui| {
                        ui.label("Nudge");
                        for (axis, v) in ["X", "Y", "Z"].iter().zip(m.offset.iter_mut()) {
                            let r = ui.add(egui::DragValue::new(v).speed(1.0));
                            crate::viewport::name_widget(
                                &r,
                                egui::Role::SpinButton,
                                &format!("Map nudge {axis}"),
                            );
                        }
                    });
                    if ui.button("✖ Remove map").clicked() {
                        self.map_rx = None;
                        self.settings.map = None;
                    }
                }
            });

        let s = &mut self.settings;
        egui::CollapsingHeader::new("💡 Lighting")
            .default_open(true)
            .show(ui, |ui| {
                let combo = egui::ComboBox::from_id_salt("photo_light")
                    .selected_text(s.light.label())
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        for p in LightPreset::ALL {
                            ui.selectable_value(&mut s.light, p, p.label());
                        }
                    });
                crate::viewport::name_combo(&combo.response, "Lighting preset");
                ui.add(
                    egui::Slider::new(&mut s.light_angle, -180.0..=180.0)
                        .suffix("°")
                        .text("Key angle"),
                );
            });

        egui::CollapsingHeader::new("✨ Effects")
            .default_open(true)
            .show(ui, |ui| {
                let fx = &mut s.post;
                let combo = egui::ComboBox::from_id_salt("photo_look")
                    .selected_text(fx.look.label())
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        for l in Look::ALL {
                            ui.selectable_value(&mut fx.look, l, l.label());
                        }
                    });
                crate::viewport::name_combo(&combo.response, "Look");
                let combo = egui::ComboBox::from_id_salt("photo_tonemap")
                    .selected_text(fx.tonemap.label())
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        for tm in ToneMap::ALL {
                            ui.selectable_value(&mut fx.tonemap, tm, tm.label());
                        }
                    });
                crate::viewport::name_combo(&combo.response, "Tone map");
                ui.checkbox(
                    &mut fx.cinematic_materials,
                    "Character shaders (SSS / Coat / Eyes)",
                );
                let prof = super::cinematic::game_profile(scene);
                ui.small(format!(
                    "Game profile: {} ({:.5} m/UU)",
                    prof.label, prof.meters_per_unit
                ));
                ui.add(egui::Slider::new(&mut fx.bloom, 0.0..=1.5).text("Bloom"));
                ui.add(
                    egui::Slider::new(&mut fx.bloom_threshold, 0.4..=2.5).text("Bloom threshold"),
                );
                ui.add(egui::Slider::new(&mut fx.outline, 0.0..=16.0).text("Outline"));
                if fx.outline > 0.0 {
                    color_row(ui, "Outline colour", &mut fx.outline_color);
                }
                ui.add(egui::Slider::new(&mut fx.vignette, 0.0..=1.0).text("Vignette"));
                ui.checkbox(&mut fx.shadows, "Shadows and ambient occlusion");
                ui.add(egui::Slider::new(&mut fx.ground_shadow, 0.0..=1.0).text("Floor shadow"));
                ui.add(egui::Slider::new(&mut fx.exposure, -2.0..=2.0).text("Exposure"));
                ui.add(egui::Slider::new(&mut fx.contrast, 0.5..=1.8).text("Contrast"));
                ui.add(egui::Slider::new(&mut fx.saturation, 0.0..=2.0).text("Saturation"));
                ui.add(egui::Slider::new(&mut fx.grain, 0.0..=1.0).text("Grain"));
            });

        egui::CollapsingHeader::new(format!("🔤 Text & logos ({})", s.overlays.len()))
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button("➕ Title").clicked() {
                        let name = scene
                            .models()
                            .first()
                            .map(|m| m.mesh.name.clone())
                            .unwrap_or_else(|| "Title".into());
                        s.overlays.push(Overlay::Text {
                            text: name,
                            anchor: Anchor::BottomLeft,
                            size: 0.07,
                            color: Rgb::hex(0xffffff),
                            shadow: true,
                            font: None,
                        });
                    }
                    if ui.button("➕ Logo").clicked() {
                        s.overlays.push(Overlay::Logo {
                            path: PathBuf::new(),
                            anchor: Anchor::TopRight,
                            size: 0.12,
                            opacity: 1.0,
                        });
                    }
                });
                let mut remove = None;
                for (i, overlay) in s.overlays.iter_mut().enumerate() {
                    ui.push_id(i, |ui| {
                        ui.separator();
                        match overlay {
                            Overlay::Text {
                                text,
                                anchor,
                                size,
                                color,
                                shadow,
                                ..
                            } => {
                                let r = ui.add(
                                    egui::TextEdit::multiline(text)
                                        .desired_rows(1)
                                        .desired_width(f32::INFINITY),
                                );
                                crate::viewport::name_widget(
                                    &r,
                                    egui::Role::TextInput,
                                    "Overlay title text",
                                );
                                ui.horizontal(|ui| {
                                    anchor_combo(ui, anchor);
                                    let r = edit_color(ui, color);
                                    crate::viewport::name_widget(
                                        &r,
                                        egui::Role::Button,
                                        "Overlay text colour",
                                    );
                                    ui.checkbox(shadow, "Shadow");
                                });
                                ui.add(egui::Slider::new(size, 0.01..=0.3).text("Size"));
                            }
                            Overlay::Logo {
                                path,
                                anchor,
                                size,
                                opacity,
                            } => {
                                let mut edit = path.display().to_string();
                                let r = ui.add(
                                    egui::TextEdit::singleline(&mut edit)
                                        .hint_text("Logo image (.png)")
                                        .desired_width(f32::INFINITY),
                                );
                                crate::viewport::name_widget(
                                    &r,
                                    egui::Role::TextInput,
                                    "Logo image",
                                );
                                if r.changed() {
                                    *path = PathBuf::from(edit.trim());
                                }
                                ui.horizontal(|ui| anchor_combo(ui, anchor));
                                ui.add(egui::Slider::new(size, 0.02..=0.5).text("Size"));
                                ui.add(egui::Slider::new(opacity, 0.0..=1.0).text("Opacity"));
                            }
                        }
                        if ui.small_button("✖ Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    s.overlays.remove(i);
                }
            });
    }

    /// Where to save, the Render button and the recipe row. Apart from
    /// [`Self::settings_ui`] so a host can keep them on screen while the
    /// settings scroll.
    pub fn actions_ui(
        &mut self,
        ui: &mut egui::Ui,
        frame: &eframe::Frame,
        scene: &Scene,
        viewport: &mut Viewport,
        player: &AnimPlayer,
    ) -> Vec<PhotoEvent> {
        let mut events = Vec::new();
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            let l = ui.label("Save to");
            self.picker.save_file_button(
                ui,
                1,
                &mut self.output,
                "Save Showcase Render",
                &[("Images", &["png", "tga", "jpg", "jpeg"])],
                "Choose where to save the rendered picture",
            );
            ui.add(egui::TextEdit::singleline(&mut self.output).desired_width(f32::INFINITY))
                .labelled_by(l.id);
        });
        let can = self.can_export(scene);
        let extension = Path::new(self.output.trim())
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_uppercase();
        if let Some(job) = &self.export_job {
            // Same size as the Render button, so the panel does not jump.
            let [w, h] = job.size;
            let secs = job.started.elapsed().as_secs_f32();
            ui.add_enabled(
                false,
                egui::Button::new(
                    RichText::new(format!("⏳ Rendering {w}×{h}… {secs:.0} s")).strong(),
                )
                .min_size(egui::vec2(ui.available_width(), 30.0)),
            )
            .on_disabled_hover_text("You can keep working; the picture saves when done.");
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        } else if ui
            .add_enabled(
                can,
                egui::Button::new(
                    RichText::new(format!(
                        "📸 Render {}×{} {extension}",
                        self.settings.width, self.settings.height
                    ))
                    .strong(),
                )
                .min_size(egui::vec2(ui.available_width(), 30.0)),
            )
            .clicked()
        {
            let pose = current_pose(scene, player);
            if let Err(e) = self.start_export(&ctx, frame, scene, &viewport.camera, pose) {
                events.push(PhotoEvent::Error(format!("Render failed: {e:#}")));
            }
        }
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.recipe)
                    .desired_width(ui.available_width() - 120.0)
                    .hint_text("recipe.json"),
            );
            crate::viewport::name_widget(&r, egui::Role::TextInput, "Render recipe file");
            if ui
                .button("Save")
                .on_hover_text("Save these settings")
                .clicked()
            {
                let mut settings = self.settings.clone();
                settings.camera.exact = Some((&viewport.camera).into());
                settings.pose = current_pose(scene, player);
                match self.save_recipe(&settings) {
                    Ok(()) => events.push(PhotoEvent::Info(format!(
                        "Saved render recipe {} (use with: unrealizer render <asset> --recipe …)",
                        self.recipe.trim()
                    ))),
                    Err(e) => events.push(PhotoEvent::Error(format!("{e:#}"))),
                }
            }
            if ui.button("Load").clicked() {
                match PhotoSettings::load(Path::new(self.recipe.trim())) {
                    Ok(loaded) => {
                        self.known_file.note(Path::new(self.recipe.trim()));
                        self.load_recipe(&ctx, loaded, scene, viewport);
                        events.push(PhotoEvent::Info(format!("Loaded {}", self.recipe.trim())));
                    }
                    Err(e) => events.push(PhotoEvent::Error(format!("{e:#}"))),
                }
            }
        });
        events
    }
}

/// Change the lens but keep the subject the same size on screen.
fn set_fov(cam: &mut OrbitCamera, fov: f32) {
    let ratio = (cam.fov_y * 0.5).tan() / (fov * 0.5).tan();
    cam.distance = (cam.distance * ratio).max(1.0);
    cam.fov_y = fov;
}

fn edit_color(ui: &mut egui::Ui, color: &mut Rgb) -> egui::Response {
    let mut bytes = color.srgb_bytes();
    let response = ui.color_edit_button_srgb(&mut bytes);
    if response.changed() {
        color.0 = bytes.map(|c| c as f32 / 255.0);
    }
    response
}

fn color_row(ui: &mut egui::Ui, label: &str, color: &mut Rgb) {
    ui.horizontal(|ui| {
        let r = edit_color(ui, color);
        let l = ui.label(label);
        r.labelled_by(l.id);
    });
}

fn path_row(ui: &mut egui::Ui, edit: &mut String, path: &mut PathBuf, hint: &str) {
    if edit.is_empty() && !path.as_os_str().is_empty() {
        *edit = path.display().to_string();
    }
    let r = ui.add(
        egui::TextEdit::singleline(edit)
            .hint_text(hint)
            .desired_width(f32::INFINITY),
    );
    crate::viewport::name_widget(&r, egui::Role::TextInput, hint);
    if r.changed() {
        *path = PathBuf::from(edit.trim());
    }
}

fn anchor_combo(ui: &mut egui::Ui, anchor: &mut Anchor) {
    let combo = egui::ComboBox::from_id_salt("anchor")
        .selected_text(anchor.label())
        .width(110.0)
        .show_ui(ui, |ui| {
            for a in Anchor::ALL {
                ui.selectable_value(anchor, a, a.label());
            }
        });
    crate::viewport::name_combo(&combo.response, "Overlay anchor");
}

fn checkerboard(painter: &egui::Painter, rect: egui::Rect) {
    let cell = 12.0;
    painter.rect_filled(rect, 0.0, Color32::from_gray(90));
    let (cols, rows) = (
        (rect.width() / cell).ceil() as i32,
        (rect.height() / cell).ceil() as i32,
    );
    for y in 0..rows {
        for x in (y % 2..cols).step_by(2) {
            let min = rect.min + egui::vec2(x as f32 * cell, y as f32 * cell);
            let r = egui::Rect::from_min_size(min, egui::vec2(cell, cell)).intersect(rect);
            painter.rect_filled(r, 0.0, Color32::from_gray(120));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{animated_scene, with_dir};
    use super::*;

    #[test]
    fn export_reserves_both_names() {
        with_dir(|dir| {
            let path = dir.join("shot.png");
            std::fs::write(dir.join("shot.json"), "keep").unwrap();
            std::fs::write(dir.join("shot-2.png"), "keep").unwrap();
            std::fs::write(dir.join("shot-3.json"), "keep").unwrap();
            assert_eq!(unique_path(&path), path);
            assert_eq!(free_path(&path, true), dir.join("shot-4.png"));
        });
    }

    #[test]
    fn export_encodes_jpeg_and_rejects_hdr() {
        use super::super::{picture_format, save_picture};
        with_dir(|dir| {
            for ext in ["jpg", "JPEG", "png", "tga"] {
                let path = dir.join(format!("shot.{ext}"));
                save_picture(&image::RgbaImage::new(2, 1), &path).unwrap();
                assert_eq!(image::open(path).unwrap().width(), 2);
            }
            let path = dir.join("clear.jpg");
            let soft = image::RgbaImage::from_pixel(8, 8, image::Rgba([255, 255, 255, 128]));
            save_picture(&soft, &path).unwrap();
            let grey = image::open(path).unwrap().to_rgb8().get_pixel(4, 4)[0];
            assert!(grey.abs_diff(128) <= 2);
            for ext in ["hdr", "exr"] {
                assert!(picture_format(&dir.join(format!("shot.{ext}"))).is_err());
            }
        });
    }

    #[test]
    fn recipe_sets_shot_and_preserves_exact_camera_after_placement() {
        let mut panel = PhotoPanel {
            active: true,
            ..Default::default()
        };
        let mut scene = animated_scene();
        let mut viewport = Viewport::default();
        let ctx = egui::Context::default();
        let mut loaded: PhotoSettings =
            serde_json::from_str(r#"{"camera":{"shot":"side","focal_mm":85}}"#).unwrap();
        let expected = shot_camera(
            &scene,
            &loaded.camera,
            loaded.width as f32 / loaded.height as f32,
        );
        panel.load_recipe(&ctx, loaded.clone(), &scene, &mut viewport);
        assert_eq!(viewport.camera, expected);
        let map = MapBackdrop {
            path: "A".into(),
            ..Default::default()
        };
        panel.map = Some((map.path.clone(), scene.models()[0].mesh.clone()));
        loaded.map = Some(map);
        loaded.camera.exact = Some((&OrbitCamera::default()).into());
        let exact = loaded.camera.exact.unwrap();
        panel.framed = Some(scene.revision());
        panel.load_recipe(&ctx, loaded, &scene, &mut viewport);
        panel.sync(&mut scene, &mut AnimPlayer::default(), &mut viewport);
        assert!(scene.models().iter().any(|m| m.backdrop));
        assert_eq!(viewport.camera, OrbitCamera::from(exact));
    }

    #[test]
    fn recipe_poses_and_pauses_player() {
        let mut panel = PhotoPanel::default();
        let mut scene = animated_scene();
        let mut viewport = Viewport::default();
        let mut player = AnimPlayer::default();
        player.play(0);
        let ctx = egui::Context::default();
        let mut loaded = PhotoSettings::default();
        loaded.pose.animation = Some("walk".into());
        loaded.pose.frame = Some(1);
        panel.load_recipe(&ctx, loaded.clone(), &scene, &mut viewport);
        panel.sync(&mut scene, &mut player, &mut viewport);
        assert_eq!(
            (player.current, player.time, player.playing),
            (Some(0), 0.25, false)
        );
        assert_eq!(
            scene.models()[0].pose.as_ref().unwrap().positions[0][0],
            100.0
        );
        panel.load_recipe(&ctx, PhotoSettings::default(), &scene, &mut viewport);
        panel.sync(&mut scene, &mut player, &mut viewport);
        assert!(player.current.is_none() && scene.models()[0].pose.is_none());
        loaded.pose.animation = Some("Unknown".into());
        panel.load_recipe(&ctx, loaded, &scene, &mut viewport);
        assert!(matches!(
            panel
                .sync(&mut scene, &mut player, &mut viewport)
                .as_slice(),
            [PhotoEvent::Error(_)]
        ));
    }

    #[test]
    fn export_waits_for_backdrop() {
        let mut scene = animated_scene();
        let (tx, rx) = mpsc::channel();
        let mut panel = PhotoPanel {
            active: true,
            map_rx: Some(rx),
            ..Default::default()
        };
        panel.settings.map = Some(MapBackdrop {
            path: "map".into(),
            ..Default::default()
        });
        assert!(!panel.can_export(&scene));
        tx.send(("map".into(), Ok((*scene.models()[0].mesh).clone())))
            .unwrap();
        panel.sync(
            &mut scene,
            &mut AnimPlayer::default(),
            &mut Viewport::default(),
        );
        assert!(panel.can_export(&scene));
    }

    #[test]
    fn cached_map_cancels_other_load() {
        let mut scene = animated_scene();
        let (tx, rx) = mpsc::channel();
        let mut panel = PhotoPanel {
            active: true,
            map_rx: Some(rx),
            map: Some(("A".into(), scene.models()[0].mesh.clone())),
            ..Default::default()
        };
        panel.load_map(&egui::Context::default(), "A".into());
        assert!(tx
            .send(("B".into(), Err(anyhow::anyhow!("failed"))))
            .is_err());
        panel.sync(
            &mut scene,
            &mut AnimPlayer::default(),
            &mut Viewport::default(),
        );
        assert_eq!(panel.placed.unwrap().path, Path::new("A"));
    }

    #[test]
    fn pending_map_keeps_spawn() {
        let mut scene = animated_scene();
        let mut viewport = Viewport::default();
        let mut player = AnimPlayer::default();
        let (tx, rx) = mpsc::channel();
        let mut panel = PhotoPanel {
            active: true,
            map_rx: Some(rx),
            ..Default::default()
        };
        panel.settings.map = Some(MapBackdrop {
            path: "A".into(),
            spawn: 2,
            ..Default::default()
        });
        let ctx = egui::Context::default();
        ctx.memory_mut(|mem| mem.set_everything_is_visible(true));
        let mut frame = ctx.run_ui(Default::default(), |ui| {
            panel.settings_ui(ui, &scene, &mut viewport, &player);
        });
        frame.textures_delta.clear();
        let mut map = (*scene.models()[0].mesh).clone();
        map.spawns = vec![
            crate::scene::Spawn {
                position: glam::Vec3::ZERO,
                yaw: 0.0
            };
            3
        ];
        tx.send(("A".into(), Ok(map))).unwrap();
        panel.sync(&mut scene, &mut player, &mut viewport);
        assert_eq!(panel.placed.unwrap().spawn, 2);
    }

    #[test]
    fn color_picker_displays_recipe_srgb() {
        let mut gray = Rgb::hex(0x808080);
        let mut frame = egui::Context::default().run_ui(Default::default(), |ui| {
            color_row(ui, "Gray", &mut gray);
        });
        frame.textures_delta.clear();
        assert!(frame.shapes.iter().any(|s| matches!(
            &s.shape, egui::Shape::Rect(r) if r.fill == Color32::from_gray(128)
        )));
        assert_eq!(gray.to_string(), "#808080");
    }

    #[test]
    fn saving_over_another_recipe_needs_a_second_save() {
        let path = std::env::temp_dir().join(format!("photo-save-{}.json", std::process::id()));
        std::fs::write(&path, "{}").unwrap();
        let mut panel = PhotoPanel {
            recipe: path.display().to_string(),
            ..Default::default()
        };
        let settings = PhotoSettings::default();
        assert!(panel.save_recipe(&settings).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{}");
        panel.save_recipe(&settings).unwrap();
        assert_eq!(PhotoSettings::load(&path).unwrap(), settings);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn recipe_refreshes_background_path() {
        let mut panel = PhotoPanel::default();
        let mut view = Viewport::default();
        let ctx = egui::Context::default();
        let scene = Scene::default();
        for path in ["A.png", "B.png", ""] {
            let mut settings = PhotoSettings::default();
            if !path.is_empty() {
                settings.background = Background::Image {
                    path: path.into(),
                    blur: 0.0,
                };
            }
            panel.load_recipe(&ctx, settings, &scene, &mut view);
            assert_eq!(panel.bg_edit, path);
        }
    }
}
