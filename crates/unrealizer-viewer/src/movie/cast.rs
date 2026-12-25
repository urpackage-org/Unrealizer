// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The Movie tab's cast tools: make a duel scene, add characters, give them
//! weapons, send them running, make them fire, die or cheer, pick music,
//! and preview the true look of any moment (characters, weapons and
//! effects only show in the preview and the export; the viewport shows the
//! camera moves).

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use eframe::egui::{self, RichText};
use glam::Vec3;

use super::panel::MovieEvent;
use super::render::{default_loader, render_still, MovieStage};
use super::scenario::{self, DuelSpec, WEAPONS};
use super::{Actor, AnimClip, Gait, Move, Movie, Music, SoundRef};
use crate::file_dialog::InlinePicker;
use crate::photo::{self, PhotoRenderer};
use crate::scene::{AssetKind, Scene};
use crate::theme;
use crate::viewport::Viewport;

/// Width of the moment preview.
const PREVIEW_W: u32 = 640;

#[derive(Default)]
struct FighterRow {
    package: String,
    asset: String,
    weapon: usize,
}

/// An edit picked from a cast member's menu; returns what it did.
type CastAction<'a> = Box<dyn FnOnce(&mut Movie) -> Option<String> + 'a>;

type PreviewMsg = (f32, anyhow::Result<image::RgbaImage>);

#[derive(Default)]
pub struct CastTools {
    fighters: [FighterRow; 2],
    music: String,
    pub selected: Option<usize>,
    duel_rx: Option<mpsc::Receiver<anyhow::Result<Movie>>>,
    pub(super) preview_size: Option<(u32, u32)>,
    preview: Option<egui::TextureHandle>,
    preview_rx: Option<mpsc::Receiver<PreviewMsg>>,
    preview_t: f32,
    preview_error: Option<String>,
    picker: InlinePicker,
    /// The map the fighter rows were filled in for.
    defaults_for: Option<PathBuf>,
}

/// What the cast tools want the panel to do.
#[derive(Default)]
pub struct CastOut {
    /// Start this new movie (a duel was made).
    pub new_movie: Option<Movie>,
}

fn map_mesh(scene: &Scene) -> Option<&std::sync::Arc<crate::scene::ViewMesh>> {
    scene
        .models()
        .iter()
        .find(|m| m.mesh.kind == AssetKind::Map)
        .map(|m| &m.mesh)
}

/// Where an actor stands at the start (its player start, or its position).
fn start_spot(actor: &Actor, scene: &Scene) -> Vec3 {
    if let (Some(i), Some(map)) = (actor.spawn, map_mesh(scene)) {
        if let Some(s) = map.spawns.get(i % map.spawns.len().max(1)) {
            let floor =
                photo::floor_below(map, s.position + Vec3::Z * 10.0).unwrap_or(s.position.z - 40.0);
            return Vec3::new(s.position.x, s.position.y, floor) + Vec3::from(actor.position);
        }
    }
    Vec3::from(actor.position)
}

/// The floor under the viewport's orbit point.
fn view_spot(scene: &Scene, viewport: &Viewport) -> Vec3 {
    let t = viewport.camera.target;
    map_mesh(scene)
        .and_then(|m| photo::floor_below(m, t + Vec3::Z * 60.0))
        .map_or(t, |z| t.with_z(z))
}

/// Send actor `i` to the view's centre, starting at `time`.
pub fn move_here(
    movie: &mut Movie,
    i: usize,
    time: f32,
    gait: Gait,
    scene: &Scene,
    viewport: &Viewport,
) -> Option<String> {
    let target = view_spot(scene, viewport);
    let actor = movie.actors.get_mut(i)?;
    let from = start_spot(actor, scene);
    actor.moves.push(Move {
        start: time,
        to: Some((target - from).to_array()),
        gait,
        ..Default::default()
    });
    actor.moves.sort_by(|a, b| a.start.total_cmp(&b.start));
    Some(format!(
        "{} heads to the view's centre at {time:.1}s",
        actor.id
    ))
}

