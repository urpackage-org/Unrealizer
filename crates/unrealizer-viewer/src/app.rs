// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The asset viewer application: content browser, viewport, details, log.

use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Instant;

use eframe::egui::{self, Color32, RichText};

#[path = "app_actions.rs"]
mod app_actions;
#[path = "app_bridge.rs"]
mod app_bridge;

use crate::actions::Action;
use crate::anim::AnimPlayer;
use crate::browser::{ContentTree, OpenWith, TreeEvent, TreeHighlight};
use crate::builder::{BuilderEvent, CharacterBuilder, ShownMix};
use crate::details::{self, DetailsAction};
use crate::diagnostics::{
    self, AssetSnapshot, BugReportBundle, BugReportInput, MaterialSummary, MeshSummary, ViewDetails,
};
use crate::loaders::{self, LoadedAsset, PackageEntry, ViewAudio, ViewText, ViewTexture};
use crate::mapbuilder::{MapBuilder, MapEvent};
use crate::material_picker::{MaterialPicker, MaterialPickerEvent};
use crate::photo::panel::{PhotoEvent, PhotoPanel};
use crate::port_panel::PortPanel;
use crate::prefs::ViewerPrefs;
use crate::print_panel::{PrintAction, PrintPanel};
use crate::scene::{Scene, Surface, ViewImage, ViewMaterial, ViewMesh};
use crate::script_editor::ScriptEditor;
use crate::theme;
use crate::updater::{self, UpdateCheckOutcome, UpdateRelease};
use crate::viewport::Viewport;
use crate::weapon_builder::WeaponBuilder;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LogLevel {
    Info,
    Ok,
    Warn,
    Error,
}

impl LogLevel {
    fn tag(self) -> &'static str {
        match self {
            LogLevel::Info | LogLevel::Ok => "Log",
            LogLevel::Warn => "Warning",
            LogLevel::Error => "Error",
        }
    }
}

/// A line the central views hand back to the Output Log.
enum ViewLog {
    Line(LogLevel, String),
    Saved(crate::saved::Saved),
}

impl From<Result<crate::saved::Saved, String>> for ViewLog {
    fn from(r: Result<crate::saved::Saved, String>) -> Self {
        match r {
            Ok(saved) => ViewLog::Saved(saved),
            Err(e) => ViewLog::Line(LogLevel::Error, e),
        }
    }
}

struct LogLine {
    at: f32,
    level: LogLevel,
    text: String,
    /// A file this line reports as saved: double-click opens its folder.
    saved: Option<crate::saved::Saved>,
}

struct Toast {
    created_at: f32,
    level: LogLevel,
    text: String,
    saved: Option<crate::saved::Saved>,
}

const TOAST_ACTION_SECS: f32 = 12.0;
const MAX_TOASTS: usize = 2;

/// State of the "Report a Problem" window. The package header probe and the
/// built report are cached, so the disk is only read when the window opens.
#[derive(Default)]
struct ReportState {
    open: bool,
    game: String,
    summary: String,
    include_crash: bool,
    probe: Option<String>,
    bundle: Option<BugReportBundle>,
    copied_at: Option<Instant>,
}

/// How long the update status text stays in the status bar.
const FEEDBACK_SECS: f32 = 8.0;

/// What was asked to load, so the result can be matched to the selection.
#[derive(Clone, PartialEq)]
struct LoadRequest {
    path: PathBuf,
    object: Option<PackageEntry>,
    archive_entry: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Details,
    Builder,
    Map,
    Photo,
    Movie,
    Weapons,
    Port,
}

type LoadResult = (u64, LoadRequest, anyhow::Result<LoadedAsset>, f32);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChannelMode {
    Rgba,
    Rgb,
    R,
    G,
    B,
    A,
}

impl ChannelMode {
    const ALL: [ChannelMode; 6] = [
        ChannelMode::Rgba,
        ChannelMode::Rgb,
        ChannelMode::R,
        ChannelMode::G,
        ChannelMode::B,
        ChannelMode::A,
    ];

    fn label(self) -> &'static str {
        match self {
            ChannelMode::Rgba => "RGBA",
            ChannelMode::Rgb => "RGB",
            ChannelMode::R => "R",
            ChannelMode::G => "G",
            ChannelMode::B => "B",
            ChannelMode::A => "A",
        }
    }

    fn map_pixels(self, rgba: &[u8]) -> std::borrow::Cow<'_, [u8]> {
        if self == ChannelMode::Rgba {
            return rgba.into();
        }
        let mut out = Vec::with_capacity(rgba.len());
        for px in rgba.as_chunks::<4>().0 {
            match self {
                ChannelMode::Rgba => unreachable!(),
                ChannelMode::Rgb => out.extend_from_slice(&[px[0], px[1], px[2], 255]),
                ChannelMode::R => out.extend_from_slice(&[px[0], px[0], px[0], 255]),
                ChannelMode::G => out.extend_from_slice(&[px[1], px[1], px[1], 255]),
                ChannelMode::B => out.extend_from_slice(&[px[2], px[2], px[2], 255]),
                ChannelMode::A => out.extend_from_slice(&[px[3], px[3], px[3], 255]),
            }
        }
        out.into()
    }
}

/// Limit only the GPU copy. Zoom and Save PNG use the original mip.
fn display_image(
    ctx: &egui::Context,
    img: &ViewImage,
    channel: ChannelMode,
) -> Option<egui::ColorImage> {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0 || h == 0 || w.checked_mul(h)?.checked_mul(4)? != img.pixels.len() {
        return None;
    }
    let limit = ctx.input(|i| i.max_texture_side);
    if limit == 0 {
        return None;
    }
    let longest = w.max(h);
    let resized;
    let (size, pixels) = if longest > limit {
        let fit = |n: usize| ((n as u64 * limit as u64 / longest as u64) as u32).max(1);
        let src = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
            img.width,
            img.height,
            img.pixels.as_slice(),
        )?;
        resized =
            image::imageops::resize(&src, fit(w), fit(h), image::imageops::FilterType::Nearest);
        ([fit(w) as usize, fit(h) as usize], resized.as_raw())
    } else {
        ([w, h], &img.pixels)
    };
    Some(egui::ColorImage::from_rgba_unmultiplied(
        size,
        &channel.map_pixels(pixels),
    ))
}

struct TextureViewState {
    tex: ViewTexture,
    source: Option<LoadRequest>,
    mip: usize,
    channel: ChannelMode,
    /// `0.0` = auto-fit to canvas.
    zoom: f32,
    pan: egui::Vec2,
    checkerboard: bool,
    handle: Option<egui::TextureHandle>,
    cached_key: Option<(usize, ChannelMode)>,
    /// Opened from the Details panel over this model: the header offers a
    /// way back to it, and the scene still holds it.
    back_to: Option<String>,
}

impl TextureViewState {
    fn new(tex: ViewTexture, source: Option<LoadRequest>) -> Self {
        Self {
            back_to: None,
            tex,
            source,
            mip: 0,
            channel: ChannelMode::Rgba,
            zoom: 0.0,
            pan: egui::Vec2::ZERO,
            checkerboard: true,
            handle: None,
            cached_key: None,
        }
    }

    fn ensure_handle(&mut self, ctx: &egui::Context) {
        let key = (self.mip, self.channel);
        if self.cached_key == Some(key) && self.handle.is_some() {
            return;
        }
        let Some(img) = self.tex.mips.get(self.mip) else {
            return;
        };
        let Some(color) = display_image(ctx, img, self.channel) else {
            return;
        };
        self.handle = Some(ctx.load_texture(
            format!(
                "texview:{}:{}:{}",
                self.tex.name,
                self.mip,
                self.channel.label()
            ),
            color,
            egui::TextureOptions::NEAREST,
        ));
        self.cached_key = Some(key);
    }
}

/// What is playing the current sound.
enum Playback {
    /// An external player (`pw-play`, `ffplay`, ...).
    Child(std::process::Child),
    /// Windows' built-in `PlaySound`, which plays WAV asynchronously and
    /// can't be polled, so it counts as playing until the sound's length
    /// has passed.
    #[cfg_attr(not(windows), allow(dead_code))]
    System(std::time::Instant),
}

struct AudioViewState {
    audio: ViewAudio,
    playback: Option<Playback>,
    temp_file: Option<PathBuf>,
}

impl AudioViewState {
    fn new(audio: ViewAudio) -> Self {
        Self {
            audio,
            playback: None,
            temp_file: None,
        }
    }

    fn is_playing(&mut self) -> bool {
        let done = match &mut self.playback {
            None => return false,
            Some(Playback::Child(child)) => !matches!(child.try_wait(), Ok(None)),
            Some(Playback::System(until)) => std::time::Instant::now() >= *until,
        };
        if done {
            self.stop();
        }
        !done
    }

    /// Pre-prepared PCM WAV bytes Windows can play without decoding on the UI thread.
    #[cfg(windows)]
    fn wav_bytes(&self) -> Option<&[u8]> {
        if let Some(wav) = self.audio.playback_wav.as_deref() {
            return Some(wav);
        }
        (self.audio.extension.eq_ignore_ascii_case("wav")
            && unrealizer_core::codecs::audio::parse_wav(&self.audio.bytes)
                .is_ok_and(|i| i.format_tag == 1))
        .then_some(self.audio.bytes.as_slice())
    }

    /// Play through Windows' built-in `PlaySound`; no external player needed.
    #[cfg(windows)]
    fn play_system(&mut self) -> Result<bool, String> {
        let Some(wav) = self.wav_bytes() else {
            return Ok(false);
        };
        let secs = unrealizer_core::codecs::audio::parse_wav(wav)
            .map(|i| i.duration_secs())
            .unwrap_or(0.0);
        let path = write_temp_audio(wav, "wav")?;
        let wide: Vec<u16> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 path that outlives the call;
        // with SND_FILENAME | SND_ASYNC, PlaySoundW copies what it needs.
        let ok = unsafe {
            winmm::PlaySoundW(
                wide.as_ptr(),
                std::ptr::null_mut(),
                winmm::SND_FILENAME | winmm::SND_ASYNC | winmm::SND_NODEFAULT,
            )
        };
        if ok == 0 {
            let _ = std::fs::remove_file(&path);
            return Err("Windows could not play this sound. Use Save Audio to export it.".into());
        }
        let until = std::time::Instant::now()
            + std::time::Duration::from_secs_f64(secs.clamp(0.1, 3600.0) + 0.2);
        self.playback = Some(Playback::System(until));
        self.temp_file = Some(path);
        Ok(true)
    }

