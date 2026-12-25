// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The UnrealScript workspace: a class browser, a highlighted code editor
//! with go-to-definition, a plain-language helper, mod templates, and
//! compiling through the game's own `ucc`.
//!
//! All language knowledge lives in `unrealizer_core::script`; this file is
//! only UI. [`ScriptEditor::ui`] draws into any `Ui`, so it can live in the
//! viewer's central area or anywhere else.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui::{self, text::LayoutJob, Color32, FontId, RichText, TextFormat};
use unrealizer_core::files::write_atomic;
use unrealizer_core::games::{default_steam_roots, detect_installs, Game, GameInstall};
use unrealizer_core::script::compile::{self, CompilePlan, CompileResult, Diagnostic, Severity};
use unrealizer_core::script::help::{explain_error, explain_symbol, SymbolHelp};
use unrealizer_core::script::index::ClassIndex;
use unrealizer_core::script::lexer::{line_of, tokenize, word_at, TokenKind};
use unrealizer_core::script::outline::{outline, MemberKind};
use unrealizer_core::script::source::{
    find_uc_files, read_package_scripts, read_uc_file, ClassSource, TextEncoding,
};
use unrealizer_core::script::templates::{self, Place, TemplateKind};
use unrealizer_core::script::Dialect;

use crate::theme;

struct SyntaxColors {
    keyword: Color32,
    modifier: Color32,
    type_name: Color32,
    number: Color32,
    string: Color32,
    name: Color32,
    comment: Color32,
    punct: Color32,
}

impl SyntaxColors {
    fn for_theme(kind: theme::ThemeKind) -> Self {
        if kind.palette().dark_mode {
            SyntaxColors {
                keyword: Color32::from_rgb(0x5C, 0x9C, 0xE6),
                modifier: Color32::from_rgb(0xC5, 0x86, 0xC0),
                type_name: Color32::from_rgb(0x4E, 0xC9, 0xB0),
                number: Color32::from_rgb(0xB5, 0xCE, 0xA8),
                string: Color32::from_rgb(0xCE, 0x91, 0x78),
                name: Color32::from_rgb(0xD7, 0xBA, 0x7D),
                comment: Color32::from_rgb(0x6A, 0x99, 0x55),
                punct: Color32::from_rgb(0xA8, 0xA8, 0xA8),
            }
        } else {
            SyntaxColors {
                keyword: Color32::from_rgb(0x00, 0x52, 0xB3),
                modifier: Color32::from_rgb(0x88, 0x26, 0x8F),
                type_name: Color32::from_rgb(0x0B, 0x72, 0x62),
                number: Color32::from_rgb(0x16, 0x6E, 0x35),
                string: Color32::from_rgb(0xA3, 0x34, 0x1A),
                name: Color32::from_rgb(0x8B, 0x52, 0x05),
                comment: Color32::from_rgb(0x3E, 0x73, 0x33),
                punct: Color32::from_rgb(0x4C, 0x55, 0x64),
            }
        }
    }
}
const FONT_SIZE: f32 = 13.0;

struct Buffer {
    uid: u64,
    class: String,
    package: String,
    /// The file it saves to; `None` for read-only sources from packages.
    path: Option<PathBuf>,
    text: String,
    saved: String,
    crlf: bool,
    /// How the file on disk stores its text, so that saving keeps it.
    encoding: TextEncoding,
    dialect: Dialect,
    /// Where the text came from, for the tab tooltip.
    origin: PathBuf,
    goto_line: Option<usize>,
    /// Byte offset of the text cursor.
    cursor: usize,
}

impl Buffer {
    fn read_only(&self) -> bool {
        self.path.is_none()
    }

    fn dirty(&self) -> bool {
        self.text != self.saved
    }

    fn name(&self) -> String {
        self.path
            .as_ref()
            .map(|p| file_name(p))
            .unwrap_or_else(|| self.class.clone())
    }

    /// Whether saving to `path` would drop text this buffer never showed.
    /// Only a missing file is safe to assume new; other read errors are errors.
    fn changed_on_disk(&self, path: &Path) -> std::io::Result<bool> {
        let same = |a: &str, b: &str| a.replace("\r\n", "\n") == b.replace("\r\n", "\n");
        match read_uc_file(path, self.dialect) {
            Ok(disk) => Ok(!same(&disk.text, &self.saved) && !same(&disk.text, &self.text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

enum Job {
    Classes {
        label: String,
        sources: Vec<ClassSource>,
        notes: Vec<String>,
        auto_open: Option<String>,
    },
    Compiled(Result<CompileResult, String>),
}

struct NewMod {
    kind: TemplateKind,
    package: String,
    name: String,
    dialect: Dialect,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum BottomTab {
    Problems,
    Log,
}

/// Cached highlight of the active buffer, so layout isn't redone every frame.
#[derive(Default)]
struct HighlightCache {
    key: u64,
    job: Option<LayoutJob>,
}

pub struct ScriptEditor {
    index: ClassIndex,
    /// Language used for new buffers and highlighting of loose files.
    pub dialect: Dialect,
    installs: Vec<GameInstall>,
    install: Option<usize>,
    buffers: Vec<Buffer>,
    active: Option<usize>,
    next_uid: u64,
    /// The mod's `Classes/` folder new files go to.
    mod_dir: Option<PathBuf>,
    class_filter: String,
    expanded: HashSet<String>,
    open_path: String,
    busy: Option<String>,
    tx: mpsc::Sender<Job>,
    rx: mpsc::Receiver<Job>,
    diagnostics: Vec<Diagnostic>,
    selected_diag: Option<usize>,
    log: String,
    messages: Vec<(Color32, String)>,
    bottom: BottomTab,
    pending_register: Option<CompilePlan>,
    pending_close: Option<u64>,
    /// A buffer that was not saved because its file changed on disk.
    pending_overwrite: Option<u64>,
    new_mod: Option<NewMod>,
    highlight: HighlightCache,
    help: Option<(String, Option<SymbolHelp>)>,
}

impl Default for ScriptEditor {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .unwrap_or_default();
        let installs: Vec<GameInstall> = detect_installs(&default_steam_roots(&home), &[])
            .into_iter()
            .filter(|i| matches!(i.game, Game::Ut99 | Game::Ut2004 | Game::Ut3))
            .collect();
        let mut editor = ScriptEditor {
            index: ClassIndex::default(),
            dialect: Dialect::Ue2,
            install: None,
            installs,
            buffers: Vec::new(),
            active: None,
            next_uid: 0,
            mod_dir: None,
            class_filter: String::new(),
            expanded: HashSet::new(),
            open_path: String::new(),
            busy: None,
            tx,
            rx,
            diagnostics: Vec::new(),
            selected_diag: None,
            log: String::new(),
            messages: Vec::new(),
            bottom: BottomTab::Problems,
            pending_register: None,
            pending_close: None,
            pending_overwrite: None,
            new_mod: None,
            highlight: HighlightCache::default(),
            help: None,
        };
        if !editor.installs.is_empty() {
            editor.select_install(Some(0));
        }
        editor
    }
}

fn has_uc_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("uc"))
        })
    })
}

impl ScriptEditor {
    /// True when any open script buffer has unsaved edits.
    pub fn has_dirty_buffers(&self) -> bool {
        self.buffers.iter().any(Buffer::dirty)
    }

    /// Display names of all open script buffers with unsaved edits.
    pub fn dirty_buffer_names(&self) -> Vec<String> {
        self.buffers
            .iter()
            .filter(|b| b.dirty())
            .map(Buffer::name)
            .collect()
    }

    /// Save every dirty buffer that has a backing file path. Returns `true`
    /// only if every dirty buffer saved cleanly. Refuses before writing if
    /// multiple dirty buffers target the same canonical file path.
    pub fn save_all_dirty(&mut self) -> bool {
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for b in &self.buffers {
            if !b.dirty() {
                continue;
            }
            let Some(path) = &b.path else {
                self.note(
                    theme::error(),
                    format!("Cannot save {}: buffer has no file path", b.class),
                );
                return false;
            };
            let key = normalize_script_path(path);
            if !seen.insert(key.clone()) {
                self.note(
                    theme::error(),
                    format!(
                        "Refusing to bulk-save conflicting buffers for {}",
                        key.display()
                    ),
                );
                return false;
            }
        }
        let mut ok = true;
        for i in 0..self.buffers.len() {
            if self.buffers[i].dirty() {
                if self.save(i) {
                    self.reindex(i);
                } else {
                    ok = false;
                }
            }
        }
        ok
    }

