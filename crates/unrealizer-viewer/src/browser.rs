// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Content Browser file tree: folders → packages → meshes inside them,
//! like the sources panel of the Unreal editor's Content Browser.
//!
//! Folders and packages are read lazily the first time they are expanded,
//! so pointing it at a full game install stays fast.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};

use crate::loaders::{self, PackageEntry, PackageListing};
use crate::theme;

const INDENT: f32 = 14.0;
const DEEP_SEARCH_MAX_DEPTH: usize = 5;
const DEEP_SEARCH_MAX_HITS: usize = 150;
const DEEP_SEARCH_MAX_VISITED_DIRS: usize = 4_000;
const DEEP_SEARCH_DEBOUNCE: Duration = Duration::from_millis(180);

/// Quick category filter chips in the Content Browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AssetFilter {
    #[default]
    All,
    Models,
    Maps,
    Textures,
    Audio,
}

impl AssetFilter {
    pub const ALL: [AssetFilter; 5] = [
        AssetFilter::All,
        AssetFilter::Models,
        AssetFilter::Maps,
        AssetFilter::Textures,
        AssetFilter::Audio,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AssetFilter::All => "All",
            AssetFilter::Models => "Models",
            AssetFilter::Maps => "Maps",
            AssetFilter::Textures => "Textures",
            AssetFilter::Audio => "Audio",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            AssetFilter::All => "Show every supported file type",
            AssetFilter::Models => "Characters, weapons, static meshes, recipes, and 3D models",
            AssetFilter::Maps => "Game levels and maps (.unr, .ut2, .ut3, .umap)",
            AssetFilter::Textures => "Texture packages and image files (.utx, .png, .tga, .dds)",
            AssetFilter::Audio => "Sound effects and music (.uax, .umx, .wav, .ogg)",
        }
    }

    pub fn matches_file(self, path: &Path) -> bool {
        if self == AssetFilter::All {
            return true;
        }
        if loaders::is_recipe_file(path) {
            return self == AssetFilter::Models;
        }
        let ext = extension(path);
        // Multi-asset packages & archives can hold any asset kind; keep them visible.
        if matches!(
            ext.as_str(),
            "upk" | "xxx" | "pak" | "utoc" | "umod" | "ut4mod" | "umd" | "uasset"
        ) {
            return true;
        }
        match self {
            AssetFilter::All => true,
            AssetFilter::Models => matches!(
                ext.as_str(),
                "ukx" | "usx" | "u" | "ucx" | "gltf" | "glb" | "psk" | "psa" | "gem" | "3d" | "mac"
            ),
            AssetFilter::Maps => {
                matches!(
                    ext.as_str(),
                    "unr" | "ut2" | "ut3" | "un2" | "umap" | "lin" | "dat"
                )
            }
            AssetFilter::Textures => matches!(
                ext.as_str(),
                "utx" | "png" | "tga" | "jpg" | "jpeg" | "dds" | "pvr" | "hdr" | "exr"
            ),
            AssetFilter::Audio => {
                matches!(
                    ext.as_str(),
                    "uax" | "umx" | "wav" | "ogg" | "mp3" | "flac" | "opus" | "adx"
                )
            }
        }
    }

    fn matches_class(self, kind: ClassKind) -> bool {
        match self {
            AssetFilter::All => true,
            AssetFilter::Models => kind == ClassKind::Mesh,
            AssetFilter::Maps => kind == ClassKind::Map,
            AssetFilter::Textures => kind == ClassKind::Image,
            AssetFilter::Audio => kind == ClassKind::Sound,
        }
    }
}

type SearchKey = (String, AssetFilter, Vec<PathBuf>);

#[derive(Debug, Clone)]
struct SearchHit {
    path: PathBuf,
    name: String,
    rel_dir: String,
    family: &'static str,
}

struct SearchResult {
    gen: u64,
    hits: Vec<SearchHit>,
    truncated: bool,
}

enum ListingPayload {
    Archive(Result<loaders::ArchiveListing, String>),
    Package(Result<PackageListing, String>),
}

struct ListingResult {
    gen: u64,
    path: PathBuf,
    payload: ListingPayload,
}

struct DirEntry {
    path: PathBuf,
    name: String,
    is_dir: bool,
    /// Game family badge, worked out once when the folder is read.
    family: &'static str,
}

/// Where an asset opened from a right-click menu goes once it has loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenWith {
    Photo,
    Print,
    CharacterBuilder,
    WeaponBuilder,
    MapBuilder,
}

/// What the tree asks the app to do after a frame.
pub enum TreeEvent {
    Load(PathBuf, Option<PackageEntry>),
    /// Load, then hand the asset to a tool.
    LoadWith(PathBuf, Option<PackageEntry>, OpenWith),
    LoadArchive(PathBuf, String),
    OpenRecipe(PathBuf),
    QuickExport {
        path: PathBuf,
        object: Option<PackageEntry>,
        archive_entry: Option<String>,
    },
    ApplyMaterial {
        slot: usize,
        path: PathBuf,
        object: Option<PackageEntry>,
        archive_entry: Option<String>,
    },
    OpenInScript(PathBuf),
    OpenFolder(PathBuf),
    Copy(String),
    Error(String),
}

/// The current selection and in-flight load, for highlighting rows.
#[derive(Clone, Copy, Default)]
pub struct TreeHighlight<'a> {
    pub path: Option<&'a Path>,
    pub object: Option<&'a PackageEntry>,
    pub loading: Option<&'a Path>,
    pub model_slots: &'a [String],
}

enum Action {
    Toggle(PathBuf),
    ToggleRoot(usize),
    SetRoot(PathBuf),
    Reveal(PathBuf),
    OpenArchive(PathBuf),
    Refresh(PathBuf),
    Event(TreeEvent),
}

/// Hover text for a row: what it is, then what the mouse does with it.
const OPEN_HINT: &str = "Double-click to open. Right-click for more.";
const NO_GAMES_HINT: &str = "No Unreal games found yet. Drag your game's folder onto \
     this window, or type its path in the box at the top and press Enter.";
const FOLDER_HINT: &str = "Double-click to expand. Right-click for more.";

struct Root {
    label: String,
    path: PathBuf,
    open: bool,
}

pub struct ContentTree {
    roots: Vec<Root>,
    /// Folder rows the user expanded (game-install roots are tracked on `Root`).
    open: HashSet<PathBuf>,
    dirs: HashMap<PathBuf, Result<Vec<DirEntry>, String>>,
    listings: HashMap<PathBuf, Result<PackageListing, String>>,
    archives: HashMap<PathBuf, Result<loaders::ArchiveListing, String>>,
    pending_listings: HashSet<PathBuf>,
    listing_gen: u64,
    listing_tx: mpsc::Sender<ListingResult>,
    listing_rx: mpsc::Receiver<ListingResult>,
    pub filter: String,
    pub asset_filter: AssetFilter,
    pub path_edit: String,
    /// Scroll the selected row into view the next time it is drawn.
    scroll_to_selection: std::cell::Cell<bool>,
    /// Background subfolder search state (active when `filter.trim().len() >= 2`).
    search_gen: Arc<AtomicU64>,
    search_key: Option<SearchKey>,
    search_debounce: Option<(SearchKey, Instant)>,
    search_hits: Vec<SearchHit>,
    search_truncated: bool,
    search_in_flight: bool,
    search_tx: mpsc::Sender<SearchResult>,
    search_rx: mpsc::Receiver<SearchResult>,
}

