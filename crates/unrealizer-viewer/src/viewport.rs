// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The 3D viewport widget: camera input, toolbar, axis gizmo.
//!
//! Self-contained so other tools (the character part mixer) can embed a
//! viewport over their own [`Scene`].

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Sense, Stroke, Vec2};
use glam::Vec3;

use crate::camera::{unreal_to_render, OrbitCamera};
use crate::prefs::{LookUpdate, ViewerPrefs};
use crate::render::{BackdropPreset, RenderOptions, ViewMode, ViewportRenderer};
use crate::scene::Scene;
use crate::theme;

#[derive(Default)]
pub struct Viewport {
    pub camera: OrbitCamera,
    pub options: RenderOptions,
    /// Leave the camera alone when the scene changes (editors that move parts
    /// around set this; the asset browser re-frames each new asset).
    pub keep_camera: bool,
    renderer: Option<ViewportRenderer>,
    framed_revision: Option<u64>,
    rendered_frames: u64,
}

fn unpremultiply_srgb(px: &mut [u8]) {
    use crate::photo::post::{linear_to_srgb, srgb_to_linear};
    let a = px[3];
    if a > 0 && a < 255 {
        for c in &mut px[..3] {
            let linear = srgb_to_linear(*c as f32 / 255.0) / (a as f32 / 255.0);
            *c = (linear_to_srgb(linear) * 255.0).round() as u8;
        }
    }
}

impl Viewport {
    /// How many frames the 3D view has rendered (the startup smoke test reads this).
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Frame the scene (UE "F").
    pub fn frame_scene(&mut self, scene: &Scene) {
        if let Some((lo, hi)) =
            crate::anim::gltf_pose_bounds(scene).or_else(|| scene.frame_bounds())
        {
            self.camera.frame(lo, hi);
        }
    }

    /// Record `scene`'s current revision as already framed so subsequent renders keep the camera.
    pub fn mark_framed(&mut self, scene: &Scene) {
        self.framed_revision = Some(scene.revision());
    }

    /// Capture the current scene using the viewport's active camera and render options into PNG bytes.
    pub fn capture_png(
        &mut self,
        frame: &eframe::Frame,
        scene: &Scene,
        size: [u32; 2],
        transparent: bool,
    ) -> anyhow::Result<Vec<u8>> {
        use image::ImageEncoder as _;

        if scene.models().is_empty() {
            anyhow::bail!("viewport is empty; open a 3D model before capturing a screenshot");
        }
        let Some(state) = frame.wgpu_render_state() else {
            anyhow::bail!("GPU render state unavailable (headless or no active window)");
        };
        let w = size[0].clamp(64, 4096);
        let h = size[1].clamp(64, 4096);
        const MAX_CAPTURE_PIXELS: u64 = 4_194_304;
        if (w as u64) * (h as u64) > MAX_CAPTURE_PIXELS {
            anyhow::bail!(
                "requested screenshot size {w}×{h} exceeds {MAX_CAPTURE_PIXELS} pixel limit (try 2048×2048 or smaller)"
            );
        }
        if self.framed_revision != Some(scene.revision()) && !self.keep_camera {
            self.frame_scene(scene);
            self.framed_revision = Some(scene.revision());
        }
        let renderer = self
            .renderer
            .get_or_insert_with(|| ViewportRenderer::new(&state.device, &state.queue));
        let mut capture = renderer.capture_with_alpha(
            &state.device,
            &state.queue,
            scene,
            &self.camera,
            &self.options,
            [w, h],
            if transparent { 0.0 } else { 1.0 },
        );
        for px in capture.pixels.chunks_mut(4) {
            if !transparent {
                px[3] = 255;
            } else {
                unpremultiply_srgb(px);
            }
        }
        let mut png_bytes = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new_with_quality(
            &mut png_bytes,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Sub,
        );
        encoder.write_image(&capture.pixels, w, h, image::ExtendedColorType::Rgba8)?;
        Ok(png_bytes)
    }

    /// Record the scene's updated revision as already framed if `prev_rev`
    /// was already framed, so the camera stays put across in-place material edits
    /// without suppressing initial framing for a freshly loaded asset.
    pub fn keep_camera_across_revision(&mut self, prev_rev: u64, scene: &Scene) {
        if self.framed_revision == Some(prev_rev) {
            self.framed_revision = Some(scene.revision());
        }
    }

    /// Toolbar strip shown above the viewport, UE-style.
    pub fn toolbar(&mut self, ui: &mut egui::Ui, scene: &Scene) {
        let _ = self.toolbar_with_prefs(ui, scene, None);
    }

