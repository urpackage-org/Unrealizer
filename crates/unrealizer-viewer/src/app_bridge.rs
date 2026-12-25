// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Handles live AI agent bridge commands inside [`ViewerApp`].

use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::Instant;

use base64::Engine as _;
use eframe::egui;
use glam::Vec3;
use serde_json::json;
use unrealizer_core::ir::material::BlendMode;

use super::{
    file_name, ActiveView, AudioViewState, LoadRequest, LogLevel, RightTab, TextureViewState,
    ViewerApp, Workspace,
};
use crate::actions::Action;
use crate::bridge::{
    self, AnimPlayerSnapshot, AnimationInfoSnapshot, BridgeCommand, BridgeInfo, BridgeResponse,
    BridgeServer, CameraSnapshot, LogEntrySnapshot, MaterialSlotSnapshot, RenderOptionsSnapshot,
    SceneSnapshot, ScreenshotData, SelectedAssetSnapshot, ViewerStateSnapshot,
};
use crate::camera::OrbitCamera;
use crate::loaders::{self, LoadedAsset, ResolvedSlotMaterial};
use crate::prefs::{MAX_EXPOSURE, MIN_EXPOSURE};
use crate::render::{BackdropPreset, LightingPreset, ViewMode};

const MAX_PNG_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct BridgeOpenResult {
    load_gen: u64,
    request: LoadRequest,
    result: anyhow::Result<LoadedAsset>,
    secs: f32,
    deadline: Instant,
    reply: mpsc::SyncSender<BridgeResponse>,
}

#[derive(Clone)]
pub(super) struct MaterialPatch {
    base_color: Option<[f32; 4]>,
    blend_mode: Option<BlendMode>,
    alpha_cutoff: Option<f32>,
    unlit: Option<bool>,
    roughness: Option<f32>,
    metallic: Option<f32>,
    emissive: Option<[f32; 3]>,
}

pub(super) struct BridgeMatResult {
    model_gen: u64,
    slot: usize,
    source_label: String,
    patch: MaterialPatch,
    result: Result<ResolvedSlotMaterial, String>,
    deadline: Instant,
    reply: mpsc::SyncSender<BridgeResponse>,
}