    fn discard_buffer(&mut self, i: usize) {
        if let Some(b) = self.buffers.get(i) {
            if let Some(path) = b
                .path
                .clone()
                .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("uc")))
            {
                let dialect = b.dialect;
                // Live indexing may have added a different declaration for this file.
                let target = normalize_script_path(&path);
                let saved = read_uc_file(&path, dialect)
                    .ok()
                    .map(|src| self.index.insert(src));
                let stale: HashSet<_> = self
                    .index
                    .classes()
                    .iter()
                    .enumerate()
                    .filter(|(i, e)| {
                        Some(*i) != saved
                            && !e.source.from_package
                            && normalize_script_path(&e.source.origin) == target
                    })
                    .map(|(i, _)| i)
                    .collect();
                if !stale.is_empty() {
                    let mut rebuilt = ClassIndex::default();
                    rebuilt.extend(
                        self.index
                            .classes()
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| !stale.contains(i))
                            .map(|(_, e)| (*e.source).clone()),
                    );
                    self.index = rebuilt;
                }
            }
        }
        self.close_buffer(i);
    }

    fn close_buffer(&mut self, i: usize) {
        if i >= self.buffers.len() {
            return;
        }
        let uid = self.buffers[i].uid;
        if self.pending_close == Some(uid) {
            self.pending_close = None;
        }
        self.buffers.remove(i);
        self.active = match self.active {
            Some(a) if a > i => Some(a - 1),
            Some(a) if a == i => (!self.buffers.is_empty()).then(|| i.min(self.buffers.len() - 1)),
            a => a,
        };
        self.highlight.key = 0;
    }

    fn request_close_buffer(&mut self, i: usize) {
        let Some(b) = self.buffers.get(i) else {
            return;
        };
        if b.dirty() {
            self.pending_close = Some(b.uid);
        } else {
            self.close_buffer(i);
        }
    }

    fn note(&mut self, color: Color32, text: impl Into<String>) {
        let text = text.into();
        tracing::info!("script: {text}");
        self.messages.push((color, text));
        if self.messages.len() > 200 {
            self.messages.remove(0);
        }
    }

    /// Switch to an install of `game` (the game of the package open in the
    /// viewer), unless work in another game is already open here.
    pub fn follow_game(&mut self, game: Game) {
        let current = self.install.and_then(|i| self.installs.get(i));
        if current.is_some_and(|i| i.game == game)
            || !self.buffers.is_empty()
            || !self.index.is_empty()
        {
            return;
        }
        if let Some(i) = self.installs.iter().position(|x| x.game == game) {
            self.select_install(Some(i));
        }
    }

    fn select_install(&mut self, i: Option<usize>) {
        self.install = i;
        if let Some(inst) = i.and_then(|i| self.installs.get(i)) {
            self.dialect = match inst.game {
                Game::Ut99 => Dialect::Ue1,
                Game::Ut3 => Dialect::Ue3,
                _ => Dialect::Ue2,
            };
        }
    }

    // ---- loading -------------------------------------------------------

    /// Open what the app was started with: a `.uc` file (its whole package
    /// is indexed too) or a folder of sources.
    pub fn open_start(&mut self, ctx: &egui::Context, path: &Path) {
        if path.is_file() {
            if let Some(classes) = path.parent() {
                self.open_path(ctx, classes);
            }
        }
        self.open_path(ctx, path);
    }

    /// Index every class with source in a game's script packages.
    pub fn load_install_classes(&mut self, ctx: &egui::Context) {
        let Some(inst) = self.install.and_then(|i| self.installs.get(i)).cloned() else {
            return;
        };
        if inst.game == Game::Ut3 {
            self.note(
                theme::warn(),
                "UT3 shipped its script packages without source. Download Epic's UT3 script source \
                 release and open its folder here to browse and jump through the stock classes.",
            );
            return;
        }
        let system = inst.root.join("System");
        self.spawn_load(ctx, inst.game.display_name().to_string(), move || {
            let mut sources = Vec::new();
            let mut notes = Vec::new();
            let mut packages: Vec<PathBuf> = std::fs::read_dir(&system)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("u")))
                        .collect()
                })
                .unwrap_or_default();
            packages.sort();
            for p in packages {
                match read_package_scripts(&p) {
                    Ok(s) => sources.extend(s.sources),
                    Err(e) => notes.push(format!("{e}")),
                }
            }
            (sources, notes)
        });
    }

    fn spawn_load(
        &mut self,
        ctx: &egui::Context,
        label: String,
        work: impl FnOnce() -> (Vec<ClassSource>, Vec<String>) + Send + 'static,
    ) {
        self.spawn_load_with_open(ctx, label, None, work);
    }

    fn spawn_load_with_open(
        &mut self,
        ctx: &egui::Context,
        label: String,
        auto_open: Option<String>,
        work: impl FnOnce() -> (Vec<ClassSource>, Vec<String>) + Send + 'static,
    ) {
        self.busy = Some(format!("Reading {label}…"));
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let (sources, notes) =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
                    Ok(pair) => pair,
                    Err(_) => (
                        Vec::new(),
                        vec!["Internal panic while reading scripts".into()],
                    ),
                };
            let _ = tx.send(Job::Classes {
                label,
                sources,
                notes,
                auto_open,
            });
            ctx.request_repaint();
        });
    }

    /// Open a `.uc` / config file or extract scripts from a package and open `class_name`
    /// (or the first class when `class_name` is `None`).
    pub fn open_package_class(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
        class_name: Option<String>,
    ) {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "uc" | "uci" | "int" | "upl" | "ini") || path.is_dir() {
            self.open_path(ctx, path);
            return;
        }
        let p = path.to_path_buf();
        let target = class_name.unwrap_or_default();
        self.spawn_load_with_open(ctx, file_name(path), Some(target), move || {
            match read_package_scripts(&p) {
                Ok(s) => {
                    let notes = s.empty_reason().into_iter().collect();
                    (s.sources, notes)
                }
                Err(e) => (Vec::new(), vec![e.to_string()]),
            }
        });
    }

    /// Open a `.uc` file, a `.u` package, or a folder of `.uc` files.
    pub fn open_path(&mut self, ctx: &egui::Context, path: &Path) {
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("Classes"))
            {
                self.mod_dir = Some(path.to_path_buf());
            }
            let dir = path.to_path_buf();
            let dialect = self.dialect;
            self.spawn_load(ctx, dir.display().to_string(), move || {
                let mut notes = Vec::new();
                let files = find_uc_files(&dir, 20_000);
                if files.is_empty() {
                    notes.push(format!("No .uc files under {}", dir.display()));
                }
                let sources = files
                    .iter()
                    .filter_map(|f| match read_uc_file(f, dialect) {
                        Ok(s) => Some(s),
                        Err(e) => {
                            notes.push(format!("{}: {e}", f.display()));
                            None
                        }
                    })
                    .collect();
                (sources, notes)
            });
            return;
        }
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "uc" | "uci" | "int" | "upl" | "ini" => match read_uc_file(path, self.dialect) {
                Ok(mut src) => {
                    if ext == "uc" {
                        src.dialect = Dialect::guess(&src.text);
                        if let Some(dir) = path.parent().filter(|d| {
                            d.file_name()
                                .is_some_and(|n| n.eq_ignore_ascii_case("Classes"))
                        }) {
                            self.mod_dir = Some(dir.to_path_buf());
                        }
                        self.index.insert(src.clone());
                    }
                    let (crlf, encoding) = file_format(path);
                    self.open_buffer(src, Some(path.to_path_buf()), crlf, encoding);
                }
                Err(e) => self.note(theme::error(), format!("{}: {e}", path.display())),
            },
            _ => {
                let p = path.to_path_buf();
                self.spawn_load(ctx, file_name(path), move || {
                    match read_package_scripts(&p) {
                        Ok(s) => {
                            let notes = s.empty_reason().into_iter().collect();
                            (s.sources, notes)
                        }
                        Err(e) => (Vec::new(), vec![e.to_string()]),
                    }
                });
            }
        }
    }

    fn poll_jobs(&mut self) {
        while let Ok(job) = self.rx.try_recv() {
            match job {
                Job::Classes {
                    label,
                    sources,
                    notes,
                    auto_open,
                } => {
                    self.busy = None;
                    let n = sources.len();
                    let first_class = sources.first().map(|s| s.class.clone());
                    let packages: HashSet<String> =
                        sources.iter().map(|s| s.package.clone()).collect();
                    if let Some(first) = sources.first() {
                        self.dialect = first.dialect;
                    }
                    self.index.extend(sources);
                    self.help = None;
                    for note in notes.iter().take(5) {
                        self.note(theme::warn(), note.clone());
                    }
                    if let Some(want) = auto_open {
                        let pick = if want.is_empty() {
                            first_class.as_deref()
                        } else {
                            Some(want.as_str())
                        };
                        if let Some(idx) = pick.and_then(|c| self.index.find(c)) {
                            self.open_class(idx, 1);
                        }
                    }
                    let color = if n > 0 { theme::ok() } else { theme::warn() };
                    self.note(
                        color,
                        format!(
                            "{label}: indexed {n} classes from {} package(s). {} classes known.",
                            packages.len(),
                            self.index.len()
                        ),
                    );
                }
                Job::Compiled(result) => {
                    self.busy = None;
                    match result {
                        Ok(r) => {
                            self.log = r.log;
                            self.diagnostics = r.diagnostics;
                            self.selected_diag = None;
                            let errors = self
                                .diagnostics
                                .iter()
                                .filter(|d| d.severity == Severity::Error)
                                .count();
                            if r.success {
                                self.note(
                                    theme::ok(),
                                    format!(
                                        "Compiled with {} warning(s).",
                                        self.diagnostics.len() - errors
                                    ),
                                );
                                self.bottom = BottomTab::Problems;
                            } else {
                                self.note(theme::error(), format!("Compile failed: {errors} error(s). See Problems and the compiler log."));
                                self.bottom = if self.diagnostics.is_empty() {
                                    BottomTab::Log
                                } else {
                                    BottomTab::Problems
                                };
                            }
                            self.highlight.key = 0;
                        }
                        Err(e) => self.note(theme::error(), e),
                    }
                }
            }
        }
    }

    // ---- buffers -------------------------------------------------------

    fn open_buffer(
        &mut self,
        src: ClassSource,
        path: Option<PathBuf>,
        crlf: bool,
        encoding: TextEncoding,
    ) -> usize {
        let norm_path = path.as_deref().map(normalize_script_path);
        if let Some(i) = self
            .buffers
            .iter()
            .position(|b| match (&norm_path, &b.path) {
                (Some(np), Some(bp)) => normalize_script_path(bp) == *np,
                (None, None) => {
                    b.class.eq_ignore_ascii_case(&src.class)
                        && b.package.eq_ignore_ascii_case(&src.package)
                        && b.origin == src.origin
                }
                _ => false,
            })
        {
            self.active = Some(i);
            return i;
        }
        self.next_uid += 1;
        self.buffers.push(Buffer {
            uid: self.next_uid,
            class: src.class.clone(),
            package: src.package.clone(),
            origin: src.origin,
            path: path.map(|p| std::path::absolute(&p).unwrap_or(p)),
            saved: src.text.clone(),
            text: src.text,
            crlf,
            encoding,
            dialect: src.dialect,
            goto_line: None,
            cursor: 0,
        });
        self.active = Some(self.buffers.len() - 1);
        self.buffers.len() - 1
    }

    /// Open an indexed class at a line.
    fn open_class(&mut self, class: usize, line: usize) {
        let Some(entry) = self.index.get(class) else {
            return;
        };
        let src = (*entry.source).clone();
        let path = (!src.from_package).then(|| src.origin.clone());
        let norm_path = path.as_deref().map(normalize_script_path);
        // An open, edited buffer is newer than the index; reuse it.
        let existing = self
            .buffers
            .iter()
            .position(|b| match (&norm_path, &b.path) {
                (Some(np), Some(bp)) => normalize_script_path(bp) == *np,
                (None, None) => {
                    b.class.eq_ignore_ascii_case(&src.class)
                        && b.package.eq_ignore_ascii_case(&src.package)
                        && b.origin == src.origin
                }
                _ => false,
            });
        let i = match existing {
            Some(i) => i,
            None => {
                let (crlf, encoding) = path
                    .as_deref()
                    .map_or((false, TextEncoding::Utf8), file_format);
                // A folder scan can finish after a newer save.
                let src = path
                    .as_deref()
                    .and_then(|p| read_uc_file(p, src.dialect).ok())
                    .unwrap_or(src);
                self.open_buffer(src, path, crlf, encoding)
            }
        };
        self.active = Some(i);
        self.buffers[i].goto_line = Some(line.max(1));
        // A loose source file in a Classes folder is a mod you can add to.
        if self.mod_dir.is_none() {
            self.mod_dir = self.buffers[i]
                .path
                .as_ref()
                .and_then(|p| p.parent())
                .filter(|d| {
                    d.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case("Classes"))
                })
                .map(Path::to_path_buf);
        }
    }

    /// Save a buffer, unless another program changed its file since it was
    /// opened. Then ask first.
    fn save(&mut self, i: usize) -> bool {
        let b = &self.buffers[i];
        match b.path.as_deref().map(|p| b.changed_on_disk(p)) {
            Some(Ok(true)) => {
                let msg = format!("{} was changed by another program; not saved.", b.name());
                self.pending_overwrite = Some(b.uid);
                self.note(theme::warn(), msg);
                false
            }
            Some(Err(e)) => {
                let msg = format!(
                    "Couldn't save {}: it can't be read to check for other changes: {e}",
                    b.name()
                );
                self.note(theme::error(), msg);
                false
            }
            _ => self.write(i),
        }
    }

    fn write(&mut self, i: usize) -> bool {
        let b = &mut self.buffers[i];
        let Some(path) = b.path.clone() else {
            return false;
        };
        let text = if b.crlf {
            b.text.replace("\r\n", "\n").replace('\n', "\r\n")
        } else {
            b.text.clone()
        };
        let bytes = b.encoding.encode(&text);
        let result = crate::prefs::non_empty_parent(&path)
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| write_atomic(&path, &bytes));
        match result {
            Ok(()) => {
                b.saved = b.text.clone();
                let msg = format!("Saved {}", path.display());
                self.note(theme::ok(), msg);
                true
            }
            Err(e) => {
                self.note(
                    theme::error(),
                    format!("Couldn't save {}: {e}", path.display()),
                );
                false
            }
        }
    }

    fn reindex(&mut self, i: usize) {
        let b = &self.buffers[i];
        if b.path
            .as_ref()
            .is_some_and(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("uc")))
        {
            self.index.insert(ClassSource {
                class: b.class.clone(),
                package: b.package.clone(),
                dialect: b.dialect,
                text: b.text.clone(),
                origin: b.path.clone().unwrap_or_default(),
                from_package: false,
            });
        }
    }

    // ---- templates ------------------------------------------------------

    fn current_install(&self) -> Option<&GameInstall> {
        self.install.and_then(|i| self.installs.get(i))
    }

    /// Where a new mod package's files go: inside the selected game, or a
    /// local `UnrealScript/<Pkg>` folder when no game is selected.
    fn mod_layout(&self, package: &str) -> (PathBuf, PathBuf, PathBuf) {
        if let Some(plan) = self
            .current_install()
            .and_then(|i| compile::plan(i, package).ok())
        {
            let root = self
                .current_install()
                .map(|i| i.root.clone())
                .unwrap_or_default();
            let config = plan.ini.parent().map(Path::to_path_buf).unwrap_or_default();
            return (plan.classes_dir, root.join("System"), config);
        }
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let base = home
            .unwrap_or_default()
            .join("UnrealizerMods")
            .join(package);
        (
            base.join("Classes"),
            base.join("System"),
            base.join("Config"),
        )
    }

    fn create_mod(&mut self, m: &NewMod) {
        let (classes, system, config) = self.mod_layout(&m.package);
        // A compiled package without sources is someone else's mod, and
        // compiling a new one of that name would replace it. UT3 builds into
        // its user folder, so the compiler plan says where to look.
        let built = self
            .current_install()
            .and_then(|i| compile::plan(i, &m.package).ok())
            .map_or_else(|| system.join(format!("{}.u", m.package)), |p| p.output);
        if built.is_file() && !has_uc_files(&classes) {
            self.note(
                theme::error(),
                format!(
                    "{} already exists. Pick another package name.",
                    built.display()
                ),
            );
            return;
        }
        let files = templates::render(m.kind, m.dialect, &m.package, &m.name);
        let mut primary = None;
        for f in files {
            let dir = match f.place {
                Place::Classes => &classes,
                Place::System => &system,
                Place::Config => &config,
            };
            let path = dir.join(&f.name);
            if path.exists() {
                self.note(
                    theme::warn(),
                    format!("{} already exists; left it unchanged.", path.display()),
                );
            } else {
                let text = f.contents.replace('\n', "\r\n");
                if let Err(e) =
                    std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, text))
                {
                    self.note(
                        theme::error(),
                        format!("Couldn't write {}: {e}", path.display()),
                    );
                    continue;
                }
                self.note(theme::ok(), format!("Created {}", path.display()));
            }
            let mut src = match read_uc_file(&path, m.dialect) {
                Ok(src) => src,
                Err(e) => {
                    self.note(
                        theme::error(),
                        format!("Couldn't read {}: {e}", path.display()),
                    );
                    continue;
                }
            };
            src.package = m.package.clone();
            let main = f.place == Place::Classes && src.class == m.name;
            if f.place == Place::Classes {
                self.index.insert(src.clone());
            }
            let (crlf, encoding) = file_format(&path);
            let i = self.open_buffer(src, Some(path), crlf, encoding);
            if main {
                primary = Some(i);
            }
        }
        self.mod_dir = Some(classes);
        self.active = primary.or(self.active);
    }

    fn new_subclass(&mut self, parent: &str) {
        let Some(dir) = self.mod_dir.clone() else {
            return;
        };
        let package = dir
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "MyMod".into());
        let name = format!("My{parent}");
        let path = dir.join(format!("{name}.uc"));
        let text = format!(
            "//=============================================================================\n\
             // {name}: your version of {parent}. Override its functions below and\n\
             // change its defaults in defaultproperties.\n\
             //=============================================================================\n\
             class {name} extends {parent};\n\n\
             defaultproperties\n{{\n}}\n"
        );
        let src = ClassSource {
            class: name,
            package,
            dialect: self.dialect,
            text: if path.exists() { String::new() } else { text },
            origin: path.clone(),
            from_package: false,
        };
        if path.exists() {
            self.open_path(&egui::Context::default(), &path);
            return;
        }
        let i = self.open_buffer(src, Some(path), true, TextEncoding::Utf8);
        self.buffers[i].saved.clear(); // unsaved until the user saves
        self.reindex(i);
    }

    // ---- compiling ------------------------------------------------------

    fn compile_classes(&self) -> Option<&Path> {
        self.active
            .and_then(|i| self.buffers[i].path.as_ref())
            .and_then(|p| p.parent())
            .filter(|d| {
                d.file_name()
                    .is_some_and(|n| n.eq_ignore_ascii_case("Classes"))
            })
            .or(self.mod_dir.as_deref())
    }

    fn compile_package(&self) -> Option<String> {
        self.compile_classes()?
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
    }

    fn compile(&mut self, ctx: &egui::Context) {
        let Some(inst) = self.current_install().cloned() else {
            self.note(theme::warn(), "Pick a game install to compile with.");
            return;
        };
        let Some(package) = self.compile_package() else {
            self.note(
                theme::warn(),
                "Open or create a mod first (New mod…). Stock classes can't be recompiled.",
            );
            return;
        };
        let plan = match compile::plan(&inst, &package) {
            Ok(p) => p,
            Err(e) => return self.note(theme::error(), e),
        };
        for p in &plan.problems {
            self.note(theme::error(), p.clone());
        }
        if !plan.can_run() {
            return;
        }
        let in_place = self
            .compile_classes()
            .is_some_and(|d| same_dir(d, &plan.classes_dir));
        if !in_place {
            self.note(
                theme::warn(),
                format!(
                    "{} compiles sources from {}. Create the mod with a game selected, or move your Classes folder there.",
                    inst.game.display_name(),
                    plan.classes_dir.display()
                ),
            );
            return;
        }
        if !compile::is_registered(&plan) {
            self.pending_register = Some(plan);
            return;
        }
        self.start_compile(ctx, plan);
    }

    /// Run the plan the user approved, not one rebuilt from whichever tab is
    /// open by now.
    fn approve_registration(&mut self, ctx: &egui::Context) {
        if let Some(plan) = self.pending_register.take() {
            self.start_compile(ctx, plan);
        }
    }

    /// Save, then run a plan that passed [`Self::compile`]'s checks.
    fn start_compile(&mut self, ctx: &egui::Context, plan: CompilePlan) {
        if !self.save_all_dirty() {
            return;
        }
        self.note(theme::text(), format!("Running {}", plan.command_line()));
        self.busy = Some(format!("Compiling {}…", plan.package));
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                compile::run_registered(&plan)
                    .map_err(|e| format!("Couldn't run the compiler: {e}"))
            })) {
                Ok(r) => r,
                Err(_) => Err("Internal panic while running the compiler".into()),
            };
            let _ = tx.send(Job::Compiled(result));
            ctx.request_repaint();
        });
    }

    fn diagnostic_buffer(&self, diag: &Diagnostic) -> Option<usize> {
        let package = diagnostic_package(diag);
        self.buffers.iter().position(|b| {
            !b.read_only()
                && b.class.eq_ignore_ascii_case(&diag.class)
                && package.is_none_or(|pkg| b.package.eq_ignore_ascii_case(pkg))
        })
    }

    fn open_diagnostic(&mut self, d: usize) {
        self.selected_diag = Some(d);
        let diag = self.diagnostics[d].clone();
        if let Some(i) = self.diagnostic_buffer(&diag) {
            self.active = Some(i);
            self.buffers[i].goto_line = Some(diag.line);
            return;
        }
        // The last opened mod can be another one than the one compiled.
        let package = diagnostic_package(&diag);
        let dir = [self.compile_classes(), self.mod_dir.as_deref()]
            .into_iter()
            .flatten()
            .find(|d| {
                package.is_none_or(|pkg| {
                    d.parent()
                        .and_then(Path::file_name)
                        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(pkg))
                })
            });
        if let Some(path) = dir
            .map(|d| d.join(format!("{}.uc", diag.class)))
            .filter(|p| p.is_file())
        {
            self.open_path(&egui::Context::default(), &path);
            if let Some(i) = self.active {
                self.buffers[i].goto_line = Some(diag.line);
            }
        } else if let Some(c) = self.index.find(&diag.class) {
            self.open_class(c, diag.line);
        }
    }

    fn go_to_definition(&mut self) {
        let Some(i) = self.active else {
            return;
        };
        let b = &self.buffers[i];
        let Some((s, e)) = word_at(&b.text, b.cursor) else {
            return;
        };
        let word = b.text[s..e].to_string();
        let from = self.index.find(&b.class);
        match self.index.definition(&word, from) {
            Some(def) => self.open_class(def.class, def.line),
            None => self.note(theme::warn(), format!("No definition found for '{word}'. Load the game's stock classes to search them.")),
        }
    }

    // ---- UI -------------------------------------------------------------

    /// Draw the whole workspace into `ui`.
    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.poll_jobs();
        self.shortcuts(&ctx);
        self.toolbar(ui);
        self.class_browser(ui);
        self.helper_panel(ui);
        self.bottom_panel(ui);
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::bg_deep()))
            .show(ui, |ui| self.editor_area(ui));
        self.new_mod_window(&ctx);
        self.register_window(&ctx);
        self.close_confirm_window(&ctx);
        if self.has_pending_file_conflict() {
            self.draw_pending_file_conflict(&ctx);
        }
        if self.busy.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let (save, f12) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::COMMAND, egui::Key::S),
                i.consume_key(egui::Modifiers::NONE, egui::Key::F12),
            )
        });
        if save {
            if let Some(i) = self.active {
                if self.save(i) {
                    self.reindex(i);
                }
            }
        }
        if f12 {
            self.go_to_definition();
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::Panel::top("script_toolbar")
            .frame(theme::header_frame())
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    let label = self
                        .current_install()
                        .map_or("No game".to_string(), |i| i.game.display_name().to_string());
                    let mut pick = None;
                    egui::ComboBox::from_id_salt("script_game")
                        .selected_text(label)
                        .width(210.0)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(self.install.is_none(), "No game").clicked() {
                                pick = Some(None);
                            }
                            for (i, inst) in self.installs.iter().enumerate() {
                                let r = ui.selectable_label(self.install == Some(i), inst.game.display_name());
                                if r.on_hover_text(inst.root.display().to_string()).clicked() {
                                    pick = Some(Some(i));
                                }
                            }
                        })
                        .response
                        .on_hover_text("The game you're modding: sets the language version, where mods go, and which compiler runs.");
                    if let Some(p) = pick {
                        self.select_install(p);
                    }
                    let can_load = self.install.is_some() && self.busy.is_none();
                    if ui
                        .add_enabled(can_load, egui::Button::new("📚 Load stock classes"))
                        .on_hover_text("Read the source of every class the game ships, for browsing and Go to definition.")
                        .clicked()
                    {
                        self.load_install_classes(&ctx);
                    }
                    egui::ComboBox::from_id_salt("script_dialect")
                        .selected_text(self.dialect.label())
                        .show_ui(ui, |ui| {
                            for d in Dialect::ALL {
                                ui.selectable_value(&mut self.dialect, d, d.label());
                            }
                        });
                    ui.separator();
                    if ui.button("✨ New mod…").on_hover_text("Start from a working mutator, weapon, character or game type.").clicked() {
                        self.new_mod = Some(NewMod {
                            kind: TemplateKind::Mutator,
                            package: "MyMod".into(),
                            name: default_class_name(TemplateKind::Mutator).into(),
                            dialect: self.dialect,
                        });
                    }
                    let editable = self.active.is_some_and(|i| !self.buffers[i].read_only());
                    ui.add_enabled_ui(editable, |ui| {
                        ui.menu_button("✂ Snippets", |ui| {
                            for s in templates::snippets(self.dialect) {
                                if ui.button(s.label).on_hover_text(s.help).clicked() {
                                    self.insert_at_cursor(s.body);
                                    ui.close();
                                }
                            }
                        })
                    });
                    if ui.add_enabled(editable, egui::Button::new("💾 Save")).on_hover_text("Ctrl+S").clicked() {
                        if let Some(i) = self.active {
                            if self.save(i) {
                                self.reindex(i);
                            }
                        }
                    }
                    let can_compile = self.install.is_some() && self.busy.is_none();
                    let pkg = self.compile_package();
                    let compile_label = match &pkg {
                        Some(p) => format!("▶ Compile {p}"),
                        None => "▶ Compile".into(),
                    };
                    if ui
                        .add_enabled(can_compile, egui::Button::new(compile_label))
                        .on_hover_text("Saves your files and runs the game's own compiler (ucc make).")
                        .clicked()
                    {
                        self.compile(&ctx);
                    }
                    ui.separator();
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut self.open_path)
                            .desired_width(260.0)
                            .hint_text("Open a .uc, .u package or folder…"),
                    );
                    let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    if (ui.button("Open").clicked() || enter) && !self.open_path.trim().is_empty() {
                        let p = PathBuf::from(self.open_path.trim());
                        if p.exists() {
                            self.open_path(&ctx, &p);
                        } else {
                            self.note(theme::error(), format!("{} doesn't exist", p.display()));
                        }
                    }
                    if let Some(b) = &self.busy {
                        ui.spinner();
                        ui.label(RichText::new(b).color(theme::text_dim()));
                    }
                });
            });
    }

    fn insert_at_cursor(&mut self, body: &str) {
        let Some(i) = self.active else {
            return;
        };
        let b = &mut self.buffers[i];
        let at = b.cursor.min(b.text.len());
        // Indent the snippet to the current line's indentation.
        let line_start = b.text[..at].rfind('\n').map_or(0, |p| p + 1);
        let indent: String = b.text[line_start..]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let body = body.replace('\n', &format!("\n{indent}"));
        let body = body.trim_end_matches([' ', '\t']).to_string();
        b.text.insert_str(at, &body);
        b.cursor = at + body.len();
    }

    fn class_browser(&mut self, ui: &mut egui::Ui) {
        let mut open: Option<(usize, usize)> = None;
        let mut subclass: Option<String> = None;
        let can_subclass = self.mod_dir.is_some();
        egui::Panel::left("script_classes")
            .resizable(true)
            .default_size(250.0)
            .min_size(180.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::panel_header(ui, "🗁", &format!("Classes ({})", self.index.len()));
                egui::Frame::new().inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                    let find = ui
                        .add(
                            egui::TextEdit::singleline(&mut self.class_filter)
                                .desired_width(f32::INFINITY)
                                .hint_text("🔍 Find class"),
                        )
                        .on_hover_text("Filter by name. Esc clears it.");
                    if find.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.class_filter.clear();
                    }
                });
                ui.separator();
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    if self.index.is_empty() {
                        egui::Frame::new().inner_margin(egui::Margin::same(6)).show(ui, |ui| {
                            ui.label(
                                RichText::new(
                                    "No classes yet.\n\nPick your game above and press Load stock classes, \
                                     or open a mod's Classes folder.",
                                )
                                .color(theme::text_dim()),
                            );
                        });
                        return;
                    }
                    let filter = self.class_filter.trim().to_ascii_lowercase();
                    if filter.is_empty() {
                        let roots = self.index.roots();
                        for r in roots {
                            self.class_row(ui, r, 0, &mut open, &mut subclass, can_subclass);
                        }
                    } else {
                        let mut hits: Vec<usize> = (0..self.index.len())
                            .filter(|&i| self.index.classes()[i].name().to_ascii_lowercase().contains(&filter))
                            .collect();
                        hits.sort_by_key(|&i| {
                            let n = self.index.classes()[i].name().to_ascii_lowercase();
                            (!n.starts_with(&filter), n.len(), n)
                        });
                        for &i in hits.iter().take(400) {
                            let e = &self.index.classes()[i];
                            let r = ui.selectable_label(false, format!("{}  ", e.name()));
                            let r = r.on_hover_text(format!(
                                "{}.{} extends {}\n{CLASS_HINT}",
                                e.source.package,
                                e.name(),
                                e.parent().unwrap_or("-")
                            ));
                            if r.clicked() {
                                open = Some((i, e.outline.line));
                            }
                            class_menu(&r, e.name(), (i, e.outline.line), &mut open, &mut subclass, can_subclass);
                        }
                    }
                });
            });
        if let Some((c, line)) = open {
            self.open_class(c, line);
        }
        if let Some(parent) = subclass {
            self.new_subclass(&parent);
        }
    }

    fn class_row(
        &mut self,
        ui: &mut egui::Ui,
        class: usize,
        depth: usize,
        open: &mut Option<(usize, usize)>,
        subclass: &mut Option<String>,
        can_subclass: bool,
    ) {
        if depth > 64 {
            return;
        }
        let children = self.index.children(class);
        let entry = &self.index.classes()[class];
        let name = entry.name().to_string();
        let key = name.to_ascii_lowercase();
        let package = entry.source.package.clone();
        let line = entry.outline.line;
        let expanded = self.expanded.contains(&key);
        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 12.0);
            let arrow = match (children.is_empty(), expanded) {
                (true, _) => "  ",
                (false, true) => "⏷",
                (false, false) => "⏵",
            };
            if ui
                .add(egui::Button::new(RichText::new(arrow).size(11.0)).frame(false))
                .clicked()
                && !children.is_empty()
            {
                if expanded {
                    self.expanded.remove(&key);
                } else {
                    self.expanded.insert(key.clone());
                }
            }
            let active = self
                .active
                .is_some_and(|i| self.buffers[i].class.eq_ignore_ascii_case(&name));
            let r = ui.selectable_label(active, RichText::new(&name).color(theme::text_bright()));
            let r = r.on_hover_text(format!(
                "{package} · {} subclasses\n{CLASS_HINT}",
                children.len()
            ));
            if r.clicked() {
                *open = Some((class, line));
            }
            class_menu(&r, &name, (class, line), open, subclass, can_subclass);
            ui.label(RichText::new(package).size(10.5).color(theme::text_dim()));
        });
        if expanded {
            for c in children {
                self.class_row(ui, c, depth + 1, open, subclass, can_subclass);
            }
        }
    }

    fn helper_panel(&mut self, ui: &mut egui::Ui) {
        let mut jump: Option<usize> = None;
        let mut subclass: Option<String> = None;
        let mut replace_word: Option<String> = None;
        egui::Panel::right("script_helper")
            .resizable(true)
            .default_size(300.0)
            .min_size(220.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::panel_header(ui, "💡", "Helper");
                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                    egui::Frame::new().inner_margin(egui::Margin::same(8)).show(ui, |ui| {
                        // A selected compiler problem comes first.
                        if let Some(d) = self.selected_diag.and_then(|d| self.diagnostics.get(d)) {
                            ui.label(RichText::new("Compiler says").strong().color(theme::error()));
                            ui.label(RichText::new(&d.message).monospace());
                            match explain_error(&d.message) {
                                Some(h) => {
                                    ui.add_space(4.0);
                                    ui.label(RichText::new("What it means").strong());
                                    ui.label(h.meaning);
                                    ui.label(RichText::new("How to fix it").strong());
                                    ui.label(h.fix);
                                }
                                None => {
                                    ui.label(RichText::new("No plain-language note for this one yet; the line it points at is highlighted.").color(theme::text_dim()));
                                }
                            }
                            ui.separator();
                        }
                        let Some(i) = self.active else {
                            ui.label(RichText::new(
                                "Put the cursor on any word to see what it is.\n\n\
                                 F12 or Ctrl+click jumps to where it's defined.\nCtrl+S saves.",
                            ).color(theme::text_dim()));
                            return;
                        };
                        let b = &self.buffers[i];
                        let word = word_at(&b.text, b.cursor).map(|(s, e)| b.text[s..e].to_string()).unwrap_or_default();
                        let from = self.index.find(&b.class);
                        let stale = self.help.as_ref().is_none_or(|(w, _)| *w != word);
                        if stale {
                            let help = explain_symbol(&word, &self.index, from, b.dialect);
                            self.help = Some((word.clone(), help));
                        }
                        if let Some((_, Some(h))) = &self.help {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&h.title).size(16.0).strong().color(theme::text_bright()));
                                theme::badge(ui, &h.kind, theme::accent_warm());
                            });
                            ui.label(&h.summary);
                            for d in &h.details {
                                ui.label(RichText::new(d).size(11.5).color(theme::text_dim()));
                            }
                            if h.kind == "Class" {
                                let tip = if self.mod_dir.is_some() {
                                    "Make your own class that extends this one, in your mod."
                                } else {
                                    "Create or open a mod first (New mod…)."
                                };
                                if ui.add_enabled(self.mod_dir.is_some(), egui::Button::new("➕ Subclass in my mod")).on_hover_text(tip).clicked() {
                                    subclass = Some(h.title.clone());
                                }
                            }
                            ui.separator();
                        } else if word.len() >= 2 && !b.read_only() {
                            let suggestions = self.index.complete(&word, from, 12);
                            if !suggestions.is_empty() {
                                ui.label(RichText::new("Did you mean").strong());
                                ui.horizontal_wrapped(|ui| {
                                    for s in suggestions {
                                        if ui.small_button(&s).clicked() {
                                            replace_word = Some(s);
                                        }
                                    }
                                });
                                ui.separator();
                            }
                        }
                        // Outline of the open class.
                        let o = outline(&b.text, b.dialect);
                        ui.label(RichText::new(format!("In {}", o.name.as_deref().unwrap_or(&b.class))).strong());
                        if let Some(p) = &o.parent {
                            ui.label(RichText::new(format!("extends {p}")).size(11.5).color(theme::text_dim()));
                        }
                        let current_line = line_of(&b.text, b.cursor);
                        for m in &o.members {
                            if m.kind == MemberKind::Variable {
                                continue;
                            }
                            let label = match &m.state {
                                Some(s) => format!("{} {}.{}", m.kind.icon(), s, m.name),
                                None => format!("{} {}", m.kind.icon(), m.name),
                            };
                            let here = current_line >= m.line;
                            let r = ui.selectable_label(false, RichText::new(label).size(12.0).color(if here { theme::text() } else { theme::text_dim() }));
                            if r.on_hover_text(&m.signature).clicked() {
                                jump = Some(m.line);
                            }
                        }
                        let vars = o.members.iter().filter(|m| m.kind == MemberKind::Variable).count();
                        if vars > 0 {
                            egui::CollapsingHeader::new(format!("Variables ({vars})")).id_salt("script_vars").show(ui, |ui| {
                                for m in o.members.iter().filter(|m| m.kind == MemberKind::Variable) {
                                    if ui.selectable_label(false, RichText::new(&m.name).size(12.0)).on_hover_text(&m.signature).clicked() {
                                        jump = Some(m.line);
                                    }
                                }
                            });
                        }
                    });
                });
            });
        if let (Some(line), Some(i)) = (jump, self.active) {
            self.buffers[i].goto_line = Some(line);
        }
        if let Some(parent) = subclass {
            self.new_subclass(&parent);
        }
        if let (Some(word), Some(i)) = (replace_word, self.active) {
            let b = &mut self.buffers[i];
            if let Some((s, e)) = word_at(&b.text, b.cursor) {
                b.text.replace_range(s..e, &word);
                b.cursor = s + word.len();
            }
        }
    }

    fn bottom_panel(&mut self, ui: &mut egui::Ui) {
        let mut open_diag = None;
        egui::Panel::bottom("script_bottom")
            .resizable(true)
            .default_size(140.0)
            .min_size(60.0)
            .frame(theme::panel_frame())
            .show(ui, |ui| {
                theme::header_frame().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let errors = self
                            .diagnostics
                            .iter()
                            .filter(|d| d.severity == Severity::Error)
                            .count();
                        ui.selectable_value(
                            &mut self.bottom,
                            BottomTab::Problems,
                            format!("⚠ Problems ({errors})"),
                        );
                        ui.selectable_value(&mut self.bottom, BottomTab::Log, "📋 Output");
                    });
                });
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .stick_to_bottom(self.bottom == BottomTab::Log)
                    .show(ui, |ui| {
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(8, 4))
                            .show(ui, |ui| match self.bottom {
                                BottomTab::Problems => {
                                    if self.diagnostics.is_empty() {
                                        for (c, m) in &self.messages {
                                            ui.label(RichText::new(m).size(12.0).color(*c));
                                        }
                                        if self.messages.is_empty() {
                                            ui.label(
                                                RichText::new(
                                                    "No problems. Compile to check your mod.",
                                                )
                                                .color(theme::text_dim()),
                                            );
                                        }
                                    }
                                    for (i, d) in self.diagnostics.iter().enumerate() {
                                        let (icon, color) = match d.severity {
                                            Severity::Error => ("⛔", theme::error()),
                                            Severity::Warning => ("⚠", theme::warn()),
                                        };
                                        let text = RichText::new(format!(
                                            "{icon} {}.uc:{}  {}",
                                            d.class, d.line, d.message
                                        ))
                                        .size(12.0)
                                        .color(color);
                                        let r = ui
                                            .selectable_label(self.selected_diag == Some(i), text)
                                            .on_hover_text(
                                                "Click to jump to the line. Right-click to copy.",
                                            );
                                        if r.clicked() {
                                            open_diag = Some(i);
                                        }
                                        r.context_menu(|ui| {
                                            if ui.button("Go to line").clicked() {
                                                open_diag = Some(i);
                                            }
                                            if ui.button("📋 Copy").clicked() {
                                                ui.ctx().copy_text(format!(
                                                    "{}.uc:{}: {}",
                                                    d.class, d.line, d.message
                                                ));
                                            }
                                        });
                                    }
                                }
                                BottomTab::Log => {
                                    for (c, m) in &self.messages {
                                        ui.label(RichText::new(m).size(12.0).color(*c));
                                    }
                                    if !self.log.is_empty() {
                                        ui.separator();
                                        ui.label(RichText::new(&self.log).monospace().size(11.5));
                                    }
                                }
                            });
                    });
            });
        if let Some(d) = open_diag {
            self.open_diagnostic(d);
        }
    }

    fn editor_area(&mut self, ui: &mut egui::Ui) {
        // Tabs.
        let mut close = None;
        let mut close_others = None;
        theme::header_frame().show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::horizontal()
                .id_salt("script_tabs")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (i, b) in self.buffers.iter().enumerate() {
                            let mut title = b.class.clone();
                            if b.path.as_ref().is_some_and(|p| {
                                p.extension().is_some_and(|e| !e.eq_ignore_ascii_case("uc"))
                            }) {
                                title = b.path.as_ref().map(|p| file_name(p)).unwrap_or(title);
                            }
                            if b.dirty() {
                                title.push_str(" •");
                            }
                            if b.read_only() {
                                title = format!("🔒 {title}");
                            }
                            let r = ui.selectable_label(self.active == Some(i), title);
                            let tip = if b.read_only() {
                                format!(
                                    "{}.{} from {} (read-only: subclass it to change it)",
                                    b.package,
                                    b.class,
                                    b.origin.display()
                                )
                            } else {
                                b.origin.display().to_string()
                            };
                            let r = r.on_hover_text(format!(
                                "{tip}\nMiddle-click to close. Right-click for more."
                            ));
                            if r.clicked() {
                                self.active = Some(i);
                            }
                            if r.middle_clicked() {
                                close = Some(i);
                            }
                            r.context_menu(|ui| {
                                if ui.button("Close").clicked() {
                                    close = Some(i);
                                }
                                if ui
                                    .add_enabled(
                                        self.buffers.len() > 1,
                                        egui::Button::new("Close others"),
                                    )
                                    .clicked()
                                {
                                    close_others = Some(i);
                                }
                                if let Some(p) = &b.path {
                                    ui.separator();
                                    if ui.button("📋 Copy path").clicked() {
                                        ui.ctx().copy_text(p.display().to_string());
                                    }
                                }
                            });
                            if ui.small_button("✖").on_hover_text("Close").clicked() {
                                close = Some(i);
                            }
                            ui.add_space(6.0);
                        }
                    });
                });
        });
        if let Some(keep) = close_others {
            // Tabs with unsaved edits stay open so nothing is lost.
            let mut idx = 0;
            let mut new_active = 0;
            let mut kept = 0;
            self.buffers.retain(|b| {
                let stay = idx == keep || b.dirty();
                if idx == keep {
                    new_active = kept;
                }
                kept += usize::from(stay);
                idx += 1;
                stay
            });
            self.active = Some(new_active);
            self.highlight.key = 0;
        }
        if let Some(i) = close {
            self.request_close_buffer(i);
        }
        let Some(i) = self.active else {
            self.welcome(ui);
            return;
        };
        self.code_view(ui, i);
    }

    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("UnrealScript").size(26.0).strong().color(theme::text_bright()));
            ui.label(RichText::new("UT99 · UT2004 · UC2 · UT3").color(theme::text_dim()));
            ui.add_space(16.0);
            ui.label("1. Pick your game at the top left and press 📚 Load stock classes.");
            ui.label("2. Browse classes on the left. Click a word and the Helper explains it.");
            ui.label("3. Press ✨ New mod… to start from a working mutator, weapon, character or game type.");
            ui.label("4. Press ▶ Compile. Errors show up below, with a plain-language fix.");
        });
    }

    fn code_view(&mut self, ui: &mut egui::Ui, i: usize) {
        let font = FontId::monospace(FONT_SIZE);
        let row_h = ui.fonts_mut(|f| f.row_height(&font));
        let error_lines: HashSet<usize> = self
            .diagnostics
            .iter()
            .filter(|d| self.diagnostic_buffer(d) == Some(i))
            .map(|d| d.line)
            .collect();
        let b = &mut self.buffers[i];
        let id = egui::Id::unique(("script_buffer", b.uid));

        // A pending jump: put the cursor on the line and scroll to it.
        let mut scroll_to = None;
        if let Some(line) = b.goto_line.take() {
            let byte = line_start_byte(&b.text, line);
            b.cursor = byte;
            let ci = b.text[..byte].chars().count();
            let mut state = egui::TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(
                    egui::text::CCursor::new(ci),
                )));
            egui::TextEdit::store_state(ui.ctx(), id, state);
            ui.ctx().memory_mut(|m| m.request_focus(id));
            scroll_to = Some(((line.saturating_sub(6)) as f32 * row_h).max(0.0));
        }

        let lines = b.text.split('\n').count();
        let gutter: String = (1..=lines).map(|n| format!("{n:>5}\n")).collect();
        let dialect = b.dialect;
        let read_only = b.read_only();
        let index = &self.index;
        let cache = &mut self.highlight;
        let key = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            b.uid.hash(&mut h);
            b.text.hash(&mut h);
            index.len().hash(&mut h);
            (theme::active() as u8).hash(&mut h);
            let mut el: Vec<_> = error_lines.iter().collect();
            el.sort();
            el.hash(&mut h);
            h.finish()
        };
        let mut layouter = |ui: &egui::Ui, buf: &dyn egui::TextBuffer, _wrap: f32| {
            if cache.key != key || cache.job.as_ref().is_none_or(|j| j.text != buf.as_str()) {
                cache.job = Some(highlight(buf.as_str(), dialect, index, &error_lines));
                cache.key = key;
            }
            let job = cache.job.clone().unwrap_or_default();
            ui.fonts_mut(|f| f.layout_job(job))
        };

        let mut area = egui::ScrollArea::both()
            .id_salt(("script_scroll", b.uid))
            .auto_shrink([false, false]);
        if let Some(y) = scroll_to {
            area = area.vertical_scroll_offset(y);
        }
        let mut clicked_with_ctrl = false;
        area.show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(
                    RichText::new(gutter)
                        .font(font.clone())
                        .color(theme::text_dim())
                        .line_height(Some(row_h)),
                );
                let mut ro_text: &str = &b.text;
                let text: &mut dyn egui::TextBuffer =
                    if read_only { &mut ro_text } else { &mut b.text };
                let output = egui::TextEdit::multiline(text)
                    .id(id)
                    .code_editor()
                    .font(font.clone())
                    .frame(egui::Frame::NONE)
                    .background_color(theme::bg_deep())
                    .desired_width(f32::INFINITY)
                    .desired_rows(lines.max(30))
                    .layouter(&mut layouter)
                    .show(ui);
                if let Some(r) = output.cursor_range {
                    let ci = r.primary.index.0;
                    b.cursor = b
                        .text
                        .char_indices()
                        .nth(ci)
                        .map_or(b.text.len(), |(bi, _)| bi);
                }
                if output.response.clicked() && ui.input(|i| i.modifiers.command) {
                    clicked_with_ctrl = true;
                }
            });
        });
        let changed = !b.read_only()
            && b.text.as_str() != self.highlight.job.as_ref().map_or("", |j| j.text.as_str());
        if changed {
            self.reindex(i);
        }
        if clicked_with_ctrl {
            self.go_to_definition();
        }
    }

    fn new_mod_window(&mut self, ctx: &egui::Context) {
        let Some(mut m) = self.new_mod.take() else {
            return;
        };
        let mut open = !escape_pressed(ctx);
        let mut create = false;
        let (classes, system, config) = self.mod_layout(m.package.trim());
        egui::Window::new("New mod")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            // Open in the middle, clear of the menu bar.
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .default_width(420.0)
            .show(ctx, |ui| {
                ui.label("What do you want to make?");
                for k in TemplateKind::ALL {
                    let before = m.kind;
                    if ui.radio_value(&mut m.kind, k, k.label()).on_hover_text(k.blurb()).changed()
                        && m.name == default_class_name(before)
                    {
                        m.name = default_class_name(k).to_string();
                    }
                }
                ui.label(RichText::new(m.kind.blurb()).color(theme::text_dim()));
                ui.add_space(6.0);
                egui::Grid::new("new_mod_grid").num_columns(2).show(ui, |ui| {
                    ui.label("Game");
                    egui::ComboBox::from_id_salt("new_mod_dialect")
                        .selected_text(m.dialect.label())
                        .show_ui(ui, |ui| {
                            for d in Dialect::ALL {
                                ui.selectable_value(&mut m.dialect, d, d.label());
                            }
                        });
                    ui.end_row();
                    ui.label("Package");
                    ui.text_edit_singleline(&mut m.package).on_hover_text("Your mod's name; it becomes <Package>.u. Letters, digits and _ only.");
                    ui.end_row();
                    ui.label("Class name");
                    ui.text_edit_singleline(&mut m.name);
                    ui.end_row();
                });
                ui.add_space(6.0);
                let files = templates::render(m.kind, m.dialect, m.package.trim(), m.name.trim());
                ui.label(RichText::new("Files:").strong());
                for f in &files {
                    let dir = match f.place {
                        Place::Classes => &classes,
                        Place::System => &system,
                        Place::Config => &config,
                    };
                    ui.label(RichText::new(dir.join(&f.name).display().to_string()).size(11.0).color(theme::text_dim()));
                }
                if self.install.is_none() {
                    ui.label(RichText::new("No game selected: files go in your UnrealizerMods folder and can't be compiled until moved into a game.").size(11.0).color(theme::warn()));
                }
                let valid = is_ident(m.package.trim()) && is_ident(m.name.trim());
                if !valid {
                    ui.label(RichText::new("Names must start with a letter and use only letters, digits and _.").color(theme::error()));
                }
                if ui.add_enabled(valid, egui::Button::new("Create")).clicked() {
                    create = true;
                }
            });
        if create {
            m.package = m.package.trim().to_string();
            m.name = m.name.trim().to_string();
            self.dialect = m.dialect;
            self.create_mod(&m);
        } else if open {
            self.new_mod = Some(m);
        }
    }

    fn register_window(&mut self, ctx: &egui::Context) {
        let Some(plan) = self.pending_register.clone() else {
            return;
        };
        let mut decided = None;
        egui::Window::new("Register your package")
            .collapsible(false)
            .resizable(false)
            // Open in the middle, clear of the menu bar.
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label(format!(
                    "The compiler only builds packages listed in {}. Add this line to its [{}] section?",
                    file_name(&plan.ini),
                    plan.ini_section
                ));
                ui.label(RichText::new(&plan.ini_line).monospace().color(theme::text_bright()));
                ui.label(RichText::new(format!("A backup is saved as {}.bak first. If the compile fails, the line is taken out again.", file_name(&plan.ini))).size(11.0).color(theme::text_dim()));
                ui.horizontal(|ui| {
                    if ui.button("Add it and compile").clicked() {
                        decided = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        decided = Some(false);
                    }
                });
            });
        match decided {
            Some(true) => self.approve_registration(ctx),
            Some(false) => self.pending_register = None,
            None => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn set_active_text_for_test(&mut self, text: &str) {
        if let Some(b) = self.active.and_then(|i| self.buffers.get_mut(i)) {
            b.text = text.into();
        }
    }

    /// True while an unsaved buffer waits for the user because its file
    /// changed on disk.
    pub(crate) fn has_pending_file_conflict(&self) -> bool {
        self.pending_overwrite
            .is_some_and(|uid| self.buffers.iter().any(|b| b.uid == uid))
    }

    /// Draw the "File changed on disk" window, if one is waiting. [`Self::ui`]
    /// already does; call this only on frames where `ui` isn't drawn.
    pub(crate) fn draw_pending_file_conflict(&mut self, ctx: &egui::Context) {
        let Some(uid) = self.pending_overwrite else {
            return;
        };
        let Some(i) = self.buffers.iter().position(|b| b.uid == uid) else {
            self.pending_overwrite = None;
            return;
        };
        let name = self.buffers[i].name();
        let mut keep_mine = None;
        let mut cancel = false;
        egui::Window::new("File changed on disk")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label(format!(
                    "Another program changed {name} after you opened it here."
                ));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui
                        .button("Overwrite")
                        .on_hover_text("Save your text and drop the other program's changes.")
                        .clicked()
                    {
                        keep_mine = Some(true);
                    }
                    if ui
                        .button("Reload")
                        .on_hover_text("Load the file again and drop your unsaved edits.")
                        .clicked()
                    {
                        keep_mine = Some(false);
                    }
                    cancel = ui.button("Cancel").clicked();
                });
            });
        if let Some(keep_mine) = keep_mine {
            self.settle_overwrite(i, keep_mine);
        } else if cancel {
            self.pending_overwrite = None;
        }
    }

    /// Write the buffer over the changed file, or load that file again.
    fn settle_overwrite(&mut self, i: usize, keep_mine: bool) {
        self.pending_overwrite = None;
        if keep_mine {
            if self.write(i) {
                self.reindex(i);
            }
            return;
        }
        let b = &mut self.buffers[i];
        let Some(path) = b.path.clone() else { return };
        match read_uc_file(&path, b.dialect) {
            Ok(src) => {
                (b.crlf, b.encoding) = file_format(&path);
                b.saved = src.text.clone();
                b.text = src.text;
                b.cursor = 0;
                self.reindex(i);
            }
            Err(e) => self.note(theme::error(), format!("{}: {e}", path.display())),
        }
    }

    fn close_confirm_window(&mut self, ctx: &egui::Context) {
        let Some(uid) = self.pending_close else {
            return;
        };
        let Some(i) = self.buffers.iter().position(|b| b.uid == uid) else {
            self.pending_close = None;
            return;
        };
        if !self.buffers[i].dirty() {
            self.close_buffer(i);
            return;
        }
        let name = self.buffers[i].name();
        let can_save = self.buffers[i].path.is_some();
        enum CloseAction {
            SaveAndClose,
            Discard,
            Cancel,
        }
        let mut action = None;
        egui::Window::new("Unsaved script changes")
            .collapsible(false)
            .resizable(false)
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                ui.label(format!("Close {name} without saving your edits?"));
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if can_save && ui.button("Save & Close").clicked() {
                        action = Some(CloseAction::SaveAndClose);
                    }
                    if ui.button("Discard & Close").clicked() {
                        action = Some(CloseAction::Discard);
                    }
                    if ui.button("Cancel").clicked() {
                        action = Some(CloseAction::Cancel);
                    }
                });
            });
        match action {
            Some(CloseAction::SaveAndClose) => {
                if self.save(i) {
                    self.reindex(i);
                    self.close_buffer(i);
                } else {
                    self.pending_close = None;
                }
            }
            Some(CloseAction::Discard) => self.discard_buffer(i),
            Some(CloseAction::Cancel) => self.pending_close = None,
            None => {}
        }
    }
}

