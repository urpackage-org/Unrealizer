// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE3 material -> diffuse, normal, opacity, blend mode, two-sided, and unlit lookup.
//!
//! A `Material`'s `DiffuseColor`, `Normal`, `EmissiveColor`, `Opacity`, and
//! `OpacityMask` inputs are tagged structs whose `Expression` points at a
//! material-expression export; textures are reached by following expression
//! inputs (`A`, `B`, `Input`, ...). When the graph yields nothing,
//! `ReferencedTextures` is searched by channel naming conventions. A
//! `MaterialInstanceConstant` overrides textures via `TextureParameterValues`
//! and surface flags via `BasePropertyOverrides`, inheriting unresolved fields
//! from its `Parent`.

use crate::assets::common::{export_class_name, object_name, PkgReader};
use crate::ir::material::BlendMode;
use crate::package::{ObjectRef, Package};

use super::props::{self, PropTag};

const MAX_DEPTH: usize = 8;

/// Resolved surface flags and texture references extracted from a UE3
/// `Material` or `MaterialInstanceConstant` export.
#[derive(Debug, Clone)]
pub struct Ue3MaterialInfo {
    pub name: String,
    pub blend_mode: BlendMode,
    pub two_sided: bool,
    pub alpha_cutoff: f32,
    pub unlit: bool,
    pub diffuse_ref: Option<i32>,
    pub normal_ref: Option<i32>,
    pub emissive_ref: Option<i32>,
    pub opacity_ref: Option<i32>,
    /// Diffuse/albedo tint from `*Diffuse*Color*` / `*BaseColor*` / `*Tint*` vector parameters.
    pub base_color_tint: Option<[f32; 4]>,
    /// Colour of the emissive map (a `*Emissive*Color*` vector parameter,
    /// HDR). UT3 character materials use the map's red channel as the
    /// glow mask times this colour.
    pub emissive_color: Option<[f32; 3]>,
    pub parent_ref: Option<i32>,
    /// Texture parameter overrides of a material instance: `(name, texture)`.
    pub texture_params: Vec<(String, i32)>,
    pub is_instance: bool,
    pub has_blend_override: bool,
    pub has_two_sided_override: bool,
    pub has_cutoff_override: bool,
    pub has_unlit_override: bool,
    pub summary: String,
}

impl Default for Ue3MaterialInfo {
    fn default() -> Self {
        Self {
            name: String::new(),
            blend_mode: BlendMode::Opaque,
            two_sided: false,
            alpha_cutoff: 0.3333,
            unlit: false,
            diffuse_ref: None,
            normal_ref: None,
            emissive_ref: None,
            opacity_ref: None,
            base_color_tint: None,
            emissive_color: None,
            parent_ref: None,
            texture_params: Vec::new(),
            is_instance: false,
            has_blend_override: false,
            has_two_sided_override: false,
            has_cutoff_override: false,
            has_unlit_override: false,
            summary: String::new(),
        }
    }
}

impl Ue3MaterialInfo {
    /// Merge `parent`'s base settings under `self`'s child overrides.
    pub fn with_parent(mut self, parent: &Self) -> Self {
        if self.diffuse_ref.is_none() {
            self.diffuse_ref = parent.diffuse_ref;
        }
        if self.normal_ref.is_none() {
            self.normal_ref = parent.normal_ref;
        }
        if self.emissive_ref.is_none() {
            self.emissive_ref = parent.emissive_ref;
        }
        if self.opacity_ref.is_none() {
            self.opacity_ref = parent.opacity_ref;
        }
        if self.base_color_tint.is_none() {
            self.base_color_tint = parent.base_color_tint;
        }
        if self.emissive_color.is_none() {
            self.emissive_color = parent.emissive_color;
        }
        if self.is_instance {
            if !self.has_blend_override {
                self.blend_mode = parent.blend_mode;
                self.has_blend_override = parent.has_blend_override;
            }
            if !self.has_two_sided_override {
                self.two_sided = parent.two_sided;
                self.has_two_sided_override = parent.has_two_sided_override;
            }
            if !self.has_cutoff_override {
                self.alpha_cutoff = parent.alpha_cutoff;
                self.has_cutoff_override = parent.has_cutoff_override;
            }
            if !self.has_unlit_override {
                self.unlit = parent.unlit;
                self.has_unlit_override = parent.has_unlit_override;
            }
        }
        self.summary = format_summary(&self);
        self
    }
}

fn format_summary(info: &Ue3MaterialInfo) -> String {
    let mut parts = vec![format!("{} blend={:?}", info.name, info.blend_mode)];
    if info.two_sided {
        parts.push("TwoSided".into());
    }
    if info.unlit {
        parts.push("Unlit".into());
    }
    if info.blend_mode == BlendMode::Masked {
        parts.push(format!("clip={:.3}", info.alpha_cutoff));
    }
    parts.join(" ")
}

/// Material instance classes: all of them override a `Parent` with parameters.
fn is_material_instance(class: &str) -> bool {
    [
        "MaterialInstanceConstant",
        "MaterialInstanceTimeVarying",
        "MaterialInstance",
    ]
    .iter()
    .any(|c| class.eq_ignore_ascii_case(c))
}