impl Default for ContentTree {
    fn default() -> Self {
        let (listing_tx, listing_rx) = mpsc::channel();
        let (search_tx, search_rx) = mpsc::channel();
        Self {
            roots: Vec::new(),
            open: HashSet::new(),
            dirs: HashMap::new(),
            listings: HashMap::new(),
            archives: HashMap::new(),
            pending_listings: HashSet::new(),
            listing_gen: 0,
            listing_tx,
            listing_rx,
            filter: String::new(),
            asset_filter: AssetFilter::All,
            path_edit: String::new(),
            scroll_to_selection: std::cell::Cell::new(false),
            search_gen: Arc::new(AtomicU64::new(0)),
            search_key: None,
            search_debounce: None,
            search_hits: Vec::new(),
            search_truncated: false,
            search_in_flight: false,
            search_tx,
            search_rx,
        }
    }
}

impl ContentTree {
    /// A tree rooted at `folder`, with any detected game installs below it.
    pub fn new(folder: PathBuf) -> Self {
        let mut tree = ContentTree::default();
        tree.set_root(folder);
        for (label, path) in detect_game_installs() {
            tree.roots.push(Root {
                label,
                path,
                open: false,
            });
        }
        tree
    }

    /// The main (first) root folder.
    pub fn root(&self) -> Option<&Path> {
        self.roots.first().map(|r| r.path.as_path())
    }

    /// Detected Unreal game installs (label + folder path), excluding the active browse root.
    pub fn game_installs(&self) -> Vec<(String, PathBuf)> {
        self.roots
            .iter()
            .skip(1)
            .map(|r| (r.label.clone(), r.path.clone()))
            .collect()
    }

    /// Switch the main browser root directly to a detected game install folder.
    pub fn open_game_install(&mut self, path: PathBuf) {
        self.set_root(path);
    }

