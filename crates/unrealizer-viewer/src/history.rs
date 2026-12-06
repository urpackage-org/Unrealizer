// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Undo and redo for the builders (Map Builder, Character and Weapon Mixer).
//!
//! Each builder hands its editable state to [`History::record`] once a frame.
//! A change is only recorded when the UI is settled (no mouse button held,
//! no text field focused), so one drag or one typed name is one undo step.
//! Snapshots are plain clones; the mixers share their loaded sources through
//! `Arc`, so a snapshot costs a few small vectors.

use eframe::egui;

/// How many steps each builder keeps.
const LIMIT: usize = 100;

pub struct History<T> {
    undo: Vec<T>,
    redo: Vec<T>,
    /// The last recorded state; `None` until the first `record`.
    current: Option<T>,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        History {
            undo: Vec::new(),
            redo: Vec::new(),
            current: None,
        }
    }
}

impl<T: Clone + PartialEq> History<T> {
    /// Remember `now` as a new step if it differs from the last one.
    pub fn record(&mut self, now: &T) {
        match &self.current {
            Some(c) if c == now => {}
            None => self.current = Some(now.clone()),
            Some(_) => {
                if let Some(prev) = self.current.replace(now.clone()) {
                    self.undo.push(prev);
                }
                if self.undo.len() > LIMIT {
                    self.undo.remove(0);
                }
                self.redo.clear();
            }
        }
    }

    /// The state to go back to, if there is one. `now` is the live state,
    /// which may hold an edit not recorded yet (it is recorded first, so
    /// redo brings it back).
    pub fn undo(&mut self, now: &T) -> Option<T> {
        self.record(now);
        let prev = self.undo.pop()?;
        if let Some(cur) = self.current.replace(prev.clone()) {
            self.redo.push(cur);
        }
        Some(prev)
    }

    /// The state undone last, if nothing changed since.
    pub fn redo(&mut self, now: &T) -> Option<T> {
        self.record(now);
        let next = self.redo.pop()?;
        if let Some(cur) = self.current.replace(next.clone()) {
            self.undo.push(cur);
        }
        Some(next)
    }

    pub fn can_undo(&self, now: &T) -> bool {
        !self.undo.is_empty() || self.current.as_ref().is_some_and(|c| c != now)
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Forget every step (a recipe or project was loaded from disk).
    pub fn clear(&mut self) {
        *self = History::default();
    }
}

/// What the user asked for this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Undo,
    Redo,
}

/// True when no drag or typing is in progress, so a change is complete.
pub fn settled(ctx: &egui::Context) -> bool {
    !ctx.input(|i| i.pointer.any_down()) && !ctx.egui_wants_keyboard_input()
}

pub const UNDO_SHORTCUT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Z);
pub const REDO_SHORTCUT: egui::KeyboardShortcut = egui::KeyboardShortcut::new(
    egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    egui::Key::Z,
);
pub const REDO_SHORTCUT_ALT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Y);

/// Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y, unless a text field has focus (it keeps
/// its own undo for the text being typed).
pub fn shortcut(ctx: &egui::Context) -> Option<Step> {
    if ctx.egui_wants_keyboard_input() {
        return None;
    }
    ctx.input_mut(|i| {
        if i.consume_shortcut(&REDO_SHORTCUT) || i.consume_shortcut(&REDO_SHORTCUT_ALT) {
            Some(Step::Redo)
        } else if i.consume_shortcut(&UNDO_SHORTCUT) {
            Some(Step::Undo)
        } else {
            None
        }
    })
}

/// The Undo / Redo buttons at the top of a builder.
pub fn buttons(ui: &mut egui::Ui, can_undo: bool, can_redo: bool) -> Option<Step> {
    let mut step = None;
    let ctx = ui.ctx().clone();
    ui.horizontal(|ui| {
        if ui
            .add_enabled(can_undo, egui::Button::new("⟲ Undo"))
            .on_hover_text(format!(
                "Take back the last change ({})",
                ctx.format_shortcut(&UNDO_SHORTCUT)
            ))
            .on_disabled_hover_text("Nothing to undo yet")
            .clicked()
        {
            step = Some(Step::Undo);
        }
        if ui
            .add_enabled(can_redo, egui::Button::new("⟳ Redo"))
            .on_hover_text(format!(
                "Bring back the change you undid ({})",
                ctx.format_shortcut(&REDO_SHORTCUT)
            ))
            .on_disabled_hover_text("Nothing to redo")
            .clicked()
        {
            step = Some(Step::Redo);
        }
    });
    step
}

/// Undo / Redo entries for a right-click menu.
pub fn menu_items(ui: &mut egui::Ui, can_undo: bool, can_redo: bool, step: &mut Option<Step>) {
    let ctx = ui.ctx().clone();
    if ui
        .add_enabled(
            can_undo,
            egui::Button::new("⟲ Undo").shortcut_text(ctx.format_shortcut(&UNDO_SHORTCUT)),
        )
        .clicked()
    {
        *step = Some(Step::Undo);
        ui.close();
    }
    if ui
        .add_enabled(
            can_redo,
            egui::Button::new("⟳ Redo").shortcut_text(ctx.format_shortcut(&REDO_SHORTCUT)),
        )
        .clicked()
    {
        *step = Some(Step::Redo);
        ui.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_and_redo_walk_the_steps() {
        let mut h = History::default();
        h.record(&1);
        h.record(&1);
        h.record(&2);
        h.record(&3);
        assert!(h.can_undo(&3));
        assert_eq!(h.undo(&3), Some(2));
        assert_eq!(h.undo(&2), Some(1));
        assert_eq!(h.undo(&1), None);
        assert!(h.can_redo());
        assert_eq!(h.redo(&1), Some(2));
        assert_eq!(h.redo(&2), Some(3));
        assert_eq!(h.redo(&3), None);
    }

    #[test]
    fn an_unrecorded_edit_is_undone_and_can_come_back() {
        let mut h = History::default();
        h.record(&"a");
        // The user typed "b" and pressed Undo before it settled.
        assert!(h.can_undo(&"b"));
        assert_eq!(h.undo(&"b"), Some("a"));
        assert_eq!(h.redo(&"a"), Some("b"));
    }

    #[test]
    fn a_new_edit_drops_the_redo_steps() {
        let mut h = History::default();
        h.record(&1);
        h.record(&2);
        assert_eq!(h.undo(&2), Some(1));
        h.record(&5);
        assert!(!h.can_redo());
        assert_eq!(h.redo(&5), None);
        assert_eq!(h.undo(&5), Some(1));
    }

    #[test]
    fn history_is_bounded() {
        let mut h = History::default();
        for i in 0..(LIMIT as i32 + 50) {
            h.record(&i);
        }
        let mut steps = 0;
        let mut now = LIMIT as i32 + 49;
        while let Some(prev) = h.undo(&now) {
            now = prev;
            steps += 1;
        }
        assert_eq!(steps, LIMIT);
    }
}