/// Read a single UE3 `Material` / material instance export without
/// following `Parent` hops (used by callers walking cross-package chains).
pub fn read_material_info_single(
    pkg: &Package,
    data: &[u8],
    reference: i32,
) -> Option<Ue3MaterialInfo> {
    let export_idx = usize::try_from(reference)
        .ok()
        .and_then(|u| u.checked_sub(1))?;
    let export = pkg.exports.get(export_idx)?;
    let class = export_class_name(pkg, export);
    let is_instance = is_material_instance(&class);
    if !is_instance && !class.eq_ignore_ascii_case("Material") {
        return None;
    }
    let bytes = export_bytes(pkg, data, reference)?;
    let tags = tagged(pkg, bytes.get(net_index_len(pkg)..)?)?; // skip NetIndex

    let mut info = Ue3MaterialInfo {
        name: export.object_name.clone(),
        is_instance,
        ..Default::default()
    };

    if is_instance {
        let mut params = Vec::new();
        for (tag, payload) in &tags {
            match tag.name.as_str() {
                "Parent" => info.parent_ref = object_value(pkg, payload).filter(|&v| v != 0),
                "TextureParameterValues" => params = texture_parameters(pkg, payload),
                "VectorParameterValues" => {
                    let vparams = vector_parameters(pkg, payload);
                    info.emissive_color = vparams
                        .iter()
                        .find(|(n, _)| {
                            let n = n.to_ascii_lowercase();
                            n.contains("emissive") && (n.contains("color") || n.contains("colour"))
                        })
                        .map(|(_, c)| [c[0], c[1], c[2]]);
                    info.base_color_tint = vparams
                        .iter()
                        .find(|(n, _)| {
                            let nl = n.to_ascii_lowercase();
                            matches!(
                                nl.as_str(),
                                "diffuse"
                                    | "diffusecolor"
                                    | "diffuse_color"
                                    | "basecolor"
                                    | "base_color"
                                    | "albedo"
                                    | "tint"
                                    | "color"
                            )
                        })
                        .map(|(_, c)| [c[0], c[1], c[2], 1.0]);
                }
                "BasePropertyOverrides" => {
                    if let Some(sub) = tagged(pkg, payload) {
                        let bpo_flag = |k: &str| {
                            sub.iter()
                                .find(|(t, _)| t.name == k)
                                .map(|(t, _)| t.bool_value)
                                .unwrap_or(false)
                        };
                        for (st, sp) in &sub {
                            if st.name == "BlendMode" && bpo_flag("bOverride_BlendMode") {
                                if let Some(bm) = parse_ue3_blend(pkg, st, sp) {
                                    info.blend_mode = bm;
                                    info.has_blend_override = true;
                                }
                            } else if st.name == "TwoSided" && bpo_flag("bOverride_TwoSided") {
                                info.two_sided = st.bool_value;
                                info.has_two_sided_override = true;
                            } else if st.name == "OpacityMaskClipValue"
                                && bpo_flag("bOverride_OpacityMaskClipValue")
                            {
                                if let Some(v) = f32_value(pkg, sp) {
                                    info.alpha_cutoff = v.clamp(0.0, 1.0);
                                    info.has_cutoff_override = true;
                                }
                            } else if st.name == "LightingModel"
                                && bpo_flag("bOverride_LightingModel")
                            {
                                if let Some(unlit) = parse_ue3_unlit(pkg, st, sp) {
                                    info.unlit = unlit;
                                    info.has_unlit_override = true;
                                }
                            }
                        }
                    }
                }
                "BlendMode" => {
                    if let Some(bm) = parse_ue3_blend(pkg, tag, payload) {
                        info.blend_mode = bm;
                        info.has_blend_override = true;
                    }
                }
                "TwoSided" => {
                    info.two_sided = tag.bool_value;
                    info.has_two_sided_override = true;
                }
                "OpacityMaskClipValue" => {
                    if let Some(v) = f32_value(pkg, payload) {
                        info.alpha_cutoff = v.clamp(0.0, 1.0);
                        info.has_cutoff_override = true;
                    }
                }
                _ => {}
            }
        }
        info.diffuse_ref = pick_instance_param(pkg, &params, Channel::Diffuse);
        info.normal_ref = pick_instance_param(pkg, &params, Channel::Normal);
        info.emissive_ref = pick_instance_param(pkg, &params, Channel::Emissive);
        info.opacity_ref = pick_instance_param(pkg, &params, Channel::Opacity);
        info.texture_params = params;
    } else {
        let mut referenced = Vec::new();
        let mut has_diffuse_input = false;
        for (tag, payload) in &tags {
            match tag.name.as_str() {
                "BlendMode" => {
                    if let Some(bm) = parse_ue3_blend(pkg, tag, payload) {
                        info.blend_mode = bm;
                        info.has_blend_override = true;
                    }
                }
                "TwoSided" => {
                    info.two_sided = tag.bool_value;
                    info.has_two_sided_override = true;
                }
                "OpacityMaskClipValue" => {
                    if let Some(v) = f32_value(pkg, payload) {
                        info.alpha_cutoff = v.clamp(0.0, 1.0);
                        info.has_cutoff_override = true;
                    }
                }
                "LightingModel" => {
                    if let Some(unlit) = parse_ue3_unlit(pkg, tag, payload) {
                        info.unlit = unlit;
                        info.has_unlit_override = true;
                    }
                }
                "DiffuseColor" => {
                    has_diffuse_input = true;
                    info.diffuse_ref = input_expression(pkg, payload)
                        .and_then(|e| channel_sample(pkg, data, e, Channel::Diffuse, 1));
                }
                "Normal" => {
                    info.normal_ref = input_expression(pkg, payload)
                        .and_then(|e| channel_sample(pkg, data, e, Channel::Normal, 1));
                }
                "EmissiveColor" => {
                    info.emissive_ref = input_expression(pkg, payload)
                        .and_then(|e| channel_sample(pkg, data, e, Channel::Emissive, 1));
                }
                "ReferencedTextures" => referenced = obj_array(pkg, payload),
                _ => {}
            }
        }
        info.opacity_ref = opacity_inputs(pkg, data, &tags, info.blend_mode).0;
        if info.diffuse_ref.is_none() {
            info.diffuse_ref = referenced
                .iter()
                .copied()
                .find(|&t| Channel::Diffuse.looks_like(pkg, t))
                .or_else(|| (!has_diffuse_input).then_some(info.emissive_ref).flatten())
                .or_else(|| referenced.first().copied());
        }
        if info.normal_ref.is_none() {
            info.normal_ref = referenced
                .iter()
                .copied()
                .find(|&t| Channel::Normal.looks_like(pkg, t));
        }
        if !info.has_unlit_override && !has_diffuse_input && info.emissive_ref.is_some() {
            info.unlit = true;
        }
    }

    info.summary = format_summary(&info);
    Some(info)
}

/// Resolve UE3 material metadata following in-package `Parent` chains up to `MAX_DEPTH`.
pub fn read_material_info(pkg: &Package, data: &[u8], reference: i32) -> Option<Ue3MaterialInfo> {
    let mut chain = vec![read_material_info_single(pkg, data, reference)?];
    let mut next = chain[0].parent_ref;
    for _ in 0..MAX_DEPTH {
        let Some(p_ref) = next.filter(|&r| r > 0) else {
            break;
        };
        let Some(parent) = read_material_info_single(pkg, data, p_ref) else {
            break;
        };
        next = parent.parent_ref;
        chain.push(parent);
    }
    // Instance parameters the names did not place go where the base
    // material's graph wires them.
    if chain.len() > 1 && !chain[chain.len() - 1].is_instance {
        let base = reference_of_base(&chain, reference);
        let blend = chain
            .iter()
            .find(|i| i.has_blend_override)
            .map_or(BlendMode::Opaque, |i| i.blend_mode);
        let apply = wired_params(pkg, data, base, blend);
        for info in &mut chain {
            apply(pkg, info);
        }
    }
    let mut merged = chain.pop().expect("non-empty chain");
    while let Some(child) = chain.pop() {
        merged = child.with_parent(&merged);
    }
    Some(merged)
}