    /// Point the main root at `folder` (path bar, ⬆, drag and drop).
    pub fn set_root(&mut self, folder: PathBuf) {
        self.path_edit = folder.display().to_string();
        self.dirs.remove(&folder); // re-read on navigation
        self.search_key = None; // refresh subfolder search for the new root
        let root = Root {
            label: folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| folder.display().to_string()),
            path: folder,
            open: true,
        };
        match self.roots.first_mut() {
            Some(first) => *first = root,
            None => self.roots.push(root),
        }
    }

    /// Expand down to `path` (and into it, when `into_package` is set, so
    /// an object row inside it shows), then scroll its row into view.
    pub fn show_selection(&mut self, path: &Path, into_package: bool) {
        self.reveal(path);
        if into_package && loaders::is_expandable_package(path) {
            self.open.insert(path.to_path_buf());
        }
        self.scroll_to_selection.set(true);
    }

    fn scroll_if_requested(&self, selected: bool, response: &egui::Response) {
        if selected && self.scroll_to_selection.get() {
            response.scroll_to_me(Some(egui::Align::Center));
            self.scroll_to_selection.set(false);
        }
    }

    /// Expand the folders leading to `path` so a file opened from outside
    /// the tree (command line, drag and drop) is visible in it.
    pub fn reveal(&mut self, path: &Path) {
        let Some(root) = self.root().map(Path::to_path_buf) else {
            return;
        };
        let mut dir = path.parent();
        while let Some(d) = dir {
            if d == root || !d.starts_with(&root) {
                break;
            }
            self.open.insert(d.to_path_buf());
            dir = d.parent();
        }
    }

    pub fn open_archive(&mut self, path: &Path) {
        self.filter.clear();
        if let Some(root) = self.roots.iter_mut().find(|r| path.starts_with(&r.path)) {
            root.open = true;
            for parent in path.ancestors().skip(1).take_while(|p| *p != root.path) {
                self.open.insert(parent.to_owned());
            }
        } else if let Some(parent) = path.parent() {
            self.set_root(parent.to_owned());
        }
        self.open.insert(path.to_owned());
    }

    fn refresh(&mut self, path: &Path, events: &mut Vec<TreeEvent>) {
        self.dirs.remove(path);
        self.listings.retain(|p, _| !p.starts_with(path));
        self.archives.retain(|p, _| !p.starts_with(path));
        self.ensure_dir(path, events);
    }

    fn poll_listings(&mut self, events: &mut Vec<TreeEvent>) {
        while let Ok(res) = self.listing_rx.try_recv() {
            if res.gen != self.listing_gen {
                continue;
            }
            self.pending_listings.remove(&res.path);
            match res.payload {
                ListingPayload::Archive(listing) => {
                    if let Err(e) = &listing {
                        events.push(TreeEvent::Error(format!("{}: {e}", file_label(&res.path))));
                    }
                    self.archives.insert(res.path, listing);
                }
                ListingPayload::Package(listing) => {
                    if let Err(e) = &listing {
                        events.push(TreeEvent::Error(format!("{}: {e}", file_label(&res.path))));
                    }
                    self.listings.insert(res.path, listing);
                }
            }
        }
    }

    fn poll_search(&mut self) {
        let cur_gen = self.search_gen.load(Ordering::Relaxed);
        while let Ok(res) = self.search_rx.try_recv() {
            if res.gen != cur_gen {
                continue;
            }
            self.search_hits = res.hits;
            self.search_truncated = res.truncated;
            self.search_in_flight = false;
        }
    }

    fn sync_deep_search(&mut self, ctx: &egui::Context, filter: &str) {
        let trimmed = filter.trim();
        if trimmed.len() < 2 {
            if self.search_key.is_some()
                || self.search_debounce.is_some()
                || self.search_in_flight
                || !self.search_hits.is_empty()
            {
                // Bump gen so any in-flight worker cancels and cannot refill hits.
                self.search_gen.fetch_add(1, Ordering::Relaxed);
                self.search_key = None;
                self.search_debounce = None;
                self.search_hits.clear();
                self.search_truncated = false;
                self.search_in_flight = false;
            }
            return;
        }
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(first) = self.roots.first() {
            roots.push(first.path.clone());
        }
        for r in self.roots.iter().skip(1) {
            if r.open && !roots.contains(&r.path) {
                roots.push(r.path.clone());
            }
        }
        let key = (trimmed.to_string(), self.asset_filter, roots.clone());
        if self.search_key.as_ref() == Some(&key) {
            // Undoing an edit cancels only the debounce. A walk for this key
            // may still be running, or its results may already be cached.
            self.search_debounce = None;
            return;
        }
        // Debounce rapid keystrokes so typing a word launches one walk, not N.
        let now = Instant::now();
        match &self.search_debounce {
            Some((pending_key, started_at)) if *pending_key == key => {
                if let Some(rem) = DEEP_SEARCH_DEBOUNCE.checked_sub(now.duration_since(*started_at))
                {
                    ctx.request_repaint_after(rem);
                    return;
                }
            }
            _ => {
                self.search_debounce = Some((key, now));
                ctx.request_repaint_after(DEEP_SEARCH_DEBOUNCE);
                return;
            }
        }
        self.search_debounce = None;
        self.search_key = Some(key);
        let gen = self.search_gen.fetch_add(1, Ordering::Relaxed) + 1;
        self.search_hits.clear();
        self.search_truncated = false;
        self.search_in_flight = true;
        let query = trimmed.to_string();
        let asset_filter = self.asset_filter;
        let tx = self.search_tx.clone();
        let ctx = ctx.clone();
        let cancel = Arc::clone(&self.search_gen);
        std::thread::spawn(move || {
            let (hits, truncated) =
                search_folders(&roots, &query, asset_filter, Some((&cancel, gen)));
            if cancel.load(Ordering::Relaxed) == gen {
                let _ = tx.send(SearchResult {
                    gen,
                    hits,
                    truncated,
                });
                ctx.request_repaint();
            }
        });
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, hl: TreeHighlight<'_>) -> Vec<TreeEvent> {
        let mut events = Vec::new();
        self.poll_listings(&mut events);
        self.poll_search();
        let ctx = ui.ctx().clone();
        let mut actions = Vec::new();
        let filter = self.filter.to_ascii_lowercase();
        self.sync_deep_search(&ctx, &filter);
        if filter.trim().len() >= 2 {
            let searching = self.search_in_flight || self.search_debounce.is_some();
            let header = if searching {
                "SEARCHING SUBFOLDERS…".to_string()
            } else if self.search_truncated {
                format!("MATCHES ({}+)", self.search_hits.len())
            } else {
                format!("MATCHES ({})", self.search_hits.len())
            };
            ui.label(RichText::new(header).size(10.5).color(theme::text_dim()));
            if self.search_hits.is_empty() && !searching {
                dim(
                    ui,
                    0,
                    "No matching files in this folder or its subfolders",
                    theme::text_dim(),
                );
            }
            let hits: &[SearchHit] = if searching { &[] } else { &self.search_hits };
            for hit in hits {
                let is_recipe = loaders::is_recipe_file(&hit.path);
                let is_pkg = loaders::is_expandable_package(&hit.path);
                let icon = if hl.loading == Some(hit.path.as_path()) {
                    "⏳"
                } else if is_pkg {
                    "📦"
                } else if loaders::is_archive(&hit.path) {
                    "🗄"
                } else {
                    file_icon(&hit.path)
                };
                let selected = hl.path == Some(hit.path.as_path()) && hl.object.is_none();
                let label = if hit.rel_dir.is_empty() {
                    hit.name.clone()
                } else {
                    format!("{}  ·  {}", hit.name, hit.rel_dir)
                };
                let tip = format!("{}\n{OPEN_HINT}", hit.path.display());
                let r = row(ui, 0, None, icon, &label, selected, Some(hit.family), &tip);
                if r.clicked || r.double_clicked {
                    actions.push(open_search_hit(&hit.path));
                }
                r.response.context_menu(|ui| {
                    if is_recipe {
                        if ui.button("🔨 Open in Builder").clicked() {
                            actions.push(Action::Event(TreeEvent::OpenRecipe(hit.path.clone())));
                        }
                    } else if ui.button("Open").clicked() {
                        actions.push(open_search_hit(&hit.path));
                    }
                    if ui.button("🔍 Reveal in folder tree").clicked() {
                        actions.push(Action::Reveal(hit.path.clone()));
                    }
                    if (is_pkg || is_quick_exportable_file(&hit.path))
                        && ui.button("💾 Quick export").clicked()
                    {
                        actions.push(Action::Event(TreeEvent::QuickExport {
                            path: hit.path.clone(),
                            object: None,
                            archive_entry: None,
                        }));
                    }
                    file_menu(ui, &hit.path, &mut actions);
                });
            }
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(2.0);
        }
        for (i, root) in self.roots.iter().enumerate() {
            let main = i == 0;
            if i == 1 {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("GAME INSTALLS")
                        .size(10.5)
                        .color(theme::text_dim()),
                );
            }
            let icon = if main { "🗁" } else { "🎮" };
            let tip = format!("{}\n{FOLDER_HINT}", root.path.display());
            let r = row(ui, 0, Some(root.open), icon, &root.label, false, None, &tip);
            if r.toggled || (r.clicked && !r.double_clicked) {
                actions.push(Action::ToggleRoot(i));
            }
            r.response.context_menu(|ui| {
                let label = if root.open { "Collapse" } else { "Expand" };
                if ui.button(label).clicked() {
                    actions.push(Action::ToggleRoot(i));
                }
                if main {
                    if let Some(parent) = root.path.parent() {
                        if ui.button("⬆ Parent folder").clicked() {
                            actions.push(Action::SetRoot(parent.to_path_buf()));
                        }
                    }
                } else if ui.button("Browse from here").clicked() {
                    actions.push(Action::SetRoot(root.path.clone()));
                }
                folder_menu(ui, &root.path, &mut actions);
            });
            if root.open {
                self.folder_children(ui, &root.path, 1, &filter, hl, &mut actions);
            }
        }
        if self.roots.len() == 1 {
            ui.add_space(6.0);
            ui.label(
                RichText::new("GAME INSTALLS")
                    .size(10.5)
                    .color(theme::text_dim()),
            );
            ui.label(RichText::new(NO_GAMES_HINT).color(theme::text_dim()))
                .on_hover_text(
                    "Unrealizer looks in your Steam libraries and the usual retail \
                     folders, such as C:\\UT2004. Disc, GOG and copied installs \
                     can be anywhere.",
                );
        }

        for action in actions {
            match action {
                Action::ToggleRoot(i) => {
                    let root = &mut self.roots[i];
                    root.open = !root.open;
                    let path = root.path.clone();
                    self.ensure_dir(&path, &mut events);
                }
                Action::Toggle(path) => {
                    if !self.open.remove(&path) {
                        self.open.insert(path.clone());
                        if path.is_dir() {
                            self.ensure_dir(&path, &mut events);
                        } else {
                            self.ensure_listing(&ctx, &path);
                        }
                    }
                }
                Action::SetRoot(path) => self.set_root(path),
                Action::Reveal(path) => {
                    self.filter.clear();
                    self.reveal(&path);
                }
                Action::OpenArchive(path) => self.open_archive(&path),
                Action::Refresh(path) => self.refresh(&path, &mut events),
                Action::Event(e) => events.push(e),
            }
        }
        // Roots opened programmatically (startup, set_root) and expanded
        // folders whose listing is missing get read here.
        let pending: Vec<PathBuf> = self
            .roots
            .iter()
            .filter(|r| r.open)
            .map(|r| r.path.clone())
            .chain(self.open.iter().filter(|p| p.is_dir()).cloned())
            .collect();
        for p in pending {
            self.ensure_dir(&p, &mut events);
        }
        let pending_archives: Vec<PathBuf> = self
            .open
            .iter()
            .filter(|p| loaders::is_archive(p) && !self.archives.contains_key(*p))
            .cloned()
            .collect();
        for p in pending_archives {
            self.ensure_listing(&ctx, &p);
        }
        let pending_pkgs: Vec<PathBuf> = self
            .open
            .iter()
            .filter(|p| loaders::is_expandable_package(p) && !self.listings.contains_key(*p))
            .cloned()
            .collect();
        for p in pending_pkgs {
            self.ensure_listing(&ctx, &p);
        }
        events
    }

    /// Clear cached UE4/5 package and archive listings (e.g. after changing settings).
    pub fn clear_ue45_cache(&mut self) {
        self.listing_gen = self.listing_gen.wrapping_add(1);
        self.pending_listings.clear();
        self.listings.clear();
        self.archives.clear();
    }

    fn ensure_dir(&mut self, path: &Path, events: &mut Vec<TreeEvent>) {
        if self.dirs.contains_key(path) {
            return;
        }
        let read = read_folder(path).map_err(|e| e.to_string());
        if let Err(e) = &read {
            events.push(TreeEvent::Error(format!("{}: {e}", path.display())));
        }
        self.dirs.insert(path.to_path_buf(), read);
    }

    fn ensure_listing(&mut self, ctx: &egui::Context, path: &Path) {
        let is_archive = loaders::is_archive(path);
        if is_archive {
            if self.archives.contains_key(path) {
                return;
            }
        } else if self.listings.contains_key(path) {
            return;
        }
        if !self.pending_listings.insert(path.to_path_buf()) {
            return;
        }
        let p = path.to_path_buf();
        let gen = self.listing_gen;
        let tx = self.listing_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let payload = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if is_archive {
                    ListingPayload::Archive(loaders::list_archive(&p).map_err(|e| format!("{e:#}")))
                } else {
                    ListingPayload::Package(loaders::list_package(&p).map_err(|e| format!("{e:#}")))
                }
            })) {
                Ok(pl) => pl,
                Err(_) => {
                    if is_archive {
                        ListingPayload::Archive(Err("internal panic while listing entries".into()))
                    } else {
                        ListingPayload::Package(Err("internal panic while listing entries".into()))
                    }
                }
            };
            let _ = tx.send(ListingResult {
                gen,
                path: p,
                payload,
            });
            ctx.request_repaint();
        });
    }

    fn folder_children(
        &self,
        ui: &mut egui::Ui,
        folder: &Path,
        depth: usize,
        filter: &str,
        hl: TreeHighlight<'_>,
        actions: &mut Vec<Action>,
    ) {
        let entries = match self.dirs.get(folder) {
            Some(Ok(entries)) => entries,
            Some(Err(e)) => {
                dim(ui, depth, e, theme::error());
                return;
            }
            None => return,
        };
        if entries.is_empty() {
            dim(ui, depth, "No Unreal assets here", theme::text_dim());
        }
        for entry in entries {
            if entry.is_dir {
                let open = self.open.contains(&entry.path);
                let tip = format!("{}\n{FOLDER_HINT}", entry.name);
                let r = row(
                    ui,
                    depth,
                    Some(open),
                    if open { "🗁" } else { "🗀" },
                    &entry.name,
                    false,
                    None,
                    &tip,
                );
                if r.toggled || (r.clicked && !r.double_clicked) {
                    actions.push(Action::Toggle(entry.path.clone()));
                }
                r.response.context_menu(|ui| {
                    if ui
                        .button(if open { "Collapse" } else { "Expand" })
                        .clicked()
                    {
                        actions.push(Action::Toggle(entry.path.clone()));
                    }
                    if ui.button("Browse from here").clicked() {
                        actions.push(Action::SetRoot(entry.path.clone()));
                    }
                    folder_menu(ui, &entry.path, actions);
                });
                if open {
                    self.folder_children(ui, &entry.path, depth + 1, filter, hl, actions);
                }
                continue;
            }
            let expanded = self.open.contains(&entry.path)
                && (loaders::is_archive(&entry.path)
                    || loaders::is_expandable_package(&entry.path));
            if !expanded && !self.asset_filter.matches_file(&entry.path) {
                continue;
            }
            if !expanded && !filter.is_empty() && !entry.name.to_ascii_lowercase().contains(filter)
            {
                continue;
            }
            self.file_row(ui, entry, depth, filter, hl, actions);
        }
    }

    fn file_row(
        &self,
        ui: &mut egui::Ui,
        entry: &DirEntry,
        depth: usize,
        filter: &str,
        hl: TreeHighlight<'_>,
        actions: &mut Vec<Action>,
    ) {
        let family = entry.family;
        if loaders::is_archive(&entry.path) {
            let open = self.open.contains(&entry.path);
            let tip = format!("{}\n{FOLDER_HINT}", entry.name);
            let r = row(
                ui,
                depth,
                Some(open),
                "🗄",
                &entry.name,
                false,
                Some(family),
                &tip,
            );
            if r.toggled || (r.clicked && !r.double_clicked) {
                actions.push(Action::Toggle(entry.path.clone()));
            }
            r.response.context_menu(|ui| {
                if ui
                    .button(if open { "Collapse" } else { "Expand" })
                    .clicked()
                {
                    actions.push(Action::Toggle(entry.path.clone()));
                }
                file_menu(ui, &entry.path, actions);
            });
            if !open {
                return;
            }
            match self.archives.get(&entry.path) {
                Some(Ok(listing)) => {
                    let badge = if listing.ut4_detected { " · UT4" } else { "" };
                    dim(
                        ui,
                        depth + 1,
                        &format!("{} assets{badge}", listing.entries.len()),
                        theme::text_dim(),
                    );
                    let mut shown = 0usize;
                    let mut total_matches = 0usize;
                    for (vpath, vlower) in listing.entries.iter().zip(&listing.entries_lower) {
                        if !filter.is_empty() && !vlower.contains(filter) {
                            continue;
                        }
                        total_matches += 1;
                        if shown >= 500 {
                            continue;
                        }
                        shown += 1;
                        let icon = if vlower.ends_with(".umap") {
                            "🗺"
                        } else {
                            "📦"
                        };
                        let tip = format!("{vpath}\n{OPEN_HINT}");
                        let r = row(ui, depth + 1, None, icon, vpath, false, None, &tip);
                        if r.clicked || r.double_clicked {
                            actions.push(Action::Event(TreeEvent::LoadArchive(
                                entry.path.clone(),
                                vpath.clone(),
                            )));
                        }
                        r.response.context_menu(|ui| {
                            if ui.button("Open").clicked() {
                                actions.push(Action::Event(TreeEvent::LoadArchive(
                                    entry.path.clone(),
                                    vpath.clone(),
                                )));
                            }
                            if ui.button("💾 Quick export").clicked() {
                                actions.push(Action::Event(TreeEvent::QuickExport {
                                    path: entry.path.clone(),
                                    object: None,
                                    archive_entry: Some(vpath.clone()),
                                }));
                            }
                            if vlower.ends_with(".uasset") {
                                apply_material_menu(ui, hl.model_slots, |slot| {
                                    actions.push(Action::Event(TreeEvent::ApplyMaterial {
                                        slot,
                                        path: entry.path.clone(),
                                        object: None,
                                        archive_entry: Some(vpath.clone()),
                                    }));
                                });
                            }
                            ui.separator();
                            if ui.button("📋 Copy path").clicked() {
                                actions.push(Action::Event(TreeEvent::Copy(vpath.clone())));
                            }
                        });
                    }
                    if total_matches > 500 {
                        dim(
                            ui,
                            depth + 1,
                            &format!("… {} more (refine search filter)", total_matches - 500),
                            theme::text_dim(),
                        );
                    }
                }
                Some(Err(e)) => dim(ui, depth + 1, e, theme::error()),
                None => dim(
                    ui,
                    depth + 1,
                    "⏳ Reading archive index…",
                    theme::text_dim(),
                ),
            }
            return;
        }
        let is_package = loaders::is_expandable_package(&entry.path);
        let is_recipe = !is_package && loaders::is_recipe_file(&entry.path);
        let open = is_package.then(|| self.open.contains(&entry.path));
        let selected = hl.path == Some(entry.path.as_path()) && hl.object.is_none();
        let icon = if hl.loading == Some(entry.path.as_path()) {
            "⏳"
        } else if is_package {
            "📦"
        } else {
            file_icon(&entry.path)
        };
        let tip = if is_recipe {
            format!(
                "{}\nDouble-click to open in Character/Weapon Builder. Right-click for more.",
                entry.name
            )
        } else {
            format!("{}\n{OPEN_HINT}", entry.name)
        };
        let r = row(
            ui,
            depth,
            open,
            icon,
            &entry.name,
            selected,
            Some(family),
            &tip,
        );
        self.scroll_if_requested(selected, &r.response);
        if r.toggled {
            actions.push(Action::Toggle(entry.path.clone()));
        }
        if r.double_clicked || r.clicked {
            let ev = if is_recipe {
                TreeEvent::OpenRecipe(entry.path.clone())
            } else {
                TreeEvent::Load(entry.path.clone(), None)
            };
            actions.push(Action::Event(ev));
        }
        r.response.context_menu(|ui| {
            if is_recipe {
                if ui.button("🔨 Open in Builder").clicked() {
                    actions.push(Action::Event(TreeEvent::OpenRecipe(entry.path.clone())));
                }
                if ui.button("📄 View JSON text").clicked() {
                    actions.push(Action::Event(TreeEvent::Load(entry.path.clone(), None)));
                }
            } else if ui.button("Open").clicked() {
                actions.push(Action::Event(TreeEvent::Load(entry.path.clone(), None)));
            }
            if (is_package || is_quick_exportable_file(&entry.path))
                && ui.button("💾 Quick export").clicked()
            {
                actions.push(Action::Event(TreeEvent::QuickExport {
                    path: entry.path.clone(),
                    object: None,
                    archive_entry: None,
                }));
            }
            if !is_package && loaders::is_image_file(&entry.path) {
                apply_material_menu(ui, hl.model_slots, |slot| {
                    actions.push(Action::Event(TreeEvent::ApplyMaterial {
                        slot,
                        path: entry.path.clone(),
                        object: None,
                        archive_entry: None,
                    }));
                });
            }
            if let Some(open) = open {
                let label = if open { "Collapse" } else { "Show contents" };
                if ui.button(label).clicked() {
                    actions.push(Action::Toggle(entry.path.clone()));
                }
            }
            if opens_in_script(&entry.path) && ui.button("📜 Open in UnrealScript editor").clicked()
            {
                actions.push(Action::Event(TreeEvent::OpenInScript(entry.path.clone())));
            }
            file_menu(ui, &entry.path, actions);
        });
        if open != Some(true) {
            return;
        }
        match self.listings.get(&entry.path) {
            Some(Ok(listing)) => {
                let hidden = listing.export_count.saturating_sub(listing.viewable.len());
                let summary = format!(
                    "{} · {} viewable",
                    listing.generation,
                    listing.viewable.len()
                );
                ui.horizontal(|ui| {
                    ui.add_space((depth + 1) as f32 * INDENT + 18.0);
                    let lbl = ui.label(RichText::new(summary).size(11.0).color(theme::text_dim()));
                    if hidden > 0 {
                        lbl.on_hover_text(format!(
                            "{} viewable item(s); {} internal engine helper object(s) hidden",
                            listing.viewable.len(),
                            hidden
                        ));
                    }
                });
                if listing.viewable.is_empty() {
                    dim(
                        ui,
                        depth + 1,
                        "Nothing in here opens in the viewer",
                        theme::text_dim(),
                    );
                }
                let mut shown = 0usize;
                let mut total_matches = 0usize;
                for obj in &listing.viewable {
                    if !self.asset_filter.matches_class(class_kind(&obj.class)) {
                        continue;
                    }
                    if !filter.is_empty() && !obj.name.to_ascii_lowercase().contains(filter) {
                        continue;
                    }
                    total_matches += 1;
                    if shown >= 500 {
                        continue;
                    }
                    shown += 1;
                    let sel = hl.path == Some(entry.path.as_path()) && hl.object == Some(obj);
                    let tip = object_hint(obj);
                    let r = row(
                        ui,
                        depth + 1,
                        None,
                        class_icon(&obj.class),
                        &obj.name,
                        sel,
                        None,
                        &tip,
                    );
                    self.scroll_if_requested(sel, &r.response);
                    if r.clicked || r.double_clicked {
                        actions.push(Action::Event(TreeEvent::Load(
                            entry.path.clone(),
                            Some(obj.clone()),
                        )));
                    }
                    r.response.context_menu(|ui| {
                        object_menu(ui, &entry.path, obj, hl.model_slots, actions)
                    });
                }
                if total_matches > 500 {
                    dim(
                        ui,
                        depth + 1,
                        &format!("… {} more (refine search filter)", total_matches - 500),
                        theme::text_dim(),
                    );
                }
            }
            Some(Err(e)) => dim(ui, depth + 1, e, theme::error()),
            None => dim(ui, depth + 1, "⏳ Reading the package…", theme::text_dim()),
        }
    }
}

