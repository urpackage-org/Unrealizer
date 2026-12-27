// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Token-authenticated local TCP bridge connecting external agents (`unrealizer mcp`)
//! to a live `unrealizer-viewer` window.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use eframe::egui;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::loaders::{self, PackageEntry};

pub const BRIDGE_FILE_ENV: &str = "UNREALIZER_VIEWER_BRIDGE_FILE";
pub const NO_BRIDGE_ENV: &str = "UNREALIZER_VIEWER_NO_BRIDGE";

const BRIDGE_VERSION: u32 = 1;
const MAX_CONCURRENT_CONNS: usize = 8;
const MAX_REQUEST_BYTES: u64 = 1_048_576; // 1 MiB
const MAX_RESPONSE_BYTES: u64 = 32 * 1024 * 1024; // 32 MiB
const PRE_AUTH_DEADLINE: Duration = Duration::from_secs(2);
const PRE_AUTH_CHUNK_TIMEOUT: Duration = Duration::from_millis(500);
const SOCKET_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_UI_REPLY_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_UI_REPLY_TIMEOUT: Duration = Duration::from_secs(3600);

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Location of the bridge discovery file (`viewer-bridge.json`).
pub fn default_bridge_file() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(BRIDGE_FILE_ENV).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    Some(
        crate::prefs::config_base_dir()?
            .join("unrealizer")
            .join("viewer-bridge.json"),
    )
}

/// True when `UNREALIZER_VIEWER_NO_BRIDGE` disables starting the bridge server.
pub fn bridge_disabled_by_env() -> bool {
    std::env::var(NO_BRIDGE_ENV).is_ok_and(|v| {
        let s = v.trim().to_ascii_lowercase();
        matches!(s.as_str(), "1" | "true" | "yes" | "on")
    })
}