/// The package in a compiler diagnostic's `<Package>/Classes/<File>` path.
fn diagnostic_package(diag: &Diagnostic) -> Option<&str> {
    let mut parts = diag.file.rsplit(['/', '\\']);
    parts.nth(1).filter(|s| s.eq_ignore_ascii_case("Classes"))?;
    parts.next()
}

/// Resolve a script path to a canonical key for deduplicating open tabs and
/// detecting conflicting save targets across relative/absolute/symlink paths.
fn normalize_script_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let Some(parent) = path.parent() {
        let parent_dir = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        if let (Ok(canon_parent), Some(name)) =
            (std::fs::canonicalize(parent_dir), path.file_name())
        {
            return canon_parent.join(name);
        }
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut out = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// A `.uc` file, a `Classes` folder, or a folder holding `<Pkg>/Classes`.
pub fn is_script_path(path: &Path) -> bool {
    if path.is_file() {
        return path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("uc"));
    }
    if path
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("Classes"))
    {
        return true;
    }
    std::fs::read_dir(path).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let classes = e.path().join("Classes");
            classes.is_dir() && find_uc_files(&classes, 1).len() == 1
        })
    })
}

/// Syntax-highlight `src` into a layout job for the given UI theme.
fn highlight(
    src: &str,
    dialect: Dialect,
    index: &ClassIndex,
    error_lines: &HashSet<usize>,
) -> LayoutJob {
    highlight_for(src, dialect, index, error_lines, theme::active())
}

