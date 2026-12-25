// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Weapon Builder: the weapon part mixer (`unrealizer_core::mixer::weapon`)
//! as a panel.
//!
//! Add weapons from the Content Browser (meshes or script classes) or pick a
//! built-in showcase preset, swap or nudge parts live, attach projectiles and
//! fire-mode tweaks, preview in 3D, copy/save portable `.recipe.json`, and
//! export the weapon folder.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{self, RichText};
use glam::{Mat4, Vec3};
use unrealizer_core::games::{
    apply_install, plan_weapon_install, sanitize_name, ut2004, Game, GameInstall, InstallPlan,
};
use unrealizer_core::mixer::weapon::{
    analyze, load_projectile, load_weapon, mix_weapon, weapon_payloads, FireModePick,
    LoadedProjectile, LoadedWeapon, MixedFireMode, MixedWeapon, ProjectileRef, WeaponAnalysis,
    WeaponPart, WeaponPartPick, WeaponRecipe, WeaponSourceRef, WeaponView,
};
use unrealizer_core::mixer::PartNudge;
use unrealizer_core::package::Package;
use unrealizer_core::recipe_file::{resolve_paths, RecipeFile, RecipeMeta};

use crate::builder::{
    detect_viewer_installs, file_stem_label, install_panel_ui, nudge_editor_ui, recipe_toolbar_ui,
    BuilderEvent, CompileJob, RecipeBarAction, ShownMix, LIVE_DEBOUNCE,
};
use crate::builder::{save_recipe, KnownFile, Unsaved};
use crate::history::{self, History, Step};
use crate::loaders::{self, PackageEntry};
use crate::presets;
use crate::theme;

struct Source {
    id: String,
    label: String,
    reference: WeaponSourceRef,
    weapon: LoadedWeapon,
    analysis: WeaponAnalysis,
}

struct Projectile {
    id: String,
    label: String,
    reference: ProjectileRef,
    loaded: LoadedProjectile,
}

/// Who supplies a part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Source(usize),
    Removed,
}

#[derive(Clone, PartialEq)]
struct FireRow {
    mode: String,
    /// Index into `projectiles`; `None` = the base weapon's own.
    projectile: Option<usize>,
    overrides: BTreeMap<String, f32>,
}

/// Fire-mode numbers the panel lets you override.
const TUNABLE: [(&str, &str, f32); 5] = [
    ("speed", "Speed", 1000.0),
    ("damage", "Damage", 50.0),
    ("damage_radius", "Damage radius", 100.0),
    ("lifespan", "Lifespan", 5.0),
    ("fire_rate", "Fire interval", 0.5),
];

/// What Undo and Redo bring back in the Weapon Builder.
#[derive(Clone)]
struct WeaponState {
    name: String,
    sources: Vec<Arc<Source>>,
    base: usize,
    picks: BTreeMap<WeaponPart, Choice>,
    nudges: BTreeMap<WeaponPart, PartNudge>,
    projectiles: Vec<Arc<Projectile>>,
    fire: Vec<FireRow>,
}

fn same_arcs<T>(a: &[Arc<T>], b: &[Arc<T>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| Arc::ptr_eq(x, y))
}

impl PartialEq for WeaponState {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.base == other.base
            && self.picks == other.picks
            && self.nudges == other.nudges
            && self.fire == other.fire
            && same_arcs(&self.sources, &other.sources)
            && same_arcs(&self.projectiles, &other.projectiles)
    }
}

pub struct WeaponBuilder {
    name: String,
    recipe_meta: RecipeMeta,
    sources: Vec<Arc<Source>>,
    base: usize,
    /// Part -> choice; absent = base.
    picks: BTreeMap<WeaponPart, Choice>,
    /// Optional per-part spatial adjustments (`offset`, `rotation`, `scale`).
    nudges: BTreeMap<WeaponPart, PartNudge>,
    active_nudge: Option<WeaponPart>,
    projectiles: Vec<Arc<Projectile>>,
    fire: Vec<FireRow>,
    source_view: WeaponView,
    class_input: String,
    projectile_class_input: String,
    preset_pick: usize,
    /// Confirmed save destination for the currently loaded/saved recipe.
    recipe_path: String,
    unsaved: Unsaved<WeaponState>,
    known_file: KnownFile,
    /// Editable path input shown in the Presets & Recipes toolbar.
    recipe_input: String,
    live_preview: bool,
    has_built: bool,
    live_dirty_since: Option<Instant>,
    installs: Option<Vec<GameInstall>>,
    install_pick: Option<usize>,
    extra_install: String,
    overwrite_install: bool,
    compile_job: Option<CompileJob>,
    result: Option<MixedWeapon>,
    export_dir: String,
    picker: crate::file_dialog::InlinePicker,
    history: History<WeaponState>,
    /// Undo or Redo picked from a right-click menu this frame.
    pending_step: Option<Step>,
}

impl Default for WeaponBuilder {
    fn default() -> Self {
        let out = crate::prefs::user_output_dir("mixes");
        let recipe = out.join("MyWeapon.recipe.json");
        WeaponBuilder {
            name: "MyWeapon".into(),
            recipe_meta: RecipeMeta::default(),
            sources: Vec::new(),
            base: 0,
            picks: BTreeMap::new(),
            nudges: BTreeMap::new(),
            active_nudge: None,
            projectiles: Vec::new(),
            fire: vec![
                FireRow {
                    mode: "primary".into(),
                    projectile: None,
                    overrides: BTreeMap::new(),
                },
                FireRow {
                    mode: "alt".into(),
                    projectile: None,
                    overrides: BTreeMap::new(),
                },
            ],
            source_view: WeaponView::FirstPerson,
            class_input: String::new(),
            projectile_class_input: String::new(),
            preset_pick: 0,
            recipe_path: recipe.display().to_string(),
            unsaved: Unsaved::default(),
            known_file: KnownFile::default(),
            recipe_input: recipe.display().to_string(),
            live_preview: true,
            has_built: false,
            live_dirty_since: None,
            installs: None,
            install_pick: None,
            extra_install: String::new(),
            overwrite_install: false,
            compile_job: None,
            result: None,
            export_dir: out.display().to_string(),
            picker: crate::file_dialog::InlinePicker::default(),
            history: History::default(),
            pending_step: None,
        }
    }
}

fn skins_for(path: &Path) -> Vec<PathBuf> {
    Package::open(path)
        .map(|(pkg, _)| loaders::imported_texture_packages(path, &pkg))
        .unwrap_or_default()
}

fn view_label(view: WeaponView) -> &'static str {
    match view {
        WeaponView::FirstPerson => "1st person",
        WeaponView::ThirdPerson => "3rd person",
        WeaponView::Pickup => "Pickup",
    }
}

type SelectionTarget<'a> = (Option<(&'a Path, Option<&'a str>, Option<&'a str>)>, String);
type GroupedWeaponNudges =
    BTreeMap<(usize, ([u32; 3], [u32; 3], u32)), (PartNudge, Vec<WeaponPart>)>;