/// Read the base graph once. Apply it to each hop with that hop's own package.
pub(crate) fn wired_params(
    pkg: &Package,
    data: &[u8],
    base: i32,
    blend: BlendMode,
) -> impl Fn(&Package, &mut Ue3MaterialInfo) {
    let [diffuse, normal, emissive] = [Channel::Diffuse, Channel::Normal, Channel::Emissive]
        .map(|ch| channel_param_names(pkg, data, base, ch));
    let (opacity, names) = export_bytes(pkg, data, base)
        .and_then(|b| b.get(net_index_len(pkg)..))
        .and_then(|b| tagged(pkg, b))
        .map(|tags| opacity_inputs(pkg, data, &tags, blend))
        .unwrap_or_default();
    move |owner, info| {
        if !info.is_instance {
            info.opacity_ref = opacity;
            return;
        }
        for (slot, wired) in [
            (&mut info.diffuse_ref, &diffuse),
            (&mut info.normal_ref, &normal),
            (&mut info.emissive_ref, &emissive),
        ] {
            if slot.is_none() {
                *slot = pick_wired_param(&info.texture_params, wired);
            }
        }
        if info.opacity_ref.is_none() {
            info.opacity_ref = names.iter().find_map(|name| {
                info.texture_params
                    .iter()
                    .find(|(n, tex)| {
                        n.eq_ignore_ascii_case(name) && !is_placeholder_texture(owner, *tex)
                    })
                    .map(|(_, tex)| *tex)
            });
        }
    }
}

/// An instance can override the blend mode after the base inputs were read.
fn opacity_inputs(
    pkg: &Package,
    data: &[u8],
    tags: &Tagged<'_>,
    blend: BlendMode,
) -> (Option<i32>, Vec<String>) {
    let inputs = if blend == BlendMode::Masked {
        ["OpacityMask", "Opacity"]
    } else {
        ["Opacity", "OpacityMask"]
    };
    let mut names = Vec::new();
    for input in inputs {
        let Some(expr) = tags
            .iter()
            .find(|(tag, _)| tag.name == input)
            .and_then(|(_, payload)| input_expression(pkg, payload))
        else {
            continue;
        };
        let mut samples = Vec::new();
        samples_in_expression(pkg, data, expr, 1, &mut Vec::new(), &mut samples);
        if let Some((name, tex)) = pick_channel_sample(&samples, Channel::Opacity, |t| {
            Channel::Opacity.looks_like(pkg, t)
        }) {
            if !name.is_empty() {
                names.push(name.clone());
            }
            if !is_placeholder_texture(pkg, *tex) {
                return (Some(*tex), names);
            }
        }
    }
    (None, names)
}

/// The base material's reference: the last `parent_ref` of the chain.
fn reference_of_base(chain: &[Ue3MaterialInfo], reference: i32) -> i32 {
    chain
        .iter()
        .rev()
        .skip(1)
        .find_map(|i| i.parent_ref)
        .unwrap_or(reference)
}

/// Name of the texture parameter base material `reference` samples for
/// `channel` (none when that sample is not a parameter).
fn channel_param_names(
    pkg: &Package,
    data: &[u8],
    reference: i32,
    channel: Channel,
) -> Vec<String> {
    let Some(tags) = export_bytes(pkg, data, reference)
        .and_then(|b| b.get(net_index_len(pkg)..))
        .and_then(|b| tagged(pkg, b))
    else {
        return Vec::new();
    };
    let (mut seen, mut samples) = (Vec::new(), Vec::new());
    for (tag, payload) in &tags {
        if tag.name == channel.input() {
            if let Some(e) = input_expression(pkg, payload) {
                samples_in_expression(pkg, data, e, 1, &mut seen, &mut samples);
            }
        }
    }
    // Only the sample the base material itself takes for the channel: an
    // instance that overrides another parameter of the input (a colour mask)
    // keeps the parent's skin.
    pick_channel_sample(&samples, channel, |t| channel.looks_like(pkg, t))
        .map(|(name, _)| name.clone())
        .filter(|n| !n.is_empty())
        .into_iter()
        .collect()
}

/// The first instance parameter that is one of the `wired` parameter names.
fn pick_wired_param(params: &[(String, i32)], wired: &[String]) -> Option<i32> {
    wired.iter().find_map(|w| {
        params
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(w))
            .map(|(_, tex)| *tex)
    })
}

/// Object reference of the diffuse texture of material `reference` (an
/// export of `pkg`), if one can be found.
pub fn diffuse_texture(pkg: &Package, data: &[u8], reference: i32) -> Option<i32> {
    channel_ref(pkg, data, reference, Channel::Diffuse, 0)
}

/// Object reference of the normal map of material `reference`, if any.
pub fn normal_texture(pkg: &Package, data: &[u8], reference: i32) -> Option<i32> {
    channel_ref(pkg, data, reference, Channel::Normal, 0)
}

#[derive(Clone, Copy, PartialEq)]
enum Channel {
    Diffuse,
    Normal,
    Emissive,
    Opacity,
}

impl Channel {
    /// The material input property.
    fn input(self) -> &'static str {
        match self {
            Channel::Diffuse => "DiffuseColor",
            Channel::Normal => "Normal",
            Channel::Emissive => "EmissiveColor",
            Channel::Opacity => "OpacityMask",
        }
    }

    /// Whether a texture parameter is named for this channel, in full or by
    /// the one-letter texture suffix.
    fn is_param_name(self, name: &str) -> bool {
        let n = name.to_ascii_lowercase();
        match self {
            Channel::Diffuse => n == "d" || n.contains("diffuse"),
            Channel::Normal => n == "n" || n.contains("normal"),
            Channel::Emissive => n == "e" || n.contains("emissive"),
            Channel::Opacity => n == "o" || n.contains("opacity"),
        }
    }

    /// Whether texture `reference` is named like this channel's texture.
    fn looks_like(self, pkg: &Package, reference: i32) -> bool {
        let name = object_name(pkg, ObjectRef::from_raw(reference));
        self.name_looks_like(&name)
    }

    /// Name test behind [`Channel::looks_like`]. Trailing digits (`_D01`,
    /// `_N2`) are variant numbers, so they are dropped before the suffix test;
    /// specular suffixes (`_S01`, `_SP01`, `_Spec`) never match any channel.
    fn name_looks_like(self, name: &str) -> bool {
        let name = name.to_ascii_lowercase();
        let stem = name.trim_end_matches(|c: char| c.is_ascii_digit());
        match self {
            Channel::Diffuse => {
                stem.ends_with("_d") || name.contains("diffuse") || name.contains("_d_")
            }
            Channel::Normal => {
                stem.ends_with("_n") || name.contains("normal") || name.contains("_n_")
            }
            Channel::Emissive => {
                stem.ends_with("_e") || name.contains("emissive") || name.contains("glow")
            }
            Channel::Opacity => {
                stem.ends_with("_a")
                    || stem.ends_with("_alpha")
                    || name.contains("opacity")
                    || name.contains("alphamask")
            }
        }
    }
}