fn open_search_hit(path: &Path) -> Action {
    if loaders::is_archive(path) {
        Action::OpenArchive(path.to_owned())
    } else if loaders::is_recipe_file(path) {
        Action::Event(TreeEvent::OpenRecipe(path.to_owned()))
    } else {
        Action::Event(TreeEvent::Load(path.to_owned(), None))
    }
}

fn file_icon(path: &Path) -> &'static str {
    if loaders::is_recipe_file(path) {
        return "🔨";
    }
    match extension(path).as_str() {
        "png" | "tga" | "jpg" | "jpeg" | "hdr" | "exr" => "🖼",
        "wav" | "ogg" | "mp3" | "flac" | "opus" => "🔊",
        "uc" | "uci" => "📜",
        "ini" | "int" | "upl" | "t3d" | "json" => "⚙",
        _ => "📄",
    }
}

fn is_quick_exportable_file(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "3d" | "mac"
            | "gem"
            | "gltf"
            | "glb"
            | "png"
            | "tga"
            | "jpg"
            | "jpeg"
            | "hdr"
            | "exr"
            | "wav"
            | "ogg"
            | "mp3"
            | "flac"
            | "opus"
    )
}

/// Hover text for an object row: its name, what it is in plain words, and
/// what a double-click does with it.
fn object_hint(obj: &PackageEntry) -> String {
    let (kind, action) = match class_kind(&obj.class) {
        ClassKind::Map => ("map", "fly through it"),
        ClassKind::Image if class_icon(&obj.class) == "🎨" => ("material", "view it"),
        ClassKind::Image => ("texture", "view it"),
        ClassKind::Sound => ("sound", "play it"),
        ClassKind::Script => ("UnrealScript code", "read it in the UnrealScript editor"),
        ClassKind::Mesh => match obj.class.to_ascii_lowercase().as_str() {
            "staticmesh" => ("model", "view it"),
            "skeletalmesh" | "mesh" | "lodmesh" => ("animated model", "view it"),
            _ => ("model", "view it"),
        },
    };
    format!(
        "{} · {kind} ({})\nDouble-click to {action}. Right-click for more.",
        obj.name, obj.class
    )
}