/// Resolve Content Browser selection to `(path, asset, class, button_label)`,
/// routing `Class` entries to `class` instead of `asset`.
fn selection_target<'a>(
    selection: Option<(&'a Path, Option<&'a PackageEntry>)>,
    suffix: &str,
) -> SelectionTarget<'a> {
    match selection {
        Some((path, Some(entry))) if entry.class.eq_ignore_ascii_case("Class") => (
            Some((path, None, Some(entry.name.as_str()))),
            format!("➕ Add class {}{suffix}", entry.name),
        ),
        Some((path, Some(entry))) => (
            Some((path, Some(entry.name.as_str()), None)),
            format!("➕ Add model {}{suffix}", entry.name),
        ),
        _ => (None, format!("➕ Add selected model or class{suffix}")),
    }
}

fn build_weapon_part_picks(
    base: usize,
    sources: &[Arc<Source>],
    picks: &BTreeMap<WeaponPart, Choice>,
    nudges: &BTreeMap<WeaponPart, PartNudge>,
) -> (Vec<WeaponPartPick>, Vec<WeaponPart>) {
    let mut grouped: GroupedWeaponNudges = BTreeMap::new();
    let mut remove = Vec::new();
    for part in WeaponPart::ALL {
        let choice = picks.get(&part).copied().unwrap_or(Choice::Source(base));
        match choice {
            Choice::Removed => remove.push(part),
            Choice::Source(s) if s < sources.len() => {
                let nudge = nudges.get(&part).copied().unwrap_or_default();
                if s == base && nudge.is_identity() {
                    continue;
                }
                let key = (s, nudge.key());
                grouped
                    .entry(key)
                    .or_insert_with(|| (nudge, Vec::new()))
                    .1
                    .push(part);
            }
            Choice::Source(_) => {}
        }
    }
    let parts = grouped
        .into_iter()
        .map(|((s, _), (nudge, parts))| WeaponPartPick {
            source: sources[s].id.clone(),
            parts,
            scale: nudge.scale,
            offset: nudge.offset,
            rotation: nudge.rotation,
        })
        .collect();
    (parts, remove)
}

impl WeaponBuilder {
    fn ensure_installs(&mut self) -> Vec<GameInstall> {
        self.installs
            .get_or_insert_with(detect_viewer_installs)
            .clone()
    }

    fn next_source_id(&self) -> String {
        let mut n = self.sources.len() + 1;
        loop {
            let id = format!("w{n}");
            if !self.sources.iter().any(|s| s.id == id) {
                return id;
            }
            n += 1;
        }
    }

    fn next_projectile_id(&self) -> String {
        let mut n = self.projectiles.len() + 1;
        loop {
            let id = format!("p{n}");
            if !self.projectiles.iter().any(|p| p.id == id) {
                return id;
            }
            n += 1;
        }
    }

    /// Add a weapon: a mesh `asset`, or a script `class` (UE1/UE2 classes
    /// name their meshes; UE3 needs the asset).
    pub fn add_source(
        &mut self,
        path: &Path,
        asset: Option<&str>,
        class: Option<&str>,
    ) -> anyhow::Result<String> {
        self.add_source_with_view(path, asset, class, self.source_view)
    }

    pub fn add_source_with_view(
        &mut self,
        path: &Path,
        asset: Option<&str>,
        class: Option<&str>,
        view: WeaponView,
    ) -> anyhow::Result<String> {
        let reference = WeaponSourceRef {
            package: path.to_path_buf(),
            asset: asset.map(String::from),
            class: class.map(String::from),
            view,
            skins: skins_for(path),
            ..Default::default()
        };
        let id = self.next_source_id();
        let src = Self::load_source_entry(id, reference)?;
        let note = format!(
            "Added weapon {}: {} part(s), muzzle from {}",
            src.label,
            src.analysis.part_triangles.len(),
            src.analysis.muzzle_from
        );
        self.sources.push(Arc::new(src));
        self.result = None;
        Ok(note)
    }

    fn load_source_entry(id: String, reference: WeaponSourceRef) -> anyhow::Result<Source> {
        let weapon = load_weapon(&id, &reference).map_err(|e| {
            anyhow::anyhow!(
                "failed to load weapon `{id}` from {}: {e:#}",
                reference.package.display()
            )
        })?;
        let analysis = analyze(&weapon.closure, &reference);
        let label = file_stem_label(&weapon.closure.character.name, &reference.package);
        Ok(Source {
            id,
            label,
            reference,
            weapon,
            analysis,
        })
    }

    /// Add a Content Browser pick ("Use in Weapon Builder"), unless it is
    /// already a weapon source.
    pub fn add_from_browser(
        &mut self,
        path: &Path,
        entry: Option<&PackageEntry>,
    ) -> anyhow::Result<String> {
        let (Some((path, asset, class)), _) = selection_target(Some((path, entry)), "") else {
            anyhow::bail!("pick a weapon mesh or Class in the Content Browser first");
        };
        if let Some(s) = self.sources.iter().find(|s| {
            s.reference.package == path
                && s.reference.asset.as_deref() == asset
                && s.reference.class.as_deref() == class
        }) {
            return Ok(format!("{} is already a weapon source", s.label));
        }
        self.add_source(path, asset, class)
    }

    /// Add a projectile from a class or a mesh.
    pub fn add_projectile(
        &mut self,
        path: &Path,
        asset: Option<&str>,
        class: Option<&str>,
    ) -> anyhow::Result<String> {
        let reference = ProjectileRef {
            package: path.to_path_buf(),
            asset: asset.map(String::from),
            class: class.map(String::from),
            skins: skins_for(path),
        };
        let id = self.next_projectile_id();
        let proj = Self::load_projectile_entry(id, reference)?;
        let note = match &proj.loaded.mesh_note {
            Some(n) => format!("Added projectile {} ({n})", proj.label),
            None => format!("Added projectile {}", proj.label),
        };
        self.projectiles.push(Arc::new(proj));
        self.result = None;
        Ok(note)
    }

    fn load_projectile_entry(id: String, reference: ProjectileRef) -> anyhow::Result<Projectile> {
        let loaded = load_projectile(&id, &reference).map_err(|e| {
            anyhow::anyhow!(
                "failed to load projectile `{id}` from {}: {e:#}",
                reference.package.display()
            )
        })?;
        let label = reference
            .class
            .as_deref()
            .or(reference.asset.as_deref())
            .map(String::from)
            .unwrap_or_else(|| id.clone());
        Ok(Projectile {
            id,
            label,
            reference,
            loaded,
        })
    }