impl ViewerApp {
    /// Start the local token-authenticated agent bridge and write `viewer-bridge.json`.
    pub fn enable_bridge(
        &mut self,
        ctx: &egui::Context,
        info_path: Option<PathBuf>,
    ) -> std::io::Result<BridgeInfo> {
        let path = match info_path {
            Some(p) => p,
            None => bridge::default_bridge_file().ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "could not determine viewer-bridge.json path",
                )
            })?,
        };
        let server = BridgeServer::start(ctx.clone(), path)?;
        let info = server.info().clone();
        self.log(
            LogLevel::Info,
            format!("Live agent bridge listening on {}", info.addr),
        );
        self.bridge = Some(server);
        Ok(info)
    }

    pub(super) fn poll_bridge(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
        while let Ok(done) = self.bridge_open_rx.try_recv() {
            self.bridge_opening = false;
            if done.load_gen != self.load_gen {
                let _ = done.reply.send(BridgeResponse::err(
                    "viewer open superseded by a newer request",
                ));
                continue;
            }
            if Instant::now() >= done.deadline {
                let _ = done.reply.send(BridgeResponse::err(
                    "viewer open timed out before finishing",
                ));
                continue;
            }
            if self.has_dirty_text() {
                let _ = done.reply.send(BridgeResponse::err(
                    "viewer has unsaved edits in text view; save or discard first",
                ));
                continue;
            }
            let label = match (&done.request.archive_entry, &done.request.object) {
                (Some(e), _) => format!("{} › {e}", file_name(&done.request.path)),
                (None, Some(o)) => format!("{} › {}", file_name(&done.request.path), o.name),
                (None, None) => file_name(&done.request.path),
            };
            let resp = match done.result {
                Ok(asset) => {
                    self.install_bridge_loaded_asset(ctx, done.request, &label, asset, done.secs);
                    BridgeResponse::ok(json!(self.bridge_snapshot()))
                }
                Err(e) => {
                    let msg = format!("{label}: {e:#}");
                    self.log(LogLevel::Error, msg.clone());
                    BridgeResponse::err(msg)
                }
            };
            let _ = done.reply.send(resp);
        }

        while let Ok(done) = self.bridge_mat_rx.try_recv() {
            if Instant::now() >= done.deadline {
                let _ = done.reply.send(BridgeResponse::err(
                    "material load timed out before finishing",
                ));
                continue;
            }
            if done.model_gen != self.model_gen {
                let _ = done.reply.send(BridgeResponse::err(
                    "active model changed while loading material",
                ));
                continue;
            }
            let resp = match done.result {
                Ok(resolved) => {
                    self.apply_material_override(
                        done.slot,
                        resolved.material,
                        resolved.summary,
                        Some(&done.source_label),
                    );
                    let prev_rev = self.scene.revision();
                    self.scene
                        .update_material(0, done.slot, |m| apply_material_patch(m, &done.patch));
                    self.viewport
                        .keep_camera_across_revision(prev_rev, &self.scene);
                    self.player.adopt_scene(&self.scene);
                    match self.material_slot_snapshot(done.slot) {
                        Some(snap) => BridgeResponse::ok(json!(snap)),
                        None => BridgeResponse::err("active model slot is no longer valid"),
                    }
                }
                Err(e) => {
                    self.log(LogLevel::Warn, format!("Material swap failed: {e}"));
                    BridgeResponse::err(e)
                }
            };
            let _ = done.reply.send(resp);
        }

        let mut pending = Vec::new();
        if let Some(server) = &self.bridge {
            while let Some(call) = server.try_recv() {
                pending.push(call);
            }
        }
        for call in pending {
            if Instant::now() >= call.deadline {
                let _ = call.reply.send(BridgeResponse::err(
                    "bridge command expired before viewer could process it",
                ));
                continue;
            }
            if let Some(resp) =
                self.handle_bridge_command(ctx, frame, call.command, call.deadline, &call.reply)
            {
                let _ = call.reply.send(resp);
            }
        }
    }

    fn install_bridge_loaded_asset(
        &mut self,
        ctx: &egui::Context,
        request: LoadRequest,
        label: &str,
        asset: LoadedAsset,
        secs: f32,
    ) {
        self.loading = None;
        self.pending_load = None;
        self.selected = Some(request.clone());
        match asset {
            LoadedAsset::Mesh(mesh) => {
                self.active_view.stop_audio();
                self.active_view = ActiveView::Mesh;
                self.workspace = Workspace::Viewer;
                self.stashed_scene = None;
                self.log(
                    LogLevel::Ok,
                    format!(
                        "Loaded {label}: {} verts, {} tris, {} bones ({:.0} ms)",
                        mesh.positions.len(),
                        mesh.triangle_count(),
                        mesh.bones.len(),
                        secs * 1000.0
                    ),
                );
                self.show_loaded_model(mesh, &request);
                self.viewport.frame_scene(&self.scene);
                self.viewport.mark_framed(&self.scene);
            }
            LoadedAsset::Texture(tex) => {
                self.active_view.stop_audio();
                self.print.invalidate_preview();
                self.stashed_scene = None;
                self.workspace = Workspace::Viewer;
                self.log(
                    LogLevel::Ok,
                    format!(
                        "Opened texture {label}: {}×{}, {} mip(s) ({:.0} ms)",
                        tex.width,
                        tex.height,
                        tex.mips.len(),
                        secs * 1000.0
                    ),
                );
                self.active_view = ActiveView::Texture(TextureViewState::new(tex, Some(request)));
            }
            LoadedAsset::Audio(audio) => {
                self.active_view.stop_audio();
                self.print.invalidate_preview();
                self.stashed_scene = None;
                self.workspace = Workspace::Viewer;
                self.log(
                    LogLevel::Ok,
                    format!(
                        "Opened audio {label}: {} ({} bytes, {:.0} ms)",
                        audio.format,
                        audio.bytes.len(),
                        secs * 1000.0
                    ),
                );
                self.active_view = ActiveView::Audio(AudioViewState::new(audio));
            }
            LoadedAsset::Text(text) => {
                self.active_view.stop_audio();
                self.print.invalidate_preview();
                self.stashed_scene = None;
                self.workspace = Workspace::Viewer;
                self.log(
                    LogLevel::Ok,
                    format!(
                        "Opened {} {label}: {} lines ({:.0} ms)",
                        text.language,
                        text.text.lines().count(),
                        secs * 1000.0
                    ),
                );
                self.active_view = ActiveView::Text(text);
            }
            LoadedAsset::Script { path, class } => {
                self.active_view.stop_audio();
                self.print.invalidate_preview();
                self.stashed_scene = None;
                self.workspace = Workspace::Script;
                self.script.open_package_class(ctx, &path, class);
                self.log(
                    LogLevel::Ok,
                    format!("Opened {label} in UnrealScript editor"),
                );
            }
        }
        ctx.request_repaint();
    }

    fn handle_bridge_command(
        &mut self,
        ctx: &egui::Context,
        frame: &eframe::Frame,
        command: BridgeCommand,
        deadline: Instant,
        reply: &mpsc::SyncSender<BridgeResponse>,
    ) -> Option<BridgeResponse> {
        match command {
            BridgeCommand::Ping => Some(BridgeResponse::ok(json!({
                "pong": true,
                "pid": std::process::id()
            }))),
            BridgeCommand::Status => Some(BridgeResponse::ok(json!(self.bridge_snapshot()))),
            BridgeCommand::Open {
                path,
                object,
                class,
                archive_entry,
                ue,
                usmap,
                aes_key,
            } => {
                if self.has_dirty_text() {
                    return Some(BridgeResponse::err(
                        "viewer has unsaved edits in text view; save or discard first",
                    ));
                }
                if self.loading.is_some() || self.bridge_opening {
                    return Some(BridgeResponse::err(
                        "viewer is currently loading another asset; retry once finished",
                    ));
                }
                let asset_path = PathBuf::from(path.trim());
                if archive_entry.is_none()
                    && object.is_none()
                    && loaders::is_recipe_file(&asset_path)
                {
                    if !asset_path.exists() {
                        return Some(BridgeResponse::err(format!(
                            "path does not exist: {}",
                            asset_path.display()
                        )));
                    }
                    return Some(match self.open_recipe_file(&asset_path) {
                        Ok(_) => BridgeResponse::ok(json!(self.bridge_snapshot())),
                        Err(e) => BridgeResponse::err(e),
                    });
                }
                self.bridge_opening = true;
                let load_gen = self.load_gen;
                let tx = self.bridge_open_tx.clone();
                let ctx = ctx.clone();
                let reply_tx = reply.clone();
                if std::thread::Builder::new()
                    .name("unrealizer-bridge-open".into())
                    .spawn(move || {
                        let t = Instant::now();
                        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                            || -> anyhow::Result<(LoadRequest, LoadedAsset)> {
                                use unrealizer_core::assets::ue45::usmap;
                                use unrealizer_core::package::ue_version;

                                // These overrides live for the duration of this worker, including export lookup.
                                let version = ue
                                    .as_deref()
                                    .map(str::parse)
                                    .transpose()
                                    .map_err(anyhow::Error::msg)?;
                                ue_version::set_thread_override(version);
                                usmap::set_thread_path(usmap.map(PathBuf::from));
                                if !asset_path.exists() {
                                    anyhow::bail!("path does not exist: {}", asset_path.display());
                                }
                                if let Some(entry) = archive_entry
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    let req = LoadRequest {
                                        path: asset_path.clone(),
                                        object: None,
                                        archive_entry: Some(entry.to_string()),
                                    };
                                    let loaded = loaders::load_asset_from_archive_with_key(
                                        &asset_path,
                                        entry,
                                        aes_key.as_deref(),
                                    )?;
                                    Ok((req, loaded))
                                } else if let Some(obj_name) =
                                    object.as_deref().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    let entry = bridge::resolve_package_entry(
                                        &asset_path,
                                        obj_name,
                                        class.as_deref(),
                                        false,
                                    )?;
                                    let req = LoadRequest {
                                        path: asset_path.clone(),
                                        object: Some(entry.clone()),
                                        archive_entry: None,
                                    };
                                    let loaded = loaders::load_asset(&asset_path, Some(&entry))?;
                                    Ok((req, loaded))
                                } else {
                                    let req = LoadRequest {
                                        path: asset_path.clone(),
                                        object: None,
                                        archive_entry: None,
                                    };
                                    let loaded = loaders::load_asset(&asset_path, None)?;
                                    Ok((req, loaded))
                                }
                            },
                        ));
                        let outcome = match caught {
                            Ok(res) => res,
                            Err(_) => {
                                Err(anyhow::anyhow!("internal loader panic while opening asset"))
                            }
                        };
                        let secs = t.elapsed().as_secs_f32();
                        let msg = match outcome {
                            Ok((request, loaded)) => BridgeOpenResult {
                                load_gen,
                                request,
                                result: Ok(loaded),
                                secs,
                                deadline,
                                reply: reply_tx,
                            },
                            Err(e) => BridgeOpenResult {
                                load_gen,
                                request: LoadRequest {
                                    path: asset_path,
                                    object: None,
                                    archive_entry,
                                },
                                result: Err(e),
                                secs,
                                deadline,
                                reply: reply_tx,
                            },
                        };
                        let _ = tx.send(msg);
                        ctx.request_repaint();
                    })
                    .is_err()
                {
                    self.bridge_opening = false;
                    return Some(BridgeResponse::err(
                        "failed to spawn loader thread for viewer open",
                    ));
                }
                None
            }
            BridgeCommand::Camera {
                action,
                preset,
                yaw_deg,
                pitch_deg,
                distance,
                fov_deg,
                target,
                orbit_deg,
            } => Some(self.handle_bridge_camera(
                ctx, action, preset, yaw_deg, pitch_deg, distance, fov_deg, target, orbit_deg,
            )),
            BridgeCommand::View {
                shading,
                backdrop,
                lighting,
                exposure,
                show_grid,
                show_bones,
                tab,
                clear,
            } => Some(self.handle_bridge_view(
                ctx, shading, backdrop, lighting, exposure, show_grid, show_bones, tab, clear,
            )),
            BridgeCommand::SetMaterial {
                slot,
                path,
                object,
                class,
                archive_entry,
                reset,
                base_color,
                blend_mode,
                alpha_cutoff,
                unlit,
                roughness,
                metallic,
                emissive,
            } => self.handle_bridge_set_material(
                ctx,
                deadline,
                reply,
                slot,
                path,
                object,
                class,
                archive_entry,
                reset,
                base_color,
                blend_mode,
                alpha_cutoff,
                unlit,
                roughness,
                metallic,
                emissive,
            ),
            BridgeCommand::Animation {
                animation,
                index,
                stop,
                time,
                frame: anim_frame,
                playing,
                speed,
                looping,
            } => Some(self.handle_bridge_animation(
                ctx, animation, index, stop, time, anim_frame, playing, speed, looping,
            )),
            BridgeCommand::Screenshot {
                width,
                height,
                transparent,
            } => Some(self.handle_bridge_screenshot(frame, width, height, transparent)),
            BridgeCommand::ExportGltf { output_dir, name } => {
                Some(self.handle_bridge_export_gltf(&output_dir, name.as_deref()))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_bridge_camera(
        &mut self,
        ctx: &egui::Context,
        action: Option<String>,
        preset: Option<String>,
        yaw_deg: Option<f32>,
        pitch_deg: Option<f32>,
        distance: Option<f32>,
        fov_deg: Option<f32>,
        target: Option<[f32; 3]>,
        orbit_deg: Option<[f32; 2]>,
    ) -> BridgeResponse {
        if let Err(e) = check_opt_finite("yaw_deg", yaw_deg)
            .and_then(|()| check_opt_finite("pitch_deg", pitch_deg))
            .and_then(|()| check_opt_finite("distance", distance))
            .and_then(|()| check_opt_finite("fov_deg", fov_deg))
            .and_then(|()| {
                if let Some(t) = target {
                    check_slice_finite("target", &t)?;
                }
                if let Some(o) = orbit_deg {
                    check_slice_finite("orbit_deg", &o)?;
                }
                Ok(())
            })
        {
            return BridgeResponse::err(e);
        }

        let action = action.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if let Some(act) = action {
            match act.to_ascii_lowercase().as_str() {
                "frame" => {}
                "reset" => self.viewport.camera = OrbitCamera::default(),
                other => {
                    return BridgeResponse::err(format!(
                        "unknown camera action `{other}`; expected `frame` or `reset`"
                    ));
                }
            }
        }
        if let Some(fov) = fov_deg {
            self.viewport.camera.fov_deg_clamp_set(fov);
        }
        if action.is_some() {
            self.viewport.frame_scene(&self.scene);
        }

        if let Some(p) = preset.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !self.scene.models().is_empty() {
                self.viewport.frame_scene(&self.scene);
            }
            match p.to_ascii_lowercase().as_str() {
                "three_quarter" | "3q" => {
                    self.viewport.camera.yaw = std::f32::consts::PI * 0.75;
                    self.viewport.camera.pitch = 15f32.to_radians();
                }
                "front" => {
                    self.viewport.camera.yaw = std::f32::consts::FRAC_PI_2;
                    self.viewport.camera.pitch = 8f32.to_radians();
                }
                "back" => {
                    self.viewport.camera.yaw = -std::f32::consts::FRAC_PI_2;
                    self.viewport.camera.pitch = 8f32.to_radians();
                }
                "left" => {
                    self.viewport.camera.yaw = 0.0;
                    self.viewport.camera.pitch = 8f32.to_radians();
                }
                "right" => {
                    self.viewport.camera.yaw = std::f32::consts::PI;
                    self.viewport.camera.pitch = 8f32.to_radians();
                }
                "top" => {
                    self.viewport.camera.yaw = std::f32::consts::FRAC_PI_2;
                    self.viewport.camera.pitch = 85f32.to_radians();
                }
                other => {
                    return BridgeResponse::err(format!(
                        "unknown camera preset `{other}`; expected three_quarter, front, back, left, right, or top"
                    ));
                }
            }
        }

        if let Some(t) = target {
            self.viewport.camera.target = Vec3::new(
                t[0].clamp(-1_000_000.0, 1_000_000.0),
                t[1].clamp(-1_000_000.0, 1_000_000.0),
                t[2].clamp(-1_000_000.0, 1_000_000.0),
            );
        }
        if let Some(yaw) = yaw_deg {
            self.viewport.camera.yaw = yaw.clamp(-36_000.0, 36_000.0).to_radians();
        }
        if let Some(pitch) = pitch_deg {
            self.viewport.camera.pitch = pitch.to_radians().clamp(-1.55, 1.55);
        }
        if let Some(dist) = distance {
            self.viewport.camera.distance = dist.clamp(1.0, 1_000_000.0);
        }
        if let Some([dyaw, dpitch]) = orbit_deg {
            self.viewport.camera.yaw += dyaw.clamp(-36_000.0, 36_000.0).to_radians();
            self.viewport.camera.pitch =
                (self.viewport.camera.pitch + dpitch.to_radians()).clamp(-1.55, 1.55);
        }

        self.viewport.mark_framed(&self.scene);
        ctx.request_repaint();
        BridgeResponse::ok(json!(self.camera_snapshot()))
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_bridge_view(
        &mut self,
        ctx: &egui::Context,
        shading: Option<String>,
        backdrop: Option<String>,
        lighting: Option<String>,
        exposure: Option<f32>,
        show_grid: Option<bool>,
        show_bones: Option<bool>,
        tab: Option<String>,
        clear: Option<bool>,
    ) -> BridgeResponse {
        if let Err(e) = check_opt_finite("exposure", exposure) {
            return BridgeResponse::err(e);
        }
        if (clear == Some(true) || tab.as_deref().is_some_and(|s| !s.trim().is_empty()))
            && self.has_dirty_text()
        {
            return BridgeResponse::err(
                "viewer has unsaved edits in text view; save or discard first",
            );
        }

        let next_mode = match shading.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => match parse_view_mode(s) {
                Some(m) => Some(m),
                None => {
                    return BridgeResponse::err(format!(
                        "unknown shading mode `{s}`; expected lit, clay, unlit, wireframe, lit_wireframe, or normals"
                    ));
                }
            },
            None => None,
        };
        let next_backdrop = match backdrop.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(b) => match parse_backdrop(b) {
                Some(p) => Some(p),
                None => {
                    return BridgeResponse::err(format!(
                        "unknown backdrop `{b}`; expected studio_grey, light_studio, warm_studio, slate_blue, charcoal, or midnight"
                    ));
                }
            },
            None => None,
        };
        let next_lighting = match lighting.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(l) => match parse_lighting(l) {
                Some(r) => Some(r),
                None => {
                    return BridgeResponse::err(format!(
                        "unknown lighting preset `{l}`; expected studio_bright, soft_even, dramatic_rim, or classic_editor"
                    ));
                }
            },
            None => None,
        };
        let next_action = match tab.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => match t.to_ascii_lowercase().as_str() {
                "details" => Some(Action::ShowDetails),
                "character_builder" | "builder" => Some(Action::CharacterBuilder),
                "map_builder" | "map" => Some(Action::MapBuilder),
                "photo_mode" | "photo" => Some(Action::PhotoMode),
                "weapon_builder" | "weapons" => Some(Action::WeaponBuilder),
                "port" | "port_ut2004" | "port_to_ut2004" => Some(Action::PortToUt2004),
                other => {
                    return BridgeResponse::err(format!(
                        "unknown tab `{other}`; expected details, character_builder, map_builder, photo_mode, weapon_builder, or port_to_ut2004"
                    ));
                }
            },
            None => None,
        };

        // Mutate only active viewport RenderOptions (never user prefs on disk).
        if let Some(m) = next_mode {
            self.viewport.options.mode = m;
        }
        if let Some(b) = next_backdrop {
            self.viewport.options.background = b.linear_rgb(self.prefs.custom_bg_srgb);
        }
        if let Some(l) = next_lighting {
            self.viewport.options.lighting = l.rig();
        }
        if let Some(exp) = exposure {
            self.viewport.options.exposure = exp.clamp(MIN_EXPOSURE, MAX_EXPOSURE);
        }
        if let Some(grid) = show_grid {
            self.viewport.options.show_grid = grid;
        }
        if let Some(bones) = show_bones {
            self.viewport.options.show_bones = bones;
        }

        if let Some(action) = next_action {
            self.run_action(ctx, action);
        }
        if clear == Some(true) {
            self.run_action(ctx, Action::ClearViewport);
        }

        ctx.request_repaint();
        BridgeResponse::ok(json!(self.bridge_snapshot()))
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_bridge_set_material(
        &mut self,
        ctx: &egui::Context,
        deadline: Instant,
        reply: &mpsc::SyncSender<BridgeResponse>,
        slot: usize,
        path: Option<String>,
        object: Option<String>,
        class: Option<String>,
        archive_entry: Option<String>,
        reset: Option<bool>,
        base_color: Option<[f32; 4]>,
        blend_mode: Option<String>,
        alpha_cutoff: Option<f32>,
        unlit: Option<bool>,
        roughness: Option<f32>,
        metallic: Option<f32>,
        emissive: Option<[f32; 3]>,
    ) -> Option<BridgeResponse> {
        let Some(model) = self.scene.models().first() else {
            return Some(BridgeResponse::err(
                "no 3D model loaded in viewport; call unrealizer_viewer_open first",
            ));
        };
        if slot >= model.mesh.materials.len() {
            return Some(BridgeResponse::err(format!(
                "material slot {slot} out of range (model has {} slot(s))",
                model.mesh.materials.len()
            )));
        }
        let parsed_blend = match blend_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => match parse_blend_mode(s) {
                Some(b) => Some(b),
                None => {
                    return Some(BridgeResponse::err(format!(
                        "unknown blend_mode `{s}`; expected opaque, masked, translucent, additive, or modulate"
                    )));
                }
            },
            None => None,
        };
        if let Err(e) = check_opt_finite("alpha_cutoff", alpha_cutoff)
            .and_then(|()| check_opt_finite("roughness", roughness))
            .and_then(|()| check_opt_finite("metallic", metallic))
            .and_then(|()| {
                if let Some(c) = base_color {
                    check_slice_finite("base_color", &c)?;
                }
                if let Some(em) = emissive {
                    check_slice_finite("emissive", &em)?;
                }
                Ok(())
            })
        {
            return Some(BridgeResponse::err(e));
        }

        let patch = MaterialPatch {
            base_color,
            blend_mode: parsed_blend,
            alpha_cutoff,
            unlit,
            roughness,
            metallic,
            emissive,
        };

        if reset == Some(true) {
            let Some(orig) = self.original_materials.get(slot).cloned() else {
                return Some(BridgeResponse::err(format!(
                    "original material unavailable for slot {slot}"
                )));
            };
            self.apply_material_override(slot, orig, None, Some("original material"));
            let prev_rev = self.scene.revision();
            self.scene
                .update_material(0, slot, |m| apply_material_patch(m, &patch));
            self.viewport
                .keep_camera_across_revision(prev_rev, &self.scene);
            self.player.adopt_scene(&self.scene);
            ctx.request_repaint();
            return Some(
                self.material_slot_snapshot(slot)
                    .map(|s| BridgeResponse::ok(json!(s)))
                    .unwrap_or_else(|| BridgeResponse::err("slot vanished")),
            );
        }

        if let Some(mat_path_str) = path.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let mat_path = PathBuf::from(mat_path_str);
            let obj_clean = object
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let cls_clean = class
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let arch_clean = archive_entry
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let source_label = match (&arch_clean, &obj_clean) {
                (Some(e), _) => format!("{} › {e}", file_name(&mat_path)),
                (None, Some(o)) => format!("{} › {o}", file_name(&mat_path)),
                (None, None) => file_name(&mat_path),
            };
            let model_gen = self.model_gen;
            let tx = self.bridge_mat_tx.clone();
            let ctx = ctx.clone();
            let reply_tx = reply.clone();
            if std::thread::Builder::new()
                .name("unrealizer-bridge-mat".into())
                .spawn(move || {
                    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || -> anyhow::Result<ResolvedSlotMaterial> {
                            if !mat_path.exists() {
                                anyhow::bail!(
                                    "material path does not exist: {}",
                                    mat_path.display()
                                );
                            }
                            if let Some(entry) = arch_clean {
                                loaders::load_slot_material_from_archive(&mat_path, &entry)
                            } else if let Some(obj_name) = obj_clean {
                                let entry = bridge::resolve_package_entry(
                                    &mat_path,
                                    &obj_name,
                                    cls_clean.as_deref(),
                                    true,
                                )?;
                                loaders::load_slot_material(&mat_path, Some(&entry))
                            } else {
                                loaders::load_slot_material(&mat_path, None)
                            }
                        },
                    ));
                    let res = match caught {
                        Ok(r) => r.map_err(|e| format!("{e:#}")),
                        Err(_) => Err("internal panic while loading material".into()),
                    };
                    let _ = tx.send(BridgeMatResult {
                        model_gen,
                        slot,
                        source_label,
                        patch,
                        result: res,
                        deadline,
                        reply: reply_tx,
                    });
                    ctx.request_repaint();
                })
                .is_err()
            {
                return Some(BridgeResponse::err(
                    "failed to spawn loader thread for material swap",
                ));
            }
            return None;
        }

        let prev_rev = self.scene.revision();
        self.scene
            .update_material(0, slot, |m| apply_material_patch(m, &patch));
        self.viewport
            .keep_camera_across_revision(prev_rev, &self.scene);
        self.player.adopt_scene(&self.scene);
        ctx.request_repaint();
        Some(
            self.material_slot_snapshot(slot)
                .map(|s| BridgeResponse::ok(json!(s)))
                .unwrap_or_else(|| BridgeResponse::err("slot vanished")),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_bridge_animation(
        &mut self,
        ctx: &egui::Context,
        animation: Option<String>,
        index: Option<usize>,
        stop: Option<bool>,
        time: Option<f32>,
        anim_frame: Option<f32>,
        playing: Option<bool>,
        speed: Option<f32>,
        looping: Option<bool>,
    ) -> BridgeResponse {
        if let Err(e) = check_opt_finite("time", time)
            .and_then(|()| check_opt_finite("frame", anim_frame))
            .and_then(|()| check_opt_finite("speed", speed))
        {
            return BridgeResponse::err(e);
        }
        let anim_name = animation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if index.is_some() && anim_name.is_some() {
            return BridgeResponse::err(
                "specify either `animation` or `index`, not both at the same time",
            );
        }
        let Some(skin) = self
            .scene
            .models()
            .first()
            .and_then(|m| m.mesh.skin.as_ref().map(Arc::clone))
        else {
            return BridgeResponse::err("active viewport model has no skeletal animations");
        };

        if stop == Some(true) {
            self.player.stop();
            self.player.adopt_scene(&self.scene);
            self.player.tick(0.0, &mut self.scene);
            ctx.request_repaint();
            return BridgeResponse::ok(json!(self.anim_player_snapshot()));
        }

        let mut picked_new = false;
        let target_idx = if let Some(i) = index {
            if i >= skin.animations.len() {
                return BridgeResponse::err(format!(
                    "animation index {i} out of range ({} animations)",
                    skin.animations.len()
                ));
            }
            picked_new = true;
            Some(i)
        } else if let Some(name) = anim_name {
            let found = skin
                .animations
                .iter()
                .position(|a| a.name.eq_ignore_ascii_case(name));
            match found {
                Some(i) => {
                    picked_new = true;
                    Some(i)
                }
                None => {
                    let sample: Vec<&str> = skin
                        .animations
                        .iter()
                        .take(12)
                        .map(|a| a.name.as_str())
                        .collect();
                    return BridgeResponse::err(format!(
                        "animation `{name}` not found. Available: {}",
                        sample.join(", ")
                    ));
                }
            }
        } else {
            self.player.current
        };

        if target_idx.is_none() && (time.is_some() || anim_frame.is_some() || playing == Some(true))
        {
            return BridgeResponse::err(
                "no animation selected; pass `animation` name or `index` first",
            );
        }

        if let Some(s) = speed {
            self.player.speed = s.clamp(0.05, 4.0);
        }
        if let Some(lp) = looping {
            self.player.looping = lp;
        }
        if let Some(idx) = target_idx {
            let changed = self.player.current != Some(idx);
            self.player.current = Some(idx);
            if changed {
                self.player.time = 0.0;
            }
            let anim = &skin.animations[idx];
            if let Some(fr) = anim_frame {
                let fps = if anim.frame_count > 0 && anim.duration > 0.0 {
                    anim.frame_count as f32 / anim.duration
                } else {
                    30.0
                };
                // An imported glTF clip has keys but no fixed frame rate.
                let key = (anim.frame_count == 0)
                    .then(|| anim.key_time(fr.max(0.0).round() as usize))
                    .flatten();
                self.player.time = key
                    .unwrap_or(fr.max(0.0) / fps)
                    .clamp(0.0, anim.duration.max(0.0));
            }
            if let Some(t) = time {
                self.player.time = t.clamp(0.0, anim.duration.max(0.0));
            }
            self.player.playing = match playing {
                Some(p) => p,
                None if time.is_some() || anim_frame.is_some() => false,
                None if picked_new => true,
                None => self.player.playing,
            };
        }

        self.player.adopt_scene(&self.scene);
        self.player.tick(0.0, &mut self.scene);
        ctx.request_repaint();
        BridgeResponse::ok(json!(self.anim_player_snapshot()))
    }

    fn handle_bridge_screenshot(
        &mut self,
        frame: &eframe::Frame,
        width: Option<u32>,
        height: Option<u32>,
        transparent: Option<bool>,
    ) -> BridgeResponse {
        if !matches!(self.active_view, ActiveView::Mesh) {
            return BridgeResponse::err(
                "viewport is not showing a 3D mesh (2D texture/audio/text view is active)",
            );
        }
        let w = width.unwrap_or(1024).clamp(64, 4096);
        let h = height.unwrap_or(768).clamp(64, 4096);
        let bytes = match self.viewport.capture_png(
            frame,
            &self.scene,
            [w, h],
            transparent.unwrap_or(false),
        ) {
            Ok(b) => b,
            Err(e) => return BridgeResponse::err(format!("{e:#}")),
        };
        if bytes.len() > MAX_PNG_BYTES {
            return BridgeResponse::err(format!(
                "captured screenshot exceeded {MAX_PNG_BYTES} byte cap ({} bytes)",
                bytes.len()
            ));
        }
        let png_base64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let mesh = self.scene.models().first().map(|m| m.mesh.name.clone());
        let data = ScreenshotData {
            width: w,
            height: h,
            png_base64,
            mesh,
            camera: self.camera_snapshot(),
        };
        BridgeResponse::ok(json!(data))
    }

    fn handle_bridge_export_gltf(
        &mut self,
        output_dir: &str,
        name: Option<&str>,
    ) -> BridgeResponse {
        if !matches!(self.active_view, ActiveView::Mesh) {
            return BridgeResponse::err(
                "viewport is not showing a 3D mesh (2D texture/audio/text view is active)",
            );
        }
        match crate::export::export_scene_gltf(&self.scene, std::path::Path::new(output_dir), name)
        {
            Ok(summary) => {
                self.log_saved(
                    crate::saved::Saved::new(
                        format!(
                            "Exported {} ({} tris, {} textures) to {}",
                            summary
                                .gltf_path
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("model"),
                            summary.triangle_count,
                            summary.texture_count,
                            summary.gltf_path.display()
                        ),
                        summary.gltf_path.clone(),
                    )
                    .next(crate::saved::NEXT_GLTF),
                );
                BridgeResponse::ok(json!({
                    "dir": summary.dir.display().to_string(),
                    "gltf": summary.gltf_path.display().to_string(),
                    "bin": summary.bin_path.display().to_string(),
                    "textures": summary.texture_count,
                    "vertices": summary.vertex_count,
                    "triangles": summary.triangle_count,
                    "materials": summary.material_count,
                }))
            }
            Err(e) => BridgeResponse::err(format!("{e:#}")),
        }
    }

    pub(super) fn bridge_snapshot(&self) -> ViewerStateSnapshot {
        let selected = self.selected.as_ref().map(|s| SelectedAssetSnapshot {
            path: s.path.display().to_string(),
            object: s.object.as_ref().map(|o| o.name.clone()),
            class: s.object.as_ref().map(|o| o.class.clone()),
            archive_entry: s.archive_entry.clone(),
        });
        let scene = self.scene.models().first().map(|m| {
            let bounds = self
                .scene
                .frame_bounds()
                .or_else(|| self.scene.bounds())
                .map(|(lo, hi)| (lo.to_array(), hi.to_array()));
            let materials = m
                .mesh
                .materials
                .iter()
                .enumerate()
                .map(|(i, _)| self.material_slot_snapshot(i).unwrap())
                .collect();
            let animations = m
                .mesh
                .skin
                .as_ref()
                .map(|skin| {
                    skin.animations
                        .iter()
                        .enumerate()
                        .map(|(index, a)| AnimationInfoSnapshot {
                            index,
                            name: a.name.clone(),
                            duration: a.duration,
                            frame_count: a.frame_count,
                        })
                        .collect()
                })
                .unwrap_or_default();
            SceneSnapshot {
                model_count: self.scene.models().len(),
                name: m.mesh.name.clone(),
                kind: m.mesh.kind.label().to_string(),
                source: m.mesh.source.clone(),
                vertex_count: m.mesh.positions.len(),
                triangle_count: m.mesh.triangle_count(),
                bone_count: m.mesh.bones.len(),
                morph_target_count: m.mesh.morph_target_count,
                bounds,
                materials,
                animations,
            }
        });
        let active_view = match &self.active_view {
            ActiveView::Mesh => "mesh",
            ActiveView::Texture(_) => "texture",
            ActiveView::Audio(_) => "audio",
            ActiveView::Text(_) => "text",
        }
        .to_string();
        let workspace = match self.workspace {
            Workspace::Viewer => "viewer",
            Workspace::Script => "script",
        }
        .to_string();
        let right_tab = match self.right_tab {
            RightTab::Details => "details",
            RightTab::Builder => "character_builder",
            RightTab::Map => "map_builder",
            RightTab::Photo => "photo_mode",
            RightTab::Movie => "movie_mode",
            RightTab::Weapons => "weapon_builder",
            RightTab::Port => "port_to_ut2004",
        }
        .to_string();
        let recent_logs = self
            .log
            .iter()
            .rev()
            .take(20)
            .rev()
            .map(|l| LogEntrySnapshot {
                level: l.level.tag().to_string(),
                text: l.text.clone(),
            })
            .collect();

        ViewerStateSnapshot {
            running: true,
            pid: std::process::id(),
            workspace,
            right_tab,
            active_view,
            loading: self.loading.is_some() || self.bridge_opening,
            gpu_adapter: self.gpu_adapter.clone(),
            selected,
            scene,
            animation: self.anim_player_snapshot(),
            camera: self.camera_snapshot(),
            render: RenderOptionsSnapshot {
                shading: view_mode_slug(self.viewport.options.mode).to_string(),
                backdrop: backdrop_slug_from_rgb(
                    self.viewport.options.background,
                    self.prefs.custom_bg_srgb,
                )
                .to_string(),
                lighting: lighting_slug_from_rig(&self.viewport.options.lighting).to_string(),
                exposure: self.viewport.options.exposure,
                show_grid: self.viewport.options.show_grid,
                show_bones: self.viewport.options.show_bones,
            },
            recent_logs,
        }
    }

    fn material_slot_snapshot(&self, slot: usize) -> Option<MaterialSlotSnapshot> {
        let model = self.scene.models().first()?;
        let m = model.mesh.materials.get(slot)?;
        Some(MaterialSlotSnapshot {
            slot,
            name: m.name.clone(),
            has_texture: m.texture.is_some(),
            texture_name: m.texture.as_ref().map(|t| t.name.clone()),
            texture_size: m.texture.as_ref().map(|t| [t.width, t.height]),
            has_normal_map: m.normal_map.is_some(),
            blend_mode: blend_mode_slug(m.blend_mode).to_string(),
            masked: m.masked,
            alpha_cutoff: m.alpha_cutoff,
            unlit: m.unlit,
            base_color: m.base_color,
            roughness: m.surface.roughness,
            metallic: m.surface.metallic,
            emissive: m.surface.emissive,
            summary: self.material_summaries.get(slot).cloned().flatten(),
        })
    }

    fn anim_player_snapshot(&self) -> AnimPlayerSnapshot {
        let skin = self
            .scene
            .models()
            .first()
            .and_then(|m| m.mesh.skin.as_ref());
        let (current_name, duration, animation_count) = match (skin, self.player.current) {
            (Some(s), Some(i)) => (
                s.animations.get(i).map(|a| a.name.clone()),
                s.animations.get(i).map(|a| a.duration),
                s.animations.len(),
            ),
            (Some(s), None) => (None, None, s.animations.len()),
            (None, _) => (None, None, 0),
        };
        AnimPlayerSnapshot {
            current_index: self.player.current,
            current_name,
            time: self.player.time,
            duration,
            playing: self.player.playing,
            speed: self.player.speed,
            looping: self.player.looping,
            animation_count,
        }
    }

    fn camera_snapshot(&self) -> CameraSnapshot {
        CameraSnapshot {
            target: self.viewport.camera.target.to_array(),
            yaw_deg: self.viewport.camera.yaw.to_degrees(),
            pitch_deg: self.viewport.camera.pitch.to_degrees(),
            distance: self.viewport.camera.distance,
            fov_deg: self.viewport.camera.fov_y.to_degrees(),
        }
    }
}

