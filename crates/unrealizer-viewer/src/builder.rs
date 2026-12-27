// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Character Builder: the part mixer (`unrealizer_core::mixer`) as a panel.
//!
//! Add characters from the Content Browser or pick a built-in showcase preset,
//! swap or nudge body regions live, preview in 3D, copy/save portable
//! `.recipe.json` files, export glTF, and install into detected games.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use unrealizer_core::assets::ue2::mesh_animation_name;
use unrealizer_core::export::encode_texture_png;
use unrealizer_core::export::gltf::{closure_texture_files, export_closure};
use unrealizer_core::games::{
    apply_install, default_steam_roots, detect_installs, identify, plan_character_install,
    sanitize_name, ut2004, FileStatus, Game, GameInstall, InstallPlan,
};
use unrealizer_core::ir::CharacterClosure;
use unrealizer_core::mixer::{
    load_source, mix, summarize, BodyRegion, MixRecipe, PartNudge, PartPick, SourceRef,
    SourceSummary,
};
use unrealizer_core::package::{EngineGeneration, Package};
use unrealizer_core::recipe_file::{resolve_paths, RecipeFile, RecipeMeta};

use crate::history::{self, History, Step};
use crate::loaders::{self, PackageEntry};
use crate::presets::{self, PresetEntry};
use crate::scene::ViewMesh;
use crate::theme;

pub(crate) struct CompileJob {
    pub(crate) package: String,
    pub(crate) rx: Receiver<Result<ut2004::Ut2004CompileOutcome, String>>,
}

pub(crate) const LIVE_DEBOUNCE: Duration = Duration::from_millis(150);

struct Source {
    id: String,
    label: String,
    reference: SourceRef,
    closure: CharacterClosure,
    summary: SourceSummary,
}

/// A mix just as its builder shows it, saved or not.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownMix {
    pub name: String,
    /// Its recipe, with full paths.
    pub json: String,
}

impl ShownMix {
    pub(crate) fn new(name: &str, file: unrealizer_core::Result<RecipeFile>) -> Option<Self> {
        let mut file = file.ok()?;
        resolve_paths(&mut file, &std::env::current_dir().ok()?, &[]).ok()?;
        Some(ShownMix {
            name: name.to_owned(),
            json: serde_json::to_string_pretty(&file).ok()?,
        })
    }
}

/// What the builder asks the app to do.
pub enum BuilderEvent {
    Show {
        mesh: Box<ViewMesh>,
        keep_camera: bool,
        mix: Option<ShownMix>,
    },
    /// Several models with their transforms (a weapon and its projectile).
    ShowMany {
        models: Vec<(ViewMesh, glam::Mat4)>,
        keep_camera: bool,
        mix: Option<ShownMix>,
    },
    Info(String),
    /// Open a file through `ViewerApp::request_load` (background load + unsaved-edit guard).
    OpenFile(PathBuf),
    /// A file was written: the log links to it and says what to do next.
    Saved(crate::saved::Saved),
    Error(String),
}

/// Process-wide per-install lock so concurrent builders and porting jobs never
/// interleave writes or `ucc make` runs against the same UT2004 folder.
fn install_lock(root: &Path) -> &'static std::sync::Mutex<()> {
    use std::sync::{Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, &'static Mutex<()>>>> = OnceLock::new();
    let key = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut map = LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(key)
        .or_insert_with(|| Box::leak(Box::new(Mutex::new(()))))
}

pub(crate) fn lock_ut2004_install(root: &Path) -> std::sync::MutexGuard<'static, ()> {
    install_lock(root).lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn try_install_lock(
    install: &GameInstall,
) -> anyhow::Result<Option<std::sync::MutexGuard<'static, ()>>> {
    if install.game != Game::Ut2004 {
        return Ok(None);
    }
    match install_lock(&install.root).try_lock() {
        Ok(lock) => Ok(Some(lock)),
        Err(std::sync::TryLockError::Poisoned(e)) => Ok(Some(e.into_inner())),
        Err(std::sync::TryLockError::WouldBlock) => {
            anyhow::bail!("A compile is running in this UT2004 folder. Try again when it finishes.")
        }
    }
}

/// Remembers what was saved, so Open and Load ask twice before dropping edits.
pub(crate) struct Unsaved<T> {
    saved: Option<T>,
    warned: Option<(T, String)>,
}

impl<T> Default for Unsaved<T> {
    fn default() -> Self {
        Unsaved {
            saved: None,
            warned: None,
        }
    }
}

impl<T: PartialEq> Unsaved<T> {
    pub(crate) fn saved(&mut self, now: T) {
        self.saved = Some(now);
        self.warned = None;
    }

    /// False on the first try to replace `now` with `target` while it has unsaved edits.
    pub(crate) fn may_replace(&mut self, now: T, target: &str) -> bool {
        let ok = self.saved.as_ref() == Some(&now)
            || self
                .warned
                .as_ref()
                .is_some_and(|(state, prev)| *state == now && prev == target);
        self.warned = (!ok).then(|| (now, target.to_owned()));
        ok
    }
}

pub(crate) fn path_target_key(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    format!("file:{}", abs.display())
}

/// Asks once before Save replaces a file whose content this panel has not seen.
#[derive(Default)]
pub(crate) struct KnownFile(Option<(PathBuf, Vec<u8>)>);

impl KnownFile {
    /// Remember what `path` holds, after loading or saving it.
    pub(crate) fn note(&mut self, path: &Path) {
        self.0 = std::fs::read(path)
            .ok()
            .map(|bytes| (path.to_path_buf(), bytes));
    }

    /// Fails on the first try to replace content this panel has not seen.
    pub(crate) fn check(&mut self, path: &Path, new: &[u8]) -> std::io::Result<()> {
        let old = match std::fs::read(path) {
            Ok(old) => old,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let same = old == new;
        let seen = Some((path.to_path_buf(), old));
        if same || self.0 == seen {
            return Ok(());
        }
        self.0 = seen;
        Err(std::io::Error::other(format!(
            "{} already holds something else. Save again to replace it.",
            path.display()
        )))
    }
}

/// Write a recipe, asking once before it replaces a file not seen here.
pub(crate) fn save_recipe(
    path: &Path,
    file: anyhow::Result<RecipeFile>,
    known: &mut KnownFile,
) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(&file?)?;
    known.check(path, json.as_bytes())?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    unrealizer_core::files::write_atomic(path, json.as_bytes())?;
    known.note(path);
    Ok(())
}

pub(crate) fn read_recipe(path: &Path) -> std::io::Result<(String, PathBuf)> {
    let path = std::path::absolute(path)?;
    let text = std::fs::read_to_string(&path)?;
    Ok((text, path.parent().unwrap_or(Path::new(".")).to_path_buf()))
}

pub(crate) fn write_payloads(
    dir: &Path,
    files: impl IntoIterator<Item = (PathBuf, Vec<u8>)>,
) -> std::io::Result<()> {
    for (rel, bytes) in files {
        let dest = dir.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        unrealizer_core::files::write_atomic(&dest, &bytes)?;
    }
    Ok(())
}

pub(crate) enum RecipeBarAction {
    LoadPreset(usize),
    LoadFile(PathBuf),
    SaveFile(PathBuf),
    CopyJson,
}

pub(crate) fn detect_viewer_installs() -> Vec<GameInstall> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_default();
    detect_installs(&default_steam_roots(&home), &[])
}

pub(crate) fn file_stem_label(name: &str, path: &Path) -> String {
    format!(
        "{name} ({})",
        path.file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default()
    )
}

