// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Compiling with the game's own compiler: `ucc make` for UE1/UE2,
//! `UT3.com make` for UE3. Unrealizer never ships a compiler; it lays out
//! the mod the way the game expects, registers the package in the game's
//! ini, runs the tool (through Wine on Linux/macOS, since the Steam builds
//! are Windows-only) and turns its log into clickable diagnostics.
//!
//! The UE1/UE2 layout and `EditPackages` rule are long-documented modding
//! practice; the UE3 user-folder layout follows UT3's documented mod setup.
//!
//! UT3 on Linux (checked against the Steam build under Proton Experimental):
//! the game's sources and ini live in the Proton prefix's `steamuser`
//! folder, so the compile has to run with that prefix and Proton's own Wine.
//! System Wine on that prefix runs as `$USER`, reads a different Documents
//! folder and upgrades the prefix. `UT3.exe` never exits after a commandlet
//! and prints nothing; the console wrapper `UT3.com` prints the log and exits
//! 0 on success, 1 on errors.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::files::write_atomic;
use crate::games::{Game, GameInstall};

use super::source::TextEncoding;
use super::Dialect;

/// Steam app ids, for finding each game's Proton prefix.
const UT3_STEAM_APP_ID: &str = "13210";
const UT2004_STEAM_APP_ID: &str = "13230";
const UT99_STEAM_APP_ID: &str = "13240";

/// Stock packages, player lists and Karma files that share a mod's basename.
const STOCK_PACKAGES: &[&str] = &[
    "Core",
    "Engine",
    "Editor",
    "UnrealEd",
    "Fire",
    "IpDrv",
    "UWeb",
    "Botpack",
    "UnrealShare",
    "UnrealI",
    "UPak",
    "GUI2K4",
    "Gameplay",
    "UnrealGame",
    "XInterface",
    "XGame",
    "XGame_rc",
    "XWeapons",
    "XWeapons_rc",
    "XEffects",
    "XPickups",
    "XPickups_rc",
    "XAdmin",
    "XVoting",
    "XPlayers",
    "xplayersL1",
    "xplayersL2",
    "xaplayersl3",
    "ECEPlayerPictures",
    "Manifest",
    "Setup",
    "Window",
    "WinDrv",
    "ALAudio",
    "D3DDrv",
    "D3D9Drv",
    "OpenGLDrv",
    "XWebAdmin",
    "UT2k4Assault",
    "UT2k4AssaultFull",
    "AssaultBP",
    "Onslaught",
    "OnslaughtBP",
    "OnslaughtFull",
    "BonusPack",
    "SkaarjPack",
    "SkaarjPack_rc",
    "Vehicles",
    "UTClassic",
    "WebAdmin",
    "UTV2004c",
    "UTV2004s",
    "StreamlineFX",
    "UTGame",
    "UTEditor",
];

fn is_reserved_package(game: Game, package: &str) -> bool {
    const UT2004_RAGDOLLS: &[&str] = &["Alien", "Bot", "Human", "Skaarj", "jugg", "intro"];
    STOCK_PACKAGES
        .iter()
        .any(|s| s.eq_ignore_ascii_case(package))
        || (game == Game::Ut2004
            && UT2004_RAGDOLLS
                .iter()
                .any(|s| s.eq_ignore_ascii_case(package)))
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompilePlan {
    pub game: Game,
    pub dialect: Dialect,
    pub package: String,
    /// Where the package's `.uc` files go (`<root>/<Pkg>/Classes`).
    pub classes_dir: PathBuf,
    /// The compiled package; deleted before `make` because `make` only
    /// rebuilds packages that are missing.
    pub output: PathBuf,
    /// Ini that must list the package, and the line to add.
    pub ini: PathBuf,
    pub ini_section: &'static str,
    pub ini_line: String,
    /// The compiler, and what to launch it with (Wine) if it isn't native.
    pub compiler: PathBuf,
    pub launcher: Option<PathBuf>,
    pub args: Vec<String>,
    /// Extra environment for the launcher (Proton's `WINEPREFIX` and libs).
    pub env: Vec<(String, String)>,
    pub working_dir: PathBuf,
    /// Plain-language problems that stop the plan from running.
    pub problems: Vec<String>,
}

impl CompilePlan {
    pub fn can_run(&self) -> bool {
        self.problems.is_empty()
    }

    /// The command line as the user would type it.
    pub fn command_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let quote = |s: String| {
            if s.contains(' ') {
                format!("\"{s}\"")
            } else {
                s
            }
        };
        for (k, v) in &self.env {
            parts.push(format!("{k}={}", quote(v.clone())));
        }
        if let Some(l) = &self.launcher {
            parts.push(quote(l.display().to_string()));
        }
        parts.push(quote(self.compiler.display().to_string()));
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }
}

/// Check the package name before staging any files into a game install.
pub fn check_package_name(package: &str) -> Result<(), String> {
    check_name_for(Game::Ut2004, package)
}

fn check_name_for(game: Game, package: &str) -> Result<(), String> {
    if is_reserved_package(game, package) {
        return Err(format!(
            "Refusing to compile over stock game package `{package}` — choose a custom mod name."
        ));
    }
    Ok(())
}

/// UT2004 resolves package imports by name across file extensions.
pub(crate) fn check_package_conflicts(root: &Path, package: &str) -> Result<(), String> {
    let dirs =
        ["Animations", "Textures", "StaticMeshes", "Sounds", "Maps"].map(|dir| root.join(dir));
    if let Some(path) = crate::convert::map::find_package_file(&dirs, package) {
        return Err(format!(
            "Package `{package}` would shadow {}. Choose another name.",
            path.display()
        ));
    }
    Ok(())
}