/// Actor `i` fires a burst at the nearest other actor (or straight ahead).
pub fn fire(movie: &mut Movie, i: usize, time: f32, scene: &Scene) -> Option<String> {
    movie.actors.get(i)?;
    let starts: Vec<_> = movie
        .actors
        .iter()
        .map(|a| (start_spot(a, scene), a.yaw.to_radians()))
        .collect();
    let blocking = super::acting::Blocking::new(movie, &starts);
    let me = blocking.position(i, time);
    let target = movie
        .actors
        .iter()
        .enumerate()
        .filter(|(j, _)| *j != i)
        .min_by(|a, b| {
            blocking
                .position(a.0, time)
                .distance(me)
                .total_cmp(&blocking.position(b.0, time).distance(me))
        })
        .map(|(_, a)| a.id.clone());
    let actor = movie.actors.get_mut(i)?;
    let key = actor
        .weapon
        .as_ref()
        .and_then(|w| w.asset.as_deref())
        .map_or("minigun", scenario::weapon_key);
    let kit = scenario::weapon_kit(scenario::game_dir(&actor.source).as_deref(), key);
    if actor.weapon.is_none() {
        actor.weapon = kit.weapon.clone();
    }
    actor.fire.push(kit.burst(time, 1.5, target.clone()));
    actor.fire.sort_by(|a, b| a.start.total_cmp(&b.start));
    if let Some(s) = kit.burst_sound {
        movie.sounds.push(super::SoundCue {
            t: time,
            sound: s,
            actor: Some(actor.id.clone()),
        });
    }
    Some(format!(
        "{} fires at {} at {time:.1}s",
        actor.id,
        target.as_deref().unwrap_or("what's ahead")
    ))
}

fn add_clip(movie: &mut Movie, i: usize, time: f32, name: &str, hold: bool) -> Option<String> {
    let actor = movie.actors.get_mut(i)?;
    actor.anims.push(AnimClip {
        start: time,
        name: name.into(),
        looping: false,
        hold,
        ..Default::default()
    });
    Some(format!("{} plays {name} at {time:.1}s", actor.id))
}

impl CastTools {
    /// Fill the fighter rows with stock UT2004 characters next to `map`.
    fn fill_defaults(&mut self, map: &Path) {
        if self.defaults_for.as_deref() == Some(map) {
            return;
        }
        self.defaults_for = Some(map.to_path_buf());
        if let Some(m) = scenario::map_music(map) {
            self.music = m.display().to_string();
        }
        let Some(anims) = map
            .parent()
            .and_then(Path::parent)
            .map(|g| g.join("Animations"))
        else {
            return;
        };
        let picks = [
            ("Jugg.ukx", "JuggMaleA", 0),
            ("HumanFemaleA.ukx", "MercFemaleA", 1),
        ];
        for (row, (pkg, asset, weapon)) in self.fighters.iter_mut().zip(picks) {
            let p = anims.join(pkg);
            if row.package.is_empty() && p.is_file() {
                row.package = p.display().to_string();
                row.asset = asset.into();
                row.weapon = weapon;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn queue_duel(&mut self, movie: Movie) {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(movie)).unwrap();
        self.duel_rx = Some(rx);
    }

    pub(super) fn cancel_duel(&mut self) {
        self.duel_rx = None;
    }

    pub fn is_busy(&self) -> bool {
        self.duel_rx.is_some() || self.preview_rx.is_some()
    }

    fn poll(&mut self, ctx: &egui::Context, out: &mut CastOut, events: &mut Vec<MovieEvent>) {
        if let Some(rx) = &self.duel_rx {
            if let Ok(r) = rx.try_recv() {
                self.duel_rx = None;
                match r {
                    Ok(m) => out.new_movie = Some(m),
                    Err(e) => events.push(MovieEvent::Error(format!("Duel: {e:#}"))),
                }
            }
        }
        if let Some(rx) = &self.preview_rx {
            if let Ok((t, r)) = rx.try_recv() {
                self.preview_rx = None;
                self.preview_t = t;
                match r {
                    Ok(img) => {
                        let color = egui::ColorImage::from_rgba_unmultiplied(
                            [img.width() as usize, img.height() as usize],
                            img.as_raw(),
                        );
                        match &mut self.preview {
                            Some(tex) => tex.set(color, egui::TextureOptions::LINEAR),
                            None => {
                                self.preview = Some(ctx.load_texture(
                                    "movie-moment",
                                    color,
                                    egui::TextureOptions::LINEAR,
                                ))
                            }
                        }
                        self.preview_error = None;
                    }
                    Err(e) => self.preview_error = Some(format!("{e:#}")),
                }
            }
        }
        if self.is_busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(150));
        }
    }