fn class_icon(class: &str) -> &'static str {
    match class.to_ascii_lowercase().as_str() {
        "staticmesh" => "◼",
        "level" => "🗺",
        "texture" | "texture2d" | "texturecube" | "cubemap" => "🖼",
        "material"
        | "materialinstance"
        | "materialinstanceconstant"
        | "materialinstancetimevarying"
        | "shader"
        | "finalblend"
        | "combiner"
        | "colormodifier"
        | "constantcolor"
        | "fadecolor"
        | "texmodifier"
        | "texpanner"
        | "texscaler"
        | "texrotator"
        | "texoscillator"
        | "texenvmap"
        | "variabletexpanner"
        | "texcoordsource"
        | "texmatrix"
        | "materialswitch"
        | "materialsequence"
        | "fallbackmaterial"
        | "scriptedtexture" => "🎨",
        "sound" | "soundnodewave" | "soundwave" | "music" => "🔊",
        "class" => "📜",
        _ => "🏃",
    }
}

struct RowResponse {
    response: egui::Response,
    toggled: bool,
    clicked: bool,
    double_clicked: bool,
}

/// Right-click items every file and folder row shares.
fn folder_menu(ui: &mut egui::Ui, path: &Path, actions: &mut Vec<Action>) {
    if ui.button("🔄 Refresh").clicked() {
        actions.push(Action::Refresh(path.to_path_buf()));
    }
    ui.separator();
    if ui.button("📂 Open in file manager").clicked() {
        actions.push(Action::Event(TreeEvent::OpenFolder(path.to_path_buf())));
    }
    if ui.button("📋 Copy path").clicked() {
        actions.push(Action::Event(TreeEvent::Copy(path.display().to_string())));
    }
}