/// Refuse to replace a package in `root` that Unrealizer did not generate.
/// Run before staging, because staging writes a fresh `<package>.uc`.
pub fn check_package_owner(root: &Path, package: &str) -> Result<(), String> {
    let find = |dir: &Path, name: &str| -> Result<Option<PathBuf>, String> {
        let explain = |e| format!("Cannot check {} for {name}: {e}", dir.display());
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(explain(e)),
        };
        for entry in entries {
            let entry = entry.map_err(explain)?;
            if entry.file_name().eq_ignore_ascii_case(name) {
                return Ok(Some(entry.path()));
            }
        }
        Ok(None)
    };
    check_package_conflicts(root, package)?;
    let target_uc = format!("{package}.uc");
    let entry_uc = find(&root.join(package).join("Classes"), &target_uc)?;
    let generated = entry_uc.as_ref().is_some_and(|p| {
        std::fs::read_to_string(p).is_ok_and(|s| s.starts_with("// Generated by Unrealizer."))
    });
    if let Some(uc) = &entry_uc {
        if !generated {
            return Err(format!(
                "Refusing to overwrite existing package `{package}`: {} was not generated by Unrealizer",
                uc.display()
            ));
        }
    }
    // A generated package might use a stock ragdoll. Only claim its .ka
    // when its existing player record also points to that ragdoll.
    if let Some(ka) = find(&root.join("KarmaData"), &format!("{package}.ka"))? {
        let owned = generated
            && find(&root.join("System"), &format!("{package}.upl"))?
                .and_then(|path| std::fs::read_to_string(path).ok())
                .is_some_and(|text| {
                    crate::ut2004_port::upl::parse_upl(&text).iter().any(|r| {
                        r.ragdoll()
                            .is_some_and(|name| name.eq_ignore_ascii_case(package))
                    })
                });
        if !owned {
            return Err(format!(
                "Refusing to overwrite existing ragdoll {}",
                ka.display()
            ));
        }
    }
    // Another mod may ship only a .int or .upl under this name.
    for ext in ["u", "int", "upl"] {
        let Some(built) = find(&root.join("System"), &format!("{package}.{ext}"))? else {
            continue;
        };
        if !generated {
            return Err(format!(
                "Refusing to overwrite existing {} because no Unrealizer-generated {target_uc} was found",
                built.display()
            ));
        }
    }
    Ok(())
}

/// Plan a compile of `package` for an installed game.
pub fn plan(install: &GameInstall, package: &str) -> Result<CompilePlan, String> {
    check_name_for(install.game, package)?;
    let root = &std::path::absolute(&install.root).map_err(|e| e.to_string())?;
    let mut problems = Vec::new();
    // OldUnreal 3374 includes a native Linux UCC alongside UCC.exe.
    let native_compiler = (cfg!(target_os = "linux") && install.game == Game::Ut2004)
        .then(|| find_file(&root.join("System"), &["UCC", "ucc-bin"]))
        .flatten();
    let native = native_compiler.is_some();
    // UT3 under Proton must use the prefix the game itself runs in. UT99 and
    // UT2004 keep everything in the install folder, so system Wine is fine;
    // their Proton build is the fallback when Wine isn't installed.
    let system_wine = if cfg!(windows) {
        None
    } else {
        find_on_path("wine")
    };
    let proton = if cfg!(windows) || native {
        None
    } else {
        match install.game {
            Game::Ut3 => proton_for(root, UT3_STEAM_APP_ID),
            Game::Ut2004 if system_wine.is_none() => proton_for(root, UT2004_STEAM_APP_ID),
            Game::Ut99 if system_wine.is_none() => proton_for(root, UT99_STEAM_APP_ID),
            _ => None,
        }
    };
    let launcher = if cfg!(windows) || native {
        None
    } else if let Some(p) = &proton {
        Some(p.wine.clone())
    } else {
        system_wine.or_else(|| {
            problems.push(
                "Wine is not installed. The Steam versions of these games ship Windows-only compilers, \
                 so Unrealizer runs them through Wine (install the `wine` package)."
                    .to_string(),
            );
            Some(PathBuf::from("wine"))
        })
    };
    let plan = match install.game {
        Game::Ut99 | Game::Ut2004 => {
            let system = root.join("System");
            let (ini, dialect) = if install.game == Game::Ut99 {
                (system.join("UnrealTournament.ini"), Dialect::Ue1)
            } else {
                (system.join("UT2004.ini"), Dialect::Ue2)
            };
            let compiler = native_compiler.unwrap_or_else(|| {
                find_file(&system, &["UCC.exe", "ucc.exe"])
                    .unwrap_or_else(|| system.join("UCC.exe"))
            });
            if !compiler.is_file() {
                problems.push(format!("No UCC.exe in {}.", system.display()));
            }
            CompilePlan {
                game: install.game,
                dialect,
                package: package.to_string(),
                classes_dir: root.join(package).join("Classes"),
                output: system.join(format!("{package}.u")),
                ini,
                ini_section: "Editor.EditorEngine",
                ini_line: format!("EditPackages={package}"),
                compiler,
                launcher,
                args: if native {
                    vec!["make".into(), "-nohomedir".into()]
                } else {
                    vec!["make".into()]
                },
                env: proton.as_ref().map(Proton::env).unwrap_or_default(),
                working_dir: system,
                problems,
            }
        }
        Game::Ut3 => {
            let user = match &proton {
                Some(p) => Some(p.prefix.join(UT3_DOCS_IN_PREFIX).join(UT3_USER_REL)),
                None => ut3_user_dir(root),
            }
            .filter(|p| p.is_dir())
            .ok_or_else(|| {
                "Couldn't find UT3's user folder (My Games/Unreal Tournament 3/UTGame). Start the game once so it creates it."
                    .to_string()
            })?;
            // UT3.com is the console build: it prints the log and exits.
            // UT3.exe prints nothing and hangs after the commandlet ends.
            let binaries = root.join("Binaries");
            let compiler = find_file(&binaries, &["UT3.com", "ut3.com"])
                .unwrap_or_else(|| binaries.join("UT3.com"));
            if !compiler.is_file() {
                problems.push(format!("No UT3.com in {}.", binaries.display()));
            }
            CompilePlan {
                game: install.game,
                dialect: Dialect::Ue3,
                package: package.to_string(),
                classes_dir: user.join("Src").join(package).join("Classes"),
                output: user
                    .join("Unpublished/CookedPC/Script")
                    .join(format!("{package}.u")),
                ini: user.join("Config/UTEditor.ini"),
                ini_section: "ModPackages",
                ini_line: format!("ModPackages={package}"),
                compiler,
                launcher,
                args: vec!["make".into(), "-unattended".into()],
                env: proton.as_ref().map(Proton::env).unwrap_or_default(),
                working_dir: binaries,
                problems,
            }
        }
        g => {
            return Err(format!(
                "{} has no UnrealScript compiler.",
                g.display_name()
            ))
        }
    };
    Ok(plan)
}