/// Shared toolbar for starter presets + loading/saving/copying portable recipes.
pub(crate) fn recipe_toolbar_ui(
    ui: &mut egui::Ui,
    id_prefix: &str,
    presets: &[PresetEntry],
    preset_pick: &mut usize,
    recipe_path: &mut String,
    can_save: bool,
) -> Option<RecipeBarAction> {
    let mut action = None;
    egui::CollapsingHeader::new("Presets & Recipes")
        .id_salt((id_prefix, "presets"))
        .default_open(true)
        .show(ui, |ui| {
            if !presets.is_empty() {
                if *preset_pick >= presets.len() {
                    *preset_pick = 0;
                }
                ui.horizontal(|ui| {
                    let cur = &presets[*preset_pick];
                    let games = cur.games.join(", ");
                    let selected_label = if games.is_empty() {
                        cur.title.clone()
                    } else {
                        format!("{} ({games})", cur.title)
                    };
                    // `ComboBox::width` is only a minimum and `truncate` cuts at
                    // the row's full width, so give the combo its own narrower
                    // box: long titles are cut there and Load stays in view.
                    let combo_w = (ui.available_width() - 62.0).max(120.0);
                    let combo_h = ui.spacing().interact_size.y;
                    ui.allocate_ui(egui::vec2(combo_w, combo_h), |ui| {
                        let combo = egui::ComboBox::from_id_salt((id_prefix, "preset_combo"))
                            .selected_text(selected_label)
                            .width(combo_w)
                            .truncate()
                            .show_ui(ui, |ui| {
                                for (i, p) in presets.iter().enumerate() {
                                    let label = if p.games.is_empty() {
                                        p.title.clone()
                                    } else {
                                        format!("{} ({})", p.title, p.games.join(", "))
                                    };
                                    let resp = ui.selectable_value(preset_pick, i, label);
                                    if !p.description.is_empty() {
                                        resp.on_hover_text(&p.description);
                                    }
                                }
                            });
                        crate::viewport::name_combo(&combo.response, "Starter preset");
                    });
                    if ui
                        .button("Load")
                        .on_hover_text("Load starter recipe from your game installs and build it")
                        .clicked()
                    {
                        action = Some(RecipeBarAction::LoadPreset(*preset_pick));
                    }
                });
            }
            // Buttons first, from the right edge, so the path field takes
            // whatever is left and the row never outgrows the panel.
            let row = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
            let right_to_left = egui::Layout::right_to_left(egui::Align::Center);
            ui.allocate_ui_with_layout(row, right_to_left, |ui| {
                let has_path = !recipe_path.trim().is_empty();
                if ui
                    .add_enabled(can_save, egui::Button::new("📋"))
                    .on_hover_text("Copy portable recipe JSON to clipboard")
                    .clicked()
                {
                    action = Some(RecipeBarAction::CopyJson);
                }
                if ui
                    .add_enabled(can_save && has_path, egui::Button::new("💾 Save"))
                    .on_hover_text("Save portable .recipe.json")
                    .clicked()
                {
                    action = Some(RecipeBarAction::SaveFile(PathBuf::from(recipe_path.trim())));
                }
                if ui
                    .add_enabled(has_path, egui::Button::new("📂 Load"))
                    .on_hover_text("Load .recipe.json file")
                    .clicked()
                {
                    action = Some(RecipeBarAction::LoadFile(PathBuf::from(recipe_path.trim())));
                }
                let r = ui.add(
                    egui::TextEdit::singleline(recipe_path)
                        .hint_text("path/to/mix.recipe.json")
                        .desired_width(ui.available_width()),
                );
                crate::viewport::name_widget(&r, egui::Role::TextInput, "Recipe file");
            });
        });
    action
}

const ROTATION_AXES: [&str; 3] = ["X", "Y", "Z"];

/// Shared offset / rotation / scale editor for a picked body region or weapon part.
pub(crate) fn nudge_editor_ui(
    ui: &mut egui::Ui,
    grid_id: impl std::hash::Hash + std::fmt::Debug,
    title: &str,
    nudge: &mut PartNudge,
) -> bool {
    let mut changed = false;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!("Nudge: {title}"))
                    .strong()
                    .color(theme::text_bright()),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(!nudge.is_identity(), egui::Button::new("Reset").small())
                    .clicked()
                {
                    *nudge = PartNudge::default();
                    changed = true;
                }
            });
        });
        egui::Grid::new(grid_id).num_columns(4).show(ui, |ui| {
            ui.label("Offset");
            for (axis, v) in ["X", "Y", "Z"].iter().zip(&mut nudge.offset) {
                let r = ui.add(egui::DragValue::new(v).speed(0.25));
                crate::viewport::name_widget(
                    &r,
                    egui::Role::SpinButton,
                    &format!("{title} offset {axis}"),
                );
                changed |= r.changed();
            }
            ui.end_row();
            ui.label("Rotate");
            for (axis, v) in ROTATION_AXES.iter().zip(&mut nudge.rotation) {
                let r = ui.add(
                    egui::DragValue::new(v)
                        .speed(0.5)
                        .range(-180.0..=180.0)
                        .suffix("°"),
                );
                crate::viewport::name_widget(
                    &r,
                    egui::Role::SpinButton,
                    &format!("{title} rotate {axis}"),
                );
                changed |= r.changed();
            }
            ui.end_row();
            let l = ui.label("Scale");
            changed |= ui
                .add(
                    egui::Slider::new(&mut nudge.scale, 0.25..=3.0)
                        .step_by(0.01)
                        .clamping(egui::SliderClamping::Never),
                )
                .labelled_by(l.id)
                .changed();
            ui.end_row();
        });
    });
    changed
}

/// What Undo and Redo bring back in the Character Builder.
#[derive(Clone)]
struct MixState {
    name: String,
    sources: Vec<Arc<Source>>,
    base: usize,
    picks: BTreeMap<BodyRegion, usize>,
    nudges: BTreeMap<BodyRegion, PartNudge>,
}

impl PartialEq for MixState {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.base == other.base
            && self.picks == other.picks
            && self.nudges == other.nudges
            && self.sources.len() == other.sources.len()
            && self
                .sources
                .iter()
                .zip(&other.sources)
                .all(|(a, b)| Arc::ptr_eq(a, b))
    }
}

pub struct CharacterBuilder {
    name: String,
    recipe_meta: RecipeMeta,
    sources: Vec<Arc<Source>>,
    base: usize,
    /// Region -> index into `sources`; absent = base.
    picks: BTreeMap<BodyRegion, usize>,
    /// Optional per-region spatial adjustments (`offset`, `rotation`, `scale`).
    nudges: BTreeMap<BodyRegion, PartNudge>,
    active_nudge: Option<BodyRegion>,
    preset_pick: usize,
    /// Confirmed save destination for the currently loaded/saved recipe.
    recipe_path: String,
    unsaved: Unsaved<MixState>,
    known_file: KnownFile,
    /// Editable path input shown in the Presets & Recipes toolbar.
    recipe_input: String,
    live_preview: bool,
    has_built: bool,
    live_dirty_since: Option<Instant>,
    result: Option<CharacterClosure>,
    export_dir: String,
    installs: Option<Vec<GameInstall>>,
    install_pick: Option<usize>,
    extra_install: String,
    overwrite_install: bool,
    compile_job: Option<CompileJob>,
    picker: crate::file_dialog::InlinePicker,
    history: History<MixState>,
}

impl Default for CharacterBuilder {
    fn default() -> Self {
        let out = crate::prefs::user_output_dir("mixes");
        let recipe = out.join("MyCharacter.recipe.json");
        CharacterBuilder {
            name: "MyCharacter".into(),
            recipe_meta: RecipeMeta::default(),
            sources: Vec::new(),
            base: 0,
            picks: BTreeMap::new(),
            nudges: BTreeMap::new(),
            active_nudge: None,
            preset_pick: 0,
            recipe_path: recipe.display().to_string(),
            unsaved: Unsaved::default(),
            known_file: KnownFile::default(),
            recipe_input: recipe.display().to_string(),
            live_preview: true,
            has_built: false,
            live_dirty_since: None,
            result: None,
            export_dir: out.display().to_string(),
            installs: None,
            install_pick: None,
            extra_install: String::new(),
            overwrite_install: false,
            compile_job: None,
            picker: crate::file_dialog::InlinePicker::default(),
            history: History::default(),
        }
    }
}

fn region_label(r: BodyRegion) -> &'static str {
    match r {
        BodyRegion::Head => "Head",
        BodyRegion::Torso => "Torso",
        BodyRegion::Hips => "Hips",
        BodyRegion::LeftArm => "Left arm",
        BodyRegion::RightArm => "Right arm",
        BodyRegion::LeftHand => "Left hand",
        BodyRegion::RightHand => "Right hand",
        BodyRegion::LeftLeg => "Left leg",
        BodyRegion::RightLeg => "Right leg",
        BodyRegion::LeftFoot => "Left foot",
        BodyRegion::RightFoot => "Right foot",
    }
}

type GroupedNudges = BTreeMap<(usize, ([u32; 3], [u32; 3], u32)), (PartNudge, Vec<BodyRegion>)>;

/// Group identical `(source, nudge)` pairs deterministically for serialization.
fn build_part_picks(
    base: usize,
    sources: &[Arc<Source>],
    picks: &BTreeMap<BodyRegion, usize>,
    nudges: &BTreeMap<BodyRegion, PartNudge>,
) -> Vec<PartPick> {
    let mut grouped: GroupedNudges = BTreeMap::new();
    for region in BodyRegion::ALL {
        let src = picks
            .get(&region)
            .copied()
            .filter(|&i| i < sources.len())
            .unwrap_or(base);
        let nudge = nudges.get(&region).copied().unwrap_or_default();
        if src == base && nudge.is_identity() {
            continue;
        }
        let key = (src, nudge.key());
        grouped
            .entry(key)
            .or_insert_with(|| (nudge, Vec::new()))
            .1
            .push(region);
    }
    grouped
        .into_iter()
        .map(|((src, _), (nudge, regions))| PartPick {
            source: sources[src].id.clone(),
            regions,
            offset: nudge.offset,
            rotation: nudge.rotation,
            scale: nudge.scale,
        })
        .collect()
}