    fn play(&mut self) -> Result<(), String> {
        self.stop();
        #[cfg(windows)]
        if self.play_system()? {
            return Ok(());
        }
        let (bytes, ext) = match self.audio.playback_wav.as_deref() {
            Some(wav) => (wav, "wav"),
            None => (
                self.audio.bytes.as_slice(),
                if self.audio.extension.is_empty() {
                    "bin"
                } else {
                    self.audio.extension.as_str()
                },
            ),
        };
        let path = write_temp_audio(bytes, ext)?;

        let candidates = audio_player_candidates(ext);

        for (bin, args) in candidates {
            let mut cmd = std::process::Command::new(bin);
            for a in args {
                cmd.arg(a);
            }
            cmd.arg(&path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000);
            }
            if let Ok(child) = cmd.spawn() {
                self.playback = Some(Playback::Child(child));
                self.temp_file = Some(path);
                return Ok(());
            }
        }
        let _ = std::fs::remove_file(&path);
        Err(no_player_message(&self.audio.format))
    }

    fn stop(&mut self) {
        match self.playback.take() {
            Some(Playback::Child(mut child)) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            #[cfg(windows)]
            Some(Playback::System(_)) => {
                // SAFETY: a null sound stops whatever PlaySound is playing.
                unsafe {
                    winmm::PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
                }
            }
            _ => {}
        }
        if let Some(path) = self.temp_file.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Write `bytes` to a fresh temp file for an external player to open.
fn write_temp_audio(bytes: &[u8], ext: &str) -> Result<PathBuf, String> {
    use std::io::Write;
    static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let pid = std::process::id();
    loop {
        let seq = TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let candidate = std::env::temp_dir().join(format!("unrealizer-play-{pid}-{seq}.{ext}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut f) => {
                if let Err(e) = f.write_all(bytes) {
                    let _ = std::fs::remove_file(&candidate);
                    return Err(format!("temp write: {e}"));
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("temp create: {e}")),
        }
    }
}

/// What to say when nothing on this system can play the sound.
fn audio_player_candidates(ext: &str) -> Vec<(&'static str, Vec<&'static str>)> {
    let mut candidates = vec![
        ("pw-play", vec![]),
        ("ffplay", vec!["-nodisp", "-autoexit", "-loglevel", "quiet"]),
        ("paplay", vec![]),
    ];
    if ext.eq_ignore_ascii_case("wav") {
        candidates.push(("aplay", vec![]));
    }
    candidates.push(("mpv", vec!["--no-video", "--really-quiet"]));
    candidates
}

fn no_player_message(format: &str) -> String {
    if cfg!(windows) {
        format!(
            "Windows can't play {format} here (only WAV and Ogg sounds play in the viewer). \
             Install ffplay or mpv to play it, or use Save Audio to export."
        )
    } else {
        "No audio player found (install PipeWire `pw-play`, `ffplay`, or `paplay`). Use Save Audio to export.".into()
    }
}

/// The one Windows call the viewer needs for sound: `winmm!PlaySoundW`.
#[cfg(windows)]
mod winmm {
    pub const SND_ASYNC: u32 = 0x0001;
    pub const SND_NODEFAULT: u32 = 0x0002;
    pub const SND_FILENAME: u32 = 0x0002_0000;
    #[link(name = "winmm")]
    extern "system" {
        pub fn PlaySoundW(sound: *const u16, module: *mut core::ffi::c_void, flags: u32) -> i32;
    }
}

impl Drop for AudioViewState {
    fn drop(&mut self) {
        self.stop();
    }
}

type StashedMaterials = (Vec<ViewMaterial>, Vec<Option<String>>);

#[derive(Default)]
enum ActiveView {
    #[default]
    Mesh,
    Texture(TextureViewState),
    Audio(AudioViewState),
    Text(ViewText),
}

impl ActiveView {
    fn texture_source(&self) -> Option<&LoadRequest> {
        match self {
            ActiveView::Texture(tv) => tv.source.as_ref(),
            _ => None,
        }
    }

    fn stop_audio(&mut self) {
        if let ActiveView::Audio(a) = self {
            a.stop();
        }
    }
}

/// The top-level workspaces, switched from the menu bar.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Workspace {
    Viewer,
    Script,
}

/// Action deferred while the text view has unsaved edits.
enum PendingTextAction {
    Load(LoadRequest),
    ClearViewport,
    OpenRecipe(PathBuf),
    ApplyMaterial {
        slot: usize,
        path: PathBuf,
        object: Option<PackageEntry>,
        archive_entry: Option<String>,
    },
    /// A builder's result waiting to be shown.
    BuilderShow(BuilderEvent),
}

pub struct ViewerApp {
    /// The scene shown in the viewport. Public so embedding tools can drive it.
    pub scene: Scene,
    pub viewport: Viewport,
    pub player: AnimPlayer,
    pub builder: CharacterBuilder,
    pub map_builder: MapBuilder,
    /// The viewport shows the Map Builder's layout (keep the camera on edits).
    map_shown: bool,
    /// What was open before the Map Builder took over the viewport; it
    /// comes back when the user leaves the Map Builder tab.
    map_stash: Option<(Scene, ActiveView, StashedMaterials)>,
    pub photo: PhotoPanel,
    pub movie: crate::movie::panel::MoviePanel,
    pub weapon_builder: WeaponBuilder,
    pub port_panel: PortPanel,
    right_tab: RightTab,
    tree: ContentTree,
    selected: Option<LoadRequest>,
    loading: Option<LoadRequest>,
    load_gen: u64,
    tx: mpsc::Sender<LoadResult>,
    rx: mpsc::Receiver<LoadResult>,
    thumbnails: Vec<Option<egui::TextureHandle>>,
    thumbnail_ptrs: Vec<Option<usize>>,
    thumbnails_for: Option<u64>,
    material_picker: MaterialPicker,
    original_materials: Vec<ViewMaterial>,
    material_summaries: Vec<Option<String>>,
    editing_material_slot: Option<usize>,
    /// The model stays loaded while the browser selection moves to a texture.
    model_source: Option<LoadRequest>,
    /// The builder's mix in the viewport.
    shown_mix: Option<ShownMix>,
    log: Vec<LogLine>,
    started: Instant,
    workspace: Workspace,
    /// The UnrealScript editor workspace.
    pub script: ScriptEditor,
    print: PrintPanel,
    /// The asset scene while a print preview is shown.
    stashed_scene: Option<(Scene, StashedMaterials)>,
    ue_version_input: String,
    aes_key_input: String,
    usmap_path_input: String,
    active_view: ActiveView,
    pending_load: Option<PendingTextAction>,
    /// Show the unsaved-edits quit confirmation dialog.
    confirm_quit: bool,
    /// Set once the user explicitly confirmed closing with unsaved edits.
    allow_close: bool,
    /// A tool picked from a Content Browser right-click menu, applied when
    /// that asset finishes loading.
    open_with: Option<(LoadRequest, OpenWith)>,
    /// A sound row the user opened, played when it finishes loading.
    autoplay: Option<LoadRequest>,
    prefs: ViewerPrefs,
    gpu_adapter: String,
    /// Crash notes from the previous session, if it panicked.
    last_crash: Option<String>,
    report: ReportState,
    update_rx: Option<mpsc::Receiver<UpdateCheckOutcome>>,
    update_manual: bool,
    update_available: Option<UpdateRelease>,
    update_dismissed: bool,
    /// Short status text and the time (seconds since start) it was set.
    update_status: Option<(String, f32)>,
    /// Close after this many rendered frames (startup smoke test).
    smoke_frames: Option<u64>,
    /// The action search (Ctrl+K).
    palette: app_actions::Palette,
    /// Actions run lately, newest first (top of the action search).
    recent_actions: Vec<Action>,
    /// For the "No skin found" note: the file, its game and the texture
    /// packages it needs that aren't on this machine.
    missing_skins: Option<(PathBuf, Option<unrealizer_core::games::Game>, Vec<String>)>,
    /// Local token-authenticated TCP bridge for AI agent control (`unrealizer mcp`).
    bridge: Option<crate::bridge::BridgeServer>,
    bridge_open_tx: mpsc::Sender<app_bridge::BridgeOpenResult>,
    bridge_open_rx: mpsc::Receiver<app_bridge::BridgeOpenResult>,
    bridge_opening: bool,
    bridge_mat_tx: mpsc::Sender<app_bridge::BridgeMatResult>,
    bridge_mat_rx: mpsc::Receiver<app_bridge::BridgeMatResult>,
    /// Incremented whenever the active model / material slot table is replaced.
    model_gen: u64,
    export_tx: mpsc::Sender<Result<crate::saved::Saved, String>>,
    export_rx: mpsc::Receiver<Result<crate::saved::Saved, String>>,
    exporting_count: usize,
    ai_setup: crate::ai_setup::AiSetupState,
    file_picker: crate::file_dialog::FilePicker,
    toasts: Vec<Toast>,
    pub(super) unread_log_alerts: usize,
    /// The startup window has been sized for the UI scale.
    window_fitted: bool,
    /// The saved UI scale has been applied (first frame).
    startup_scaled: bool,
    /// The scale applied on the first frame.
    startup_zoom: f32,
    /// Monitor size in screen pixels, read on the first frame.
    monitor_px: Option<egui::Vec2>,
}

impl ViewerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Self {
        Self::with_profile(
            cc,
            start,
            ViewerPrefs::load(),
            diagnostics::read_last_crash(),
        )
    }

    fn with_profile(
        cc: &eframe::CreationContext<'_>,
        start: Option<PathBuf>,
        mut prefs: ViewerPrefs,
        last_crash: Option<String>,
    ) -> Self {
        theme::apply(&cc.egui_ctx, prefs.theme);
        // Disable egui's unclamped built-in Ctrl+Plus/Minus zoom so UI Scale
        // stays clamped and persisted through `ViewerPrefs::ui_scale`.
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        // The saved scale is applied on the first frame, once the monitor
        // is known (see `apply_auto_ui_scale`).
        let (tx, rx) = mpsc::channel();
        let (bridge_open_tx, bridge_open_rx) = mpsc::channel();
        let (bridge_mat_tx, bridge_mat_rx) = mpsc::channel();
        let (export_tx, export_rx) = mpsc::channel();
        let folder = match &start {
            Some(p) if p.is_dir() => p.clone(),
            Some(p) => p.parent().map(Path::to_path_buf).unwrap_or_default(),
            None => default_folder(prefs.last_folder.as_deref()),
        };
        let mut viewport = Viewport::default();
        prefs.apply_to_options(&mut viewport.options);
        let mut app = ViewerApp {
            scene: Scene::default(),
            viewport,
            player: AnimPlayer::default(),
            builder: CharacterBuilder::default(),
            map_builder: {
                let mut m = MapBuilder::default();
                m.refresh();
                m
            },
            map_shown: false,
            map_stash: None,
            photo: PhotoPanel::default(),
            movie: crate::movie::panel::MoviePanel::default(),
            weapon_builder: WeaponBuilder::default(),
            port_panel: PortPanel::default(),
            right_tab: RightTab::Details,
            tree: ContentTree::new(folder),
            selected: None,
            loading: None,
            load_gen: 0,
            tx,
            rx,
            thumbnails: Vec::new(),
            thumbnail_ptrs: Vec::new(),
            thumbnails_for: None,
            material_picker: MaterialPicker::default(),
            original_materials: Vec::new(),
            material_summaries: Vec::new(),
            editing_material_slot: None,
            model_source: None,
            shown_mix: None,
            log: Vec::new(),
            started: Instant::now(),
            workspace: Workspace::Viewer,
            script: ScriptEditor::default(),
            print: PrintPanel::default(),
            stashed_scene: None,
            ue_version_input: unrealizer_core::package::ue_version::default_version()
                .map(|v| v.to_string())
                .unwrap_or_default(),
            aes_key_input: loaders::aes_key().unwrap_or_default(),
            usmap_path_input: unrealizer_core::assets::ue45::usmap::default_path()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            active_view: ActiveView::Mesh,
            pending_load: None,
            confirm_quit: false,
            allow_close: false,
            open_with: None,
            autoplay: None,
            prefs,
            gpu_adapter: cc
                .wgpu_render_state
                .as_ref()
                .map(|rs| {
                    let info = rs.adapter.get_info();
                    tracing::info!(
                        "GPU: {} ({:?}, {:?}, driver {} {})",
                        info.name,
                        info.backend,
                        info.device_type,
                        info.driver,
                        info.driver_info
                    );
                    // Without this, a lost device only shows up later as a
                    // confusing "Buffer ... is invalid" panic.
                    rs.device.set_device_lost_callback(|reason, message| {
                        crate::gpu_guard::mark_gpu_failure();
                        tracing::error!("GPU device lost ({reason:?}): {message}");
                    });
                    format!("{} ({:?})", info.name, info.backend)
                })
                .unwrap_or_else(|| "unknown".to_string()),
            last_crash,
            report: ReportState::default(),
            update_rx: None,
            update_manual: false,
            update_available: None,
            update_dismissed: false,
            update_status: None,
            smoke_frames: crate::gpu_guard::smoke_frames(),
            palette: Default::default(),
            recent_actions: Vec::new(),
            missing_skins: None,
            bridge: None,
            bridge_open_tx,
            bridge_open_rx,
            bridge_opening: false,
            bridge_mat_tx,
            bridge_mat_rx,
            model_gen: 0,
            export_tx,
            export_rx,
            exporting_count: 0,
            ai_setup: crate::ai_setup::AiSetupState::default(),
            file_picker: crate::file_dialog::FilePicker::default(),
            toasts: Vec::new(),
            unread_log_alerts: 0,
            window_fitted: false,
            startup_scaled: false,
            startup_zoom: 1.0,
            monitor_px: None,
        };
        app.log(LogLevel::Info, "Unrealizer viewer ready".into());
        if crate::gpu_guard::is_fallback_session() {
            app.log(
                LogLevel::Warn,
                "The graphics driver stopped responding, so Unrealizer restarted using OpenGL. Help › Report a Problem… has the details.".into(),
            );
        }
        if app.last_crash.is_some() {
            app.log(
                LogLevel::Warn,
                "The previous session crashed. Use Help › Report a Problem… to review and share the details.".into(),
            );
        }
        if app.prefs.check_updates_on_startup {
            app.start_update_check(&cc.egui_ctx, false);
        }
        if let Some(p) = start
            .as_ref()
            .filter(|p| crate::script_editor::is_script_path(p))
        {
            app.workspace = Workspace::Script;
            app.script.open_start(&cc.egui_ctx, p);
            return app;
        }
        if let Some(p) = start.filter(|p| p.is_file()) {
            app.tree.reveal(&p);
            if loaders::is_recipe_file(&p) {
                let _ = app.open_recipe_file(&p);
            } else {
                app.request_load(&cc.egui_ctx, p, None);
            }
        }
        app
    }

    fn log(&mut self, level: LogLevel, text: String) {
        let at = self.started.elapsed().as_secs_f32();
        match level {
            LogLevel::Error => tracing::warn!("{text}"),
            _ => tracing::info!("{text}"),
        }
        if !self.prefs.show_output_log && matches!(level, LogLevel::Warn | LogLevel::Error) {
            self.unread_log_alerts = self.unread_log_alerts.saturating_add(1);
            self.push_toast(level, text.clone(), None);
        }
        self.log.push(LogLine {
            at,
            level,
            text,
            saved: None,
        });
    }

    /// Log a saved file, with its folder one double-click away and the next step.
    fn log_saved(&mut self, saved: crate::saved::Saved) {
        self.push_toast(LogLevel::Ok, saved.text.clone(), Some(saved.clone()));
        let at = self.started.elapsed().as_secs_f32();
        tracing::info!("{}", saved.text);
        self.log.push(LogLine {
            at,
            level: LogLevel::Ok,
            text: saved.text.clone(),
            saved: Some(saved),
        });
    }

    fn push_toast(&mut self, level: LogLevel, text: String, saved: Option<crate::saved::Saved>) {
        self.toasts.push(Toast {
            created_at: self.started.elapsed().as_secs_f32(),
            level,
            text,
            saved,
        });
        while self.toasts.len() > MAX_TOASTS {
            // Prefer evicting non-saved alerts so "Saved — Open folder" stays clickable.
            if let Some(idx) = self.toasts.iter().position(|t| t.saved.is_none()) {
                self.toasts.remove(idx);
            } else {
                self.toasts.remove(0);
            }
        }
    }

    /// Set a fixed interface scale (1.0 = 100%) and save it. Turns Auto off.
    pub fn set_ui_scale(&mut self, ctx: &egui::Context, scale: f32) {
        let clamped = scale.clamp(crate::prefs::MIN_UI_SCALE, crate::prefs::MAX_UI_SCALE);
        self.prefs.ui_scale = (clamped * 100.0).round() / 100.0;
        self.prefs.ui_scale_auto = false;
        if self.startup_scaled {
            ctx.set_zoom_factor(self.prefs.ui_scale);
        }
        self.prefs.save();
    }

    /// Let the screen pick the interface scale (see [`crate::prefs::auto_ui_scale`]).
    pub fn set_ui_scale_auto(&mut self, ctx: &egui::Context) {
        self.prefs.ui_scale_auto = true;
        self.prefs.save();
        if self.startup_scaled {
            ctx.set_zoom_factor(self.auto_ui_scale(ctx));
        }
    }

    /// The scale Auto would use on the current screen.
    pub(super) fn auto_ui_scale(&self, ctx: &egui::Context) -> f32 {
        let native = ctx.native_pixels_per_point().unwrap_or(1.0);
        crate::prefs::auto_ui_scale(native, self.monitor_px.map(|m| m.y))
    }

    /// Apply the saved scale once the monitor is known. egui reports the
    /// monitor in points at a scale that lags a frame behind, so its pixel
    /// height is read once, on the first frame, while the scale is still 1.
    fn apply_auto_ui_scale(&mut self, ctx: &egui::Context) {
        if !self.startup_scaled {
            let (native, monitor) = ctx.input(|i| {
                (
                    i.viewport().native_pixels_per_point,
                    i.viewport().monitor_size,
                )
            });
            if let (Some(native), Some(monitor)) = (native, monitor) {
                self.monitor_px = Some(monitor * native);
            } else if ctx.cumulative_frame_nr() < 3 {
                // Give the window a moment to report its monitor.
                return;
            }
            self.startup_scaled = true;
            let want = if self.prefs.ui_scale_auto {
                self.auto_ui_scale(ctx)
            } else {
                self.prefs.ui_scale
            };
            self.startup_zoom = want;
            ctx.set_zoom_factor(want);
        }
        self.fit_startup_window(ctx);
    }

    /// The window opens at 1440x900 screen pixels. At 200% that leaves room
    /// for only half the layout, so once the scale is in effect, grow the
    /// window to the same size in scaled points, kept inside the monitor.
    fn fit_startup_window(&mut self, ctx: &egui::Context) {
        if self.window_fitted || !self.startup_scaled {
            return;
        }
        // `set_zoom_factor` takes effect next frame, so use what was asked for.
        let zoom = self.startup_zoom;
        let (ppp, native) =
            ctx.input(|i| (i.pixels_per_point, i.viewport().native_pixels_per_point));
        let (Some(native), Some(monitor_px)) = (native, self.monitor_px) else {
            self.window_fitted = true;
            return;
        };
        if (zoom - 1.0).abs() < 0.005 {
            self.window_fitted = true;
            return;
        }
        // Wait until a frame is drawn at the new scale.
        if (ppp - native * zoom).abs() > 0.01 {
            return;
        }
        self.window_fitted = true;
        let monitor = monitor_px / (native * zoom);
        let size = egui::vec2(
            1440.0_f32.min(monitor.x * 0.92),
            900.0_f32.min(monitor.y * 0.88),
        );
        let min = egui::vec2(900.0_f32.min(size.x), 560.0_f32.min(size.y));
        ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(min));
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
    }

    pub(super) fn open_file_dialog(&mut self, ctx: &egui::Context) {
        let start = self.tree.root().map(Path::to_path_buf);
        self.file_picker.pick_file(
            ctx,
            crate::file_dialog::DialogKind::OpenFile,
            "Open Unreal Asset or Package",
            start.as_deref(),
            crate::file_dialog::UNREAL_ASSET_FILTERS,
        );
    }

    pub(super) fn open_folder_dialog(&mut self, ctx: &egui::Context) {
        let start = self.tree.root().map(Path::to_path_buf);
        self.file_picker.pick_folder(
            ctx,
            crate::file_dialog::DialogKind::OpenFolder,
            "Open Game or Asset Folder",
            start.as_deref(),
        );
    }

    fn open_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        if !path.exists() {
            let removed = self.prefs.recent_files.iter().any(|p| p == &path);
            if removed {
                self.prefs.recent_files.retain(|p| p != &path);
                self.prefs.save();
            }
            self.log(
                LogLevel::Warn,
                format!(
                    "Could not find {} — it may have been moved or disconnected",
                    path.display()
                ),
            );
            return;
        }
        if path.is_dir() {
            self.workspace = Workspace::Viewer;
            self.tree.set_root(path);
        } else if crate::script_editor::is_script_path(&path) {
            if let Some(parent) = path.parent() {
                self.tree.set_root(parent.to_path_buf());
            }
            self.workspace = Workspace::Script;
            self.script.open_path(ctx, &path);
            self.record_recent(&path);
        } else if loaders::is_recipe_file(&path) {
            if let Some(parent) = path.parent() {
                self.tree.set_root(parent.to_path_buf());
            }
            if self.open_recipe_file(&path).is_ok() {
                self.record_recent(&path);
            }
        } else if loaders::is_archive(&path) {
            self.workspace = Workspace::Viewer;
            self.tree.open_archive(&path);
            self.record_recent(&path);
        } else {
            if let Some(parent) = path.parent() {
                self.tree.set_root(parent.to_path_buf());
            }
            self.workspace = Workspace::Viewer;
            self.request_load(ctx, path, None);
        }
    }

    fn record_recent(&mut self, path: &Path) {
        let Some(path) = recent_path(path) else {
            return;
        };
        if self.prefs.recent_files.first() == Some(&path) {
            return;
        }
        self.prefs.push_recent(&path);
        self.prefs.save();
    }

    fn poll_file_picker(&mut self, ctx: &egui::Context) {
        let Some(outcome) = self.file_picker.poll() else {
            return;
        };
        match outcome {
            crate::file_dialog::DialogOutcome::Picked(kind, path) => match kind {
                crate::file_dialog::DialogKind::OpenFile => self.open_path(ctx, path),
                crate::file_dialog::DialogKind::OpenFolder => {
                    self.workspace = Workspace::Viewer;
                    self.tree.set_root(path);
                }
                crate::file_dialog::DialogKind::UsmapFile => {
                    self.usmap_path_input = path.display().to_string();
                    self.apply_ue45_settings();
                }
            },
            crate::file_dialog::DialogOutcome::Failed(err) => {
                self.log(LogLevel::Warn, err);
            }
        }
    }

    /// Load a file in the background; the viewport keeps running meanwhile.
    pub fn request_load(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        object: Option<PackageEntry>,
    ) {
        self.spawn_load(
            ctx,
            LoadRequest {
                path,
                object,
                archive_entry: None,
            },
        );
    }

    /// Load one `.uasset` or `.umap` from inside a `.pak`/`.utoc` archive in the background.
    pub fn request_load_archive(&mut self, ctx: &egui::Context, path: PathBuf, entry: String) {
        self.spawn_load(
            ctx,
            LoadRequest {
                path,
                object: None,
                archive_entry: Some(entry),
            },
        );
    }

    fn is_dirty_text_view(view: &ActiveView) -> bool {
        matches!(
            view,
            ActiveView::Text(txt) if txt.path.is_some() && txt.text != txt.saved
        )
    }

    fn has_dirty_text(&self) -> bool {
        Self::is_dirty_text_view(&self.active_view)
            || self
                .map_stash
                .as_ref()
                .is_some_and(|(_, view, _)| Self::is_dirty_text_view(view))
    }

    fn dirty_text_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if let ActiveView::Text(txt) = &self.active_view {
            if txt.path.is_some() && txt.text != txt.saved {
                names.push(txt.name.clone());
            }
        }
        if let Some((_, ActiveView::Text(txt), _)) = &self.map_stash {
            if txt.path.is_some() && txt.text != txt.saved {
                names.push(txt.name.clone());
            }
        }
        names
    }

    fn has_unsaved_edits(&self) -> bool {
        self.has_dirty_text() || self.script.has_dirty_buffers()
    }

    fn save_text_view(view: &mut ActiveView) -> Result<Option<PathBuf>, String> {
        let ActiveView::Text(txt) = view else {
            return Ok(None);
        };
        if txt.text == txt.saved {
            return Ok(None);
        }
        let Some(p) = txt.path.clone() else {
            return Ok(None);
        };
        match unrealizer_core::files::write_atomic(&p, txt.text.as_bytes()) {
            Ok(()) => {
                txt.saved = txt.text.clone();
                Ok(Some(p))
            }
            Err(e) => Err(format!("Save failed: {e}")),
        }
    }

    fn save_dirty_text(&mut self) -> bool {
        let mut ok = true;
        match Self::save_text_view(&mut self.active_view) {
            Ok(Some(p)) => self.log(LogLevel::Ok, format!("Saved {}", p.display())),
            Ok(None) => {}
            Err(e) => {
                self.log(LogLevel::Error, e);
                ok = false;
            }
        }
        if let Some((_, view, _)) = &mut self.map_stash {
            match Self::save_text_view(view) {
                Ok(Some(p)) => self.log(LogLevel::Ok, format!("Saved {}", p.display())),
                Ok(None) => {}
                Err(e) => {
                    self.log(LogLevel::Error, e);
                    ok = false;
                }
            }
        }
        ok
    }

    /// If dirty text is currently stashed behind the Map Builder, bring it
    /// back into `active_view` so the Save/Discard toolbar prompt is visible.
    fn reveal_dirty_text_if_stashed(&mut self) {
        if !Self::is_dirty_text_view(&self.active_view)
            && self
                .map_stash
                .as_ref()
                .is_some_and(|(_, view, _)| Self::is_dirty_text_view(view))
        {
            self.right_tab = RightTab::Details;
            self.restore_after_map();
        }
    }

    fn defer_dirty_text(&mut self, action: PendingTextAction) {
        let was_map = self.map_shown;
        self.workspace = Workspace::Viewer;
        self.reveal_dirty_text_if_stashed();
        if was_map && !self.map_shown && matches!(action, PendingTextAction::ApplyMaterial { .. }) {
            self.pending_load = None;
            self.log(
                LogLevel::Warn,
                "Map closed to show unsaved edits. Save or discard, then apply again.".into(),
            );
            return;
        }
        self.pending_load = Some(action);
        self.log(
            LogLevel::Warn,
            "Unsaved edits in text view — Save or Discard in the toolbar first".into(),
        );
    }

    fn invalidate_loads(&mut self) {
        self.load_gen = self.load_gen.wrapping_add(1);
        self.loading = None;
    }

    pub(super) fn clear_viewport(&mut self) {
        if self.has_dirty_text() {
            self.defer_dirty_text(PendingTextAction::ClearViewport);
            return;
        }
        self.pending_load = None;
        self.open_with = None;
        self.autoplay = None;
        self.invalidate_loads();
        self.print.invalidate_preview();
        self.stashed_scene = None;
        self.active_view.stop_audio();
        self.active_view = ActiveView::Mesh;
        self.leave_map_view();
        self.scene.clear();
        self.selected = None;
        self.model_source = None;
        self.shown_mix = None;
        self.reset_material_state_from_scene();
    }

    fn spawn_load(&mut self, ctx: &egui::Context, request: LoadRequest) {
        if self.has_dirty_text() {
            self.defer_dirty_text(PendingTextAction::Load(request));
            return;
        }
        self.pending_load = None;
        if self.loading.as_ref() == Some(&request) {
            return;
        }
        self.invalidate_loads();
        if self.autoplay.as_ref() != Some(&request) {
            self.autoplay = None;
        }
        let load_gen = self.load_gen;
        self.selected = Some(request.clone());
        self.loading = Some(request.clone());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let t = Instant::now();
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                match &request.archive_entry {
                    Some(entry) => loaders::load_asset_from_archive(&request.path, entry),
                    None => loaders::load_asset(&request.path, request.object.as_ref()),
                }
            })) {
                Ok(r) => r,
                Err(_) => Err(anyhow::anyhow!("internal loader panic while opening asset")),
            };
            // Texture mip chains are built here rather than on the UI
            // thread at the first draw.
            if let Ok(LoadedAsset::Mesh(mesh)) = &result {
                crate::render::prepare_textures(mesh);
            }
            let _ = tx.send((load_gen, request, result, t.elapsed().as_secs_f32()));
            ctx.request_repaint();
        });
    }

    fn poll_loads(&mut self, ctx: &egui::Context) {
        while let Ok((load_gen, request, result, secs)) = self.rx.try_recv() {
            if load_gen != self.load_gen {
                continue;
            }
            if self.loading.as_ref() == Some(&request) {
                self.loading = None;
            }
            if self.selected.as_ref() != Some(&request) || self.has_dirty_text() {
                continue;
            }
            let label = match (&request.archive_entry, &request.object) {
                (Some(e), _) => format!("{} › {e}", file_name(&request.path)),
                (None, Some(o)) => format!("{} › {}", file_name(&request.path), o.name),
                (None, None) => file_name(&request.path),
            };
            let autoplay = self.autoplay.take_if(|req| req == &request).is_some();
            match result {
                Ok(LoadedAsset::Mesh(mesh)) => {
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
                    if let Some((req, with)) = self.open_with.take() {
                        if req == request {
                            self.apply_open_with(ctx, with);
                        }
                    } else {
                        self.record_recent(&request.path);
                    }
                }
                Ok(LoadedAsset::Texture(tex)) => {
                    self.active_view.stop_audio();
                    self.exit_print_preview_for_non_mesh();
                    self.workspace = Workspace::Viewer;
                    self.record_recent(&request.path);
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
                    self.active_view =
                        ActiveView::Texture(TextureViewState::new(tex, Some(request)));
                }
                Ok(LoadedAsset::Audio(audio)) => {
                    self.active_view.stop_audio();
                    self.exit_print_preview_for_non_mesh();
                    self.workspace = Workspace::Viewer;
                    self.record_recent(&request.path);
                    self.log(
                        LogLevel::Ok,
                        format!(
                            "Opened audio {label}: {} ({} bytes, {:.0} ms)",
                            audio.format,
                            audio.bytes.len(),
                            secs * 1000.0
                        ),
                    );
                    let mut view = AudioViewState::new(audio);
                    if autoplay {
                        if let Err(e) = view.play() {
                            self.log(LogLevel::Warn, e);
                        }
                    }
                    self.active_view = ActiveView::Audio(view);
                }
                Ok(LoadedAsset::Text(text)) => {
                    self.active_view.stop_audio();
                    self.exit_print_preview_for_non_mesh();
                    self.workspace = Workspace::Viewer;
                    self.record_recent(&request.path);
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
                Ok(LoadedAsset::Script { path, class }) => {
                    self.active_view.stop_audio();
                    self.exit_print_preview_for_non_mesh();
                    self.workspace = Workspace::Script;
                    self.script.open_package_class(ctx, &path, class);
                    self.log(
                        LogLevel::Ok,
                        format!("Opened {label} in UnrealScript editor"),
                    );
                }
                Err(e) => self.log(LogLevel::Error, format!("{label}: {e:#}")),
            }
        }
    }

    fn poll_exports(&mut self) {
        while let Ok(outcome) = self.export_rx.try_recv() {
            self.exporting_count = self.exporting_count.saturating_sub(1);
            match outcome {
                Ok(saved) => self.log_saved(saved),
                Err(e) => self.log(LogLevel::Error, e),
            }
        }
    }

    pub(super) fn export_current_scene(&mut self, ctx: &egui::Context) {
        if self.exporting_count > 0 {
            self.log(LogLevel::Info, "An export is already in progress…".into());
            return;
        }
        let Some(first) = self
            .scene
            .models()
            .iter()
            .find(|m| m.visible && !m.backdrop && !m.mesh.positions.is_empty())
        else {
            self.log(
                LogLevel::Warn,
                "Nothing visible in the viewport to export".into(),
            );
            return;
        };
        let stem = unrealizer_core::export::gltf::sanitize_file_stem(&first.mesh.name, "model");
        let exports = crate::prefs::user_output_dir("exports");
        let dest_dir = match crate::export::reserve_export_folder(&exports, &stem) {
            Ok(dir) => dir,
            Err(e) => {
                self.log(
                    LogLevel::Error,
                    format!("Export glTF failed: {}: {e}", exports.display()),
                );
                return;
            }
        };
        let scene = self.scene.clone();
        let tx = self.export_tx.clone();
        let ctx = ctx.clone();
        self.exporting_count += 1;
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::export::export_scene_gltf(&scene, &dest_dir, Some(&stem))
                    .map(|summary| {
                        crate::saved::Saved::new(
                            format!(
                                "Exported {stem} ({} tris, {} textures) to {}",
                                summary.triangle_count,
                                summary.texture_count,
                                summary.gltf_path.display()
                            ),
                            summary.gltf_path,
                        )
                        .next(crate::saved::NEXT_GLTF)
                    })
                    .map_err(|e| format!("Export glTF failed: {e:#}"))
            })) {
                Ok(r) => r,
                Err(_) => Err("Export glTF panicked internally".into()),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    fn start_quick_export(
        &mut self,
        ctx: &egui::Context,
        path: PathBuf,
        object: Option<PackageEntry>,
        archive_entry: Option<String>,
    ) {
        let exports_root = crate::prefs::user_output_dir("exports");
        let label = match (&archive_entry, &object) {
            (Some(e), _) => format!("{} › {e}", file_name(&path)),
            (None, Some(o)) => format!("{} › {}", file_name(&path), o.name),
            (None, None) => file_name(&path),
        };
        let tx = self.export_tx.clone();
        let ctx = ctx.clone();
        self.exporting_count += 1;
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::export::quick_export_asset(
                    &path,
                    object.as_ref(),
                    archive_entry.as_deref(),
                    &exports_root,
                )
                .map_err(|e| format!("Quick export {label}: {e:#}"))
            })) {
                Ok(r) => r,
                Err(_) => Err(format!("Quick export {label}: internal worker panic")),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    pub(super) fn open_recipe_file(&mut self, path: &Path) -> Result<String, String> {
        if self.has_dirty_text() {
            self.defer_dirty_text(PendingTextAction::OpenRecipe(path.to_path_buf()));
            return Err(
                "Unsaved edits in text view — Save or Discard in the toolbar first".to_string(),
            );
        }
        self.pending_load = None;
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                let msg = format!("Read {} failed: {e}", path.display());
                self.log(LogLevel::Error, msg.clone());
                return Err(msg);
            }
        };
        let parsed = match unrealizer_core::recipe_file::RecipeFile::parse(&text) {
            Ok(p) => p,
            Err(e) => {
                let msg = format!("Recipe parse failed: {e:#}");
                self.log(LogLevel::Error, msg.clone());
                return Err(msg);
            }
        };
        let target = crate::builder::path_target_key(path);
        let mut events = Vec::new();
        let free = match parsed.kind {
            unrealizer_core::recipe_file::RecipeKind::Character => {
                self.builder.may_replace(&target, &mut events)
            }
            unrealizer_core::recipe_file::RecipeKind::Weapon => {
                self.weapon_builder.may_replace(&target, &mut events)
            }
        };
        if !free {
            self.handle_builder_events(None, events);
            return Err("There are unsaved changes. Load again to drop them.".into());
        }
        // Only now: a recipe that cannot be read leaves a running load alone.
        self.invalidate_loads();
        self.open_with = None;
        self.autoplay = None;
        self.active_view.stop_audio();
        self.print.invalidate_preview();
        self.stashed_scene = None;
        self.workspace = Workspace::Viewer;
        self.active_view = ActiveView::Mesh;
        self.selected = Some(LoadRequest {
            path: path.to_path_buf(),
            object: None,
            archive_entry: None,
        });
        match parsed.kind {
            unrealizer_core::recipe_file::RecipeKind::Character => {
                self.right_tab = RightTab::Builder;
                self.builder.open_recipe_file(path, &mut events);
            }
            unrealizer_core::recipe_file::RecipeKind::Weapon => {
                self.right_tab = RightTab::Weapons;
                self.weapon_builder.open_recipe_file(path, &mut events);
            }
        }
        let err = events.iter().find_map(|ev| match ev {
            BuilderEvent::Error(e) => Some(e.clone()),
            _ => None,
        });
        let ok_msg = events.iter().find_map(|ev| match ev {
            BuilderEvent::Info(m) => Some(m.clone()),
            _ => None,
        });
        self.handle_builder_events(None, events);
        match err {
            Some(e) => Err(e),
            None => Ok(ok_msg.unwrap_or_else(|| format!("Opened {}", file_name(path)))),
        }
    }

    /// Hand the asset that just loaded to the tool picked from the
    /// Content Browser's right-click menu.
    fn apply_open_with(&mut self, ctx: &egui::Context, with: OpenWith) {
        match with {
            OpenWith::Photo => {
                // Frame now: Photo Mode starts from the current camera, and
                // the viewport would only frame the new asset next frame.
                self.viewport.frame_scene(&self.scene);
                self.right_tab = RightTab::Photo;
            }
            OpenWith::Print => self.open_print(ctx),
            OpenWith::CharacterBuilder => {
                self.right_tab = RightTab::Builder;
                if let Some(sel) = self.selected.clone() {
                    let asset = sel.object.as_ref().map(|o| o.name.as_str());
                    let event = match self.builder.add_from_browser(&sel.path, asset) {
                        Ok(note) => BuilderEvent::Info(note),
                        Err(e) => BuilderEvent::Error(format!("Character Builder: {e:#}")),
                    };
                    self.handle_builder_events(Some(ctx), vec![event]);
                }
            }
            OpenWith::WeaponBuilder => {
                self.right_tab = RightTab::Weapons;
                if let Some(sel) = self.selected.clone() {
                    let event = match self
                        .weapon_builder
                        .add_from_browser(&sel.path, sel.object.as_ref())
                    {
                        Ok(note) => BuilderEvent::Info(note),
                        Err(e) => BuilderEvent::Error(format!("Weapon Builder: {e:#}")),
                    };
                    self.handle_builder_events(Some(ctx), vec![event]);
                }
            }
            OpenWith::MapBuilder => {
                self.right_tab = RightTab::Map;
                if let Some(sel) = self.selected.clone() {
                    let object = sel.object.as_ref().map(|o| o.name.as_str());
                    match self.map_builder.add_from_browser(&sel.path, object) {
                        Ok(note) => self.log(LogLevel::Ok, note),
                        Err(e) => self.log(LogLevel::Error, e),
                    }
                }
                self.map_builder.refresh();
            }
        }
    }

    fn set_update_status(&mut self, text: String) {
        self.update_status = Some((text, self.started.elapsed().as_secs_f32()));
    }

    /// Start a background release check. Startup checks stay quiet on failure.
    fn start_update_check(&mut self, ctx: &egui::Context, manual: bool) {
        if self.update_rx.is_some() {
            self.update_manual |= manual;
            if manual {
                self.set_update_status("Already checking for updates…".into());
            }
            return;
        }
        self.update_manual = manual;
        if manual {
            self.set_update_status("Checking for updates…".into());
        }
        self.update_rx = Some(updater::spawn_update_check(
            env!("CARGO_PKG_VERSION"),
            ctx.clone(),
        ));
    }

    fn poll_update(&mut self) {
        let Some(rx) = &self.update_rx else {
            return;
        };
        let outcome = match rx.try_recv() {
            Ok(o) => o,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.update_rx = None;
                return;
            }
        };
        self.update_rx = None;
        let manual = self.update_manual;
        match outcome {
            UpdateCheckOutcome::Available(rel) => {
                let v = rel.display_version();
                self.log(
                    LogLevel::Ok,
                    format!(
                        "Update available: {v} (click ⬆ in the menu bar to open the download page)"
                    ),
                );
                if manual {
                    self.set_update_status(format!("Update available: {v}"));
                }
                self.update_dismissed = false;
                self.update_available = Some(rel);
            }
            UpdateCheckOutcome::UpToDate { current } => {
                if manual {
                    self.log(
                        LogLevel::Info,
                        format!("Unrealizer v{current} is up to date"),
                    );
                    self.set_update_status("Up to date".into());
                }
            }
            UpdateCheckOutcome::Failed(err) => {
                if manual {
                    self.log(LogLevel::Warn, format!("Update check failed: {err}"));
                    self.set_update_status("Update check failed".into());
                } else {
                    tracing::debug!("startup update check failed: {err}");
                }
            }
        }
    }

    fn recent_log_lines(&self) -> Vec<String> {
        let start = self.log.len().saturating_sub(diagnostics::REPORT_LOG_LINES);
        self.log[start..]
            .iter()
            .map(|l| format!("[{:>7.2}] {}: {}", l.at, l.level.tag(), l.text))
            .collect()
    }

    /// Point the UnrealScript workspace at the game of the open package.
    fn script_follow_selection(&mut self) {
        use unrealizer_core::games::Game;
        let Some(sel) = &self.selected else {
            return;
        };
        let game = match loaders::file_family(&sel.path) {
            "UT99" => Game::Ut99,
            "UT2004" | "UT2004 / UC2" => Game::Ut2004,
            "UT3" => Game::Ut3,
            _ => return,
        };
        self.script.follow_game(game);
    }

    /// What the viewer is showing, for the bug report (no pixel or mesh data).
    fn asset_snapshot(&self, probe: Option<String>) -> Option<AssetSnapshot> {
        let sel = self.selected.as_ref()?;
        let mut snap = AssetSnapshot::default().with_path(&sel.path);
        snap.export = sel
            .object
            .as_ref()
            .map(|o| format!("{} ({})", o.name, o.class));
        snap.archive_entry = sel.archive_entry.clone();
        snap.package_summary = probe;
        snap.view = match &self.active_view {
            ActiveView::Mesh => {
                let meshes: Vec<MeshSummary> = self
                    .scene
                    .models()
                    .iter()
                    .take(4)
                    .map(|m| MeshSummary {
                        name: m.mesh.name.clone(),
                        vertices: m.mesh.positions.len(),
                        triangles: m.mesh.triangle_count(),
                        bones: m.mesh.bones.len(),
                        materials: m
                            .mesh
                            .materials
                            .iter()
                            .take(16)
                            .map(|mat| MaterialSummary {
                                name: mat.name.clone(),
                                blend_mode: format!("{:?}", mat.blend_mode),
                                alpha_cutoff: mat.alpha_cutoff,
                                masked: mat.masked,
                                unlit: mat.unlit,
                                texture_dims: mat.texture.as_ref().map(|t| (t.width, t.height)),
                            })
                            .collect(),
                    })
                    .collect();
                if meshes.is_empty() {
                    ViewDetails::None
                } else {
                    ViewDetails::Mesh(meshes)
                }
            }
            ActiveView::Texture(tv) => ViewDetails::Texture {
                name: tv.tex.name.clone(),
                width: tv.tex.width,
                height: tv.tex.height,
                format: tv.tex.format.clone(),
                mips: tv.tex.mips.len(),
                channel: tv.channel.label().to_string(),
                shader_summary: tv.tex.shader_summary.clone(),
            },
            ActiveView::Audio(av) => ViewDetails::Audio {
                name: av.audio.name.clone(),
                format: av.audio.format.clone(),
                bytes: av.audio.bytes.len(),
                sample_rate: av.audio.sample_rate,
                channels: av.audio.channels,
                duration_secs: av.audio.duration_secs,
            },
            ActiveView::Text(t) => ViewDetails::Text {
                name: t.name.clone(),
                language: t.language.clone(),
                lines: t.text.lines().count(),
                bytes: t.text.len(),
            },
        };
        let ver = self.ue_version_input.trim();
        snap.ue_version_override = (!ver.is_empty()).then(|| ver.to_string());
        let usmap = self.usmap_path_input.trim();
        snap.usmap = Path::new(usmap)
            .file_name()
            .filter(|_| !usmap.is_empty())
            .map(|n| n.to_string_lossy().into_owned());
        snap.aes_key_set = !self.aes_key_input.trim().is_empty() || loaders::aes_key().is_some();
        Some(snap)
    }

    fn rebuild_report(&mut self) {
        let input = BugReportInput {
            version: env!("CARGO_PKG_VERSION").to_string(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            gpu: self.gpu_adapter.clone(),
            game: self.report.game.clone(),
            summary: self.report.summary.clone(),
            snapshot: self.asset_snapshot(self.report.probe.clone()),
            crash: if self.report.include_crash {
                self.last_crash.clone()
            } else {
                None
            },
            log_lines: self.recent_log_lines(),
        };
        self.report.bundle = Some(diagnostics::build_bug_report(&input));
    }

    /// Open the report window. This is the only place the disk is probed.
    fn open_report(&mut self) {
        self.report.open = true;
        self.report.include_crash = self.last_crash.is_some();
        self.report.copied_at = None;
        self.report.probe = self
            .selected
            .as_ref()
            .filter(|s| s.archive_entry.is_none())
            .and_then(|s| diagnostics::probe_package_summary(&s.path));
        self.rebuild_report();
    }

    fn open_logs_folder(&mut self) {
        match diagnostics::log_dir() {
            Some(dir) => {
                if let Err(e) = diagnostics::open_folder(&dir) {
                    self.log(LogLevel::Error, format!("Open logs folder: {e}"));
                }
            }
            None => self.log(
                LogLevel::Warn,
                "No log folder is available on this system".into(),
            ),
        }
    }

    fn report_window(&mut self, ctx: &egui::Context) {
        if !self.report.open {
            return;
        }
        // Esc closes it like its ×, unless a text field or menu has it.
        let mut open = !(ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && ctx.memory(|m| m.focused().is_none())
            && !egui::Popup::is_any_open(ctx));
        let mut rebuild = false;
        let mut close = false;
        let mut clear_crash = false;
        let mut open_logs = false;
        let mut copy: Option<(String, Option<String>)> = None;
        let has_crash = self.last_crash.is_some();
        let bundle = self.report.bundle.clone();
        egui::Window::new("Report a Problem")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            // Open in the middle, clear of the menu bar.
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .default_width(640.0)
            .default_height(580.0)
            .show(ctx, |ui| {
                ui.label(
                    "Nothing is sent automatically. Review every line below before sharing, \
                     and never attach copyrighted game files.",
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("Game & platform:");
                    rebuild |= ui
                        .add(
                            egui::TextEdit::singleline(&mut self.report.game)
                                .hint_text("e.g. UT2004 PC")
                                .desired_width(f32::INFINITY),
                        )
                        .changed();
                });
                ui.label("What happened (optional):");
                rebuild |= ui
                    .add(
                        egui::TextEdit::multiline(&mut self.report.summary)
                            .desired_rows(2)
                            .desired_width(f32::INFINITY),
                    )
                    .changed();
                if has_crash {
                    ui.horizontal(|ui| {
                        rebuild |= ui
                            .checkbox(&mut self.report.include_crash, "Include previous crash log")
                            .changed();
                        if ui.button("Clear crash notice").clicked() {
                            clear_crash = true;
                        }
                    });
                }
                ui.separator();
                ui.label(RichText::new("Report preview (read-only)").color(theme::text_dim()));
                let preview_h = (ui.available_height() - 40.0).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(preview_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut text = bundle.as_ref().map_or("", |b| b.markdown.as_str());
                        ui.add(
                            egui::TextEdit::multiline(&mut text)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY),
                        );
                    });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if let Some(b) = &bundle {
                        if ui
                            .button("Open GitHub Issue")
                            .on_hover_text("Copies the full report, then opens a pre-filled issue")
                            .clicked()
                        {
                            copy = Some((b.markdown.clone(), Some(b.github_url.clone())));
                        }
                        if ui.button("Copy for ModDB / Discord").clicked() {
                            copy = Some((b.markdown.clone(), None));
                        }
                    }
                    if ui.button("Open Logs Folder").clicked() {
                        open_logs = true;
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                    if self
                        .report
                        .copied_at
                        .is_some_and(|t| t.elapsed().as_secs_f32() < 3.0)
                    {
                        ui.label(RichText::new("Copied!").color(theme::ok()));
                    }
                });
            });
        if let Some((text, url)) = copy {
            ctx.copy_text(text);
            if let Some(url) = url {
                ctx.open_url(egui::OpenUrl::new_tab(url));
            }
            self.report.copied_at = Some(Instant::now());
            ctx.request_repaint_after(std::time::Duration::from_millis(3100));
        }
        if clear_crash {
            diagnostics::clear_last_crash();
            self.last_crash = None;
            self.report.include_crash = false;
            rebuild = true;
        }
        if open_logs {
            self.open_logs_folder();
        }
        if rebuild {
            self.rebuild_report();
        }
        if close || !open {
            self.report.open = false;
        }
    }

    pub(super) fn open_ai_setup(&mut self) {
        self.ai_setup.open = true;
        self.ai_setup.copied_at = None;
    }

    fn ai_setup_window(&mut self, ctx: &egui::Context) {
        if !self.ai_setup.open {
            return;
        }
        let mut open = !(ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && ctx.memory(|m| m.focused().is_none())
            && !egui::Popup::is_any_open(ctx));
        let mut close = false;
        let mut copy_text: Option<String> = None;
        let mut open_folder: Option<PathBuf> = None;

        let command = crate::ai_setup::cli_command_path();
        let snippet = crate::ai_setup::build_snippet(
            self.ai_setup.client,
            &command,
            &self.ai_setup.output_dir,
            self.ai_setup.allow_install,
            self.ai_setup.allow_write_anywhere,
        );
        let config_path = self.ai_setup.client.config_path();
        let config_hint = self.ai_setup.client.config_hint();

        egui::Window::new("AI Assistant Setup")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .default_width(600.0)
            .default_height(460.0)
            .show(ctx, |ui| {
                ui.label(
                    "Connect Unrealizer to an AI assistant over MCP so it can inspect packages, \
                     mix characters or weapons, render PNGs, and drive this 3D viewer.",
                );
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Assistant:");
                    for client in crate::ai_setup::AiClient::ALL {
                        if ui
                            .selectable_label(self.ai_setup.client == client, client.label())
                            .clicked()
                        {
                            self.ai_setup.client = client;
                            self.ai_setup.copied_at = None;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Output folder:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.ai_setup.output_dir)
                            .desired_width(f32::INFINITY),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(
                        &mut self.ai_setup.allow_install,
                        "Allow installing mixes into game folders",
                    );
                    ui.checkbox(
                        &mut self.ai_setup.allow_write_anywhere,
                        "Allow saving outside output folder",
                    )
                    .on_hover_text("Disables the output-folder sandbox for MCP writes");
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Config location:").color(theme::text_dim()));
                    ui.add(
                        egui::Label::new(RichText::new(&config_hint).monospace().size(11.0)).wrap(),
                    );
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Config to paste (or command to run)").color(theme::text_dim()),
                );
                let preview_h = (ui.available_height() - 40.0).max(120.0);
                egui::ScrollArea::vertical()
                    .max_height(preview_h)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let mut ro = snippet.as_str();
                        ui.add(
                            egui::TextEdit::multiline(&mut ro)
                                .font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY),
                        );
                    });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("📋 Copy config").clicked() {
                        copy_text = Some(snippet.clone());
                    }
                    if let Some(dir) = config_path.as_ref().and_then(|p| p.parent()) {
                        let btn_label = if dir.is_dir() {
                            "📂 Open config folder"
                        } else {
                            "📂 Create & open folder"
                        };
                        if ui
                            .button(btn_label)
                            .on_hover_text(
                                "Create or open the folder holding this assistant's config file",
                            )
                            .clicked()
                        {
                            open_folder = Some(dir.to_path_buf());
                        }
                    }
                    if ui.button("Close").clicked() {
                        close = true;
                    }
                    if self
                        .ai_setup
                        .copied_at
                        .is_some_and(|t| t.elapsed().as_secs_f32() < 3.0)
                    {
                        ui.label(RichText::new("Copied!").color(theme::ok()));
                    }
                });
            });

        if let Some(text) = copy_text {
            ctx.copy_text(text);
            self.ai_setup.copied_at = Some(Instant::now());
            ctx.request_repaint_after(std::time::Duration::from_millis(3100));
        }
        if let Some(dir) = open_folder {
            if let Err(e) = std::fs::create_dir_all(&dir)
                .map_err(|e| format!("create folder {}: {e}", dir.display()))
                .and_then(|()| diagnostics::open_folder(&dir))
            {
                self.log(LogLevel::Warn, e);
            }
        }
        if close || !open {
            self.ai_setup.open = false;
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("menu")
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_deep())
                    .inner_margin(egui::Margin::symmetric(8, 4)),
            )
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.label(
                        RichText::new("⚡ UNREALIZER")
                            .strong()
                            .color(theme::text_bright()),
                    );
                    ui.add_space(12.0);
                    ui.selectable_value(&mut self.workspace, Workspace::Viewer, "👁 Viewer");
                    if ui
                        .selectable_value(&mut self.workspace, Workspace::Script, "📜 UnrealScript")
                        .clicked()
                    {
                        self.script_follow_selection();
                    }
                    ui.add_space(12.0);
                    ui.menu_button("File", |ui| {
                        for a in [Action::OpenFile, Action::OpenFolder] {
                            self.action_menu_item(ui, a);
                        }
                        let recent_snapshot = self.prefs.recent_files.clone();
                        let mut open_recent: Option<PathBuf> = None;
                        let mut clear_recent = false;
                        ui.menu_button("Recent Files", |ui| {
                            if recent_snapshot.is_empty() {
                                ui.label(
                                    RichText::new("No recent files yet").color(theme::text_dim()),
                                );
                            } else {
                                for p in &recent_snapshot {
                                    let label = file_name(p);
                                    if ui
                                        .button(label)
                                        .on_hover_text(p.display().to_string())
                                        .clicked()
                                    {
                                        open_recent = Some(p.clone());
                                        ui.close();
                                    }
                                }
                                ui.separator();
                                if ui.button("Clear Recent Files").clicked() {
                                    clear_recent = true;
                                    ui.close();
                                }
                            }
                        });
                        if let Some(p) = open_recent {
                            let ctx = ui.ctx().clone();
                            self.open_path(&ctx, p);
                        }
                        if clear_recent {
                            self.prefs.clear_recent();
                            self.prefs.save();
                        }
                        ui.separator();
                        for a in [Action::ExportGltf, Action::Print3d, Action::ClearViewport] {
                            self.action_menu_item(ui, a);
                        }
                        ui.separator();
                        self.action_menu_item(ui, Action::Quit);
                    });
                    self.action_menu(ui, "Edit");
                    self.action_menu(ui, "Tools");
                    let mut view_update = crate::prefs::LookUpdate::default();
                    let active_theme = self.prefs.theme;
                    let mut picked_scale: Option<f32> = None;
                    let mut picked_auto = false;
                    crate::viewport::form_menu(ui, "View", |ui| {
                        scrollable_menu_body(ui, |ui| {
                            for a in [Action::FrameAsset, Action::ResetCamera] {
                                self.action_menu_item(ui, a);
                            }
                            ui.separator();
                            ui.menu_button("Shading", |ui| {
                                scrollable_menu_body(ui, |ui| {
                                    for mode in crate::render::ViewMode::ALL {
                                        self.action_menu_item(ui, Action::Shading(mode));
                                    }
                                });
                            });
                            ui.menu_button("Backdrop", |ui| {
                                scrollable_menu_body(ui, |ui| {
                                    for preset in crate::render::BackdropPreset::ALL {
                                        self.action_menu_item(ui, Action::Backdrop(preset));
                                    }
                                    ui.separator();
                                    let sub = self.prefs.draw_custom_backdrop_picker(ui);
                                    view_update.changed |= sub.changed;
                                    view_update.commit |= sub.commit;
                                });
                            });
                            ui.menu_button("Model Lighting", |ui| {
                                ui.set_min_width(220.0);
                                scrollable_menu_body(ui, |ui| {
                                    let sub =
                                        self.prefs.draw_lighting_controls(ui, active_theme, false);
                                    view_update.changed |= sub.changed;
                                    view_update.commit |= sub.commit;
                                });
                            });
                            ui.separator();
                            let now = ui.ctx().zoom_factor();
                            let title = if self.prefs.ui_scale_auto {
                                format!("UI Scale (Auto, {:.0}%)", now * 100.0)
                            } else {
                                format!("UI Scale ({:.0}%)", now * 100.0)
                            };
                            ui.menu_button(title, |ui| {
                                scrollable_menu_body(ui, |ui| {
                                    let auto_pct = self.auto_ui_scale(ui.ctx()) * 100.0;
                                    if ui
                                        .selectable_label(
                                            self.prefs.ui_scale_auto,
                                            format!("Auto ({auto_pct:.0}%)"),
                                        )
                                        .on_hover_text(
                                            "Match the screen: larger on 1440p and 4K monitors \
                                             when the system doesn't scale apps itself",
                                        )
                                        .clicked()
                                    {
                                        picked_auto = true;
                                        ui.close_kind(egui::UiKind::Menu);
                                    }
                                    ui.separator();
                                    for &scale in crate::prefs::UI_SCALE_PRESETS {
                                        let active = !self.prefs.ui_scale_auto
                                            && (self.prefs.ui_scale - scale).abs() < 0.005;
                                        let label = format!("{:.0}%", scale * 100.0);
                                        if ui.selectable_label(active, label).clicked() {
                                            picked_scale = Some(scale);
                                            ui.close_kind(egui::UiKind::Menu);
                                        }
                                    }
                                    ui.separator();
                                    for a in [Action::ZoomIn, Action::ZoomOut, Action::ZoomReset] {
                                        self.action_menu_item(ui, a);
                                    }
                                });
                            });
                            ui.separator();
                            for a in [
                                Action::ToggleGrid,
                                Action::ToggleSkeleton,
                                Action::ToggleOutputLog,
                            ] {
                                self.action_menu_item(ui, a);
                            }
                        });
                    });
                    if let Some(scale) = picked_scale {
                        let ctx = ui.ctx().clone();
                        self.set_ui_scale(&ctx, scale);
                    }
                    if picked_auto {
                        let ctx = ui.ctx().clone();
                        self.set_ui_scale_auto(&ctx);
                    }
                    if view_update.changed {
                        self.prefs.apply_to_options(&mut self.viewport.options);
                    }
                    if view_update.commit {
                        self.prefs.save();
                    }
                    ui.menu_button("Theme", |ui| {
                        ui.label(RichText::new("Interface theme").color(theme::text_dim()));
                        for kind in theme::ThemeKind::ALL {
                            self.action_menu_item(ui, Action::Theme(kind));
                        }
                    });
                    let mut apply_ue45 = false;
                    crate::viewport::form_menu(ui, "UE4/5", |ui| {
                        ui.label(
                            RichText::new("Unversioned package settings").color(theme::text_dim()),
                        );
                        ui.horizontal(|ui| {
                            ui.label("Version:");
                            if ui.button("Auto").clicked() {
                                self.ue_version_input.clear();
                                apply_ue45 = true;
                                ui.close_kind(egui::UiKind::Menu);
                            }
                            for preset in ["ut4", "4.18", "4.22", "4.27", "5.1", "5.4"] {
                                if ui.button(preset).clicked() {
                                    self.ue_version_input = preset.to_string();
                                    apply_ue45 = true;
                                    ui.close_kind(egui::UiKind::Menu);
                                }
                            }
                        });
                        // Enter in any box applies, like the Apply button.
                        let mut entered = false;
                        let mut submit = |r: egui::Response, ui: &egui::Ui| {
                            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                entered = true;
                            }
                        };
                        ui.horizontal(|ui| {
                            let l = ui.label("Custom:");
                            let r = ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.ue_version_input)
                                        .desired_width(140.0)
                                        .hint_text("e.g. 4.18, 5.1, ut4"),
                                )
                                .labelled_by(l.id);
                            submit(r, ui);
                        });
                        ui.horizontal(|ui| {
                            let l = ui.label("AES key:");
                            let r = ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.aes_key_input)
                                        .desired_width(240.0)
                                        .hint_text("hex or base64 (optional)"),
                                )
                                .labelled_by(l.id);
                            submit(r, ui);
                        });
                        ui.horizontal(|ui| {
                            let l = ui.label(".usmap:");
                            let r = ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.usmap_path_input)
                                        .desired_width(210.0)
                                        .hint_text("path/to/mappings.usmap (optional)"),
                                )
                                .labelled_by(l.id);
                            submit(r, ui);
                            if ui
                                .add_enabled(!self.file_picker.is_busy(), egui::Button::new("📂"))
                                .on_hover_text("Browse for a .usmap mappings file")
                                .clicked()
                            {
                                let ctx = ui.ctx().clone();
                                let start =
                                    crate::file_dialog::existing_dir_hint(&self.usmap_path_input);
                                self.file_picker.pick_file(
                                    &ctx,
                                    crate::file_dialog::DialogKind::UsmapFile,
                                    "Select UE4/UE5 .usmap Mappings File",
                                    start.as_deref(),
                                    crate::file_dialog::USMAP_FILTERS,
                                );
                                ui.close_kind(egui::UiKind::Menu);
                            }
                        });
                        if ui.button("Apply").clicked() || entered {
                            apply_ue45 = true;
                            ui.close_kind(egui::UiKind::Menu);
                        }
                    });
                    if apply_ue45 {
                        self.apply_ue45_settings();
                    }
                    ui.menu_button("Help", |ui| {
                        for a in [
                            Action::SearchActions,
                            Action::OpenDocs,
                            Action::AiSetup,
                            Action::ReportProblem,
                            Action::OpenLogs,
                        ] {
                            self.action_menu_item(ui, a);
                        }
                        ui.separator();
                        self.action_menu_item(ui, Action::CheckUpdates);
                        if ui
                            .checkbox(
                                &mut self.prefs.check_updates_on_startup,
                                "Check for updates on startup",
                            )
                            .changed()
                        {
                            self.prefs.save();
                        }
                        ui.separator();
                        ui.label("Unrealizer asset viewer");
                        ui.label(
                            RichText::new("UT99 · UT2004 · UC2 · UT3 · UE4 · UE5")
                                .color(theme::text_dim()),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(rel) = self.update_available.clone() {
                            if !self.update_dismissed {
                                if ui.small_button("×").on_hover_text("Dismiss").clicked() {
                                    self.update_dismissed = true;
                                }
                                if ui
                                    .button(
                                        RichText::new(format!(
                                            "⬆ Update {}",
                                            rel.display_version()
                                        ))
                                        .color(theme::accent_warm()),
                                    )
                                    .on_hover_text("Open the download page")
                                    .clicked()
                                {
                                    ui.ctx().open_url(egui::OpenUrl::new_tab(rel.url));
                                }
                            }
                        }
                    });
                });
            });
    }

    fn can_print(&self) -> bool {
        (self.model_source.is_some() || self.shown_mix.is_some()) && !self.map_shown
    }

    fn open_print(&mut self, ctx: &egui::Context) {
        if let Some(mix) = &self.shown_mix {
            self.print.open_for_mix(ctx, mix);
        } else if let Some(model) = &self.model_source {
            self.print.open_for_entry(
                ctx,
                &model.path,
                model.object.as_ref().map(|o| o.name.clone()),
                model.object.as_ref().and_then(|o| o.export_index),
            );
        }
    }

    fn print_window(&mut self, ctx: &egui::Context) {
        let actions = self.print.ui(ctx);
        self.handle_print_actions(actions);
    }

    fn handle_print_actions(&mut self, actions: Vec<PrintAction>) {
        for action in actions {
            match action {
                PrintAction::ShowPreview(mesh) => {
                    if self.stashed_scene.is_none() {
                        self.stashed_scene = Some((
                            self.scene.clone(),
                            (
                                self.original_materials.clone(),
                                self.material_summaries.clone(),
                            ),
                        ));
                    }
                    self.scene.set_single(*mesh);
                    self.reset_material_state_from_scene();
                }
                PrintAction::RestoreAsset => self.restore_stashed_scene(),
                PrintAction::Log(ok, text) => {
                    self.log(if ok { LogLevel::Ok } else { LogLevel::Error }, text)
                }
                PrintAction::Saved(saved) => self.log_saved(saved),
            }
        }
    }

    fn arm_browser_autoplay(
        &mut self,
        path: &Path,
        obj: Option<&PackageEntry>,
        archive_entry: Option<&str>,
    ) {
        let should_arm = archive_entry.is_some()
            || obj.map_or_else(
                || crate::browser::is_audio_file(path),
                |o| crate::browser::is_sound_class(&o.class),
            );
        self.autoplay = should_arm.then(|| LoadRequest {
            path: path.to_path_buf(),
            object: obj.cloned(),
            archive_entry: archive_entry.map(str::to_owned),
        });
    }

    fn content_browser(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        // Side panels give way on small windows so the 3D view keeps at
        // least about half the width.
        let w = ctx.content_rect().width();
        // egui keeps a panel's last width, so a panel squeezed on a small
        // window would stay narrow after maximizing. A separate id per size
        // class gives each its own remembered width.
        let id = if w < 1100.0 {
            "content_browser_small"
        } else {
            "content_browser"
        };
        egui::Panel::left(id)
            .resizable(true)
            .default_size((w * 0.22).clamp(180.0, 320.0))
            .min_size(160.0)
            .max_size((w * 0.22).max(160.0))
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::panel_header(ui, "🗁", "Content Browser");
                egui::Frame::new()
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("⬆").on_hover_text("Parent folder").clicked() {
                                if let Some(parent) = self.tree.root().and_then(Path::parent) {
                                    self.tree.set_root(parent.to_path_buf());
                                }
                            }
                            if ui
                                .add_enabled(!self.file_picker.is_busy(), egui::Button::new("📂"))
                                .on_hover_text("Choose a folder to browse (Ctrl+Shift+O)")
                                .clicked()
                            {
                                self.open_folder_dialog(&ctx);
                            }
                            let edit = ui.add(
                                egui::TextEdit::singleline(&mut self.tree.path_edit)
                                    .desired_width(f32::INFINITY)
                                    .hint_text("Folder path"),
                            );
                            if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                                let path = PathBuf::from(self.tree.path_edit.trim());
                                self.tree.set_root(path);
                            }
                        });
                        let has_query = !self.tree.filter.is_empty();
                        ui.horizontal(|ui| {
                            let clear_w = if has_query { 26.0 } else { 0.0 };
                            let search = ui
                                .add(
                                    egui::TextEdit::singleline(&mut self.tree.filter)
                                        .id(egui::Id::unique(app_actions::SEARCH_ID))
                                        .desired_width((ui.available_width() - clear_w).max(60.0))
                                        .hint_text("🔍 Search this folder & subfolders"),
                                )
                                .on_hover_text(format!(
                                    "Search files across this folder and subfolders ({}). Esc clears it.",
                                    Action::FindInBrowser.keys_text(&ctx)
                                ));
                            crate::viewport::name_widget(
                                &search,
                                egui::Role::TextInput,
                                "Search assets",
                            );
                            if search.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape))
                            {
                                self.tree.filter.clear();
                            }
                            if has_query
                                && ui
                                    .small_button("×")
                                    .on_hover_text("Clear search")
                                    .clicked()
                            {
                                self.tree.filter.clear();
                            }
                        });
                        ui.add_space(2.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 3.0;
                            ui.spacing_mut().button_padding = egui::vec2(5.0, 1.0);
                            for kind in crate::browser::AssetFilter::ALL {
                                let selected = self.tree.asset_filter == kind;
                                if ui
                                    .selectable_label(selected, RichText::new(kind.label()).size(11.0))
                                    .on_hover_text(kind.hint())
                                    .clicked()
                                {
                                    self.tree.asset_filter = kind;
                                }
                            }
                        });
                    });
                ui.separator();
                let slot_names = self.model_slot_names();
                let events = egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let hl = TreeHighlight {
                            path: self.selected.as_ref().map(|s| s.path.as_path()),
                            object: self.selected.as_ref().and_then(|s| s.object.as_ref()),
                            loading: self.loading.as_ref().map(|l| l.path.as_path()),
                            model_slots: &slot_names,
                        };
                        self.tree.ui(ui, hl)
                    })
                    .inner;
                for event in events {
                    match event {
                        TreeEvent::Load(path, obj) => {
                            self.open_with = None;
                            self.arm_browser_autoplay(&path, obj.as_ref(), None);
                            self.request_load(&ctx, path, obj)
                        }
                        TreeEvent::LoadWith(path, obj, with) => {
                            let req = LoadRequest {
                                path: path.clone(),
                                object: obj.clone(),
                                archive_entry: None,
                            };
                            if self.model_source.as_ref() == Some(&req)
                                && self.selected.as_ref() == Some(&req)
                                && !self.map_shown
                                && self.loading.is_none()
                                && matches!(self.active_view, ActiveView::Mesh)
                            {
                                // Already open: no need to load it again.
                                self.apply_open_with(&ctx, with);
                            } else {
                                self.open_with = Some((req, with));
                                self.request_load(&ctx, path, obj);
                            }
                        }
                        TreeEvent::LoadArchive(archive, entry) => {
                            self.open_with = None;
                            self.arm_browser_autoplay(&archive, None, Some(&entry));
                            self.request_load_archive(&ctx, archive, entry)
                        }
                        TreeEvent::OpenRecipe(path) => {
                            self.open_with = None;
                            let _ = self.open_recipe_file(&path);
                        }
                        TreeEvent::QuickExport {
                            path,
                            object,
                            archive_entry,
                        } => {
                            self.start_quick_export(&ctx, path, object, archive_entry);
                        }
                        TreeEvent::ApplyMaterial {
                            slot,
                            path,
                            object,
                            archive_entry,
                        } => {
                            if self.has_dirty_text() {
                                self.defer_dirty_text(PendingTextAction::ApplyMaterial {
                                    slot,
                                    path,
                                    object,
                                    archive_entry,
                                });
                            } else {
                                self.show_viewport();
                                self.material_picker
                                    .assign(&ctx, slot, path, object, archive_entry);
                            }
                        }
                        TreeEvent::OpenInScript(path) => {
                            self.workspace = Workspace::Script;
                            self.script.open_path(&ctx, &path);
                        }
                        TreeEvent::OpenFolder(dir) => {
                            if let Err(e) = diagnostics::open_folder(&dir) {
                                self.log(LogLevel::Warn, e);
                            }
                        }
                        TreeEvent::Copy(text) => {
                            ctx.copy_text(text.clone());
                            self.log(LogLevel::Info, format!("Copied \"{text}\""));
                        }
                        TreeEvent::Error(e) => self.log(LogLevel::Warn, e),
                    }
                }
            });
    }

    fn apply_ue45_settings(&mut self) {
        use unrealizer_core::assets::ue45::usmap;
        use unrealizer_core::package::ue_version::{self, UeVersion};

        let ver_text = self.ue_version_input.trim();
        let parsed_ver = match if ver_text.is_empty() {
            Ok(None)
        } else {
            ver_text.parse::<UeVersion>().map(Some)
        } {
            Ok(v) => v,
            Err(e) => {
                self.log(LogLevel::Error, format!("UE4/5 version: {e}"));
                return;
            }
        };
        let aes = self.aes_key_input.trim().to_string();
        if !aes.is_empty() {
            if let Err(e) = unrealizer_core::archive::AesKey::parse(&aes) {
                self.log(LogLevel::Error, format!("AES key: {e}"));
                return;
            }
        }
        ue_version::set_default(parsed_ver);
        loaders::set_aes_key((!aes.is_empty()).then_some(aes));
        let usmap_text = self.usmap_path_input.trim();
        if usmap_text.is_empty() {
            usmap::clear_default_path();
        } else {
            usmap::set_default_path(PathBuf::from(usmap_text));
        }
        self.tree.clear_ue45_cache();
        let ver_label = if ver_text.is_empty() {
            "Auto"
        } else {
            ver_text
        };
        self.log(
            LogLevel::Info,
            format!("UE4/5 settings updated (version: {ver_label})"),
        );
    }

    fn refresh_thumbnails(&mut self, ctx: &egui::Context) {
        let rev = self.scene.revision();
        if self.thumbnails_for == Some(rev) {
            return;
        }
        self.thumbnails_for = Some(rev);
        let Some(model) = self.scene.models().first() else {
            self.thumbnails.clear();
            self.thumbnail_ptrs.clear();
            return;
        };
        let mats = &model.mesh.materials;
        let mut next_handles = Vec::with_capacity(mats.len());
        let mut next_ptrs = Vec::with_capacity(mats.len());
        for (i, mat) in mats.iter().enumerate() {
            let ptr = mat.texture.as_ref().map(|img| Arc::as_ptr(img) as usize);
            let same_ptr = self.thumbnail_ptrs.get(i).copied().flatten() == ptr && ptr.is_some();
            if same_ptr {
                if let Some(existing) = self.thumbnails.get_mut(i).and_then(Option::take) {
                    next_handles.push(Some(existing));
                    next_ptrs.push(ptr);
                    continue;
                }
            }
            let handle = mat.texture.as_ref().and_then(|img| {
                let color = display_image(ctx, img, ChannelMode::Rgba)?;
                Some(ctx.load_texture(
                    format!("mat:{rev}:{i}:{}", img.name),
                    color,
                    egui::TextureOptions::LINEAR,
                ))
            });
            next_ptrs.push(handle.as_ref().and(ptr));
            next_handles.push(handle);
        }
        self.thumbnails = next_handles;
        self.thumbnail_ptrs = next_ptrs;
    }

    fn details(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        self.refresh_thumbnails(&ui.ctx().clone());
        let w = ui.ctx().content_rect().width();
        let id = if w < 1100.0 {
            "details_small"
        } else {
            "details"
        };
        egui::Panel::right(id)
            .resizable(true)
            .default_size((w * 0.24).clamp(220.0, 340.0))
            .min_size(180.0)
            .max_size((w * 0.28).max(200.0))
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::header_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.0;
                        ui.spacing_mut().button_padding = egui::vec2(5.0, 2.0);
                        let tabs = [
                            (
                                RightTab::Details,
                                "Details",
                                "Details",
                                "Details — inspect asset stats and materials",
                            ),
                            (
                                RightTab::Builder,
                                "Character",
                                "Character Builder",
                                "Character Builder — mix body parts across games",
                            ),
                            (
                                RightTab::Weapons,
                                "Weapon",
                                "Weapon Builder",
                                "Weapon Builder — mix weapon parts and projectiles",
                            ),
                            (
                                RightTab::Map,
                                "Map",
                                "Map Builder",
                                "Map Builder — lay out a map for UT99 or UT2004",
                            ),
                            (
                                RightTab::Photo,
                                "Photo",
                                "Photo Mode",
                                "Photo Mode — render a studio showcase picture",
                            ),
                            (
                                RightTab::Movie,
                                "Movie",
                                "Movie Mode",
                                "Movie Mode — play Matinee scenes, build camera shots, export a video",
                            ),
                            (
                                RightTab::Port,
                                "Port",
                                "Port to UT2004",
                                "Port to UT2004 — calibrate, verify, and stage a character for UT2004",
                            ),
                        ];
                        for (tab, short_label, access_name, tip) in tabs {
                            let r = ui
                                .selectable_value(&mut self.right_tab, tab, short_label)
                                .on_hover_text(tip);
                            crate::viewport::name_widget(&r, egui::Role::Button, access_name);
                            if r.clicked() && tab == RightTab::Map {
                                self.map_builder.refresh();
                            }
                        }
                    });
                });
                // Photo mode's Render button stays on screen while the
                // settings above it scroll.
                if self.right_tab == RightTab::Photo {
                    egui::Panel::bottom("photo_actions")
                        .frame(
                            egui::Frame::new()
                                .fill(theme::bg_header())
                                .inner_margin(egui::Margin::same(8)),
                        )
                        .show(ui, |ui| self.photo_actions(ui, frame));
                }
                // Scroll both ways: content wider than the panel must scroll,
                // not push the panel across the viewport.
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| match self.right_tab {
                                RightTab::Details => self.details_body(ui),
                                RightTab::Builder => self.builder_body(ui),
                                RightTab::Map => self.map_body(ui),
                                RightTab::Photo => self.photo_body(ui),
                                RightTab::Movie => self.movie_body(ui),
                                RightTab::Weapons => self.weapon_builder_body(ui),
                                RightTab::Port => self.port_body(ui),
                            });
                    });
            });
    }

    fn builder_body(&mut self, ui: &mut egui::Ui) {
        let selection = self
            .selected
            .as_ref()
            .map(|s| (s.path.clone(), s.object.clone()));
        let events = self.builder.ui(
            ui,
            selection.as_ref().map(|(p, o)| (p.as_path(), o.as_ref())),
        );
        self.handle_builder_events(Some(ui.ctx()), events);
    }

    fn weapon_builder_body(&mut self, ui: &mut egui::Ui) {
        let selection = self
            .selected
            .as_ref()
            .map(|s| (s.path.clone(), s.object.clone()));
        let events = self.weapon_builder.ui(
            ui,
            selection.as_ref().map(|(p, o)| (p.as_path(), o.as_ref())),
        );
        self.handle_builder_events(Some(ui.ctx()), events);
    }

    fn port_body(&mut self, ui: &mut egui::Ui) {
        let selection = self
            .selected
            .as_ref()
            .map(|s| (s.path.clone(), s.object.clone()));
        let events = self.port_panel.ui(
            ui,
            selection.as_ref().map(|(p, o)| (p.as_path(), o.as_ref())),
        );
        self.handle_builder_events(Some(ui.ctx()), events);
    }

    fn handle_builder_events(&mut self, ctx: Option<&egui::Context>, events: Vec<BuilderEvent>) {
        for event in events {
            match event {
                BuilderEvent::Show { .. } | BuilderEvent::ShowMany { .. }
                    if self.has_dirty_text() =>
                {
                    self.defer_dirty_text(PendingTextAction::BuilderShow(event));
                }
                BuilderEvent::Show {
                    mesh,
                    keep_camera,
                    mix,
                } => {
                    self.show_builder_viewport(mix);
                    self.show_single_with_camera(*mesh, keep_camera);
                }
                BuilderEvent::ShowMany {
                    models,
                    keep_camera,
                    mix,
                } => {
                    self.show_builder_viewport(mix);
                    self.leave_map_view();
                    self.viewport.keep_camera = keep_camera;
                    self.scene.clear();
                    for (mesh, transform) in models {
                        self.scene.add(mesh, transform);
                    }
                    self.reset_material_state_from_scene();
                }
                BuilderEvent::Info(text) => self.log(LogLevel::Ok, text),
                BuilderEvent::OpenFile(path) => {
                    if let Some(ctx) = ctx {
                        self.request_load(ctx, path, None);
                    } else {
                        self.log(
                            LogLevel::Warn,
                            format!("Cannot open {} without UI context", path.display()),
                        );
                    }
                }
                BuilderEvent::Saved(saved) => self.log_saved(saved),
                BuilderEvent::Error(text) => self.log(LogLevel::Error, text),
            }
        }
    }

    /// Show one asset; the camera frames it.
    fn show_loaded_model(&mut self, mesh: ViewMesh, request: &LoadRequest) {
        self.print.invalidate_preview();
        self.stashed_scene = None;
        self.model_source = request.archive_entry.is_none().then(|| request.clone());
        self.shown_mix = None;
        self.show_single_with_camera(mesh, false);
    }

    fn show_single_with_camera(&mut self, mesh: ViewMesh, keep_camera: bool) {
        self.leave_map_view();
        self.viewport.keep_camera = keep_camera;
        self.scene.set_single(mesh);
        self.reset_material_state_from_scene();
    }

    fn model_slot_names(&self) -> Vec<String> {
        self.scene
            .models()
            .first()
            .map(|m| {
                m.mesh
                    .materials
                    .iter()
                    .map(|mat| mat.name.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn reset_material_state_from_scene(&mut self) {
        self.model_gen = self.model_gen.wrapping_add(1);
        self.player.stop();
        self.player.adopt_scene(&self.scene);
        self.original_materials = self
            .scene
            .models()
            .first()
            .map(|m| m.mesh.materials.clone())
            .unwrap_or_default();
        self.material_summaries = vec![None; self.original_materials.len()];
        self.editing_material_slot = None;
        self.material_picker.invalidate_pending();
    }

    fn apply_material_override(
        &mut self,
        slot: usize,
        material: ViewMaterial,
        summary: Option<String>,
        source_label: Option<&str>,
    ) {
        let prev_rev = self.scene.revision();
        if self.scene.set_material(0, slot, material) {
            self.viewport
                .keep_camera_across_revision(prev_rev, &self.scene);
            self.player.adopt_scene(&self.scene);
            if self.material_summaries.len() <= slot {
                self.material_summaries.resize(slot + 1, None);
            }
            self.material_summaries[slot] = summary;
            if let Some(src) = source_label {
                self.log(LogLevel::Ok, format!("Slot {slot}: applied {src}"));
            }
        }
    }

    fn handle_material_picker_events(&mut self, events: Vec<MaterialPickerEvent>) {
        for event in events {
            match event {
                MaterialPickerEvent::Apply {
                    slot,
                    material,
                    summary,
                    source_label,
                } => {
                    self.apply_material_override(slot, material, summary, Some(&source_label));
                }
                MaterialPickerEvent::Error(err) => {
                    self.log(LogLevel::Warn, format!("Material pick failed: {err}"));
                }
            }
        }
    }

    fn restore_stashed_scene(&mut self) {
        if let Some((s, (originals, summaries))) = self.stashed_scene.take() {
            // Its older revision differs from the preview's, so
            // the viewport re-uploads it.
            self.scene = s;
            self.model_gen = self.model_gen.wrapping_add(1);
            self.original_materials = originals;
            self.material_summaries = summaries;
            self.editing_material_slot = None;
            self.material_picker.invalidate_pending();
            // The animation bar reset to the bind pose when the
            // preview replaced the asset; match it, or the asset
            // comes back frozen mid-animation.
            self.scene.set_pose(0, None);
        }
    }

    pub(super) fn exit_print_preview_for_non_mesh(&mut self) {
        self.restore_stashed_scene();
        self.print.invalidate_preview();
        self.stashed_scene = None;
    }

    fn show_builder_viewport(&mut self, mix: Option<ShownMix>) {
        self.invalidate_loads();
        self.pending_load = None;
        self.open_with = None;
        self.autoplay = None;
        self.print.invalidate_preview();
        self.stashed_scene = None;
        self.shown_mix = mix;
        let recipe = self
            .selected
            .as_ref()
            .filter(|s| loaders::is_recipe_file(&s.path))
            .cloned();
        self.model_source = recipe;
        self.show_viewport();
    }

    /// Bring the viewport forward if a texture, sound or text view covered it.
    fn show_viewport(&mut self) {
        self.active_view.stop_audio();
        self.active_view = ActiveView::Mesh;
    }

    /// The viewport is about to show something other than the Map Builder's
    /// layout, so there is no earlier view left to bring back.
    fn leave_map_view(&mut self) {
        self.map_shown = false;
        self.map_stash = None;
    }

    /// Leaving the Map Builder tab brings back the asset that was open
    /// before the map took over the viewport. With nothing to bring back,
    /// the map stays up.
    fn restore_after_map(&mut self) {
        if !self.map_shown || self.right_tab == RightTab::Map {
            return;
        }
        if let Some((scene, view, (originals, summaries))) = self.map_stash.take() {
            self.map_shown = false;
            self.viewport.keep_camera = false;
            // Its older revision differs from the map's, so the viewport
            // re-uploads it and the animation bar resets to the bind pose.
            self.scene = scene;
            self.model_gen = self.model_gen.wrapping_add(1);
            self.original_materials = originals;
            self.material_summaries = summaries;
            self.editing_material_slot = None;
            self.material_picker.invalidate_pending();
            self.scene.set_pose(0, None);
            // A texture or sound opened since then stays on screen.
            if matches!(self.active_view, ActiveView::Mesh) {
                self.active_view = view;
            }
            // Frame it now: photo mode, if that is where the user went,
            // takes over the camera before the viewport would.
            self.viewport.frame_scene(&self.scene);
        }
    }

    fn map_body(&mut self, ui: &mut egui::Ui) {
        let selection = self
            .selected
            .as_ref()
            .map(|s| (s.path.clone(), s.object.clone()));
        let events = self.map_builder.ui(
            ui,
            selection.as_ref().map(|(p, o)| (p.as_path(), o.as_ref())),
        );
        self.handle_map_events(events);
    }

    fn handle_map_events(&mut self, events: Vec<MapEvent>) {
        for event in events {
            match event {
                MapEvent::Show(models) => {
                    // Frame the layout when it first appears, then leave the
                    // camera where the user put it while they edit.
                    self.viewport.keep_camera = self.map_shown;
                    // The map draws in the viewport, so bring that forward
                    // if a texture, sound or text view was covering it.
                    self.active_view.stop_audio();
                    if !self.map_shown
                        && (!self.scene.models().is_empty()
                            || !matches!(self.active_view, ActiveView::Mesh))
                    {
                        self.map_stash = Some((
                            self.scene.clone(),
                            std::mem::take(&mut self.active_view),
                            (
                                self.original_materials.clone(),
                                self.material_summaries.clone(),
                            ),
                        ));
                    } else if !Self::is_dirty_text_view(&self.active_view) {
                        self.active_view = ActiveView::Mesh;
                    }
                    self.map_shown = true;
                    self.scene.clear();
                    for (mesh, transform) in models {
                        self.scene.add_shared(mesh, transform);
                    }
                    self.reset_material_state_from_scene();
                }
                MapEvent::Focus(mesh, transform) => {
                    let mut one = crate::scene::Scene::default();
                    one.add_shared(mesh, transform);
                    self.viewport.frame_scene(&one);
                }
                MapEvent::Info(text) => self.log(LogLevel::Ok, text),
                MapEvent::Saved(saved) => self.log_saved(saved),
                MapEvent::Error(text) => self.log(LogLevel::Error, text),
            }
        }
    }

    fn photo_body(&mut self, ui: &mut egui::Ui) {
        self.photo
            .settings_ui(ui, &self.scene, &mut self.viewport, &self.player);
    }

    fn photo_actions(&mut self, ui: &mut egui::Ui, frame: &eframe::Frame) {
        let events =
            self.photo
                .actions_ui(ui, frame, &self.scene, &mut self.viewport, &self.player);
        self.photo_events(events);
    }

    fn movie_source(&self) -> Option<&LoadRequest> {
        if self.shown_mix.is_some() {
            return self.model_source.as_ref().filter(|_| !self.map_shown);
        }
        self.model_source
            .as_ref()
            .filter(|_| !self.map_shown)
            .or(self.selected.as_ref())
    }

    fn movie_body(&mut self, ui: &mut egui::Ui) {
        let source = self.movie_source();
        let path = source.map(|s| s.path.clone());
        let object = source
            .and_then(|s| s.object.as_ref())
            .map(|o| o.name.clone());
        let events = self.movie.ui(
            ui,
            &self.scene,
            &self.viewport,
            path.as_deref(),
            object.as_deref(),
        );
        self.movie_events(ui.ctx(), events);
    }

    fn movie_events(&mut self, ctx: &egui::Context, events: Vec<crate::movie::panel::MovieEvent>) {
        use crate::movie::panel::MovieEvent;
        for event in events {
            match event {
                MovieEvent::Info(text) => self.log(LogLevel::Ok, text),
                MovieEvent::Saved(saved) => self.log_saved(saved),
                MovieEvent::Error(text) => self.log(LogLevel::Error, text),
                MovieEvent::Open(path) => self.open_path(ctx, path),
            }
        }
    }

    fn photo_events(&mut self, events: Vec<PhotoEvent>) {
        for event in events {
            match event {
                PhotoEvent::Info(text) => self.log(LogLevel::Ok, text),
                PhotoEvent::Saved(saved) => self.log_saved(saved),
                PhotoEvent::Error(text) => self.log(LogLevel::Error, text),
            }
        }
    }

    fn details_body(&mut self, ui: &mut egui::Ui) {
        let mut actions = Vec::new();
        self.details_items(ui, &mut actions);
        for action in actions {
            self.details_action(ui.ctx(), action);
        }
    }

    /// Run what the user picked in the Details panel.
    fn details_action(&mut self, ctx: &egui::Context, action: DetailsAction) {
        match action {
            DetailsAction::ViewImage {
                image,
                map,
                material,
            } => {
                let model = self
                    .scene
                    .models()
                    .first()
                    .map(|m| m.mesh.name.clone())
                    .unwrap_or_default();
                let tex = ViewTexture {
                    name: image.name.clone(),
                    source: format!("{map} of {material} on {model}"),
                    width: image.width,
                    height: image.height,
                    format: "RGBA8 (as the viewer draws it)".into(),
                    mips: vec![(*image).clone()],
                    shader_summary: None,
                };
                self.active_view.stop_audio();
                let mut tv = TextureViewState::new(tex, None);
                tv.back_to = Some(model);
                self.active_view = ActiveView::Texture(tv);
                self.log(
                    LogLevel::Info,
                    format!("Viewing {} ({map} of {material})", image.name),
                );
            }
            DetailsAction::SaveImage(image) => match save_image_png(&image.name, &image) {
                Ok(saved) => self.log_saved(saved),
                Err(e) => self.log(LogLevel::Error, e),
            },
            DetailsAction::PlayAnimation(i) => {
                if !matches!(self.active_view, ActiveView::Mesh) {
                    self.active_view = ActiveView::Mesh;
                }
                self.player.play(i);
            }
            DetailsAction::PlayAudio => {
                if let ActiveView::Audio(av) = &mut self.active_view {
                    if let Err(e) = av.play() {
                        self.log(LogLevel::Warn, e);
                    }
                }
            }
            DetailsAction::StopAudio => {
                if let ActiveView::Audio(av) = &mut self.active_view {
                    av.stop();
                }
            }
            DetailsAction::BackToModel => self.active_view = ActiveView::Mesh,
            DetailsAction::Copy(text) => {
                ctx.copy_text(text.clone());
                self.log(LogLevel::Info, format!("Copied \"{text}\""));
            }
            DetailsAction::ShowInBrowser => {
                if let Some(sel) = self.selected.clone() {
                    // A search filter could hide the row being shown.
                    self.tree.filter.clear();
                    self.tree.show_selection(&sel.path, sel.object.is_some());
                }
            }
            DetailsAction::OpenFolder => {
                if let Some(dir) = self
                    .selected
                    .as_ref()
                    .and_then(|s| s.path.parent())
                    .map(Path::to_path_buf)
                {
                    if let Err(e) = diagnostics::open_folder(&dir) {
                        self.log(LogLevel::Warn, e);
                    }
                }
            }
            DetailsAction::ExportGltf => self.export_current_scene(ctx),
        }
    }

    fn details_items(&mut self, ui: &mut egui::Ui, actions: &mut Vec<DetailsAction>) {
        let has_file = self.selected.is_some();
        match &self.active_view {
            ActiveView::Texture(tv) => {
                if let Some(model) = &tv.back_to {
                    if ui
                        .button(format!("⬅ Back to {model}"))
                        .on_hover_text("Return to the model (Esc)")
                        .clicked()
                    {
                        actions.push(DetailsAction::BackToModel);
                    }
                    ui.add_space(4.0);
                }
                ui.label(
                    RichText::new(&tv.tex.name)
                        .size(17.0)
                        .strong()
                        .color(theme::text_bright()),
                )
                .context_menu(|ui| {
                    if ui.button("📋 Copy name").clicked() {
                        actions.push(DetailsAction::Copy(tv.tex.name.clone()));
                        ui.close();
                    }
                });
                ui.horizontal(|ui| {
                    theme::badge(ui, "Texture", theme::family_color("Image"));
                    // A map opened from a model is not a file of its own.
                    let file = has_file && tv.back_to.is_none();
                    details::source_line(ui, &tv.tex.source, file, actions);
                });
                ui.add_space(6.0);
                egui::Grid::new("tex_stats")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label(RichText::new("Dimensions").color(theme::text_dim()));
                        let dims = format!("{} × {} px", tv.tex.width, tv.tex.height);
                        details::copyable_value(ui, dims.clone(), dims, actions);
                        ui.end_row();
                        ui.label(RichText::new("Format").color(theme::text_dim()));
                        details::copyable_value(
                            ui,
                            tv.tex.format.as_str(),
                            tv.tex.format.clone(),
                            actions,
                        );
                        ui.end_row();
                        ui.label(RichText::new("Mip levels").color(theme::text_dim()));
                        ui.label(tv.tex.mips.len().to_string());
                        ui.end_row();
                        ui.label(RichText::new("Channel view").color(theme::text_dim()));
                        ui.label(tv.channel.label());
                        ui.end_row();
                        if let Some(summary) = &tv.tex.shader_summary {
                            ui.label(RichText::new("Shader").color(theme::text_dim()));
                            ui.add(egui::Label::new(summary).wrap());
                            ui.end_row();
                        }
                    });
                return;
            }
            ActiveView::Audio(av) => {
                let playing = av.playback.is_some();
                let (resp, ()) = details::clickable_row(ui, "audio_title", true, |ui| {
                    let icon = if playing { "⏹" } else { "▶" };
                    ui.label(
                        RichText::new(format!("{icon} {}", av.audio.name))
                            .size(17.0)
                            .strong()
                            .color(theme::text_bright()),
                    );
                });
                let resp = resp.on_hover_text(if playing {
                    "Double-click to stop. Right-click for more."
                } else {
                    "Double-click to play. Right-click for more."
                });
                if resp.double_clicked() {
                    actions.push(if playing {
                        DetailsAction::StopAudio
                    } else {
                        DetailsAction::PlayAudio
                    });
                }
                resp.context_menu(|ui| {
                    if playing {
                        if ui.button("⏹ Stop").clicked() {
                            actions.push(DetailsAction::StopAudio);
                            ui.close();
                        }
                    } else if ui.button("▶ Play").clicked() {
                        actions.push(DetailsAction::PlayAudio);
                        ui.close();
                    }
                    if ui.button("📋 Copy name").clicked() {
                        actions.push(DetailsAction::Copy(av.audio.name.clone()));
                        ui.close();
                    }
                });
                ui.horizontal(|ui| {
                    theme::badge(ui, "Audio", theme::family_color("Audio"));
                    details::source_line(ui, &av.audio.source, has_file, actions);
                });
                ui.add_space(6.0);
                egui::Grid::new("audio_stats")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label(RichText::new("Container").color(theme::text_dim()));
                        ui.label(format!("{} (.{})", av.audio.format, av.audio.extension));
                        ui.end_row();
                        ui.label(RichText::new("Size").color(theme::text_dim()));
                        ui.label(format!("{} bytes", av.audio.bytes.len()));
                        ui.end_row();
                        if let Some(sr) = av.audio.sample_rate {
                            ui.label(RichText::new("Sample rate").color(theme::text_dim()));
                            ui.label(format!("{sr} Hz"));
                            ui.end_row();
                        }
                        if let Some(ch) = av.audio.channels {
                            ui.label(RichText::new("Channels").color(theme::text_dim()));
                            ui.label(ch.to_string());
                            ui.end_row();
                        }
                        if let Some(dur) = av.audio.duration_secs {
                            ui.label(RichText::new("Duration").color(theme::text_dim()));
                            ui.label(format!("{dur:.2} s"));
                            ui.end_row();
                        }
                    });
                return;
            }
            ActiveView::Text(txt) => {
                ui.label(
                    RichText::new(&txt.name)
                        .size(17.0)
                        .strong()
                        .color(theme::text_bright()),
                );
                ui.horizontal(|ui| {
                    theme::badge(ui, &txt.language, theme::family_color("Config"));
                    details::source_line(ui, &txt.source, has_file, actions);
                });
                ui.add_space(6.0);
                egui::Grid::new("text_stats")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        ui.label(RichText::new("Lines").color(theme::text_dim()));
                        ui.label(txt.text.lines().count().to_string());
                        ui.end_row();
                        ui.label(RichText::new("Bytes").color(theme::text_dim()));
                        ui.label(txt.text.len().to_string());
                        ui.end_row();
                        ui.label(RichText::new("Editable").color(theme::text_dim()));
                        ui.label(if txt.path.is_some() {
                            "Yes"
                        } else {
                            "Read-only summary"
                        });
                        ui.end_row();
                    });
                return;
            }
            ActiveView::Mesh => {}
        }
        let Some(model) = self.scene.models().first() else {
            ui.label(RichText::new("Nothing selected").color(theme::text_dim()));
            return;
        };
        let mesh = model.mesh.clone();
        ui.label(
            RichText::new(&mesh.name)
                .size(17.0)
                .strong()
                .color(theme::text_bright()),
        );
        ui.horizontal(|ui| {
            theme::badge(ui, mesh.kind.label(), theme::accent_warm());
            details::source_line(ui, &mesh.source, has_file, actions);
        });
        ui.add_space(6.0);

        egui::CollapsingHeader::new("Mesh")
            .default_open(true)
            .show(ui, |ui| {
                egui::Grid::new("stats")
                    .num_columns(2)
                    .striped(true)
                    .show(ui, |ui| {
                        let mut row = |k: &str, v: String| {
                            ui.label(RichText::new(k).color(theme::text_dim()));
                            details::copyable_value(ui, v.clone(), v, actions);
                            ui.end_row();
                        };
                        row("Vertices", mesh.positions.len().to_string());
                        row("Triangles", mesh.triangle_count().to_string());
                        row("Sections", mesh.sections.len().to_string());
                        row("Materials", mesh.materials.len().to_string());
                        row("Bones", mesh.bones.len().to_string());
                        row("Animations", mesh.animation_names.len().to_string());
                        if mesh.morph_target_count > 0 {
                            row("Morph frames", mesh.morph_target_count.to_string());
                        }
                        if let Some((lo, hi)) = mesh.bounds() {
                            let s = hi - lo;
                            row(
                                "Size (Unreal units)",
                                format!("{:.0} × {:.0} × {:.0}", s.x, s.y, s.z),
                            );
                        }
                    });
            });

        let materials = mesh.materials.clone();
        let from_package = matches!(
            mesh.kind,
            crate::scene::AssetKind::Character
                | crate::scene::AssetKind::StaticMesh
                | crate::scene::AssetKind::VertexMesh
        ) && self
            .selected
            .as_ref()
            .is_some_and(|s| mesh.source.ends_with(file_name(&s.path).as_str()));
        // Drop the Arc<ViewMesh> clone before the Materials UI so in-place edits
        // (Arc::make_mut) mutate without cloning the mesh geometry.
        drop(mesh);

        egui::CollapsingHeader::new(format!("Materials ({})", materials.len()))
            .default_open(true)
            .show(ui, |ui| {
                let any_overridden = materials.iter().enumerate().any(|(i, m)| {
                    self.original_materials
                        .get(i)
                        .is_some_and(|orig| !material_matches(orig, m))
                });
                if any_overridden && !self.original_materials.is_empty() {
                    ui.horizontal(|ui| {
                        if ui
                            .small_button("⟲ Reset all")
                            .on_hover_text("Restore all slots to the model's original materials")
                            .clicked()
                        {
                            let prev_rev = self.scene.revision();
                            for (i, orig) in self.original_materials.clone().into_iter().enumerate()
                            {
                                self.scene.set_material(0, i, orig);
                            }
                            self.viewport
                                .keep_camera_across_revision(prev_rev, &self.scene);
                            self.player.adopt_scene(&self.scene);
                            self.material_summaries = vec![None; self.original_materials.len()];
                            self.editing_material_slot = None;
                        }
                    });
                    ui.add_space(2.0);
                }

                let ctx = ui.ctx().clone();
                let picker_model_path = self
                    .model_source
                    .as_ref()
                    .or(self.selected.as_ref())
                    .map(|s| s.path.clone());

                for (i, mat) in materials.iter().enumerate() {
                    let is_overridden = self
                        .original_materials
                        .get(i)
                        .is_some_and(|orig| !material_matches(orig, mat));
                    let maps = details::material_maps(mat);
                    let (resp, ()) =
                        details::clickable_row(ui, ("material", i), !maps.is_empty(), |ui| {
                            let size = egui::vec2(36.0, 36.0);
                            match self.thumbnails.get(i).and_then(|t| t.as_ref()) {
                                Some(tex) => {
                                    ui.add(egui::Image::new((tex.id(), size)).corner_radius(2));
                                }
                                None => {
                                    let (rect, _) =
                                        ui.allocate_exact_size(size, egui::Sense::hover());
                                    let c = mat.base_color;
                                    ui.painter().rect_filled(
                                        rect,
                                        2.0,
                                        Color32::from_rgb(
                                            (c[0] * 255.0) as u8,
                                            (c[1] * 255.0) as u8,
                                            (c[2] * 255.0) as u8,
                                        ),
                                    );
                                }
                            }
                            ui.vertical(|ui| {
                                ui.label(RichText::new(&mat.name).color(theme::text_bright()));
                                let mut flags = Vec::new();
                                match mat.blend_mode {
                                    unrealizer_core::ir::material::BlendMode::Opaque => {}
                                    unrealizer_core::ir::material::BlendMode::Masked => {
                                        flags.push(format!("Masked @ {:.2}", mat.alpha_cutoff))
                                    }
                                    unrealizer_core::ir::material::BlendMode::Translucent => {
                                        flags.push("Translucent".into())
                                    }
                                    unrealizer_core::ir::material::BlendMode::Additive => {
                                        flags.push("Additive".into())
                                    }
                                    unrealizer_core::ir::material::BlendMode::Modulate => {
                                        flags.push("Modulate".into())
                                    }
                                }
                                if mat.unlit {
                                    flags.push("Unlit".into());
                                }
                                let detail = match &mat.texture {
                                    Some(t) => format!("Slot {i} · {}×{}", t.width, t.height),
                                    None => format!("Slot {i} · no texture"),
                                };
                                let detail = if flags.is_empty() {
                                    detail
                                } else {
                                    format!("{detail} · {}", flags.join(", "))
                                };
                                ui.label(RichText::new(detail).size(11.0).color(theme::text_dim()));
                                if let Some(summary) =
                                    self.material_summaries.get(i).and_then(|s| s.as_deref())
                                {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(summary)
                                                .size(10.5)
                                                .color(theme::text_dim()),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                        });
                    let resp = resp.on_hover_text(if maps.is_empty() {
                        "No texture in this slot. Right-click for options."
                    } else {
                        "Double-click to view the texture. Right-click for more."
                    });
                    if resp.double_clicked() {
                        if let Some((map, image)) = maps.first() {
                            actions.push(DetailsAction::ViewImage {
                                image: image.clone(),
                                map,
                                material: mat.name.clone(),
                            });
                        }
                    }
                    let mut pick_from_menu = false;
                    let mut reset_from_menu = false;
                    resp.context_menu(|ui| {
                        if ui.button("🎨 Pick texture / shader…").clicked() {
                            pick_from_menu = true;
                            ui.close();
                        }
                        if is_overridden && ui.button("⟲ Reset to original").clicked() {
                            reset_from_menu = true;
                            ui.close();
                        }
                        if !maps.is_empty() {
                            ui.separator();
                        }
                        for (map, image) in &maps {
                            let label = format!(
                                "🖼 View {} ({}×{})",
                                map.to_lowercase(),
                                image.width,
                                image.height
                            );
                            if ui.button(label).clicked() {
                                actions.push(DetailsAction::ViewImage {
                                    image: image.clone(),
                                    map,
                                    material: mat.name.clone(),
                                });
                                ui.close();
                            }
                        }
                        if let Some((_, image)) = maps.first() {
                            if ui.button("💾 Save texture as PNG").clicked() {
                                actions.push(DetailsAction::SaveImage(image.clone()));
                                ui.close();
                            }
                        }
                        ui.separator();
                        if ui.button("📋 Copy material name").clicked() {
                            actions.push(DetailsAction::Copy(mat.name.clone()));
                            ui.close();
                        }
                    });

                    ui.horizontal(|ui| {
                        ui.add_space(44.0);
                        if pick_from_menu
                            || ui
                                .small_button("🎨 Pick…")
                                .on_hover_text("Choose a texture, shader, or image for this slot")
                                .clicked()
                        {
                            self.material_picker.open_for_slot(
                                &ctx,
                                i,
                                picker_model_path.as_deref(),
                            );
                        }
                        let editing = self.editing_material_slot == Some(i);
                        if ui.selectable_label(editing, "Edit").clicked() {
                            self.editing_material_slot = (!editing).then_some(i);
                        }
                        if is_overridden
                            && (reset_from_menu
                                || ui
                                    .small_button("⟲")
                                    .on_hover_text("Reset this slot to its original material")
                                    .clicked())
                        {
                            if let Some(orig) = self.original_materials.get(i).cloned() {
                                let prev_rev = self.scene.revision();
                                self.scene.set_material(0, i, orig);
                                self.viewport
                                    .keep_camera_across_revision(prev_rev, &self.scene);
                                self.player.adopt_scene(&self.scene);
                                if let Some(slot_summary) = self.material_summaries.get_mut(i) {
                                    *slot_summary = None;
                                }
                            }
                        }
                    });

                    if self.editing_material_slot == Some(i) {
                        use unrealizer_core::ir::material::BlendMode;

                        let mut blend = mat.blend_mode;
                        let mut cutoff = mat.alpha_cutoff;
                        let mut rgb = [mat.base_color[0], mat.base_color[1], mat.base_color[2]];
                        let mut unlit = mat.unlit;
                        let mut two_sided = !mat.one_sided;
                        let mut changed = false;

                        egui::Frame::new()
                            .fill(theme::bg_deep())
                            .corner_radius(3.0)
                            .inner_margin(egui::Margin::same(6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Blend:").size(11.0));
                                    let blend_label = match blend {
                                        BlendMode::Opaque => "Opaque",
                                        BlendMode::Masked => "Masked",
                                        BlendMode::Translucent => "Translucent",
                                        BlendMode::Additive => "Additive",
                                        BlendMode::Modulate => "Modulate",
                                    };
                                    let prev = blend;
                                    egui::ComboBox::from_id_salt(("mat_blend", i))
                                        .selected_text(blend_label)
                                        .width(110.0)
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(
                                                &mut blend,
                                                BlendMode::Opaque,
                                                "Opaque",
                                            );
                                            ui.selectable_value(
                                                &mut blend,
                                                BlendMode::Masked,
                                                "Masked",
                                            );
                                            ui.selectable_value(
                                                &mut blend,
                                                BlendMode::Translucent,
                                                "Translucent",
                                            );
                                            ui.selectable_value(
                                                &mut blend,
                                                BlendMode::Additive,
                                                "Additive",
                                            );
                                            ui.selectable_value(
                                                &mut blend,
                                                BlendMode::Modulate,
                                                "Modulate",
                                            );
                                        });
                                    if blend != prev {
                                        changed = true;
                                    }
                                });
                                if blend == BlendMode::Masked {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("Cutoff:").size(11.0));
                                        if ui
                                            .add(
                                                egui::Slider::new(&mut cutoff, 0.0..=1.0)
                                                    .fixed_decimals(2),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    });
                                }
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("Tint:").size(11.0));
                                    if ui.color_edit_button_rgb(&mut rgb).changed() {
                                        changed = true;
                                    }
                                    if rgb != [1.0, 1.0, 1.0] && ui.small_button("White").clicked()
                                    {
                                        rgb = [1.0, 1.0, 1.0];
                                        changed = true;
                                    }
                                });
                                ui.horizontal(|ui| {
                                    if ui.checkbox(&mut unlit, "Unlit").changed() {
                                        changed = true;
                                    }
                                    if ui.checkbox(&mut two_sided, "Two-sided").changed() {
                                        changed = true;
                                    }
                                });
                            });

                        if changed {
                            let prev_rev = self.scene.revision();
                            if self.scene.update_material(0, i, |m| {
                                m.blend_mode = blend;
                                m.masked = blend == BlendMode::Masked;
                                m.alpha_cutoff = cutoff;
                                m.base_color = [rgb[0], rgb[1], rgb[2], m.base_color[3]];
                                m.unlit = unlit;
                                m.one_sided = !two_sided;
                            }) {
                                self.viewport
                                    .keep_camera_across_revision(prev_rev, &self.scene);
                                self.player.adopt_scene(&self.scene);
                            }
                        }
                    }
                }
                // A package opened away from its game shows flat slot colours:
                // say where the viewer looked for the skin.
                let untextured = materials.iter().filter(|m| m.texture.is_none()).count();
                if untextured > 0 && from_package {
                    let which = if untextured == materials.len() {
                        "No skin found".to_string()
                    } else {
                        format!("{untextured} of {} slots have no skin", materials.len())
                    };
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(format!(
                            "{which}: it is not in this package, beside it, or in its \
                             game's texture folders."
                        ))
                        .size(11.0)
                        .color(theme::text_dim()),
                    );
                    if let Some(path) = self.selected.as_ref().map(|s| s.path.clone()) {
                        if self.missing_skins.as_ref().map(|m| &m.0) != Some(&path) {
                            let (game, names) = loaders::missing_material_packages(&path);
                            self.missing_skins = Some((path, game, names));
                        }
                    }
                    if let Some((_, game, names)) = &self.missing_skins {
                        if !names.is_empty() {
                            ui.label(
                                RichText::new(
                                    "It may be in one of these. Find them on Unreal Archive:",
                                )
                                .size(11.0)
                                .color(theme::text_dim()),
                            );
                            ui.horizontal_wrapped(|ui| {
                                for name in names {
                                    let url = unrealizer_core::games::unreal_archive::package_url(
                                        *game, name,
                                    );
                                    ui.hyperlink_to(name, &url).on_hover_text(format!(
                                        "Open {url}\nPut the package in the game's Textures \
                                         folder or beside this file, then open it again."
                                    ));
                                }
                            });
                        }
                    }
                }
            });

        let Some(mesh) = self.scene.models().first().map(|m| m.mesh.clone()) else {
            return;
        };

        if !mesh.bones.is_empty() {
            egui::CollapsingHeader::new(format!("Skeleton ({})", mesh.bones.len()))
                .default_open(false)
                .show(ui, |ui| {
                    let mut children: Vec<Vec<usize>> = vec![Vec::new(); mesh.bones.len()];
                    let mut roots = Vec::new();
                    for (i, b) in mesh.bones.iter().enumerate() {
                        match b.parent {
                            Some(p) if p < mesh.bones.len() && p != i => children[p].push(i),
                            _ => roots.push(i),
                        }
                    }
                    let mut stack: Vec<(usize, usize)> =
                        roots.into_iter().rev().map(|r| (r, 0)).collect();
                    let mut shown = 0;
                    while let Some((i, depth)) = stack.pop() {
                        shown += 1;
                        if shown > 2000 || depth > 256 {
                            break;
                        }
                        let bone = &mesh.bones[i];
                        let (resp, ()) = details::clickable_row(ui, ("bone", i), false, |ui| {
                            ui.add_space(depth as f32 * 10.0);
                            ui.label(RichText::new(format!("• {}", bone.name)).size(12.0));
                        });
                        let parent = bone
                            .parent
                            .and_then(|p| mesh.bones.get(p))
                            .map_or("none (root)".to_string(), |p| p.name.clone());
                        resp.on_hover_text(format!(
                            "Bone {i} · parent: {parent}\nRight-click to copy its name."
                        ))
                        .context_menu(|ui| {
                            if ui.button("📋 Copy bone name").clicked() {
                                actions.push(DetailsAction::Copy(bone.name.clone()));
                                ui.close();
                            }
                        });
                        for &c in children[i].iter().rev() {
                            stack.push((c, depth + 1));
                        }
                    }
                });
        }

        if !mesh.animation_names.is_empty() {
            egui::CollapsingHeader::new(format!("Animations ({})", mesh.animation_names.len()))
                .default_open(false)
                .show(ui, |ui| match mesh.skin.as_ref() {
                    Some(skin) => {
                        for (i, a) in skin.animations.iter().enumerate() {
                            let playing = self.player.current == Some(i);
                            let label = format!("▶ {}  ({:.1}s)", a.name, a.duration);
                            let resp = ui
                                .selectable_label(playing, RichText::new(label).size(12.0))
                                .on_hover_text("Click to play. Right-click for more.");
                            if resp.clicked() {
                                actions.push(DetailsAction::PlayAnimation(i));
                            }
                            resp.context_menu(|ui| {
                                if ui.button("▶ Play").clicked() {
                                    actions.push(DetailsAction::PlayAnimation(i));
                                    ui.close();
                                }
                                if ui.button("📋 Copy name").clicked() {
                                    actions.push(DetailsAction::Copy(a.name.clone()));
                                    ui.close();
                                }
                            });
                        }
                    }
                    None => {
                        for name in &mesh.animation_names {
                            details::copyable_value(
                                ui,
                                RichText::new(format!("▶ {name}")).size(12.0),
                                name.clone(),
                                actions,
                            )
                            .on_hover_text(
                                "This model's animations are listed but not playable here. \
                                 Right-click to copy the name.",
                            );
                        }
                    }
                });
        }
    }

    fn output_log(&mut self, ui: &mut egui::Ui) {
        if !self.prefs.show_output_log {
            return;
        }
        let mut want_report = false;
        let mut hide_log = false;
        let mut open_folder: Option<PathBuf> = None;
        egui::Panel::bottom("output_log")
            .resizable(true)
            .default_size(120.0)
            .min_size(60.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::header_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("📋").color(theme::accent_warm()));
                        ui.label(
                            RichText::new("Activity Log")
                                .color(theme::text_bright())
                                .strong(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("Hide Activity Log")
                                .clicked()
                            {
                                hide_log = true;
                            }
                            if ui
                                .small_button("🐞 Report")
                                .on_hover_text("Report a problem (nothing is sent automatically)")
                                .clicked()
                            {
                                want_report = true;
                            }
                        });
                    });
                });
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| {
                                for line in &self.log {
                                    let (tag, color) = match line.level {
                                        LogLevel::Info => ("Log", theme::text()),
                                        LogLevel::Ok => ("Log", theme::ok()),
                                        LogLevel::Warn => ("Warning", theme::warn()),
                                        LogLevel::Error => ("Error", theme::error()),
                                    };
                                    let text = RichText::new(format!(
                                        "[{:>7.2}] LogUnrealizer: {tag}: {}",
                                        line.at, line.text
                                    ))
                                    .monospace()
                                    .size(11.5)
                                    .color(color);
                                    let Some(saved) = &line.saved else {
                                        ui.label(text);
                                        continue;
                                    };
                                    let r = ui
                                        .add(egui::Label::new(text).sense(egui::Sense::click()))
                                        .on_hover_text(
                                            "Double-click to open the folder. Right-click for more.",
                                        );
                                    if r.double_clicked() {
                                        open_folder = Some(saved.folder());
                                    }
                                    r.context_menu(|ui| {
                                        if ui.button("📂 Open folder").clicked() {
                                            open_folder = Some(saved.folder());
                                            ui.close();
                                        }
                                        if ui.button("📋 Copy path").clicked() {
                                            ui.ctx().copy_text(saved.path.display().to_string());
                                            ui.close();
                                        }
                                    });
                                    if let Some(next) = saved.next {
                                        ui.label(
                                            RichText::new(format!("           {next}"))
                                                .monospace()
                                                .size(11.5)
                                                .color(theme::accent_warm()),
                                        );
                                    }
                                }
                            });
                    });
            });
        if hide_log {
            self.prefs.show_output_log = false;
            self.prefs.save();
        }
        if want_report {
            self.open_report();
        }
        if let Some(dir) = open_folder {
            if let Err(e) = diagnostics::open_folder(&dir) {
                self.log(LogLevel::Warn, e);
            }
        }
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let mut toggle_log = false;
        egui::Panel::bottom("status")
            .frame(
                egui::Frame::new()
                    .fill(theme::bg_deep())
                    .inner_margin(egui::Margin::symmetric(8, 3)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let log_label = if !self.prefs.show_output_log && self.unread_log_alerts > 0 {
                        RichText::new(format!("📋 Log ({})", self.unread_log_alerts))
                            .size(11.0)
                            .color(theme::warn())
                    } else {
                        RichText::new("📋 Log").size(11.0).color(theme::text_dim())
                    };
                    if ui
                        .selectable_label(self.prefs.show_output_log, log_label)
                        .on_hover_text("Show or hide the Activity Log")
                        .clicked()
                    {
                        toggle_log = true;
                    }
                    ui.separator();
                    let text = match &self.loading {
                        Some(l) => format!("Loading {}…", file_name(&l.path)),
                        None if self.exporting_count > 0 => "Exporting…".to_string(),
                        None => match &self.active_view {
                            ActiveView::Mesh => {
                                format!("{} asset(s) in scene", self.scene.models().len())
                            }
                            ActiveView::Texture(tv) => {
                                format!(
                                    "Texture: {} ({}×{})",
                                    tv.tex.name, tv.tex.width, tv.tex.height
                                )
                            }
                            ActiveView::Audio(av) => {
                                format!("Audio: {} ({})", av.audio.name, av.audio.format)
                            }
                            ActiveView::Text(t) => {
                                format!("Document: {} ({})", t.name, t.language)
                            }
                        },
                    };
                    ui.label(RichText::new(text).size(11.0).color(theme::text_dim()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("Unrealizer {}", env!("CARGO_PKG_VERSION")))
                                .size(11.0)
                                .color(theme::text_dim()),
                        );
                        let now = self.started.elapsed().as_secs_f32();
                        if let Some((msg, at)) = &self.update_status {
                            if now - at < FEEDBACK_SECS {
                                ui.label(RichText::new(msg).size(11.0).color(theme::text_dim()));
                                ui.ctx()
                                    .request_repaint_after(std::time::Duration::from_secs(1));
                            }
                        }
                    });
                });
            });
        if toggle_log {
            self.prefs.show_output_log = !self.prefs.show_output_log;
            if self.prefs.show_output_log {
                self.unread_log_alerts = 0;
            }
            self.prefs.save();
        }
    }

    /// Keep the Content Browser's folder for the next start.
    fn remember_folder(&mut self) {
        let Some(root) = self.tree.root() else {
            return;
        };
        if self.prefs.last_folder.as_deref() != Some(root) && root.is_dir() {
            self.prefs.last_folder = Some(root.to_path_buf());
            self.prefs.save();
        }
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        for path in dropped {
            let ext = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            let picture = matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "hdr" | "exr");
            if self.photo.is_active() && picture {
                self.photo.set_background_file(&path);
                self.log(
                    LogLevel::Ok,
                    format!("Photo background: {}", path.display()),
                );
            } else {
                self.open_path(ctx, path);
            }
        }
    }

    fn draw_toasts(&mut self, ctx: &egui::Context) {
        let now = self.started.elapsed().as_secs_f32();
        if self.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(500));

        let mut dismiss: Option<usize> = None;
        let mut open_folder: Option<PathBuf> = None;
        let mut open_log = false;

        let area = egui::Area::new(egui::Id::unique("viewer_toasts"))
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -34.0))
            .show(ctx, |ui| {
                ui.set_max_width((ctx.content_rect().width() * 0.58).clamp(300.0, 620.0));
                for (i, toast) in self.toasts.iter().enumerate() {
                    let (accent, icon) = match toast.level {
                        LogLevel::Ok => (theme::ok(), "💾"),
                        LogLevel::Warn => (theme::warn(), "⚠"),
                        LogLevel::Error => (theme::error(), "⚠"),
                        LogLevel::Info => (theme::accent(), "📋"),
                    };
                    egui::Frame::new()
                        .fill(theme::bg_header())
                        .stroke(egui::Stroke::new(1.2, accent))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(icon).color(accent));
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new(&toast.text)
                                            .color(theme::text_bright())
                                            .size(12.5),
                                    );
                                    if let Some(next) = toast.saved.as_ref().and_then(|s| s.next) {
                                        ui.label(
                                            RichText::new(next)
                                                .color(theme::accent_warm())
                                                .size(11.5),
                                        );
                                    }
                                    ui.horizontal(|ui| {
                                        if let Some(saved) = &toast.saved {
                                            if ui
                                                .small_button("📂 Open folder")
                                                .on_hover_text(
                                                    "Open the saved folder in your file manager",
                                                )
                                                .clicked()
                                            {
                                                open_folder = Some(saved.folder());
                                                dismiss = Some(i);
                                            }
                                        }
                                        if matches!(toast.level, LogLevel::Warn | LogLevel::Error)
                                            && !self.prefs.show_output_log
                                            && ui
                                                .small_button("📋 View log")
                                                .on_hover_text("Open the Activity Log")
                                                .clicked()
                                        {
                                            open_log = true;
                                            dismiss = Some(i);
                                        }
                                    });
                                });
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::TOP),
                                    |ui| {
                                        if ui
                                            .small_button("×")
                                            .on_hover_text("Dismiss notification")
                                            .clicked()
                                        {
                                            dismiss = Some(i);
                                        }
                                    },
                                );
                            });
                        });
                    ui.add_space(4.0);
                }
            });

        // Pause auto-expiry while the user hovers over the toast so they can click its button.
        let hovering = ctx.rect_contains_pointer(area.response.layer_id, area.response.rect);
        if hovering {
            for t in &mut self.toasts {
                t.created_at = now;
            }
        }
        if let Some(idx) = dismiss {
            if idx < self.toasts.len() {
                self.toasts.remove(idx);
            }
        }
        if !hovering {
            self.toasts
                .retain(|t| now - t.created_at < TOAST_ACTION_SECS);
        }
        if open_log {
            self.prefs.show_output_log = true;
            self.unread_log_alerts = 0;
            self.prefs.save();
        }
        if let Some(dir) = open_folder {
            if let Err(e) = diagnostics::open_folder(&dir) {
                self.log(LogLevel::Warn, e);
            }
        }
    }
}