fn pick_instance_param(pkg: &Package, params: &[(String, i32)], channel: Channel) -> Option<i32> {
    let matched = match channel {
        Channel::Diffuse => params.iter().find(|(n, tex)| {
            let nl = n.to_ascii_lowercase();
            nl.contains("diffuse") || nl.contains("basecolor") || channel.looks_like(pkg, *tex)
        }),
        Channel::Normal => params.iter().find(|(n, tex)| {
            n.to_ascii_lowercase().contains("normal") || channel.looks_like(pkg, *tex)
        }),
        Channel::Emissive => params.iter().find(|(n, tex)| {
            let nl = n.to_ascii_lowercase();
            nl.contains("emissive") || nl.contains("glow") || channel.looks_like(pkg, *tex)
        }),
        Channel::Opacity => params.iter().find(|(n, tex)| {
            let nl = n.to_ascii_lowercase();
            (nl.contains("opacity")
                || nl.contains("alphamask")
                || nl == "alpha"
                || nl == "alpha_mask"
                || channel.looks_like(pkg, *tex))
                && !is_placeholder_texture(pkg, *tex)
        }),
    };
    matched.map(|(_, tex)| *tex)
}

fn enum_text(pkg: &Package, tag: &PropTag, payload: &[u8]) -> Option<String> {
    let mut r = PkgReader::new(payload, pkg);
    props::read_enum_value(&mut r, pkg, tag).ok()
}

fn parse_ue3_blend(pkg: &Package, tag: &PropTag, payload: &[u8]) -> Option<BlendMode> {
    let raw = enum_text(pkg, tag, payload)?;
    let up = raw.to_ascii_uppercase();
    if up.contains("MASKED") || up.contains("SOFTMASKED") {
        return Some(BlendMode::Masked);
    }
    if up.contains("TRANSLUCENT") || up.contains("ALPHACOMPOSITE") {
        return Some(BlendMode::Translucent);
    }
    if up.contains("ADDITIVE") {
        return Some(BlendMode::Additive);
    }
    if up.contains("MODULATE") {
        return Some(BlendMode::Modulate);
    }
    if up.contains("OPAQUE") {
        return Some(BlendMode::Opaque);
    }
    match raw.trim().parse::<u8>().ok()? {
        0 => Some(BlendMode::Opaque),
        1 | 6 => Some(BlendMode::Masked),
        2 | 7 | 8 => Some(BlendMode::Translucent),
        3 => Some(BlendMode::Additive),
        4 | 5 => Some(BlendMode::Modulate),
        _ => None,
    }
}

fn parse_ue3_unlit(pkg: &Package, tag: &PropTag, payload: &[u8]) -> Option<bool> {
    let raw = enum_text(pkg, tag, payload)?;
    let up = raw.to_ascii_uppercase();
    if up.contains("UNLIT") {
        return Some(true);
    }
    if up.contains("PHONG") || up.contains("NONDIRECTIONAL") {
        return Some(false);
    }
    match raw.trim().parse::<u8>().ok()? {
        2 => Some(true),
        0 | 1 => Some(false),
        _ => None,
    }
}

fn f32_value(pkg: &Package, payload: &[u8]) -> Option<f32> {
    let raw: [u8; 4] = payload.get(..4)?.try_into().ok()?;
    Some(if pkg.reverse_bytes {
        f32::from_be_bytes(raw)
    } else {
        f32::from_le_bytes(raw)
    })
}

fn channel_ref(
    pkg: &Package,
    data: &[u8],
    reference: i32,
    channel: Channel,
    depth: usize,
) -> Option<i32> {
    if depth > MAX_DEPTH {
        return None;
    }
    let export_idx = usize::try_from(reference)
        .ok()
        .and_then(|u| u.checked_sub(1))?;
    let export = pkg.exports.get(export_idx)?;
    let class = export_class_name(pkg, export);
    let bytes = export_bytes(pkg, data, reference)?;
    let tags = tagged(pkg, bytes.get(net_index_len(pkg)..)?)?; // skip NetIndex

    if is_material_instance(&class) {
        let mut parent = None;
        let mut params = Vec::new();
        for (tag, payload) in &tags {
            match tag.name.as_str() {
                "Parent" => parent = object_value(pkg, payload),
                "TextureParameterValues" => params = texture_parameters(pkg, payload),
                _ => {}
            }
        }
        let word = match channel {
            Channel::Diffuse => "diffuse",
            Channel::Normal => "normal",
            Channel::Emissive => "emissive",
            Channel::Opacity => "opacity",
        };
        let pick = params.iter().find(|(name, tex)| {
            name.to_ascii_lowercase().contains(word) || channel.looks_like(pkg, *tex)
        });
        return pick
            .map(|(_, tex)| *tex)
            .or_else(|| {
                let base = base_material(pkg, data, parent?, depth + 1)?;
                pick_wired_param(&params, &channel_param_names(pkg, data, base, channel))
            })
            .or_else(|| parent.and_then(|p| channel_ref(pkg, data, p, channel, depth + 1)));
    }

    let mut referenced = Vec::new();
    for (tag, payload) in &tags {
        if tag.name == channel.input() {
            if let Some(found) = input_expression(pkg, payload)
                .and_then(|e| channel_sample(pkg, data, e, channel, depth + 1))
            {
                return Some(found);
            }
        } else if channel == Channel::Opacity && tag.name == "Opacity" {
            if let Some(found) = input_expression(pkg, payload)
                .and_then(|e| channel_sample(pkg, data, e, channel, depth + 1))
            {
                return Some(found);
            }
        } else if tag.name == "ReferencedTextures" {
            referenced = obj_array(pkg, payload);
        }
    }
    let named = referenced
        .iter()
        .copied()
        .find(|&t| channel.looks_like(pkg, t));
    match channel {
        Channel::Diffuse => named.or_else(|| referenced.first().copied()),
        Channel::Normal | Channel::Emissive | Channel::Opacity => named,
    }
}