impl CharacterBuilder {
    fn ensure_installs(&mut self) -> Vec<GameInstall> {
        self.installs
            .get_or_insert_with(detect_viewer_installs)
            .clone()
    }

    /// Load `path` (optionally one named mesh) as a new source.
    pub fn add_source(&mut self, path: &Path, asset: Option<&str>) -> anyhow::Result<String> {
        let skins = Package::open(path)
            .map(|(pkg, _)| loaders::imported_texture_packages(path, &pkg))
            .unwrap_or_default();
        let reference = SourceRef {
            package: path.to_path_buf(),
            asset: asset.map(String::from),
            skins,
            ..Default::default()
        };
        let id = self.next_source_id();
        let src = Self::load_source_entry(id, reference)?;
        let note = if src.summary.missing_core.is_empty() {
            format!("Added {} as a source", src.label)
        } else {
            format!(
                "Added {}, but its rig is missing {:?}; it may not mix",
                src.label, src.summary.missing_core
            )
        };
        self.sources.push(Arc::new(src));
        self.result = None;
        Ok(note)
    }

    /// Add a Content Browser pick ("Use in Character Builder"), unless it
    /// is already a source.
    pub fn add_from_browser(&mut self, path: &Path, asset: Option<&str>) -> anyhow::Result<String> {
        if let Some(s) = self
            .sources
            .iter()
            .find(|s| s.reference.package == path && s.reference.asset.as_deref() == asset)
        {
            return Ok(format!("{} is already a source", s.label));
        }
        self.add_source(path, asset)
    }

    fn next_source_id(&self) -> String {
        let mut n = self.sources.len() + 1;
        loop {
            let id = format!("s{n}");
            if !self.sources.iter().any(|s| s.id == id) {
                return id;
            }
            n += 1;
        }
    }

    fn load_source_entry(id: String, reference: SourceRef) -> anyhow::Result<Source> {
        let closure = load_source(&id, &reference)?;
        let summary = summarize(&closure, &reference.bone_overrides);
        let label = file_stem_label(&closure.character.name, &reference.package);
        Ok(Source {
            id,
            label,
            reference,
            closure,
            summary,
        })
    }

    /// Drop source `i`; regions it supplied go back to the base.
    pub fn remove_source(&mut self, i: usize) {
        if i >= self.sources.len() {
            return;
        }
        self.sources.remove(i);
        self.picks.retain(|_, s| *s != i);
        for s in self.picks.values_mut() {
            if *s > i {
                *s -= 1;
            }
        }
        if self.base == i {
            self.base = 0;
        } else if self.base > i {
            self.base -= 1;
        }
        self.result = None;
        if self.sources.is_empty() {
            self.has_built = false;
            self.live_dirty_since = None;
        }
    }

    pub(crate) fn recipe(&self) -> Option<MixRecipe> {
        let base = self.sources.get(self.base)?;
        Some(MixRecipe {
            name: self.name.clone(),
            base: base.id.clone(),
            parts: build_part_picks(self.base, &self.sources, &self.picks, &self.nudges),
            sources: self
                .sources
                .iter()
                .map(|s| (s.id.clone(), s.reference.clone()))
                .collect(),
        })
    }

    fn shown_mix(&self) -> Option<ShownMix> {
        let file = RecipeFile::from_character(RecipeMeta::default(), &self.recipe()?, &[]);
        ShownMix::new(&self.name, file)
    }

    pub(crate) fn may_replace(&mut self, target: &str, events: &mut Vec<BuilderEvent>) -> bool {
        let ok = self.sources.is_empty() || self.unsaved.may_replace(self.state(), target);
        if !ok {
            events.push(BuilderEvent::Error(
                "There are unsaved changes. Load again to drop them.".into(),
            ));
        }
        ok
    }

    pub(crate) fn recipe_path(&self) -> &str {
        &self.recipe_path
    }

    /// Wrap the current build in a portable `RecipeFile` using detected installs.
    pub fn portable_recipe_file(&mut self) -> anyhow::Result<RecipeFile> {
        let recipe = self
            .recipe()
            .ok_or_else(|| anyhow::anyhow!("add a source first"))?;
        let installs = self.ensure_installs();
        let mut meta = self.recipe_meta.clone();
        meta.games.clear();
        if meta.title.trim().is_empty() {
            meta.title = recipe.name.clone();
        }
        Ok(RecipeFile::from_character(meta, &recipe, &installs)?)
    }

    /// Load a JSON recipe string (bare `MixRecipe` or `RecipeFile`), resolving
    /// game paths against detected installs before replacing builder state.
    pub fn load_recipe_str(&mut self, text: &str, recipe_dir: &Path) -> anyhow::Result<String> {
        let mut file = RecipeFile::parse(text)?;
        let installs = self.ensure_installs();
        resolve_paths(&mut file, recipe_dir, &installs)?;
        let mix_recipe = file.character()?;

        let mut loaded_sources = Vec::with_capacity(mix_recipe.sources.len());
        let mut by_id = HashMap::new();
        for (id, reference) in mix_recipe.sources {
            let idx = loaded_sources.len();
            loaded_sources.push(Arc::new(Self::load_source_entry(id.clone(), reference)?));
            by_id.insert(id, idx);
        }
        let base = *by_id
            .get(&mix_recipe.base)
            .ok_or_else(|| anyhow::anyhow!("recipe base `{}` not in sources", mix_recipe.base))?;

        let mut picks = BTreeMap::new();
        let mut nudges = BTreeMap::new();
        for pick in &mix_recipe.parts {
            let src_idx = *by_id
                .get(&pick.source)
                .ok_or_else(|| anyhow::anyhow!("part source `{}` not in sources", pick.source))?;
            let nudge = pick.nudge();
            for &region in &pick.regions {
                if src_idx != base {
                    picks.insert(region, src_idx);
                } else {
                    picks.remove(&region);
                }
                if nudge.is_identity() {
                    nudges.remove(&region);
                } else {
                    nudges.insert(region, nudge);
                }
            }
        }

        let title = if file.meta.title.trim().is_empty() {
            mix_recipe.name.clone()
        } else {
            file.meta.title.clone()
        };
        self.name = mix_recipe.name;
        self.recipe_meta = file.meta;
        self.sources = loaded_sources;
        self.base = base;
        self.picks = picks;
        self.nudges = nudges;
        self.active_nudge = None;
        self.result = None;
        self.has_built = false;
        self.live_dirty_since = None;
        self.history.clear();
        self.unsaved.saved(self.state());
        Ok(format!(
            "Loaded recipe {title} ({} source(s))",
            self.sources.len()
        ))
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo(&self.state())
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    fn state(&self) -> MixState {
        MixState {
            name: self.name.clone(),
            sources: self.sources.clone(),
            base: self.base,
            picks: self.picks.clone(),
            nudges: self.nudges.clone(),
        }
    }

    /// Go one step back or forward; rebuilds when live preview is on.
    pub fn step(&mut self, step: Step, events: &mut Vec<BuilderEvent>) -> bool {
        let now = self.state();
        let restored = match step {
            Step::Undo => self.history.undo(&now),
            Step::Redo => self.history.redo(&now),
        };
        let Some(s) = restored else {
            return false;
        };
        self.name = s.name;
        self.sources = s.sources;
        self.base = s.base;
        self.picks = s.picks;
        self.nudges = s.nudges;
        self.active_nudge = self.active_nudge.filter(|_| !self.sources.is_empty());
        self.result = None;
        self.live_dirty_since = None;
        if self.sources.is_empty() {
            self.has_built = false;
        } else if self.has_built && self.live_preview {
            self.emit_build(true, events);
        }
        true
    }

    /// Read a `.recipe.json` file, replace builder state, and trigger an initial build.
    pub fn open_recipe_file(&mut self, path: &Path, events: &mut Vec<BuilderEvent>) -> bool {
        match read_recipe(path) {
            Ok((text, dir)) => {
                if self.load_and_build(&text, &dir, events) {
                    self.known_file.note(path);
                    let saved = path.display().to_string();
                    self.recipe_path = saved.clone();
                    self.recipe_input = saved;
                    return true;
                }
            }
            Err(e) => events.push(BuilderEvent::Error(format!(
                "Read {} failed: {e}",
                path.display()
            ))),
        }
        false
    }

    fn load_preset(&mut self, json: &str, events: &mut Vec<BuilderEvent>) -> bool {
        if self.load_and_build(json, Path::new("."), events) {
            self.recipe_path.clear();
            self.recipe_input.clear();
            true
        } else {
            false
        }
    }

    fn load_and_build(&mut self, text: &str, dir: &Path, events: &mut Vec<BuilderEvent>) -> bool {
        match self.load_recipe_str(text, dir) {
            Ok(note) => {
                events.push(BuilderEvent::Info(note));
                self.emit_build(false, events);
                true
            }
            Err(e) => {
                events.push(BuilderEvent::Error(format!("Recipe load failed: {e:#}")));
                false
            }
        }
    }

    fn build(&mut self) -> anyhow::Result<ViewMesh> {
        let recipe = self
            .recipe()
            .ok_or_else(|| anyhow::anyhow!("add a source first"))?;
        let closures: HashMap<String, CharacterClosure> = self
            .sources
            .iter()
            .map(|s| (s.id.clone(), s.closure.clone()))
            .collect();
        let mixed = mix(&recipe, &closures)?;
        let mut view = loaders::view_closure(&mixed, "Character Builder");
        view.name = self.name.clone();
        self.result = Some(mixed);
        self.has_built = true;
        Ok(view)
    }

    fn emit_build(&mut self, keep_camera: bool, events: &mut Vec<BuilderEvent>) {
        match self.build() {
            Ok(view) => {
                if !keep_camera {
                    let warnings = self.result.as_ref().map_or(0, |r| r.report.decisions.len());
                    events.push(BuilderEvent::Info(format!(
                        "Built {}: {} verts, {} tris ({warnings} report notes)",
                        view.name,
                        view.positions.len(),
                        view.triangle_count()
                    )));
                }
                events.push(BuilderEvent::Show {
                    mesh: Box::new(view),
                    keep_camera,
                    mix: self.shown_mix(),
                });
            }
            Err(e) => events.push(BuilderEvent::Error(format!("Build failed: {e:#}"))),
        }
    }

    /// glTF + textures + portable recipe, as relative path -> bytes.
    fn payloads(&mut self) -> anyhow::Result<HashMap<PathBuf, Vec<u8>>> {
        let portable = self.portable_recipe_file().ok();
        let mixed = self
            .result
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("build first"))?;
        let name = unrealizer_core::export::gltf::sanitize_file_stem(
            &sanitize_name(&self.name),
            "character",
        );
        let bin = format!("{name}.bin");
        let doc = export_closure(mixed, &bin, "textures")?;
        let mut out = HashMap::new();
        out.insert(PathBuf::from(format!("{name}.gltf")), doc.json.into_bytes());
        out.insert(PathBuf::from(bin), doc.bin);
        for (file, tex) in closure_texture_files(mixed) {
            out.insert(Path::new("textures").join(file), encode_texture_png(tex)?);
        }
        if let Some(file) = portable {
            out.insert(
                PathBuf::from(format!("{name}.recipe.json")),
                serde_json::to_vec_pretty(&file)?,
            );
        }
        Ok(out)
    }