fn highlight_for(
    src: &str,
    dialect: Dialect,
    index: &ClassIndex,
    error_lines: &HashSet<usize>,
    kind: theme::ThemeKind,
) -> LayoutJob {
    let syn = SyntaxColors::for_theme(kind);
    let pal = kind.palette();
    let error_bg = pal.error_bg;
    let font = FontId::monospace(FONT_SIZE);
    let mut job = LayoutJob {
        text: String::new(),
        ..Default::default()
    };
    job.wrap.max_width = f32::INFINITY;
    let mut line = 1usize;
    for t in tokenize(src, dialect) {
        let text = t.text(src);
        let color = match t.kind {
            TokenKind::Keyword => syn.keyword,
            TokenKind::Modifier => syn.modifier,
            TokenKind::Type => syn.type_name,
            TokenKind::Ident if index.find(text).is_some() => syn.type_name,
            TokenKind::Ident | TokenKind::Whitespace => pal.text,
            TokenKind::Number => syn.number,
            TokenKind::String => syn.string,
            TokenKind::Name => syn.name,
            TokenKind::Comment => syn.comment,
            TokenKind::Directive => pal.accent_warm,
            TokenKind::Punct => syn.punct,
        };
        if error_lines.is_empty() {
            job.append(text, 0.0, TextFormat::simple(font.clone(), color));
        } else {
            // Split per line so only the offending lines get a background.
            for (k, part) in text.split_inclusive('\n').enumerate() {
                if k > 0 {
                    line += 1;
                }
                let mut fmt = TextFormat::simple(font.clone(), color);
                if error_lines.contains(&line) {
                    fmt.background = error_bg;
                }
                job.append(part, 0.0, fmt);
            }
            if text.ends_with('\n') {
                line += 1;
            }
            continue;
        }
    }
    job
}