trait CameraFovExt {
    fn fov_deg_clamp_set(&mut self, fov_deg: f32);
}

impl CameraFovExt for OrbitCamera {
    fn fov_deg_clamp_set(&mut self, fov_deg: f32) {
        self.fov_y = fov_deg.clamp(10.0, 120.0).to_radians();
    }
}

fn check_opt_finite(name: &str, v: Option<f32>) -> Result<(), String> {
    if let Some(x) = v {
        if !x.is_finite() {
            return Err(format!("`{name}` must be a finite number"));
        }
    }
    Ok(())
}

fn check_slice_finite(name: &str, vals: &[f32]) -> Result<(), String> {
    if vals.iter().any(|x| !x.is_finite()) {
        return Err(format!("`{name}` must contain finite numbers"));
    }
    Ok(())
}

fn apply_material_patch(m: &mut crate::scene::ViewMaterial, patch: &MaterialPatch) {
    if let Some(color) = patch.base_color {
        m.base_color = color;
    }
    if let Some(mode) = patch.blend_mode {
        m.blend_mode = mode;
        m.masked = mode == BlendMode::Masked;
    }
    if let Some(cutoff) = patch.alpha_cutoff {
        m.alpha_cutoff = cutoff.clamp(0.0, 1.0);
    }
    if let Some(u) = patch.unlit {
        m.unlit = u;
    }
    if let Some(r) = patch.roughness {
        m.surface.roughness = r.clamp(0.0, 1.0);
    }
    if let Some(mt) = patch.metallic {
        m.surface.metallic = mt.clamp(0.0, 1.0);
    }
    if let Some(em) = patch.emissive {
        m.surface.emissive = em;
    }
}