    fn export(&mut self) -> anyhow::Result<PathBuf> {
        let stem = unrealizer_core::export::gltf::sanitize_file_stem(
            &sanitize_name(&self.name),
            "character",
        );
        let dir = crate::export::reserve_export_folder(Path::new(self.export_dir.trim()), &stem)?;
        write_payloads(&dir, self.payloads()?)?;
        Ok(dir)
    }

    fn plan(&self, install: &GameInstall) -> InstallPlan {
        plan_character_install(install, &sanitize_name(&self.name))
    }

    fn base_animation_link(&self) -> Option<ut2004::AnimationLink> {
        let base = self.sources.get(self.base)?;
        let (pkg, data) = Package::open(&base.reference.package).ok()?;
        if pkg.header.generation != EngineGeneration::Ue2 {
            return None;
        }
        let mesh = base
            .reference
            .asset
            .clone()
            .unwrap_or_else(|| base.closure.character.name.clone());
        let animation = mesh_animation_name(&pkg, &data, &mesh).ok().flatten()?;
        let package = base
            .reference
            .package
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_string();
        Some(ut2004::AnimationLink { package, animation })
    }

    fn install(&mut self, install: &GameInstall, overwrite: bool) -> anyhow::Result<Vec<PathBuf>> {
        let _guard = try_install_lock(install)?;
        let plan = self.plan(install);
        let name = sanitize_name(&self.name);
        let payloads: HashMap<PathBuf, Vec<u8>> = match install.game {
            Game::Ut2004 => {
                unrealizer_core::script::compile::check_package_owner(&install.root, &name)
                    .map_err(anyhow::Error::msg)?;
                let anim = self.base_animation_link();
                let recipe = self
                    .recipe()
                    .ok_or_else(|| anyhow::anyhow!("add a source first"))?;
                let base_mesh = source_mesh(&recipe, &recipe.base);
                let face = face_mesh(&recipe);
                let stock =
                    ut2004::stock_content(&install.root, base_mesh.as_deref(), face.as_deref());
                let mixed = self
                    .result
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("build first"))?;
                ut2004::character_files(mixed, &name, anim.as_ref(), &stock)?
            }
            Game::Ue5Project => self
                .payloads()?
                .into_iter()
                .map(|(rel, b)| (plan.content_dir.join(rel), b))
                .collect(),
            _ => HashMap::new(),
        };
        Ok(apply_install(&plan, &payloads, overwrite)?)
    }

    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        selection: Option<(&Path, Option<&PackageEntry>)>,
    ) -> Vec<BuilderEvent> {
        let mut events = Vec::new();
        poll_compile_job(ui, &mut self.compile_job, &mut events);
        let mut live_changed = false;
        let ctx = ui.ctx().clone();
        let now = self.state();
        let clicked = history::buttons(ui, self.history.can_undo(&now), self.history.can_redo());
        let mut step = history::shortcut(&ctx).or(clicked);
        if let Some(s) = step.take() {
            self.step(s, &mut events);
        }
        let undo_state = (
            self.history.can_undo(&self.state()),
            self.history.can_redo(),
        );
        ui.label(
            RichText::new("Mix body parts from any loaded characters. The base supplies the skeleton and animations.")
                .size(11.0)
                .color(theme::text_dim()),
        );
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let l = ui.label("Name");
            if ui
                .text_edit_singleline(&mut self.name)
                .labelled_by(l.id)
                .changed()
            {
                self.result = None;
            }
        });

        let presets = presets::character_presets();
        let can_save = !self.sources.is_empty();
        if let Some(action) = recipe_toolbar_ui(
            ui,
            "char_builder",
            presets,
            &mut self.preset_pick,
            &mut self.recipe_input,
            can_save,
        ) {
            match action {
                RecipeBarAction::LoadPreset(i) => {
                    if let Some(p) = presets.get(i) {
                        if self.may_replace(&format!("preset:{i}"), &mut events) {
                            self.load_preset(p.json, &mut events);
                        }
                    }
                }
                RecipeBarAction::LoadFile(path) => {
                    if self.may_replace(&path_target_key(&path), &mut events)
                        && !self.open_recipe_file(&path, &mut events)
                    {
                        self.recipe_input = self.recipe_path().to_owned();
                    }
                }
                RecipeBarAction::SaveFile(path) => {
                    let file = self.portable_recipe_file();
                    match save_recipe(&path, file, &mut self.known_file) {
                        Ok(()) => {
                            self.unsaved.saved(self.state());
                            let saved = path.display().to_string();
                            self.recipe_path = saved.clone();
                            self.recipe_input = saved;
                            events.push(BuilderEvent::Saved(
                                crate::saved::Saved::new(
                                    format!("Saved recipe to {}", path.display()),
                                    path.clone(),
                                )
                                .next(crate::saved::NEXT_RECIPE),
                            ));
                        }
                        Err(e) => events.push(BuilderEvent::Error(format!("Save failed: {e:#}"))),
                    }
                }
                RecipeBarAction::CopyJson => match self.portable_recipe_file() {
                    Ok(file) => match serde_json::to_string_pretty(&file) {
                        Ok(json) => {
                            ui.ctx().copy_text(json);
                            events.push(BuilderEvent::Info(
                                "Copied portable recipe JSON to clipboard".into(),
                            ));
                        }
                        Err(e) => events.push(BuilderEvent::Error(format!("Copy failed: {e}"))),
                    },
                    Err(e) => events.push(BuilderEvent::Error(format!("Copy failed: {e:#}"))),
                },
            }
        }

        egui::CollapsingHeader::new(format!("Sources ({})", self.sources.len()))
            .default_open(true)
            .show(ui, |ui| {
                let can_add = selection.is_some();
                let label = match selection {
                    Some((_, Some(o))) => format!("➕ Add {}", o.name),
                    Some((p, None)) => format!(
                        "➕ Add {}",
                        p.file_name()
                            .map(|n| n.to_string_lossy())
                            .unwrap_or_default()
                    ),
                    None => "➕ Add selected character".into(),
                };
                if ui
                    .add_enabled(can_add, egui::Button::new(label))
                    .on_disabled_hover_text("Pick a character in the Content Browser first")
                    .clicked()
                {
                    if let Some((path, obj)) = selection {
                        match self.add_source(path, obj.map(|o| o.name.as_str())) {
                            Ok(note) => events.push(BuilderEvent::Info(note)),
                            Err(e) => events
                                .push(BuilderEvent::Error(format!("Character Builder: {e:#}"))),
                        }
                    }
                }
                let mut make_base: Option<usize> = None;
                let mut remove = None;
                for (i, s) in self.sources.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let r = ui
                            .radio_value(&mut self.base, i, "")
                            .on_hover_text("Use as base (skeleton + animations)");
                        crate::viewport::name_widget(
                            &r,
                            egui::Role::RadioButton,
                            &format!("Use {} as base", s.label),
                        );
                        if r.changed() {
                            live_changed = true;
                        }
                        // ✖ and badge first from the right; the name truncates in
                        // what's left so the row never runs past the panel.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                            if !s.summary.missing_core.is_empty() {
                                theme::badge(ui, "rig?", theme::warn())
                                    .on_hover_text(format!("Missing {:?}", s.summary.missing_core));
                            }
                            ui.with_layout(
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    let r = ui
                                        .add(
                                            egui::Label::new(
                                                RichText::new(&s.label).color(theme::text_bright()),
                                            )
                                            .truncate()
                                            .show_tooltip_when_elided(false)
                                            .sense(egui::Sense::click()),
                                        )
                                        .on_hover_text(format!("{}\n{SOURCE_HINT}", s.label));
                                    source_menu(
                                        &r,
                                        i == self.base,
                                        i,
                                        &mut make_base,
                                        &mut remove,
                                        undo_state,
                                        &mut step,
                                    );
                                },
                            );
                        });
                    });
                }
                if let Some(i) = make_base {
                    if self.base != i {
                        self.base = i;
                        live_changed = true;
                    }
                }
                if let Some(i) = remove {
                    self.remove_source(i);
                    live_changed = true;
                }
                if !self.sources.is_empty() {
                    ui.label(
                        RichText::new("The selected radio button is the base character")
                            .size(10.5)
                            .color(theme::text_dim()),
                    );
                }
            });

        if !self.sources.is_empty() {
            egui::CollapsingHeader::new("Body parts")
                .default_open(true)
                .show(ui, |ui| {
                    // Combos shrink with the panel so nothing runs off its edge.
                    // 124 covers the widest label ("Right hand"), ⚙ and spacing.
                    let combo_w = (ui.available_width() - 124.0).clamp(56.0, 136.0);
                    egui::Grid::new("regions")
                        .num_columns(3)
                        .striped(true)
                        .show(ui, |ui| {
                            for region in BodyRegion::ALL {
                                let label = region_label(region);
                                ui.label(label);
                                let current = self.picks.get(&region).copied().unwrap_or(self.base);
                                let mut chosen = current;
                                let text = self
                                    .sources
                                    .get(current)
                                    .map_or("", |s| s.closure.character.name.as_str());
                                let combo = egui::ComboBox::from_id_salt(("region", region as u8))
                                    .selected_text(text)
                                    .width(combo_w)
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        for (i, s) in self.sources.iter().enumerate() {
                                            let tris = s
                                                .summary
                                                .regions
                                                .get(&region)
                                                .copied()
                                                .unwrap_or(0);
                                            ui.selectable_value(
                                                &mut chosen,
                                                i,
                                                format!(
                                                    "{} · {tris} tris",
                                                    s.closure.character.name
                                                ),
                                            );
                                        }
                                    });
                                crate::viewport::name_combo(&combo.response, label);
                                if chosen != current {
                                    self.picks.insert(region, chosen);
                                    live_changed = true;
                                }
                                let is_nudged =
                                    self.nudges.get(&region).is_some_and(|n| !n.is_identity());
                                let active = self.active_nudge == Some(region);
                                let btn_text = if is_nudged { "⚙*" } else { "⚙" };
                                if ui
                                    .selectable_label(active, btn_text)
                                    .on_hover_text("Nudge offset, rotation, or scale for this part")
                                    .clicked()
                                {
                                    self.active_nudge = if active { None } else { Some(region) };
                                }
                                ui.end_row();
                            }
                        });

                    if let Some(region) = self.active_nudge {
                        let entry = self.nudges.entry(region).or_default();
                        if nudge_editor_ui(
                            ui,
                            ("char_nudge", region as u8),
                            region_label(region),
                            entry,
                        ) {
                            live_changed = true;
                        }
                        if entry.is_identity() {
                            self.nudges.remove(&region);
                        }
                    }
                });

            ui.add_space(4.0);
            // Wraps so "Live preview" moves under the button in a narrow panel.
            ui.horizontal_wrapped(|ui| {
                let build = egui::Button::new(
                    RichText::new("🔨 Build character").color(theme::text_bright()),
                )
                .fill(theme::accent());
                if ui.add(build).clicked() {
                    self.live_dirty_since = None;
                    self.emit_build(false, &mut events);
                }
                ui.checkbox(&mut self.live_preview, "Live preview")
                    .on_hover_text("Rebuild automatically while tweaking parts or nudges");
            });

            if live_changed {
                self.result = None;
            }
            if self.live_preview && self.has_built {
                if live_changed {
                    self.live_dirty_since = Some(Instant::now());
                    ui.ctx().request_repaint_after(LIVE_DEBOUNCE);
                } else if let Some(since) = self.live_dirty_since {
                    let elapsed = since.elapsed();
                    if elapsed >= LIVE_DEBOUNCE {
                        self.live_dirty_since = None;
                        self.emit_build(true, &mut events);
                    } else {
                        ui.ctx().request_repaint_after(LIVE_DEBOUNCE - elapsed);
                    }
                }
            } else {
                self.live_dirty_since = None;
            }
        }

        if let Some(s) = step {
            self.step(s, &mut events);
        }
        if self.result.is_some() {
            self.output_ui(ui, &mut events);
        }
        if history::settled(&ctx) {
            self.history.record(&self.state());
        }
        events
    }

    fn output_ui(&mut self, ui: &mut egui::Ui, events: &mut Vec<BuilderEvent>) {
        egui::CollapsingHeader::new("Export")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let l = ui.label("Folder");
                    self.picker.pick_folder_button(
                        ui,
                        1,
                        &mut self.export_dir,
                        "Choose Character Export Folder",
                        "Choose an export folder",
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.export_dir)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(l.id);
                });
                if ui.button("💾 Export 3D Model").clicked() {
                    match self.export() {
                        Ok(dir) => events.push(BuilderEvent::Saved(
                            crate::saved::Saved::new(format!("Exported to {}", dir.display()), dir)
                                .next(crate::saved::NEXT_GLTF),
                        )),
                        Err(e) => events.push(BuilderEvent::Error(format!("Export failed: {e:#}"))),
                    }
                }
            });

        let name = self.name.clone();
        let mut installs = self.installs.take().unwrap_or_else(detect_viewer_installs);
        let mut install_pick = self.install_pick;
        let mut extra_install = std::mem::take(&mut self.extra_install);
        let mut overwrite = self.overwrite_install;
        let mut compile_job = self.compile_job.take();
        let mut picker = std::mem::take(&mut self.picker);
        install_panel_ui(
            ui,
            "char_install",
            &name,
            &mut installs,
            &mut install_pick,
            &mut extra_install,
            &mut overwrite,
            &mut compile_job,
            &mut picker,
            events,
            plan_character_install,
            |inst, ow| self.install(inst, ow),
        );
        self.picker = picker;
        self.installs = Some(installs);
        self.install_pick = install_pick;
        self.extra_install = extra_install;
        self.overwrite_install = overwrite;
        self.compile_job = compile_job;
    }
}