enum HomeAction {
    OpenFile,
    OpenFolder,
    OpenGame(PathBuf),
    OpenRecent(PathBuf),
    ClearRecent,
}

fn draw_home_screen(
    ui: &mut egui::Ui,
    games: &[(String, PathBuf)],
    recent: &[PathBuf],
    picker_busy: bool,
) -> Option<HomeAction> {
    let mut action = None;
    let avail = ui.available_size();
    let card_w = (avail.x - 48.0).clamp(280.0, 560.0);

    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.vertical_centered(|ui| {
                let top_pad = ((avail.y - 360.0) * 0.35).clamp(24.0, 96.0);
                ui.add_space(top_pad);
                egui::Frame::new()
                    .fill(theme::bg_panel())
                    .stroke(egui::Stroke::new(1.0, theme::border()))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(22))
                    .show(ui, |ui| {
                        ui.set_width(card_w);
                        ui.vertical(|ui| {
                            ui.label(
                                RichText::new("⚡ Welcome to Unrealizer")
                                    .size(20.0)
                                    .strong()
                                    .color(theme::text_bright()),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Explore 3D characters, weapons, maps, textures, and sounds from Unreal Engine games.",
                                )
                                .color(theme::text_dim()),
                            );
                            ui.add_space(14.0);

                            ui.horizontal_wrapped(|ui| {
                                let open_file_keys = Action::OpenFile.keys_text(ui.ctx());
                                let open_folder_keys = Action::OpenFolder.keys_text(ui.ctx());
                                let open_file = ui
                                    .add_enabled(
                                        !picker_busy,
                                        egui::Button::new(
                                            RichText::new("📂 Open File…")
                                                .strong()
                                                .color(egui::Color32::WHITE),
                                        )
                                        .fill(theme::accent())
                                        .min_size(egui::vec2(130.0, 32.0)),
                                    )
                                    .on_hover_text(format!(
                                        "Pick a game package, 3D model, texture, sound, or recipe ({open_file_keys})",
                                    ));
                                if open_file.clicked() {
                                    action = Some(HomeAction::OpenFile);
                                }
                                let open_folder = ui
                                    .add_enabled(
                                        !picker_busy,
                                        egui::Button::new("🗁 Open Folder…")
                                            .min_size(egui::vec2(130.0, 32.0)),
                                    )
                                    .on_hover_text(format!(
                                        "Pick a game or asset folder to browse on the left ({open_folder_keys})",
                                    ));
                                if open_folder.clicked() {
                                    action = Some(HomeAction::OpenFolder);
                                }
                            });

                            ui.add_space(14.0);
                            ui.separator();
                            ui.add_space(8.0);

                            ui.label(
                                RichText::new("YOUR DETECTED GAMES")
                                    .size(11.0)
                                    .strong()
                                    .color(theme::text_dim()),
                            );
                            ui.add_space(4.0);
                            if games.is_empty() {
                                ui.label(
                                    RichText::new(
                                        "No Unreal games detected automatically yet. Click Open Folder above or drop any game folder onto this window.",
                                    )
                                    .color(theme::text_dim()),
                                );
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    for (label, path) in games {
                                        if ui
                                            .button(format!("🎮 {label}"))
                                            .on_hover_text(format!(
                                                "Browse {label}\n{}",
                                                path.display()
                                            ))
                                            .clicked()
                                        {
                                            action = Some(HomeAction::OpenGame(path.clone()));
                                        }
                                    }
                                });
                            }

                            let recent_rows: Vec<&PathBuf> = recent.iter().take(5).collect();
                            if !recent_rows.is_empty() {
                                ui.add_space(12.0);
                                ui.separator();
                                ui.add_space(8.0);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("RECENT FILES")
                                            .size(11.0)
                                            .strong()
                                            .color(theme::text_dim()),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .small_button("Clear")
                                                .on_hover_text("Clear recent files list")
                                                .clicked()
                                            {
                                                action = Some(HomeAction::ClearRecent);
                                            }
                                        },
                                    );
                                });
                                ui.add_space(2.0);
                                for path in recent_rows {
                                    let name = file_name(path);
                                    let parent = path
                                        .parent()
                                        .and_then(|p| p.file_name())
                                        .map(|n| n.to_string_lossy().into_owned())
                                        .unwrap_or_default();
                                    let label = if parent.is_empty() {
                                        format!("📦 {name}")
                                    } else {
                                        format!("📦 {name}  ·  {parent}")
                                    };
                                    if ui
                                        .add(
                                            egui::Button::selectable(false, label)
                                                .truncate()
                                                .min_size(egui::vec2(ui.available_width(), 22.0)),
                                        )
                                        .on_hover_text(path.display().to_string())
                                        .clicked()
                                    {
                                        action = Some(HomeAction::OpenRecent(path.clone()));
                                    }
                                }
                            }

                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(
                                    "Tip: Drag & drop any game file here, or press Ctrl+K to search all commands.",
                                )
                                .size(11.5)
                                .color(theme::text_dim()),
                            );
                        });
                    });
            });
        });
    action
}