fn blend_mode_slug(b: BlendMode) -> &'static str {
    match b {
        BlendMode::Opaque => "opaque",
        BlendMode::Translucent => "translucent",
        BlendMode::Masked => "masked",
        BlendMode::Additive => "additive",
        BlendMode::Modulate => "modulate",
    }
}

fn parse_blend_mode(s: &str) -> Option<BlendMode> {
    match s.to_ascii_lowercase().as_str() {
        "opaque" => Some(BlendMode::Opaque),
        "translucent" => Some(BlendMode::Translucent),
        "masked" => Some(BlendMode::Masked),
        "additive" => Some(BlendMode::Additive),
        "modulate" => Some(BlendMode::Modulate),
        _ => None,
    }
}

fn view_mode_slug(m: ViewMode) -> &'static str {
    match m {
        ViewMode::Lit => "lit",
        ViewMode::Clay => "clay",
        ViewMode::Unlit => "unlit",
        ViewMode::Wireframe => "wireframe",
        ViewMode::LitWireframe => "lit_wireframe",
        ViewMode::Normals => "normals",
    }
}

fn parse_view_mode(s: &str) -> Option<ViewMode> {
    match s.to_ascii_lowercase().as_str() {
        "lit" => Some(ViewMode::Lit),
        "clay" => Some(ViewMode::Clay),
        "unlit" => Some(ViewMode::Unlit),
        "wireframe" => Some(ViewMode::Wireframe),
        "lit_wireframe" | "litwireframe" => Some(ViewMode::LitWireframe),
        "normals" | "world_normals" => Some(ViewMode::Normals),
        _ => None,
    }
}

