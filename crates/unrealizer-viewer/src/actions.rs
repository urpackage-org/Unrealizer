// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! The viewer's action list: one entry per thing the user can do from the
//! menu bar, a keyboard shortcut or the action search (Ctrl+K). Menus,
//! shortcuts and search all read this list, so a label, hint or shortcut is
//! written once. `ViewerApp::action_state` says whether an action can run
//! now (and why not), `ViewerApp::run_action` runs it.

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers};

use crate::render::{BackdropPreset, ViewMode};
use crate::theme::ThemeKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    SearchActions,
    // Workspaces and panels.
    ShowViewer,
    ShowScript,
    ShowDetails,
    CharacterBuilder,
    MapBuilder,
    PhotoMode,
    WeaponBuilder,
    PortToUt2004,
    FindInBrowser,
    // File.
    OpenFile,
    OpenFolder,
    ExportGltf,
    Print3d,
    ClearViewport,
    Quit,
    // Edit (builders).
    Undo,
    Redo,
    // View.
    FrameAsset,
    ResetCamera,
    ToggleGrid,
    ToggleSkeleton,
    ToggleOutputLog,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Shading(ViewMode),
    Backdrop(BackdropPreset),
    Theme(ThemeKind),
    // Help.
    AiSetup,
    ReportProblem,
    OpenLogs,
    CheckUpdates,
    OpenDocs,
}

/// How an action is shown.
pub struct ActionInfo {
    /// Menu bar / search group.
    pub group: &'static str,
    pub label: String,
    /// One line on what it does, shown on hover and in search.
    pub hint: &'static str,
    /// Pressed anywhere in the viewer (unless a text field has the keys).
    pub shortcut: Option<KeyboardShortcut>,
    /// Shortcut handled by a panel itself (shown, not dispatched globally).
    pub panel_keys: Option<&'static str>,
}

const fn cmd(key: Key) -> KeyboardShortcut {
    KeyboardShortcut::new(Modifiers::COMMAND, key)
}

pub const SEARCH_SHORTCUT: KeyboardShortcut = cmd(Key::K);

impl Action {
    /// Every action, in menu order.
    pub fn all() -> Vec<Action> {
        let mut out = vec![
            Action::SearchActions,
            Action::ShowViewer,
            Action::ShowScript,
            Action::ShowDetails,
            Action::CharacterBuilder,
            Action::MapBuilder,
            Action::PhotoMode,
            Action::WeaponBuilder,
            Action::PortToUt2004,
            Action::OpenFile,
            Action::OpenFolder,
            Action::ExportGltf,
            Action::Print3d,
            Action::ClearViewport,
            Action::Quit,
            Action::Undo,
            Action::Redo,
            Action::FindInBrowser,
            Action::FrameAsset,
            Action::ResetCamera,
            Action::ToggleGrid,
            Action::ToggleSkeleton,
            Action::ToggleOutputLog,
            Action::ZoomIn,
            Action::ZoomOut,
            Action::ZoomReset,
        ];
        out.extend(ViewMode::ALL.into_iter().map(Action::Shading));
        out.extend(BackdropPreset::ALL.into_iter().map(Action::Backdrop));
        out.extend(ThemeKind::ALL.into_iter().map(Action::Theme));
        out.extend([
            Action::AiSetup,
            Action::ReportProblem,
            Action::OpenLogs,
            Action::CheckUpdates,
            Action::OpenDocs,
        ]);
        out
    }