impl ViewerApp {
    fn quit_confirm_window(&mut self, ctx: &egui::Context) {
        if !self.confirm_quit {
            return;
        }
        if !self.has_unsaved_edits() {
            self.confirm_quit = false;
            return;
        }
        let mut items = self.dirty_text_names();
        items.extend(self.script.dirty_buffer_names());
        enum QuitAction {
            SaveAndQuit,
            DiscardAndQuit,
            Cancel,
        }
        let mut action = None;
        egui::Window::new("Unsaved changes")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label("You have unsaved edits:");
                for name in &items {
                    ui.label(RichText::new(format!("• {name}")).color(theme::warn()));
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Save & Quit").clicked() {
                        action = Some(QuitAction::SaveAndQuit);
                    }
                    if ui.button("Discard & Quit").clicked() {
                        action = Some(QuitAction::DiscardAndQuit);
                    }
                    if ui.button("Cancel").clicked() {
                        action = Some(QuitAction::Cancel);
                    }
                });
            });
        match action {
            Some(QuitAction::SaveAndQuit) => {
                self.try_save_and_quit(ctx);
            }
            Some(QuitAction::DiscardAndQuit) => {
                self.confirm_quit = false;
                self.allow_close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(QuitAction::Cancel) => {
                self.confirm_quit = false;
            }
            None => {}
        }
    }

    fn try_save_and_quit(&mut self, ctx: &egui::Context) {
        let text_ok = self.save_dirty_text();
        let script_ok = self.script.save_all_dirty();
        if text_ok && script_ok {
            self.confirm_quit = false;
            self.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if self.script.has_pending_file_conflict() {
            // Leave the quit modal and bring the user straight to the script
            // editor so the file-conflict dialog is visible and actionable.
            self.confirm_quit = false;
            self.workspace = Workspace::Script;
        }
    }
}