fn backdrop_slug_from_rgb(rgb: [f32; 3], custom_srgb: [u8; 3]) -> &'static str {
    for preset in [
        BackdropPreset::StudioGrey,
        BackdropPreset::LightStudio,
        BackdropPreset::WarmStudio,
        BackdropPreset::SlateBlue,
        BackdropPreset::Charcoal,
        BackdropPreset::Midnight,
    ] {
        let p = preset.linear_rgb(custom_srgb);
        if (p[0] - rgb[0]).abs() < 1e-4
            && (p[1] - rgb[1]).abs() < 1e-4
            && (p[2] - rgb[2]).abs() < 1e-4
        {
            return match preset {
                BackdropPreset::StudioGrey => "studio_grey",
                BackdropPreset::LightStudio => "light_studio",
                BackdropPreset::WarmStudio => "warm_studio",
                BackdropPreset::SlateBlue => "slate_blue",
                BackdropPreset::Charcoal => "charcoal",
                BackdropPreset::Midnight => "midnight",
                BackdropPreset::Custom => "custom",
            };
        }
    }
    "custom"
}

fn parse_backdrop(s: &str) -> Option<BackdropPreset> {
    match s.to_ascii_lowercase().as_str() {
        "studio_grey" | "studiogrey" | "grey" => Some(BackdropPreset::StudioGrey),
        "light_studio" | "lightstudio" | "light" => Some(BackdropPreset::LightStudio),
        "warm_studio" | "warmstudio" | "warm" => Some(BackdropPreset::WarmStudio),
        "slate_blue" | "slateblue" | "slate" => Some(BackdropPreset::SlateBlue),
        "charcoal" | "dark" => Some(BackdropPreset::Charcoal),
        "midnight" | "black" => Some(BackdropPreset::Midnight),
        _ => None,
    }
}