/// The `Material` at the end of the in-package parent chain of `reference`.
fn base_material(pkg: &Package, data: &[u8], reference: i32, depth: usize) -> Option<i32> {
    if depth > MAX_DEPTH {
        return None;
    }
    let export = pkg
        .exports
        .get(usize::try_from(reference).ok()?.checked_sub(1)?)?;
    if export_class_name(pkg, export).eq_ignore_ascii_case("Material") {
        return Some(reference);
    }
    let bytes = export_bytes(pkg, data, reference)?;
    let tags = tagged(pkg, bytes.get(net_index_len(pkg)..)?)?;
    let parent = tags
        .iter()
        .find(|(t, _)| t.name == "Parent")
        .and_then(|(_, p)| object_value(pkg, p))?;
    base_material(pkg, data, parent, depth + 1)
}

/// The texture an expression graph samples for `channel`: of every sample
/// it reaches, the one named for the channel (by texture, or by a parameter
/// called `Diffuse`/`D`, `Normal`/`N`, ...), else the first.
fn channel_sample(
    pkg: &Package,
    data: &[u8],
    reference: i32,
    channel: Channel,
    depth: usize,
) -> Option<i32> {
    let (mut seen, mut samples) = (Vec::new(), Vec::new());
    samples_in_expression(pkg, data, reference, depth, &mut seen, &mut samples);
    pick_channel_sample(&samples, channel, |t| channel.looks_like(pkg, t)).map(|(_, tex)| *tex)
}

fn pick_channel_sample(
    samples: &[(String, i32)],
    channel: Channel,
    looks_like: impl Fn(i32) -> bool,
) -> Option<&(String, i32)> {
    samples
        .iter()
        .find(|(_, tex)| looks_like(*tex))
        .or_else(|| samples.iter().find(|(name, _)| channel.is_param_name(name)))
        .or_else(|| samples.first())
}

/// The engine's stand-in textures, the default of a parameter nobody set
/// (cooked packages carry their own copy, so the name is all there is).
fn is_placeholder_texture(pkg: &Package, reference: i32) -> bool {
    let name = object_name(pkg, ObjectRef::from_raw(reference));
    name.eq_ignore_ascii_case("WireframeTexture") || name.eq_ignore_ascii_case("DefaultTexture")
}

/// Every texture sample reachable from expression `reference`, in graph
/// order: the sample's parameter name (empty for a plain sample) and texture.
fn samples_in_expression(
    pkg: &Package,
    data: &[u8],
    reference: i32,
    depth: usize,
    seen: &mut Vec<i32>,
    out: &mut Vec<(String, i32)>,
) {
    if depth > MAX_DEPTH || reference <= 0 || seen.contains(&reference) {
        return;
    }
    seen.push(reference);
    let Some(export) = pkg.exports.get((reference - 1) as usize) else {
        return;
    };
    let class = export_class_name(pkg, export);
    let Some(tags) = export_bytes(pkg, data, reference)
        .and_then(|b| b.get(net_index_len(pkg)..))
        .and_then(|b| tagged(pkg, b))
    else {
        return;
    };
    if class.starts_with("MaterialExpressionTextureSample") {
        let texture = tags
            .iter()
            .find(|(t, _)| t.name == "Texture")
            .and_then(|(_, p)| object_value(pkg, p))
            .filter(|&t| t != 0);
        if let Some(texture) = texture {
            let name = tags
                .iter()
                .find(|(t, _)| t.name == "ParameterName")
                .and_then(|(t, p)| {
                    let mut r = PkgReader::new(p, pkg);
                    props::read_fname_value(&mut r, pkg, t).ok()
                })
                .unwrap_or_default();
            out.push((name, texture));
        }
        return;
    }
    for e in tags
        .iter()
        .filter(|(t, _)| t.is_type("StructProperty"))
        .filter_map(|(_, p)| input_expression(pkg, p))
    {
        samples_in_expression(pkg, data, e, depth + 1, seen, out);
    }
}

/// The `Expression` object of a tagged `*MaterialInput`/`ExpressionInput`.
fn input_expression(pkg: &Package, payload: &[u8]) -> Option<i32> {
    tagged(pkg, payload)?
        .iter()
        .find(|(t, _)| t.name == "Expression")
        .and_then(|(_, p)| object_value(pkg, p))
        .filter(|&e| e > 0)
}

/// `TArray<FTextureParameterValue>`: count, then one tagged list per element.
fn texture_parameters(pkg: &Package, payload: &[u8]) -> Vec<(String, i32)> {
    let mut out = Vec::new();
    let mut r = PkgReader::new(payload, pkg);
    let Ok(count) = r.read_i32() else {
        return out;
    };
    for _ in 0..count.clamp(0, 256) {
        let (mut name, mut value) = (String::new(), 0);
        while let Ok(Some(tag)) = props::read_tag(&mut r, pkg) {
            let start = r.pos();
            if tag.name == "ParameterName" {
                name = props::read_fname_value(&mut r, pkg, &tag).unwrap_or_default();
            } else if tag.name == "ParameterValue" {
                value = r.read_i32().unwrap_or(0);
            }
            if r.seek(start).is_err() || props::skip_value(&mut r, &tag).is_err() {
                return out;
            }
        }
        if value != 0 {
            out.push((name, value));
        }
    }
    out
}

/// `VectorParameterValues` of a material instance: `(name, rgba)` pairs.
fn vector_parameters(pkg: &Package, payload: &[u8]) -> Vec<(String, [f32; 4])> {
    let mut out = Vec::new();
    let mut r = PkgReader::new(payload, pkg);
    let Ok(count) = r.read_i32() else {
        return out;
    };
    for _ in 0..count.clamp(0, 256) {
        let (mut name, mut value) = (String::new(), None);
        while let Ok(Some(tag)) = props::read_tag(&mut r, pkg) {
            let start = r.pos();
            if tag.name == "ParameterName" {
                name = props::read_fname_value(&mut r, pkg, &tag).unwrap_or_default();
            } else if tag.name == "ParameterValue" {
                value = linear_color(pkg, &payload[start as usize..], tag.size);
            }
            if r.seek(start).is_err() || props::skip_value(&mut r, &tag).is_err() {
                return out;
            }
        }
        if let Some(v) = value {
            out.push((name, v));
        }
    }
    out
}