impl eframe::App for ViewerApp {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll_bridge(ctx, frame);
        if ctx.input(|i| i.viewport().close_requested())
            && !self.allow_close
            && self.has_unsaved_edits()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            ctx.request_repaint();
            self.confirm_quit = true;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_auto_ui_scale(&ctx);
        if let Some(n) = self.smoke_frames {
            ctx.request_repaint();
            if self.viewport.rendered_frames() >= n {
                tracing::info!(
                    "Smoke test passed: {n} frames rendered on {}",
                    self.gpu_adapter
                );
                self.smoke_frames = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        // Esc steps back one level: a dialog closes itself (see its window),
        // otherwise the texture view returns to its model, Photo Mode returns
        // to the Details panel, and the Map Builder drops its selection.
        let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape))
            && ctx.memory(|m| m.focused().is_none())
            && !egui::Popup::is_any_open(&ctx)
            && !self.report.open
            && !self.ai_setup.open
            && !self.print.open
            && !self.palette.open
            && !self.material_picker.open
            && !self.confirm_quit
            && !self.script.has_pending_file_conflict()
            && self.workspace == Workspace::Viewer;
        if esc {
            match &self.active_view {
                ActiveView::Texture(tv) if tv.back_to.is_some() => {
                    self.active_view = ActiveView::Mesh;
                }
                ActiveView::Mesh if self.right_tab == RightTab::Photo => {
                    self.right_tab = RightTab::Details;
                }
                ActiveView::Mesh if self.right_tab == RightTab::Movie => {
                    if !self.movie.escape() {
                        self.right_tab = RightTab::Details;
                    }
                }
                ActiveView::Mesh if self.right_tab == RightTab::Map => {
                    self.map_builder.deselect();
                }
                _ => {}
            }
        }
        self.poll_loads(&ctx);
        self.poll_exports();
        self.poll_file_picker(&ctx);
        let picker_events = self.material_picker.poll(&ctx);
        self.handle_material_picker_events(picker_events);
        self.poll_update();
        self.restore_after_map();
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        if self.player.tick(dt, &mut self.scene) {
            ctx.request_repaint();
        }
        self.photo
            .set_active(self.right_tab == RightTab::Photo, &mut self.viewport);
        let events = self
            .photo
            .sync(&mut self.scene, &mut self.player, &mut self.viewport);
        self.photo_events(events);
        self.movie
            .set_active(self.right_tab == RightTab::Movie, &mut self.viewport);
        let source = self.movie_source().map(|s| s.path.clone());
        let mut events =
            self.movie
                .sync(&ctx, &self.scene, source.as_deref(), &mut self.viewport, dt);
        events.extend(self.movie.shortcuts(&ctx, &self.scene, &self.viewport));
        self.movie_events(&ctx, events);
        self.handle_dropped_files(&ctx);
        self.remember_folder();