fn lighting_slug_from_rig(rig: &crate::render::Lighting) -> &'static str {
    for preset in LightingPreset::ALL {
        let pr = preset.rig();
        if (pr.key_yaw - rig.key_yaw).abs() < 1e-4
            && (pr.key_height - rig.key_height).abs() < 1e-4
            && (pr.headlight - rig.headlight).abs() < 1e-4
        {
            return match preset {
                LightingPreset::StudioBright => "studio_bright",
                LightingPreset::SoftEven => "soft_even",
                LightingPreset::DramaticRim => "dramatic_rim",
                LightingPreset::CinematicStudio => "cinematic_studio",
                LightingPreset::ClassicEditor => "classic_editor",
            };
        }
    }
    "custom"
}

fn parse_lighting(s: &str) -> Option<LightingPreset> {
    match s.to_ascii_lowercase().as_str() {
        "studio_bright" | "studiobright" | "studio" => Some(LightingPreset::StudioBright),
        "soft_even" | "softeven" | "soft" => Some(LightingPreset::SoftEven),
        "dramatic_rim" | "dramaticrim" | "rim" => Some(LightingPreset::DramaticRim),
        "cinematic_studio" | "cinematicstudio" | "cinematic" => {
            Some(LightingPreset::CinematicStudio)
        }
        "classic_editor" | "classiceditor" | "classic" => Some(LightingPreset::ClassicEditor),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{app, mesh, request, temp_dir};
    use super::*;
    use std::time::Duration;

    #[test]
    fn status_counts_bridge_open() {
        let mut app = app();
        app.bridge_opening = true;
        assert!(app.bridge_snapshot().loading);
    }

    #[test]
    fn superseded_bridge_open_cannot_install() {
        let ctx = egui::Context::default();
        let dir = temp_dir();
        let mut newer = request("new.json");
        newer.path = dir.join(&newer.path);
        std::fs::write(&newer.path, "{}").unwrap();
        for clear in [false, true] {
            let mut app = app();
            app.bridge_opening = true;
            let (reply, rx) = mpsc::sync_channel(1);
            let done = BridgeOpenResult {
                load_gen: app.load_gen,
                request: request("old.gltf"),
                result: Ok(LoadedAsset::Mesh(mesh("old"))),
                secs: 0.,
                deadline: Instant::now() + Duration::from_secs(5),
                reply,
            };
            if clear {
                app.clear_viewport();
            } else {
                app.spawn_load(&ctx, newer.clone());
            }
            app.bridge_open_tx.send(done).unwrap();
            app.poll_bridge(&ctx, &eframe::Frame::_new_kittest());
            let response = rx.try_recv().unwrap();
            assert!(!response.ok && response.error.unwrap().contains("superseded"));
            assert!(app.scene.models().is_empty());
            let expected = (!clear).then(|| newer.clone());
            assert!(app.selected == expected && app.loading == expected);
            if !clear {
                app.rx
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .2
                    .unwrap();
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn camera_presets_face_viewer_axes() {
        let mut app = app();
        let ctx = egui::Context::default();
        app.scene.set_single(mesh("hero"));
        for (preset, direction) in [
            ("front", Vec3::Y),
            ("back", -Vec3::Y),
            ("left", Vec3::X),
            ("right", -Vec3::X),
            ("top", Vec3::Y),
        ] {
            let response = app.handle_bridge_camera(
                &ctx,
                None,
                Some(preset.into()),
                None,
                None,
                None,
                None,
                None,
                None,
            );
            assert!(response.ok);
            let camera = app.viewport.camera;
            let eye = (camera.eye() - camera.target).with_z(0.).normalize();
            assert!(eye.abs_diff_eq(direction, 1e-5), "{preset}: {eye:?}");
        }
    }

    #[test]
    fn camera_frames_with_requested_fov() {
        let mut app = app();
        let ctx = egui::Context::default();
        app.scene.set_single(mesh("hero"));
        for (action, preset) in [
            (Some("frame"), None),
            (Some("reset"), None),
            (None, Some("front")),
        ] {
            app.viewport.camera = OrbitCamera::default();
            let response = app.handle_bridge_camera(
                &ctx,
                action.map(str::to_owned),
                preset.map(str::to_owned),
                None,
                None,
                None,
                Some(10.),
                None,
                None,
            );
            assert!(response.ok);
            let camera = app.viewport.camera;
            assert_eq!(camera.fov_y, 10f32.to_radians());
            for z in [-100., 100.] {
                assert!(camera.view_proj(1.).project_point3(Vec3::Z * z).y.abs() <= 1.);
            }
        }
        app.handle_bridge_camera(
            &ctx,
            Some("reset".into()),
            None,
            None,
            None,
            Some(42.),
            Some(10.),
            None,
            None,
        );
        assert_eq!(app.viewport.camera.distance, 42.);
    }
}