/// Is the package listed in the plan's ini section?
pub fn is_registered(plan: &CompilePlan) -> bool {
    std::fs::read(&plan.ini).is_ok_and(|b| ini_has_line(&b, plan.ini_section, &plan.ini_line))
}

/// An ini's text, and how to write it back. UT2004 saves UTF-16 when a value
/// needs it, so the raw bytes can't be searched or appended to.
fn decode_ini(bytes: &[u8]) -> (TextEncoding, String) {
    let encoding = match TextEncoding::of(bytes) {
        // The games read a plain file as one byte per character.
        TextEncoding::Utf8 if bytes.is_ascii() => TextEncoding::Latin1,
        other => other,
    };
    (encoding, encoding.decode(bytes))
}

/// Is `line` in `[section]` of an ini holding `bytes`?
pub(crate) fn ini_has_line(bytes: &[u8], section: &str, line: &str) -> bool {
    ini_section_has(&decode_ini(bytes).1, section, line)
}

/// Add the package line, keeping the first .bak. Returns false if already listed.
pub fn register(plan: &CompilePlan) -> std::io::Result<bool> {
    Ok(add_registration(plan)?.is_some())
}

struct IniEdit {
    before: Vec<u8>,
    after: Vec<u8>,
}

fn add_registration(plan: &CompilePlan) -> io::Result<Option<IniEdit>> {
    let bytes = std::fs::read(&plan.ini)?;
    let (encoding, text) = decode_ini(&bytes);
    if ini_section_has(&text, plan.ini_section, &plan.ini_line) {
        return Ok(None);
    }
    let updated = ini_add_line(&text, plan.ini_section, &plan.ini_line);
    let backup = plan.ini.with_extension("ini.bak");
    if backup.symlink_metadata().is_err() {
        write_atomic(&backup, &bytes)?;
    }
    let out = encoding.encode(&updated);
    write_atomic(&plan.ini, &out)?;
    Ok(Some(IniEdit {
        before: bytes,
        after: out,
    }))
}

/// Keep this registration only if the compiler succeeds.
pub fn run_registered(plan: &CompilePlan) -> io::Result<CompileResult> {
    run_registered_with(plan, || Ok(()))
}

pub(crate) fn run_registered_with(
    plan: &CompilePlan,
    finish: impl FnOnce() -> io::Result<()>,
) -> io::Result<CompileResult> {
    let edit = add_registration(plan)?;
    let result = run_with(plan, finish);
    if let Some(edit) = edit.filter(|_| !result.as_ref().is_ok_and(|res| res.success)) {
        let current = std::fs::read(&plan.ini)?;
        if current == edit.after {
            write_atomic(&plan.ini, &edit.before)?;
        } else {
            // Preserve unrelated changes made while UCC was running.
            let (encoding, mut text) = decode_ini(&current);
            if let Some(range) = ini_line_range(text.as_bytes(), plan.ini_section, &plan.ini_line) {
                text.drain(range);
                write_atomic(&plan.ini, &encoding.encode(&text))?;
            }
        }
    }
    result
}

fn ini_section_has(text: &str, section: &str, line: &str) -> bool {
    ini_line_range(text.as_bytes(), section, line).is_some()
}