    /// Toolbar strip with optional saved look/lighting controls; returns
    /// [`LookUpdate`] indicating whether options changed or should flush to disk.
    pub fn toolbar_with_prefs(
        &mut self,
        ui: &mut egui::Ui,
        scene: &Scene,
        mut prefs: Option<&mut ViewerPrefs>,
    ) -> LookUpdate {
        let mut out = LookUpdate::default();
        ui.horizontal_wrapped(|ui| {
            let prev_mode = self.options.mode;
            let combo = egui::ComboBox::from_id_salt("view_mode")
                .selected_text(format!("💡 {}", self.options.mode.label()))
                .width(135.0)
                .show_ui(ui, |ui| {
                    for mode in ViewMode::ALL {
                        ui.selectable_value(&mut self.options.mode, mode, mode.label());
                    }
                });
            name_combo(&combo.response, "Shading");
            if self.options.mode != prev_mode {
                if let Some(p) = &mut prefs {
                    p.view_mode = self.options.mode;
                }
                out.changed = true;
                out.commit = true;
            }

            if let Some(p) = &mut prefs {
                ui.separator();
                let prev_bg = p.backdrop;
                let combo = egui::ComboBox::from_id_salt("backdrop_preset")
                    .selected_text(format!("🖼 {}", p.backdrop.label()))
                    .width(145.0)
                    .show_ui(ui, |ui| {
                        for preset in BackdropPreset::ALL {
                            ui.selectable_value(&mut p.backdrop, preset, preset.label());
                        }
                    });
                name_combo(&combo.response, "Backdrop");
                if p.backdrop != prev_bg {
                    out.changed = true;
                    out.commit = true;
                }

                form_menu(ui, format!("☀ {:.0}%", p.exposure * 100.0), |ui| {
                    ui.set_min_width(220.0);
                    let sub = p.draw_look_controls(ui, p.theme);
                    out.changed |= sub.changed;
                    out.commit |= sub.commit;
                })
                .0
                .on_hover_text("Adjust model lighting and brightness");
            }

            ui.separator();
            if ui
                .toggle_value(&mut self.options.show_grid, "⊞ Grid")
                .changed()
            {
                if let Some(p) = &mut prefs {
                    p.show_grid = self.options.show_grid;
                }
                out.changed = true;
                out.commit = true;
            }
            if ui
                .toggle_value(&mut self.options.show_bones, "💀 Skeleton")
                .changed()
            {
                if let Some(p) = &mut prefs {
                    p.show_bones = self.options.show_bones;
                }
                out.changed = true;
                out.commit = true;
            }
            ui.separator();
            if ui
                .button("⛶ Frame")
                .on_hover_text("Frame the asset (F)")
                .clicked()
            {
                self.frame_scene(scene);
            }
            if ui.button("⟲ Reset").on_hover_text("Reset camera").clicked() {
                self.camera = OrbitCamera::default();
                self.frame_scene(scene);
            }
        });
        out
    }