/// Session discovery file written by a running `unrealizer-viewer`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BridgeInfo {
    pub version: u32,
    pub pid: u32,
    pub addr: String,
    pub token: String,
    pub started_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeRequest {
    pub token: String,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    pub command: BridgeCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum BridgeCommand {
    Ping,
    Status,
    Open {
        path: String,
        #[serde(default)]
        object: Option<String>,
        #[serde(default)]
        class: Option<String>,
        #[serde(default)]
        archive_entry: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ue: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usmap: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aes_key: Option<String>,
    },
    Camera {
        #[serde(default)]
        action: Option<String>,
        #[serde(default)]
        preset: Option<String>,
        #[serde(default)]
        yaw_deg: Option<f32>,
        #[serde(default)]
        pitch_deg: Option<f32>,
        #[serde(default)]
        distance: Option<f32>,
        #[serde(default)]
        fov_deg: Option<f32>,
        #[serde(default)]
        target: Option<[f32; 3]>,
        #[serde(default)]
        orbit_deg: Option<[f32; 2]>,
    },
    View {
        #[serde(default)]
        shading: Option<String>,
        #[serde(default)]
        backdrop: Option<String>,
        #[serde(default)]
        lighting: Option<String>,
        #[serde(default)]
        exposure: Option<f32>,
        #[serde(default)]
        show_grid: Option<bool>,
        #[serde(default)]
        show_bones: Option<bool>,
        #[serde(default)]
        tab: Option<String>,
        #[serde(default)]
        clear: Option<bool>,
    },
    SetMaterial {
        slot: usize,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        object: Option<String>,
        #[serde(default)]
        class: Option<String>,
        #[serde(default)]
        archive_entry: Option<String>,
        #[serde(default)]
        reset: Option<bool>,
        #[serde(default)]
        base_color: Option<[f32; 4]>,
        #[serde(default)]
        blend_mode: Option<String>,
        #[serde(default)]
        alpha_cutoff: Option<f32>,
        #[serde(default)]
        unlit: Option<bool>,
        #[serde(default)]
        roughness: Option<f32>,
        #[serde(default)]
        metallic: Option<f32>,
        #[serde(default)]
        emissive: Option<[f32; 3]>,
    },
    Animation {
        #[serde(default)]
        animation: Option<String>,
        #[serde(default)]
        index: Option<usize>,
        #[serde(default)]
        stop: Option<bool>,
        #[serde(default)]
        time: Option<f32>,
        #[serde(default)]
        frame: Option<f32>,
        #[serde(default)]
        playing: Option<bool>,
        #[serde(default)]
        speed: Option<f32>,
        #[serde(default)]
        looping: Option<bool>,
    },
    Screenshot {
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
        #[serde(default)]
        transparent: Option<bool>,
    },
    ExportGltf {
        output_dir: String,
        #[serde(default)]
        name: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeResponse {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl BridgeResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            error: None,
            data: Some(data),
        }
    }

    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            data: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectedAssetSnapshot {
    pub path: String,
    pub object: Option<String>,
    pub class: Option<String>,
    pub archive_entry: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaterialSlotSnapshot {
    pub slot: usize,
    pub name: String,
    pub has_texture: bool,
    pub texture_name: Option<String>,
    pub texture_size: Option<[u32; 2]>,
    pub has_normal_map: bool,
    pub blend_mode: String,
    pub masked: bool,
    pub alpha_cutoff: f32,
    pub unlit: bool,
    pub base_color: [f32; 4],
    pub roughness: f32,
    pub metallic: f32,
    pub emissive: [f32; 3],
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnimationInfoSnapshot {
    pub index: usize,
    pub name: String,
    pub duration: f32,
    pub frame_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnimPlayerSnapshot {
    pub current_index: Option<usize>,
    pub current_name: Option<String>,
    pub time: f32,
    pub duration: Option<f32>,
    pub playing: bool,
    pub speed: f32,
    pub looping: bool,
    pub animation_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CameraSnapshot {
    pub target: [f32; 3],
    pub yaw_deg: f32,
    pub pitch_deg: f32,
    pub distance: f32,
    pub fov_deg: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RenderOptionsSnapshot {
    pub shading: String,
    pub backdrop: String,
    pub lighting: String,
    pub exposure: f32,
    pub show_grid: bool,
    pub show_bones: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SceneSnapshot {
    pub model_count: usize,
    pub name: String,
    pub kind: String,
    pub source: String,
    pub vertex_count: usize,
    pub triangle_count: usize,
    pub bone_count: usize,
    pub morph_target_count: usize,
    pub bounds: Option<([f32; 3], [f32; 3])>,
    pub materials: Vec<MaterialSlotSnapshot>,
    pub animations: Vec<AnimationInfoSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntrySnapshot {
    pub level: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ViewerStateSnapshot {
    pub running: bool,
    pub pid: u32,
    pub workspace: String,
    pub right_tab: String,
    pub active_view: String,
    pub loading: bool,
    pub gpu_adapter: String,
    pub selected: Option<SelectedAssetSnapshot>,
    pub scene: Option<SceneSnapshot>,
    pub animation: AnimPlayerSnapshot,
    pub camera: CameraSnapshot,
    pub render: RenderOptionsSnapshot,
    pub recent_logs: Vec<LogEntrySnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScreenshotData {
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
    pub mesh: Option<String>,
    pub camera: CameraSnapshot,
}

/// Generate a cryptographically random 256-bit (64 hex chars) session secret.
pub fn generate_token() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| {
        std::io::Error::other(format!("OS CSPRNG unavailable for bridge token: {e}"))
    })?;
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Constant-time byte slice equality to prevent timing leaks on the bearer token.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Atomically write [`BridgeInfo`] to disk (`0o600` + `create_new` on Unix).
pub fn write_bridge_info(path: &Path, info: &BridgeInfo) -> std::io::Result<()> {
    if let Some(parent) = crate::prefs::non_empty_parent(path) {
        std::fs::create_dir_all(parent)?;
    }
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("viewer-bridge.json");
    let nonce_hint = &info.token[..info.token.len().min(8)];
    let tmp = path.with_file_name(format!(
        "{file_name}.tmp.{}.{seq}.{nonce_hint}",
        std::process::id()
    ));
    let json = serde_json::to_string_pretty(info)
        .map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = rename_with_win_retry(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn rename_with_win_retry(tmp: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..5 {
            match std::fs::rename(tmp, path) {
                Ok(()) => return Ok(()),
                Err(e)
                    if attempt < 4
                        && (e.kind() == ErrorKind::PermissionDenied
                            || e.raw_os_error() == Some(32)) =>
                {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(e) => return Err(e),
            }
        }
    }
    std::fs::rename(tmp, path)
}

/// Delete `path` only if it still belongs to `(pid, token)`.
pub fn remove_bridge_info_if_matching(path: &Path, pid: u32, token: &str) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<BridgeInfo>(&raw) else {
        return;
    };
    if parsed.pid == pid && ct_eq(parsed.token.as_bytes(), token.as_bytes()) {
        let _ = std::fs::remove_file(path);
    }
}

/// Read the bridge discovery file from an explicit path or [`default_bridge_file`].
pub fn read_bridge_info(path: Option<&Path>) -> anyhow::Result<BridgeInfo> {
    let resolved = match path {
        Some(p) => p.to_path_buf(),
        None => default_bridge_file().context(
            "could not locate bridge discovery path (HOME/XDG_CONFIG_HOME/APPDATA unset)",
        )?,
    };
    let raw = std::fs::read_to_string(&resolved).with_context(|| {
        format!(
            "unrealizer-viewer bridge file not found at {} (launch unrealizer-viewer or call unrealizer_viewer_open with launch=true)",
            resolved.display()
        )
    })?;
    let info: BridgeInfo = serde_json::from_str(&raw).with_context(|| {
        format!(
            "invalid unrealizer-viewer bridge file at {}",
            resolved.display()
        )
    })?;
    Ok(info)
}

/// Send one command over the loopback TCP bridge and wait for its JSON response.
pub fn send_command(
    info: &BridgeInfo,
    command: BridgeCommand,
    timeout: Duration,
) -> anyhow::Result<BridgeResponse> {
    let addr: SocketAddr = info
        .addr
        .parse()
        .with_context(|| format!("invalid bridge address `{}`", info.addr))?;
    if !addr.ip().is_loopback() {
        bail!("refusing non-loopback bridge address `{addr}`");
    }
    let timeout = timeout.clamp(Duration::from_millis(200), MAX_UI_REPLY_TIMEOUT);
    let connect_timeout = timeout.min(Duration::from_secs(5));
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .with_context(|| format!("could not connect to unrealizer-viewer at {addr}"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let req = BridgeRequest {
        token: info.token.clone(),
        timeout_ms: Some(timeout.as_millis() as u64),
        command,
    };
    let mut payload = serde_json::to_vec(&req)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;

    let mut line = Vec::new();
    let mut reader = BufReader::new(stream.take(MAX_RESPONSE_BYTES + 1));
    let n = reader
        .read_until(b'\n', &mut line)
        .context("failed to read response from unrealizer-viewer")?;
    if n == 0 {
        bail!("unrealizer-viewer closed connection without sending a response");
    }
    if line.len() as u64 > MAX_RESPONSE_BYTES {
        bail!("response from unrealizer-viewer exceeded {MAX_RESPONSE_BYTES} byte cap");
    }
    let resp: BridgeResponse = serde_json::from_slice(&line)
        .context("invalid JSON response received from unrealizer-viewer")?;
    Ok(resp)
}

/// Return [`BridgeInfo`] only if a live `unrealizer-viewer` answers `Ping`.
pub fn probe_live(path: Option<&Path>) -> Option<BridgeInfo> {
    let info = read_bridge_info(path).ok()?;
    let resp = send_command(&info, BridgeCommand::Ping, Duration::from_secs(1)).ok()?;
    resp.ok.then_some(info)
}

/// Pending bridge command dispatched to `ViewerApp::poll_bridge`.
pub struct BridgeCall {
    pub command: BridgeCommand,
    pub deadline: Instant,
    pub reply: mpsc::SyncSender<BridgeResponse>,
}

/// Background loopback TCP server owned by `ViewerApp`.
pub struct BridgeServer {
    info: BridgeInfo,
    info_path: PathBuf,
    rx: mpsc::Receiver<BridgeCall>,
    shutdown: Arc<AtomicBool>,
    listener_thread: Option<std::thread::JoinHandle<()>>,
}

impl BridgeServer {
    /// Bind `127.0.0.1:0`, write the discovery file, and start accepting commands.
    pub fn start(egui_ctx: egui::Context, info_path: PathBuf) -> std::io::Result<Self> {
        if info_path.exists() {
            if std::fs::metadata(&info_path)?.len() != 0
                && read_bridge_info(Some(&info_path)).is_err()
            {
                return Err(std::io::Error::new(
                    ErrorKind::AlreadyExists,
                    format!("{} is not a viewer bridge file", info_path.display()),
                ));
            }
            if let Some(existing) = probe_live(Some(&info_path)) {
                return Err(std::io::Error::new(
                    ErrorKind::AlreadyExists,
                    format!(
                        "another live unrealizer-viewer (pid {}) already owns {}",
                        existing.pid,
                        info_path.display()
                    ),
                ));
            }
        }

        let token = generate_token()?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let local_addr = listener.local_addr()?;
        let started_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let info = BridgeInfo {
            version: BRIDGE_VERSION,
            pid: std::process::id(),
            addr: local_addr.to_string(),
            token,
            started_unix,
        };
        write_bridge_info(&info_path, &info)?;

        let (tx, rx) = mpsc::channel::<BridgeCall>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_conns = Arc::new(AtomicUsize::new(0));

        let expected_token = Arc::new(info.token.clone());
        let shutdown_bg = Arc::clone(&shutdown);
        let pid = info.pid;

        let handle = std::thread::Builder::new()
            .name("unrealizer-bridge".into())
            .spawn(move || {
                while !shutdown_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            if active_conns.load(Ordering::Acquire) >= MAX_CONCURRENT_CONNS {
                                let _ = write_error_and_close(
                                    &mut stream,
                                    "viewer bridge busy: too many active connections",
                                );
                                continue;
                            }
                            let guard = ConnGuard::new(Arc::clone(&active_conns));
                            let tx = tx.clone();
                            let ctx = egui_ctx.clone();
                            let token = Arc::clone(&expected_token);
                            let shutdown_conn = Arc::clone(&shutdown_bg);
                            if std::thread::Builder::new()
                                .name("unrealizer-bridge-conn".into())
                                .spawn(move || {
                                    let _guard = guard;
                                    handle_client(stream, &token, pid, &tx, &ctx, &shutdown_conn);
                                })
                                .is_err()
                            {
                                tracing::warn!("bridge failed to spawn client thread");
                            }
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(_) => {
                            if shutdown_bg.load(Ordering::Acquire) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(25));
                        }
                    }
                }
            })?;

        Ok(Self {
            info,
            info_path,
            rx,
            shutdown,
            listener_thread: Some(handle),
        })
    }

    pub fn info(&self) -> &BridgeInfo {
        &self.info
    }

    pub fn info_path(&self) -> &Path {
        &self.info_path
    }

    pub fn try_recv(&self) -> Option<BridgeCall> {
        self.rx.try_recv().ok()
    }
}

impl Drop for BridgeServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
        remove_bridge_info_if_matching(&self.info_path, self.info.pid, &self.info.token);
    }
}

struct ConnGuard(Arc<AtomicUsize>);

impl ConnGuard {
    fn new(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter)
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn write_response(stream: &mut TcpStream, resp: &BridgeResponse) -> std::io::Result<()> {
    let mut bytes =
        serde_json::to_vec(resp).map_err(|e| std::io::Error::new(ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    stream.write_all(&bytes)?;
    stream.flush()
}

fn write_error_and_close(stream: &mut TcpStream, msg: &str) -> std::io::Result<()> {
    let res = write_response(stream, &BridgeResponse::err(msg));
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut sink = [0u8; 4096];
    let mut drained = 0usize;
    while drained < 65_536 {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(n) => drained += n,
        }
    }
    res
}

fn read_line_with_deadline(
    stream: &TcpStream,
    max_bytes: u64,
    deadline: Instant,
) -> std::io::Result<(Vec<u8>, bool)> {
    let _ = stream.set_read_timeout(Some(PRE_AUTH_CHUNK_TIMEOUT));
    let mut line = Vec::new();
    let mut buf = [0u8; 4096];
    let mut hit_cap = false;
    loop {
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                ErrorKind::TimedOut,
                "client request exceeded pre-auth read deadline",
            ));
        }
        let room = (max_bytes as usize + 1).saturating_sub(line.len());
        if room == 0 {
            hit_cap = true;
            break;
        }
        let to_read = buf.len().min(room);
        match (&*stream).read(&mut buf[..to_read]) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(pos) = buf[..n].iter().position(|&b| b == b'\n') {
                    line.extend_from_slice(&buf[..=pos]);
                    break;
                }
                line.extend_from_slice(&buf[..n]);
                if line.len() as u64 > max_bytes {
                    hit_cap = true;
                    break;
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    Ok((line, hit_cap))
}

fn handle_client(
    mut stream: TcpStream,
    expected_token: &str,
    pid: u32,
    tx: &mpsc::Sender<BridgeCall>,
    ctx: &egui::Context,
    shutdown: &AtomicBool,
) {
    if shutdown.load(Ordering::Acquire) {
        return;
    }
    let _ = stream.set_write_timeout(Some(SOCKET_WRITE_TIMEOUT));
    let auth_deadline = Instant::now() + PRE_AUTH_DEADLINE;
    let (line, hit_cap) = match read_line_with_deadline(&stream, MAX_REQUEST_BYTES, auth_deadline) {
        Ok(v) => v,
        Err(e) => {
            let _ = write_error_and_close(&mut stream, &format!("failed reading request: {e}"));
            return;
        }
    };
    if line.is_empty() {
        return;
    }
    if hit_cap || line.len() as u64 > MAX_REQUEST_BYTES {
        let _ = write_error_and_close(
            &mut stream,
            &format!("request exceeded {MAX_REQUEST_BYTES} byte limit"),
        );
        return;
    }
    let req: BridgeRequest = match serde_json::from_slice(&line) {
        Ok(r) => r,
        Err(e) => {
            let _ = write_error_and_close(&mut stream, &format!("invalid JSON request: {e}"));
            return;
        }
    };
    if !ct_eq(req.token.as_bytes(), expected_token.as_bytes()) {
        let _ = write_error_and_close(&mut stream, "unauthorized: invalid bridge token");
        return;
    }

    if matches!(req.command, BridgeCommand::Ping) {
        let _ = write_response(
            &mut stream,
            &BridgeResponse::ok(json!({ "pong": true, "pid": pid })),
        );
        return;
    }

    let reply_timeout = req
        .timeout_ms
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_UI_REPLY_TIMEOUT)
        .clamp(Duration::from_millis(500), MAX_UI_REPLY_TIMEOUT);
    let deadline = Instant::now()
        .checked_add(reply_timeout)
        .unwrap_or_else(Instant::now);

    let (reply_tx, reply_rx) = mpsc::sync_channel::<BridgeResponse>(1);
    if tx
        .send(BridgeCall {
            command: req.command,
            deadline,
            reply: reply_tx,
        })
        .is_err()
    {
        let _ = write_error_and_close(&mut stream, "viewer UI thread has shut down");
        return;
    }
    ctx.request_repaint();

    let wait_budget = deadline.saturating_duration_since(Instant::now());
    let resp = match reply_rx.recv_timeout(wait_budget) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            BridgeResponse::err("viewer UI timed out waiting to process command")
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            BridgeResponse::err("viewer dropped command before replying")
        }
    };
    let _ = write_response(&mut stream, &resp);
}

/// Resolve an export inside `path` by object name (optionally constrained by class or texture/material classes).
pub fn resolve_package_entry(
    path: &Path,
    object_name: &str,
    class_filter: Option<&str>,
    materials_only: bool,
) -> anyhow::Result<PackageEntry> {
    let listing = loaders::list_package(path)?;
    let needle = object_name.trim();
    if needle.is_empty() {
        bail!("object name cannot be empty");
    }

    let matches_class = |entry: &PackageEntry| -> bool {
        if materials_only && !loaders::is_material_or_texture_class(&entry.class) {
            return false;
        }
        match class_filter {
            Some(c) if !c.trim().is_empty() => entry.class.eq_ignore_ascii_case(c.trim()),
            _ => true,
        }
    };

    if let Some(found) = listing
        .viewable
        .iter()
        .find(|e| e.name.eq_ignore_ascii_case(needle) && matches_class(e))
    {
        return Ok(found.clone());
    }

    if needle.contains('.') {
        if let Ok((pkg, _)) = unrealizer_core::package::Package::open(path) {
            let qualified = |idx: usize| -> String {
                let mut parts = Vec::new();
                let mut cur = Some(idx);
                let mut guard = 0;
                while let Some(i) = cur {
                    let Some(exp) = pkg.exports.get(i) else { break };
                    parts.push(exp.object_name.as_str());
                    cur = match exp.outer {
                        unrealizer_core::package::ObjectRef::Export(p) => Some(p as usize),
                        _ => None,
                    };
                    guard += 1;
                    if guard > 64 {
                        break;
                    }
                }
                parts.reverse();
                parts.join(".")
            };
            let find_qualified = |want: &str| {
                listing.viewable.iter().find(|e| {
                    matches_class(e)
                        && e.export_index
                            .is_some_and(|idx| qualified(idx).eq_ignore_ascii_case(want))
                })
            };
            let found = find_qualified(needle).or_else(|| {
                let stem = path.file_stem().and_then(|s| s.to_str())?;
                let (first, rest) = needle.split_once('.')?;
                first.eq_ignore_ascii_case(stem).then_some(())?;
                find_qualified(rest)
            });
            if let Some(found) = found {
                return Ok(found.clone());
            }
        }
    } else {
        let short = needle.rsplit('.').next().unwrap_or(needle);
        if let Some(found) = listing
            .viewable
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(short) && matches_class(e))
        {
            return Ok(found.clone());
        }
    }

    let sample: Vec<String> = listing
        .viewable
        .iter()
        .filter(|e| matches_class(e))
        .take(10)
        .map(|e| format!("{} ({})", e.name, e.class))
        .collect();
    if sample.is_empty() {
        bail!(
            "export `{object_name}` not found in {} (no matching viewable exports)",
            path.display()
        );
    }
    bail!(
        "export `{object_name}` not found in {}. Candidates: {}",
        path.display(),
        sample.join(", ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-bridge-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn token_generation_and_ct_eq() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
        assert!(ct_eq(a.as_bytes(), a.as_bytes()));
        assert!(!ct_eq(a.as_bytes(), b.as_bytes()));
        assert!(!ct_eq(b"abc", b"abcd"));
    }

    #[test]
    fn discovery_file_permissions_and_guarded_cleanup() {
        let dir = test_temp_dir("perms");
        let path = dir.join("viewer-bridge.json");
        let info = BridgeInfo {
            version: BRIDGE_VERSION,
            pid: std::process::id(),
            addr: "127.0.0.1:12345".into(),
            token: generate_token().unwrap(),
            started_unix: 1,
        };
        write_bridge_info(&path, &info).unwrap();
        let read_back = read_bridge_info(Some(&path)).unwrap();
        assert_eq!(read_back, info);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Wrong token or wrong PID must NOT delete another instance's discovery file.
        remove_bridge_info_if_matching(&path, info.pid, "wrong-token");
        assert!(path.exists());
        remove_bridge_info_if_matching(&path, info.pid + 1, &info.token);
        assert!(path.exists());

        remove_bridge_info_if_matching(&path, info.pid, &info.token);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discovery_preserves_unrelated_json() {
        let dir = test_temp_dir("unrelated");
        let path = dir.join("notes.json");
        let notes = br#"{"notes":"keep"}"#;
        std::fs::write(&path, notes).unwrap();
        let result = BridgeServer::start(egui::Context::default(), path.clone());
        assert!(matches!(result, Err(e) if e.kind() == ErrorKind::AlreadyExists));
        assert_eq!(std::fs::read(&path).unwrap(), notes);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn tcp_server_auth_ping_cap_and_round_trip() {
        let dir = test_temp_dir("tcp");
        let path = dir.join("viewer-bridge.json");
        let server = BridgeServer::start(egui::Context::default(), path.clone()).unwrap();
        let info = read_bridge_info(Some(&path)).unwrap();

        // A second bridge refuses to hijack a live discovery file.
        let second = BridgeServer::start(egui::Context::default(), path.clone());
        assert!(second.is_err());

        // Ping works directly and verifies live status.
        assert!(probe_live(Some(&path)).is_some());

        // Bad token is rejected.
        let mut bad_info = info.clone();
        bad_info.token = "0".repeat(64);
        let err = send_command(&bad_info, BridgeCommand::Status, Duration::from_secs(2)).unwrap();
        assert!(!err.ok);
        assert!(err
            .error
            .as_deref()
            .unwrap_or("")
            .contains("invalid bridge token"));

        // Oversized single line (> 1 MiB) is rejected safely with readable error.
        let addr: SocketAddr = info.addr.parse().unwrap();
        let mut raw = TcpStream::connect(addr).unwrap();
        raw.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let junk = vec![b'a'; MAX_REQUEST_BYTES as usize + 64];
        let _ = raw.write_all(&junk);
        let _ = raw.write_all(b"\n");
        let _ = raw.flush();
        let mut resp_line = String::new();
        BufReader::new(raw.take(MAX_RESPONSE_BYTES))
            .read_line(&mut resp_line)
            .unwrap();
        let over: BridgeResponse = serde_json::from_str(&resp_line).unwrap();
        assert!(!over.ok);
        assert!(over.error.unwrap_or_default().contains("limit"));

        // Valid command forwards through channel and receives UI reply.
        let client_info = info.clone();
        let client_thread = std::thread::spawn(move || {
            send_command(&client_info, BridgeCommand::Status, Duration::from_secs(2)).unwrap()
        });
        let call = loop {
            if let Some(c) = server.try_recv() {
                break c;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(matches!(call.command, BridgeCommand::Status));
        assert!(call.deadline > Instant::now());
        call.reply
            .send(BridgeResponse::ok(json!({ "running": true })))
            .unwrap();
        let reply = client_thread.join().unwrap();
        assert!(reply.ok);
        assert_eq!(reply.data.unwrap()["running"], true);

        drop(server);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_package_entry_respects_group_prefix_and_rejects_wrong_group() {
        use unrealizer_core::binary::BinaryWriter;
        use unrealizer_core::package::fixtures::write_ue3_export_tail;
        use unrealizer_core::package::PACKAGE_FILE_TAG;

        let write_fstr = |w: &mut BinaryWriter, s: &str| {
            w.write_i32((s.len() + 1) as i32);
            w.write_bytes(s.as_bytes());
            w.write_u8(0);
        };
        let names = [
            "None",
            "Core",
            "Class",
            "Package",
            "StaticMesh",
            "GroupA",
            "GroupB",
            "Dup",
        ];
        let version = 575u16;
        let mut w = BinaryWriter::new();
        w.write_u32(PACKAGE_FILE_TAG);
        w.write_u16(version);
        w.write_u16(0);
        w.write_i32(0);
        write_fstr(&mut w, "None");
        w.write_u32(0);
        w.write_i32(names.len() as i32);
        let name_off_pos = w.position();
        w.write_i32(0);
        w.write_i32(4); // GroupA, GroupB, Dup, Dup
        let exp_off_pos = w.position();
        w.write_i32(0);
        w.write_i32(2); // Package, StaticMesh
        let imp_off_pos = w.position();
        w.write_i32(0);
        w.write_i32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_u32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_i32(0);
        w.write_u32(0);
        w.write_i32(0);

        let imp_off = w.position();
        for cls_idx in [3i32, 4i32] {
            w.write_i32(1);
            w.write_i32(0);
            w.write_i32(2);
            w.write_i32(0);
            w.write_i32(0);
            w.write_i32(cls_idx);
            w.write_i32(0);
        }
        let name_off = w.position();
        for name in names {
            write_fstr(&mut w, name);
            w.write_u64(0);
        }
        let exp_off = w.position();
        // Exports (1-based): 1=GroupA, 2=GroupB, 3=GroupA.Dup, 4=GroupB.Dup
        for (class_ref, outer_ref, name_idx) in
            [(-1i32, 0i32, 5i32), (-1, 0, 6), (-2, 1, 7), (-2, 2, 7)]
        {
            w.write_i32(class_ref);
            w.write_i32(0);
            w.write_i32(outer_ref);
            w.write_i32(name_idx);
            w.write_i32(0);
            w.write_i32(0);
            w.write_u64(0);
            w.write_i32(0);
            w.write_i32(0);
            write_ue3_export_tail(&mut w, version as i32);
        }
        w.patch_bytes(name_off_pos, &(name_off as i32).to_le_bytes());
        w.patch_bytes(exp_off_pos, &(exp_off as i32).to_le_bytes());
        w.patch_bytes(imp_off_pos, &(imp_off as i32).to_le_bytes());

        let dir = test_temp_dir("dup-group");
        let pkg_path = dir.join("Dups.upk");
        std::fs::write(&pkg_path, w.into_bytes()).unwrap();

        let b = resolve_package_entry(&pkg_path, "GroupB.Dup", Some("StaticMesh"), false).unwrap();
        assert_eq!(b.export_index, Some(3));
        let full =
            resolve_package_entry(&pkg_path, "Dups.GroupB.Dup", Some("StaticMesh"), false).unwrap();
        assert_eq!(full.export_index, Some(3));
        let full_ci =
            resolve_package_entry(&pkg_path, "dups.groupb.dup", Some("StaticMesh"), false).unwrap();
        assert_eq!(full_ci.export_index, Some(3));
        assert!(
            resolve_package_entry(&pkg_path, "WrongGroup.Dup", Some("StaticMesh"), false).is_err()
        );
        assert!(resolve_package_entry(&pkg_path, "GroupC.Dup", Some("StaticMesh"), false).is_err());
        let _ = std::fs::remove_dir_all(&dir);

        let upak_dir = test_temp_dir("upak-prefix");
        let upak_path = upak_dir.join("UPak.u");
        let upak_bytes = unrealizer_core::package::fixtures::minimal_compact_package(
            68,
            false,
            "StaticMesh",
            "PyramidMesh",
        );
        std::fs::write(&upak_path, upak_bytes).unwrap();
        let pyramid =
            resolve_package_entry(&upak_path, "UPak.PyramidMesh", Some("StaticMesh"), false)
                .unwrap();
        assert_eq!(pyramid.name, "PyramidMesh");
        assert!(
            resolve_package_entry(&upak_path, "Other.PyramidMesh", Some("StaticMesh"), false)
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&upak_dir);
    }
}