fn ini_line_range(bytes: &[u8], section: &str, line: &str) -> Option<std::ops::Range<usize>> {
    let header = format!("[{section}]");
    let matches_line = |raw: &[u8]| {
        let parts = |s: &[u8]| s.iter().position(|&b| b == b'=');
        match (parts(raw), parts(line.as_bytes())) {
            (Some(i), Some(j)) => {
                raw[..i]
                    .trim_ascii()
                    .eq_ignore_ascii_case(&line.as_bytes()[..j])
                    && raw[i + 1..]
                        .trim_ascii()
                        .eq_ignore_ascii_case(&line.as_bytes()[j + 1..])
            }
            _ => raw.eq_ignore_ascii_case(line.as_bytes()),
        }
    };
    let mut inside = false;
    let mut start = 0;
    for raw in bytes.split_inclusive(|&b| b == b'\n') {
        let trimmed = raw.trim_ascii();
        if trimmed.starts_with(b"[") {
            inside = trimmed.eq_ignore_ascii_case(header.as_bytes());
        } else if inside && matches_line(trimmed) {
            return Some(start..start + raw.len());
        }
        start += raw.len();
    }
    None
}

/// Insert `line` after the last non-blank line of `[section]`, creating the
/// section if missing. Keeps the file's line endings.
fn ini_add_line(text: &str, section: &str, line: &str) -> String {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let start = lines.iter().position(|l| {
        l.trim().starts_with('[')
            && l.trim()
                .trim_matches(|c| c == '[' || c == ']')
                .eq_ignore_ascii_case(section)
    });
    let Some(start) = start else {
        let mut out = text.trim_end().to_string();
        out.push_str(&format!("{nl}{nl}[{section}]{nl}{line}{nl}"));
        return out;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim().starts_with('['))
        .map_or(lines.len(), |p| start + 1 + p);
    let last = (start..end)
        .rev()
        .find(|&i| !lines[i].trim().is_empty())
        .unwrap_or(start);
    let offset = lines[..=last].iter().map(|l| l.len()).sum();
    let mut out = text.to_string();
    let insert = if lines[last].ends_with('\n') {
        format!("{line}{nl}")
    } else {
        format!("{nl}{line}")
    };
    out.insert_str(offset, &insert);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub severity: Severity,
    /// The `.uc` file named in the log (as the game wrote it, often a
    /// Windows path), and its class name.
    pub file: String,
    pub class: String,
    pub line: usize,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct CompileResult {
    pub success: bool,
    pub log: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// Run the plan. Blocking; call it off the UI thread.
pub fn run(plan: &CompilePlan) -> std::io::Result<CompileResult> {
    run_with(plan, || Ok(()))
}

fn run_with(
    plan: &CompilePlan,
    finish: impl FnOnce() -> io::Result<()>,
) -> io::Result<CompileResult> {
    if is_reserved_package(plan.game, &plan.package) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "refusing to delete/compile reserved stock package `{}`",
                plan.package
            ),
        ));
    }
    let backup = plan
        .output
        .is_file()
        .then(|| std::fs::read(&plan.output))
        .transpose()?;
    if backup.is_some() {
        std::fs::remove_file(&plan.output)?;
    }
    let result = invoke_compiler(plan).and_then(|result| {
        if result.success {
            finish()?;
        }
        Ok(result)
    });
    if !result.as_ref().is_ok_and(|res| res.success) {
        // UCC can leave a partial package even when it reports an error.
        match std::fs::remove_file(&plan.output) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if let Some(bytes) = backup {
            std::fs::File::create_new(&plan.output)?.write_all(&bytes)?;
        }
    }
    result
}

fn invoke_compiler(plan: &CompilePlan) -> io::Result<CompileResult> {
    let mut cmd = match &plan.launcher {
        Some(l) => {
            let mut c = Command::new(l);
            c.arg(&plan.compiler);
            c
        }
        None => Command::new(&plan.compiler),
    };
    cmd.args(&plan.args)
        .current_dir(&plan.working_dir)
        .env("WINEDEBUG", "-all")
        .envs(plan.env.iter().map(|(k, v)| (k, v)));
    let out = output_with_timeout(cmd, COMPILE_TIMEOUT)?;
    let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
    log.push_str(&String::from_utf8_lossy(&out.stderr));
    if out.timed_out {
        log.push_str(&format!(
            "\nUnrealizer stopped the compiler after {} minutes with no exit.\n",
            COMPILE_TIMEOUT.as_secs() / 60
        ));
    }
    let diagnostics = parse_diagnostics(&log);
    let failed_text = log.lines().any(|line| {
        let line = line.trim().to_ascii_lowercase();
        line == "failure" || line.contains("failure - ") || line.contains("compile aborted")
    });
    let success = out.success
        && plan.output.is_file()
        && !failed_text
        && !diagnostics.iter().any(|d| d.severity == Severity::Error);
    Ok(CompileResult {
        success,
        log,
        diagnostics,
    })
}

/// Backstop for a compiler that never exits.
const COMPILE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

struct RunOutput {
    success: bool,
    timed_out: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn drain_log(mut pipe: impl std::io::Read, tx: std::sync::mpsc::Sender<Vec<u8>>) {
    let mut chunk = [0u8; 8192];
    while let Ok(n) = pipe.read(&mut chunk) {
        if n == 0 || tx.send(chunk[..n].to_vec()).is_err() {
            break;
        }
    }
}

/// Run `cmd`, collecting its output, and kill it if it outlives `limit`.
fn output_with_timeout(mut cmd: Command, limit: Duration) -> std::io::Result<RunOutput> {
    use std::io::Read;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // Read on threads so a full pipe can't stall the compiler. Wine helpers
    // (wineserver, a killed child's own children) can keep a pipe open after
    // the process is gone, so results come back over a channel with a limit.
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            if let Some(p) = pipe {
                drain_log(p, tx);
            }
        });
        rx
    };
    let collect = |rx: std::sync::mpsc::Receiver<Vec<u8>>, deadline: Instant| {
        let mut log = Vec::new();
        while let Ok(buf) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            log.extend_from_slice(&buf);
        }
        log
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let start = Instant::now();
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait()? {
            break (Some(status), false);
        }
        if start.elapsed() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            break (None, true);
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    Ok(RunOutput {
        success: status.is_some_and(|s| s.success()),
        timed_out,
        stdout: collect(out, deadline),
        stderr: collect(err, deadline),
    })
}