fn source_mesh(recipe: &MixRecipe, id: &str) -> Option<String> {
    let src = recipe.sources.get(id)?;
    let package = src.package.file_stem()?.to_str()?;
    Some(format!("{package}.{}", src.asset.as_ref()?))
}

fn face_mesh(recipe: &MixRecipe) -> Option<String> {
    let id = recipe
        .parts
        .iter()
        .rev()
        .find(|p| p.regions.contains(&BodyRegion::Head))
        .map_or(&recipe.base, |p| &p.source);
    source_mesh(recipe, id)
}

pub(crate) fn poll_compile_job(
    ui: &egui::Ui,
    compile_job: &mut Option<CompileJob>,
    events: &mut Vec<BuilderEvent>,
) {
    if let Some(job) = compile_job.as_ref() {
        match job.rx.try_recv() {
            Ok(Ok(outcome)) if outcome.success => {
                events.push(BuilderEvent::Saved(
                    crate::saved::Saved::new(
                        format!(
                            "Compiled {} (patched {} skeletal mesh slot(s))",
                            outcome.output.display(),
                            outcome.patched_meshes
                        ),
                        outcome.output.clone(),
                    )
                    .next(crate::saved::NEXT_COMPILED),
                ));
                *compile_job = None;
            }
            Ok(Ok(outcome)) => {
                let tail: String = outcome
                    .log
                    .lines()
                    .rev()
                    .take(8)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" | ");
                events.push(BuilderEvent::Error(format!("ucc make failed: {tail}")));
                *compile_job = None;
            }
            Ok(Err(e)) => {
                events.push(BuilderEvent::Error(format!("Compile failed: {e}")));
                *compile_job = None;
            }
            Err(TryRecvError::Empty) => {
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            Err(TryRecvError::Disconnected) => {
                events.push(BuilderEvent::Error(
                    "Compile worker stopped unexpectedly".into(),
                ));
                *compile_job = None;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn install_panel_ui(
    ui: &mut egui::Ui,
    id_prefix: &str,
    name: &str,
    installs: &mut Vec<GameInstall>,
    install_pick: &mut Option<usize>,
    extra_install: &mut String,
    overwrite: &mut bool,
    compile_job: &mut Option<CompileJob>,
    picker: &mut crate::file_dialog::InlinePicker,
    events: &mut Vec<BuilderEvent>,
    plan_fn: fn(&GameInstall, &str) -> InstallPlan,
    install_fn: impl FnOnce(&GameInstall, bool) -> anyhow::Result<Vec<PathBuf>>,
) {
    egui::CollapsingHeader::new("Install into game")
        .id_salt((id_prefix, "header"))
        .default_open(true)
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                picker.pick_folder_button(
                    ui,
                    2,
                    extra_install,
                    "Choose Game or UE5 Project Folder",
                    "Browse for a game install or UE5 project folder",
                );
                let r = ui.add(
                    egui::TextEdit::singleline(extra_install)
                        .hint_text("Game or UE5 project folder")
                        // Leave room for Add (about 40 px) plus item spacing.
                        .desired_width((ui.available_width() - 56.0).max(80.0)),
                );
                crate::viewport::name_widget(
                    &r,
                    egui::Role::TextInput,
                    "Game or UE5 project folder",
                );
                if ui.button("Add").clicked() {
                    let root = PathBuf::from(extra_install.trim());
                    match identify(&root) {
                        Some(game) => {
                            installs.push(GameInstall { game, root });
                            *install_pick = Some(installs.len() - 1);
                        }
                        None => events.push(BuilderEvent::Error(format!(
                            "{} is not a recognized game install or UE5 project",
                            root.display()
                        ))),
                    }
                }
            });
            if installs.is_empty() {
                ui.label(
                    RichText::new("No installs detected")
                        .size(11.0)
                        .color(theme::text_dim()),
                );
                return;
            }
            for (i, inst) in installs.iter().enumerate() {
                let label = format!("{} · {}", inst.game.display_name(), inst.root.display());
                ui.scope(|ui| {
                    // Install paths have long runs with no spaces that word
                    // wrap cannot break; cut them and show the path on hover.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                    ui.radio_value(install_pick, Some(i), label.as_str())
                        .on_hover_text(&label);
                });
            }
            let Some(inst) = (*install_pick).and_then(|i| installs.get(i)).cloned() else {
                return;
            };
            let clean_name = sanitize_name(name);
            let plan = plan_fn(&inst, &clean_name);
            for f in &plan.files {
                let (icon, color, why) = match &f.status {
                    FileStatus::Ready => ("✔", theme::ok(), String::new()),
                    FileStatus::Blocked(r) => ("⛔", theme::error(), format!(" — {r}")),
                };
                ui.label(
                    RichText::new(format!("{icon} {}{why}", f.path.display()))
                        .size(11.0)
                        .color(color),
                );
            }
            for note in &plan.notes {
                ui.label(RichText::new(note).size(11.0).color(theme::text_dim()));
            }
            for (i, step) in plan.build_steps.iter().enumerate() {
                ui.label(
                    RichText::new(format!("Next {}: {step}", i + 1))
                        .size(10.5)
                        .color(theme::text_dim()),
                );
            }
            ui.checkbox(overwrite, "Overwrite existing");
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(plan.is_installable(), egui::Button::new("📥 Install"))
                    .on_disabled_hover_text(
                        "This game needs a package writer Unrealizer doesn't have yet",
                    )
                    .clicked()
                {
                    match install_fn(&inst, *overwrite) {
                        Ok(files) => {
                            let next = if inst.game == Game::Ut2004 {
                                crate::saved::NEXT_INSTALL_UT2004
                            } else {
                                crate::saved::NEXT_INSTALL_UE5
                            };
                            let at = files.first().cloned().unwrap_or_else(|| inst.root.clone());
                            events.push(BuilderEvent::Saved(
                                crate::saved::Saved::new(
                                    format!(
                                        "Installed {} file(s) into {}",
                                        files.len(),
                                        inst.root.display()
                                    ),
                                    at,
                                )
                                .next(next),
                            ))
                        }
                        Err(e) => {
                            events.push(BuilderEvent::Error(format!("Install failed: {e:#}")))
                        }
                    }
                }
                if inst.game == Game::Ut2004 {
                    let uc_ready = plan
                        .files
                        .iter()
                        .filter(|f| f.path.extension().and_then(|e| e.to_str()) == Some("uc"))
                        .all(|f| inst.root.join(&f.path).is_file());
                    let busy = compile_job.is_some();
                    let label = match compile_job.as_ref() {
                        Some(job) => format!("⏳ Compiling {}...", job.package),
                        None => "🔨 Compile (ucc make)".into(),
                    };
                    if ui
                        .add_enabled(
                            plan.is_installable() && uc_ready && !busy,
                            egui::Button::new(label),
                        )
                        .on_hover_text("Compile the installed UnrealScript package via ucc make")
                        .on_disabled_hover_text(if busy {
                            "Compile already running"
                        } else {
                            "Click Install first to write the .uc scripts"
                        })
                        .clicked()
                    {
                        let pkg = sanitize_name(name);
                        let inst_bg = inst.clone();
                        let pkg_bg = pkg.clone();
                        let (tx, rx) = mpsc::channel();
                        std::thread::spawn(move || {
                            let _guard = lock_ut2004_install(&inst_bg.root);
                            let res = ut2004::compile_package(&inst_bg, &pkg_bg)
                                .map_err(|e| format!("{e:#}"));
                            let _ = tx.send(res);
                        });
                        *compile_job = Some(CompileJob { package: pkg, rx });
                        ui.ctx().request_repaint_after(Duration::from_millis(100));
                    }
                }
            });
        });
}