    /// Draw the viewport filling the available space.
    pub fn ui(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame, scene: &Scene) {
        let rect = ui.available_rect_before_wrap();
        let response = ui.allocate_rect(rect, Sense::click_and_drag());

        // Auto-frame whenever new content arrives.
        if self.framed_revision != Some(scene.revision()) {
            let was_empty = self.framed_revision.is_none();
            self.framed_revision = Some(scene.revision());
            if (was_empty || !self.keep_camera) && !scene.models().is_empty() {
                self.frame_scene(scene);
            }
        }
        self.handle_input(ui, &response, rect, scene);

        let ppp = ui.ctx().pixels_per_point();
        let size = [
            (rect.width() * ppp).round() as u32,
            (rect.height() * ppp).round() as u32,
        ];
        let painter = ui.painter_at(rect);
        match frame.wgpu_render_state() {
            Some(state) if size[0] > 0 && size[1] > 0 => {
                if self.rendered_frames == 3 && crate::gpu_guard::smoke_lose_device() {
                    tracing::warn!("Smoke test: destroying the GPU device on purpose");
                    state.device.destroy();
                }
                let renderer = self
                    .renderer
                    .get_or_insert_with(|| ViewportRenderer::new(&state.device, &state.queue));
                let tex = renderer.render(state, scene, &self.camera, &self.options, size);
                self.rendered_frames += 1;
                painter.image(
                    tex,
                    rect,
                    egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            _ => {
                painter.rect_filled(rect, 0.0, theme::bg_deep());
            }
        }

        // Overlay text sits on a dark backing plate so it stays readable
        // over the grid and any backdrop, light or dark.
        let plate = Color32::from_rgba_unmultiplied(0x10, 0x12, 0x18, 0xB8);
        let plate_ink = Color32::from_rgb(0xD8, 0xDF, 0xEB);
        let plated = |pos: Pos2, align: Align2, text: &str, size: f32| {
            let galley =
                painter.layout_no_wrap(text.to_owned(), FontId::proportional(size), plate_ink);
            let r = align.anchor_size(pos, galley.size());
            painter.rect_filled(r.expand2(Vec2::new(8.0, 4.0)), 4.0, plate);
            painter.galley(r.min, galley, plate_ink);
        };
        if scene.models().is_empty() {
            plated(
                rect.center(),
                Align2::CENTER_CENTER,
                "Double-click a character, weapon or map in the Content Browser, or drop a game file / .gltf here",
                14.0,
            );
        }
        self.draw_axis_gizmo(&painter, rect);
        plated(
            rect.right_bottom() + Vec2::new(-14.0, -10.0),
            Align2::RIGHT_BOTTOM,
            "Left-drag rotate · Right-drag pan · Scroll zoom · F center",
            11.0,
        );
    }

    fn handle_input(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        rect: egui::Rect,
        scene: &Scene,
    ) {
        let delta = response.drag_delta();
        if response.dragged_by(egui::PointerButton::Primary) {
            self.camera.orbit(delta.x, delta.y);
        }
        if response.dragged_by(egui::PointerButton::Secondary)
            || response.dragged_by(egui::PointerButton::Middle)
        {
            self.camera.pan(delta.x, delta.y, rect.height());
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.camera.zoom(scroll);
            }
            if ui.input(|i| i.key_pressed(egui::Key::F)) {
                self.frame_scene(scene);
            }
        }
        // UE-style fly: hold RMB and use WASD / Q E.
        if response.is_pointer_button_down_on() && ui.input(|i| i.pointer.secondary_down()) {
            let (f, r, u, dt) = ui.input(|i| {
                let axis = |pos: egui::Key, neg: egui::Key| {
                    i.key_down(pos) as i32 as f32 - i.key_down(neg) as i32 as f32
                };
                (
                    axis(egui::Key::W, egui::Key::S),
                    axis(egui::Key::D, egui::Key::A),
                    axis(egui::Key::E, egui::Key::Q),
                    i.stable_dt.min(0.1),
                )
            });
            if f != 0.0 || r != 0.0 || u != 0.0 {
                self.camera.fly(f, r, u, dt);
                ui.ctx().request_repaint();
            }
        }
        if response.double_clicked() {
            self.frame_scene(scene);
        }
    }

    /// Bottom-left XYZ triad in Unreal colours.
    fn draw_axis_gizmo(&self, painter: &egui::Painter, rect: egui::Rect) {
        let eye = unreal_to_render().transform_point3(self.camera.eye());
        let target = unreal_to_render().transform_point3(self.camera.target);
        let view = glam::Mat4::look_at_rh(eye, target, Vec3::Z) * unreal_to_render();
        let origin = rect.left_bottom() + Vec2::new(34.0, -34.0);
        let mut axes = [
            (Vec3::X, "X", Color32::from_rgb(0xE0, 0x40, 0x3A)),
            (Vec3::Y, "Y", Color32::from_rgb(0x6C, 0xC2, 0x4A)),
            (Vec3::Z, "Z", Color32::from_rgb(0x3E, 0x8E, 0xE6)),
        ]
        .map(|(axis, label, color)| (view.transform_vector3(axis), label, color));
        // Draw back-to-front.
        axes.sort_by(|a, b| a.0.z.total_cmp(&b.0.z));
        for (dir, label, color) in axes {
            let tip = origin + Vec2::new(dir.x, -dir.y) * 22.0;
            painter.line_segment([origin, tip], Stroke::new(2.0, color));
            painter.text(
                tip + Vec2::new(dir.x, -dir.y) * 7.0,
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(11.0),
                color,
            );
        }
    }
}

/// Give a combo box without a visible label a name for screen readers and
/// the scripted UI tests, and say what it picks on hover.
pub(crate) fn name_combo(response: &egui::Response, name: &str) {
    name_widget(response, egui::Role::ComboBox, name);
    response.clone().on_hover_text(name);
}

/// A drop-down menu that holds text boxes, sliders or colour pickers.
/// egui closes a menu on any click inside it, which made the AES key box
/// impossible to type in. This one only closes on a click outside, on Esc,
/// or when an item calls `ui.close()`.
pub fn form_menu<'a, R>(
    ui: &mut egui::Ui,
    title: impl egui::IntoAtoms<'a>,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> (egui::Response, Option<egui::InnerResponse<R>>) {
    egui::containers::menu::MenuButton::new(title)
        .config(
            egui::containers::menu::MenuConfig::new()
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside),
        )
        .ui(ui, add_contents)
}

/// Give a widget without a visible label a name for screen readers and
/// the scripted UI tests.
pub(crate) fn name_widget(response: &egui::Response, kind: egui::Role, name: &str) {
    response.widget_info(|| egui::WidgetInfo::labeled(kind, response.enabled(), name));
}

#[test]
fn transparent_capture_unpremultiplies_in_linear_light() {
    let mut px = [137, 137, 137, 128];
    unpremultiply_srgb(&mut px);
    assert_eq!(px, [187, 187, 187, 128]);
    for a in [0, 255] {
        let mut px = [20, 30, 40, a];
        unpremultiply_srgb(&mut px);
        assert_eq!(px, [20, 30, 40, a]);
    }
}