fn file_menu(ui: &mut egui::Ui, path: &Path, actions: &mut Vec<Action>) {
    ui.separator();
    if let Some(dir) = path.parent() {
        if ui.button("📂 Open containing folder").clicked() {
            actions.push(Action::Event(TreeEvent::OpenFolder(dir.to_path_buf())));
        }
    }
    if ui.button("📋 Copy path").clicked() {
        actions.push(Action::Event(TreeEvent::Copy(path.display().to_string())));
    }
}

/// Everything you can do with one object inside a package.
fn object_menu(
    ui: &mut egui::Ui,
    package: &Path,
    obj: &PackageEntry,
    model_slots: &[String],
    actions: &mut Vec<Action>,
) {
    let load = |with: Option<OpenWith>| match with {
        None => Action::Event(TreeEvent::Load(package.to_path_buf(), Some(obj.clone()))),
        Some(w) => Action::Event(TreeEvent::LoadWith(
            package.to_path_buf(),
            Some(obj.clone()),
            w,
        )),
    };
    let open_label = match class_kind(&obj.class) {
        ClassKind::Script => "📜 Open in UnrealScript editor",
        ClassKind::Sound => "🔊 Open and play",
        _ => "Open",
    };
    if ui.button(open_label).clicked() {
        actions.push(load(None));
    }
    if matches!(
        class_kind(&obj.class),
        ClassKind::Mesh | ClassKind::Map | ClassKind::Image | ClassKind::Sound
    ) && ui.button("💾 Quick export").clicked()
    {
        actions.push(Action::Event(TreeEvent::QuickExport {
            path: package.to_path_buf(),
            object: Some(obj.clone()),
            archive_entry: None,
        }));
    }
    if loaders::is_material_or_texture_class(&obj.class) {
        apply_material_menu(ui, model_slots, |slot| {
            actions.push(Action::Event(TreeEvent::ApplyMaterial {
                slot,
                path: package.to_path_buf(),
                object: Some(obj.clone()),
                archive_entry: None,
            }));
        });
    }
    if class_kind(&obj.class) == ClassKind::Mesh {
        ui.separator();
        for (label, with) in [
            ("📷 Open in Photo Mode", OpenWith::Photo),
            ("⬇ 3D Print…", OpenWith::Print),
            ("🔨 Use in Character Builder", OpenWith::CharacterBuilder),
            ("🔫 Use in Weapon Builder", OpenWith::WeaponBuilder),
            ("🗺 Use in Map Builder", OpenWith::MapBuilder),
        ] {
            if ui.button(label).clicked() {
                actions.push(load(Some(with)));
            }
        }
    }
    ui.separator();
    if ui.button("📋 Copy name").clicked() {
        actions.push(Action::Event(TreeEvent::Copy(obj.name.clone())));
    }
    let package_name = package
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    if ui.button("📋 Copy full name").clicked() {
        actions.push(Action::Event(TreeEvent::Copy(format!(
            "{}'{package_name}.{}'",
            obj.class, obj.name
        ))));
    }
    if let Some(dir) = package.parent() {
        if ui.button("📂 Open containing folder").clicked() {
            actions.push(Action::Event(TreeEvent::OpenFolder(dir.to_path_buf())));
        }
    }
}

fn apply_material_menu(ui: &mut egui::Ui, slots: &[String], mut on_pick: impl FnMut(usize)) {
    if slots.is_empty() {
        return;
    }
    if slots.len() <= 6 {
        ui.separator();
        for (i, name) in slots.iter().enumerate() {
            if ui.button(format!("Apply to Slot {i} ({name})")).clicked() {
                on_pick(i);
                ui.close();
            }
        }
    } else {
        ui.separator();
        ui.menu_button("Apply to model slot", |ui| {
            if slots.len() > 16 {
                egui::ScrollArea::vertical()
                    .max_height(280.0)
                    .show(ui, |ui| {
                        for (i, name) in slots.iter().enumerate() {
                            if ui.button(format!("Slot {i} ({name})")).clicked() {
                                on_pick(i);
                                ui.close();
                            }
                        }
                    });
            } else {
                for (i, name) in slots.iter().enumerate() {
                    if ui.button(format!("Slot {i} ({name})")).clicked() {
                        on_pick(i);
                        ui.close();
                    }
                }
            }
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClassKind {
    Mesh,
    Map,
    Image,
    Sound,
    Script,
}

pub(crate) fn is_sound_class(class: &str) -> bool {
    class_kind(class) == ClassKind::Sound
}

pub(crate) fn is_audio_file(path: &Path) -> bool {
    matches!(
        extension(path).as_str(),
        "wav" | "ogg" | "mp3" | "flac" | "opus"
    )
}

fn class_kind(class: &str) -> ClassKind {
    match class_icon(class) {
        "🗺" => ClassKind::Map,
        "🖼" | "🎨" => ClassKind::Image,
        "🔊" => ClassKind::Sound,
        "📜" => ClassKind::Script,
        _ => ClassKind::Mesh,
    }
}

/// Files the UnrealScript editor can open directly.
fn opens_in_script(path: &Path) -> bool {
    matches!(extension(path).as_str(), "u" | "uc")
}

#[allow(clippy::too_many_arguments)]
/// One tree row: indent, optional expand arrow, icon + label, optional badge.
fn row(
    ui: &mut egui::Ui,
    depth: usize,
    open: Option<bool>,
    icon: &str,
    label: &str,
    selected: bool,
    badge: Option<&str>,
    tip: &str,
) -> RowResponse {
    let mut toggled = false;
    let inner = ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.add_space(depth as f32 * INDENT);
        match open {
            Some(open) => {
                let arrow = if open { "⏷" } else { "⏵" };
                let b = egui::Button::new(RichText::new(arrow).size(10.0).color(theme::text_dim()))
                    .frame(false)
                    .min_size(egui::vec2(16.0, 16.0));
                toggled = ui.add(b).clicked();
            }
            None => ui.add_space(16.0),
        }
        // Badge first (right-aligned), then the name in what's left,
        // truncated so a long file name never runs under the badge.
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(family) = badge {
                theme::badge(ui, family, theme::family_color(family));
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(egui::Button::selectable(selected, format!("{icon} {label}")).truncate())
                    .on_hover_text(tip)
            })
            .inner
        })
        .inner
    });
    let response = inner.inner;
    RowResponse {
        clicked: response.clicked(),
        double_clicked: response.double_clicked(),
        toggled,
        response,
    }
}