/// Pull `File.uc(Line) : Error, message` lines out of a compiler log. Both
/// UE1/UE2 `ucc make` and UE3 `make` use this shape; UE1 sometimes prefixes
/// it with `Error: `.
pub fn parse_diagnostics(log: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for raw in log.lines() {
        let line = raw.trim();
        let lower = line.to_ascii_lowercase();
        let Some(uc) = lower.find(".uc(") else {
            continue;
        };
        let after = &line[uc + 4..];
        let Some(close) = after.find(')') else {
            continue;
        };
        let Ok(line_no) = after[..close].trim().parse::<usize>() else {
            continue;
        };
        let file_start = path_start(&line[..uc]);
        let file = line[file_start..uc + 3].to_string();
        let class = file
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(&file)
            .trim_end_matches(".uc")
            .trim_end_matches(".UC")
            .to_string();
        let rest = after[close + 1..].trim_start_matches([' ', ':']).trim();
        let rest_lower = rest.to_ascii_lowercase();
        let prefix_lower = lower[..file_start].to_string();
        let (severity, message) = if let Some(m) = strip_word(rest, &rest_lower, "error") {
            (Severity::Error, m)
        } else if let Some(m) = strip_word(rest, &rest_lower, "warning") {
            (Severity::Warning, m)
        } else if prefix_lower.contains("warning") {
            (Severity::Warning, rest.to_string())
        } else {
            (Severity::Error, rest.to_string())
        };
        let d = Diagnostic {
            severity,
            file,
            class,
            line: line_no,
            message,
        };
        // UT3 repeats every error in its closing summary.
        if !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// Where the `.uc` path starts in `head` (the line up to `.uc`). Paths can
/// hold spaces (`Unreal Tournament 3`), so look for a drive letter or a
/// rooted path first and only fall back to the last space.
fn path_start(head: &str) -> usize {
    let b = head.as_bytes();
    let drive = (0..b.len().saturating_sub(2)).find(|&i| {
        b[i].is_ascii_alphabetic()
            && b[i + 1] == b':'
            && matches!(b[i + 2], b'\\' | b'/')
            && (i == 0 || b[i - 1].is_ascii_whitespace())
    });
    if let Some(i) = drive {
        return i;
    }
    let rooted = (0..b.len()).find(|&i| b[i] == b'/' && (i == 0 || b[i - 1].is_ascii_whitespace()));
    if let Some(i) = rooted {
        return i;
    }
    head.rfind([' ', '\t']).map_or(0, |p| p + 1)
}

fn strip_word(rest: &str, rest_lower: &str, word: &str) -> Option<String> {
    rest_lower.starts_with(word).then(|| {
        rest[word.len()..]
            .trim_start_matches([',', ':', ' '])
            .to_string()
    })
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(name))
            .find(|p| p.is_file())
    })
}

fn find_file(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    names.iter().map(|n| dir.join(n)).find(|p| p.is_file())
}

const UT3_USER_REL: &str = "My Games/Unreal Tournament 3/UTGame";
const UT3_DOCS_IN_PREFIX: &str = "drive_c/users/steamuser/Documents";

/// The Proton build and prefix Steam runs UT3 with.
#[derive(Debug, Clone, PartialEq)]
struct Proton {
    /// `<Proton>/files` (or `dist` in older builds).
    files: PathBuf,
    wine: PathBuf,
    /// `compatdata/13210/pfx`.
    prefix: PathBuf,
}

impl Proton {
    fn env(&self) -> Vec<(String, String)> {
        let f = |p: &str| self.files.join(p).display().to_string();
        vec![
            ("WINEPREFIX".into(), self.prefix.display().to_string()),
            (
                "WINEDLLPATH".into(),
                format!("{}:{}", f("lib/wine"), f("lib/vkd3d")),
            ),
            (
                "LD_LIBRARY_PATH".into(),
                format!("{}:{}", f("lib/x86_64-linux-gnu"), f("lib/i386-linux-gnu")),
            ),
        ]
    }
}

/// Find a game's Proton prefix next to its Steam library, and the Proton
/// build it last ran with (from `compatdata/<app>/config_info`, else any
/// Proton in `steamapps/common`).
fn proton_for(root: &Path, app_id: &str) -> Option<Proton> {
    // <library>/steamapps/common/Unreal Tournament 3 -> <library>/steamapps
    let steamapps = root.parent()?.parent()?;
    let compat = steamapps.join("compatdata").join(app_id);
    let prefix = compat.join("pfx");
    if !prefix.is_dir() {
        return None;
    }
    let wine_in = |files: &Path| {
        let w = files.join("bin/wine");
        w.is_file().then_some(w)
    };
    let from_config = std::fs::read_to_string(compat.join("config_info"))
        .ok()
        .and_then(|t| {
            t.lines().filter(|l| l.starts_with('/')).find_map(|l| {
                Path::new(l.trim())
                    .ancestors()
                    .find(|a| {
                        matches!(
                            a.file_name().and_then(|n| n.to_str()),
                            Some("files" | "dist")
                        ) && wine_in(a).is_some()
                    })
                    .map(Path::to_path_buf)
            })
        });
    let files = from_config.or_else(|| {
        let mut dirs: Vec<PathBuf> = std::fs::read_dir(steamapps.join("common"))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("Proton"))
            })
            .collect();
        dirs.sort();
        dirs.iter()
            .rev()
            .flat_map(|d| [d.join("files"), d.join("dist")])
            .find(|f| wine_in(f).is_some())
    })?;
    Some(Proton {
        wine: wine_in(&files)?,
        files,
        prefix,
    })
}