        self.dispatch_shortcuts(&ctx);
        self.menu_bar(ui);
        self.palette_window(&ctx);
        self.report_window(&ctx);
        self.ai_setup_window(&ctx);
        self.quit_confirm_window(&ctx);
        if self.workspace == Workspace::Script {
            egui::CentralPanel::no_frame().show(ui, |ui| self.script.ui(ui));
            return;
        }
        if self.script.has_pending_file_conflict() {
            self.script.draw_pending_file_conflict(&ctx);
        }
        self.status_bar(ui);
        self.content_browser(ui);
        self.details(ui, frame);
        self.output_log(ui);

        let mut logs: Vec<ViewLog> = Vec::new();
        let mut open_in_script: Option<PathBuf> = None;
        let mut open_recipe: Option<PathBuf> = None;
        let mut back_to_model = false;
        let mut proceed_pending = false;
        let mut apply_to_slot: Option<usize> = None;
        let model_slots = self.model_slot_names();
        let can_apply_texture =
            self.active_view.texture_source().is_some() && !model_slots.is_empty();

        let mut home_action: Option<HomeAction> = None;
        let show_home = matches!(self.active_view, ActiveView::Mesh)
            && self.right_tab == RightTab::Details
            && self.scene.models().is_empty()
            && !self.photo.is_active()
            && !self.map_shown
            && self.loading.is_none()
            && self.smoke_frames.is_none();
        let home_games = if show_home {
            self.tree.game_installs()
        } else {
            Vec::new()
        };
        let home_recent = if show_home {
            self.prefs.recent_files.clone()
        } else {
            Vec::new()
        };
        let picker_busy = self.file_picker.is_busy();