    pub fn remove_source(&mut self, i: usize) {
        if i >= self.sources.len() {
            return;
        }
        self.sources.remove(i);
        self.picks.retain(|_, c| *c != Choice::Source(i));
        for c in self.picks.values_mut() {
            if let Choice::Source(s) = c {
                if *s > i {
                    *s -= 1;
                }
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

    pub fn remove_projectile(&mut self, i: usize) {
        if i >= self.projectiles.len() {
            return;
        }
        self.projectiles.remove(i);
        for row in &mut self.fire {
            row.projectile = match row.projectile {
                Some(p) if p == i => None,
                Some(p) if p > i => Some(p - 1),
                p => p,
            };
        }
        self.result = None;
        if self.sources.is_empty() {
            self.has_built = false;
            self.live_dirty_since = None;
        }
    }

    pub(crate) fn recipe(&self) -> Option<WeaponRecipe> {
        let base = self.sources.get(self.base)?;
        let (parts, remove) =
            build_weapon_part_picks(self.base, &self.sources, &self.picks, &self.nudges);
        Some(WeaponRecipe {
            name: self.name.clone(),
            base: base.id.clone(),
            parts,
            remove,
            fire_modes: self
                .fire
                .iter()
                .filter(|r| r.projectile.is_some() || !r.overrides.is_empty())
                .map(|r| FireModePick {
                    mode: r.mode.clone(),
                    projectile: r
                        .projectile
                        .and_then(|p| self.projectiles.get(p))
                        .map(|p| p.id.clone()),
                    overrides: r.overrides.clone(),
                })
                .collect(),
            sources: self
                .sources
                .iter()
                .map(|s| (s.id.clone(), s.reference.clone()))
                .collect(),
            projectiles: self
                .projectiles
                .iter()
                .map(|p| (p.id.clone(), p.reference.clone()))
                .collect(),
        })
    }

    fn shown_mix(&self) -> Option<ShownMix> {
        let file = RecipeFile::from_weapon(RecipeMeta::default(), &self.recipe()?, &[]);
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
            .ok_or_else(|| anyhow::anyhow!("add a weapon first"))?;
        let installs = self.ensure_installs();
        let mut meta = self.recipe_meta.clone();
        meta.games.clear();
        if meta.title.trim().is_empty() {
            meta.title = recipe.name.clone();
        }
        Ok(RecipeFile::from_weapon(meta, &recipe, &installs)?)
    }

    /// Load a JSON weapon recipe string (bare `WeaponRecipe` or `RecipeFile`).
    pub fn load_recipe_str(&mut self, text: &str, recipe_dir: &Path) -> anyhow::Result<String> {
        let mut file = RecipeFile::parse(text)?;
        let installs = self.ensure_installs();
        resolve_paths(&mut file, recipe_dir, &installs)?;
        let recipe = file.weapon()?;

        let mut loaded_sources = Vec::with_capacity(recipe.sources.len());
        let mut src_by_id = HashMap::new();
        for (id, reference) in recipe.sources {
            let idx = loaded_sources.len();
            loaded_sources.push(Arc::new(Self::load_source_entry(id.clone(), reference)?));
            src_by_id.insert(id, idx);
        }
        let base = *src_by_id
            .get(&recipe.base)
            .ok_or_else(|| anyhow::anyhow!("recipe base `{}` not in sources", recipe.base))?;

        let mut loaded_projectiles = Vec::with_capacity(recipe.projectiles.len());
        let mut proj_by_id = HashMap::new();
        for (id, reference) in recipe.projectiles {
            let idx = loaded_projectiles.len();
            loaded_projectiles.push(Arc::new(Self::load_projectile_entry(
                id.clone(),
                reference,
            )?));
            proj_by_id.insert(id, idx);
        }

        let mut picks = BTreeMap::new();
        let mut nudges = BTreeMap::new();
        for pick in &recipe.parts {
            let src_idx = *src_by_id
                .get(&pick.source)
                .ok_or_else(|| anyhow::anyhow!("part source `{}` not in sources", pick.source))?;
            let nudge = pick.nudge();
            for &part in &pick.parts {
                if src_idx != base {
                    picks.insert(part, Choice::Source(src_idx));
                } else {
                    picks.remove(&part);
                }
                if nudge.is_identity() {
                    nudges.remove(&part);
                } else {
                    nudges.insert(part, nudge);
                }
            }
        }
        for part in &recipe.remove {
            picks.insert(*part, Choice::Removed);
            nudges.remove(part);
        }

        let mut fire = vec![
            FireRow {
                mode: "primary".into(),
                projectile: None,
                overrides: BTreeMap::new(),
            },
            FireRow {
                mode: "alt".into(),
                projectile: None,
                overrides: BTreeMap::new(),
            },
        ];
        for fm in &recipe.fire_modes {
            let proj_idx = match &fm.projectile {
                Some(id) => Some(*proj_by_id.get(id).ok_or_else(|| {
                    anyhow::anyhow!(
                        "fire mode `{}` references unknown projectile `{id}`",
                        fm.mode
                    )
                })?),
                None => None,
            };
            if let Some(row) = fire.iter_mut().find(|r| r.mode == fm.mode) {
                row.projectile = proj_idx;
                row.overrides = fm.overrides.clone();
            } else {
                fire.push(FireRow {
                    mode: fm.mode.clone(),
                    projectile: proj_idx,
                    overrides: fm.overrides.clone(),
                });
            }
        }

        let title = if file.meta.title.trim().is_empty() {
            recipe.name.clone()
        } else {
            file.meta.title.clone()
        };
        self.name = recipe.name;
        self.recipe_meta = file.meta;
        self.sources = loaded_sources;
        self.base = base;
        self.picks = picks;
        self.nudges = nudges;
        self.active_nudge = None;
        self.projectiles = loaded_projectiles;
        self.fire = fire;
        self.result = None;
        self.has_built = false;
        self.live_dirty_since = None;
        self.history.clear();
        self.unsaved.saved(self.state());
        Ok(format!(
            "Loaded weapon recipe {title} ({} source(s))",
            self.sources.len()
        ))
    }

    pub fn can_undo(&self) -> bool {
        self.history.can_undo(&self.state())
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    fn state(&self) -> WeaponState {
        WeaponState {
            name: self.name.clone(),
            sources: self.sources.clone(),
            base: self.base,
            picks: self.picks.clone(),
            nudges: self.nudges.clone(),
            projectiles: self.projectiles.clone(),
            fire: self.fire.clone(),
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
        self.projectiles = s.projectiles;
        self.fire = s.fire;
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
        match crate::builder::read_recipe(path) {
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

    fn loaded(
        &self,
    ) -> (
        HashMap<String, LoadedWeapon>,
        HashMap<String, LoadedProjectile>,
    ) {
        (
            self.sources
                .iter()
                .map(|s| (s.id.clone(), s.weapon.clone()))
                .collect(),
            self.projectiles
                .iter()
                .map(|p| (p.id.clone(), p.loaded.clone()))
                .collect(),
        )
    }

    /// Build the weapon; returns the weapon view plus the primary fire's
    /// projectile placed at the muzzle.
    fn build(&mut self) -> anyhow::Result<Vec<(crate::scene::ViewMesh, Mat4)>> {
        let recipe = self
            .recipe()
            .ok_or_else(|| anyhow::anyhow!("add a weapon first"))?;
        let (sources, projectiles) = self.loaded();
        let weapon = mix_weapon(&recipe, &sources, &projectiles)?;
        let mut view = loaders::view_closure(&weapon.closure, "Weapon Builder");
        view.name = self.name.clone();
        let mut out = vec![(view, Mat4::IDENTITY)];
        let muzzle = weapon.sockets.iter().find(|s| s.name == "Muzzle");
        let shot = primary_projectile(&weapon.fire_modes)
            .and_then(|id| projectiles.get(id)?.mesh.as_ref());
        if let (Some(m), Some(p)) = (muzzle, shot) {
            let size = weapon_length(&weapon) * 0.15 / mesh_length(p).max(1e-3);
            let at = Vec3::from(m.position) + Vec3::from(m.forward) * mesh_length(p) * size;
            let mut pv = loaders::view_closure(p, "Projectile");
            pv.name = format!("{} (projectile)", p.character.name);
            out.push((
                pv,
                Mat4::from_scale_rotation_translation(Vec3::splat(size), glam::Quat::IDENTITY, at),
            ));
        }
        self.result = Some(weapon);
        self.has_built = true;
        Ok(out)
    }

    fn emit_build(&mut self, keep_camera: bool, events: &mut Vec<BuilderEvent>) {
        match self.build() {
            Ok(models) => {
                if !keep_camera {
                    let notes = self
                        .result
                        .as_ref()
                        .map_or(0, |r| r.closure.report.decisions.len());
                    let (view, _) = &models[0];
                    events.push(BuilderEvent::Info(format!(
                        "Built {}: {} verts, {} tris ({notes} report notes)",
                        view.name,
                        view.positions.len(),
                        view.triangle_count()
                    )));
                }
                events.push(BuilderEvent::ShowMany {
                    models,
                    keep_camera,
                    mix: self.shown_mix(),
                });
            }
            Err(e) => events.push(BuilderEvent::Error(format!("Build failed: {e:#}"))),
        }
    }

    fn payloads(&mut self) -> anyhow::Result<Vec<(PathBuf, Vec<u8>)>> {
        let portable = self.portable_recipe_file()?;
        let recipe = self
            .recipe()
            .ok_or_else(|| anyhow::anyhow!("add a weapon first"))?;
        let weapon = self
            .result
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("build first"))?;
        let (_, projectiles) = self.loaded();
        let mut files = weapon_payloads(&recipe, weapon, &projectiles)?;
        let sidecar = PathBuf::from(format!(
            "{}.recipe.json",
            unrealizer_core::export::gltf::sanitize_file_stem(
                &sanitize_name(&weapon.name),
                "weapon",
            )
        ));
        let (_, bytes) = files
            .iter_mut()
            .find(|(path, _)| *path == sidecar)
            .ok_or_else(|| anyhow::anyhow!("missing weapon recipe"))?;
        *bytes = serde_json::to_vec_pretty(&portable)?;
        Ok(files)
    }

    fn export(&mut self) -> anyhow::Result<PathBuf> {
        let stem =
            unrealizer_core::export::gltf::sanitize_file_stem(&sanitize_name(&self.name), "weapon");
        let dir = crate::export::reserve_export_folder(Path::new(self.export_dir.trim()), &stem)?;
        crate::builder::write_payloads(&dir, self.payloads()?)?;
        Ok(dir)
    }

    fn plan(&self, install: &GameInstall) -> InstallPlan {
        plan_weapon_install(install, &sanitize_name(&self.name))
    }

    fn install(&mut self, install: &GameInstall, overwrite: bool) -> anyhow::Result<Vec<PathBuf>> {
        let _guard = crate::builder::try_install_lock(install)?;
        let plan = self.plan(install);
        let name = sanitize_name(&self.name);
        let payloads: HashMap<PathBuf, Vec<u8>> = match install.game {
            Game::Ut2004 => {
                unrealizer_core::script::compile::check_package_owner(&install.root, &name)
                    .map_err(anyhow::Error::msg)?;
                let weapon = self
                    .result
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("build first"))?;
                ut2004::weapon_files(weapon, &name)?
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
        crate::builder::poll_compile_job(ui, &mut self.compile_job, &mut events);
        let mut live_changed = false;
        let ctx = ui.ctx().clone();
        let now = self.state();
        let clicked = history::buttons(ui, self.history.can_undo(&now), self.history.can_redo());
        if let Some(s) = history::shortcut(&ctx).or(clicked) {
            self.step(s, &mut events);
        }
        ui.label(
            RichText::new("Mix parts of any loaded weapons and give each fire mode any projectile. The base supplies the animations.")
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

        let presets = presets::weapon_presets();
        let can_save = !self.sources.is_empty();
        if let Some(action) = recipe_toolbar_ui(
            ui,
            "weapon_builder",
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
                    if self.may_replace(&crate::builder::path_target_key(&path), &mut events)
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
                                "Copied portable weapon recipe JSON to clipboard".into(),
                            ));
                        }
                        Err(e) => events.push(BuilderEvent::Error(format!("Copy failed: {e}"))),
                    },
                    Err(e) => events.push(BuilderEvent::Error(format!("Copy failed: {e:#}"))),
                },
            }
        }

        live_changed |= self.sources_ui(ui, selection, &mut events);
        if !self.sources.is_empty() {
            live_changed |= self.parts_ui(ui);
        }
        live_changed |= self.projectiles_ui(ui, selection, &mut events);
        if !self.sources.is_empty() {
            live_changed |= self.fire_ui(ui);
            ui.add_space(4.0);
            // Wraps so "Live preview" moves under the button in a narrow panel.
            ui.horizontal_wrapped(|ui| {
                let build =
                    egui::Button::new(RichText::new("🔨 Build weapon").color(theme::text_bright()))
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
        if self.result.is_some() {
            self.result_ui(ui, &mut events);
        }
        if let Some(s) = self.pending_step.take() {
            self.step(s, &mut events);
        }
        if history::settled(&ctx) {
            self.history.record(&self.state());
        }
        events
    }

    fn sources_ui(
        &mut self,
        ui: &mut egui::Ui,
        selection: Option<(&Path, Option<&PackageEntry>)>,
        events: &mut Vec<BuilderEvent>,
    ) -> bool {
        let mut changed = false;
        egui::CollapsingHeader::new(format!("Weapons ({})", self.sources.len()))
            .default_open(true)
            .show(ui, |ui| {
                // Wraps instead of widening the panel on small windows.
                ui.horizontal_wrapped(|ui| {
                    let (target, label) = selection_target(selection, "");
                    if ui
                        .add_enabled(target.is_some(), egui::Button::new(label))
                        .on_disabled_hover_text(
                            "Pick a weapon model or class in the Content Browser first",
                        )
                        .clicked()
                    {
                        if let Some((path, asset, class)) = target {
                            let path = path.to_path_buf();
                            let asset = asset.map(str::to_string);
                            let class = class.map(str::to_string);
                            match self.add_source(&path, asset.as_deref(), class.as_deref()) {
                                Ok(note) => events.push(BuilderEvent::Info(note)),
                                Err(e) => events
                                    .push(BuilderEvent::Error(format!("Weapon Builder: {e:#}"))),
                            }
                        }
                    }
                    let combo = egui::ComboBox::from_id_salt("weapon_source_view")
                        .selected_text(view_label(self.source_view))
                        .width(88.0)
                        .show_ui(ui, |ui| {
                            for v in [
                                WeaponView::FirstPerson,
                                WeaponView::ThirdPerson,
                                WeaponView::Pickup,
                            ] {
                                ui.selectable_value(&mut self.source_view, v, view_label(v));
                            }
                        });
                    crate::viewport::name_combo(&combo.response, "Weapon view");
                });
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.class_input)
                            .hint_text("Weapon class, e.g. RocketLauncher")
                            .desired_width((ui.available_width() - 80.0).clamp(80.0, 200.0)),
                    );
                    crate::viewport::name_widget(&r, egui::Role::TextInput, "Weapon class");
                    let can = selection.is_some() && !self.class_input.trim().is_empty();
                    if ui
                        .add_enabled(can, egui::Button::new("Add class"))
                        .on_disabled_hover_text(
                            "Select the script package (.u) and type a weapon class",
                        )
                        .clicked()
                    {
                        if let Some((path, _)) = selection {
                            let class = self.class_input.trim().to_string();
                            match self.add_source(path, None, Some(&class)) {
                                Ok(note) => events.push(BuilderEvent::Info(note)),
                                Err(e) => events
                                    .push(BuilderEvent::Error(format!("Weapon Builder: {e:#}"))),
                            }
                        }
                    }
                });
                let mut make_base: Option<usize> = None;
                let mut remove = None;
                let undo_state = (
                    self.history.can_undo(&self.state()),
                    self.history.can_redo(),
                );
                // Size rows to what is visible, in case anything above made
                // this ui wider than the panel.
                let row_w = (ui.clip_rect().right() - ui.cursor().left())
                    .min(ui.available_width())
                    .max(120.0);
                for (i, s) in self.sources.iter().enumerate() {
                    ui.set_max_width(row_w);
                    ui.horizontal(|ui| {
                        let r = ui
                            .radio_value(&mut self.base, i, "")
                            .on_hover_text("Use as base (animations, unpicked parts)");
                        crate::viewport::name_widget(
                            &r,
                            egui::Role::RadioButton,
                            &format!("Use {} as base", s.label),
                        );
                        if r.changed() {
                            changed = true;
                        }
                        // ✖ and badge first from the right; the name truncates in
                        // what's left so the row never runs past the panel.
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                            if s.analysis.vertex_animated {
                                theme::badge(ui, "vertex", theme::text_dim())
                                    .on_hover_text("UE1 vertex animation");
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
                                        .on_hover_text(format!(
                                            "{}\nforward {}, up {}, muzzle from {}\n{}",
                                            s.label,
                                            s.analysis.frame.forward.label(),
                                            s.analysis.frame.up.label(),
                                            s.analysis.muzzle_from,
                                            crate::builder::SOURCE_HINT
                                        ));
                                    crate::builder::source_menu(
                                        &r,
                                        i == self.base,
                                        i,
                                        &mut make_base,
                                        &mut remove,
                                        undo_state,
                                        &mut self.pending_step,
                                    );
                                },
                            );
                        });
                    });
                }
                if let Some(i) = make_base {
                    if self.base != i {
                        self.base = i;
                        changed = true;
                    }
                }
                if let Some(i) = remove {
                    self.remove_source(i);
                    changed = true;
                }
            });
        changed
    }

    fn parts_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        egui::CollapsingHeader::new("Parts")
            .default_open(true)
            .show(ui, |ui| {
                // Combos shrink with the panel so ⚙ stays in view; 118 covers the
                // widest label ("Magazine"), ⚙ and spacing.
                let combo_w = (ui.available_width() - 118.0).clamp(56.0, 142.0);
                egui::Grid::new("weapon_parts")
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        for part in WeaponPart::ALL {
                            ui.label(part.label());
                            let current = self
                                .picks
                                .get(&part)
                                .copied()
                                .unwrap_or(Choice::Source(self.base));
                            let mut chosen = current;
                            let text = match current {
                                Choice::Removed => "(none)".to_string(),
                                Choice::Source(i) => {
                                    self.sources.get(i).map_or(String::new(), |s| {
                                        s.weapon.closure.character.name.clone()
                                    })
                                }
                            };
                            let combo = egui::ComboBox::from_id_salt(("wpart", part as u8))
                                .selected_text(text)
                                .width(combo_w)
                                .truncate()
                                .show_ui(ui, |ui| {
                                    for (i, s) in self.sources.iter().enumerate() {
                                        let tris = s
                                            .analysis
                                            .part_triangles
                                            .get(&part)
                                            .copied()
                                            .unwrap_or(0);
                                        ui.selectable_value(
                                            &mut chosen,
                                            Choice::Source(i),
                                            format!(
                                                "{} · {tris} tris",
                                                s.weapon.closure.character.name
                                            ),
                                        );
                                    }
                                    ui.selectable_value(&mut chosen, Choice::Removed, "(none)");
                                });
                            crate::viewport::name_combo(&combo.response, part.label());
                            if chosen != current {
                                self.picks.insert(part, chosen);
                                changed = true;
                            }
                            let is_nudged =
                                self.nudges.get(&part).is_some_and(|n| !n.is_identity());
                            let active = self.active_nudge == Some(part);
                            let btn_text = if is_nudged { "⚙*" } else { "⚙" };
                            if ui
                                .add_enabled(
                                    chosen != Choice::Removed,
                                    egui::Button::new(btn_text).selected(active),
                                )
                                .on_hover_text("Nudge offset, rotation, or scale for this part")
                                .clicked()
                            {
                                self.active_nudge = if active { None } else { Some(part) };
                            }
                            ui.end_row();
                        }
                    });

                if let Some(part) = self.active_nudge {
                    if self.picks.get(&part) != Some(&Choice::Removed) {
                        let entry = self.nudges.entry(part).or_default();
                        if nudge_editor_ui(ui, ("weapon_nudge", part as u8), part.label(), entry) {
                            changed = true;
                        }
                        if entry.is_identity() {
                            self.nudges.remove(&part);
                        }
                    }
                }
            });
        changed
    }

    fn projectiles_ui(
        &mut self,
        ui: &mut egui::Ui,
        selection: Option<(&Path, Option<&PackageEntry>)>,
        events: &mut Vec<BuilderEvent>,
    ) -> bool {
        let mut changed = false;
        egui::CollapsingHeader::new(format!("Projectiles ({})", self.projectiles.len()))
            .default_open(!self.sources.is_empty())
            .show(ui, |ui| {
                let (target, label) = selection_target(selection, " as projectile");
                if ui
                    .add_enabled(target.is_some(), egui::Button::new(label))
                    .clicked()
                {
                    if let Some((path, asset, class)) = target {
                        let path = path.to_path_buf();
                        let asset = asset.map(str::to_string);
                        let class = class.map(str::to_string);
                        match self.add_projectile(&path, asset.as_deref(), class.as_deref()) {
                            Ok(note) => {
                                events.push(BuilderEvent::Info(note));
                                changed = true;
                            }
                            Err(e) => {
                                events.push(BuilderEvent::Error(format!("Weapon Builder: {e:#}")))
                            }
                        }
                    }
                }
                ui.horizontal(|ui| {
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.projectile_class_input)
                            .hint_text("Projectile class, e.g. UPakRocket")
                            .desired_width((ui.available_width() - 80.0).clamp(80.0, 200.0)),
                    );
                    crate::viewport::name_widget(&r, egui::Role::TextInput, "Projectile class");
                    let can = selection.is_some() && !self.projectile_class_input.trim().is_empty();
                    if ui
                        .add_enabled(can, egui::Button::new("Add class"))
                        .clicked()
                    {
                        if let Some((path, _)) = selection {
                            let class = self.projectile_class_input.trim().to_string();
                            match self.add_projectile(path, None, Some(&class)) {
                                Ok(note) => {
                                    events.push(BuilderEvent::Info(note));
                                    changed = true;
                                }
                                Err(e) => events
                                    .push(BuilderEvent::Error(format!("Weapon Builder: {e:#}"))),
                            }
                        }
                    }
                });
                let mut remove = None;
                for (i, p) in self.projectiles.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&p.label).color(theme::text_bright()));
                        let props = &p.loaded.profile.properties;
                        let summary: Vec<String> = ["speed", "damage"]
                            .iter()
                            .filter_map(|k| props.get(*k).map(|v| format!("{k} {v}")))
                            .collect();
                        ui.label(
                            RichText::new(summary.join(" · "))
                                .size(10.5)
                                .color(theme::text_dim()),
                        );
                        if p.loaded.mesh.is_none() {
                            theme::badge(ui, "no mesh", theme::warn())
                                .on_hover_text(p.loaded.mesh_note.clone().unwrap_or_default());
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("✖").on_hover_text("Remove").clicked() {
                                remove = Some(i);
                            }
                        });
                    });
                }
                if let Some(i) = remove {
                    self.remove_projectile(i);
                    changed = true;
                }
            });
        changed
    }

    fn fire_ui(&mut self, ui: &mut egui::Ui) -> bool {
        let mut changed = false;
        egui::CollapsingHeader::new("Fire modes")
            .default_open(true)
            .show(ui, |ui| {
                let names: Vec<String> = self.projectiles.iter().map(|p| p.label.clone()).collect();
                let shipped: Vec<(String, String)> = self
                    .sources
                    .get(self.base)
                    .and_then(|s| s.weapon.class_info.as_ref())
                    .map(|c| {
                        c.fire_modes
                            .iter()
                            .map(|m| {
                                (
                                    m.mode.clone(),
                                    m.projectile_class
                                        .clone()
                                        .unwrap_or_else(|| "instant hit".into()),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let fire_w = ui.available_width().clamp(80.0, 200.0);
                for (row_index, row) in self.fire.iter_mut().enumerate() {
                    ui.label(
                        RichText::new(&row.mode)
                            .strong()
                            .color(theme::text_bright()),
                    );
                    let own = shipped
                        .iter()
                        .find(|(m, _)| *m == row.mode)
                        .map_or("weapon's own".to_string(), |(_, p)| {
                            format!("weapon's own ({p})")
                        });
                    let before = row.projectile;
                    let text = row
                        .projectile
                        .and_then(|p| names.get(p).cloned())
                        .unwrap_or_else(|| own.clone());
                    let combo = egui::ComboBox::from_id_salt(("fire", row_index))
                        .selected_text(text)
                        .width(fire_w)
                        .truncate()
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut row.projectile, None, own);
                            for (i, n) in names.iter().enumerate() {
                                ui.selectable_value(&mut row.projectile, Some(i), n);
                            }
                        });
                    crate::viewport::name_combo(
                        &combo.response,
                        &format!("{} projectile", row.mode),
                    );
                    if row.projectile != before {
                        changed = true;
                    }
                    egui::Grid::new(("fire_tune", row_index))
                        .num_columns(2)
                        .show(ui, |ui| {
                            for (key, label, default) in TUNABLE {
                                let mut on = row.overrides.contains_key(key);
                                if ui.checkbox(&mut on, label).changed() {
                                    if on {
                                        row.overrides.insert(key.to_string(), default);
                                    } else {
                                        row.overrides.remove(key);
                                    }
                                    changed = true;
                                }
                                if let Some(v) = row.overrides.get_mut(key) {
                                    let r = ui.add(egui::DragValue::new(v).speed(1.0));
                                    crate::viewport::name_widget(
                                        &r,
                                        egui::Role::SpinButton,
                                        &format!("{} {label}", row.mode),
                                    );
                                    changed |= r.changed();
                                } else {
                                    ui.label("");
                                }
                                ui.end_row();
                            }
                        });
                    ui.add_space(4.0);
                }
            });
        changed
    }

    fn result_ui(&mut self, ui: &mut egui::Ui, events: &mut Vec<BuilderEvent>) {
        if let Some(w) = &self.result {
            egui::CollapsingHeader::new("Result")
                .default_open(true)
                .show(ui, |ui| {
                    for m in &w.fire_modes {
                        let props: Vec<String> = m
                            .properties
                            .iter()
                            .map(|(k, v)| format!("{k} {v}"))
                            .collect();
                        // Long tokens like "collision_radius" must still
                        // wrap, or the panel scrolls sideways.
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "{}: {} · {}",
                                    m.mode,
                                    fire_description(m),
                                    props.join(", ")
                                ))
                                .size(11.0),
                            )
                            .wrap(),
                        );
                    }
                    for d in &w.closure.report.decisions {
                        ui.label(
                            RichText::new(format!("{:?}: {}", d.severity, d.message))
                                .size(10.5)
                                .color(theme::text_dim()),
                        );
                    }
                });
        }
        egui::CollapsingHeader::new("Export")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let l = ui.label("Folder");
                    self.picker.pick_folder_button(
                        ui,
                        1,
                        &mut self.export_dir,
                        "Choose Weapon Export Folder",
                        "Choose an export folder",
                    );
                    ui.add(
                        egui::TextEdit::singleline(&mut self.export_dir)
                            .desired_width(f32::INFINITY),
                    )
                    .labelled_by(l.id);
                });
                if ui.button("💾 Export weapon").clicked() {
                    match self.export() {
                        Ok(dir) => events.push(BuilderEvent::Saved(
                            crate::saved::Saved::new(format!("Exported to {}", dir.display()), dir)
                                .next(crate::saved::NEXT_GLTF),
                        )),
                        Err(e) => events.push(BuilderEvent::Error(format!("Export failed: {e:#}"))),
                    }
                }
                ui.label(
                    RichText::new("glTF + projectiles + weapon.json (sockets, fire modes).")
                        .size(10.5)
                        .color(theme::text_dim()),
                );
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
            "weapon_install",
            &name,
            &mut installs,
            &mut install_pick,
            &mut extra_install,
            &mut overwrite,
            &mut compile_job,
            &mut picker,
            events,
            plan_weapon_install,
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