/// A `LinearColor` struct value: four raw floats, or tagged R/G/B/A.
fn linear_color(pkg: &Package, bytes: &[u8], size: i32) -> Option<[f32; 4]> {
    let bytes = bytes.get(..usize::try_from(size).ok()?)?;
    if bytes.len() == 16 {
        let mut c = [0f32; 4];
        for (i, v) in c.iter_mut().enumerate() {
            *v = f32_value(pkg, &bytes[i * 4..])?;
        }
        return Some(c);
    }
    let mut c = [0.0, 0.0, 0.0, 1.0];
    for (tag, p) in tagged(pkg, bytes)? {
        let i = match tag.name.as_str() {
            "R" => 0,
            "G" => 1,
            "B" => 2,
            "A" => 3,
            _ => continue,
        };
        c[i] = f32_value(pkg, p)?;
    }
    Some(c)
}

pub(super) fn export_bytes<'a>(pkg: &Package, data: &'a [u8], reference: i32) -> Option<&'a [u8]> {
    let export_idx = usize::try_from(reference)
        .ok()
        .and_then(|u| u.checked_sub(1))?;
    let export = pkg.exports.get(export_idx)?;
    let start = export.serial_offset.max(0) as usize;
    data.get(start..start + export.serial_size.max(0) as usize)
}

/// Bytes of `NetIndex` before an export's property list: none in early UE3
/// (`v180..=194`, which predates it), 4 otherwise.
fn net_index_len(pkg: &Package) -> usize {
    if pkg.header.is_early_ue3_proto() {
        0
    } else {
        4
    }
}

/// Tags with their payload bytes.
pub(super) type Tagged<'a> = Vec<(PropTag, &'a [u8])>;

/// Read a tagged property list, returning each tag with its payload bytes.
pub(super) fn tagged<'a>(pkg: &Package, bytes: &'a [u8]) -> Option<Tagged<'a>> {
    tagged_len(pkg, bytes).map(|(tags, _)| tags)
}

/// [`tagged`] plus the byte length of the list, its "None" terminator
/// included (for struct elements packed back to back in an array).
pub(super) fn tagged_len<'a>(pkg: &Package, bytes: &'a [u8]) -> Option<(Tagged<'a>, usize)> {
    let mut r = PkgReader::new(bytes, pkg);
    let mut out = Vec::new();
    while let Some(tag) = props::read_tag(&mut r, pkg).ok()? {
        let start = r.pos() as usize;
        let len = if tag.is_type("BoolProperty") {
            0
        } else {
            usize::try_from(tag.size).ok()?
        };
        let payload = bytes.get(start..start + len)?;
        r.seek((start + len) as u64).ok()?;
        out.push((tag, payload));
    }
    Some((out, r.pos() as usize))
}

fn object_value(pkg: &Package, payload: &[u8]) -> Option<i32> {
    let raw: [u8; 4] = payload.get(..4)?.try_into().ok()?;
    Some(if pkg.reverse_bytes {
        i32::from_be_bytes(raw)
    } else {
        i32::from_le_bytes(raw)
    })
}

