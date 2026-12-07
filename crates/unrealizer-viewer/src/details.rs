// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Interactive rows for the Details panel.
//!
//! Every item listed there follows the same pattern as the Content Browser
//! and Unreal's own Details panel: hover shows what it is and what a
//! double-click does, double-click runs the main action, and right-click
//! lists every action (so nothing depends on knowing the shortcut).

use std::sync::Arc;

use eframe::egui;

use crate::scene::{ViewImage, ViewMaterial};
use crate::theme;

/// Something the user asked for from the Details panel. Collected while the
/// panel draws and applied afterwards, when the app can be borrowed mutably.
#[derive(Debug, Clone)]
pub enum DetailsAction {
    /// Show an image from the current model in the texture view.
    ViewImage {
        image: Arc<ViewImage>,
        /// Which map of the material it is ("Base colour", "Normal map", ...).
        map: &'static str,
        material: String,
    },
    SaveImage(Arc<ViewImage>),
    PlayAnimation(usize),
    PlayAudio,
    StopAudio,
    /// Leave the texture view for the model it was opened from.
    BackToModel,
    Copy(String),
    ShowInBrowser,
    OpenFolder,
    ExportGltf,
}

/// A full-width row that highlights on hover and reports clicks, drawn
/// around `add_contents`.
pub fn clickable_row<R>(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    actionable: bool,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> (egui::Response, R) {
    let bg = ui.painter().add(egui::Shape::Noop);
    let inner = ui.horizontal(add_contents);
    let rect = inner
        .response
        .rect
        .with_max_x(ui.max_rect().right())
        .expand2(egui::vec2(2.0, 1.0));
    let resp = ui.interact(rect, ui.scope_id().with(id_salt), egui::Sense::click());
    if resp.hovered() || resp.context_menu_opened() {
        ui.painter()
            .set(bg, egui::Shape::rect_filled(rect, 2.0, theme::bg_hover()));
        if actionable {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }
    (resp, inner.inner)
}

/// A value label you can right-click to copy.
pub fn copyable_value(
    ui: &mut egui::Ui,
    text: impl Into<egui::WidgetText>,
    copy: String,
    actions: &mut Vec<DetailsAction>,
) -> egui::Response {
    let resp = ui.add(egui::Label::new(text).sense(egui::Sense::click()));
    resp.context_menu(|ui| {
        if ui.button("📋 Copy").clicked() {
            actions.push(DetailsAction::Copy(copy));
            ui.close();
        }
    });
    resp
}

/// The image maps a material slot carries, main one first.
pub fn material_maps(mat: &ViewMaterial) -> Vec<(&'static str, Arc<ViewImage>)> {
    let mut maps = Vec::new();
    if let Some(t) = &mat.texture {
        maps.push(("Texture", t.clone()));
    }
    if let Some(t) = &mat.normal_map {
        maps.push(("Normal map", t.clone()));
    }
    if let Some(t) = &mat.surface.metal_rough_map {
        maps.push(("Roughness/metal map", t.clone()));
    }
    if let Some(t) = &mat.surface.emissive_map {
        maps.push(("Glow map", t.clone()));
    }
    maps
}

/// The source line under an asset's name: right-click to copy it, find the
/// file in the Content Browser, or open its folder.
pub fn source_line(
    ui: &mut egui::Ui,
    source: &str,
    has_file: bool,
    actions: &mut Vec<DetailsAction>,
) {
    let resp = ui.add(
        egui::Label::new(
            egui::RichText::new(source)
                .color(theme::text_dim())
                .size(11.0),
        )
        .sense(egui::Sense::click()),
    );
    let hint = if has_file {
        "Double-click to show it in the Content Browser. Right-click for more."
    } else {
        "Right-click to copy."
    };
    let resp = resp.on_hover_text(hint);
    if has_file && resp.double_clicked() {
        actions.push(DetailsAction::ShowInBrowser);
    }
    resp.context_menu(|ui| {
        if has_file {
            if ui.button("🔍 Show in Content Browser").clicked() {
                actions.push(DetailsAction::ShowInBrowser);
                ui.close();
            }
            if ui.button("📂 Open containing folder").clicked() {
                actions.push(DetailsAction::OpenFolder);
                ui.close();
            }
        }
        if ui.button("📋 Copy").clicked() {
            actions.push(DetailsAction::Copy(source.to_string()));
            ui.close();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(name: &str) -> Arc<ViewImage> {
        Arc::new(ViewImage {
            name: name.into(),
            width: 1,
            height: 1,
            pixels: vec![0; 4],
        })
    }

    #[test]
    fn material_maps_lists_the_base_texture_first() {
        let mut mat = ViewMaterial::untextured("M", 0);
        assert!(material_maps(&mat).is_empty());
        mat.normal_map = Some(image("N"));
        mat.texture = Some(image("D"));
        mat.surface.emissive_map = Some(image("E"));
        let names: Vec<_> = material_maps(&mat)
            .into_iter()
            .map(|(map, img)| (map, img.name.clone()))
            .collect();
        assert_eq!(
            names,
            [
                ("Texture", "D".to_string()),
                ("Normal map", "N".to_string()),
                ("Glow map", "E".to_string()),
            ]
        );
    }
}