    pub fn info(self) -> ActionInfo {
        let (group, label, hint, shortcut, panel_keys): (
            &str,
            String,
            &str,
            Option<KeyboardShortcut>,
            Option<&str>,
        ) = match self {
            Action::SearchActions => (
                "Help",
                "Search actions…".into(),
                "Find any command by name and run it",
                Some(SEARCH_SHORTCUT),
                None,
            ),
            Action::ShowViewer => (
                "Window",
                "👁 Viewer".into(),
                "Browse, view and convert assets",
                Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Num1)),
                None,
            ),
            Action::ShowScript => (
                "Window",
                "📜 UnrealScript".into(),
                "Read, edit and compile UnrealScript",
                Some(KeyboardShortcut::new(Modifiers::COMMAND, Key::Num2)),
                None,
            ),
            Action::ShowDetails => (
                "Tools",
                "☰ Details".into(),
                "What the open asset holds",
                None,
                None,
            ),
            Action::CharacterBuilder => (
                "Tools",
                "🔨 Character Builder".into(),
                "Mix body parts from any loaded characters",
                None,
                None,
            ),
            Action::MapBuilder => (
                "Tools",
                "🗺 Map Builder".into(),
                "Lay out a map and export it for UT99 or UT2004",
                None,
                None,
            ),
            Action::PhotoMode => (
                "Tools",
                "📷 Photo Mode".into(),
                "Pose, light and render a showcase image",
                None,
                None,
            ),
            Action::WeaponBuilder => (
                "Tools",
                "🔫 Weapon Builder".into(),
                "Mix weapon parts and projectiles",
                None,
                None,
            ),
            Action::PortToUt2004 => (
                "Tools",
                "Port to UT2004".into(),
                "Calibrate, verify, and stage a character for UT2004",
                None,
                None,
            ),
            Action::FindInBrowser => (
                "Edit",
                "🔍 Search assets".into(),
                "Jump to the Content Browser search box",
                Some(cmd(Key::F)),
                None,
            ),
            Action::OpenFile => (
                "File",
                "📂 Open File…".into(),
                "Choose a game package, 3D model, texture, sound, or recipe to open",
                Some(cmd(Key::O)),
                None,
            ),
            Action::OpenFolder => (
                "File",
                "🗁 Open Folder…".into(),
                "Choose a game or asset folder to browse in the Content Browser",
                Some(KeyboardShortcut::new(
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    Key::O,
                )),
                None,
            ),
            Action::ExportGltf => (
                "File",
                "💾 Export 3D Model (glTF)".into(),
                "Export the open 3D model (with any texture and material edits) to glTF",
                Some(cmd(Key::E)),
                None,
            ),
            Action::Print3d => (
                "File",
                "⬇ 3D Print…".into(),
                "Export the open asset for a 3D printer (STL / 3MF / OBJ)",
                Some(cmd(Key::P)),
                None,
            ),
            Action::ClearViewport => (
                "File",
                "Clear viewport".into(),
                "Close the open asset",
                None,
                None,
            ),
            Action::Quit => (
                "File",
                "Quit".into(),
                "Close Unrealizer",
                Some(cmd(Key::Q)),
                None,
            ),
            Action::Undo => (
                "Edit",
                "⟲ Undo".into(),
                "Take back the last change in the open builder",
                None,
                Some("Ctrl+Z"),
            ),
            Action::Redo => (
                "Edit",
                "⟳ Redo".into(),
                "Bring back the change you undid in the open builder",
                None,
                Some("Ctrl+Shift+Z"),
            ),
            Action::FrameAsset => (
                "View",
                "⛶ Frame asset".into(),
                "Fit the asset in the viewport",
                None,
                Some("F"),
            ),
            Action::ResetCamera => (
                "View",
                "⟲ Reset camera".into(),
                "Put the camera back where it started",
                None,
                None,
            ),
            Action::ToggleGrid => (
                "View",
                "Grid".into(),
                "Show or hide the floor grid",
                None,
                None,
            ),
            Action::ToggleSkeleton => (
                "View",
                "Skeleton".into(),
                "Show or hide the bones of a character",
                None,
                None,
            ),
            Action::ToggleOutputLog => (
                "View",
                "📋 Activity Log".into(),
                "Show or hide the bottom Activity Log panel",
                None,
                None,
            ),
            Action::ZoomIn => (
                "View",
                "UI Scale: Larger".into(),
                "Make the whole interface larger",
                Some(cmd(Key::Equals)),
                None,
            ),
            Action::ZoomOut => (
                "View",
                "UI Scale: Smaller".into(),
                "Make the whole interface smaller",
                Some(cmd(Key::Minus)),
                None,
            ),
            Action::ZoomReset => (
                "View",
                "UI Scale: 100%".into(),
                "Set the interface back to 100%",
                Some(cmd(Key::Num0)),
                None,
            ),
            Action::Shading(mode) => (
                "View",
                format!("Shading: {}", mode.label()),
                "How the viewport shades the model",
                None,
                None,
            ),
            Action::Backdrop(preset) => (
                "View",
                format!("Backdrop: {}", preset.label()),
                "The viewport background",
                None,
                None,
            ),
            Action::Theme(kind) => (
                "Theme",
                format!("Theme: {}", kind.label()),
                "Interface colours",
                None,
                None,
            ),
            Action::AiSetup => (
                "Help",
                "⚙ AI Assistant Setup…".into(),
                "Copy ready-to-use MCP config for Claude, Cursor, VS Code, Antigravity, opencode, Qoder or Jan",
                None,
                None,
            ),
            Action::ReportProblem => (
                "Help",
                "🐞 Report a Problem…".into(),
                "Review and share details of a bug",
                None,
                None,
            ),
            Action::OpenLogs => (
                "Help",
                "📂 Open Logs Folder".into(),
                "Show the viewer's log files",
                None,
                None,
            ),
            Action::CheckUpdates => (
                "Help",
                "🔄 Check for Updates".into(),
                "Look for a newer release",
                None,
                None,
            ),
            Action::OpenDocs => (
                "Help",
                "📖 User guide".into(),
                "Open the user guide in your browser",
                None,
                None,
            ),
        };
        ActionInfo {
            group,
            label,
            hint,
            shortcut,
            panel_keys,
        }
    }

    /// Shortcut text for menus and search ("Ctrl+K", or "F").
    pub fn keys_text(self, ctx: &egui::Context) -> String {
        let info = self.info();
        match (info.shortcut, info.panel_keys) {
            // egui spells these keys out ("Ctrl+Equals"); show the symbol.
            (Some(s), _) => ctx
                .format_shortcut(&s)
                .replace("Equals", "=")
                .replace("Minus", "-")
                .replace("Plus", "+"),
            (None, Some(k)) => k.to_string(),
            _ => String::new(),
        }
    }
}