fn obj_array(pkg: &Package, payload: &[u8]) -> Vec<i32> {
    payload
        .get(4..)
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let raw = [c[0], c[1], c[2], c[3]];
            if pkg.reverse_bytes {
                i32::from_be_bytes(raw)
            } else {
                i32::from_le_bytes(raw)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::{
        ExportEntry, ImportEntry, NameTableEntry, PackageHeader, PACKAGE_FILE_TAG,
    };

    #[test]
    fn numbered_texture_suffixes_match_their_channel_but_not_specular() {
        for n in [
            "SK_CH_Krall_Crowd_01_BODY_D01",
            "T_CH_RTeam_MHead03_D01",
            "x_D",
        ] {
            assert!(Channel::Diffuse.name_looks_like(n), "{n}");
        }
        for n in ["T_CH_RTeam_MHead03_N01", "T_Body_N2"] {
            assert!(Channel::Normal.name_looks_like(n), "{n}");
        }
        assert!(Channel::Emissive.name_looks_like("T_Body_E01"));
        assert!(Channel::Opacity.name_looks_like("T_Body_A01"));
        for n in ["T_Body_S01", "T_Body_SP01", "T_Body_Spec"] {
            for ch in [
                Channel::Diffuse,
                Channel::Normal,
                Channel::Emissive,
                Channel::Opacity,
            ] {
                assert!(!ch.name_looks_like(n), "{n}");
            }
        }
    }

    fn test_pkg(names: Vec<String>, exports: Vec<ExportEntry>) -> Package {
        let header = PackageHeader {
            tag: PACKAGE_FILE_TAG,
            generation: crate::package::EngineGeneration::Ue3,
            version: 512,
            licensee_version: 0,
            legacy_file_version: 0,
            file_version_ue4: 0,
            file_version_ue5: 0,
            total_header_size: 0,
            custom_versions: Vec::new(),
            folder_name: String::new(),
            package_flags: 0,
            name_count: names.len() as i32,
            name_offset: 0,
            export_count: exports.len() as i32,
            export_offset: 0,
            import_count: 2,
            import_offset: 0,
            depends_offset: None,
            guid: None,
            generations: Vec::new(),
            engine_version: None,
            cooker_version: None,
            compression_flags: None,
            compressed_chunks: Vec::new(),
            bulk_data_start_offset: 0,
            unversioned: false,
            soft_object_path_count: 0,
        };
        Package {
            header,
            names: names
                .into_iter()
                .map(|name| NameTableEntry {
                    name,
                    ..Default::default()
                })
                .collect(),
            imports: vec![
                ImportEntry {
                    class_package: "Core".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "Material".into(),
                },
                ImportEntry {
                    class_package: "Core".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "MaterialInstanceConstant".into(),
                },
                ImportEntry {
                    class_package: "Core".into(),
                    class_name: "Class".into(),
                    outer: ObjectRef::Null,
                    object_name: "MaterialInstanceTimeVarying".into(),
                },
            ],
            exports,
            reverse_bytes: false,
            source_dir: None,
        }
    }

    fn push_tag(buf: &mut Vec<u8>, name_idx: i32, type_idx: i32, size: i32, extra: &[u8]) {
        buf.extend_from_slice(&name_idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&type_idx.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&size.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes()); // array_index
        buf.extend_from_slice(extra);
    }

    #[test]
    fn opacity_uses_the_effective_blend_in_either_tag_order() {
        for mask_first in [false, true] {
            for (blend, expected) in [(1, 5), (2, 4)] {
                let (mut pkg, mut data) = graph(blend, mask_first);
                assert_eq!(
                    read_material_info(&pkg, &data, 1).unwrap().opacity_ref,
                    Some(expected)
                );
                let child = add_instance(&mut pkg, &mut data, &[], Some(3 - blend));
                assert_eq!(
                    read_material_info(&pkg, &data, child).unwrap().opacity_ref,
                    Some(9 - expected)
                );
                let child = add_instance(&mut pkg, &mut data, &[(12, 9), (13, 7)], None);
                assert_eq!(
                    read_material_info(&pkg, &data, child).unwrap().opacity_ref,
                    Some(if blend == 1 { 7 } else { 9 })
                );
            }
        }
    }

    fn graph(blend: u8, mask_first: bool) -> (Package, Vec<u8>) {
        let names = [
            "None",
            "ObjectProperty",
            "NameProperty",
            "ByteProperty",
            "StructProperty",
            "Expression",
            "Texture",
            "ParameterName",
            "Opacity",
            "OpacityMask",
            "BlendMode",
            "DiffuseColor",
            "O",
            "M",
            "D",
            "Parent",
            "TextureParameterValues",
            "ArrayProperty",
            "ParameterValue",
            "C",
            "A",
            "B",
        ];
        let mut pkg = test_pkg(names.into_iter().map(String::from).collect(), vec![]);
        pkg.imports.push(ImportEntry {
            object_name: "MaterialExpressionTextureSampleParameter2D".into(),
            ..pkg.imports[0].clone()
        });
        let mut data = Vec::new();
        let mut add = |class, name: &str, mut bytes: Vec<u8>| {
            bytes.extend([0; 8]);
            pkg.exports.push(ExportEntry {
                class: ObjectRef::Import(class),
                object_name: name.into(),
                outer: ObjectRef::Null,
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                flags: 0,
                serial_offset: data.len() as i64,
                serial_size: bytes.len() as i64,
            });
            data.extend(bytes);
        };
        let mut mat = vec![0; 4];
        let mut inputs = [(8, 2i32), (9, 3), (11, 10)];
        if mask_first {
            inputs.swap(0, 1);
        }
        let connect = |bytes: &mut Vec<u8>, input, expr: i32| {
            let mut payload = Vec::new();
            push_tag(&mut payload, 5, 1, 4, &expr.to_le_bytes());
            payload.extend([0; 8]);
            push_tag(bytes, input, 4, payload.len() as i32, &[0; 8]);
            bytes.extend(payload);
        };
        for (input, expr) in inputs {
            connect(&mut mat, input, expr);
        }
        push_tag(&mut mat, 10, 3, 1, &[blend]);
        add(0, "Base", mat);
        let sample = |texture: i32, param: i32| {
            let mut bytes = vec![0; 4];
            push_tag(&mut bytes, 6, 1, 4, &texture.to_le_bytes());
            push_tag(&mut bytes, 7, 2, 8, &param.to_le_bytes());
            bytes.extend([0; 4]);
            bytes
        };
        add(3, "AlphaSample", sample(4, 12));
        add(3, "MaskSample", sample(5, 13));
        add(0, "Black", vec![]);
        add(0, "White", vec![]);
        add(3, "ColorSample", sample(7, 14));
        add(0, "Base_D", vec![]);
        add(0, "WireframeTexture", vec![]);
        add(0, "Skin", vec![]);
        let mut multiply = vec![0; 4];
        connect(&mut multiply, 20, 11);
        connect(&mut multiply, 21, 6);
        add(0, "Multiply", multiply);
        add(3, "TintSample", sample(7, 19));
        (pkg, data)
    }

    fn add_instance(
        pkg: &mut Package,
        data: &mut Vec<u8>,
        params: &[(i32, i32)],
        blend: Option<u8>,
    ) -> i32 {
        let mut bytes = vec![0; 4];
        push_tag(&mut bytes, 15, 1, 4, &1i32.to_le_bytes());
        if let Some(mode) = blend {
            push_tag(&mut bytes, 10, 3, 1, &[mode]);
        }
        let mut values = (params.len() as i32).to_le_bytes().to_vec();
        for (name, texture) in params {
            push_tag(&mut values, 7, 2, 8, &name.to_le_bytes());
            values.extend([0; 4]);
            push_tag(&mut values, 18, 1, 4, &texture.to_le_bytes());
            values.extend([0; 8]);
        }
        push_tag(&mut bytes, 16, 17, values.len() as i32, &values);
        bytes.extend([0; 8]);
        pkg.exports.push(ExportEntry {
            class: ObjectRef::Import(1),
            object_name: "Child".into(),
            serial_offset: data.len() as i64,
            serial_size: bytes.len() as i64,
            ..pkg.exports[0].clone()
        });
        data.extend(bytes);
        pkg.exports.len() as i32
    }

    #[test]
    fn wired_parameters_use_the_instance_package() {
        let (mut base, base_data) = graph(2, false);
        base.exports[6].object_name = "DefaultTexture".into();
        let (mut owner, mut data) = graph(2, false);
        owner.exports[7].object_name = "ActualMask".into();
        let child = add_instance(&mut owner, &mut data, &[(14, 9), (12, 8)], None);
        let mut info = read_material_info_single(&owner, &data, child).unwrap();
        assert_eq!((info.diffuse_ref, info.opacity_ref), (None, None));
        let apply = wired_params(&base, &base_data, 1, BlendMode::Translucent);
        apply(&owner, &mut info);
        assert_eq!((info.diffuse_ref, info.opacity_ref), (Some(9), Some(8)));
    }

    #[test]
    fn shared_default_texture_keeps_the_chosen_parameter() {
        let (mut pkg, mut data) = graph(1, false);
        pkg.exports[6].object_name = "DefaultTexture".into();
        let child = add_instance(&mut pkg, &mut data, &[(19, 4), (14, 9)], None);
        assert_eq!(
            read_material_info(&pkg, &data, child).unwrap().diffuse_ref,
            Some(9)
        );
        assert_eq!(diffuse_texture(&pkg, &data, child), Some(9));
    }

    #[test]
    fn opacity_placeholder_is_skipped_before_inheriting() {
        let (mut pkg, mut data) = graph(2, false);
        for param in [8, 12] {
            // Opacity, O
            let child = add_instance(&mut pkg, &mut data, &[(param, 8)], None);
            assert_eq!(
                read_material_info(&pkg, &data, child).unwrap().opacity_ref,
                Some(4)
            );
            let child = add_instance(&mut pkg, &mut data, &[(param, 8), (param, 9)], None);
            assert_eq!(
                read_material_info(&pkg, &data, child).unwrap().opacity_ref,
                Some(9)
            );
        }
    }

    #[test]
    fn channel_sample_prefers_the_one_named_for_the_channel() {
        let samples = vec![("C".to_string(), 7), ("D".to_string(), 8)];
        // Neither texture is named like a diffuse map: the parameter name decides.
        assert_eq!(
            pick_channel_sample(&samples, Channel::Diffuse, |_| false),
            Some(&samples[1])
        );
        // A texture named for the channel wins over parameter names.
        assert_eq!(
            pick_channel_sample(&samples, Channel::Diffuse, |t| t == 7),
            Some(&samples[0])
        );
        // Nothing to go by: graph order.
        assert_eq!(
            pick_channel_sample(&samples, Channel::Normal, |_| false),
            Some(&samples[0])
        );
        assert_eq!(pick_channel_sample(&[], Channel::Normal, |_| true), None);
    }

    #[test]
    fn instance_parameter_follows_the_base_material_wiring() {
        let params = vec![
            ("C".to_string(), 7),
            ("D".to_string(), 8),
            ("N".to_string(), 9),
        ];
        // The base material's normal input samples parameter "N".
        assert_eq!(pick_wired_param(&params, &["n".to_string()]), Some(9));
        // Graph order wins when several parameters feed one input.
        let wired = ["Missing".to_string(), "D".to_string(), "C".to_string()];
        assert_eq!(pick_wired_param(&params, &wired), Some(8));
        assert_eq!(pick_wired_param(&params, &[]), None);
    }

    #[test]
    fn reads_blend_two_sided_cutoff_unlit_and_mic_inheritance() {
        let names = vec![
            "None".into(),                                  // 0
            "Material".into(),                              // 1
            "MaterialInstanceConstant".into(),              // 2
            "ByteProperty".into(),                          // 3
            "BoolProperty".into(),                          // 4
            "FloatProperty".into(),                         // 5
            "ObjectProperty".into(),                        // 6
            "BlendMode".into(),                             // 7
            "TwoSided".into(),                              // 8
            "OpacityMaskClipValue".into(),                  // 9
            "LightingModel".into(),                         // 10
            "Parent".into(),                                // 11
            "StructProperty".into(),                        // 12
            "BasePropertyOverrides".into(),                 // 13
            "MaterialInstanceBasePropertyOverrides".into(), // 14
            "bOverride_BlendMode".into(),                   // 15
        ];

        // Export 1: Material (Masked, TwoSided, clip=0.25, MLM_Unlit byte 2)
        let mut mat_bytes = vec![0u8; 4]; // NetIndex
        push_tag(&mut mat_bytes, 7, 3, 1, &[1u8]); // BlendMode = 1 (Masked)
        push_tag(&mut mat_bytes, 8, 4, 0, &[1, 0, 0, 0]); // TwoSided = true (version 512 bool i32)
        push_tag(&mut mat_bytes, 9, 5, 4, &0.25f32.to_le_bytes());
        push_tag(&mut mat_bytes, 10, 3, 1, &[2u8]); // LightingModel = 2 (MLM_Unlit)
        mat_bytes.extend_from_slice(&0i32.to_le_bytes());
        mat_bytes.extend_from_slice(&0i32.to_le_bytes());

        // Export 2: MIC inheriting TwoSided + Unlit + clip from Parent (Export 1), overriding BlendMode -> Translucent (2)
        let mut bpo_bytes = Vec::new();
        push_tag(&mut bpo_bytes, 15, 4, 0, &[1, 0, 0, 0]); // bOverride_BlendMode = true
        push_tag(&mut bpo_bytes, 7, 3, 1, &[2u8]); // BlendMode = 2 (Translucent)
        bpo_bytes.extend_from_slice(&0i32.to_le_bytes());
        bpo_bytes.extend_from_slice(&0i32.to_le_bytes());

        let mut mic_bytes = vec![0u8; 4]; // NetIndex
        push_tag(&mut mic_bytes, 11, 6, 4, &1i32.to_le_bytes()); // Parent = Export 1
                                                                 // StructProperty carries StructName after array_index.
        let mut s_hdr = Vec::new();
        s_hdr.extend_from_slice(&14i32.to_le_bytes());
        s_hdr.extend_from_slice(&0i32.to_le_bytes());
        s_hdr.extend_from_slice(&bpo_bytes);
        push_tag(&mut mic_bytes, 13, 12, bpo_bytes.len() as i32, &s_hdr);
        mic_bytes.extend_from_slice(&0i32.to_le_bytes());
        mic_bytes.extend_from_slice(&0i32.to_le_bytes());

        let mut data = Vec::new();
        let off1 = data.len() as i64;
        data.extend_from_slice(&mat_bytes);
        let off2 = data.len() as i64;
        data.extend_from_slice(&mic_bytes);

        let exports = vec![
            ExportEntry {
                object_name: "M_Base".into(),
                class: ObjectRef::Import(0),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                flags: 0,
                serial_size: mat_bytes.len() as i64,
                serial_offset: off1,
            },
            ExportEntry {
                object_name: "MI_Child".into(),
                class: ObjectRef::Import(1),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                flags: 0,
                serial_size: mic_bytes.len() as i64,
                serial_offset: off2,
            },
            ExportEntry {
                object_name: "MI_TimeVarying".into(),
                class: ObjectRef::Import(2),
                super_field: ObjectRef::Null,
                archetype: ObjectRef::Null,
                outer: ObjectRef::Null,
                flags: 0,
                serial_size: mic_bytes.len() as i64,
                serial_offset: off2,
            },
        ];
        let pkg = test_pkg(names, exports);

        let varying = read_material_info(&pkg, &data, 3).unwrap();
        assert!(varying.is_instance);
        assert!(varying.two_sided, "inherits from its parent");

        let base = read_material_info(&pkg, &data, 1).unwrap();
        assert_eq!(base.blend_mode, BlendMode::Masked);
        assert!(base.two_sided);
        assert!((base.alpha_cutoff - 0.25).abs() < 1e-6);
        assert!(base.unlit);

        let child = read_material_info(&pkg, &data, 2).unwrap();
        assert_eq!(child.blend_mode, BlendMode::Translucent);
        assert!(child.two_sided);
        assert!((child.alpha_cutoff - 0.25).abs() < 1e-6);
        assert!(child.unlit);
    }
}