fn dim(ui: &mut egui::Ui, depth: usize, text: &str, color: egui::Color32) {
    ui.horizontal(|ui| {
        ui.add_space(depth as f32 * INDENT + 18.0);
        ui.label(RichText::new(text).size(11.0).color(color));
    });
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn search_folders(
    roots: &[PathBuf],
    query_lower: &str,
    asset_filter: AssetFilter,
    cancel: Option<(&AtomicU64, u64)>,
) -> (Vec<SearchHit>, bool) {
    let mut hits = Vec::new();
    let mut truncated = false;
    let mut visited_dirs = 0usize;
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        let mut stack: Vec<(PathBuf, usize)> = vec![(root.clone(), 0)];
        while let Some((dir, depth)) = stack.pop() {
            if cancel.is_some_and(|(gen_atom, gen)| gen_atom.load(Ordering::Relaxed) != gen) {
                return (Vec::new(), false);
            }
            if visited_dirs >= DEEP_SEARCH_MAX_VISITED_DIRS {
                truncated = true;
                break;
            }
            visited_dirs += 1;
            let Ok(entries) = read_folder(&dir) else {
                continue;
            };
            for entry in entries {
                if entry.is_dir {
                    // Never follow symlinks / Windows directory junctions to avoid cycles.
                    let is_symlink = std::fs::symlink_metadata(&entry.path)
                        .map(|m| m.file_type().is_symlink())
                        .unwrap_or(false);
                    if !is_symlink
                        && depth < DEEP_SEARCH_MAX_DEPTH
                        && !matches!(
                            entry.name.as_str(),
                            "target" | "node_modules" | "__pycache__"
                        )
                    {
                        stack.push((entry.path, depth + 1));
                    }
                    continue;
                }
                if !asset_filter.matches_file(&entry.path) {
                    continue;
                }
                if !entry.name.to_ascii_lowercase().contains(query_lower) {
                    continue;
                }
                if !seen_paths.insert(entry.path.clone()) {
                    continue;
                }
                let rel_dir = entry
                    .path
                    .parent()
                    .and_then(|p| p.strip_prefix(root).ok())
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                hits.push(SearchHit {
                    path: entry.path,
                    name: entry.name,
                    rel_dir,
                    family: entry.family,
                });
                if hits.len() >= DEEP_SEARCH_MAX_HITS {
                    truncated = true;
                    break;
                }
            }
            if truncated {
                break;
            }
        }
        if truncated {
            break;
        }
    }
    hits.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.rel_dir.cmp(&b.rel_dir))
    });
    (hits, truncated)
}

/// Whether a `.mac` import script imports a mesh the viewer can open.
fn mac_imports_mesh(path: &Path) -> bool {
    std::fs::File::open(path).is_ok_and(|file| mac_file_imports_mesh(&file))
}

fn mac_file_imports_mesh(file: &std::fs::File) -> bool {
    use std::io::Read;
    const LIMIT: u64 = 256 * 1024;
    if !file
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() < LIMIT)
    {
        return false;
    }
    let mut bytes = Vec::new();
    file.take(LIMIT).read_to_end(&mut bytes).is_ok_and(|n| {
        n < LIMIT as usize
            && !unrealizer_core::assets::ue1::loose_model::parse_import_script(
                &String::from_utf8_lossy(&bytes),
            )
            .meshes
            .is_empty()
    })
}

fn read_folder(folder: &Path) -> std::io::Result<Vec<DirEntry>> {
    let mut entries: Vec<DirEntry> = std::fs::read_dir(folder)?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                return None;
            }
            let is_dir = path.is_dir();
            let ext = extension(&path);
            // Show only the data half of UE1 vertex-mesh pairs (`*_d.3d`,
            // 1995-96 `DATAnn.3d`), and only scripts that import a mesh.
            let lower = name.to_ascii_lowercase();
            let browsable = loaders::BROWSABLE_EXTENSIONS.contains(&ext.as_str())
                && !(ext == "3d" && (lower.ends_with("_a.3d") || lower.starts_with("aniv")))
                && !(ext == "mac" && !mac_imports_mesh(&path));
            (is_dir || browsable).then(|| DirEntry {
                family: if is_dir {
                    ""
                } else {
                    loaders::file_family(&path)
                },
                path,
                name,
                is_dir,
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.is_dir.cmp(&a.is_dir).then_with(|| {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
        })
    });
    Ok(entries)
}

/// Unreal games in the usual Steam library and retail install locations.
pub(crate) fn detect_game_installs() -> Vec<(String, PathBuf)> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let mut libraries: Vec<PathBuf> = Vec::new();
    if let Some(home) = &home {
        for rel in [
            ".steam/steam/steamapps/common",
            ".local/share/Steam/steamapps/common",
            ".var/app/com.valvesoftware.Steam/data/Steam/steamapps/common",
            "Library/Application Support/Steam/steamapps/common",
        ] {
            libraries.push(home.join(rel));
        }
    }
    libraries.push(PathBuf::from(
        r"C:\Program Files (x86)\Steam\steamapps\common",
    ));
    libraries.push(PathBuf::from(r"C:\Program Files\Steam\steamapps\common"));
    let retail = [
        r"C:\UT2004",
        r"C:\UnrealTournament2004",
        r"C:\UnrealTournament",
        r"C:\UT3",
    ];

    let mut found: Vec<(String, PathBuf)> = Vec::new();
    let mut push = |path: PathBuf| {
        let canonical = unrealizer_core::games::strip_verbatim_prefix(
            path.canonicalize().unwrap_or_else(|_| path.clone()),
        );
        if found.iter().all(|(_, p)| p != &canonical) {
            found.push((file_label(&path), canonical));
        }
    };
    for lib in libraries {
        let Ok(entries) = std::fs::read_dir(&lib) else {
            continue;
        };
        let mut games: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && is_unreal_game(&file_label(p)))
            .collect();
        games.sort();
        games.into_iter().for_each(&mut push);
    }
    for r in retail {
        let p = PathBuf::from(r);
        if p.is_dir() {
            push(p);
        }
    }
    found
}

