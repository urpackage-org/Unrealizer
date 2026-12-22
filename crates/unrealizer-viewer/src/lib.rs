// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
#![warn(clippy::all)]

//! Unrealizer's 3D asset viewer: an Unreal-editor-styled egui + wgpu app.
//!
//! The pieces are separable so other tools can reuse them:
//! - [`scene`]: renderer-agnostic meshes ([`ViewMesh`]) placed in a [`Scene`]
//! - [`loaders`]: packages, UE1 `.3d` pairs and converted glTF → [`ViewMesh`]
//! - [`viewport::Viewport`]: an embeddable 3D viewport widget over any [`Scene`]
//! - [`photo`]: photo mode and scripted showcase renders
//! - [`theme`]: the editor look, for any egui tool that wants to match it
//! - [`print_panel::PrintPanel`]: the 3D printing export window
//! - [`app::ViewerApp`]: the full browser + viewport + details application

pub mod actions;
pub mod ai_setup;
pub mod anim;
pub mod app;
pub mod bridge;
pub mod browser;
pub mod builder;
pub mod camera;
pub mod details;
pub mod diagnostics;
pub mod export;
pub mod file_dialog;
mod floor_shadow;
pub mod gpu_guard;
pub mod history;
pub mod loaders;
pub mod mapbuilder;
pub mod material_picker;
pub mod movie;
pub mod photo;
pub mod port_panel;
pub mod prefs;
pub mod presets;
pub mod print_panel;
pub mod render;
pub mod saved;
pub mod scene;
pub mod script_editor;
pub mod theme;
pub mod updater;
pub mod viewport;
pub mod weapon_builder;

pub use app::ViewerApp;
pub use scene::{Scene, SceneModel, ViewMesh};
pub use viewport::Viewport;