        egui::CentralPanel::no_frame()
            .frame(egui::Frame::new().fill(theme::bg_deep()))
            .show(ui, |ui| match &mut self.active_view {
                ActiveView::Mesh => {
                    theme::header_frame().show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal_wrapped(|ui| {
                            let upd = self.viewport.toolbar_with_prefs(
                                ui,
                                &self.scene,
                                Some(&mut self.prefs),
                            );
                            if upd.changed {
                                self.prefs.apply_to_options(&mut self.viewport.options);
                            }
                            if upd.commit {
                                self.prefs.save();
                            }
                            ui.separator();
                            if ui
                                .add_enabled(
                                    !self.scene.models().is_empty(),
                                    egui::Button::new("💾 Export 3D Model"),
                                )
                                .on_hover_text(
                                    "Save this 3D model as glTF (includes any texture swaps and current pose)",
                                )
                                .on_disabled_hover_text("Open a 3D model first to export it")
                                .clicked()
                            {
                                self.export_current_scene(&ctx);
                            }
                            if ui
                                .add_enabled(
                                    self.can_print(),
                                    egui::Button::new("⬇ 3D Print"),
                                )
                                .on_hover_text("Make a printable STL / 3MF / OBJ of this asset")
                                .on_disabled_hover_text(
                                    "Open a 3D model first to prepare it for 3D printing",
                                )
                                .clicked()
                            {
                                self.open_print(&ctx);
                            }
                        });
                    });
                    if show_home {
                        home_action = draw_home_screen(ui, &home_games, &home_recent, picker_busy);
                    } else {
                        let skin = self
                            .scene
                            .models()
                            .first()
                            .and_then(|m| m.mesh.skin.clone());
                        if skin.is_some() {
                            egui::Panel::bottom("transport")
                                .frame(theme::header_frame())
                                .show(ui, |ui| self.player.ui(ui, skin.as_deref()));
                        }
                        let rect = ui.available_rect_before_wrap();
                        self.viewport.ui(ui, frame, &self.scene);
                        if self.photo.is_active() {
                            self.photo.preview_ui(
                                ui,
                                frame,
                                rect,
                                &self.scene,
                                &self.viewport.camera,
                            );
                        }
                    }
                }
                ActiveView::Texture(tv) => {
                    apply_to_slot = draw_texture_view(
                        ui,
                        &ctx,
                        tv,
                        &mut logs,
                        &mut back_to_model,
                        if can_apply_texture { &model_slots } else { &[] },
                    );
                }
                ActiveView::Audio(av) => {
                    if draw_audio_view(ui, av, &mut logs) {
                        ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    }
                }
                ActiveView::Text(txt) => {
                    proceed_pending = draw_text_view(
                        ui,
                        &ctx,
                        txt,
                        &mut self.pending_load,
                        &mut logs,
                        &mut open_in_script,
                        &mut open_recipe,
                    );
                }
            });

        for item in logs {
            match item {
                ViewLog::Line(lvl, msg) => self.log(lvl, msg),
                ViewLog::Saved(saved) => self.log_saved(saved),
            }
        }
        if let Some(slot) = apply_to_slot {
            if let Some(req) = self.active_view.texture_source().cloned() {
                if self.has_dirty_text() {
                    self.defer_dirty_text(PendingTextAction::ApplyMaterial {
                        slot,
                        path: req.path,
                        object: req.object,
                        archive_entry: req.archive_entry,
                    });
                } else {
                    self.show_viewport();
                    self.material_picker.assign(
                        &ctx,
                        slot,
                        req.path,
                        req.object,
                        req.archive_entry,
                    );
                }
            }
        }
        if proceed_pending {
            if let Some(pending) = self.pending_load.take() {
                match pending {
                    PendingTextAction::Load(req) => self.spawn_load(&ctx, req),
                    PendingTextAction::ClearViewport => self.clear_viewport(),
                    PendingTextAction::OpenRecipe(path) => {
                        let _ = self.open_recipe_file(&path);
                    }
                    PendingTextAction::ApplyMaterial {
                        slot,
                        path,
                        object,
                        archive_entry,
                    } => {
                        self.show_viewport();
                        self.material_picker
                            .assign(&ctx, slot, path, object, archive_entry);
                    }
                    PendingTextAction::BuilderShow(event) => {
                        self.handle_builder_events(Some(&ctx), vec![event]);
                    }
                }
            }
        }
        if back_to_model {
            self.active_view = ActiveView::Mesh;
        }
        if let Some(p) = open_in_script {
            self.workspace = Workspace::Script;
            self.script.open_path(&ctx, &p);
        }
        if let Some(p) = open_recipe {
            let _ = self.open_recipe_file(&p);
        }
        if let Some(act) = home_action {
            match act {
                HomeAction::OpenFile => self.open_file_dialog(&ctx),
                HomeAction::OpenFolder => self.open_folder_dialog(&ctx),
                HomeAction::OpenGame(dir) => self.tree.open_game_install(dir),
                HomeAction::OpenRecent(path) => self.open_path(&ctx, path),
                HomeAction::ClearRecent => {
                    self.prefs.clear_recent();
                    self.prefs.save();
                }
            }
        }

        self.draw_toasts(&ctx);
        self.print_window(&ctx);
        let slot_names = self.model_slot_names();
        let picker_events = self.material_picker.ui(&ctx, &slot_names);
        self.handle_material_picker_events(picker_events);
        // Keep the viewport live while a load or export runs in the background.
        if self.loading.is_some() || self.exporting_count > 0 || self.material_picker.is_loading() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }
}

fn draw_texture_view(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    tv: &mut TextureViewState,
    logs: &mut Vec<ViewLog>,
    go_back: &mut bool,
    model_slots: &[String],
) -> Option<usize> {
    let mut apply_to_slot = None;
    tv.ensure_handle(ctx);
    theme::header_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            if let Some(mesh) = &tv.back_to {
                if ui
                    .button(format!("⬅ {mesh}"))
                    .on_hover_text("Back to the model (Esc)")
                    .clicked()
                {
                    *go_back = true;
                }
                ui.separator();
            }
            ui.label(
                RichText::new(&tv.tex.name)
                    .strong()
                    .color(theme::text_bright()),
            );
            if !model_slots.is_empty() {
                ui.separator();
                ui.menu_button("🎨 Apply to model", |ui| {
                    for (i, name) in model_slots.iter().enumerate() {
                        if ui.button(format!("Slot {i} ({name})")).clicked() {
                            apply_to_slot = Some(i);
                            ui.close();
                        }
                    }
                });
            }
            ui.separator();
            if ui.button("Fit").clicked() {
                tv.zoom = 0.0;
                tv.pan = egui::Vec2::ZERO;
            }
            if ui.button("100%").clicked() {
                tv.zoom = 1.0;
                tv.pan = egui::Vec2::ZERO;
            }
            if ui.button("−").clicked() {
                let cur = if tv.zoom <= 0.0 { 1.0 } else { tv.zoom };
                tv.zoom = (cur / 1.25).max(0.05);
            }
            if ui.button("+").clicked() {
                let cur = if tv.zoom <= 0.0 { 1.0 } else { tv.zoom };
                tv.zoom = (cur * 1.25).min(32.0);
            }
            ui.separator();
            for ch in ChannelMode::ALL {
                ui.selectable_value(&mut tv.channel, ch, ch.label());
            }
            ui.separator();
            ui.checkbox(&mut tv.checkerboard, "Checker");
            if tv.tex.mips.len() > 1 {
                ui.separator();
                let label = tv
                    .tex
                    .mips
                    .get(tv.mip)
                    .map(|m| format!("Mip {} ({}×{})", tv.mip, m.width, m.height))
                    .unwrap_or_else(|| format!("Mip {}", tv.mip));
                egui::ComboBox::from_id_salt("tex_mip")
                    .selected_text(label)
                    .show_ui(ui, |ui| {
                        for (i, m) in tv.tex.mips.iter().enumerate() {
                            ui.selectable_value(
                                &mut tv.mip,
                                i,
                                format!("Mip {i} ({}×{})", m.width, m.height),
                            );
                        }
                    });
            }
            ui.separator();
            if ui
                .button("💾 Save PNG")
                .on_hover_text("Save this mip to the exports folder")
                .clicked()
            {
                if let Some(img) = tv.tex.mips.get(tv.mip) {
                    logs.push(save_image_png(&tv.tex.name, img).into());
                }
            }
        });
    });

    let avail = ui.available_rect_before_wrap();
    let resp = ui.allocate_rect(avail, egui::Sense::click_and_drag());
    ui.painter().rect_filled(avail, 0.0, theme::bg_deep());

    if resp.hovered() {
        let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.01 {
            let factor = (1.0 + scroll * 0.002).clamp(0.5, 2.0);
            let cur = if tv.zoom <= 0.0 {
                let w = tv
                    .tex
                    .mips
                    .get(tv.mip)
                    .map_or(1.0, |m| m.width.max(1) as f32);
                let h = tv
                    .tex
                    .mips
                    .get(tv.mip)
                    .map_or(1.0, |m| m.height.max(1) as f32);
                ((avail.width() - 32.0) / w)
                    .min((avail.height() - 32.0) / h)
                    .clamp(0.05, 16.0)
            } else {
                tv.zoom
            };
            tv.zoom = (cur * factor).clamp(0.05, 32.0);
        }
    }
    if resp.dragged() {
        tv.pan += resp.drag_delta();
    }

    let (Some(handle), Some(mip)) = (&tv.handle, tv.tex.mips.get(tv.mip)) else {
        return apply_to_slot;
    };
    let size_px = egui::vec2(mip.width as f32, mip.height as f32);
    let scale = if tv.zoom <= 0.0 {
        ((avail.width() - 32.0) / size_px.x.max(1.0))
            .min((avail.height() - 32.0) / size_px.y.max(1.0))
            .max(0.05)
    } else {
        tv.zoom
    };
    let draw_size = size_px * scale;
    let center = avail.center() + tv.pan;
    let draw_rect = egui::Rect::from_center_size(center, draw_size);

    let painter = ui.painter_at(avail);
    if tv.checkerboard {
        let step = 12.0f32;
        let light = Color32::from_rgb(0x46, 0x46, 0x46);
        let dark = Color32::from_rgb(0x2C, 0x2C, 0x2C);
        painter.rect_filled(draw_rect, 0.0, dark);
        let cols = (draw_rect.width() / step).ceil() as i32;
        let rows = (draw_rect.height() / step).ceil() as i32;
        if cols * rows <= 20_000 {
            for r in 0..rows {
                for c in 0..cols {
                    if (r + c) % 2 == 0 {
                        let x0 = draw_rect.left() + c as f32 * step;
                        let y0 = draw_rect.top() + r as f32 * step;
                        let tile = egui::Rect::from_min_max(
                            egui::pos2(x0, y0),
                            egui::pos2(
                                (x0 + step).min(draw_rect.right()),
                                (y0 + step).min(draw_rect.bottom()),
                            ),
                        );
                        painter.rect_filled(tile, 0.0, light);
                    }
                }
            }
        }
    }
    painter.image(
        handle.id(),
        draw_rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
    painter.rect_stroke(
        draw_rect,
        0.0,
        egui::Stroke::new(1.0, theme::border()),
        egui::StrokeKind::Outside,
    );
    apply_to_slot
}

fn opt_arc_eq(a: &Option<Arc<ViewImage>>, b: &Option<Arc<ViewImage>>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => Arc::ptr_eq(x, y),
        (None, None) => true,
        _ => false,
    }
}

fn surface_matches(a: &Surface, b: &Surface) -> bool {
    a.roughness == b.roughness
        && a.metallic == b.metallic
        && a.emissive == b.emissive
        && opt_arc_eq(&a.metal_rough_map, &b.metal_rough_map)
        && opt_arc_eq(&a.emissive_map, &b.emissive_map)
        && opt_arc_eq(&a.reflection, &b.reflection)
        && opt_arc_eq(&a.reflection_mask, &b.reflection_mask)
}

fn material_matches(a: &ViewMaterial, b: &ViewMaterial) -> bool {
    a.name == b.name
        && a.base_color == b.base_color
        && a.masked == b.masked
        && a.blend_mode == b.blend_mode
        && a.alpha_cutoff == b.alpha_cutoff
        && a.unlit == b.unlit
        && a.one_sided == b.one_sided
        && opt_arc_eq(&a.texture, &b.texture)
        && opt_arc_eq(&a.normal_map, &b.normal_map)
        && surface_matches(&a.surface, &b.surface)
}

/// Save an image as PNG in the exports folder; the log line to show.
fn save_image_png(name: &str, img: &ViewImage) -> Result<crate::saved::Saved, String> {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stem = if clean.is_empty() {
        "texture"
    } else {
        clean.as_str()
    };
    let exports = crate::prefs::user_output_dir("exports");
    let dest = crate::photo::panel::unique_path(&exports.join(format!("{stem}.png")));
    if let Some(dir) = dest.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match image::RgbaImage::from_raw(img.width, img.height, img.pixels.clone()) {
        Some(buf) => match buf.save(&dest) {
            Ok(()) => Ok(crate::saved::Saved::new(
                format!("Saved {}", dest.display()),
                dest.clone(),
            )
            .next(crate::saved::NEXT_TEXTURE)),
            Err(e) => Err(format!("Save PNG failed: {e}")),
        },
        None => Err("Invalid RGBA buffer size".into()),
    }
}

fn draw_audio_view(ui: &mut egui::Ui, av: &mut AudioViewState, logs: &mut Vec<ViewLog>) -> bool {
    let playing = av.is_playing();
    theme::header_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("🔊 {}", av.audio.name))
                    .strong()
                    .color(theme::text_bright()),
            );
            theme::badge(ui, &av.audio.format, theme::family_color("Audio"));
            ui.separator();
            if playing {
                if ui.button("⏹ Stop").clicked() {
                    av.stop();
                }
            } else if ui.button("▶ Play").clicked() {
                if let Err(e) = av.play() {
                    logs.push(ViewLog::Line(LogLevel::Warn, e));
                }
            }
            if ui.button("💾 Save Audio").clicked() {
                let clean: String = av
                    .audio
                    .name
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                let stem = if clean.is_empty() {
                    "sound"
                } else {
                    clean.as_str()
                };
                let ext = if av.audio.extension.is_empty() {
                    "bin"
                } else {
                    av.audio.extension.as_str()
                };
                let exports = crate::prefs::user_output_dir("exports");
                let dest = exports.join(format!("{stem}.{ext}"));
                let dest = crate::photo::panel::unique_path(&dest);
                if let Some(dir) = dest.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                match std::fs::write(&dest, &av.audio.bytes) {
                    Ok(()) => logs.push(ViewLog::Saved(
                        crate::saved::Saved::new(format!("Saved {}", dest.display()), dest.clone())
                            .next(crate::saved::NEXT_SOUND),
                    )),
                    Err(e) => logs.push(ViewLog::Line(
                        LogLevel::Error,
                        format!("Save audio failed: {e}"),
                    )),
                }
            }
        });
    });

    let avail = ui.available_rect_before_wrap();
    let painter = ui.painter_at(avail);
    painter.rect_filled(avail, 0.0, theme::bg_deep());

    let wave_rect = avail.shrink2(egui::vec2(32.0, 64.0));
    if wave_rect.width() > 40.0 && wave_rect.height() > 40.0 {
        painter.rect_filled(wave_rect, 4.0, theme::bg_panel());
        painter.rect_stroke(
            wave_rect,
            4.0,
            egui::Stroke::new(1.0, theme::border()),
            egui::StrokeKind::Inside,
        );
        let mid_y = wave_rect.center().y;
        painter.line_segment(
            [
                egui::pos2(wave_rect.left() + 8.0, mid_y),
                egui::pos2(wave_rect.right() - 8.0, mid_y),
            ],
            egui::Stroke::new(1.0, theme::bg_widget()),
        );
        if av.audio.waveform.is_empty() {
            painter.text(
                wave_rect.center(),
                egui::Align2::CENTER_CENTER,
                format!(
                    "{} compressed payload ({} bytes)\nPress ▶ Play or Save Audio to export",
                    av.audio.format,
                    av.audio.bytes.len()
                ),
                egui::FontId::proportional(14.0),
                theme::text_dim(),
            );
        } else {
            let n = av.audio.waveform.len() as f32;
            let usable_w = (wave_rect.width() - 24.0).max(1.0);
            let bar_w = (usable_w / n).max(1.5);
            let half_h = (wave_rect.height() * 0.42).max(4.0);
            for (i, &peak) in av.audio.waveform.iter().enumerate() {
                let x = wave_rect.left() + 12.0 + (i as f32 + 0.5) * (usable_w / n);
                let h = (peak * half_h).max(2.0);
                let rect = egui::Rect::from_center_size(
                    egui::pos2(x, mid_y),
                    egui::vec2((bar_w * 0.72).max(1.0), h * 2.0),
                );
                painter.rect_filled(
                    rect,
                    1.0,
                    if playing {
                        theme::accent_warm()
                    } else {
                        theme::accent()
                    },
                );
            }
        }
    }
    playing
}

fn draw_text_view(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    txt: &mut ViewText,
    pending_load: &mut Option<PendingTextAction>,
    logs: &mut Vec<ViewLog>,
    open_in_script: &mut Option<PathBuf>,
    open_recipe: &mut Option<PathBuf>,
) -> bool {
    let dirty = txt.text != txt.saved;
    let save_shortcut =
        txt.path.is_some() && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S));
    let mut do_save = save_shortcut;
    let mut proceed_pending = false;

    theme::header_frame().show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal_wrapped(|ui| {
            let title = if dirty {
                format!("• {}", txt.name)
            } else {
                txt.name.clone()
            };
            ui.label(RichText::new(title).strong().color(theme::text_bright()));
            theme::badge(ui, &txt.language, theme::family_color("Config"));
            ui.separator();
            if txt.path.is_some()
                && ui
                    .add_enabled(dirty, egui::Button::new("💾 Save (Ctrl+S)"))
                    .clicked()
            {
                do_save = true;
            }
            if let Some(p) = &txt.path {
                if loaders::is_recipe_file(p) && ui.button("🔨 Open in Builder").clicked() {
                    *open_recipe = Some(p.clone());
                }
                if ui.button("📜 Open in Script Editor").clicked() {
                    *open_in_script = Some(p.clone());
                }
            }
            if let Some(next) = pending_load {
                let (prompt, save_lbl, discard_lbl) = match next {
                    PendingTextAction::Load(req) => (
                        format!("Open {}?", file_name(&req.path)),
                        "Save & Open",
                        "Discard & Open",
                    ),
                    PendingTextAction::ClearViewport => {
                        ("Clear viewport?".into(), "Save & Clear", "Discard & Clear")
                    }
                    PendingTextAction::OpenRecipe(path) => (
                        format!("Open {} in Builder?", file_name(path)),
                        "Save & Open",
                        "Discard & Open",
                    ),
                    PendingTextAction::ApplyMaterial { .. } => (
                        "Apply material to viewport?".into(),
                        "Save & Apply",
                        "Discard & Apply",
                    ),
                    PendingTextAction::BuilderShow(_) => (
                        "Show builder preview?".into(),
                        "Save & Show",
                        "Discard & Show",
                    ),
                };
                ui.separator();
                ui.label(RichText::new(prompt).color(theme::warn()));
                if ui.button(save_lbl).clicked() {
                    do_save = true;
                    proceed_pending = true;
                }
                if ui.button(discard_lbl).clicked() {
                    txt.text = txt.saved.clone();
                    proceed_pending = true;
                }
                if ui.button("Cancel").clicked() {
                    *pending_load = None;
                }
            }
        });
    });

    if do_save && txt.text != txt.saved {
        if let Some(p) = &txt.path {
            match unrealizer_core::files::write_atomic(p, txt.text.as_bytes()) {
                Ok(()) => {
                    txt.saved = txt.text.clone();
                    logs.push(ViewLog::Line(
                        LogLevel::Ok,
                        format!("Saved {}", p.display()),
                    ));
                }
                Err(e) => {
                    proceed_pending = false;
                    logs.push(ViewLog::Line(LogLevel::Error, format!("Save failed: {e}")));
                }
            }
        }
    }

    let editable = txt.path.is_some();
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if editable {
                ui.add_sized(
                    ui.available_size(),
                    egui::TextEdit::multiline(&mut txt.text)
                        .font(egui::TextStyle::Monospace)
                        .code_editor()
                        .desired_width(f32::INFINITY),
                );
            } else {
                let mut ro = txt.text.as_str();
                ui.add_sized(
                    ui.available_size(),
                    egui::TextEdit::multiline(&mut ro)
                        .font(egui::TextStyle::Monospace)
                        .code_editor()
                        .desired_width(f32::INFINITY),
                );
            }
        });
    proceed_pending
}

