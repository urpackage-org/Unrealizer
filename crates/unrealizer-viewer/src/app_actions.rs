// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! What each entry of the action list (`crate::actions`) does in the
//! viewer, plus the menus and the action search (Ctrl+K) built from it.

use eframe::egui::{self, RichText};

use super::{ActiveView, LogLevel, RightTab, ViewerApp, Workspace};
use crate::actions::{self, Action};
use crate::history::Step;
use crate::theme;

const DOCS_URL: &str =
    "https://github.com/urpackage-org/Unrealizer/blob/main/docs/viewer/README.md";
pub(super) const SEARCH_ID: &str = "content_browser_search";
const RECENT_LIMIT: usize = 6;

/// The action search window.
#[derive(Default)]
pub(super) struct Palette {
    pub open: bool,
    query: String,
    cursor: usize,
    focus: bool,
}

impl ViewerApp {
    /// `Ok` when the action can run now, otherwise the reason it can't.
    pub(super) fn action_state(&self, a: Action) -> Result<(), &'static str> {
        let viewer = self.workspace == Workspace::Viewer;
        let in_viewer = |r| if viewer { Ok(()) } else { Err(r) };
        match a {
            Action::ExportGltf => {
                in_viewer("Switch to the Viewer first")?;
                if matches!(self.active_view, ActiveView::Mesh) && !self.scene.models().is_empty() {
                    Ok(())
                } else {
                    Err("Open a 3D model first")
                }
            }
            Action::Print3d => {
                in_viewer("Switch to the Viewer first")?;
                if self.selected.is_some() && matches!(self.active_view, ActiveView::Mesh) {
                    Ok(())
                } else {
                    Err("Open a character, weapon or other model first")
                }
            }
            Action::Undo | Action::Redo => {
                in_viewer("Undo works in the builders")?;
                let (can_undo, can_redo) = match self.right_tab {
                    RightTab::Map => (self.map_builder.can_undo(), self.map_builder.can_redo()),
                    RightTab::Builder => (self.builder.can_undo(), self.builder.can_redo()),
                    RightTab::Weapons => (
                        self.weapon_builder.can_undo(),
                        self.weapon_builder.can_redo(),
                    ),
                    _ => return Err("Open the Map, Character or Weapon Builder"),
                };
                match a {
                    Action::Undo if !can_undo => Err("Nothing to undo yet"),
                    Action::Redo if !can_redo => Err("Nothing to redo"),
                    _ => Ok(()),
                }
            }
            Action::FrameAsset | Action::ResetCamera => {
                in_viewer("Switch to the Viewer first")?;
                if self.scene.models().is_empty() {
                    Err("Nothing in the viewport")
                } else {
                    Ok(())
                }
            }
            Action::OpenFile
            | Action::OpenFolder
            | Action::ClearViewport
            | Action::ShowDetails
            | Action::CharacterBuilder
            | Action::MapBuilder
            | Action::PhotoMode
            | Action::WeaponBuilder
            | Action::PortToUt2004
            | Action::FindInBrowser
            | Action::ToggleGrid
            | Action::ToggleSkeleton
            | Action::ToggleOutputLog
            | Action::ZoomIn
            | Action::ZoomOut
            | Action::ZoomReset
            | Action::Shading(_)
            | Action::Backdrop(_) => Ok(()),
            Action::SearchActions
            | Action::ShowViewer
            | Action::ShowScript
            | Action::Quit
            | Action::Theme(_)
            | Action::AiSetup
            | Action::ReportProblem
            | Action::OpenLogs
            | Action::CheckUpdates
            | Action::OpenDocs => Ok(()),
        }
    }

    /// For toggles and choices: whether the action is on now.
    pub(super) fn action_checked(&self, a: Action) -> Option<bool> {
        Some(match a {
            Action::ShowViewer => self.workspace == Workspace::Viewer,
            Action::ShowScript => self.workspace == Workspace::Script,
            Action::ToggleGrid => self.prefs.show_grid,
            Action::ToggleSkeleton => self.prefs.show_bones,
            Action::ToggleOutputLog => self.prefs.show_output_log,
            Action::Shading(m) => self.prefs.view_mode == m,
            Action::Backdrop(b) => self.prefs.backdrop == b,
            Action::Theme(t) => self.prefs.theme == t,
            _ => return None,
        })
    }

    fn open_right_tab(&mut self, tab: RightTab) {
        self.workspace = Workspace::Viewer;
        self.right_tab = tab;
        if tab == RightTab::Map {
            self.map_builder.refresh();
        }
    }

    /// Run an action. Does nothing when `action_state` says it can't run.
    pub(super) fn run_action(&mut self, ctx: &egui::Context, a: Action) {
        if let Err(why) = self.action_state(a) {
            self.log(
                LogLevel::Warn,
                format!("{}: {why}", actions::strip_icon(&a.info().label)),
            );
            return;
        }
        if a != Action::SearchActions {
            self.recent_actions.retain(|r| *r != a);
            self.recent_actions.insert(0, a);
            self.recent_actions.truncate(RECENT_LIMIT);
        }
        let mut look_changed = false;
        match a {
            Action::SearchActions => {
                self.palette = Palette {
                    open: true,
                    focus: true,
                    ..Default::default()
                };
            }
            Action::ShowViewer => self.workspace = Workspace::Viewer,
            Action::ShowScript => {
                self.workspace = Workspace::Script;
                self.script_follow_selection();
            }
            Action::ShowDetails => self.open_right_tab(RightTab::Details),
            Action::CharacterBuilder => self.open_right_tab(RightTab::Builder),
            Action::MapBuilder => self.open_right_tab(RightTab::Map),
            Action::PhotoMode => self.open_right_tab(RightTab::Photo),
            Action::WeaponBuilder => self.open_right_tab(RightTab::Weapons),
            Action::PortToUt2004 => self.open_right_tab(RightTab::Port),
            Action::FindInBrowser => {
                self.workspace = Workspace::Viewer;
                ctx.memory_mut(|m| m.request_focus(egui::Id::unique(SEARCH_ID)));
            }
            Action::OpenFile => self.open_file_dialog(ctx),
            Action::OpenFolder => self.open_folder_dialog(ctx),
            Action::ExportGltf => self.export_current_scene(ctx),
            Action::Print3d => self.open_print(ctx),
            Action::ClearViewport => {
                self.active_view.stop_audio();
                self.active_view = ActiveView::Mesh;
                self.leave_map_view();
                self.scene.clear();
                self.selected = None;
                self.model_path = None;
                self.reset_material_state_from_scene();
            }
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Undo | Action::Redo => {
                let step = if a == Action::Undo {
                    Step::Undo
                } else {
                    Step::Redo
                };
                let mut events = Vec::new();
                match self.right_tab {
                    RightTab::Map => {
                        self.map_builder.step(step);
                    }
                    RightTab::Builder => {
                        self.builder.step(step, &mut events);
                    }
                    RightTab::Weapons => {
                        self.weapon_builder.step(step, &mut events);
                    }
                    _ => {}
                }
                self.handle_builder_events(Some(ctx), events);
            }
            Action::FrameAsset => self.viewport.frame_scene(&self.scene),
            Action::ResetCamera => {
                self.viewport.camera = crate::camera::OrbitCamera::default();
                self.viewport.frame_scene(&self.scene);
            }
            Action::ToggleGrid => {
                self.prefs.show_grid = !self.prefs.show_grid;
                look_changed = true;
            }
            Action::ToggleSkeleton => {
                self.prefs.show_bones = !self.prefs.show_bones;
                look_changed = true;
            }
            Action::ToggleOutputLog => {
                self.prefs.show_output_log = !self.prefs.show_output_log;
                if self.prefs.show_output_log {
                    self.unread_log_alerts = 0;
                }
                self.prefs.save();
            }
            Action::ZoomIn => {
                let next = crate::prefs::step_ui_scale(ctx.zoom_factor(), 1);
                self.set_ui_scale(ctx, next);
            }
            Action::ZoomOut => {
                let next = crate::prefs::step_ui_scale(ctx.zoom_factor(), -1);
                self.set_ui_scale(ctx, next);
            }
            Action::ZoomReset => {
                self.set_ui_scale(ctx, 1.0);
            }
            Action::Shading(m) => {
                self.prefs.view_mode = m;
                look_changed = true;
            }
            Action::Backdrop(b) => {
                self.prefs.backdrop = b;
                look_changed = true;
            }
            Action::Theme(kind) => {
                let prev = self.prefs.theme;
                self.prefs.theme = kind;
                theme::apply(ctx, kind);
                if self.prefs.backdrop == prev.default_backdrop() {
                    self.prefs.backdrop = kind.default_backdrop();
                }
                look_changed = true;
            }
            Action::AiSetup => self.open_ai_setup(),
            Action::ReportProblem => self.open_report(),
            Action::OpenLogs => self.open_logs_folder(),
            Action::CheckUpdates => self.start_update_check(ctx, true),
            Action::OpenDocs => ctx.open_url(egui::OpenUrl::new_tab(DOCS_URL)),
        }
        if look_changed {
            self.prefs.apply_to_options(&mut self.viewport.options);
            self.prefs.save();
        }
    }

    /// Global shortcuts from the action list. Skipped while a text field
    /// has the keys; in the UnrealScript workspace only the workspace,
    /// search and quit shortcuts apply (the editor has its own keys).
    pub(super) fn dispatch_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() || self.palette.open {
            return;
        }
        let script = self.workspace == Workspace::Script;
        // Check shortcuts with more modifiers first so Ctrl+Shift+O wins over Ctrl+O.
        let mut candidates = Action::all();
        candidates.sort_by_key(|a| {
            std::cmp::Reverse(a.info().shortcut.map_or(0u8, |s| {
                let m = s.modifiers;
                u8::from(m.alt) + u8::from(m.ctrl) + u8::from(m.shift) + u8::from(m.command)
            }))
        });
        let hit = candidates
            .into_iter()
            .find(|a| {
                if script
                    && !matches!(
                        a,
                        Action::SearchActions
                            | Action::ShowViewer
                            | Action::ShowScript
                            | Action::Quit
                            | Action::ZoomIn
                            | Action::ZoomOut
                            | Action::ZoomReset
                    )
                {
                    return false;
                }
                a.info()
                    .shortcut
                    .is_some_and(|s| ctx.input_mut(|i| i.consume_shortcut(&s)))
            })
            .or_else(|| {
                let plus = egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Plus);
                ctx.input_mut(|i| i.consume_shortcut(&plus))
                    .then_some(Action::ZoomIn)
            });
        if let Some(a) = hit {
            self.run_action(ctx, a);
        }
    }

    /// A menu entry for an action: shortcut on the right, hint on hover,
    /// greyed out with the reason when it can't run.
    pub(super) fn action_menu_item(&mut self, ui: &mut egui::Ui, a: Action) {
        let info = a.info();
        let state = self.action_state(a);
        let keys = a.keys_text(ui.ctx());
        let mut btn = match self.action_checked(a) {
            Some(on) => egui::Button::selectable(on, info.label),
            None => egui::Button::new(info.label),
        };
        if !keys.is_empty() {
            btn = btn.shortcut_text(keys);
        }
        let r = ui.add_enabled(state.is_ok(), btn);
        let r = r.on_hover_text(info.hint);
        let r = match state {
            Err(why) => r.on_disabled_hover_text(why),
            Ok(()) => r,
        };
        if r.clicked() {
            let ctx = ui.ctx().clone();
            self.run_action(&ctx, a);
            ui.close_kind(egui::UiKind::Menu);
        }
    }

    /// The menu bar's Edit, Tools and Help menus come straight from the
    /// action list.
    pub(super) fn action_menu(&mut self, ui: &mut egui::Ui, group: &str) {
        ui.menu_button(group, |ui| {
            for a in Action::all()
                .into_iter()
                .filter(|a| a.info().group == group)
            {
                self.action_menu_item(ui, a);
            }
        });
    }

    /// The action search window (Ctrl+K): type to filter, Up/Down to move,
    /// Enter or click to run, Esc to close.
    pub(super) fn palette_window(&mut self, ctx: &egui::Context) {
        if !self.palette.open {
            return;
        }
        let mut list = actions::search(&self.palette.query, &self.recent_actions);
        list.retain(|a| *a != Action::SearchActions);
        let (up, down, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowDown),
                i.key_pressed(egui::Key::Enter),
            )
        });
        if down && self.palette.cursor + 1 < list.len() {
            self.palette.cursor += 1;
        }
        if up {
            self.palette.cursor = self.palette.cursor.saturating_sub(1);
        }
        self.palette.cursor = self.palette.cursor.min(list.len().saturating_sub(1));
        let mut run: Option<Action> = None;
        if enter {
            run = list.get(self.palette.cursor).copied();
        }
        let width = (ctx.content_rect().width() * 0.5).clamp(320.0, 560.0);
        // Pinned near the top so the box stays put while the list shrinks.
        let id = egui::Id::unique("action_search");
        let area = egui::Modal::default_area(id).anchor(egui::Align2::CENTER_TOP, [0.0, 80.0]);
        let modal = egui::Modal::new(id).area(area).show(ctx, |ui| {
            ui.set_width(width);
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.palette.query)
                    .desired_width(f32::INFINITY)
                    .hint_text("🔍 Search actions"),
            );
            crate::viewport::name_widget(&edit, egui::Role::TextInput, "Search actions");
            if self.palette.focus {
                edit.request_focus();
                self.palette.focus = false;
            }
            if edit.changed() {
                self.palette.cursor = 0;
            }
            ui.add_space(4.0);
            if list.is_empty() {
                ui.label(RichText::new("No action matches").color(theme::text_dim()));
            }
            egui::ScrollArea::vertical()
                .max_height(360.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for (i, a) in list.iter().enumerate() {
                        let info = a.info();
                        let state = self.action_state(*a);
                        let text = format!("{}  ·  {}", info.label, info.group);
                        let mut text = RichText::new(text);
                        if state.is_err() {
                            text = text.color(theme::text_dim());
                        }
                        let r = ui
                            .add(
                                egui::Button::selectable(i == self.palette.cursor, text)
                                    .shortcut_text(a.keys_text(ui.ctx()))
                                    .min_size(egui::vec2(ui.available_width(), 0.0)),
                            )
                            .on_hover_text(match state {
                                Ok(()) => info.hint.to_string(),
                                Err(why) => format!("{}\nNot now: {why}", info.hint),
                            });
                        if i == self.palette.cursor && (up || down) {
                            r.scroll_to_me(None);
                        }
                        if r.clicked() {
                            run = Some(*a);
                        }
                    }
                });
            ui.add_space(2.0);
            ui.label(
                RichText::new("Up and Down to move · Enter to run · Esc to close")
                    .size(10.5)
                    .color(theme::text_dim()),
            );
        });
        if modal.should_close() {
            self.palette.open = false;
        }
        if let Some(a) = run {
            self.palette.open = false;
            self.run_action(ctx, a);
        }
    }
}

#[cfg(test)]
mod docs_tests {
    use super::DOCS_URL;
    use std::path::Path;

    #[test]
    fn docs_url_points_to_existing_repo_file() {
        let rel = DOCS_URL
            .split("/blob/main/")
            .nth(1)
            .expect("DOCS_URL should point to /blob/main/<path>");
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        assert!(
            repo_root.join(rel).is_file(),
            "DOCS_URL target does not exist: {}",
            repo_root.join(rel).display()
        );
    }
}