fn primary_projectile(modes: &[MixedFireMode]) -> Option<&str> {
    modes
        .iter()
        .find(|m| m.mode == "primary")?
        .projectile
        .as_deref()
}

fn fire_description(mode: &MixedFireMode) -> &str {
    mode.projectile_class
        .as_deref()
        .or(mode.instant_hit.then_some("instant hit"))
        .or(mode.projectile.as_deref())
        .unwrap_or("unknown projectile")
}

fn mesh_length(c: &unrealizer_core::ir::CharacterClosure) -> f32 {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for v in &c.character.mesh.vertices {
        for k in 0..3 {
            lo[k] = lo[k].min(v.position[k]);
            hi[k] = hi[k].max(v.position[k]);
        }
    }
    (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f32::max)
}

fn weapon_length(w: &MixedWeapon) -> f32 {
    mesh_length(&w.closure)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fire_mode(mode: &str, projectile: Option<&str>) -> MixedFireMode {
        MixedFireMode {
            mode: mode.into(),
            projectile: projectile.map(str::to_owned),
            projectile_class: None,
            instant_hit: projectile.is_none(),
            properties: BTreeMap::new(),
            effects: BTreeMap::new(),
        }
    }

    #[test]
    fn preview_only_uses_primary_projectile() {
        let mut modes = [fire_mode("alt", Some("Rocket")), fire_mode("primary", None)];
        assert_eq!(primary_projectile(&modes), None);
        modes[1] = fire_mode("primary", Some("Bolt"));
        assert_eq!(primary_projectile(&modes), Some("Bolt"));
    }

    #[test]
    fn mesh_only_projectile_is_not_instant_hit() {
        let mut mode = fire_mode("primary", Some("Bolt"));
        assert_eq!(fire_description(&mode), "Bolt");
        mode.projectile_class = Some("BoltClass".into());
        assert_eq!(fire_description(&mode), "BoltClass");
        assert_eq!(fire_description(&fire_mode("primary", None)), "instant hit");
    }

    #[test]
    fn compile_error_survives_invalidated_weapon() {
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Err("test error".into())).unwrap();
        let mut b = WeaponBuilder {
            compile_job: Some(CompileJob {
                package: "Bolt".into(),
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
    fn ue5_installs_portable_weapon_recipe() {
        use unrealizer_core::ir::{
            closure::CharacterSource, CharacterClosure, IrBone, IrCharacter, IrMeshMaterial,
            IrMeshSection, IrVertex,
        };
        let root = std::env::temp_dir().join(format!("weapon-ue5-{}", getrandom::u64().unwrap()));
        let mut ch = IrCharacter::new("Bolt");
        ch.skeleton.add_bone(IrBone::new("root", -1));
        for p in [[0., 0., 0.], [10., 0., 0.], [0., 1., 1.]] {
            ch.mesh.add_vertex(IrVertex::new(p, [0.; 2]));
        }
        ch.mesh.indices.extend([0, 1, 2]);
        ch.mesh.sections.push(IrMeshSection {
            material_index: 0,
            first_index: 0,
            index_count: 3,
        });
        ch.mesh.materials.push(IrMeshMaterial::default());
        ch.sync_mesh_skeleton();
        let closure = CharacterClosure::new(
            CharacterSource::ActorXPsk {
                path: "Bolt.psk".into(),
            },
            ch,
        );
        let reference = WeaponSourceRef {
            package: "Bolt.psk".into(),
            ..Default::default()
        };
        let mut b = WeaponBuilder {
            name: "Bolt".into(),
            installs: Some(Vec::new()),
            ..Default::default()
        };
        b.recipe_meta.author = "Tester".into();
        b.recipe_meta.games.push("ut99".into());
        assert_eq!(b.shown_mix(), None);
        b.sources.push(Arc::new(Source {
            id: "base".into(),
            label: "Bolt".into(),
            analysis: analyze(&closure, &reference),
            reference,
            weapon: LoadedWeapon {
                id: "base".into(),
                closure: closure.clone(),
                class_info: None,
            },
        }));
        let shown = b.shown_mix().unwrap();
        let recipe = RecipeFile::parse(&shown.json).unwrap().weapon().unwrap();
        assert!(recipe.sources["base"].package.is_absolute());
        b.result = Some(MixedWeapon {
            name: "Bolt".into(),
            closure,
            parts: BTreeMap::new(),
            sockets: vec![],
            fire_modes: vec![],
        });
        let install = GameInstall {
            game: Game::Ue5Project,
            root: root.clone(),
        };
        b.install(&install, false).unwrap();
        let path = root
            .join(b.plan(&install).content_dir)
            .join("Bolt.recipe.json");
        let file = RecipeFile::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(file.weapon().unwrap().base, "base");
        assert_eq!(file.meta.author, "Tester");
        assert!(file.meta.games.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn weapon_export_reserves_fresh_folder_without_overwriting() {
        use unrealizer_core::ir::{
            closure::{CharacterClosure, CharacterSource},
            IrCharacter, IrMeshSection, IrVertex,
        };
        let dir = std::env::temp_dir().join(format!("weapon-export-{}", getrandom::u64().unwrap()));
        let mut ch = IrCharacter::new("Bolt");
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
                path: "Bolt.psk".into(),
            },
            ch,
        );
        let reference = WeaponSourceRef {
            package: "Bolt.psk".into(),
            ..Default::default()
        };
        let mut b = WeaponBuilder {
            name: "Bolt".into(),
            export_dir: dir.display().to_string(),
            installs: Some(Vec::new()),
            result: Some(MixedWeapon {
                name: "Bolt".into(),
                closure: closure.clone(),
                parts: BTreeMap::new(),
                sockets: vec![],
                fire_modes: vec![],
            }),
            ..Default::default()
        };
        b.sources.push(Arc::new(Source {
            id: "base".into(),
            label: "Bolt".into(),
            analysis: analyze(&closure, &reference),
            reference,
            weapon: LoadedWeapon {
                id: "base".into(),
                closure,
                class_info: None,
            },
        }));
        let first = b.export().unwrap();
        std::fs::write(first.join("Bolt.gltf"), b"edited").unwrap();
        let second = b.export().unwrap();
        assert_ne!(first, second);
        assert_eq!(second, dir.join("Bolt_1"));
        assert_eq!(std::fs::read(first.join("Bolt.gltf")).unwrap(), b"edited");
        assert!(second.join("Bolt.gltf").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn upak() -> Option<PathBuf> {
        unrealizer_core::test_support::test_asset(env!("CARGO_MANIFEST_DIR"), "ue1/UPak.u")
    }

    #[test]
    fn builds_a_mixed_weapon_with_a_projectile_and_exports_it() {
        let Some(upak) = upak() else {
            return;
        };
        let mut b = WeaponBuilder::default();
        b.add_source(&upak, Some("Car1st"), None).unwrap();
        b.add_source(&upak, None, Some("RocketLauncher")).unwrap();
        b.add_projectile(&upak, None, Some("UPakRocket")).unwrap();
        b.picks.insert(WeaponPart::Barrel, Choice::Source(1));
        b.picks.insert(WeaponPart::Grip, Choice::Removed);
        b.fire[0].projectile = Some(0);
        b.fire[0].overrides.insert("damage".into(), 99.0);

        let recipe = b.recipe().unwrap();
        assert_eq!(recipe.parts.len(), 1);
        assert_eq!(recipe.remove, vec![WeaponPart::Grip]);
        assert_eq!(recipe.fire_modes.len(), 1);

        let models = b.build().unwrap();
        assert_eq!(models.len(), 2, "weapon + projectile at the muzzle");
        let w = b.result.as_ref().unwrap();
        assert_eq!(w.fire_modes[0].properties["damage"], 99.0);

        let dir = std::env::temp_dir().join(format!("unrealizer-wbuilder-{}", std::process::id()));
        b.export_dir = dir.display().to_string();
        let out = b.export().unwrap();
        assert!(out.join("MyWeapon.gltf").is_file());
        assert!(out.join("weapon.json").is_file());
        assert!(out.join("projectiles/p1/rocketL.gltf").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_source_reindexes_picks() {
        let Some(upak) = upak() else {
            return;
        };
        let mut b = WeaponBuilder::default();
        for a in ["Car1st", "RL1st", "GL1st"] {
            b.add_source(&upak, Some(a), None).unwrap();
        }
        b.picks.insert(WeaponPart::Barrel, Choice::Source(1));
        b.picks.insert(WeaponPart::Stock, Choice::Source(2));
        b.base = 2;
        b.remove_source(1);
        assert_eq!(b.base, 1);
        assert_eq!(b.picks.get(&WeaponPart::Stock), Some(&Choice::Source(1)));
        assert!(!b.picks.contains_key(&WeaponPart::Barrel));
    }

    #[test]
    fn class_selection_routes_to_class_field() {
        let entry = PackageEntry {
            name: "RocketLauncher".into(),
            class: "Class".into(),
            export_index: None,
        };
        let p = Path::new("/tmp/UPak.u");
        let (target, label) = selection_target(Some((p, Some(&entry))), "");
        assert_eq!(target, Some((p, None, Some("RocketLauncher"))));
        assert!(label.contains("Add class RocketLauncher"));
    }

    #[test]
    fn portable_recipe_and_nudges_round_trip_through_weapon_builder() {
        let Some(upak) = upak() else {
            return;
        };
        let mut b = WeaponBuilder {
            name: "NudgedCar".into(),
            ..Default::default()
        };
        b.add_source(&upak, Some("Car1st"), None).unwrap();
        b.add_projectile(&upak, None, Some("UPakRocket")).unwrap();
        b.nudges.insert(
            WeaponPart::Barrel,
            PartNudge {
                offset: [10.0, 0.0, 2.0],
                rotation: [0.0, 5.0, 0.0],
                scale: 1.5,
            },
        );
        b.fire[0].projectile = Some(0);
        let env = b.portable_recipe_file().unwrap();
        let json = serde_json::to_string_pretty(&env).unwrap();

        let mut b2 = WeaponBuilder::default();
        b2.load_recipe_str(&json, Path::new(".")).unwrap();
        assert_eq!(b2.name, "NudgedCar");
        assert_eq!(b2.fire[0].projectile, Some(0));
        let n = b2.nudges.get(&WeaponPart::Barrel).unwrap();
        assert_eq!(n.offset, [10.0, 0.0, 2.0]);
        assert!((n.scale - 1.5).abs() < 1e-6);
    }

    #[test]
    fn failed_open_recipe_file_preserves_save_path() {
        let mut b = WeaponBuilder {
            recipe_path: "/existing/good.recipe.json".into(),
            ..Default::default()
        };
        let mut events = Vec::new();
        b.open_recipe_file(Path::new("/nonexistent/bad.recipe.json"), &mut events);
        assert_eq!(b.recipe_path, "/existing/good.recipe.json");
        assert_eq!(b.recipe_path(), "/existing/good.recipe.json");
        assert!(events.iter().any(|e| matches!(e, BuilderEvent::Error(_))));
    }

    #[test]
    fn load_recipe_preserves_meta_and_clears_history() {
        let Some(upak) = upak() else {
            return;
        };
        let mut b = WeaponBuilder {
            name: "RocketCar".into(),
            recipe_meta: RecipeMeta {
                title: "Rocket Carbine".into(),
                author: "Jared".into(),
                description: "Custom weapon".into(),
                games: vec!["ut99".into()],
                tags: vec!["rocket".into()],
                license: "CC0-1.0".into(),
                preview: Some(PathBuf::from("weapon.png")),
            },
            ..Default::default()
        };
        b.add_source(&upak, Some("Car1st"), None).unwrap();
        let env = b.portable_recipe_file().unwrap();
        let json = serde_json::to_string_pretty(&env).unwrap();

        let mut b2 = WeaponBuilder {
            name: "OldWeapon".into(),
            ..Default::default()
        };
        b2.history.record(&b2.state());
        b2.name = "OldWeaponEdited".into();
        b2.history.record(&b2.state());
        assert!(b2.can_undo());

        b2.load_recipe_str(&json, Path::new(".")).unwrap();
        assert!(!b2.can_undo());
        assert!(!b2.can_redo());
        // Loading and drawing a frame leaves nothing unsaved; an edit does.
        let mut out = egui::Context::default().run_ui(Default::default(), |ui| {
            b2.ui(ui, None);
        });
        out.textures_delta.clear();
        assert!(b2.may_replace("file:/a.recipe.json", &mut Vec::new()));
        b2.name = "Edited".into();
        assert!(!b2.may_replace("file:/a.recipe.json", &mut Vec::new()));
        assert!(!b2.may_replace("file:/b.recipe.json", &mut Vec::new()));
        assert!(b2.may_replace("file:/b.recipe.json", &mut Vec::new()));
        b2.name = "Rocket Carbine".into();

        let saved = b2.portable_recipe_file().unwrap();
        assert_eq!(saved.meta.title, "Rocket Carbine");
        assert_eq!(saved.meta.author, "Jared");
        assert_eq!(saved.meta.description, "Custom weapon");
        assert_eq!(saved.meta.tags, vec!["rocket"]);
        assert_eq!(saved.meta.license, "CC0-1.0");
        assert_eq!(saved.meta.preview, Some(PathBuf::from("weapon.png")));
    }

    #[test]
    fn ut2004_install_refuses_unowned_package() {
        let Some(upak) = upak() else {
            return;
        };
        let dir =
            std::env::temp_dir().join(format!("unrealizer-wbuilder-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("System")).unwrap();
        std::fs::write(dir.join("System/ForeignWeapon.u"), b"not ours").unwrap();

        let mut b = WeaponBuilder {
            name: "ForeignWeapon".into(),
            ..Default::default()
        };
        b.add_source(&upak, Some("Car1st"), None).unwrap();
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
        assert!(!dir.join("ForeignWeapon/Classes/ForeignWeapon.uc").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reserved_windows_weapon_names_sanitize_payload_files_sidecar_and_bin_uri() {
        use unrealizer_core::ir::{
            closure::{CharacterClosure, CharacterSource},
            IrCharacter, IrMeshSection, IrVertex,
        };
        use unrealizer_core::mixer::weapon::MixedWeapon;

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
            let closure = CharacterClosure::new(
                CharacterSource::ActorXPsk {
                    path: "x.psk".into(),
                },
                ch,
            );
            let loaded = LoadedWeapon {
                id: raw.into(),
                closure: closure.clone(),
                class_info: None,
            };
            let reference = WeaponSourceRef {
                package: PathBuf::from("x.ukx"),
                asset: Some(raw.into()),
                ..Default::default()
            };
            let analysis = analyze(&loaded.closure, &reference);
            let mut b = WeaponBuilder {
                name: raw.into(),
                sources: vec![Arc::new(Source {
                    id: raw.into(),
                    label: raw.into(),
                    reference,
                    weapon: loaded,
                    analysis,
                })],
                base: 0,
                result: Some(MixedWeapon {
                    name: raw.into(),
                    closure,
                    parts: BTreeMap::new(),
                    sockets: Vec::new(),
                    fire_modes: Vec::new(),
                }),
                ..Default::default()
            };
            let files = b.payloads().unwrap();
            let safe = format!("_{raw}");
            let names: Vec<String> = files
                .iter()
                .map(|(p, _)| p.to_string_lossy().into_owned())
                .collect();
            assert!(names.contains(&format!("{safe}.gltf")), "{names:?}");
            assert!(names.contains(&format!("{safe}.bin")), "{names:?}");
            assert!(names.contains(&format!("{safe}.recipe.json")), "{names:?}");
            assert!(!names.contains(&format!("{raw}.gltf")), "{names:?}");
            assert!(!names.contains(&format!("{raw}.bin")), "{names:?}");
            assert!(!names.contains(&format!("{raw}.recipe.json")), "{names:?}");
            let gltf_bytes = &files
                .iter()
                .find(|(p, _)| p.as_path() == Path::new(&format!("{safe}.gltf")))
                .unwrap()
                .1;
            let gltf_json: serde_json::Value = serde_json::from_slice(gltf_bytes).unwrap();
            assert_eq!(gltf_json["buffers"][0]["uri"], format!("{safe}.bin"));
        }
    }
}