/// Keep drop-down menus scrollable when UI scale or small windows make them
/// taller than the viewport.
fn scrollable_menu_body(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    let max_h = (ui.ctx().content_rect().height() - 48.0).max(160.0);
    egui::ScrollArea::vertical()
        .max_height(max_h)
        .show(ui, add_contents);
}

fn recent_path(path: &Path) -> Option<PathBuf> {
    if path.as_os_str().is_empty() {
        return None;
    }
    std::path::absolute(path).ok()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Where the Content Browser starts: the repo's test assets when run from a
/// checkout, else the folder used last time, else the working folder when
/// it was started from a terminal, else the home folder.
fn default_folder(last: Option<&Path>) -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_default();
    let assets = cwd.join("test-assets");
    if assets.is_dir() {
        return assets;
    }
    if let Some(last) = last.filter(|p| p.is_dir()) {
        return last.to_path_buf();
    }
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf));
    match crate::prefs::home_dir() {
        Some(home) if started_from_menu(&cwd, exe_dir.as_deref()) => home,
        _ => cwd,
    }
}

/// A Start menu or desktop shortcut starts the viewer in its own install
/// folder, the drive root or System32, none of which hold anything to open.
fn started_from_menu(cwd: &Path, exe_dir: Option<&Path>) -> bool {
    cwd.as_os_str().is_empty()
        || cwd.parent().is_none()
        || exe_dir == Some(cwd)
        || cwd
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("system32"))
}

#[cfg(test)]
mod start_folder_tests {
    use super::*;

    #[test]
    fn shortcut_folders_count_as_started_from_menu() {
        let install = Path::new("/opt/unrealizer/bin");
        assert!(started_from_menu(install, Some(install)));
        assert!(started_from_menu(Path::new("/"), None));
        assert!(started_from_menu(Path::new(""), None));
        assert!(started_from_menu(
            Path::new("/c/Windows/System32"),
            Some(install)
        ));
        assert!(!started_from_menu(
            Path::new("/home/me/mods"),
            Some(install)
        ));
    }

    #[test]
    fn last_folder_wins_when_it_still_exists() {
        let dir = std::env::temp_dir();
        assert_eq!(default_folder(Some(&dir)), dir);
        let gone = dir.join("unrealizer-no-such-folder-9f2c");
        assert_ne!(default_folder(Some(&gone)), gone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    pub(super) fn app() -> ViewerApp {
        ViewerApp::with_profile(
            &eframe::CreationContext::_new_kittest(egui::Context::default()),
            Some(std::env::temp_dir()),
            ViewerPrefs {
                check_updates_on_startup: false,
                ..Default::default()
            },
            None,
        )
    }

    pub(super) fn request(path: &str) -> LoadRequest {
        LoadRequest {
            path: path.into(),
            object: None,
            archive_entry: None,
        }
    }

    pub(super) fn temp_dir() -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-viewer-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    pub(super) fn mesh(name: &str) -> ViewMesh {
        let mut mesh = ViewMesh::from_ir(
            &unrealizer_core::ir::IrSkeletalMesh::new(name),
            crate::scene::AssetKind::Character,
            name,
            &[],
        );
        mesh.positions = vec![[0., 0., -100.], [0., 0., 100.]];
        mesh.materials[0].name = name.into();
        mesh
    }

    fn dirty_text() -> ViewText {
        ViewText {
            name: "notes.json".into(),
            source: String::new(),
            path: Some("notes.json".into()),
            text: "edited".into(),
            saved: "original".into(),
            language: "JSON".into(),
        }
    }

    fn editor(
        text: ViewText,
        mut pending: Option<PendingTextAction>,
    ) -> Harness<'static, ViewText> {
        Harness::builder()
            .with_size([400., 560.])
            .with_accessibility_check(false)
            .build_ui_state(
                move |ui, text| {
                    draw_text_view(
                        ui,
                        &ui.ctx().clone(),
                        text,
                        &mut pending,
                        &mut vec![],
                        &mut None,
                        &mut None,
                    );
                },
                text,
            )
    }

    #[test]
    fn discard_restores_saved_text() {
        let mut h = editor(
            dirty_text(),
            Some(PendingTextAction::OpenRecipe("bad.recipe.json".into())),
        );
        h.get_by_label("Discard & Open").click();
        h.run();
        assert_eq!(h.state().text, "original");
        assert_eq!(h.state().saved, "original");
    }

    #[test]
    fn text_decisions_wrap_in_narrow_panel() {
        let mut text = dirty_text();
        text.name = format!("{}.json", "a".repeat(100));
        let h = editor(text, Some(PendingTextAction::ClearViewport));
        for label in ["Save & Clear", "Discard & Clear", "Cancel"] {
            let rect = h.get_by_label(label).rect();
            assert!(
                rect.left() >= 0. && rect.right() <= 400.,
                "{label}: {rect:?}"
            );
        }
    }

    #[test]
    fn clean_shortcut_preserves_external_edits() {
        let dir = temp_dir();
        let path = dir.join("notes.json");
        std::fs::write(&path, "external").unwrap();
        let mut text = dirty_text();
        text.path = Some(path.clone());
        text.text = text.saved.clone();
        let mut h = editor(text, None);
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        h.run();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "external");
        h.state_mut().text = "changed".into();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::S);
        h.run();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "changed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deferred_clear_reveals_viewer() {
        let mut app = app();
        app.active_view = ActiveView::Text(dirty_text());
        app.workspace = Workspace::Script;
        app.run_action(&egui::Context::default(), Action::ClearViewport);
        assert!(app.workspace == Workspace::Viewer);
        assert!(matches!(
            app.pending_load,
            Some(PendingTextAction::ClearViewport)
        ));
    }

    #[test]
    fn map_refresh_keeps_dirty_editor() {
        let mut app = app();
        app.handle_map_events(vec![MapEvent::Show(vec![])]);
        app.active_view = ActiveView::Text(dirty_text());
        app.handle_map_events(vec![MapEvent::Show(vec![(
            Arc::new(mesh("map")),
            glam::Mat4::IDENTITY,
        )])]);
        assert_eq!(app.scene.models()[0].mesh.name, "map");
        assert!(app.has_unsaved_edits());
        assert!(matches!(app.active_view, ActiveView::Text(t) if t.text == "edited"));
    }

    #[test]
    fn map_assignment_cannot_follow_restored_mesh() {
        let mut app = app();
        app.scene.set_single(mesh("original"));
        app.active_view = ActiveView::Text(dirty_text());
        app.handle_map_events(vec![MapEvent::Show(vec![(
            Arc::new(mesh("map")),
            glam::Mat4::IDENTITY,
        )])]);
        assert!(app.has_dirty_text());
        app.defer_dirty_text(PendingTextAction::ApplyMaterial {
            slot: 0,
            path: "skin.png".into(),
            object: None,
            archive_entry: None,
        });
        assert_eq!(app.scene.models()[0].mesh.materials[0].name, "original");
        assert!(app.pending_load.is_none());
        assert!(app.has_dirty_text());
    }

    #[test]
    fn restores_invalidate_bridge_materials() {
        let mut app = app();
        app.scene.set_single(mesh("original"));
        app.handle_map_events(vec![MapEvent::Show(vec![])]);
        let map_gen = app.model_gen;
        app.restore_after_map();
        assert_ne!(app.model_gen, map_gen);
        app.handle_print_actions(vec![PrintAction::ShowPreview(Box::new(mesh("preview")))]);
        let preview_gen = app.model_gen;
        app.handle_print_actions(vec![PrintAction::RestoreAsset]);
        assert_ne!(app.model_gen, preview_gen);
    }

    #[test]
    fn clear_forgets_print_preview() {
        let mut app = app();
        app.scene.set_single(mesh("original"));
        app.handle_print_actions(vec![PrintAction::ShowPreview(Box::new(mesh("preview")))]);
        app.clear_viewport();
        app.handle_print_actions(vec![PrintAction::RestoreAsset]);
        assert!(app.scene.models().is_empty());
    }

    #[test]
    fn builder_viewport_clears_stashed_print_preview_and_drops_inflight_load() {
        let mut app = app();
        app.scene.set_single(mesh("original"));
        app.handle_print_actions(vec![PrintAction::ShowPreview(Box::new(mesh("preview")))]);
        assert!(app.stashed_scene.is_some());

        let req = request("stale.ukx");
        app.selected = Some(req.clone());
        app.loading = Some(req.clone());
        app.open_with = Some((req.clone(), OpenWith::Photo));
        app.autoplay = Some(req.clone());
        let old_gen = app.load_gen;
        let mix = ShownMix::new(
            "Mix",
            unrealizer_core::recipe_file::RecipeFile::parse(
                r#"{"format":"unrealizer-recipe","version":1,"kind":"character","meta":{},"recipe":{"name":"Mix","base":"a","parts":[],"sources":{}}}"#,
            ),
        );
        app.show_builder_viewport(mix.clone());
        app.scene.set_single(mesh("builder"));

        assert!(app.stashed_scene.is_none());
        assert!(app.loading.is_none());
        assert!(app.open_with.is_none());
        assert!(app.autoplay.is_none());
        assert!(app.selected.as_ref() == Some(&req));
        assert_eq!(app.shown_mix, mix);

        app.handle_print_actions(vec![PrintAction::RestoreAsset]);
        assert_eq!(app.scene.models()[0].mesh.name, "builder");

        app.tx
            .send((old_gen, req, Ok(LoadedAsset::Mesh(mesh("stale"))), 0.0))
            .unwrap();
        app.poll_loads(&egui::Context::default());
        assert_eq!(app.scene.models()[0].mesh.name, "builder");
        assert_eq!(app.shown_mix, mix);
    }

    #[test]
    fn browser_autoplay_arms_loose_and_archive_audio_and_clears_on_non_audio() {
        let mut app = app();
        let wav = PathBuf::from("boom.wav");
        app.arm_browser_autoplay(&wav, None, None);
        assert_eq!(
            app.autoplay.as_ref().map(|r| r.path.as_path()),
            Some(wav.as_path())
        );

        let pak = PathBuf::from("Game.pak");
        app.arm_browser_autoplay(&pak, None, Some("Sounds/Hit.uasset"));
        assert_eq!(
            app.autoplay
                .as_ref()
                .and_then(|r| r.archive_entry.as_deref()),
            Some("Sounds/Hit.uasset")
        );

        let hero = PathBuf::from("hero.ukx");
        app.arm_browser_autoplay(&hero, None, None);
        assert!(app.autoplay.is_none());

        let req = request("mesh.uasset");
        app.selected = Some(req.clone());
        app.arm_browser_autoplay(&req.path, None, Some("Mesh.uasset"));
        app.selected = Some(LoadRequest {
            path: req.path.clone(),
            object: None,
            archive_entry: Some("Mesh.uasset".into()),
        });
        let selected = app.selected.clone().unwrap();
        app.tx
            .send((
                app.load_gen,
                selected,
                Ok(LoadedAsset::Text(ViewText {
                    name: "note".into(),
                    source: "test".into(),
                    path: None,
                    text: "hi".into(),
                    saved: "hi".into(),
                    language: "TXT".into(),
                })),
                0.0,
            ))
            .unwrap();
        app.poll_loads(&egui::Context::default());
        assert!(app.autoplay.is_none());
    }

    #[test]
    fn clear_allows_immediate_reopen() {
        let mut app = app();
        let ctx = egui::Context::default();
        let dir = temp_dir();
        let mut req = request("pending.json");
        req.path = dir.join(&req.path);
        std::fs::write(&req.path, "{}").unwrap();
        app.prefs.push_recent(&req.path);
        app.loading = Some(req.clone());
        app.clear_viewport();
        assert!(app.loading.is_none());
        app.spawn_load(&ctx, req.clone());
        assert!(app.selected == Some(req));
        let result = app
            .rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        app.tx.send(result).unwrap();
        app.poll_loads(&ctx);
        assert!(matches!(app.active_view, ActiveView::Text(t) if t.text == "{}"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_load_cannot_replace_reopened_path() {
        let mut app = app();
        let mut req = request("a.gltf");
        req.path = std::path::absolute(req.path).unwrap();
        app.prefs.push_recent(&req.path);
        app.selected = Some(req.clone());
        app.loading = Some(req.clone());
        app.load_gen = 3;
        for (generation, name) in [(3, "new"), (1, "old")] {
            app.tx
                .send((
                    generation,
                    req.clone(),
                    Ok(LoadedAsset::Mesh(mesh(name))),
                    0.,
                ))
                .unwrap();
        }
        app.poll_loads(&egui::Context::default());
        assert_eq!(app.scene.models()[0].mesh.name, "new");
    }

    #[test]
    fn bad_recipe_keeps_the_running_load() {
        let mut app = app();
        let dir = temp_dir();
        let path = dir.join("bad.recipe.json");
        std::fs::write(&path, "not a recipe").unwrap();
        app.loading = Some(request("a.gltf"));
        let generation = app.load_gen;
        assert!(app.open_recipe_file(&path).is_err());
        assert!(app.loading == Some(request("a.gltf")) && app.load_gen == generation);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recipe_over_an_unsaved_mix_needs_a_second_open() {
        let sample = "HumanFemaleA.ukx";
        let Some(sample) =
            unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), sample)
        else {
            return;
        };
        let dir = temp_dir();
        let path = dir.join("new.recipe.json");
        let recipe = r#"{"name":"New","base":"a","sources":{"a":{"package":"gone.ukx"}}}"#;
        std::fs::write(&path, recipe).unwrap();
        let mut app = app();
        app.builder
            .add_source(&sample, Some("MercFemaleB"))
            .unwrap();
        let ask = app.open_recipe_file(&path).unwrap_err();
        assert!(ask.contains("unsaved changes"), "{ask}");
        assert!(app.selected.is_none());
        let gone = app.open_recipe_file(&path).unwrap_err();
        assert!(!gone.contains("unsaved changes"), "{gone}");
        assert!(app.selected == Some(request(path.to_str().unwrap())));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opening_an_archive_starts_no_load() {
        let dir = temp_dir();
        let path = dir.join("Game.pak");
        std::fs::write(&path, "pak").unwrap();
        let mut app = app();
        app.prefs.push_recent(&path); // So that nothing is saved.
        app.open_path(&egui::Context::default(), path);
        assert!(app.loading.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn print_makes_the_mix_that_is_shown() {
        let mut app = app();
        app.selected = Some(request("old.ukx"));
        app.show_loaded_model(mesh("Old"), &request("old.ukx"));
        let mix = ShownMix {
            name: "Hero".into(),
            json: "{}".into(),
        };
        let show = BuilderEvent::Show {
            mesh: Box::new(mesh("Hero")),
            keep_camera: false,
            mix: Some(mix.clone()),
        };
        app.active_view = ActiveView::Text(dirty_text());
        app.handle_builder_events(None, vec![show]);
        assert_eq!(app.shown_mix, None);
        let Some(PendingTextAction::BuilderShow(show)) = app.pending_load.take() else {
            panic!("the unsaved text comes first");
        };
        app.active_view = ActiveView::Mesh;
        app.handle_builder_events(None, vec![show]);
        assert_eq!(app.shown_mix, Some(mix));
        assert!(app.model_source.is_none());
        assert!(app.movie_source().is_none());
        assert!(app.action_state(Action::Print3d).is_ok());
        app.show_loaded_model(mesh("New"), &request("new.ukx"));
        assert_eq!(app.shown_mix, None);
    }

    #[test]
    fn recent_path_keeps_start_directory() {
        let mut prefs = ViewerPrefs::default();
        prefs.push_recent(&recent_path(Path::new("notes.json")).unwrap());
        let saved = serde_json::to_string(&prefs).unwrap();
        let prefs: ViewerPrefs = serde_json::from_str(&saved).unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            cwd.join("other").join(&prefs.recent_files[0]),
            cwd.join("notes.json")
        );
    }

    #[test]
    fn movie_uses_model_after_material_swap() {
        let mut app = app();
        let mut model = request("hero.ukx");
        model.object = Some(PackageEntry {
            name: "Hero".into(),
            class: "SkeletalMesh".into(),
            export_index: None,
        });
        app.show_loaded_model(mesh("Hero"), &model);
        app.selected = Some(request("red.png"));
        assert!(app.movie_source() == Some(&model));
        app.map_shown = true;
        assert!(app.movie_source() == app.selected.as_ref());
    }

    fn texture() -> ViewTexture {
        ViewTexture {
            name: "red".into(),
            source: "red.png".into(),
            width: 65,
            height: 1,
            format: "RGBA".into(),
            shader_summary: None,
            mips: vec![ViewImage {
                name: "red".into(),
                width: 65,
                height: 1,
                pixels: [255, 0, 0, 255].repeat(65),
            }],
        }
    }

    #[test]
    fn display_shrinks_only_gpu_copy() {
        let ctx = egui::Context::default();
        ctx.input_mut(|i| i.max_texture_side = 64);
        let mut view = TextureViewState::new(texture(), None);
        let original = view.tex.mips[0].clone();
        view.ensure_handle(&ctx);
        assert_eq!(view.handle.as_ref().unwrap().size(), [64, 1]);
        assert_eq!(view.tex.mips[0], original);
        let mut app = app();
        let mut model = mesh("hero");
        model.materials[0].texture = Some(Arc::new(original));
        app.scene.set_single(model);
        app.refresh_thumbnails(&ctx);
        assert_eq!(app.thumbnails[0].as_ref().unwrap().size(), [64, 1]);
    }

    #[test]
    fn restored_texture_keeps_its_request() {
        let mut app = app();
        let mut red = request("red.png");
        red.path = std::path::absolute(red.path).unwrap();
        app.prefs.push_recent(&red.path);
        app.selected = Some(red.clone());
        app.loading = Some(red.clone());
        let result = Ok(LoadedAsset::Texture(texture()));
        app.tx
            .send((app.load_gen, red.clone(), result, 0.))
            .unwrap();
        app.poll_loads(&egui::Context::default());
        app.handle_map_events(vec![MapEvent::Show(vec![])]);
        app.selected = Some(request("blue.png"));
        app.restore_after_map();
        assert!(app.active_view.texture_source() == Some(&red));
    }

    #[test]
    fn save_and_quit_conflict_surfaces_script_workspace() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-save-quit-conflict-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Hero.uc");
        std::fs::write(&path, "class Hero extends Actor;\n").unwrap();

        let ctx = egui::Context::default();
        let mut app = app();
        app.script.open_path(&ctx, &path);
        // Edit the buffer in memory while another program modifies the file on disk.
        app.script
            .set_active_text_for_test("class Hero extends Pawn;\n");
        std::fs::write(&path, "class Hero extends Bot;\n").unwrap();

        app.workspace = Workspace::Viewer;
        app.confirm_quit = true;
        app.try_save_and_quit(&ctx);

        assert!(!app.allow_close);
        assert!(app.script.has_pending_file_conflict());
        assert!(!app.confirm_quit);
        assert!(app.workspace == Workspace::Script);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "class Hero extends Bot;\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_mesh_loads_restore_stashed_print_preview_scene() {
        let ctx = egui::Context::default();
        let dir =
            std::env::temp_dir().join(format!("unrealizer-preview-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let uc = dir.join("Hero.uc");
        std::fs::write(&uc, "class Hero extends Actor;\n").unwrap();

        let make_non_mesh = || {
            vec![
                LoadedAsset::Texture(texture()),
                LoadedAsset::Audio(ViewAudio {
                    name: "blip".into(),
                    source: "blip.wav".into(),
                    format: "PCM".into(),
                    extension: "wav".into(),
                    bytes: vec![0; 4],
                    sample_rate: Some(8000),
                    channels: Some(1),
                    duration_secs: Some(0.01),
                    playback_wav: None,
                    waveform: Vec::new(),
                }),
                LoadedAsset::Text(ViewText {
                    name: "notes.txt".into(),
                    source: "notes.txt".into(),
                    path: Some(dir.join("notes.txt")),
                    text: "hello".into(),
                    saved: "hello".into(),
                    language: "TXT".into(),
                }),
                LoadedAsset::Script {
                    path: uc.clone(),
                    class: None,
                },
            ]
        };

        for asset in make_non_mesh() {
            let mut app = app();
            app.scene.set_single(mesh("original"));
            app.handle_print_actions(vec![PrintAction::ShowPreview(Box::new(mesh("preview")))]);
            assert_eq!(app.scene.models()[0].mesh.name, "preview");
            assert!(app.stashed_scene.is_some());
            let req = request("asset");
            app.selected = Some(req.clone());
            app.tx.send((app.load_gen, req, Ok(asset), 0.0)).unwrap();
            app.poll_loads(&ctx);
            assert!(app.stashed_scene.is_none());
            assert_eq!(app.scene.models()[0].mesh.name, "original");
        }

        for asset in make_non_mesh() {
            let mut app = app();
            app.scene.set_single(mesh("original"));
            app.handle_print_actions(vec![PrintAction::ShowPreview(Box::new(mesh("preview")))]);
            assert!(app.stashed_scene.is_some());
            app.install_bridge_loaded_asset(&ctx, request("asset"), "asset", asset, 0.0);
            assert!(app.stashed_scene.is_none());
            assert_eq!(app.scene.models()[0].mesh.name, "original");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wav_player_candidates_keep_mpv_fallback() {
        let wav: Vec<&str> = audio_player_candidates("wav")
            .into_iter()
            .map(|(bin, _)| bin)
            .collect();
        let ogg: Vec<&str> = audio_player_candidates("ogg")
            .into_iter()
            .map(|(bin, _)| bin)
            .collect();
        assert!(wav.contains(&"aplay"), "{wav:?}");
        assert!(wav.contains(&"mpv"), "{wav:?}");
        assert!(!ogg.contains(&"aplay"), "{ogg:?}");
        assert!(ogg.contains(&"mpv"), "{ogg:?}");
    }
}