    fn start_duel(&mut self, scene: &Scene, source: Option<&Path>) {
        let (Some(map), Some(path)) = (map_mesh(scene).cloned(), source) else {
            return;
        };
        let rows: Vec<(PathBuf, Option<String>, &str)> = self
            .fighters
            .iter()
            .map(|r| {
                let asset = r.asset.trim();
                (
                    PathBuf::from(r.package.trim()),
                    (!asset.is_empty()).then(|| asset.to_string()),
                    WEAPONS[r.weapon.min(WEAPONS.len() - 1)].0,
                )
            })
            .collect();
        let music = PathBuf::from(self.music.trim());
        let map_path = path.to_path_buf();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = (|| {
                let mut fighters = rows
                    .iter()
                    .map(|(p, a, w)| scenario::ut2004_fighter(p, a.as_deref(), w));
                let mut spec = DuelSpec {
                    map: map_path,
                    a: fighters.next().unwrap_or_default(),
                    b: fighters.next().unwrap_or_default(),
                    music: music.is_file().then_some(music),
                    spawns: None,
                };
                for f in [&mut spec.a, &mut spec.b] {
                    let mesh = default_loader(&f.source, f.asset.as_deref())?;
                    let scale = mesh.skin.as_ref().map_or(1.0, |s| s.game_scale);
                    f.height = mesh.bounds().map_or(0.0, |(lo, hi)| hi.z - lo.z) * scale;
                }
                scenario::duel(&spec, &map)
            })();
            let _ = tx.send(r);
        });
        self.duel_rx = Some(rx);
    }

    fn preview_movie(&self, movie: &Movie) -> Movie {
        let mut m = movie.clone();
        let (w, h) = self.preview_size.unwrap_or((m.width, m.height));
        let aspect = h as f32 / w.max(1) as f32;
        m.width = PREVIEW_W;
        m.height = ((PREVIEW_W as f32 * aspect) as u32).max(16) & !1;
        m.supersample = 1;
        m
    }

    /// Render the true look of `time` in the background.
    pub fn preview(&mut self, movie: &Movie, time: f32) {
        if self.preview_rx.is_some() {
            return;
        }
        let m = self.preview_movie(movie);
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = (|| {
                let mut stage = MovieStage::load(&m, &default_loader)?;
                let (device, queue) = photo::headless_device()?;
                let mut gpu = PhotoRenderer::new(&device, &queue);
                render_still(&m, &mut stage, &mut gpu, &device, &queue, time)
            })();
            let _ = tx.send((time, r));
        });
        self.preview_rx = Some(rx);
    }

    fn fighter_rows(&mut self, ui: &mut egui::Ui) {
        for (k, row) in self.fighters.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                ui.label(if k == 0 { "Fighter 1" } else { "Fighter 2" });
                self.picker.open_file_button(
                    ui,
                    20 + k as u64,
                    &mut row.package,
                    "Character package",
                    &[("Character package", &["ukx", "u", "upk", "utx"])],
                    "Pick the character's package (e.g. Animations/HumanFemaleA.ukx)",
                );
                ui.add(
                    egui::TextEdit::singleline(&mut row.asset)
                        .hint_text("mesh, e.g. MercFemaleA")
                        .desired_width(120.0),
                )
                .on_hover_text("Which character in the package (leave empty for the first)");
                egui::ComboBox::from_id_salt(("cast_weapon", k))
                    .selected_text(WEAPONS[row.weapon.min(WEAPONS.len() - 1)].1)
                    .show_ui(ui, |ui| {
                        for (j, (_, label)) in WEAPONS.iter().enumerate() {
                            ui.selectable_value(&mut row.weapon, j, *label);
                        }
                    })
                    .response
                    .on_hover_text("The UT2004 weapon this fighter carries");
            });
            ui.add(
                egui::TextEdit::singleline(&mut row.package)
                    .hint_text("character package path")
                    .desired_width(f32::INFINITY),
            );
        }
    }

    /// Music row: pick a file, use it, or remove it.
    fn music_row(&mut self, ui: &mut egui::Ui, movie: Option<&mut Movie>) {
        ui.horizontal(|ui| {
            ui.label("Music");
            self.picker.open_file_button(
                ui,
                30,
                &mut self.music,
                "Music",
                &[("Audio", &["ogg", "mp3", "wav", "flac", "opus"])],
                "Pick a music file (UT2004's own tracks are in its Music folder)",
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.music)
                    .hint_text("music file (.ogg .mp3 .wav)")
                    .desired_width(f32::INFINITY),
            );
        });
        if let Some(m) = movie {
            ui.horizontal(|ui| {
                let path = PathBuf::from(self.music.trim());
                if ui
                    .add_enabled(path.is_file(), egui::Button::new("🎵 Use this music"))
                    .on_hover_text("Play this file under the whole movie (fades in and out)")
                    .on_disabled_hover_text("Pick a music file first")
                    .clicked()
                {
                    m.music = Some(Music {
                        sound: SoundRef {
                            file: path,
                            object: None,
                            volume: Some(0.55),
                        },
                        start: 0.0,
                        offset: 0.0,
                        fade_in: 0.5,
                        fade_out: 1.5,
                    });
                }
                if ui
                    .add_enabled(m.music.is_some(), egui::Button::new("🔇 No music"))
                    .on_hover_text("Take the music out")
                    .clicked()
                {
                    m.music = None;
                }
                if let Some(mu) = &m.music {
                    ui.label(
                        RichText::new(
                            mu.sound
                                .file
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default(),
                        )
                        .color(theme::text_dim()),
                    );
                }
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        movie: &mut Option<Movie>,
        time: f32,
        scene: &Scene,
        viewport: &Viewport,
        source: Option<&Path>,
        events: &mut Vec<MovieEvent>,
    ) -> CastOut {
        let mut out = CastOut::default();
        self.poll(ui.ctx(), &mut out, events);
        let in_map = map_mesh(scene).is_some();
        if let (true, Some(p)) = (in_map, source) {
            self.fill_defaults(p);
        }

        // ── Duel ───────────────────────────────────────────────────────
        ui.label(RichText::new("Action scene").strong());
        if !in_map {
            ui.label(
                RichText::new("Open a UT2004 map to make an action scene in it.")
                    .color(theme::text_dim()),
            );
        } else {
            self.fighter_rows(ui);
            if movie.is_none() {
                self.music_row(ui, None);
            }
            let ready = self
                .fighters
                .iter()
                .all(|r| Path::new(r.package.trim()).is_file());
            ui.horizontal(|ui| {
                if self.duel_rx.is_some() {
                    ui.spinner();
                    ui.label("Setting up the duel…");
                } else if ui
                    .add_enabled(
                        ready,
                        egui::Button::new(RichText::new("💥 Make a duel").strong()),
                    )
                    .on_hover_text(
                        "Two fighters square up, run in and shoot it out; one goes down. \
                         Five camera angles, music and gun sounds. Edit it after.",
                    )
                    .on_disabled_hover_text("Pick both fighters' packages first")
                    .clicked()
                {
                    self.start_duel(scene, source);
                }
            });
        }
        ui.add_space(8.0);

        let Some(m) = movie.as_mut() else {
            return out;
        };

        // ── Cast ───────────────────────────────────────────────────────
        ui.label(RichText::new("Cast").strong());
        if m.actors.is_empty() {
            ui.label(RichText::new("No characters yet.").color(theme::text_dim()));
        }
        let ids: Vec<String> = m.actors.iter().map(|a| a.id.clone()).collect();
        let mut act: Option<CastAction> = None;
        let mut remove = None;
        for (i, a) in m.actors.iter().enumerate() {
            let weapon = a
                .weapon
                .as_ref()
                .and_then(|w| w.asset.as_deref())
                .map(|w| format!("  ·  {}", w.trim_end_matches("_3rd")))
                .unwrap_or_default();
            let label = format!(
                "{}{weapon}  ·  {} moves  ·  {} bursts",
                a.id,
                a.moves.len(),
                a.fire.len()
            );
            let r = ui
                .selectable_label(self.selected == Some(i), label)
                .on_hover_text(
                    "Click to pick. M sends them to the view's centre, G makes them fire. \
                     Double-click previews this moment. Right-click for everything else.",
                );
            if r.clicked() {
                self.selected = Some(i);
            }
            if r.double_clicked() {
                self.selected = Some(i);
                self.preview(m, time);
            }
            r.context_menu(|ui| {
                ui.label(RichText::new(format!("At {time:.1}s:")).color(theme::text_dim()));
                if ui.button("🏃 Run to the view's centre (M)").clicked() {
                    act = Some(Box::new(move |m| {
                        move_here(m, i, time, Gait::Run, scene, viewport)
                    }));
                    ui.close();
                }
                if ui.button("🚶 Walk to the view's centre").clicked() {
                    act = Some(Box::new(move |m| {
                        move_here(m, i, time, Gait::Walk, scene, viewport)
                    }));
                    ui.close();
                }
                if ui.button("🔫 Fire at the nearest fighter (G)").clicked() {
                    act = Some(Box::new(move |m| fire(m, i, time, scene)));
                    ui.close();
                }
                if ui.button("💀 Go down").clicked() {
                    act = Some(Box::new(move |m| add_clip(m, i, time, "DeathB", true)));
                    ui.close();
                }
                if ui.button("🎉 Cheer").clicked() {
                    act = Some(Box::new(move |m| {
                        add_clip(m, i, time, "gesture_cheer", false)
                    }));
                    ui.close();
                }
                if ui.button("😏 Taunt").clicked() {
                    act = Some(Box::new(move |m| {
                        add_clip(m, i, time, "Gesture_Taunt01", false)
                    }));
                    ui.close();
                }
                ui.menu_button("Face…", |ui| {
                    for id in ids.iter().filter(|id| **id != a.id) {
                        if ui.button(id).clicked() {
                            let id = id.clone();
                            act = Some(Box::new(move |m| {
                                let a = m.actors.get_mut(i)?;
                                a.face = Some(id.clone());
                                Some(format!("{} now faces {id}", a.id))
                            }));
                            ui.close();
                        }
                    }
                });
                ui.menu_button("Give weapon…", |ui| {
                    for (key, label) in WEAPONS {
                        if ui.button(label).clicked() {
                            act = Some(Box::new(move |m| {
                                let a = m.actors.get_mut(i)?;
                                let kit = scenario::weapon_kit(
                                    scenario::game_dir(&a.source).as_deref(),
                                    key,
                                );
                                a.weapon = kit.weapon;
                                Some(format!("{} now carries the {label}", a.id))
                            }));
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui.button("🗑 Remove from the movie").clicked() {
                    remove = Some(i);
                    ui.close();
                }
            });
        }
        if let Some(f) = act {
            if let Some(msg) = f(m) {
                events.push(MovieEvent::Info(msg));
            }
        }
        if let Some(i) = remove {
            let id = m.actors.remove(i).id;
            self.selected = None;
            events.push(MovieEvent::Info(format!("Removed {id}")));
        }
        let row = &self.fighters[0];
        let pkg = PathBuf::from(row.package.trim());
        if ui
            .add_enabled(
                pkg.is_file(),
                egui::Button::new("➕ Add Fighter 1 at the view's centre"),
            )
            .on_hover_text(
                "Put the Fighter 1 character, with its weapon, where the view is looking",
            )
            .on_disabled_hover_text("Pick Fighter 1's package above (open a map first)")
            .clicked()
        {
            let spot = view_spot(scene, viewport);
            let asset = row.asset.trim();
            let mut id = if asset.is_empty() {
                "fighter".to_string()
            } else {
                asset.to_string()
            };
            while m.actors.iter().any(|a| a.id == id) {
                id.push('_');
            }
            let kit = scenario::weapon_kit(
                scenario::game_dir(&pkg).as_deref(),
                WEAPONS[row.weapon.min(WEAPONS.len() - 1)].0,
            );
            m.actors.push(Actor {
                id: id.clone(),
                source: pkg,
                asset: (!asset.is_empty()).then(|| asset.to_string()),
                position: spot.to_array(),
                weapon: kit.weapon,
                ..Default::default()
            });
            self.selected = Some(m.actors.len() - 1);
            events.push(MovieEvent::Info(format!("Added {id}")));
        }
        self.music_row(ui, Some(m));
        ui.add_space(8.0);

        // ── Moment preview ─────────────────────────────────────────────
        ui.label(RichText::new("Preview").strong());
        ui.horizontal(|ui| {
            if self.preview_rx.is_some() {
                ui.spinner();
                ui.label("Rendering…");
            } else if ui
                .button("🖼 Preview this moment (P)")
                .on_hover_text(
                    "Render the playhead's frame as the export will look: characters, \
                     weapons, effects and lighting",
                )
                .clicked()
            {
                self.preview(m, time);
            }
        });
        if let Some(e) = &self.preview_error {
            ui.label(RichText::new(e).color(theme::error()));
        }
        if let Some(tex) = &self.preview {
            let w = ui.available_width();
            let size = tex.size_vec2();
            ui.add(
                egui::Image::new(tex)
                    .fit_to_exact_size(egui::vec2(w, w * size.y / size.x.max(1.0))),
            )
            .on_hover_text(format!("The movie at {:.2}s", self.preview_t));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fire_targets_nearest_at_playhead() {
        let mut m = Movie::default();
        for (id, x) in [("a", 0.0), ("b", 100.0), ("c", 200.0)] {
            m.actors.push(Actor {
                id: id.into(),
                position: [x, 0.0, 0.0],
                ..Default::default()
            });
        }
        m.actors[1].moves.push(Move {
            to: Some([900.0, 0.0, 0.0]),
            ..Default::default()
        });
        fire(&mut m, 0, 3.0, &Scene::default()).unwrap();
        assert_eq!(m.actors[0].fire[0].target.as_deref(), Some("c"));
    }

    #[test]
    fn preview_uses_export_aspect() {
        let cast = CastTools {
            preview_size: Some((1080, 1920)),
            ..Default::default()
        };
        let preview = cast.preview_movie(&Movie::default());
        assert!((preview.width as f32 / preview.height as f32 - 9.0 / 16.0).abs() < 0.001);
    }
}