fn default_class_name(kind: TemplateKind) -> &'static str {
    match kind {
        TemplateKind::Mutator => "MyMutator",
        TemplateKind::Weapon => "MyGun",
        TemplateKind::Character => "MyCharacter",
        TemplateKind::GameType => "MyGameType",
    }
}

fn line_start_byte(text: &str, line: usize) -> usize {
    if line <= 1 {
        return 0;
    }
    text.match_indices('\n')
        .nth(line - 2)
        .map_or(text.len(), |(i, _)| i + 1)
}

fn is_ident(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    canon(a) == canon(b)
        || a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
}

/// Whether the file has Windows line ends, and how it stores its text.
fn file_format(path: &Path) -> (bool, TextEncoding) {
    match std::fs::read(path) {
        Ok(b) => {
            let encoding = TextEncoding::of(&b);
            (encoding.decode(&b).contains("\r\n"), encoding)
        }
        Err(_) => (false, TextEncoding::Utf8),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Esc that no text field, menu or list is using: closes the window it is
/// pressed over, the same as its ×.
fn escape_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape))
        && ctx.memory(|m| m.focused().is_none())
        && !egui::Popup::is_any_open(ctx)
}

const CLASS_HINT: &str = "Click to open. Right-click for more.";

/// Right-click menu for a class in the class browser.
fn class_menu(
    r: &egui::Response,
    name: &str,
    target: (usize, usize),
    open: &mut Option<(usize, usize)>,
    subclass: &mut Option<String>,
    can_subclass: bool,
) {
    r.context_menu(|ui| {
        if ui.button("Open").clicked() {
            *open = Some(target);
        }
        let tip = if can_subclass {
            "Make your own class that extends this one, in your mod."
        } else {
            "Create or open a mod first (New mod…)."
        };
        if ui
            .add_enabled(can_subclass, egui::Button::new("➕ Subclass in my mod"))
            .on_disabled_hover_text(tip)
            .clicked()
        {
            *subclass = Some(name.to_string());
        }
        ui.separator();
        if ui.button("📋 Copy name").clicked() {
            ui.ctx().copy_text(name.to_string());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_mod() -> NewMod {
        NewMod {
            kind: TemplateKind::Mutator,
            package: "Alpha".into(),
            name: "MyMutator".into(),
            dialect: Dialect::Ue2,
        }
    }

    fn with_editor(test: impl FnOnce(&mut ScriptEditor, &Path)) {
        let root = std::env::temp_dir().join(format!("script-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let mut ed = ScriptEditor {
            installs: vec![GameInstall {
                game: Game::Ut2004,
                root: root.clone(),
            }],
            install: Some(0),
            ..Default::default()
        };
        test(&mut ed, &root);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn linked_mod_keeps_package_name() {
        with_editor(|ed, root| {
            let dir = root.join("Checkout/Classes");
            std::fs::create_dir_all(&dir).unwrap();
            std::os::unix::fs::symlink(root.join("Checkout"), root.join("Alpha")).unwrap();
            ed.create_mod(&test_mod());
            let active = ed.active;
            ed.open_path(&egui::Context::default(), &dir.join("MyMutator.uc"));
            assert_eq!(ed.active, active);
            assert_eq!(ed.compile_package().as_deref(), Some("Alpha"));
        });
    }

    #[test]
    fn discard_removes_renamed_declaration() {
        with_editor(|ed, _| {
            ed.create_mod(&test_mod());
            let i = ed.active.unwrap();
            ed.buffers[i].text = "class Renamed extends Actor;".into();
            ed.reindex(i);
            ed.discard_buffer(i);
            assert!(ed.index.find("Renamed").is_none());
            assert!(ed.index.find("MyMutator").is_some());
        });
    }

    #[test]
    fn late_scan_cannot_reopen_old_source() {
        with_editor(|ed, _| {
            ed.create_mod(&test_mod());
            let i = ed.active.unwrap();
            let old = read_uc_file(ed.buffers[i].path.as_ref().unwrap(), Dialect::Ue2).unwrap();
            ed.buffers[i].text.push_str("\n// saved");
            assert!(ed.save_all_dirty());
            ed.tx
                .send(Job::Classes {
                    sources: vec![old],
                    label: "scan".into(),
                    notes: vec![],
                    auto_open: None,
                })
                .unwrap();
            ed.poll_jobs();
            ed.close_buffer(i);
            ed.open_class(ed.index.find("MyMutator").unwrap(), 1);
            assert!(ed.buffers[ed.active.unwrap()].text.ends_with("// saved"));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn compile_uses_active_classes_folder() {
        with_editor(|ed, root| {
            ed.create_mod(&test_mod());
            let installed = ed.active.unwrap();
            let other = root.join("dev/Alpha/Classes");
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(other.join("Foo.uc"), "class Foo extends Actor;").unwrap();
            ed.open_path(&egui::Context::default(), &other.join("Foo.uc"));
            let external = ed.active;
            let sys = root.join("System");
            std::fs::create_dir_all(&sys).unwrap();
            std::fs::write(sys.join("UCC"), "").unwrap();
            let ctx = egui::Context::default();
            ed.active = Some(installed);
            ed.compile(&ctx);
            assert!(ed.pending_register.take().is_some());
            ed.mod_dir = Some(root.join("Alpha/Classes"));
            ed.active = external;
            ed.compile(&ctx);
            assert!(ed.pending_register.is_none());
            assert!(ed
                .messages
                .last()
                .unwrap()
                .1
                .contains("compiles sources from"));
        });
    }

    #[test]
    fn packaged_tabs_distinguish_game_origins() {
        let mut ed = ScriptEditor::default();
        for game in ["one", "two", "one"] {
            let src = ClassSource {
                class: "Actor".into(),
                package: "Engine".into(),
                dialect: Dialect::Ue2,
                origin: PathBuf::from(game).join("Engine.u"),
                text: game.into(),
                from_package: true,
            };
            let c = ed.index.insert(src);
            ed.open_class(c, 1);
            assert_eq!(ed.buffers[ed.active.unwrap()].text, game);
        }
        assert_eq!(ed.buffers.len(), 2);
    }

    #[test]
    fn diagnostic_targets_named_package() {
        with_editor(|ed, _| {
            ed.create_mod(&test_mod());
            ed.create_mod(&NewMod {
                package: "Beta".into(),
                ..test_mod()
            });
            ed.diagnostics.push(Diagnostic {
                file: r"..\Beta\Classes\MyMutator.uc".into(),
                class: "MyMutator".into(),
                severity: Severity::Error,
                line: 4,
                message: "error".into(),
            });
            ed.open_diagnostic(0);
            let b = &ed.buffers[ed.active.unwrap()];
            assert_eq!(b.package, "Beta");
            assert_eq!(b.goto_line, Some(4));
            assert_eq!(ed.diagnostic_buffer(&ed.diagnostics[0]), ed.active);
            // Without a tab for that package, the other mod's file is not it.
            ed.close_buffer(ed.active.unwrap());
            assert_eq!(ed.diagnostic_buffer(&ed.diagnostics[0]), None);
            ed.mod_dir = Some(ed.mod_layout("Alpha").0);
            ed.active = None;
            ed.open_diagnostic(0);
            assert_ne!(
                ed.active.map(|i| ed.buffers[i].package.as_str()),
                Some("Alpha")
            );
        });
    }

    #[test]
    fn new_mod_selects_its_own_class() {
        with_editor(|ed, _| {
            ed.create_mod(&test_mod());
            ed.create_mod(&NewMod {
                package: "Beta".into(),
                ..test_mod()
            });
            assert_eq!(ed.compile_package().as_deref(), Some("Beta"));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn failed_compile_takes_the_package_line_back() {
        with_editor(|ed, root| {
            ed.create_mod(&test_mod());
            let sys = root.join("System");
            std::fs::create_dir_all(&sys).unwrap();
            // Not a program, so running it fails.
            std::fs::write(sys.join("UCC"), "").unwrap();
            let ini = sys.join("UT2004.ini");
            let before = "[Editor.EditorEngine]\r\nEditPackages=Core\r\n";
            std::fs::write(&ini, before).unwrap();
            let ctx = egui::Context::default();
            ed.compile(&ctx);
            assert!(ed.pending_register.is_some());
            ed.approve_registration(&ctx);
            assert!(ed.busy.is_some(), "{:?}", ed.messages);
            while ed.busy.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(5));
                ed.poll_jobs();
            }
            assert_eq!(std::fs::read_to_string(&ini).unwrap(), before);
        });
    }

    #[test]
    fn new_mod_reads_existing_latin1() {
        with_editor(|ed, root| {
            let dir = root.join("Alpha/Classes");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("MyMutator.uc"), b"// caf\xe9\r\n").unwrap();
            ed.create_mod(&test_mod());
            assert_eq!(ed.buffers[ed.active.unwrap()].text, "// café\n");
        });
    }

    #[cfg(target_os = "linux")]
    fn with_failed_compile(check: impl FnOnce(&ScriptEditor)) {
        with_editor(|ed, root| {
            ed.create_mod(&test_mod());
            let sys = root.join("System");
            std::fs::create_dir_all(&sys).unwrap();
            std::fs::write(sys.join("UCC"), "").unwrap();
            std::fs::write(
                sys.join("UT2004.ini"),
                "[Editor.EditorEngine]\nEditPackages=Alpha\n",
            )
            .unwrap();
            ed.buffers[ed.active.unwrap()].text.push_str("\n// updated");
            ed.new_subclass("Actor");
            std::fs::create_dir(root.join("Alpha/Classes/MyActor.uc")).unwrap();
            ed.compile(&egui::Context::default());
            check(ed);
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn compile_reindexes_saved_files() {
        with_failed_compile(|ed| {
            let c = ed.index.find("MyMutator").unwrap();
            assert!(ed.index.get(c).unwrap().source.text.ends_with("// updated"));
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn compile_stops_on_save_error() {
        with_failed_compile(|ed| {
            assert!(ed
                .messages
                .iter()
                .any(|(_, msg)| msg.contains("Couldn't save")));
            assert!(ed.has_dirty_buffers());
            assert!(ed.busy.is_none());
        });
    }

    #[test]
    fn highlight_keeps_text_and_marks_errors() {
        let src = "class A extends B;\nvar int X;\n// c\n";
        let idx = ClassIndex::default();
        let kind = theme::ThemeKind::Slate;
        let job = highlight_for(src, Dialect::Ue2, &idx, &HashSet::new(), kind);
        assert_eq!(job.text, src);
        let errors: HashSet<usize> = [2].into();
        let job = highlight_for(src, Dialect::Ue2, &idx, &errors, kind);
        assert_eq!(job.text, src);
        let marked: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == kind.palette().error_bg)
            .map(|s| &job.text[s.byte_range.start.0..s.byte_range.end.0])
            .collect();
        assert_eq!(marked, "var int X;\n");
    }

    #[test]
    fn known_classes_are_coloured() {
        let mut idx = ClassIndex::default();
        idx.insert(ClassSource {
            class: "Mutator".into(),
            package: "Engine".into(),
            dialect: Dialect::Ue2,
            text: "class Mutator extends Info;".into(),
            origin: PathBuf::new(),
            from_package: true,
        });
        let src = "class A extends Mutator;";
        let kind = theme::ThemeKind::Slate;
        let job = highlight_for(src, Dialect::Ue2, &idx, &HashSet::new(), kind);
        let s = job
            .sections
            .iter()
            .find(|s| &src[s.byte_range.start.0..s.byte_range.end.0] == "Mutator")
            .unwrap();
        assert_eq!(s.format.color, SyntaxColors::for_theme(kind).type_name);
    }

    #[test]
    fn line_starts() {
        let t = "a\nbb\nccc";
        assert_eq!(line_start_byte(t, 1), 0);
        assert_eq!(line_start_byte(t, 3), 5);
        assert_eq!(line_start_byte(t, 9), t.len());
    }

    #[test]
    fn saving_preserves_the_original_encoding() {
        with_editor(|ed, root| {
            let path = root.join("Mod.uc");
            for encoding in [
                TextEncoding::Utf8,
                TextEncoding::Utf8Bom,
                TextEncoding::Latin1,
                TextEncoding::Utf16Le,
                TextEncoding::Utf16Be,
                TextEncoding::Utf16LeNoBom,
                TextEncoding::Utf16BeNoBom,
            ] {
                std::fs::write(&path, encoding.encode("// café\r\n")).unwrap();
                ed.open_path(&egui::Context::default(), &path);
                let i = ed.active.unwrap();
                assert_eq!(ed.buffers[i].text, "// café\n");
                ed.buffers[i].text.push_str("// é\n");
                assert!(ed.save(i));
                assert_eq!(
                    std::fs::read(&path).unwrap(),
                    encoding.encode("// café\r\n// é\r\n"),
                    "{encoding:?}"
                );
                ed.close_buffer(i);
            }
        });
    }

    #[test]
    fn saving_asks_before_dropping_another_programs_changes() {
        with_editor(|ed, root| {
            let path = root.join("Mod.uc");
            std::fs::write(&path, "one\r\n").unwrap();
            ed.open_path(&egui::Context::default(), &path);
            let i = ed.active.unwrap();
            let read = || std::fs::read_to_string(&path).unwrap();
            // Saving twice is fine, also with pasted Windows line ends.
            ed.buffers[i].text = "mine\r\n".into();
            assert!(ed.save(i) && ed.save(i));
            assert_eq!(read(), "mine\r\n");

            std::fs::write(&path, "theirs\r\n").unwrap();
            ed.buffers[i].text = "mine two\n".into();
            assert!(!ed.save(i));
            assert!(!ed.save_all_dirty());
            assert_eq!(read(), "theirs\r\n");
            assert_eq!(ed.pending_overwrite, Some(ed.buffers[i].uid));
            assert!(ed.has_pending_file_conflict());
            ed.settle_overwrite(i, true);
            assert_eq!(read(), "mine two\r\n");
            assert!(ed.pending_overwrite.is_none() && !ed.buffers[i].dirty());
            assert!(!ed.has_pending_file_conflict());

            std::fs::write(&path, "theirs\n").unwrap();
            ed.buffers[i].text = "mine three\n".into();
            assert!(!ed.save(i));
            ed.settle_overwrite(i, false);
            assert_eq!(ed.buffers[i].text, "theirs\n");
            assert_eq!(read(), "theirs\n");
            assert!(!ed.has_dirty_buffers());
        });
    }

    #[test]
    fn new_mod_leaves_a_compiled_package_alone() {
        with_editor(|ed, root| {
            let built = root.join("System/Alpha.u");
            std::fs::create_dir_all(built.parent().unwrap()).unwrap();
            std::fs::write(&built, "someone else's mod").unwrap();
            ed.create_mod(&test_mod());
            assert!(ed.buffers.is_empty());
            assert!(!root.join("Alpha").exists());
            assert!(ed
                .messages
                .iter()
                .any(|(_, m)| m.contains("already exists")));

            // With its sources it is the user's own mod.
            std::fs::create_dir_all(root.join("Alpha/Classes")).unwrap();
            std::fs::write(
                root.join("Alpha/Classes/Existing.uc"),
                "class Existing extends Actor;\r\n",
            )
            .unwrap();
            ed.create_mod(&test_mod());
            assert!(!ed.buffers.is_empty());
        });
    }

    #[cfg(unix)]
    #[test]
    fn new_mod_leaves_a_compiled_ut3_package_alone() {
        with_editor(|ed, root| {
            let steamapps = root.join("steamapps");
            let user = steamapps.join(
                "compatdata/13210/pfx/drive_c/users/steamuser/Documents/My Games/Unreal Tournament 3/UTGame",
            );
            let built = user.join("Unpublished/CookedPC/Script/Alpha.u");
            std::fs::create_dir_all(built.parent().unwrap()).unwrap();
            std::fs::write(&built, "someone else's mod").unwrap();
            // The plan only finds the prefix when a Proton build is there.
            let wine = steamapps.join("common/Proton/files/bin/wine");
            std::fs::create_dir_all(wine.parent().unwrap()).unwrap();
            std::fs::write(&wine, "").unwrap();
            ed.installs = vec![GameInstall {
                game: Game::Ut3,
                root: steamapps.join("common/Unreal Tournament 3"),
            }];
            ed.create_mod(&NewMod {
                dialect: Dialect::Ue3,
                ..test_mod()
            });
            assert!(ed.buffers.is_empty());
            assert!(!user.join("Src").exists());
            assert!(ed
                .messages
                .iter()
                .any(|(_, m)| m.contains("already exists")));
        });
    }

    #[cfg(unix)]
    #[test]
    fn saving_refuses_a_file_it_cannot_read() {
        use std::os::unix::fs::PermissionsExt;
        with_editor(|ed, root| {
            let path = root.join("Mod.uc");
            std::fs::write(&path, "one\n").unwrap();
            ed.open_path(&egui::Context::default(), &path);
            let i = ed.active.unwrap();
            ed.buffers[i].text = "mine\n".into();
            std::fs::write(&path, "theirs\n").unwrap();
            let mode = |m| {
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
            };
            mode(0o200);
            // Root reads it anyway, so there is nothing to check then.
            if std::fs::read(&path).is_err() {
                assert!(!ed.save(i));
                assert!(ed.buffers[i].dirty());
            }
            mode(0o600);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "theirs\n");
        });
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn approval_compiles_the_package_it_asked_about() {
        with_editor(|ed, root| {
            ed.create_mod(&test_mod());
            let alpha = ed.active;
            ed.create_mod(&NewMod {
                package: "Beta".into(),
                ..test_mod()
            });
            let beta = ed.active;
            let sys = root.join("System");
            std::fs::create_dir_all(&sys).unwrap();
            // A compiler that builds Alpha: `sh make` runs the script `make`.
            std::os::unix::fs::symlink("/bin/sh", sys.join("UCC")).unwrap();
            std::fs::write(sys.join("make"), "echo built > Alpha.u\n").unwrap();
            let ini = sys.join("UT2004.ini");
            std::fs::write(&ini, "[Editor.EditorEngine]\n").unwrap();
            let ctx = egui::Context::default();
            ed.active = alpha;
            ed.compile(&ctx);
            ed.active = beta;
            ed.approve_registration(&ctx);
            while ed.busy.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(5));
                ed.poll_jobs();
            }
            assert_eq!(
                std::fs::read_to_string(&ini).unwrap(),
                "[Editor.EditorEngine]\nEditPackages=Alpha\n"
            );
        });
    }

    #[test]
    fn closing_dirty_tab_sets_pending_confirmation_instead_of_dropping() {
        let mut ed = ScriptEditor::default();
        ed.buffers.push(Buffer {
            uid: 1,
            class: "MyMod".into(),
            package: "MyPkg".into(),
            path: Some(PathBuf::from("/tmp/MyMod.uc")),
            text: "class MyMod extends Mutator;\n// edited".into(),
            saved: "class MyMod extends Mutator;".into(),
            crlf: false,
            encoding: TextEncoding::Utf8,
            dialect: Dialect::Ue2,
            origin: "/tmp/MyMod.uc".into(),
            goto_line: None,
            cursor: 0,
        });
        ed.buffers.push(Buffer {
            uid: 2,
            class: "CleanMod".into(),
            package: "MyPkg".into(),
            path: Some(PathBuf::from("/tmp/CleanMod.uc")),
            text: "class CleanMod extends Mutator;".into(),
            saved: "class CleanMod extends Mutator;".into(),
            crlf: false,
            encoding: TextEncoding::Utf8,
            dialect: Dialect::Ue2,
            origin: "/tmp/CleanMod.uc".into(),
            goto_line: None,
            cursor: 0,
        });
        ed.active = Some(0);
        assert!(ed.has_dirty_buffers());
        assert_eq!(ed.dirty_buffer_names(), vec!["MyMod.uc"]);

        // Closing a dirty tab does not drop it; it records pending_close.
        ed.request_close_buffer(0);
        assert_eq!(ed.buffers.len(), 2);
        assert_eq!(ed.pending_close, Some(1));

        // Closing a clean tab closes it immediately.
        ed.request_close_buffer(1);
        assert_eq!(ed.buffers.len(), 1);
        assert_eq!(ed.buffers[0].uid, 1);

        // Explicit discard closes the dirty tab and clears pending_close.
        ed.close_buffer(0);
        assert!(ed.buffers.is_empty());
        assert_eq!(ed.pending_close, None);
        assert!(!ed.has_dirty_buffers());
    }

    #[test]
    fn open_buffer_deduplicates_relative_and_absolute_paths_and_bulk_save_rejects_conflicts() {
        let dir =
            std::env::temp_dir().join(format!("unrealizer-script-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("SameClass.uc");
        std::fs::write(&file, "class SameClass extends Actor;").unwrap();
        let dot_path = dir.join(".").join("SameClass.uc");

        let mut ed = ScriptEditor::default();
        let src = ClassSource {
            class: "SameClass".into(),
            package: "TestPkg".into(),
            dialect: Dialect::Ue2,
            text: "class SameClass extends Actor;".into(),
            origin: file.clone(),
            from_package: false,
        };
        let i1 = ed.open_buffer(src.clone(), Some(file.clone()), false, TextEncoding::Utf8);
        let i2 = ed.open_buffer(src, Some(dot_path.clone()), false, TextEncoding::Utf8);
        assert_eq!(i1, i2);
        assert_eq!(ed.buffers.len(), 1);

        // Even if two dirty buffers target the same canonical file, save_all_dirty refuses.
        ed.buffers[0].text.push_str("\n// edit 1");
        ed.buffers.push(Buffer {
            uid: 99,
            class: "SameClass".into(),
            package: "TestPkg".into(),
            path: Some(dot_path),
            text: "class SameClass extends Actor;\n// edit 2".into(),
            saved: "class SameClass extends Actor;".into(),
            crlf: false,
            encoding: TextEncoding::Utf8,
            dialect: Dialect::Ue2,
            origin: file.clone(),
            goto_line: None,
            cursor: 0,
        });
        assert!(!ed.save_all_dirty());
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "class SameClass extends Actor;"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn discarding_unsaved_subclass_removes_it_from_index() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-script-discard-sub-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let classes = dir.join("Classes");
        std::fs::create_dir_all(&classes).unwrap();
        let path = classes.join("MyMutator.uc");

        let mut ed = ScriptEditor::default();
        let src = ClassSource {
            class: "MyMutator".into(),
            package: "MyMod".into(),
            dialect: Dialect::Ue2,
            text: "class MyMutator extends Mutator;".into(),
            origin: path.clone(),
            from_package: false,
        };
        let i = ed.open_buffer(src, Some(path), true, TextEncoding::Utf8);
        ed.buffers[i].saved.clear();
        ed.reindex(i);
        assert!(ed.index.find("MyMutator").is_some());

        ed.discard_buffer(i);
        assert!(ed.buffers.is_empty());
        assert!(ed.index.find("MyMutator").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn ut3_create_mod_refuses_existing_package_with_empty_classes_dir() {
        let dir = std::env::temp_dir().join(format!(
            "unrealizer-ut3-empty-classes-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let steamapps = dir.join("steamapps");
        let root = steamapps.join("common/Unreal Tournament 3");
        let user = steamapps.join(
            "compatdata/13210/pfx/drive_c/users/steamuser/Documents/My Games/Unreal Tournament 3/UTGame",
        );
        let wine = steamapps.join("common/Proton/files/bin/wine");
        let classes = user.join("Src/Alpha/Classes");
        let script_dir = user.join("Unpublished/CookedPC/Script");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&classes).unwrap();
        std::fs::create_dir_all(&script_dir).unwrap();
        std::fs::create_dir_all(wine.parent().unwrap()).unwrap();
        std::fs::write(&wine, "").unwrap();
        let built = script_dir.join("Alpha.u");
        std::fs::write(&built, b"existing").unwrap();

        let mut ed = ScriptEditor {
            installs: vec![GameInstall {
                game: Game::Ut3,
                root,
            }],
            install: Some(0),
            ..Default::default()
        };
        ed.create_mod(&NewMod {
            kind: templates::TemplateKind::Mutator,
            dialect: Dialect::Ue3,
            package: "Alpha".into(),
            name: "AlphaActor".into(),
        });
        assert!(!classes.join("AlphaActor.uc").exists());
        assert_eq!(std::fs::read(&built).unwrap(), b"existing");
        assert!(ed
            .messages
            .iter()
            .any(|(_, msg)| msg.contains("already exists. Pick another package name.")));

        // Once the folder actually contains a .uc source file, it is treated as owned.
        std::fs::write(classes.join("Owned.uc"), "class Owned extends Actor;\r\n").unwrap();
        ed.create_mod(&NewMod {
            kind: templates::TemplateKind::Mutator,
            dialect: Dialect::Ue3,
            package: "Alpha".into(),
            name: "AlphaActor".into(),
        });
        assert!(classes.join("AlphaActor.uc").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