/// Search score for `query` against an action (higher is better), or
/// `None` when some word of the query is missing.
pub fn score(query: &str, info: &ActionInfo) -> Option<u32> {
    let label = strip_icon(&info.label).to_lowercase();
    let group = info.group.to_lowercase();
    let hint = info.hint.to_lowercase();
    let mut total = 0;
    for word in query.split_whitespace() {
        let w = word.to_lowercase();
        let s = if label.starts_with(&w) {
            40
        } else if label.split([' ', ':', '/']).any(|p| p.starts_with(&w)) {
            30
        } else if label.contains(&w) {
            20
        } else if group.starts_with(&w) {
            10
        } else if hint.contains(&w) {
            5
        } else {
            return None;
        };
        total += s;
    }
    Some(total)
}

/// The label without a leading icon glyph.
pub fn strip_icon(label: &str) -> &str {
    let mut chars = label.char_indices();
    match chars.next() {
        Some((_, c)) if !c.is_alphanumeric() && label[c.len_utf8()..].starts_with(' ') => {
            label[c.len_utf8()..].trim_start()
        }
        _ => label,
    }
}

/// Actions matching `query`, best first; with no query, every action in
/// menu order after the recently used ones.
pub fn search(query: &str, recent: &[Action]) -> Vec<Action> {
    let all = Action::all();
    if query.trim().is_empty() {
        let mut out: Vec<Action> = recent.to_vec();
        out.extend(all.into_iter().filter(|a| !recent.contains(a)));
        return out;
    }
    let mut hits: Vec<(u32, usize, Action)> = all
        .into_iter()
        .enumerate()
        .filter_map(|(i, a)| score(query, &a.info()).map(|s| (s, i, a)))
        .collect();
    // Best score first, then menu order; recent actions win a tie.
    hits.sort_by_key(|(s, i, a)| (std::cmp::Reverse(*s), !recent.contains(a), *i));
    hits.into_iter().map(|(_, _, a)| a).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_a_label_and_hint_and_unique_shortcut() {
        let mut seen = Vec::new();
        for a in Action::all() {
            let info = a.info();
            assert!(!info.label.is_empty(), "{a:?}");
            assert!(!info.hint.is_empty(), "{a:?}");
            if let Some(s) = info.shortcut {
                assert!(!seen.contains(&s), "{a:?} reuses a shortcut");
                seen.push(s);
            }
        }
    }

    #[test]
    fn search_finds_by_label_word_and_hint() {
        assert_eq!(search("map", &[])[0], Action::MapBuilder);
        assert_eq!(search("undo", &[])[0], Action::Undo);
        assert!(search("wire", &[]).contains(&Action::Shading(ViewMode::Wireframe)));
        assert!(search("printer", &[]).contains(&Action::Print3d));
        assert!(search("zzzz", &[]).is_empty());
    }

    #[test]
    fn empty_search_puts_recent_first() {
        let list = search("", &[Action::PhotoMode]);
        assert_eq!(list[0], Action::PhotoMode);
        assert_eq!(list.len(), Action::all().len());
    }

    #[test]
    fn icons_are_stripped_for_matching() {
        assert_eq!(strip_icon("🗺 Map Builder"), "Map Builder");
        assert_eq!(strip_icon("Grid"), "Grid");
    }
}