/// Hover text for a source row in the character and weapon builders.
pub(crate) const SOURCE_HINT: &str = "Double-click to make it the base. Right-click for more.";

/// Double-click and right-click on a builder source row.
pub(crate) fn source_menu(
    r: &egui::Response,
    is_base: bool,
    i: usize,
    make_base: &mut Option<usize>,
    remove: &mut Option<usize>,
    (can_undo, can_redo): (bool, bool),
    step: &mut Option<Step>,
) {
    if r.double_clicked() {
        *make_base = Some(i);
    }
    r.context_menu(|ui| {
        if ui
            .add_enabled(!is_base, egui::Button::new("Use as base"))
            .clicked()
        {
            *make_base = Some(i);
        }
        if ui.button("✖ Remove").clicked() {
            *remove = Some(i);
        }
        ui.separator();
        history::menu_items(ui, can_undo, can_redo, step);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsaved_edits_need_a_second_load() {
        let mut u = Unsaved::default();
        u.saved(1);
        assert!(u.may_replace(1, "preset:0"));
        assert!(!u.may_replace(2, "file:/a.json"));
        // Warning for recipe A must not authorize opening recipe B.
        assert!(!u.may_replace(2, "file:/b.json"));
        assert!(u.may_replace(2, "file:/b.json"));
        assert!(!u.may_replace(2, "file:/b.json"));
        // Another edit after the warning asks again.
        assert!(!u.may_replace(3, "file:/b.json"));
    }

    #[cfg(unix)]
    #[test]
    fn known_file_check_returns_read_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir =
            std::env::temp_dir().join(format!("known-file-perm-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("locked.recipe.json");
        std::fs::write(&path, b"keep-me").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
        let res = KnownFile::default().check(&path, b"keep-me");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let err = res.expect_err("unreadable existing file must not pass check");
        assert!(
            !err.to_string().contains("already holds something else"),
            "expected read error, got overwrite prompt: {err}"
        );
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&path).unwrap(), b"keep-me");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn character_export_reserves_fresh_folder_without_overwriting() {
        use unrealizer_core::ir::{closure::CharacterSource, IrCharacter, IrMeshSection, IrVertex};
        let dir = std::env::temp_dir().join(format!("char-export-{}", getrandom::u64().unwrap()));
        let mut ch = IrCharacter::new("Hero");
        ch.mesh.vertices = vec![
            IrVertex::new([0.0, 0.0, 0.0], [0.0, 0.0]),
            IrVertex::new([1.0, 0.0, 0.0], [1.0, 0.0]),
            IrVertex::new([0.0, 1.0, 0.0], [0.0, 1.0]),
        ];
        ch.mesh.indices = vec![0, 1, 2];
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        let closure = CharacterClosure::new(
            CharacterSource::ActorXPsk {
                path: "Hero.psk".into(),
            },
            ch,
        );
        let mut b = CharacterBuilder {
            name: "Hero".into(),
            export_dir: dir.display().to_string(),
            result: Some(closure),
            ..Default::default()
        };
        let first = b.export().unwrap();
        std::fs::write(first.join("Hero.gltf"), b"edited").unwrap();
        let second = b.export().unwrap();
        assert_ne!(first, second);
        assert_eq!(second, dir.join("Hero_1"));
        assert_eq!(std::fs::read(first.join("Hero.gltf")).unwrap(), b"edited");
        assert!(second.join("Hero.gltf").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reserved_windows_character_names_sanitize_payload_files_and_bin_uri() {
        use unrealizer_core::ir::{closure::CharacterSource, IrCharacter, IrMeshSection, IrVertex};
        let dir = std::env::temp_dir().join(format!("char-reserved-{}", getrandom::u64().unwrap()));
        let _ = std::fs::remove_dir_all(&dir);
        for raw in ["CON", "NUL"] {
            let mut ch = IrCharacter::new(raw);
            ch.mesh.vertices = vec![
                IrVertex::new([0.0, 0.0, 0.0], [0.0, 0.0]),
                IrVertex::new([1.0, 0.0, 0.0], [1.0, 0.0]),
                IrVertex::new([0.0, 1.0, 0.0], [0.0, 1.0]),
            ];
            ch.mesh.indices = vec![0, 1, 2];
            ch.mesh.sections.push(IrMeshSection {
                material_index: 0,
                first_index: 0,
                index_count: 3,
            });
            let mut b = CharacterBuilder {
                name: raw.into(),
                export_dir: dir.display().to_string(),
                result: Some(CharacterClosure::new(
                    CharacterSource::ActorXPsk {
                        path: "x.psk".into(),
                    },
                    ch,
                )),
                ..Default::default()
            };
            let out = b.export().unwrap();
            let safe = format!("_{raw}");
            assert_eq!(
                out.file_name().and_then(|s| s.to_str()),
                Some(safe.as_str())
            );
            let gltf_path = out.join(format!("{safe}.gltf"));
            assert!(gltf_path.is_file());
            assert!(out.join(format!("{safe}.bin")).is_file());
            assert!(!out.join(format!("{raw}.gltf")).exists());
            assert!(!out.join(format!("{raw}.bin")).exists());
            let gltf_json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&gltf_path).unwrap()).unwrap();
            assert_eq!(gltf_json["buffers"][0]["uri"], format!("{safe}.bin"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_asks_before_replacing_an_unseen_file() {
        let dir = std::env::temp_dir().join(format!("known-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.json"), dir.join("b.json"));
        let recipe = |name: &str| {
            Ok(serde_json::from_value::<RecipeFile>(serde_json::json!({
                "unrealizer_recipe": 1,
                "kind": "character",
                "recipe": {"name": name},
            }))
            .unwrap())
        };
        let mut known = KnownFile::default();
        // A new file, and our own earlier save, need no question.
        save_recipe(&a, recipe("One"), &mut known).unwrap();
        save_recipe(&a, recipe("Two"), &mut known).unwrap();
        // Another file: refused once, then replaced.
        std::fs::write(&b, "someone else's work").unwrap();
        assert!(save_recipe(&b, recipe("Two"), &mut known).is_err());
        assert_eq!(std::fs::read(&b).unwrap(), b"someone else's work");
        save_recipe(&b, recipe("Two"), &mut known).unwrap();
        // Changed by another program since: asks again.
        std::fs::write(&b, "edited elsewhere").unwrap();
        assert!(save_recipe(&b, recipe("Three"), &mut known).is_err());
        std::fs::write(&b, "edited once more").unwrap();
        assert!(save_recipe(&b, recipe("Three"), &mut known).is_err());
        // The same content is no loss.
        let text = std::fs::read(&a).unwrap();
        KnownFile::default().check(&a, &text).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compile_error_survives_invalidated_character() {
        let (tx, rx) = mpsc::channel();
        tx.send(Err("test error".into())).unwrap();
        let mut b = CharacterBuilder {
            compile_job: Some(CompileJob {
                package: "Hero".into(),
                rx,
            }),
            ..Default::default()
        };
        let mut events = Vec::new();
        let mut out =
            egui::Context::default().run_ui(Default::default(), |ui| events.extend(b.ui(ui, None)));
        out.textures_delta.clear();
        assert!(matches!(events.as_slice(), [BuilderEvent::Error(e)] if e.contains("test error")));
        assert!(b.compile_job.is_none());
    }

    #[test]
    fn export_replaces_payload_without_truncating_previous_copy() {
        let dir = std::env::temp_dir().join(format!("export-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let old = dir.join("previous.bin");
        let dest = dir.join("Hero.bin");
        std::fs::write(&old, b"old").unwrap();
        std::fs::hard_link(&old, &dest).unwrap();
        write_payloads(&dir, [("Hero.bin".into(), b"new".to_vec())]).unwrap();
        assert_eq!(std::fs::read(old).unwrap(), b"old");
        assert_eq!(std::fs::read(dest).unwrap(), b"new");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn install_refuses_busy_ut2004_folder() {
        let root = std::env::temp_dir().join(format!("busy-install-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let install = GameInstall {
            game: Game::Ut2004,
            root: root.clone(),
        };
        let guard = lock_ut2004_install(&root);
        let err = CharacterBuilder::default()
            .install(&install, true)
            .unwrap_err();
        assert!(err.to_string().contains("compile is running"));
        assert!(std::fs::read_dir(&root).unwrap().next().is_none());
        drop(guard);
        assert!(try_install_lock(&install).unwrap().is_some());
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn recipe_games_follow_remaining_sources() {
        use unrealizer_core::ir::{closure::CharacterSource, IrCharacter};
        let root = std::env::temp_dir().join(format!("game-{}", getrandom::u64().unwrap()));
        let mut b = CharacterBuilder {
            installs: Some(vec![GameInstall {
                game: Game::Ut2004,
                root: root.clone(),
            }]),
            ..Default::default()
        };
        b.recipe_meta.games = vec!["ut99".into(), "ut2004".into()];
        b.recipe_meta.author = "Tester".into();
        let closure = CharacterClosure::new(
            CharacterSource::ActorXPsk {
                path: "A.psk".into(),
            },
            IrCharacter::new("A"),
        );
        b.sources.push(Arc::new(Source {
            id: "a".into(),
            label: "A".into(),
            reference: SourceRef {
                package: root.join("Animations/A.ukx"),
                ..Default::default()
            },
            summary: summarize(&closure, &HashMap::new()),
            closure,
        }));
        let file = b.portable_recipe_file().unwrap();
        assert_eq!(file.meta.games, ["ut2004"]);
        assert_eq!(file.meta.author, "Tester");
        // The shown mix can be made from any folder, without looking for games.
        let shown = b.shown_mix().unwrap();
        let recipe = RecipeFile::parse(&shown.json).unwrap().character().unwrap();
        assert_eq!(recipe.sources["a"].package, root.join("Animations/A.ukx"));
        assert_eq!(recipe, b.recipe().unwrap());
    }

    #[test]
    fn relative_recipe_directory_does_not_double_on_reload() {
        let dir = PathBuf::from(format!("jobs-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("A.recipe.json");
        std::fs::write(
            &path,
            r#"{"name":"A","base":"a","sources":{"a":{"package":"A.ukx","skins":["Skin.utx"]}}}"#,
        )
        .unwrap();
        for _ in 0..2 {
            let (text, base) = read_recipe(&path).unwrap();
            let mut file = RecipeFile::parse(&text).unwrap();
            resolve_paths(&mut file, &base, &[]).unwrap();
            let recipe = file.character().unwrap();
            let src = &recipe.sources["a"];
            assert_eq!(src.package, std::path::absolute(dir.join("A.ukx")).unwrap());
            assert_eq!(
                src.skins[0],
                std::path::absolute(dir.join("Skin.utx")).unwrap()
            );
            let saved = RecipeFile::from_character(file.meta, &recipe, &[]).unwrap();
            std::fs::write(&path, serde_json::to_vec(&saved).unwrap()).unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nudge_labels_match_xyz_rotation() {
        for (axis, label) in ROTATION_AXES.iter().enumerate() {
            let mut nudge = PartNudge::default();
            nudge.rotation[axis] = 90.;
            let v = match *label {
                "X" => [1., 0., 0.],
                "Y" => [0., 1., 0.],
                "Z" => [0., 0., 1.],
                _ => panic!("expected an axis label"),
            };
            assert_eq!(nudge.apply_point(v, [0.; 3]), v);
        }
    }

    fn sample() -> Option<PathBuf> {
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "HumanFemaleA.ukx")
    }

    #[test]
    fn builds_a_head_swap_and_exports_it() {
        let Some(sample) = sample() else {
            return;
        };
        let mut b = CharacterBuilder::default();
        b.add_source(&sample, Some("MercFemaleB")).unwrap();
        b.add_source(&sample, Some("EgyptFemaleA")).unwrap();
        b.picks.insert(BodyRegion::Head, 1);
        let recipe = b.recipe().unwrap();
        assert_eq!(recipe.base, "s1");
        assert_eq!(recipe.parts.len(), 1);
        assert_eq!(recipe.parts[0].regions, vec![BodyRegion::Head]);

        let view = b.build().unwrap();
        assert!(
            view.skin.is_some(),
            "mixed character keeps the base animations"
        );
        assert_eq!(
            view.bones.len(),
            b.sources[0].closure.character.skeleton.bone_count()
        );

        let dir = std::env::temp_dir().join(format!("unrealizer-builder-{}", std::process::id()));
        b.export_dir = dir.display().to_string();
        let out = b.export().unwrap();
        assert!(out.join("MyCharacter.gltf").is_file());
        assert!(out.join("MyCharacter.recipe.json").is_file());

        // 3D Print makes the same mix.
        let source = unrealizer_print::Source {
            path: dir.join("shown.recipe.json"),
            ..Default::default()
        };
        std::fs::write(&source.path, b.shown_mix().unwrap().json).unwrap();
        let made = unrealizer_print::stage::to_gltf(&source, &dir.join("work")).unwrap();
        let loaders::LoadedAsset::Mesh(made) = loaders::load_asset(&made, None).unwrap() else {
            panic!("not a model");
        };
        assert_eq!(made.triangle_count(), view.triangle_count());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_brings_back_a_removed_source_and_its_picks() {
        let Some(sample) = sample() else {
            return;
        };
        let mut b = CharacterBuilder::default();
        for a in ["MercFemaleB", "EgyptFemaleA"] {
            b.add_source(&sample, Some(a)).unwrap();
        }
        b.picks.insert(BodyRegion::Head, 1);
        b.history.record(&b.state());
        b.remove_source(1);
        let mut events = Vec::new();
        assert!(b.step(Step::Undo, &mut events));
        assert_eq!(b.sources.len(), 2);
        assert_eq!(b.picks.get(&BodyRegion::Head), Some(&1));
        assert!(b.step(Step::Redo, &mut events));
        assert_eq!(b.sources.len(), 1);
        assert!(b.picks.is_empty());
    }

    #[test]
    fn removing_a_source_reindexes_picks() {
        let Some(sample) = sample() else {
            return;
        };
        let mut b = CharacterBuilder::default();
        for a in ["MercFemaleB", "EgyptFemaleA", "NightFemaleA"] {
            b.add_source(&sample, Some(a)).unwrap();
        }
        b.picks.insert(BodyRegion::Head, 1);
        b.picks.insert(BodyRegion::LeftArm, 2);
        b.base = 2;
        b.remove_source(1);
        assert_eq!(b.base, 1);
        assert_eq!(b.picks.get(&BodyRegion::LeftArm), Some(&1));
        assert!(!b.picks.contains_key(&BodyRegion::Head));
    }

    #[test]
    fn portable_recipe_and_nudges_round_trip_through_builder() {
        let Some(sample) = sample() else {
            return;
        };
        let mut b = CharacterBuilder {
            name: "NudgeDemo".into(),
            ..Default::default()
        };
        b.add_source(&sample, Some("MercFemaleB")).unwrap();
        b.nudges.insert(
            BodyRegion::Head,
            PartNudge {
                offset: [0.0, 0.0, 5.0],
                rotation: [0.0, 15.0, 0.0],
                scale: 1.2,
            },
        );
        let env = b.portable_recipe_file().unwrap();
        let json = serde_json::to_string_pretty(&env).unwrap();

        let mut b2 = CharacterBuilder::default();
        b2.load_recipe_str(&json, Path::new(".")).unwrap();
        assert_eq!(b2.name, "NudgeDemo");
        let n = b2.nudges.get(&BodyRegion::Head).unwrap();
        assert_eq!(n.offset, [0.0, 0.0, 5.0]);
        assert!((n.scale - 1.2).abs() < 1e-6);
    }

    #[test]
    fn failed_open_recipe_file_preserves_save_path() {
        let mut b = CharacterBuilder {
            recipe_path: "/existing/good.recipe.json".into(),
            ..Default::default()
        };
        let mut events = Vec::new();
        b.open_recipe_file(Path::new("/nonexistent/bad.recipe.json"), &mut events);
        assert_eq!(b.recipe_path, "/existing/good.recipe.json");
        assert_eq!(b.recipe_path(), "/existing/good.recipe.json");
        assert!(events.iter().any(|e| matches!(e, BuilderEvent::Error(_))));

        let dir = std::env::temp_dir().join(format!(
            "unrealizer-builder-bad-recipe-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("broken.recipe.json");
        std::fs::write(&bad, "{ not valid json").unwrap();
        events.clear();
        b.open_recipe_file(&bad, &mut events);
        assert_eq!(b.recipe_path, "/existing/good.recipe.json");
        assert!(events.iter().any(|e| matches!(e, BuilderEvent::Error(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_recipe_preserves_meta_and_clears_history() {
        let Some(sample) = sample() else {
            return;
        };
        let mut b = CharacterBuilder {
            name: "CyberMerc".into(),
            recipe_meta: RecipeMeta {
                title: "Cyber Merc".into(),
                author: "Jared".into(),
                description: "Custom mashup".into(),
                games: vec!["ut2004".into()],
                tags: vec!["cyber".into(), "merc".into()],
                license: "CC0-1.0".into(),
                preview: Some(PathBuf::from("preview.png")),
            },
            ..Default::default()
        };
        b.add_source(&sample, Some("MercFemaleB")).unwrap();
        let env = b.portable_recipe_file().unwrap();
        let json = serde_json::to_string_pretty(&env).unwrap();

        let mut b2 = CharacterBuilder {
            name: "OldProject".into(),
            ..Default::default()
        };
        b2.history.record(&b2.state());
        b2.name = "OldProjectEdited".into();
        b2.history.record(&b2.state());
        assert!(b2.can_undo());

        b2.load_recipe_str(&json, Path::new(".")).unwrap();
        assert!(!b2.can_undo());
        assert!(!b2.can_redo());

        let saved = b2.portable_recipe_file().unwrap();
        assert_eq!(saved.meta.title, "Cyber Merc");
        assert_eq!(saved.meta.author, "Jared");
        assert_eq!(saved.meta.description, "Custom mashup");
        assert_eq!(saved.meta.tags, vec!["cyber", "merc"]);
        assert_eq!(saved.meta.license, "CC0-1.0");
        assert_eq!(saved.meta.preview, Some(PathBuf::from("preview.png")));
    }

    #[test]
    fn ut2004_install_refuses_unowned_package() {
        let Some(sample) = sample() else {
            return;
        };
        let dir =
            std::env::temp_dir().join(format!("unrealizer-builder-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("System")).unwrap();
        std::fs::write(dir.join("System/ForeignMod.u"), b"not ours").unwrap();

        let mut b = CharacterBuilder {
            name: "ForeignMod".into(),
            ..Default::default()
        };
        b.add_source(&sample, Some("MercFemaleB")).unwrap();
        b.build().unwrap();

        let inst = GameInstall {
            game: Game::Ut2004,
            root: dir.clone(),
        };
        let err = b.install(&inst, false).unwrap_err();
        assert!(
            err.to_string().contains("not generated by Unrealizer")
                || err.to_string().contains("no Unrealizer-generated"),
            "unexpected error: {err:#}"
        );
        assert!(!dir.join("ForeignMod/Classes/ForeignMod.uc").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_preset_clears_recipe_save_path() {
        let Some(sample) = sample() else {
            return;
        };
        let mut src = CharacterBuilder {
            name: "PresetDemo".into(),
            ..Default::default()
        };
        src.add_source(&sample, Some("MercFemaleB")).unwrap();
        let json = serde_json::to_string_pretty(&src.portable_recipe_file().unwrap()).unwrap();

        let mut b = CharacterBuilder {
            recipe_path: "/existing/previous.recipe.json".into(),
            recipe_input: "/existing/previous.recipe.json".into(),
            ..Default::default()
        };
        let mut events = Vec::new();
        assert!(b.load_preset(&json, &mut events));
        assert!(b.recipe_path.is_empty());
        assert!(b.recipe_input.is_empty());
    }
}