fn is_unreal_game(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("unreal")
        || (n.starts_with("ut") && (n.contains("2004") || n.contains('3') || n.contains("99")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undoing_a_debounced_edit_restores_the_previous_search() {
        let ctx = egui::Context::default();
        let mut tree = ContentTree {
            search_key: Some(("map".into(), AssetFilter::All, Vec::new())),
            search_truncated: true,
            ..Default::default()
        };
        tree.sync_deep_search(&ctx, "maps");
        assert!(tree.search_debounce.is_some());
        tree.sync_deep_search(&ctx, "map");
        assert!(tree.search_debounce.is_none());
        assert!(!tree.search_in_flight);
        assert!(tree.search_truncated);

        tree.search_in_flight = true;
        tree.sync_deep_search(&ctx, "map");
        assert!(tree.search_in_flight);
    }

    #[test]
    fn object_hints_name_the_kind_and_the_double_click() {
        let hint = |name: &str, class: &str| {
            object_hint(&PackageEntry {
                name: name.into(),
                class: class.into(),
                export_index: None,
            })
        };
        let char_hint = hint("MercFemaleA", "SkeletalMesh");
        assert!(char_hint.starts_with("MercFemaleA · animated model (SkeletalMesh)"));
        assert!(char_hint.contains("Double-click to view it."));
        assert!(hint("DM-Deck16", "Level").contains("map (Level)\nDouble-click to fly through it."));
        assert!(hint("Explo1", "Sound").contains("Double-click to play it."));
        assert!(hint("Shield", "Shader").contains("material (Shader)"));
        assert!(hint("xPawn", "Class").contains("UnrealScript editor"));
    }

    #[test]
    fn a23_time_varying_instances_are_materials() {
        let class = "MaterialInstanceTimeVarying";
        assert!(loaders::is_material_or_texture_class(class));
        assert_eq!(class_icon(class), "🎨");
        assert!(matches!(class_kind(class), ClassKind::Image));
    }

    #[test]
    fn a23_search_opens_archives_in_the_tree() {
        let mut tree = ContentTree::default();
        tree.set_root("Content".into());
        for name in ["map.pak", "map.utoc"] {
            let path = Path::new("Content/Paks").join(name);
            tree.filter = "map".into();
            let Action::OpenArchive(archive) = open_search_hit(&path) else {
                panic!("archive sent to package loader")
            };
            tree.open_archive(&archive);
            assert!(tree.filter.is_empty());
            assert!(tree.open.contains(path.parent().unwrap()));
            assert!(tree.open.contains(&path));
        }
    }

    #[test]
    fn a23_refresh_drops_only_listings_below_folder() {
        let mut tree = ContentTree::default();
        let dir = std::env::temp_dir().join(format!("refresh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        tree.listings
            .insert(dir.join("Sub/x.upk"), Err("old".into()));
        tree.archives.insert(dir.join("x.pak"), Err("old".into()));
        tree.archives
            .insert(dir.with_extension("pak"), Err("other".into()));
        tree.refresh(&dir, &mut vec![]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(tree.listings.is_empty());
        assert_eq!(tree.archives.len(), 1);
        assert!(tree.archives.contains_key(&dir.with_extension("pak")));
    }

    #[test]
    fn a23_double_click_expands_folder_once() {
        use egui_kittest::{kittest::Queryable, Harness};
        let dir = std::env::temp_dir().join(format!("click-{}", std::process::id()));
        let sub = dir.join("ExampleFolder");
        std::fs::create_dir_all(&sub).unwrap();
        let mut tree = ContentTree::default();
        tree.set_root(dir.clone());
        tree.ensure_dir(&dir, &mut vec![]);
        let mut h = Harness::builder().with_step_dt(1.0 / 60.0).build_ui_state(
            |ui, tree: &mut ContentTree| {
                tree.ui(ui, TreeHighlight::default());
            },
            tree,
        );
        for _ in 0..2 {
            h.get_by_label_contains("ExampleFolder").click();
            h.run_ok();
        }
        std::fs::remove_dir_all(dir).unwrap();
        assert!(h.state().open.contains(&sub));
    }

    #[test]
    fn a23_actorx_files_appear_in_folder_and_search() {
        let dir = std::env::temp_dir().join(format!("actorx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["Body.PSK", "Body.psa"] {
            std::fs::write(dir.join(name), []).unwrap();
        }
        let entries = read_folder(&dir).unwrap();
        let (hits, _) = search_folders(
            std::slice::from_ref(&dir),
            "body",
            AssetFilter::Models,
            None,
        );
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn a23_oversized_mac_is_not_read() {
        use std::io::Seek;
        let dir = std::env::temp_dir().join(format!("mac-size-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.mac");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(256 * 1024)
            .unwrap();
        let mut file = std::fs::File::open(path).unwrap();
        assert!(!mac_file_imports_mesh(&file));
        assert_eq!(file.stream_position().unwrap(), 0);
        drop(file);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn recognises_unreal_game_folders() {
        assert!(is_unreal_game("Unreal Tournament 2004"));
        assert!(is_unreal_game("Unreal Gold"));
        assert!(is_unreal_game("UT3"));
        assert!(!is_unreal_game("Half-Life 2"));
        assert!(!is_unreal_game("Utopia"));
    }

    #[test]
    fn folder_listing_keeps_dirs_and_unreal_files_only() {
        let dir = std::env::temp_dir().join(format!("unrealizer-tree-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Maps")).unwrap();
        for f in [
            "b.ukx",
            "A.utx",
            "notes.txt",
            "Marine_a.3d",
            "Marine_d.3d",
            ".hidden.u",
        ] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let names: Vec<String> = read_folder(&dir)
            .unwrap()
            .into_iter()
            .map(|e| e.name)
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(names, ["Maps", "A.utx", "b.ukx", "Marine_d.3d"]);
    }

    #[test]
    fn reveal_expands_folders_down_to_a_file() {
        let mut tree = ContentTree::default();
        tree.set_root(PathBuf::from("/games/UT2004"));
        tree.reveal(Path::new("/games/UT2004/Animations/Sub/HumanFemaleA.ukx"));
        assert!(tree.open.contains(Path::new("/games/UT2004/Animations")));
        assert!(tree
            .open
            .contains(Path::new("/games/UT2004/Animations/Sub")));
        assert!(!tree.open.contains(Path::new("/games/UT2004")));
    }

    #[test]
    fn asset_filter_classifies_common_extensions() {
        assert!(AssetFilter::Models.matches_file(Path::new("HumanFemaleA.ukx")));
        assert!(AssetFilter::Models.matches_file(Path::new("night-merc.recipe.json")));
        assert!(!AssetFilter::Models.matches_file(Path::new("DM-Deck17.ut2")));
        assert!(AssetFilter::Maps.matches_file(Path::new("DM-Deck17.ut2")));
        assert!(AssetFilter::Textures.matches_file(Path::new("PlayerSkins.utx")));
        assert!(AssetFilter::Audio.matches_file(Path::new("Announcer.uax")));
        // Multi-asset packages stay visible across category filters.
        assert!(AssetFilter::Models.matches_file(Path::new("CH_IronGuard.upk")));
        assert!(AssetFilter::Textures.matches_file(Path::new("CH_IronGuard.upk")));
    }

    #[test]
    fn deep_search_finds_files_inside_closed_subfolders() {
        let dir = std::env::temp_dir().join(format!("unrealizer-search-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Animations")).unwrap();
        std::fs::create_dir_all(dir.join("Maps")).unwrap();
        std::fs::write(dir.join("Animations").join("HumanFemaleA.ukx"), b"").unwrap();
        std::fs::write(dir.join("Maps").join("DM-Deck17.ut2"), b"").unwrap();

        let (hits, truncated) =
            search_folders(std::slice::from_ref(&dir), "human", AssetFilter::All, None);
        assert!(!truncated);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "HumanFemaleA.ukx");
        assert_eq!(hits[0].rel_dir, "Animations");

        let (map_hits, _) =
            search_folders(std::slice::from_ref(&dir), "human", AssetFilter::Maps, None);
        assert!(map_hits.is_empty());

        let (deck_hits, _) =
            search_folders(std::slice::from_ref(&dir), "deck", AssetFilter::Maps, None);
        assert_eq!(deck_hits.len(), 1);
        assert_eq!(deck_hits[0].name, "DM-Deck17.ut2");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