/// `My Games/Unreal Tournament 3/UTGame` outside Proton: Windows Documents,
/// or the Documents folder of the Wine prefix plain `wine` uses.
fn ut3_user_dir(root: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        candidates.push(PathBuf::from(profile).join("Documents").join(UT3_USER_REL));
    }
    if !cfg!(windows) {
        let prefix = std::env::var_os("WINEPREFIX")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".wine")));
        if let (Some(prefix), Some(user)) = (prefix, std::env::var_os("USER")) {
            candidates.push(
                prefix
                    .join("drive_c/users")
                    .join(user)
                    .join("Documents")
                    .join(UT3_USER_REL),
            );
        }
    }
    let _ = root;
    candidates.into_iter().find(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(tag: &str) -> GameInstall {
        let root = std::env::temp_dir().join(format!("ucc-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(root.join("System")).unwrap();
        std::fs::write(root.join("System/UT2004.ini"), b"[Editor.EditorEngine]\n").unwrap();
        GameInstall {
            game: Game::Ut2004,
            root,
        }
    }

    #[test]
    fn ragdoll_names_are_specific_to_ut2004() {
        let mut install = fixture("ragdoll");
        assert!(plan(&install, "Alien").is_err());
        install.game = Game::Ut99;
        assert!(plan(&install, "Alien").is_ok());
        assert!(plan(&install, "Engine").is_err());
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[test]
    fn registration_reads_latin1_comments() {
        let install = fixture("latin1");
        let p = plan(&install, "Hero").unwrap();
        std::fs::write(
            &p.ini,
            b"; \xff\n[Editor.EditorEngine]\nEditPackages=Hero\n",
        )
        .unwrap();
        assert!(is_registered(&p));
        assert!(!register(&p).unwrap());
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn registration_keeps_utf16_inis() {
        let install = fixture("utf16");
        let mut p = plan(&install, "Hero").unwrap();
        let wide = |s: &str| TextEncoding::Utf16Le.encode(s);
        std::fs::write(
            &p.ini,
            wide("[Editor.EditorEngine]\r\nEditPackages=Hero\r\n"),
        )
        .unwrap();
        assert!(is_registered(&p));
        assert!(!register(&p).unwrap());

        let original = wide("[Editor.EditorEngine]\r\nEditPackages=Core\r\n");
        std::fs::write(&p.ini, &original).unwrap();
        assert!(register(&p).unwrap());
        assert_eq!(
            std::fs::read(&p.ini).unwrap(),
            wide("[Editor.EditorEngine]\r\nEditPackages=Core\r\nEditPackages=Hero\r\n")
        );

        // A failed build takes the line out of an ini that also changed.
        std::fs::write(&p.ini, &original).unwrap();
        p.compiler = "/bin/sh".into();
        p.launcher = None;
        p.args = vec![
            "-c".into(),
            "printf ';\\000\\n\\000' >> UT2004.ini; exit 1".into(),
        ];
        assert!(!run_registered(&p).unwrap().success);
        assert_eq!(
            std::fs::read(&p.ini).unwrap(),
            wide("[Editor.EditorEngine]\r\nEditPackages=Core\r\n;\n")
        );
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[test]
    fn registration_sees_past_a_utf8_mark() {
        let install = fixture("utf8-mark");
        let p = plan(&install, "Hero").unwrap();
        std::fs::write(&p.ini, "\u{feff}[Editor.EditorEngine]\nEditPackages=Hero\n").unwrap();
        assert!(is_registered(&p));
        assert!(!register(&p).unwrap());
        std::fs::write(&p.ini, "\u{feff}[Editor.EditorEngine]\nEditPackages=Core\n").unwrap();
        assert!(register(&p).unwrap());
        assert_eq!(
            std::fs::read_to_string(&p.ini).unwrap(),
            "\u{feff}[Editor.EditorEngine]\nEditPackages=Core\nEditPackages=Hero\n"
        );
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[test]
    fn registration_preserves_mixed_endings() {
        let install = fixture("mixed");
        let p = plan(&install, "Hero").unwrap();
        std::fs::write(
            &p.ini,
            b"[Editor.EditorEngine]\r\nEditPackages=Core\n[Other]\nA=B\r\n",
        )
        .unwrap();
        assert!(register(&p).unwrap());
        assert!(is_registered(&p));
        assert!(!register(&p).unwrap());
        assert_eq!(
            std::fs::read(&p.ini).unwrap(),
            b"[Editor.EditorEngine]\r\nEditPackages=Core\nEditPackages=Hero\r\n[Other]\nA=B\r\n"
        );
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failure_in_class_name_is_not_a_failed_build() {
        let install = fixture("summary");
        let mut p = plan(&install, "Hero").unwrap();
        p.compiler = "/bin/sh".into();
        p.launcher = None;
        p.args = vec!["-c".into(), "echo good > Hero.u; echo Analyzing FailureTest; echo 'Success - 0 error(s), 0 warning(s)'".into()];
        assert!(run_registered(&p).unwrap().success);
        assert!(is_registered(&p));
        p.args[1] = "echo bad > Hero.u; echo 'Failure - 1 error(s), 0 warning(s)'".into();
        assert!(!run_registered(&p).unwrap().success);
        assert_eq!(std::fs::read(&p.output).unwrap(), b"good\n");
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[test]
    fn compiler_log_queues_each_byte_once() {
        let (tx, rx) = std::sync::mpsc::channel();
        let log = vec![42; 3 * 8192 + 1];
        drain_log(&log[..], tx);
        assert_eq!(rx.into_iter().flatten().collect::<Vec<_>>(), log);
    }

    #[cfg(target_os = "linux")]
    fn fake_ucc(root: &Path, name: &str) {
        use std::os::unix::fs::PermissionsExt;
        let path = root.join("System").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "#!/bin/sh\necho package > Hero.u\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn native_ucc_bin_needs_no_wine() {
        let install = fixture("ucc-bin");
        fake_ucc(&install.root, "ucc-bin");
        let p = plan(&install, "Hero").unwrap();
        assert_eq!(p.compiler, install.root.join("System/ucc-bin"));
        assert!(p.can_run() && p.launcher.is_none());
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn relative_install_launches_native_compiler() {
        // A path relative to the working directory that leads to a temp folder.
        let absolute = std::env::temp_dir().join(format!("ucc-relative-{}", std::process::id()));
        let cwd = std::env::current_dir().unwrap();
        let mut root: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
        root.push(absolute.strip_prefix("/").unwrap());
        fake_ucc(&root, "UCC");
        let install = GameInstall {
            game: Game::Ut2004,
            root,
        };
        let p = plan(&install, "Hero").unwrap();
        let result = run(&p);
        std::fs::remove_dir_all(install.root).unwrap();
        assert!(result.unwrap().success);
    }

    #[test]
    fn parses_ue2_and_ue1_logs() {
        let log = "Analyzing...\n\
            C:\\UT2004\\MyMod\\Classes\\MyGun.uc(42) : Error, Bad or missing expression in 'If'\n\
            Error: C:\\UnrealTournament\\Foo\\Classes\\FooMut.uc(7) : Error, Unrecognized type 'Weapn'\n\
            /opt/mods/MyMod/Classes/X.uc(3) : Warning, Unused local 'i'\n\
            Compile aborted due to errors.\n";
        let d = parse_diagnostics(log);
        assert_eq!(d.len(), 3);
        assert_eq!(d[0].class, "MyGun");
        assert_eq!(d[0].line, 42);
        assert_eq!(d[0].severity, Severity::Error);
        assert_eq!(d[0].message, "Bad or missing expression in 'If'");
        assert_eq!(d[1].class, "FooMut");
        assert_eq!(d[1].message, "Unrecognized type 'Weapn'");
        assert_eq!(d[2].severity, Severity::Warning);
        assert_eq!(d[2].file, "/opt/mods/MyMod/Classes/X.uc");
    }

    #[test]
    fn parses_ut3_log_with_spaces_and_summary_repeat() {
        let log = "Z:\\home\\user\\Steam\\steamapps\\common\\Unreal Tournament 3\\Development\\Src\\TestMut\\Classes\\TestMut.uc(5) : Error, Bad or missing expression in '='\r\n\
            Compile aborted due to errors.\r\n\
            Warning/Error Summary\r\n\
            ---------------------\r\n\
            Z:\\home\\user\\Steam\\steamapps\\common\\Unreal Tournament 3\\Development\\Src\\TestMut\\Classes\\TestMut.uc(5) : Error, Bad or missing expression in '='\r\n\
            Failure - 1 error(s), 0 warning(s)\r\n";
        let d = parse_diagnostics(log);
        assert_eq!(d.len(), 1);
        assert!(d[0].file.starts_with("Z:\\home"));
        assert!(d[0].file.contains("Unreal Tournament 3"));
        assert_eq!(d[0].class, "TestMut");
        assert_eq!(d[0].line, 5);
        assert_eq!(d[0].message, "Bad or missing expression in '='");
        let d = parse_diagnostics("Error: Z:\\UT3\\Src\\A\\Classes\\B.uc(2) : Error, x\n");
        assert_eq!(d[0].file, "Z:\\UT3\\Src\\A\\Classes\\B.uc");
    }

    #[cfg(unix)]
    #[test]
    fn plans_ut3_under_proton() {
        let base = std::env::temp_dir().join(format!("unrealizer-ut3-{}", std::process::id()));
        let steamapps = base.join("steamapps");
        let root = steamapps.join("common/Unreal Tournament 3");
        let proton = steamapps.join("common/Proton - Experimental");
        let compat = steamapps.join("compatdata").join(UT3_STEAM_APP_ID);
        let user = compat
            .join("pfx")
            .join(UT3_DOCS_IN_PREFIX)
            .join(UT3_USER_REL);
        std::fs::create_dir_all(root.join("Binaries")).unwrap();
        std::fs::create_dir_all(proton.join("files/bin")).unwrap();
        std::fs::create_dir_all(proton.join("files/share/fonts")).unwrap();
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(root.join("Binaries/UT3.com"), b"").unwrap();
        std::fs::write(root.join("Binaries/UT3.exe"), b"").unwrap();
        std::fs::write(proton.join("files/bin/wine"), b"").unwrap();
        std::fs::write(
            compat.join("config_info"),
            format!(
                "experimental-11.0\n{}/\n",
                proton.join("files/share/fonts").display()
            ),
        )
        .unwrap();
        let install = GameInstall {
            game: Game::Ut3,
            root: root.clone(),
        };
        let p = plan(&install, "MyMod").unwrap();
        assert_eq!(p.compiler, root.join("Binaries/UT3.com"));
        assert_eq!(p.launcher, Some(proton.join("files/bin/wine")));
        assert_eq!(p.classes_dir, user.join("Src/MyMod/Classes"));
        assert!(p
            .env
            .iter()
            .any(|(k, v)| k == "WINEPREFIX" && Path::new(v) == compat.join("pfx")));
        assert!(p.can_run(), "{:?}", p.problems);
        assert!(p.command_line().contains("WINEPREFIX="));
        std::fs::remove_dir_all(&base).ok();
    }

    #[cfg(unix)]
    #[test]
    fn timeout_kills_a_hung_compiler() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "echo hi; sleep 30"]);
        let out = output_with_timeout(cmd, Duration::from_millis(300)).unwrap();
        assert!(out.timed_out);
        assert!(!out.success);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "hi");
    }

    #[test]
    fn ini_editing_keeps_order_and_line_endings() {
        let ini = "[Engine.Engine]\r\nA=1\r\n\r\n[Editor.EditorEngine]\r\nEditPackages=Core\r\nEditPackages=Engine\r\n\r\n[Other]\r\nB=2\r\n";
        assert!(!ini_section_has(
            ini,
            "Editor.EditorEngine",
            "EditPackages=MyMod"
        ));
        let out = ini_add_line(ini, "Editor.EditorEngine", "EditPackages=MyMod");
        assert!(out.contains("EditPackages=Engine\r\nEditPackages=MyMod\r\n\r\n[Other]"));
        assert!(ini_section_has(
            &out,
            "editor.editorengine",
            "editpackages=mymod"
        ));
        let out = ini_add_line("[A]\nx=1\n", "ModPackages", "ModPackages=Foo");
        assert!(out.ends_with("[ModPackages]\nModPackages=Foo\n"));
    }

    #[test]
    fn failed_launch_preserves_the_first_backup_and_prior_registrations() {
        let root = std::env::temp_dir().join(format!("ucc-ini-{}", std::process::id()));
        let install = GameInstall {
            game: Game::Ut2004,
            root,
        };
        let system = install.root.join("System");
        std::fs::create_dir_all(&system).unwrap();
        let ini = system.join("UT2004.ini");
        let original = b"[Editor.EditorEngine]\r\nEditPackages=Core\r\n;\xff\r\n";
        std::fs::write(&ini, original).unwrap();
        assert!(register(&plan(&install, "Keep").unwrap()).unwrap());
        let previous = std::fs::read(&ini).unwrap();
        for name in ["First", "Second", "Keep"] {
            let mut p = plan(&install, name).unwrap();
            p.launcher = None;
            p.compiler = system.join("missing-compiler");
            assert!(run_registered(&p).is_err());
            assert_eq!(std::fs::read(&ini).unwrap(), previous);
            assert_eq!(
                std::fs::read(system.join("UT2004.ini.bak")).unwrap(),
                original
            );
        }
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn failed_compiler_discards_partial_output_and_only_its_own_ini_line() {
        let root = std::env::temp_dir().join(format!("ucc-partial-{}", std::process::id()));
        let install = GameInstall {
            game: Game::Ut2004,
            root,
        };
        let mut p = plan(&install, "MyMod").unwrap();
        std::fs::create_dir_all(&p.working_dir).unwrap();
        p.launcher = None;
        p.compiler = "/bin/sh".into();
        p.args = vec![
            "-c".into(),
            "echo partial > MyMod.u; echo '; other edit' >> UT2004.ini; exit 1".into(),
        ];
        let original = "[Other]\nEditPackages=MyMod\n[Editor.EditorEngine]\nEditPackages=Core\n";
        for existing in [true, false] {
            std::fs::write(&p.ini, original).unwrap();
            if existing {
                std::fs::write(&p.output, b"working package").unwrap();
            }
            assert!(!run_registered(&p).unwrap().success);
            if existing {
                assert_eq!(std::fs::read(&p.output).unwrap(), b"working package");
                std::fs::remove_file(&p.output).unwrap();
            } else {
                assert!(!p.output.exists());
            }
            assert_eq!(
                std::fs::read_to_string(&p.ini).unwrap(),
                format!("{original}; other edit\n")
            );
        }
        std::fs::remove_dir_all(install.root).unwrap();
    }

    #[test]
    fn plans_ut2004_layout() {
        let dir = std::env::temp_dir().join(format!("unrealizer-ucc-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("System")).unwrap();
        std::fs::write(dir.join("System/UCC.exe"), b"").unwrap();
        let install = GameInstall {
            game: Game::Ut2004,
            root: dir.clone(),
        };
        let p = plan(&install, "MyMod").unwrap();
        assert_eq!(p.dialect, Dialect::Ue2);
        assert_eq!(p.classes_dir, dir.join("MyMod/Classes"));
        assert_eq!(p.output, dir.join("System/MyMod.u"));
        assert_eq!(p.ini_line, "EditPackages=MyMod");
        assert!(p.command_line().contains("make"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
