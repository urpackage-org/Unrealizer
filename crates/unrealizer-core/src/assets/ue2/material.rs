// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! UE2 (UT2003 / UT2004 / UC2) material graph resolver.
//!
//! Walks `Shader`, `FinalBlend`, `Combiner`, `ColorModifier`, `ConstantColor`,
//! `FadeColor`, `TexModifier` subclasses, `MaterialSwitch`/`MaterialSequence`,
//! `Cubemap` and `ScriptedTexture` objects down to their `Texture` leaves and
//! flattens the result into one [`IrMaterial`] plus decoded RGBA8 textures.
//!
//! Transparency is only ever taken from explicit properties (`bMasked`,
//! `bAlphaTexture`, `Shader.Opacity`, `Shader.OutputBlending`,
//! `FinalBlend.FrameBufferBlending` / `AlphaTest`, `ColorModifier.AlphaBlend`)
//! or from the caller's `PolyFlags`. Pixel alpha is never used to guess a blend
//! mode: UT2004/UC2 skins keep specular gloss masks in DXT5 alpha.
//!
//! Enum values follow UEViewer `UnMaterial2.h`:
//! - `EOutputBlending`: 0 Normal, 1 Masked, 2 Modulate, 3 Translucent,
//!   4 Invisible, 5 Brighten, 6 Darken.
//! - `EFrameBufferBlending`: 0 Overwrite, 1 Modulate, 2 AlphaBlend,
//!   3 AlphaModulate_MightNotFogCorrectly, 4 Translucent, 5 Darken,
//!   6 Brighten, 7 Invisible.
//! - `EColorOperation`: 0 Use_Color_From_Material1, 1 ..Material2, 2 Multiply,
//!   3 Add, 4 Subtract, 5 AlphaBlend_With_Mask, 6 Add_With_Mask_Modulation,
//!   7 Use_Color_From_Mask.
//! - `EAlphaOperation`: 0 Use_Mask, 1 Multiply, 2 Add,
//!   3 Use_Alpha_From_Material1, 4 Use_Alpha_From_Material2.

use std::collections::HashSet;

use crate::assets::common::{
    export_class_name, export_reader, read_property_list_ue12,
    read_property_list_ue12_struct_arrays, skip_state_frame, tagged_struct_arrays, PkgReader,
    Ue12Property,
};
use crate::assets::texture::read_texture_export;
use crate::binary::BinaryReader;
use crate::ir::material::{
    blend_mode_from_poly_flags, translate_legacy_to_pbr, BlendMode, IrMaterial,
    MaterialTextureRole, PF_TWO_SIDED, PF_UNLIT,
};
use crate::ir::{IrReflection, IrTexture, IrTextureMip};
use crate::package::compact_index::read_compact_index;
use crate::package::{ObjectRef, Package};

/// Maximum material-graph nesting followed before giving up.
pub const MAX_DEPTH: usize = 12;

const PROP_BYTE: u8 = 1;
const PROP_INT: u8 = 2;
const PROP_BOOL: u8 = 3;
const PROP_FLOAT: u8 = 4;
const PROP_OBJECT: u8 = 5;
const PROP_ARRAY: u8 = 9;
const PROP_STRUCT: u8 = 10;

/// A UE2 material graph flattened to canonical IR.
#[derive(Debug, Clone)]
pub struct ResolvedUe2Material {
    pub material: IrMaterial,
    /// Base color texture (opacity already composited into its alpha).
    pub diffuse: Option<IrTexture>,
    /// Self-illumination texture when the material has both diffuse and glow.
    pub emissive: Option<IrTexture>,
    /// The raw opacity texture of a `Shader`, when one was resolved.
    pub opacity_texture: Option<IrTexture>,
    /// A `Shader`'s env-map `Specular` and its mask, when both resolved.
    pub reflection: Option<IrReflection>,
    /// Class name of the top-level object (`Shader`, `Texture`, ...).
    pub shader_class: String,
    /// One-line human-readable description of the resolved chain.
    pub summary: String,
    /// The surface is solid even under an alpha-blending `FinalBlend`: its
    /// alpha only masked a reflection (see [`opacity_is_reflection_mask`]).
    pub opaque: bool,
}

/// Plug-in point for callers that own package storage. `from_pkg`/`owner` are
/// package names (`None` = the caller's primary package).
pub trait Ue2PackageResolver {
    /// Resolve `reference`, found in package `from_pkg`, to its target
    /// `(owner package, export index)`. Only called for imports; same-package
    /// export references are resolved by the walker itself.
    fn resolve_ref(
        &mut self,
        from_pkg: Option<&str>,
        reference: ObjectRef,
    ) -> Option<(Option<String>, usize)>;

    /// The parsed package and its raw bytes for `owner`.
    fn get_package(&mut self, owner: Option<&str>) -> Option<(&Package, &[u8])>;

    /// The decoded `Texture` export `index` of `owner`. Resolvers may cache it.
    fn texture(&mut self, owner: Option<&str>, index: usize) -> Option<IrTexture> {
        let (pkg, data) = self.get_package(owner)?;
        read_texture_export(pkg, pkg.exports.get(index)?, data).ok()
    }
}

/// Whether `class` is a UE2 material class this resolver understands.
pub fn is_ue2_material_class(class: &str) -> bool {
    const CLASSES: &[&str] = &[
        "Shader",
        "FinalBlend",
        "Combiner",
        "ColorModifier",
        "ConstantColor",
        "FadeColor",
        "TexModifier",
        "TexPanner",
        "TexScaler",
        "TexRotator",
        "TexOscillator",
        "TexEnvMap",
        "VariableTexPanner",
        "TexCoordSource",
        "TexMatrix",
        "MaterialSwitch",
        "MaterialSequence",
        "FallbackMaterial",
        "ScriptedTexture",
        "WetTexture",
        "IceTexture",
        "Cubemap",
        "Texture",
    ];
    CLASSES.iter().any(|c| c.eq_ignore_ascii_case(class))
        || is_uc2_ps_shader(class)
        || is_uc2_ps_effect(class)
}

/// UC2's Xbox pixel-shader materials (`PSSkinShader`, `PSEmissiveSkinShader`,
/// `PSTeamSkinShader`, `PSEmissiveShader`, `PSSkinShaderOpacity`). Their
/// property layout is not documented, so [`eval_ps_shader`] picks the
/// diffuse and glow inputs by property name.
fn is_uc2_ps_shader(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("ps") && c.contains("shader")
}

/// UC2's Xbox screen effects (`PSAdditiveDistortion`, `PSDistortionMaterial`,
/// `PSColorRemapMaterial`): heat haze, the Iron Spirit shimmer, the sniper
/// scope's colour remap. They have no colour map of their own; see
/// [`eval_ps_effect`].
fn is_uc2_ps_effect(class: &str) -> bool {
    let c = class.to_ascii_lowercase();
    c.starts_with("ps")
        && !c.contains("shader")
        && (c.contains("distortion") || c.contains("material"))
}

/// Resolve export `index` of package `owner` into a flattened material.
/// `poly_flags` are the caller's surface `PolyFlags` (0 when unknown).
pub fn resolve_ue2_material(
    owner: Option<&str>,
    index: usize,
    resolver: &mut impl Ue2PackageResolver,
    poly_flags: u32,
) -> Option<ResolvedUe2Material> {
    let mut cx = Cx {
        resolver,
        path: HashSet::new(),
        poly_flags,
    };
    eval(&mut cx, &owner.map(str::to_string), index, 0)
}

struct Cx<'a> {
    resolver: &'a mut dyn Ue2PackageResolver,
    /// Objects on the current recursion path (cycle detection).
    path: HashSet<(Option<String>, usize)>,
    poly_flags: u32,
}

type Owner = Option<String>;

/// One loaded material object: its class, name, tagged properties, and (for
/// plain `Texture`s) the decoded texture.
struct Obj {
    class: String,
    name: String,
    props: Vec<Ue12Property>,
    texture: Option<IrTexture>,
    int32: bool,
}

impl Obj {
    fn prop(&self, name: &str) -> Option<&Ue12Property> {
        self.props
            .iter()
            .find(|p| p.array_index == 0 && p.name.eq_ignore_ascii_case(name))
    }

    fn obj(&self, name: &str) -> Option<ObjectRef> {
        let p = self.prop(name).filter(|p| p.type_id == PROP_OBJECT)?;
        p.as_object().filter(|r| !r.is_null())
    }

    fn bool(&self, name: &str) -> bool {
        self.prop(name)
            .is_some_and(|p| p.type_id == PROP_BOOL && p.bool_value)
    }

    fn bool_or(&self, name: &str, default: bool) -> bool {
        self.prop(name)
            .filter(|p| p.type_id == PROP_BOOL)
            .map_or(default, |p| p.bool_value)
    }

    fn byte(&self, name: &str) -> Option<u8> {
        let p = self.prop(name)?;
        match p.type_id {
            PROP_BYTE => p.as_u8(),
            PROP_INT => p.as_i32().map(|v| v.clamp(0, 255) as u8),
            _ => None,
        }
    }

    /// `AlphaRef`-style threshold as 0..1 (byte/int are 0..255, float is 0..1).
    fn threshold(&self, name: &str) -> Option<f32> {
        let p = self.prop(name)?;
        match p.type_id {
            PROP_BYTE => p.as_u8().map(|v| v as f32 / 255.0),
            PROP_INT => p.as_i32().map(|v| v.clamp(0, 255) as f32 / 255.0),
            PROP_FLOAT => p.as_f32().map(|v| if v > 1.0 { v / 255.0 } else { v }),
            _ => None,
        }
    }

    /// A 4-byte `Color` struct property (B,G,R,A on disk) as R,G,B,A.
    fn color(&self, name: &str) -> Option<[u8; 4]> {
        let p = self.prop(name).filter(|p| p.type_id == PROP_STRUCT)?;
        p.as_color()
    }

    /// An object-array property (`Materials`, ...).
    fn obj_array(&self, name: &str) -> Vec<ObjectRef> {
        self.read_array(name, |r, int32| read_ref(r, int32).map(Some))
    }

    fn sequence_items(&self, pkg: &Package) -> Vec<ObjectRef> {
        if tagged_struct_arrays(pkg) {
            let Some(p) = self
                .prop("SequenceItems")
                .filter(|p| p.type_id == PROP_ARRAY)
            else {
                return Vec::new();
            };
            let mut r = PkgReader::new(&p.value, pkg);
            let count = r.read_array_count().unwrap_or(0).clamp(0, 4096);
            return (0..count)
                .map_while(|_| read_property_list_ue12(&mut r, pkg).ok())
                .filter_map(|fields| {
                    fields
                        .iter()
                        .find(|f| {
                            f.type_id == PROP_OBJECT && f.name.eq_ignore_ascii_case("Material")
                        })?
                        .as_object()
                })
                .collect();
        }
        // Native layout: Material, float Time, byte Mode.
        self.read_array("SequenceItems", |r, int32| {
            let m = read_ref(r, int32)?;
            r.read_f32().ok()?;
            r.read_u8().ok()?;
            Some(Some(m))
        })
    }

    fn read_array(
        &self,
        name: &str,
        mut item: impl FnMut(&mut BinaryReader<'_>, bool) -> Option<Option<ObjectRef>>,
    ) -> Vec<ObjectRef> {
        let Some(p) = self.prop(name).filter(|p| p.type_id == PROP_ARRAY) else {
            return Vec::new();
        };
        let mut r = BinaryReader::new(&p.value);
        let Some(count) = read_count(&mut r, self.int32) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for _ in 0..count.min(4096) {
            match item(&mut r, self.int32) {
                Some(Some(v)) => out.push(v),
                _ => break,
            }
        }
        out
    }
}

fn read_count(r: &mut BinaryReader<'_>, int32: bool) -> Option<usize> {
    let v = if int32 {
        r.read_i32().ok()?
    } else {
        read_compact_index(r).ok()?
    };
    usize::try_from(v).ok()
}

fn read_ref(r: &mut BinaryReader<'_>, int32: bool) -> Option<ObjectRef> {
    let v = if int32 {
        r.read_i32().ok()?
    } else {
        read_compact_index(r).ok()?
    };
    Some(ObjectRef::from_raw(v))
}

fn load_object(cx: &mut Cx<'_>, owner: &Owner, index: usize) -> Option<Obj> {
    let (pkg, data) = cx.resolver.get_package(owner.as_deref())?;
    let export = pkg.exports.get(index)?;
    let class = export_class_name(pkg, export);
    if !is_ue2_material_class(&class) {
        return None;
    }
    let mut obj = Obj {
        name: export.object_name.clone(),
        int32: pkg.header.uses_int32_indices(),
        props: Vec::new(),
        texture: None,
        class,
    };
    if obj.class.eq_ignore_ascii_case("Texture") {
        obj.texture = Some(cx.resolver.texture(owner.as_deref(), index)?);
        return Some(obj);
    }
    let mut r = export_reader(pkg, export, data).ok()?;
    skip_state_frame(&mut r, export).ok()?;
    obj.props = read_property_list_ue12_struct_arrays(&mut r, pkg, &["SequenceItems"]).ok()?;
    Some(obj)
}

/// Resolve an object reference found in `owner` to `(owner, export index)`.
fn locate(cx: &mut Cx<'_>, owner: &Owner, reference: ObjectRef) -> Option<(Owner, usize)> {
    match reference {
        ObjectRef::Null => None,
        ObjectRef::Export(i) => Some((owner.clone(), i as usize)),
        ObjectRef::Import(_) => cx.resolver.resolve_ref(owner.as_deref(), reference),
    }
}

fn eval(cx: &mut Cx<'_>, owner: &Owner, index: usize, depth: usize) -> Option<ResolvedUe2Material> {
    if depth > MAX_DEPTH {
        return None;
    }
    let key = (owner.clone(), index);
    if !cx.path.insert(key.clone()) {
        return None; // cycle
    }
    let out = eval_inner(cx, owner, index, depth);
    cx.path.remove(&key);
    out
}

/// Resolve the material named by property `prop` of `obj`.
fn child(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    prop: &str,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let reference = obj.obj(prop)?;
    child_ref(cx, owner, reference, depth)
}

fn child_ref(
    cx: &mut Cx<'_>,
    owner: &Owner,
    reference: ObjectRef,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let (o, i) = locate(cx, owner, reference)?;
    eval(cx, &o, i, depth + 1)
}

fn eval_inner(
    cx: &mut Cx<'_>,
    owner: &Owner,
    index: usize,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let mut obj = load_object(cx, owner, index)?;
    let class = obj.class.to_ascii_lowercase();
    match class.as_str() {
        "texture" => eval_texture(cx, obj),
        "cubemap" => {
            let face = obj
                .props
                .iter()
                .find(|p| {
                    p.array_index == 0
                        && p.type_id == PROP_OBJECT
                        && p.name.eq_ignore_ascii_case("Faces")
                })
                .and_then(|p| p.as_object())
                .filter(|r| !r.is_null());
            let res = child_ref(cx, owner, face?, depth)?;
            Some(rewrap(&obj, res))
        }
        "scriptedtexture" => {
            let res = child(cx, owner, &obj, "SourceTexture", depth)?;
            Some(rewrap(&obj, res))
        }
        "wettexture" => child(cx, owner, &obj, "SourceTexture", depth)
            .map(|res| rewrap(&obj, res))
            .or_else(|| {
                obj.texture = cx.resolver.texture(owner.as_deref(), index);
                eval_texture(cx, obj)
            }),
        "icetexture" => child(cx, owner, &obj, "SourceTexture", depth)
            .or_else(|| child(cx, owner, &obj, "GlassTexture", depth))
            .map(|res| rewrap(&obj, res))
            .or_else(|| {
                obj.texture = cx.resolver.texture(owner.as_deref(), index);
                eval_texture(cx, obj)
            }),
        "shader" => eval_shader(cx, owner, &obj, depth),
        c if is_uc2_ps_shader(c) => eval_ps_shader(cx, owner, &obj, depth),
        c if is_uc2_ps_effect(c) => eval_ps_effect(cx, owner, &obj, depth),
        "finalblend" => eval_final_blend(cx, owner, &obj, depth),
        "combiner" => eval_combiner(cx, owner, &obj, depth),
        "colormodifier" => eval_color_modifier(cx, owner, &obj, depth),
        "constantcolor" => eval_constant_color(&obj, "Color"),
        "fadecolor" => eval_constant_color(&obj, "Color1"),
        "materialswitch" | "materialsequence" | "fallbackmaterial" => {
            let mut res = if class == "materialsequence" {
                let (pkg, _) = cx.resolver.get_package(owner.as_deref())?;
                let mut v = obj.sequence_items(pkg);
                v.extend(obj.obj_array("Materials"));
                v.into_iter().find_map(|r| child_ref(cx, owner, r, depth))
            } else if class == "materialswitch" {
                obj.obj_array("Materials")
                    .into_iter()
                    .find_map(|r| child_ref(cx, owner, r, depth))
                    .or_else(|| child(cx, owner, &obj, "Material", depth))
            } else {
                child(cx, owner, &obj, "Material", depth)
            };
            if res.is_none() {
                res = child(cx, owner, &obj, "FallbackMaterial", depth);
            }
            Some(rewrap(&obj, res?))
        }
        // Remaining names are `TexModifier` subclasses.
        _ => {
            let res = child(cx, owner, &obj, "Material", depth)
                .or_else(|| child(cx, owner, &obj, "FallbackMaterial", depth))?;
            Some(rewrap(&obj, res))
        }
    }
}

/// A UC2 `PS*Shader`. Read on real UC2 skins, they carry `Diffuse`,
/// `Opacity`, `EmissiveMask` (glow = Diffuse masked by it), `bIsTwoSided`,
/// plus `Specular`/`RimLight` env maps and `TextureStage*` copies. Those map
/// onto a plain `Shader`; the env maps are left out (the console's rim and
/// specular passes have no UE2 Shader equivalent).
fn eval_ps_shader(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    if obj.obj("Diffuse").is_none() {
        return eval_ps_shader_by_name(cx, owner, obj, depth);
    }
    let mut props = Vec::new();
    for p in obj.props.iter().filter(|p| p.array_index == 0) {
        let rename = |name: &str| {
            let mut q = p.clone();
            q.name = name.to_string();
            q
        };
        match p.name.to_ascii_lowercase().as_str() {
            "diffuse" => {
                props.push(p.clone());
                if obj.obj("EmissiveMask").is_some() {
                    props.push(rename("SelfIllumination"));
                }
            }
            "opacity" => props.push(p.clone()),
            "emissivemask" => props.push(rename("SelfIlluminationMask")),
            "bistwosided" => props.push(rename("TwoSided")),
            _ => {}
        }
    }
    let shader = Obj {
        class: "Shader".into(),
        name: obj.name.clone(),
        props,
        texture: None,
        int32: obj.int32,
    };
    let mut res = eval_shader(cx, owner, &shader, depth)?;
    res.shader_class = obj.class.clone();
    res.summary = format!("{} as {}", obj.class, res.summary);
    Some(res)
}

/// A UC2 screen effect, drawn from its first texture input (`Mask`,
/// `Diffuse`, `RemapTexture`, else any) so the surface shows without hiding
/// what is behind it.
fn eval_ps_effect(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let inputs: Vec<(String, ObjectRef)> = obj
        .props
        .iter()
        .filter(|p| p.array_index == 0 && p.type_id == PROP_OBJECT)
        .filter_map(|p| Some((p.name.to_ascii_lowercase(), p.as_object()?)))
        .filter(|(n, r)| !r.is_null() && !n.starts_with("texturestage"))
        .collect();
    let rank = |n: &str| {
        ["mask", "diffuse", "remap"]
            .iter()
            .position(|k| n.contains(k))
            .unwrap_or(3)
    };
    let mut order: Vec<&(String, ObjectRef)> = inputs.iter().collect();
    order.sort_by_key(|(n, _)| rank(n));
    let (from, inner) = order.into_iter().find_map(|(n, r)| {
        let res = child_ref(cx, owner, *r, depth)?;
        res.diffuse.is_some().then(|| (n.clone(), res))
    })?;
    let mut res = start(obj, Some(&inner));
    res.emissive = None;
    res.opacity_texture = None;
    res.reflection = None;
    // A distortion (heat haze, the Iron Spirit shell) bends what is behind
    // it: draw it as faint glass so it never hides the mesh it wraps. A
    // colour remap (the sniper lens) adds its ramp on top.
    let how = if obj.class.to_ascii_lowercase().contains("distortion") {
        set_blend(&mut res.material, BlendMode::Translucent);
        res.material.base_color_tint[3] = 0.15;
        "faint glass"
    } else {
        set_blend(&mut res.material, BlendMode::Additive);
        "additive"
    };
    res.material.two_sided = true;
    res.summary = format!(
        "{} '{}' (screen effect, drawn {how}) {from} -> {}",
        obj.class, obj.name, inner.summary
    );
    Some(res)
}

/// A UC2 `PS*Shader` without a `Diffuse`: its colour comes from the first object property whose
/// name says diffuse (else base/texture/skin), its glow from one that says
/// emissive or self-illumination. Falls back to any input that yields a
/// texture, leaving out environment, specular, rim, mask and team inputs.
fn eval_ps_shader_by_name(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let inputs: Vec<(String, ObjectRef)> = obj
        .props
        .iter()
        .filter(|p| p.array_index == 0 && p.type_id == PROP_OBJECT)
        .filter_map(|p| Some((p.name.to_ascii_lowercase(), p.as_object()?)))
        .filter(|(_, r)| !r.is_null())
        .collect();
    let named = |cx: &mut Cx<'_>, keys: &[&str]| {
        keys.iter().find_map(|k| {
            inputs
                .iter()
                .filter(|(n, _)| n.contains(k))
                .find_map(|(n, r)| Some((n.clone(), child_ref(cx, owner, *r, depth)?)))
        })
    };
    let glow = named(cx, &["emissive", "selfillum", "glow"])
        .filter(|(n, _)| !n.contains("mask"))
        .map(|(_, r)| r);
    const SKIP: [&str; 9] = [
        "env",
        "spec",
        "rim",
        "mask",
        "team",
        "normal",
        "bump",
        "emissive",
        "selfillum",
    ];
    let (from, diffuse) = named(cx, &["diffuse", "base", "texture", "skin"])
        .filter(|(n, r)| r.diffuse.is_some() && !SKIP.iter().any(|k| n.contains(k)))
        .or_else(|| {
            inputs
                .iter()
                .filter(|(n, _)| !SKIP.iter().any(|k| n.contains(k)))
                .find_map(|(n, r)| {
                    let res = child_ref(cx, owner, *r, depth)?;
                    res.diffuse.is_some().then(|| (n.clone(), res))
                })
        })
        .or_else(|| glow.clone().map(|g| ("emissive".into(), g)))?;
    let mut res = start(obj, Some(&diffuse));
    res.emissive = glow.and_then(|g| g.diffuse.or(g.emissive));
    res.summary = format!("{} '{}' {from} -> {}", obj.class, obj.name, diffuse.summary);
    Some(res)
}

/// A plain `Texture` leaf.
fn eval_texture(cx: &mut Cx<'_>, obj: Obj) -> Option<ResolvedUe2Material> {
    let tex = obj.texture?;
    let material = translate_legacy_to_pbr(
        &obj.name,
        Some(tex.clone()),
        None,
        None,
        cx.poly_flags,
        false,
    );
    Some(ResolvedUe2Material {
        material,
        diffuse: Some(tex),
        emissive: None,
        opacity_texture: None,
        reflection: None,
        summary: format!("{} '{}'", obj.class, obj.name),
        shader_class: obj.class,
        opaque: false,
    })
}

/// Re-label a child's result as coming from pass-through object `obj`.
fn rewrap(obj: &Obj, mut res: ResolvedUe2Material) -> ResolvedUe2Material {
    res.material.name = obj.name.clone();
    res.material.source_name = obj.name.clone();
    res.summary = format!("{} '{}' -> {}", obj.class, obj.name, res.summary);
    res.shader_class = obj.class.clone();
    res
}

/// Start a result for `obj`, inheriting the material state of `base`.
fn start(obj: &Obj, base: Option<&ResolvedUe2Material>) -> ResolvedUe2Material {
    let mut res = base.cloned().unwrap_or_else(|| ResolvedUe2Material {
        material: IrMaterial::new(&obj.name),
        diffuse: None,
        emissive: None,
        opacity_texture: None,
        reflection: None,
        shader_class: String::new(),
        summary: String::new(),
        opaque: false,
    });
    res.material.name = obj.name.clone();
    res.material.source_name = obj.name.clone();
    res.shader_class = obj.class.clone();
    res
}

fn set_blend(m: &mut IrMaterial, mode: BlendMode) {
    m.blend_mode = mode;
    m.opacity_mask = mode == BlendMode::Masked;
}

fn eval_shader(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let d = child(cx, owner, obj, "Diffuse", depth);
    let alpha_is_mask = opacity_is_reflection_mask(cx, owner, obj);
    let o = if alpha_is_mask {
        None
    } else {
        child(cx, owner, obj, "Opacity", depth)
    };
    let spec = obj.obj("Specular").is_some();
    let spec_res = child(cx, owner, obj, "Specular", depth);
    let spec_mask = child(cx, owner, obj, "SpecularityMask", depth);
    let spec_cube = obj
        .obj("Specular")
        .and_then(|r| find_cubemap(cx, owner, r, depth + 1));
    let si = child(cx, owner, obj, "SelfIllumination", depth);
    let sim = child(cx, owner, obj, "SelfIlluminationMask", depth);

    if d.is_none() && si.is_none() && o.is_none() {
        let fb = child(cx, owner, obj, "FallbackMaterial", depth)?;
        return Some(rewrap(obj, fb));
    }

    let mut res = start(obj, d.as_ref().or(si.as_ref()).or(o.as_ref()));
    res.emissive = None;
    res.opacity_texture = None;
    res.reflection = None;
    let mut summary = format!("Shader '{}'", obj.name);
    if let Some(d) = &d {
        summary += &format!(" Diffuse=[{}]", d.summary);
    }

    let mut diffuse = d.as_ref().and_then(|x| x.diffuse.clone());
    res.opaque = alpha_is_mask;
    if alpha_is_mask {
        diffuse = diffuse.as_ref().and_then(opaque_copy);
        summary += " (Opacity is the reflection mask: solid)";
    }
    if d.is_none() {
        if let Some(si) = &si {
            // Self-illuminated only: the glow texture is the surface.
            diffuse = si.diffuse.clone();
            res.material.unlit = true;
            res.material.emissive_color = [1.0; 4];
            summary += &format!(" SelfIllumination=[{}] (unlit)", si.summary);
        }
    } else if let Some(glow) = si.as_ref().and_then(tinted_diffuse) {
        let mask = sim.as_ref().and_then(tinted_diffuse);
        if let Some(tex) = mask_emissive(glow, mask, &obj.name) {
            res.material
                .attach_ir_texture(MaterialTextureRole::EmissiveMap, &tex);
            res.material.emissive_color = [1.0; 4];
            res.emissive = Some(tex);
            summary += " +SelfIllumination";
        }
    }

    // UE2 adds Specular x SpecularityMask.alpha on top of the lit diffuse,
    // unlit. Skins with dark diffuse maps and an env-map Specular (chrome,
    // armour) get most of their look from it. A 6-face Cubemap becomes a
    // reflection the renderer samples per view; a 2D view-space TexEnvMap
    // sphere-map is skipped rather than baked as glowing UV seams, and a
    // plain UV texture goes into the glow.
    let mask_tex = spec_mask.as_ref().and_then(|m| m.diffuse.as_ref());
    if d.is_some() {
        if let Some(faces) = &spec_cube {
            if let Some(mt) = mask_tex {
                if let Some(reflection) = build_reflection(faces, mt, &obj.name) {
                    res.reflection = Some(reflection);
                    summary += " +Specular(env map)";
                }
            }
        } else if obj
            .obj("Specular")
            .is_some_and(|r| is_env_map(cx, owner, r, depth + 1))
        {
            summary += " +Specular(sphere env)";
        } else if let (Some(st), Some(mt)) =
            (spec_res.as_ref().and_then(|s| s.diffuse.as_ref()), mask_tex)
        {
            if let Some(tex) = add_specular(res.emissive.as_ref(), st, mt, &obj.name) {
                res.material
                    .attach_ir_texture(MaterialTextureRole::EmissiveMap, &tex);
                res.material.emissive_color = [1.0; 4];
                res.emissive = Some(tex);
                summary += " +Specular(glow)";
            }
        }
    }

    if let Some(op) = o.as_ref().and_then(|o| o.diffuse.as_ref()) {
        if let Some(tex) = composite_opacity(diffuse.as_ref(), op, &obj.name) {
            res.material
                .attach_ir_texture(MaterialTextureRole::OpacityMap, op);
            diffuse = Some(tex);
            res.opacity_texture = Some(op.clone());
            summary += " +Opacity";
        }
    }
    let saved_alpha_tint = res.material.base_color_tint[3];
    if let Some(tex) = &diffuse {
        res.material
            .attach_ir_texture(MaterialTextureRole::BaseColor, tex);
    }
    res.material.base_color_tint[3] = saved_alpha_tint;
    res.diffuse = diffuse;

    // Blend mode: explicit shader settings win over the diffuse texture's own.
    let ob = obj.byte("OutputBlending").unwrap_or(0);
    let alpha_test = obj.bool("AlphaTest");
    if let Some(cut) = obj.threshold("AlphaRef").filter(|c| *c > 0.0) {
        res.material.alpha_cutoff = cut;
    }
    match ob {
        1 => set_blend(&mut res.material, BlendMode::Masked),
        2 | 6 => set_blend(&mut res.material, BlendMode::Modulate),
        3 => set_blend(&mut res.material, BlendMode::Translucent),
        4 => {
            set_blend(&mut res.material, BlendMode::Translucent);
            res.material.base_color_tint[3] = 0.0;
        }
        5 => set_blend(&mut res.material, BlendMode::Additive),
        _ if alpha_test => set_blend(&mut res.material, BlendMode::Masked),
        _ if res.opacity_texture.is_some() => set_blend(&mut res.material, BlendMode::Translucent),
        // OB_Normal with no Opacity is opaque in UE2 (`UShader::RequiresSorting`):
        // the diffuse alpha is a specular mask, so don't inherit the texture's
        // bAlphaTexture blend. A bMasked diffuse still cuts out.
        _ => {
            let masked = res.diffuse.as_ref().is_some_and(|t| t.masked);
            set_blend(
                &mut res.material,
                if masked {
                    BlendMode::Masked
                } else {
                    BlendMode::Opaque
                },
            );
        }
    }
    if ob != 0 {
        summary += &format!(" OutputBlending={ob}");
    }
    if alpha_test {
        summary += " AlphaTest";
    }
    if obj.bool("TwoSided") {
        res.material.two_sided = true;
        summary += " TwoSided";
    }
    if spec && d.is_some() {
        // Blend smoothly between matte (0.70 at alpha=0) and glossy (0.35 at alpha=1)
        // so sparse SpecularityMasks keep cloth and skin matte while opaque trim shines.
        res.material.roughness = match mask_tex.and_then(mean_alpha_norm) {
            Some(mean_a) => (0.70 - 0.35 * mean_a).clamp(0.35, 0.70),
            None => 0.35,
        };
        summary += " Specular";
    }
    res.summary = summary;
    Some(res)
}

fn eval_final_blend(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let inner = child(cx, owner, obj, "Material", depth)
        .or_else(|| child(cx, owner, obj, "FallbackMaterial", depth))?;
    let mut res = start(obj, Some(&inner));
    let fb = obj.byte("FrameBufferBlending").unwrap_or(0);
    let alpha_test = obj.bool("AlphaTest");
    let z_write = obj.bool_or("ZWrite", true);
    if let Some(cut) = obj.threshold("AlphaRef").filter(|c| *c > 0.0) {
        res.material.alpha_cutoff = cut;
    }
    match fb {
        1 | 5 => set_blend(&mut res.material, BlendMode::Modulate),
        2 | 3 if inner.opaque => {}
        // glTF/viewer have no combined depth-writing alpha-test + blend mode; when
        // alpha testing and depth writes are both active (e.g. hair/clothes cutouts),
        // prefer Masked so depth sorting stays intact over soft edges.
        2 | 3 if alpha_test && z_write => set_blend(&mut res.material, BlendMode::Masked),
        2 | 3 => set_blend(&mut res.material, BlendMode::Translucent),
        4 | 6 => set_blend(&mut res.material, BlendMode::Additive),
        7 => {
            set_blend(&mut res.material, BlendMode::Translucent);
            res.material.base_color_tint[3] = 0.0;
        }
        // Overwrite: keep the child's own mode unless alpha-tested.
        _ if alpha_test => set_blend(&mut res.material, BlendMode::Masked),
        _ => {}
    }
    if obj.bool("TwoSided") {
        res.material.two_sided = true;
    }
    res.summary = format!(
        "FinalBlend '{}' FrameBufferBlending={fb}{}{} -> {}",
        obj.name,
        if alpha_test { " AlphaTest" } else { "" },
        if !z_write { " ZWrite=false" } else { "" },
        inner.summary
    );
    Some(res)
}

fn eval_color_modifier(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let inner = child(cx, owner, obj, "Material", depth);
    let color = obj.color("Color").unwrap_or([255; 4]);
    let mut res = start(obj, inner.as_ref());
    if inner.is_none() {
        res.diffuse = solid_texture(&obj.name, [255; 4]);
        if let Some(t) = &res.diffuse {
            res.material
                .attach_ir_texture(MaterialTextureRole::BaseColor, t);
        }
    }
    let f = |c: u8| c as f32 / 255.0;
    let t = &mut res.material.base_color_tint;
    *t = [
        t[0] * f(color[0]),
        t[1] * f(color[1]),
        t[2] * f(color[2]),
        t[3],
    ];
    if obj.bool("AlphaBlend") {
        t[3] *= f(color[3]);
        set_blend(&mut res.material, BlendMode::Translucent);
    }
    if obj.bool("RenderTwoSided") {
        res.material.two_sided = true;
    }
    res.summary = format!(
        "ColorModifier '{}' {:?}{}",
        obj.name,
        color,
        inner
            .as_ref()
            .map(|i| format!(" -> {}", i.summary))
            .unwrap_or_default()
    );
    Some(res)
}

/// `ConstantColor` / `FadeColor`: a 4x4 solid texture plus a matching tint.
fn eval_constant_color(obj: &Obj, prop: &str) -> Option<ResolvedUe2Material> {
    let color = obj.color(prop).unwrap_or([255; 4]);
    let mut res = start(obj, None);
    // White texture, color carried by the tint so it is applied exactly once.
    let tex = solid_texture(&obj.name, [255; 4])?;
    res.material
        .attach_ir_texture(MaterialTextureRole::BaseColor, &tex);
    res.material.base_color_tint = [
        color[0] as f32 / 255.0,
        color[1] as f32 / 255.0,
        color[2] as f32 / 255.0,
        1.0,
    ];
    res.diffuse = Some(tex);
    res.summary = format!("{} '{}' {:?}", obj.class, obj.name, color);
    Some(res)
}

fn eval_combiner(
    cx: &mut Cx<'_>,
    owner: &Owner,
    obj: &Obj,
    depth: usize,
) -> Option<ResolvedUe2Material> {
    let m1 = child(cx, owner, obj, "Material1", depth);
    let m2 = child(cx, owner, obj, "Material2", depth);
    let mask = child(cx, owner, obj, "Mask", depth);
    let color_op = obj.byte("CombineOperation").unwrap_or(0);
    let alpha_op = obj.byte("AlphaOperation").unwrap_or(0);
    let invert = obj.bool("InvertMask");
    let gain = if obj.bool("Modulate4X") {
        4.0
    } else if obj.bool("Modulate2X") {
        2.0
    } else {
        1.0
    };

    let base = m1.as_ref().or(m2.as_ref())?;
    let mut res = start(obj, Some(base));
    // UE2 `UCombiner::IsTranslucent()` is unconditionally false and Combiner
    // carries no TwoSided flag: only an enclosing Shader/FinalBlend or the
    // mesh section's own PolyFlags enables blending, masking, or two-sidedness.
    // Clear child emissive/unlit state alongside `emissive_map` so a
    // SelfIllumination-only child cannot leak a bare white glow.
    set_blend(&mut res.material, blend_mode_from_poly_flags(cx.poly_flags));
    res.material.two_sided = cx.poly_flags & PF_TWO_SIDED != 0;
    res.material.alpha_cutoff = 0.5;
    res.material.unlit = cx.poly_flags & PF_UNLIT != 0;
    res.material.emissive_color = [0.0, 0.0, 0.0, 1.0];
    res.emissive = None;
    res.opacity_texture = None;
    res.reflection = None;
    res.material.emissive_map = None;
    res.material.opacity_map = None;

    let t1 = m1.as_ref().and_then(|m| m.diffuse.as_ref());
    let t2 = m2.as_ref().and_then(|m| m.diffuse.as_ref());
    let tm = mask.as_ref().and_then(tinted_diffuse);
    let tint1 = m1
        .as_ref()
        .map(|m| m.material.base_color_tint)
        .unwrap_or([1.0; 4]);
    let tint2 = m2
        .as_ref()
        .map(|m| m.material.base_color_tint)
        .unwrap_or([1.0; 4]);

    let (tex, note) = match (t1, t2) {
        (Some(a), Some(b)) => {
            res.material.base_color_tint = [1.0; 4];
            (
                combine(
                    a, b, tint1, tint2, tm, color_op, alpha_op, invert, gain, &obj.name,
                ),
                "composited",
            )
        }
        // One side unresolved: fall back cleanly to the side we have.
        (Some(a), None) => (Some(a.clone()), "Material2 unresolved, using Material1"),
        (None, Some(b)) => {
            res.material.base_color_tint = tint2;
            (Some(b.clone()), "Material1 unresolved, using Material2")
        }
        (None, None) => (None, "no textures"),
    };
    res.diffuse = tex;
    if let Some(t) = &mut res.diffuse {
        t.masked = false;
        t.alpha_texture = false;
        t.two_sided = false;
    }
    let saved_alpha_tint = res.material.base_color_tint[3];
    if let Some(t) = &res.diffuse {
        res.material
            .attach_ir_texture(MaterialTextureRole::BaseColor, t);
    }
    res.material.base_color_tint[3] = saved_alpha_tint;
    res.summary = format!(
        "Combiner '{}' color_op={color_op} alpha_op={alpha_op} ({note})",
        obj.name
    );
    Some(res)
}

// ---- pixel helpers -------------------------------------------------------

fn base_px(t: &IrTexture) -> Option<(usize, usize, &[u8])> {
    let m = t.base()?;
    (m.width > 0 && m.height > 0).then_some((m.width as usize, m.height as usize, &m.pixels[..]))
}

fn make_tex(
    name: &str,
    w: usize,
    h: usize,
    pixels: Vec<u8>,
    like: Option<&IrTexture>,
) -> Option<IrTexture> {
    let mut t = IrTexture::new(name);
    if let Some(l) = like {
        t.srgb = l.srgb;
        t.masked = l.masked;
        t.alpha_texture = l.alpha_texture;
        t.two_sided = l.two_sided;
    }
    t.push_mip(IrTextureMip::new(w as u32, h as u32, pixels).ok()?)
        .ok()?;
    Some(t)
}

/// UC2 (Xbox) skins reuse one texture's alpha for everything. The ShenuCycle
/// bike's Shader takes `Opacity` from the diffuse texture whose alpha its
/// `Combiner` already uses as the env-map `Mask`, under an alpha-blend
/// `FinalBlend`; read as UE2 PC rules, the bike is 70% see-through. When a
/// UC2 Shader's `Opacity` is the plain texture that its Diffuse Combiner
/// (Add_With_Mask_Modulation) uses as both base colour and `Mask`, that alpha
/// is a reflection mask, and the surface is solid.
fn opacity_is_reflection_mask(cx: &mut Cx<'_>, owner: &Owner, obj: &Obj) -> bool {
    let uc2 = cx
        .resolver
        .get_package(owner.as_deref())
        .is_some_and(|(p, _)| p.header.is_uc2());
    if !uc2 {
        return false;
    }
    let (Some(op), Some(dr)) = (obj.obj("Opacity"), obj.obj("Diffuse")) else {
        return false;
    };
    let Some(op_at) = locate(cx, owner, op) else {
        return false;
    };
    let Some((d_owner, d_idx)) = locate(cx, owner, dr) else {
        return false;
    };
    let Some(diffuse) = load_object(cx, &d_owner, d_idx) else {
        return false;
    };
    // CO_Add_With_Mask_Modulation: Material2 + Material1 * Mask.alpha.
    if !diffuse.class.eq_ignore_ascii_case("Combiner")
        || diffuse.byte("CombineOperation") != Some(6)
    {
        return false;
    }
    let same = |cx: &mut Cx<'_>, prop: &str| {
        diffuse
            .obj(prop)
            .and_then(|r| locate(cx, &d_owner, r))
            .is_some_and(|at| at == op_at)
    };
    // The base colour texture masks its own env map and is the Opacity.
    // An effect whose Opacity is an animated env map (UC2's bio goo) is not.
    if !(same(cx, "Mask") && same(cx, "Material2")) {
        return false;
    }
    let (o_owner, o_idx) = op_at;
    load_object(cx, &o_owner, o_idx).is_some_and(|o| o.class.eq_ignore_ascii_case("Texture"))
}

/// `t` with every alpha set to 255 (and no cut-out).
fn opaque_copy(t: &IrTexture) -> Option<IrTexture> {
    let (w, h, px) = base_px(t)?;
    let mut rgba = px.to_vec();
    for p in rgba.as_chunks_mut::<4>().0 {
        p[3] = 255;
    }
    let derived = format!("{}__opaque", t.name);
    let mut out = make_tex(&derived, w, h, rgba, Some(t))?;
    out.masked = false;
    out.alpha_texture = false;
    Some(out)
}

fn solid_texture(name: &str, rgba: [u8; 4]) -> Option<IrTexture> {
    make_tex(name, 4, 4, rgba.repeat(16), None)
}

/// Bilinear resample of an RGBA8 image (clone when sizes match).
fn resample(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let mut out = vec![0u8; dw * dh * 4];
    let axis = |d: usize, dn: usize, sn: usize| {
        let f = ((d as f32 + 0.5) * sn as f32 / dn as f32 - 0.5).clamp(0.0, (sn - 1) as f32);
        let i0 = f.floor() as usize;
        (i0, (i0 + 1).min(sn - 1), f - i0 as f32)
    };
    for y in 0..dh {
        let (y0, y1, ty) = axis(y, dh, sh);
        for x in 0..dw {
            let (x0, x1, tx) = axis(x, dw, sw);
            for c in 0..4 {
                let p = |xx: usize, yy: usize| src[(yy * sw + xx) * 4 + c] as f32;
                let top = p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx;
                let bot = p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx;
                out[(y * dw + x) * 4 + c] = (top * (1.0 - ty) + bot * ty).round() as u8;
            }
        }
    }
    out
}

fn luminance(p: &[u8], tint: [f32; 4]) -> f32 {
    (0.299 * p[0] as f32 * tint[0] + 0.587 * p[1] as f32 * tint[1] + 0.114 * p[2] as f32 * tint[2])
        / 255.0
}

/// Scalar mask values (0..1) for an RGBA8 image: the alpha channel when any
/// texel is not fully opaque, else luminance.
fn scalar_mask(px: &[u8]) -> Vec<f32> {
    let chunks = px.as_chunks::<4>().0;
    let use_alpha = chunks.iter().any(|p| p[3] < 255);
    chunks
        .iter()
        .map(|p| {
            if use_alpha {
                p[3] as f32 / 255.0
            } else {
                luminance(p, [1.0; 4])
            }
        })
        .collect()
}

/// Write `opacity` into the alpha of `diffuse` (white RGB when absent).
pub(crate) fn composite_opacity(
    diffuse: Option<&IrTexture>,
    opacity: &IrTexture,
    name: &str,
) -> Option<IrTexture> {
    let (ow, oh, opx) = base_px(opacity)?;
    let (w, h, mut rgba) = match diffuse.and_then(base_px) {
        Some((w, h, px)) => (w, h, px.to_vec()),
        None => (ow, oh, [255, 255, 255, 255].repeat(ow * oh)),
    };
    // Alpha source is chosen on the original opacity, then resampled.
    let mask = scalar_mask(opx);
    let mask_px: Vec<u8> = mask
        .iter()
        .flat_map(|m| {
            let v = (m * 255.0).round() as u8;
            [v, v, v, 255]
        })
        .collect();
    let rs = resample(&mask_px, ow, oh, w, h);
    for (dst, m) in rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(rs.as_chunks::<4>().0)
    {
        dst[3] = m[0];
    }
    let tex_name = match diffuse {
        Some(d) => format!("{}__{name}__opacity", d.name),
        None => format!("{name}__opacity"),
    };
    make_tex(&tex_name, w, h, rgba, diffuse.or(Some(opacity)))
}

fn is_tex_modifier_class(class: &str) -> bool {
    !matches!(
        class,
        "texture"
            | "shader"
            | "finalblend"
            | "combiner"
            | "colormodifier"
            | "constantcolor"
            | "fadecolor"
            | "materialswitch"
            | "materialsequence"
            | "fallbackmaterial"
            | "scriptedtexture"
            | "cubemap"
    )
}

/// True when `reference` resolves to a 2D view-space `TexEnvMap` (sphere map).
fn is_env_map(cx: &mut Cx<'_>, owner: &Owner, reference: ObjectRef, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let Some((o, i)) = locate(cx, owner, reference) else {
        return false;
    };
    let Some(obj) = load_object(cx, &o, i) else {
        return false;
    };
    let class = obj.class.to_ascii_lowercase();
    if class == "texenvmap" {
        return true;
    }
    if !is_tex_modifier_class(class.as_str()) {
        return false;
    }
    obj.obj("Material")
        .is_some_and(|inner| is_env_map(cx, &o, inner, depth + 1))
}

/// Mean normalized alpha (`0.0..=1.0`) of `tex`'s base mip.
fn mean_alpha_norm(tex: &IrTexture) -> Option<f32> {
    let (_, _, px) = base_px(tex)?;
    let (chunks, _) = px.as_chunks::<4>();
    if chunks.is_empty() {
        return None;
    }
    let sum: u64 = chunks.iter().map(|c| c[3] as u64).sum();
    Some(sum as f32 / (chunks.len() as f32 * 255.0))
}

/// The six faces of the `Cubemap` behind `reference` (following
/// `TexEnvMap` and other `TexModifier`s), in `Faces[]` order.
fn find_cubemap(
    cx: &mut Cx<'_>,
    owner: &Owner,
    reference: ObjectRef,
    depth: usize,
) -> Option<Vec<IrTexture>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let (o, i) = locate(cx, owner, reference)?;
    let obj = load_object(cx, &o, i)?;
    let class = obj.class.to_ascii_lowercase();
    if class == "cubemap" {
        let mut faces = Vec::with_capacity(6);
        for k in 0..6 {
            let face = obj
                .props
                .iter()
                .find(|p| {
                    p.array_index == k
                        && p.type_id == PROP_OBJECT
                        && p.name.eq_ignore_ascii_case("Faces")
                })
                .and_then(|p| p.as_object())
                .filter(|r| !r.is_null())?;
            let res = child_ref(cx, &o, face, depth)?;
            faces.push(res.diffuse?);
        }
        return Some(faces);
    }
    if !is_tex_modifier_class(class.as_str()) {
        return None;
    }
    find_cubemap(cx, &o, obj.obj("Material")?, depth + 1)
}

/// Width of the latitude-longitude reflection texture (height is half).
const REFLECTION_WIDTH: usize = 512;

/// Unwrap cube `faces` (+X, -X, +Y, -Y, +Z, -Z, looked up with Unreal
/// world directions as UE2 does) to latitude-longitude, and pair it with
/// `mask`'s alpha channel (UE2 reads only the alpha; DXT1 masks are fully on).
fn build_reflection(faces: &[IrTexture], mask: &IrTexture, name: &str) -> Option<IrReflection> {
    let px: Vec<(usize, usize, &[u8])> = faces.iter().map(base_px).collect::<Option<_>>()?;
    let (w, h) = (REFLECTION_WIDTH, REFLECTION_WIDTH / 2);
    let mut env = Vec::with_capacity(w * h * 4);
    for j in 0..h {
        let theta = (j as f32 + 0.5) / h as f32 * std::f32::consts::PI;
        for i in 0..w {
            let phi = ((i as f32 + 0.5) / w as f32 - 0.5) * std::f32::consts::TAU;
            let d = [
                theta.sin() * phi.cos(),
                theta.sin() * phi.sin(),
                theta.cos(),
            ];
            env.extend(cube_sample(&px, d));
        }
    }
    let first = faces.first()?;
    let mut env_tex = make_tex(&format!("{name}__reflection"), w, h, env, Some(first))?;
    env_tex.srgb = true;
    env_tex.masked = false;
    env_tex.alpha_texture = false;
    let (mw, mh, mpx) = base_px(mask)?;
    let m: Vec<u8> = mpx
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[3], p[3], p[3], 255])
        .collect();
    let mut mask_tex = make_tex(
        &format!("{}__{name}__reflect_mask", mask.name),
        mw,
        mh,
        m,
        None,
    )?;
    mask_tex.srgb = false;
    Some(IrReflection {
        env: env_tex,
        mask: mask_tex,
    })
}

/// Nearest texel of a cubemap in direction `d` (D3D face layout).
fn cube_sample(faces: &[(usize, usize, &[u8])], d: [f32; 3]) -> [u8; 4] {
    let [x, y, z] = d;
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    let (face, sc, tc, ma) = if ax >= ay && ax >= az {
        if x > 0.0 {
            (0, -z, -y, ax)
        } else {
            (1, z, -y, ax)
        }
    } else if ay >= az {
        if y > 0.0 {
            (2, x, z, ay)
        } else {
            (3, x, -z, ay)
        }
    } else if z > 0.0 {
        (4, x, -y, az)
    } else {
        (5, -x, -y, az)
    };
    let (fw, fh, fp) = faces[face];
    let u = ((sc / ma + 1.0) * 0.5 * fw as f32).clamp(0.0, fw as f32 - 1.0) as usize;
    let v = ((tc / ma + 1.0) * 0.5 * fh as f32).clamp(0.0, fh as f32 - 1.0) as usize;
    let o = (v * fw + u) * 4;
    [fp[o], fp[o + 1], fp[o + 2], 255]
}

/// `glow + specular x mask.alpha`, at the larger of the glow and mask sizes.
fn add_specular(
    glow: Option<&IrTexture>,
    spec: &IrTexture,
    mask: &IrTexture,
    name: &str,
) -> Option<IrTexture> {
    let (mw, mh, mpx) = base_px(mask)?;
    let (w, h) = match glow.and_then(base_px) {
        Some((gw, gh, _)) if gw * gh > mw * mh => (gw, gh),
        _ => (mw, mh),
    };
    // UE2 reads the mask's alpha channel only (DXT1 masks are fully on).
    let m: Vec<f32> = resample(mpx, mw, mh, w, h)
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[3] as f32 / 255.0)
        .collect();
    let mut out = match glow.and_then(base_px) {
        Some((gw, gh, gpx)) => resample(gpx, gw, gh, w, h),
        None => [0, 0, 0, 255].repeat(w * h),
    };
    let (sw, sh, spx) = base_px(spec)?;
    let spec_px = resample(spx, sw, sh, w, h);
    for (i, (dst, k)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&m).enumerate() {
        for c in 0..3 {
            let s = spec_px[i * 4 + c] as f32;
            dst[c] = (dst[c] as f32 + s * k).round().min(255.0) as u8;
        }
        dst[3] = 255;
    }
    let tex_name = format!("{}__{name}__specular", mask.name);
    make_tex(&tex_name, w, h, out, Some(mask)).map(|mut t| {
        t.masked = false;
        t.alpha_texture = false;
        t
    })
}

fn tinted_diffuse(m: &ResolvedUe2Material) -> Option<(&IrTexture, [f32; 4])> {
    Some((m.diffuse.as_ref()?, m.material.base_color_tint))
}

/// Multiply a glow texture by its mask (when present).
fn mask_emissive(
    (glow, tint): (&IrTexture, [f32; 4]),
    mask: Option<(&IrTexture, [f32; 4])>,
    name: &str,
) -> Option<IrTexture> {
    let (w, h, px) = base_px(glow)?;
    let mut out = px.to_vec();
    let mask = mask.and_then(|(tex, tint)| {
        let (mw, mh, mpx) = base_px(tex)?;
        Some((resample(mpx, mw, mh, w, h), tint))
    });
    for (i, p) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let l = mask
            .as_ref()
            .map_or(1.0, |(px, tint)| luminance(&px[i * 4..], *tint));
        for c in 0..3 {
            p[c] = (p[c] as f32 * tint[c] * l).round() as u8;
        }
        p[3] = 255;
    }
    let tex_name = format!("{}__{name}__emissive", glow.name);
    make_tex(&tex_name, w, h, out, Some(glow))
}

/// Composite two textures (and an optional mask) per UE2 `Combiner` operations.
/// For `CO_AlphaBlend_With_Mask`, black (0.0) reveals `Material1` and white
/// (1.0) reveals `Material2` (flipped when `InvertMask` is true).
#[allow(clippy::too_many_arguments)]
fn combine(
    a: &IrTexture,
    b: &IrTexture,
    tint1: [f32; 4],
    tint2: [f32; 4],
    mask: Option<(&IrTexture, [f32; 4])>,
    color_op: u8,
    alpha_op: u8,
    invert: bool,
    gain: f32,
    name: &str,
) -> Option<IrTexture> {
    let (aw, ah, pa) = base_px(a)?;
    let (bw, bh, pb) = base_px(b)?;
    let (w, h) = (aw.max(bw), ah.max(bh));
    if w.checked_mul(h)? > 8192 * 8192 {
        return None;
    }
    let p1 = resample(pa, aw, ah, w, h);
    let p2 = resample(pb, bw, bh, w, h);
    let mask_px = mask
        .and_then(|(tex, _)| base_px(tex))
        .map(|(mw, mh, mp)| resample(mp, mw, mh, w, h));
    let mask_tint = mask.map_or([1.0; 4], |(_, tint)| tint);
    let mask_scalar = mask_px.as_deref().map(scalar_mask);

    let mut out = vec![0u8; w * h * 4];
    for i in 0..w * h {
        let px = |s: &[u8], tint: [f32; 4]| -> ([f32; 3], f32) {
            let p = &s[i * 4..i * 4 + 4];
            (
                [
                    (p[0] as f32 / 255.0) * tint[0],
                    (p[1] as f32 / 255.0) * tint[1],
                    (p[2] as f32 / 255.0) * tint[2],
                ],
                (p[3] as f32 / 255.0) * tint[3],
            )
        };
        let (c1, a1) = px(&p1, tint1);
        let (c2, a2) = px(&p2, tint2);
        let m = mask_scalar
            .as_ref()
            .map(|s| if invert { 1.0 - s[i] } else { s[i] });
        let mm = m.unwrap_or(1.0);
        let mc = mask_px.as_deref().map(|s| px(s, mask_tint).0);

        let mut c = [0.0f32; 3];
        for k in 0..3 {
            c[k] = match color_op {
                1 => c2[k],
                2 => c1[k] * c2[k],
                3 => c1[k] + c2[k],
                4 => c1[k] - c2[k],
                5 => c1[k] * (1.0 - mm) + c2[k] * mm,
                // CO_Add_With_Mask_Modulation: Material1 (typically a TexEnvMap) modulated
                // by Mask, added onto Material2 (diffuse) — matches UE2's D3D stage setup
                // with Arg1=Material2, Arg2=Material1 under D3DTOP_MODULATEALPHA_ADDCOLOR.
                6 => c1[k] * mm + c2[k],
                7 => mc.map(|v| v[k]).unwrap_or(c1[k]),
                _ => c1[k],
            } * gain;
        }
        let alpha = match alpha_op {
            0 => m.unwrap_or(a1),
            1 => a1 * a2,
            2 => a1 + a2,
            4 => a2,
            _ => a1,
        };
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        out[i * 4..i * 4 + 4].copy_from_slice(&[q(c[0]), q(c[1]), q(c[2]), q(alpha)]);
    }
    make_tex(name, w, h, out, Some(a))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codecs::texture::TEXF_RGBA8;
    use crate::package::EngineGeneration;
    use crate::package::{
        ExportEntry, ImportEntry, NameTableEntry, PackageHeader, PACKAGE_FILE_TAG,
    };

    /// Compact index for small |values| (< 64).
    fn ci(v: i32) -> u8 {
        assert!(v.abs() < 64);
        if v < 0 {
            0x80 | v.unsigned_abs() as u8
        } else {
            v as u8
        }
    }

    #[derive(Default)]
    struct Builder {
        names: Vec<String>,
        classes: Vec<String>,
        exports: Vec<(usize, String, Vec<u8>)>,
        /// Write a UC2 (v140, licensee 0) header instead of UT2004's.
        uc2: bool,
    }

    impl Builder {
        fn name(&mut self, n: &str) -> u8 {
            if self.names.is_empty() {
                self.names.push("None".into());
            }
            let i = self.names.iter().position(|x| x == n).unwrap_or_else(|| {
                self.names.push(n.into());
                self.names.len() - 1
            });
            ci(i as i32)
        }

        fn add(&mut self, class: &str, name: &str, props: Vec<u8>) -> i32 {
            let ci_idx = self
                .classes
                .iter()
                .position(|c| c == class)
                .unwrap_or_else(|| {
                    self.classes.push(class.into());
                    self.classes.len() - 1
                });
            self.exports.push((ci_idx, name.into(), props));
            self.exports.len() as i32 // raw 1-based object ref
        }

        /// 2x2 solid RGBA8 texture.
        fn texture(&mut self, name: &str, rgba: [u8; 4], masked: bool) -> i32 {
            self.texture_quad(name, [rgba; 4], masked, false, false)
        }

        /// 2x2 RGBA8 texture with explicit pixels and surface flags.
        fn texture_quad(
            &mut self,
            name: &str,
            pixels: [[u8; 4]; 4],
            masked: bool,
            alpha_texture: bool,
            two_sided: bool,
        ) -> i32 {
            let mut b = Vec::new();
            b.extend([self.name("Format"), 0x01, TEXF_RGBA8]);
            if masked {
                b.extend([self.name("bMasked"), 0x03 | 0x80]);
            }
            if alpha_texture {
                b.extend([self.name("bAlphaTexture"), 0x03 | 0x80]);
            }
            if two_sided {
                b.extend([self.name("bTwoSided"), 0x03 | 0x80]);
            }
            b.push(self.name("None"));
            b.push(ci(1)); // mip count
            let bytes: Vec<u8> = pixels
                .iter()
                .flat_map(|[r, g, b, a]| [*b, *g, *r, *a])
                .collect();
            b.extend(0i32.to_le_bytes()); // lazy skip pos
            b.push(ci(bytes.len() as i32));
            b.extend(&bytes);
            b.extend(2i32.to_le_bytes());
            b.extend(2i32.to_le_bytes());
            b.extend([1, 1]);
            self.add("Texture", name, b)
        }

        fn mat(&mut self, class: &str, name: &str, props: &[Vec<u8>]) -> i32 {
            let mut b: Vec<u8> = props.iter().flatten().copied().collect();
            b.push(self.name("None"));
            self.add(class, name, b)
        }

        fn obj(&mut self, prop: &str, target: i32) -> Vec<u8> {
            vec![self.name(prop), 0x05, ci(target)]
        }

        fn byte(&mut self, prop: &str, v: u8) -> Vec<u8> {
            vec![self.name(prop), 0x01, v]
        }

        fn flag(&mut self, prop: &str, v: bool) -> Vec<u8> {
            vec![self.name(prop), 0x03 | if v { 0x80 } else { 0 }]
        }

        fn color(&mut self, prop: &str, c: [u8; 4]) -> Vec<u8> {
            let mut v = vec![self.name(prop), 0x0A | 0x20, self.name("Color")];
            v.extend([c[2], c[1], c[0], c[3]]);
            v
        }

        fn finish(mut self) -> TestResolver {
            let mut data = Vec::new();
            let mut exports = Vec::new();
            for (class, name, bytes) in &self.exports {
                exports.push(ExportEntry {
                    class: ObjectRef::Import(*class as u32),
                    super_field: ObjectRef::Null,
                    archetype: ObjectRef::Null,
                    outer: ObjectRef::Null,
                    object_name: name.clone(),
                    flags: 0,
                    serial_size: bytes.len() as i64,
                    serial_offset: data.len() as i64,
                });
                data.extend(bytes);
            }
            let names: Vec<NameTableEntry> = self
                .names
                .drain(..)
                .map(|name| NameTableEntry {
                    name,
                    ..Default::default()
                })
                .collect();
            let pkg = Package {
                header: PackageHeader {
                    tag: PACKAGE_FILE_TAG,
                    generation: EngineGeneration::Ue2,
                    version: if self.uc2 { 140 } else { 128 },
                    licensee_version: if self.uc2 { 0 } else { 29 },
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
                    import_count: self.classes.len() as i32,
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
                },
                names,
                imports: self
                    .classes
                    .iter()
                    .map(|c| ImportEntry {
                        class_package: "Core".into(),
                        class_name: "Class".into(),
                        outer: ObjectRef::Null,
                        object_name: c.clone(),
                    })
                    .collect(),
                exports,
                reverse_bytes: false,
                source_dir: None,
            };
            TestResolver { pkg, data }
        }
    }

    struct TestResolver {
        pkg: Package,
        data: Vec<u8>,
    }

    impl Ue2PackageResolver for TestResolver {
        fn resolve_ref(
            &mut self,
            _: Option<&str>,
            _: ObjectRef,
        ) -> Option<(Option<String>, usize)> {
            None
        }
        fn get_package(&mut self, _: Option<&str>) -> Option<(&Package, &[u8])> {
            Some((&self.pkg, &self.data))
        }
    }

    fn run(b: Builder, top: i32, flags: u32) -> Option<ResolvedUe2Material> {
        let mut r = b.finish();
        resolve_ue2_material(None, (top - 1) as usize, &mut r, flags)
    }

    fn px0(t: &Option<IrTexture>) -> [u8; 4] {
        t.as_ref().unwrap().base().unwrap().pixels[..4]
            .try_into()
            .unwrap()
    }

    /// The ShenuCycle graph: FinalBlend(AlphaBlend) -> Shader(Diffuse =
    /// Combiner(EnvMap + Diffuse, Mask = Diffuse), Opacity = Diffuse).
    fn shenu_cycle(uc2: bool) -> ResolvedUe2Material {
        let mut b = Builder {
            uc2,
            ..Default::default()
        };
        let d = b.texture("Shenu_Diffuse", [174, 75, 101, 75], false);
        let env = b.texture("Env", [97, 107, 76, 255], false);
        let kp = [
            b.byte("CombineOperation", 6),
            b.obj("Material1", env),
            b.obj("Material2", d),
            b.obj("Mask", d),
        ];
        let k = b.mat("Combiner", "Shenu_Combiner", &kp);
        let sp = [
            b.obj("Diffuse", k),
            b.obj("Opacity", d),
            b.flag("TwoSided", true),
        ];
        let s = b.mat("Shader", "Shenu_Shader", &sp);
        let fp = [b.byte("FrameBufferBlending", 2), b.obj("Material", s)];
        let f = b.mat("FinalBlend", "Shenu_FinalBlend", &fp);
        run(b, f, 0).unwrap()
    }

    #[test]
    fn uc2_opacity_that_masks_the_env_map_stays_solid() {
        let res = shenu_cycle(true);
        assert_eq!(
            res.material.blend_mode,
            BlendMode::Opaque,
            "{}",
            res.summary
        );
        assert_eq!(px0(&res.diffuse)[3], 255);
        assert!(res.opacity_texture.is_none());
        assert!(res.material.two_sided);
    }

    #[test]
    fn uc2_goo_with_an_env_map_opacity_stays_see_through() {
        // GooBall: Shader(Diffuse = Combiner(Add, Material2 = Mask = env
        // map), Opacity = that env map); no FinalBlend.
        let mut b = Builder {
            uc2: true,
            ..Default::default()
        };
        let sma = b.texture("SMA", [5, 15, 0, 153], false);
        let ep = [b.obj("Material", sma)];
        let env = b.mat("TexEnvMap", "SM", &ep);
        let goo = b.texture("darkgoo2", [49, 48, 29, 255], false);
        let kp = [
            b.byte("CombineOperation", 3),
            b.byte("AlphaOperation", 2),
            b.obj("Material1", goo),
            b.obj("Material2", env),
            b.obj("Mask", env),
        ];
        let k = b.mat("Combiner", "C1", &kp);
        let sp = [b.obj("Diffuse", k), b.obj("Opacity", env)];
        let s = b.mat("Shader", "BioSphere_Skin", &sp);
        let res = run(b, s, 0).unwrap();
        assert_eq!(
            res.material.blend_mode,
            BlendMode::Translucent,
            "{}",
            res.summary
        );
        assert!(!res.opaque);
    }

    #[test]
    fn uc2_screen_effect_draws_its_texture_additive() {
        let mut b = Builder::default();
        let m = b.texture("Invis_dist_diffuse", [90, 90, 120, 255], false);
        let rp = [b.obj("Material", m)];
        let rot = b.mat("TexRotator", "Rot", &rp);
        let p = [
            b.obj("DistortionMaterial", rot),
            b.obj("Mask", m),
            b.flag("bTwoSided", true),
        ];
        let e = b.mat("PSDistortionMaterial", "Invis_distort", &p);
        let res = run(b, e, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [90, 90, 120, 255]);
        assert_eq!(res.material.blend_mode, BlendMode::Translucent);
        assert!(res.material.base_color_tint[3] < 0.5);
        assert!(res.summary.contains("screen effect"), "{}", res.summary);
    }

    #[test]
    fn ut2004_keeps_the_same_graph_see_through() {
        let res = shenu_cycle(false);
        assert_eq!(res.material.blend_mode, BlendMode::Translucent);
        assert_eq!(px0(&res.diffuse)[3], 75);
    }

    #[test]
    fn uc2_ps_emissive_skin_shader_reads_like_a_shader() {
        // Property layout of LiandriBotA_Head_EPShader in T_CharacterSkins.
        let mut b = Builder::default();
        let env = b.texture("Env", [200, 200, 200, 255], false);
        let d = b.texture("Head_Diffuse", [40, 80, 120, 255], false);
        let m = b.texture("Head_EMask", [255, 255, 255, 255], false);
        let p = [
            b.obj("EmissiveMask", m),
            b.obj("Diffuse", d),
            b.obj("Specular", env),
            b.obj("RimLight", env),
            b.flag("bIsTwoSided", true),
            b.obj("TextureStage0", d),
        ];
        let s = b.mat("PSEmissiveSkinShader", "Head_EPShader", &p);
        let res = run(b, s, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [40, 80, 120, 255]);
        assert!(res.emissive.is_some(), "{}", res.summary);
        assert!(res.reflection.is_none());
        assert!(res.material.two_sided);
        assert_eq!(res.shader_class, "PSEmissiveSkinShader");
    }

    #[test]
    fn uc2_ps_shader_without_diffuse_takes_named_inputs() {
        let mut b = Builder::default();
        let env = b.texture("Env", [200, 200, 200, 255], false);
        let d = b.texture("Body_Diffuse", [40, 80, 120, 255], false);
        let team = b.texture("Body_Team_Diffuse", [255, 0, 0, 255], false);
        let p = [
            b.obj("EnvMap", env),
            b.obj("TeamDiffuse", team),
            b.obj("DiffuseTexture", d),
        ];
        let s = b.mat("PSSkinShader", "Body_PShader", &p);
        let res = run(b, s, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [40, 80, 120, 255]);
    }

    #[test]
    fn uc2_ps_shader_without_a_diffuse_name_uses_a_plain_input() {
        let mut b = Builder::default();
        let spec = b.texture("Spec", [9, 9, 9, 255], false);
        let d = b.texture("Skin", [70, 60, 50, 255], false);
        let p = [b.obj("SpecularMap", spec), b.obj("Layer0", d)];
        let s = b.mat("PSSkinShader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [70, 60, 50, 255]);
        assert!(res.emissive.is_none());
    }

    #[test]
    fn shader_env_specular_becomes_a_reflection() {
        // Dark diffuse, env-map Specular masked by the mask's alpha (a
        // common armour skin pattern).
        let mut b = Builder::default();
        let d = b.texture("D", [30, 30, 30, 255], false);
        let colours = [
            [255, 0, 0, 255],
            [0, 255, 0, 255],
            [0, 0, 255, 255],
            [255, 255, 0, 255],
            [255, 255, 255, 255],
            [10, 10, 10, 255],
        ];
        let mut cp = Vec::new();
        for (k, c) in colours.iter().enumerate() {
            let f = b.texture(&format!("Env{k}"), *c, false);
            let mut prop = b.obj("Faces", f);
            if k > 0 {
                // Static-array element: array-index flag + index byte.
                prop[1] |= 0x80;
                prop.insert(2, k as u8);
            }
            cp.push(prop);
        }
        let cube = b.mat("Cubemap", "Cube", &cp);
        let ep = [b.obj("Material", cube)];
        let env = b.mat("TexEnvMap", "Env", &ep);
        let m = b.texture_quad(
            "M",
            [[0, 0, 0, 255], [0, 0, 0, 0], [0, 0, 0, 255], [0, 0, 0, 0]],
            false,
            false,
            false,
        );
        let p = [
            b.obj("Diffuse", d),
            b.obj("Specular", env),
            b.obj("SpecularityMask", m),
        ];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [30, 30, 30, 255]);
        assert!(res.emissive.is_none());
        assert!(
            res.summary.contains("+Specular(env map)"),
            "{}",
            res.summary
        );
        let r = res.reflection.as_ref().expect("reflection");
        // Mask alpha in R.
        let mp = &r.mask.base().unwrap().pixels;
        assert_eq!(&mp[..8], &[255, 255, 255, 255, 0, 0, 0, 255]);
        // Top row of the unwrap looks up (+Z face, white), bottom down (-Z).
        let e = r.env.base().unwrap();
        let (w, h) = (e.width as usize, e.height as usize);
        assert_eq!(&e.pixels[..3], &[255, 255, 255]);
        let last = ((h - 1) * w) * 4;
        assert_eq!(&e.pixels[last..last + 3], &[10, 10, 10]);
        // The middle row at azimuth 0 looks along +X (red).
        let mid = ((h / 2) * w + w / 2) * 4;
        assert_eq!(&e.pixels[mid..mid + 3], &[255, 0, 0]);

        // No SpecularityMask: unchanged, no glow or reflection.
        let mut b = Builder::default();
        let d = b.texture("D", [30, 30, 30, 255], false);
        let sp = b.texture("Sp", [200, 200, 200, 255], false);
        let p = [b.obj("Diffuse", d), b.obj("Specular", sp)];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert!(res.emissive.is_none() && res.reflection.is_none());
    }

    #[test]
    fn shader_specular_adds_to_self_illumination() {
        let mut b = Builder::default();
        let d = b.texture("D", [30, 30, 30, 255], false);
        let sp = b.texture("Sp", [100, 50, 20, 255], false);
        let m = b.texture("M", [0, 0, 0, 255], false);
        let si = b.texture("Glow", [10, 20, 30, 255], false);
        let p = [
            b.obj("Diffuse", d),
            b.obj("Specular", sp),
            b.obj("SpecularityMask", m),
            b.obj("SelfIllumination", si),
        ];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        // UE2 reads only the mask's alpha: 255 here, so the full specular adds.
        assert_eq!(px0(&res.emissive)[..3], [110, 70, 50]);
    }

    #[test]
    fn class_list() {
        for c in ["Shader", "texpanner", "Cubemap", "FadeColor", "Texture"] {
            assert!(is_ue2_material_class(c), "{c}");
        }
        assert!(!is_ue2_material_class("StaticMesh"));
    }

    #[test]
    fn plain_texture_alpha_does_not_imply_transparency() {
        let mut b = Builder::default();
        let t = b.texture("T", [10, 20, 30, 0], false); // gloss-in-alpha style
        let res = run(b, t, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Opaque);
        let mut b = Builder::default();
        let t = b.texture("T", [10, 20, 30, 255], true);
        assert_eq!(run(b, t, 0).unwrap().material.blend_mode, BlendMode::Masked);
        let mut b = Builder::default();
        let t = b.texture("T", [10, 20, 30, 255], false);
        assert_eq!(
            run(b, t, crate::ir::material::PF_MASKED)
                .unwrap()
                .material
                .blend_mode,
            BlendMode::Masked
        );
    }

    #[test]
    fn shader_opacity_alpha_and_luminance() {
        let mut b = Builder::default();
        let d = b.texture("D", [200, 100, 50, 255], false);
        let o = b.texture("O", [255, 255, 255, 128], false);
        let p = [b.obj("Diffuse", d), b.obj("Opacity", o)];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [200, 100, 50, 128]);
        assert_eq!(res.material.blend_mode, BlendMode::Translucent);
        assert!(res.opacity_texture.is_some());
        assert_eq!(res.material.opacity_map.as_deref(), Some("O"));

        // Fully opaque opacity texture: luminance drives alpha; Diffuse absent -> white.
        let mut b = Builder::default();
        let o = b.texture("O", [128, 128, 128, 255], false);
        let p = [b.obj("Opacity", o)];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        let px = px0(&res.diffuse);
        assert_eq!(&px[..3], &[255, 255, 255]);
        assert!((127..=129).contains(&px[3]));
    }

    #[test]
    fn shader_opacity_resamples_to_diffuse_size() {
        // Same 2x2 sizes here; the resampler itself is checked directly.
        let src = [0u8, 0, 0, 255, 255, 255, 255, 255];
        let up = resample(&src, 2, 1, 4, 1);
        assert_eq!(up.len(), 16);
        assert_eq!(up[0], 0);
        assert_eq!(up[12], 255);
        assert!(up[4] < up[8]);
    }

    #[test]
    fn shader_output_blending_masked_two_sided_alpharef() {
        let mut b = Builder::default();
        let d = b.texture("D", [1, 2, 3, 255], false);
        let p = [
            b.obj("Diffuse", d),
            b.byte("OutputBlending", 1),
            b.flag("TwoSided", true),
            b.byte("AlphaRef", 102),
            b.obj("Specular", d),
        ];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Masked);
        assert!(res.material.opacity_mask);
        assert!(res.material.two_sided);
        assert!((res.material.alpha_cutoff - 0.4).abs() < 1e-3);
        assert_eq!(res.material.roughness, 0.35);
        assert_eq!(res.shader_class, "Shader");

        for (ob, mode) in [
            (0, BlendMode::Opaque),
            (2, BlendMode::Modulate),
            (3, BlendMode::Translucent),
            (5, BlendMode::Additive),
            (6, BlendMode::Modulate),
        ] {
            let mut b = Builder::default();
            let d = b.texture("D", [1, 2, 3, 255], false);
            let p = [b.obj("Diffuse", d), b.byte("OutputBlending", ob)];
            let s = b.mat("Shader", "S", &p);
            assert_eq!(run(b, s, 0).unwrap().material.blend_mode, mode, "ob {ob}");
        }
    }

    #[test]
    fn shader_tints_glow_and_mask() {
        for (masked, red) in [(false, 255), (true, 0)] {
            let mut b = Builder::default();
            let d = b.texture("Grey", [80, 80, 80, 255], false);
            let color = b.color("Color", [255, 0, 0, 255]);
            let glow = b.mat("ConstantColor", "Red", &[color]);
            let mut props = vec![b.obj("Diffuse", d), b.obj("SelfIllumination", glow)];
            if masked {
                let black = b.color("Color", [0, 0, 0, 255]);
                let mask = b.mat("ConstantColor", "Black", &[black]);
                props.push(b.obj("SelfIlluminationMask", mask));
            }
            let s = b.mat("Shader", "S", &props);
            assert_eq!(px0(&run(b, s, 0).unwrap().emissive), [red, 0, 0, 255]);
        }
    }

    #[test]
    fn shader_self_illumination() {
        // Glow only: unlit, diffuse falls back to the glow texture.
        let mut b = Builder::default();
        let g = b.texture("G", [9, 8, 7, 255], false);
        let p = [b.obj("SelfIllumination", g)];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert!(res.material.unlit);
        assert_eq!(res.material.emissive_color, [1.0; 4]);
        assert_eq!(px0(&res.diffuse), [9, 8, 7, 255]);

        // Diffuse + glow + mask: emissive populated and masked.
        let mut b = Builder::default();
        let d = b.texture("D", [1, 1, 1, 255], false);
        let g = b.texture("G", [200, 100, 50, 255], false);
        let m = b.texture("M", [0, 0, 0, 255], false);
        let p = [
            b.obj("Diffuse", d),
            b.obj("SelfIllumination", g),
            b.obj("SelfIlluminationMask", m),
        ];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert!(!res.material.unlit);
        assert_eq!(px0(&res.emissive), [0, 0, 0, 255]);
        assert_eq!(res.material.emissive_map.as_deref(), Some("G__S__emissive"));
        assert_eq!(res.material.emissive_color, [1.0; 4]);
    }

    #[test]
    fn final_blend_modes() {
        for (fb, mode) in [
            (0, BlendMode::Opaque),
            (1, BlendMode::Modulate),
            (2, BlendMode::Translucent),
            (4, BlendMode::Additive),
            (6, BlendMode::Additive),
        ] {
            let mut b = Builder::default();
            let t = b.texture("T", [1, 2, 3, 255], false);
            let p = [b.obj("Material", t), b.byte("FrameBufferBlending", fb)];
            let f = b.mat("FinalBlend", "F", &p);
            assert_eq!(run(b, f, 0).unwrap().material.blend_mode, mode, "fb {fb}");
        }
        let mut b = Builder::default();
        let t = b.texture("T", [1, 2, 3, 255], false);
        let p = [
            b.obj("Material", t),
            b.flag("AlphaTest", true),
            b.flag("TwoSided", true),
        ];
        let f = b.mat("FinalBlend", "F", &p);
        let res = run(b, f, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Masked);
        assert!(res.material.two_sided);
        assert_eq!(res.material.name, "F");
    }

    #[test]
    fn final_blend_alpha_test_respects_z_write() {
        // FB_AlphaBlend (2) + AlphaTest + default ZWrite (true) -> Masked.
        let mut b = Builder::default();
        let t = b.texture("T", [1, 2, 3, 255], false);
        let p = [
            b.obj("Material", t),
            b.byte("FrameBufferBlending", 2),
            b.flag("AlphaTest", true),
            b.byte("AlphaRef", 64),
        ];
        let f = b.mat("FinalBlend", "F", &p);
        let res = run(b, f, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Masked);
        assert!(res.material.opacity_mask);
        assert!((res.material.alpha_cutoff - 64.0 / 255.0).abs() < 1e-4);

        // FB=3 + AlphaTest + omitted AlphaRef + omitted ZWrite -> Masked with 0.5 cutoff.
        let mut b = Builder::default();
        let t = b.texture("T", [1, 2, 3, 255], false);
        let p = [
            b.obj("Material", t),
            b.byte("FrameBufferBlending", 3),
            b.flag("AlphaTest", true),
        ];
        let f = b.mat("FinalBlend", "F", &p);
        let res = run(b, f, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Masked);
        assert!((res.material.alpha_cutoff - 0.5).abs() < 1e-4);

        // Explicit ZWrite=false stays Translucent even with AlphaTest=true.
        let mut b = Builder::default();
        let t = b.texture("T", [1, 2, 3, 255], false);
        let p = [
            b.obj("Material", t),
            b.byte("FrameBufferBlending", 2),
            b.flag("AlphaTest", true),
            b.flag("ZWrite", false),
        ];
        let f = b.mat("FinalBlend", "F", &p);
        let res = run(b, f, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Translucent);
        assert!(!res.material.opacity_mask);
        assert!(res.summary.contains("ZWrite=false"));

        // AlphaTest=false + default ZWrite=true stays Translucent.
        let mut b = Builder::default();
        let t = b.texture("T", [1, 2, 3, 255], false);
        let p = [
            b.obj("Material", t),
            b.byte("FrameBufferBlending", 2),
            b.flag("AlphaTest", false),
            b.flag("ZWrite", true),
        ];
        let f = b.mat("FinalBlend", "F", &p);
        let res = run(b, f, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Translucent);

        // Explicit ZWrite=true + AlphaTest=true -> Masked.
        let mut b = Builder::default();
        let t = b.texture("T", [1, 2, 3, 255], false);
        let p = [
            b.obj("Material", t),
            b.byte("FrameBufferBlending", 2),
            b.flag("AlphaTest", true),
            b.flag("ZWrite", true),
            b.byte("AlphaRef", 128),
        ];
        let f = b.mat("FinalBlend", "F", &p);
        let res = run(b, f, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Masked);
        assert!((res.material.alpha_cutoff - 128.0 / 255.0).abs() < 1e-4);
    }

    #[test]
    fn combiner_operations_and_fallback() {
        let mut b = Builder::default();
        let a = b.texture("A", [255, 128, 0, 255], false);
        let c = b.texture("B", [128, 128, 128, 255], false);
        let p = [
            b.obj("Material1", a),
            b.obj("Material2", c),
            b.byte("CombineOperation", 2),
            b.byte("AlphaOperation", 3),
        ];
        let k = b.mat("Combiner", "K", &p);
        let res = run(b, k, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [128, 64, 0, 255]);

        // Modulate2X doubles the multiply.
        let mut b = Builder::default();
        let a = b.texture("A", [128, 64, 0, 255], false);
        let c = b.texture("B", [128, 128, 128, 255], false);
        let p = [
            b.obj("Material1", a),
            b.obj("Material2", c),
            b.byte("CombineOperation", 2),
            b.byte("AlphaOperation", 3),
            b.flag("Modulate2X", true),
        ];
        let k = b.mat("Combiner", "K", &p);
        let px = px0(&run(b, k, 0).unwrap().diffuse);
        assert!((127..=129).contains(&px[0]) && (63..=65).contains(&px[1]));

        // Mask-driven alpha and add.
        let mut b = Builder::default();
        let a = b.texture("A", [100, 0, 0, 255], false);
        let c = b.texture("B", [100, 50, 0, 255], false);
        let m = b.texture("M", [255, 255, 255, 255], false);
        let p = [
            b.obj("Material1", a),
            b.obj("Material2", c),
            b.obj("Mask", m),
            b.byte("CombineOperation", 3),
            b.byte("AlphaOperation", 0),
            b.flag("InvertMask", true),
        ];
        let k = b.mat("Combiner", "K", &p);
        assert_eq!(px0(&run(b, k, 0).unwrap().diffuse), [200, 50, 0, 0]);

        // Material2 missing: clean fallback to Material1.
        let mut b = Builder::default();
        let a = b.texture("A", [5, 6, 7, 255], false);
        let p = [b.obj("Material1", a), b.byte("CombineOperation", 2)];
        let k = b.mat("Combiner", "K", &p);
        assert_eq!(px0(&run(b, k, 0).unwrap().diffuse), [5, 6, 7, 255]);

        // CO_AlphaBlend_With_Mask: black -> Material1, white -> Material2, InvertMask flips.
        let mut b = Builder::default();
        let m1 = b.texture("A", [200, 10, 10, 255], false);
        let m2 = b.texture("B", [10, 10, 220, 255], false);
        let white = b.texture("MW", [255, 255, 255, 255], false);
        let pw = [
            b.obj("Material1", m1),
            b.obj("Material2", m2),
            b.obj("Mask", white),
            b.byte("CombineOperation", 5),
            b.byte("AlphaOperation", 3),
        ];
        let kw = b.mat("Combiner", "KW", &pw);
        assert_eq!(px0(&run(b, kw, 0).unwrap().diffuse), [10, 10, 220, 255]);

        let mut b = Builder::default();
        let m1 = b.texture("A", [200, 10, 10, 255], false);
        let m2 = b.texture("B", [10, 10, 220, 255], false);
        let black = b.texture("MB", [0, 0, 0, 255], false);
        let pb = [
            b.obj("Material1", m1),
            b.obj("Material2", m2),
            b.obj("Mask", black),
            b.byte("CombineOperation", 5),
            b.byte("AlphaOperation", 3),
        ];
        let kb = b.mat("Combiner", "KB", &pb);
        assert_eq!(px0(&run(b, kb, 0).unwrap().diffuse), [200, 10, 10, 255]);

        let mut b = Builder::default();
        let m1 = b.texture("A", [200, 10, 10, 255], false);
        let m2 = b.texture("B", [10, 10, 220, 255], false);
        let white = b.texture("MW", [255, 255, 255, 255], false);
        let pi = [
            b.obj("Material1", m1),
            b.obj("Material2", m2),
            b.obj("Mask", white),
            b.byte("CombineOperation", 5),
            b.byte("AlphaOperation", 3),
            b.flag("InvertMask", true),
        ];
        let ki = b.mat("Combiner", "KI", &pi);
        assert_eq!(px0(&run(b, ki, 0).unwrap().diffuse), [200, 10, 10, 255]);
    }

    #[test]
    fn color_modifier_and_constant_color() {
        let mut b = Builder::default();
        let t = b.texture("T", [255, 255, 255, 255], false);
        let p = [
            b.obj("Material", t),
            b.color("Color", [255, 0, 51, 102]),
            b.flag("AlphaBlend", true),
            b.flag("RenderTwoSided", true),
        ];
        let c = b.mat("ColorModifier", "C", &p);
        let m = run(b, c, 0).unwrap().material;
        assert_eq!(m.blend_mode, BlendMode::Translucent);
        assert!(m.two_sided);
        assert_eq!(m.base_color_tint[0], 1.0);
        assert_eq!(m.base_color_tint[1], 0.0);
        assert!((m.base_color_tint[3] - 0.4).abs() < 1e-3);

        // Without AlphaBlend stays opaque; no inner material -> solid texture.
        let mut b = Builder::default();
        let p = [b.color("Color", [0, 255, 0, 10])];
        let c = b.mat("ColorModifier", "C", &p);
        let res = run(b, c, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Opaque);
        assert_eq!(res.material.base_color_tint, [0.0, 1.0, 0.0, 1.0]);
        assert!(res.diffuse.is_some());

        let mut b = Builder::default();
        let p = [b.color("Color", [255, 0, 0, 255])];
        let c = b.mat("ConstantColor", "CC", &p);
        let res = run(b, c, 0).unwrap();
        let d = res.diffuse.unwrap();
        assert_eq!((d.width, d.height), (4, 4));
        assert_eq!(res.material.base_color_tint, [1.0, 0.0, 0.0, 1.0]);

        let mut b = Builder::default();
        let p = [b.color("Color1", [0, 0, 255, 255])];
        let c = b.mat("FadeColor", "FC", &p);
        assert_eq!(
            run(b, c, 0).unwrap().material.base_color_tint,
            [0.0, 0.0, 1.0, 1.0]
        );
    }

    #[test]
    fn texpanner_chain_and_cycles() {
        let mut b = Builder::default();
        let t = b.texture("T", [4, 5, 6, 255], false);
        let p1 = [b.obj("Material", t)];
        let pan = b.mat("TexPanner", "Pan", &p1);
        let p2 = [b.obj("Material", pan)];
        let scale = b.mat("TexScaler", "Scale", &p2);
        let p3 = [b.obj("Diffuse", scale)];
        let s = b.mat("Shader", "S", &p3);
        let res = run(b, s, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [4, 5, 6, 255]);
        assert!(res.summary.contains("Shader"));

        // Self-referencing modifier terminates with None.
        let mut b = Builder::default();
        let p = [b.obj("Material", 1)];
        let a = b.mat("TexPanner", "Loop", &p);
        assert!(run(b, a, 0).is_none());

        // Chain deeper than MAX_DEPTH gives up.
        let mut b = Builder::default();
        let mut prev = b.texture("T", [1, 1, 1, 255], false);
        for i in 0..(MAX_DEPTH + 2) {
            let p = [b.obj("Material", prev)];
            prev = b.mat("TexPanner", &format!("P{i}"), &p);
        }
        // 14 modifiers + texture: object refs stay below 64.
        assert!(run(b, prev, 0).is_none());
    }

    #[test]
    fn sequence_uses_tagged_or_native_material() {
        // v119/lic29 (UC1) still uses native entries. Tagged DataSize can be short.
        for (version, short) in [(128, 0), (128, 1), (119, 0), (115, 0)] {
            let mut b = Builder::default();
            let first = b.texture("First", [9, 8, 7, 255], false);
            b.texture("Second", [1, 2, 3, 255], false);
            let mut items = vec![1];
            if version == 128 {
                items.extend(b.obj("Material", first));
                items.extend([b.name("Time"), 0x24]);
            } else {
                items.push(ci(first));
            }
            items.extend(1.0f32.to_le_bytes());
            items.push(0); // None or native Mode
            let mut arr = vec![b.name("SequenceItems"), 0x59, items.len() as u8 - short];
            arr.extend(items);
            let s = b.mat("MaterialSequence", "Seq", &[arr]);
            let mut r = b.finish();
            r.pkg.header.version = version;
            let res = resolve_ue2_material(None, (s - 1) as usize, &mut r, 0).unwrap();
            assert_eq!(px0(&res.diffuse), [9, 8, 7, 255]);
        }
    }

    #[test]
    fn switch_sequence_and_cubemap() {
        let mut b = Builder::default();
        let t = b.texture("T", [7, 7, 7, 255], false);
        let p = [b.obj("FallbackMaterial", t)];
        let s = b.mat("MaterialSwitch", "Sw", &p);
        assert_eq!(px0(&run(b, s, 0).unwrap().diffuse), [7, 7, 7, 255]);

        // First valid entry of `Materials` (first slot is a null ref).
        let mut b = Builder::default();
        let t = b.texture("T", [8, 8, 8, 255], false);
        let n = b.name("Materials");
        let arr = vec![n, 0x09 | 0x50, 3, ci(2), ci(0), ci(t)];
        let s = b.mat("MaterialSwitch", "Sw", &[arr]);
        assert_eq!(px0(&run(b, s, 0).unwrap().diffuse), [8, 8, 8, 255]);

        // Cubemap Faces[0] (fixed-array tag: index byte follows the info byte).
        let mut b = Builder::default();
        let t = b.texture("T", [9, 9, 9, 255], false);
        let n = b.name("Faces");
        let face = vec![n, 0x05 | 0x80, 0, ci(t)];
        let c = b.mat("Cubemap", "Cube", &[face]);
        assert_eq!(px0(&run(b, c, 0).unwrap().diffuse), [9, 9, 9, 255]);

        // MaterialSwitch picks Materials[] ahead of FallbackMaterial.
        let mut b = Builder::default();
        let t_main = b.texture("Main", [20, 30, 40, 255], false);
        let t_fb = b.texture("Fallback", [90, 90, 90, 255], false);
        let n = b.name("Materials");
        let arr = vec![n, 0x09 | 0x50, 2, ci(1), ci(t_main)];
        let fb = b.obj("FallbackMaterial", t_fb);
        let s = b.mat("MaterialSwitch", "Sw", &[arr, fb]);
        assert_eq!(px0(&run(b, s, 0).unwrap().diffuse), [20, 30, 40, 255]);
    }

    #[test]
    fn combiner_uses_mask_tint_for_mask_color() {
        let mut b = Builder::default();
        let t = b.texture("Base", [255; 4], false);
        let color = b.color("Color", [40, 60, 80, 255]);
        let mask = b.mat("ConstantColor", "Tint", &[color]);
        let props = [
            b.obj("Material1", t),
            b.obj("Material2", t),
            b.obj("Mask", mask),
            b.byte("CombineOperation", 7),
        ];
        let k = b.mat("Combiner", "MaskColor", &props);
        assert_eq!(px0(&run(b, k, 0).unwrap().diffuse), [40, 60, 80, 255]);
    }

    #[test]
    fn combiner_rejects_oversized_crossed_dimensions() {
        let a = make_tex("Wide", 8193, 1, vec![0; 8193 * 4], None).unwrap();
        let b = make_tex("Tall", 1, 8192, vec![0; 8192 * 4], None).unwrap();
        assert!(combine(&a, &b, [1.0; 4], [1.0; 4], None, 2, 0, false, 1.0, "C").is_none());
    }

    #[test]
    fn combiner_applies_child_tints_and_unique_composited_names() {
        let mut b = Builder::default();
        let cc_p = [b.color("Color", [100, 150, 200, 255])];
        let cc = b.mat("ConstantColor", "Tint", &cc_p);
        let base = b.texture("Base", [255, 255, 255, 255], false);
        let p = [
            b.obj("Material1", cc),
            b.obj("Material2", base),
            b.byte("CombineOperation", 2), // Multiply
            b.byte("AlphaOperation", 3),
        ];
        let k = b.mat("Combiner", "TintedCombine", &p);
        let res = run(b, k, 0).unwrap();
        assert_eq!(px0(&res.diffuse), [100, 150, 200, 255]);
        assert_eq!(res.material.base_color_tint, [1.0, 1.0, 1.0, 1.0]);

        // Opacity composite gets a distinct texture name tied to its Shader.
        let mut b = Builder::default();
        let d = b.texture("Bark", [200, 100, 50, 255], false);
        let o = b.texture("BarkAlpha", [255, 255, 255, 128], false);
        let p = [b.obj("Diffuse", d), b.obj("Opacity", o)];
        let s = b.mat("Shader", "LeafShader", &p);
        let res = run(b, s, 0).unwrap();
        let dtex = res.diffuse.unwrap();
        assert_eq!(dtex.name, "Bark__LeafShader__opacity");
    }

    #[test]
    fn shader_ignores_diffuse_alpha_used_as_specular_mask() {
        // Unreal4Ever weapon shaders: OB_Normal, no Opacity, diffuse with
        // bAlphaTexture and mid alpha. UE2 draws these opaque.
        let mut b = Builder::default();
        let d = b.texture_quad(
            "Gun",
            [
                [10, 20, 30, 40],
                [10, 20, 30, 90],
                [10, 20, 30, 140],
                [10, 20, 30, 0],
            ],
            false,
            true,
            false,
        );
        let p = [b.obj("Diffuse", d)];
        let s = b.mat("Shader", "GunShine", &p);
        assert_eq!(run(b, s, 0).unwrap().material.blend_mode, BlendMode::Opaque);

        // A bMasked diffuse keeps its cutout.
        let mut b = Builder::default();
        let d = b.texture_quad("Hand", [[1, 2, 3, 255]; 4], true, false, false);
        let p = [b.obj("Diffuse", d)];
        let s = b.mat("Shader", "HandShader", &p);
        assert_eq!(run(b, s, 0).unwrap().material.blend_mode, BlendMode::Masked);
    }

    #[test]
    fn plain_texture_b_alpha_texture_modes() {
        // bAlphaTexture with all-255 alpha -> Opaque.
        let mut b = Builder::default();
        let t = b.texture_quad("OpaqueAlpha", [[10, 20, 30, 255]; 4], false, true, false);
        let res = run(b, t, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Opaque);
        assert!(!res.material.opacity_mask);

        // bAlphaTexture with solid body + alpha=0 cutout -> Masked (preserves depth writes).
        let mut b = Builder::default();
        let t = b.texture_quad(
            "CutoutAlpha",
            [
                [10, 20, 30, 255],
                [10, 20, 30, 255],
                [10, 20, 30, 128],
                [10, 20, 30, 0],
            ],
            false,
            true,
            false,
        );
        let res = run(b, t, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Masked);
        assert!(res.material.opacity_mask);

        // bAlphaTexture with low/partial alpha -> Translucent.
        let mut b = Builder::default();
        let t = b.texture_quad(
            "GhostAlpha",
            [
                [0, 200, 100, 56],
                [0, 200, 100, 56],
                [0, 0, 0, 0],
                [0, 0, 0, 0],
            ],
            false,
            true,
            false,
        );
        let res = run(b, t, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Translucent);
        assert!(!res.material.opacity_mask);
    }

    #[test]
    fn combiner_is_opaque_and_add_with_mask_modulates_material1() {
        let mut b = Builder::default();
        let env = b.texture_quad("Env", [[100, 100, 200, 255]; 4], false, true, false);
        let diff = b.texture_quad(
            "Diff",
            [
                [200, 100, 50, 0],
                [20, 40, 60, 128],
                [20, 40, 60, 128],
                [20, 40, 60, 128],
            ],
            false,
            true,
            true,
        );
        let p = [
            b.obj("Material1", env),
            b.obj("Material2", diff),
            b.obj("Mask", diff),
            b.byte("CombineOperation", 6), // CO_Add_With_Mask_Modulation
        ];
        let k = b.mat("Combiner", "SpecComb", &p);
        let res = run(b, k, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Opaque);
        assert!(!res.material.two_sided);
        assert!(!res.material.opacity_mask);
        let dtex = res.diffuse.as_ref().unwrap();
        assert!(!dtex.alpha_texture);
        assert!(!dtex.masked);
        assert!(!dtex.two_sided);

        let px = &dtex.base().unwrap().pixels;
        assert_eq!(&px[0..4], &[200, 100, 50, 0]);
        assert!((69..=71).contains(&px[4]), "px1 R={}", px[4]);
        assert!((89..=91).contains(&px[5]), "px1 G={}", px[5]);
        assert!((159..=161).contains(&px[6]), "px1 B={}", px[6]);
        assert_eq!(px[7], 128);

        // Missing Material1 fallback (e.g. unresolved external TexEnvMap) must still stay Opaque.
        let mut b = Builder::default();
        let head = b.texture_quad("Head", [[180, 120, 90, 0]; 4], false, true, true);
        let p = [
            b.obj("Material2", head),
            b.obj("Mask", head),
            b.byte("CombineOperation", 6),
        ];
        let k = b.mat("Combiner", "HeadComb", &p);
        let res = run(b, k, 0).unwrap();
        assert_eq!(res.material.blend_mode, BlendMode::Opaque);
        assert!(!res.material.two_sided);
        let dtex = res.diffuse.as_ref().unwrap();
        assert!(!dtex.alpha_texture);
        assert!(!dtex.two_sided);

        // Combiner honours mesh-section PolyFlags, clears self-illum glow from children,
        // and still supplies its composited alpha to an enclosing FinalBlend(AlphaTest).
        let mut b = Builder::default();
        let glow = b.texture_quad("Glow", [[10, 20, 30, 255]; 4], false, true, false);
        let sh_p = [b.obj("SelfIllumination", glow)];
        let sh = b.mat("Shader", "SelfIllumChild", &sh_p);
        let m2 = b.texture_quad(
            "Base",
            [
                [50, 60, 70, 255],
                [50, 60, 70, 0],
                [50, 60, 70, 255],
                [50, 60, 70, 0],
            ],
            false,
            false,
            false,
        );
        let k_p = [
            b.obj("Material1", sh),
            b.obj("Material2", m2),
            b.obj("Mask", m2),
            b.byte("CombineOperation", 6),
        ];
        let k = b.mat("Combiner", "Comb", &k_p);
        let fb_p = [
            b.obj("Material", k),
            b.byte("FrameBufferBlending", 2),
            b.flag("AlphaTest", true),
        ];
        let fb = b.mat("FinalBlend", "FB", &fb_p);
        let mut r = b.finish();
        let comb_res = resolve_ue2_material(
            None,
            (k - 1) as usize,
            &mut r,
            crate::ir::material::PF_TRANSLUCENT | PF_TWO_SIDED,
        )
        .unwrap();
        assert_eq!(comb_res.material.blend_mode, BlendMode::Translucent);
        assert!(comb_res.material.two_sided);
        assert!(!comb_res.material.unlit);
        assert_eq!(comb_res.material.emissive_color, [0.0, 0.0, 0.0, 1.0]);

        let fb_res = resolve_ue2_material(None, (fb - 1) as usize, &mut r, 0).unwrap();
        assert_eq!(fb_res.material.blend_mode, BlendMode::Masked);
        assert!(fb_res.material.opacity_mask);
        let fdiffuse = fb_res.diffuse.unwrap();
        let fpx = &fdiffuse.base().unwrap().pixels;
        assert_eq!(fpx[3], 255);
        assert_eq!(fpx[7], 0);
    }

    #[test]
    fn shader_sphere_envmap_skips_emissive_and_scales_sparse_mask_roughness() {
        let mut b = Builder::default();
        let d = b.texture("D", [120, 40, 30, 255], false);
        let env_tex = b.texture("RimEnv", [255, 180, 90, 255], false);
        let env_props = [b.obj("Material", env_tex)];
        let env = b.mat("TexEnvMap", "EnvMap", &env_props);
        let osc_props = [b.obj("Material", env)];
        let osc = b.mat("TexOscillator", "OscEnv", &osc_props);
        let mask = b.texture_quad(
            "Mask",
            [[0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 0], [0, 0, 0, 64]],
            false,
            false,
            false,
        );
        let p = [
            b.obj("Diffuse", d),
            b.obj("Specular", osc),
            b.obj("SpecularityMask", mask),
        ];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert!(res.emissive.is_none());
        assert!(
            res.summary.contains("+Specular(sphere env)"),
            "{}",
            res.summary
        );
        assert!(
            (res.material.roughness - 0.678).abs() < 0.01,
            "roughness={}",
            res.material.roughness
        );

        // Opaque mask (mean alpha 1.0) stays at glossy 0.35.
        let mut b2 = Builder::default();
        let d2 = b2.texture("D", [120, 40, 30, 255], false);
        let m2 = b2.texture("MaskOpaque", [0, 0, 0, 255], false);
        let e2 = b2.texture("RimEnv", [255, 180, 90, 255], false);
        let ep2 = [b2.obj("Material", e2)];
        let env2 = b2.mat("TexEnvMap", "EnvMap", &ep2);
        let p2 = [
            b2.obj("Diffuse", d2),
            b2.obj("Specular", env2),
            b2.obj("SpecularityMask", m2),
        ];
        let s2 = b2.mat("Shader", "SOpaque", &p2);
        let res2 = run(b2, s2, 0).unwrap();
        assert!((res2.material.roughness - 0.35).abs() < 1e-5);
    }

    #[test]
    fn shader_cubemap_without_mask_does_not_mislabel_sphere_env() {
        let mut b = Builder::default();
        let d = b.texture("D", [30, 30, 30, 255], false);
        let mut cp = Vec::new();
        for k in 0..6u8 {
            let f = b.texture(&format!("Face{k}"), [10, 20, 30, 255], false);
            let mut prop = b.obj("Faces", f);
            if k > 0 {
                prop[1] |= 0x80;
                prop.insert(2, k);
            }
            cp.push(prop);
        }
        let cube = b.mat("Cubemap", "Cube", &cp);
        let ep = [b.obj("Material", cube)];
        let env = b.mat("TexEnvMap", "Env", &ep);
        let p = [b.obj("Diffuse", d), b.obj("Specular", env)];
        let s = b.mat("Shader", "S", &p);
        let res = run(b, s, 0).unwrap();
        assert!(res.reflection.is_none());
        assert!(!res.summary.contains("sphere env"), "{}", res.summary);
    }

    #[test]
    fn wet_and_ice_textures_resolve_source_and_glass_fallbacks() {
        // WetTexture -> SourceTexture
        let mut b = Builder::default();
        let base = b.texture("PoolBase", [20, 80, 140, 255], false);
        let wp = [b.obj("SourceTexture", base)];
        let wet = b.mat("WetTexture", "PoolWet", &wp);
        let res = run(b, wet, 0).unwrap();
        assert_eq!(res.diffuse.as_ref().unwrap().name, "PoolBase");

        // IceTexture with SourceTexture prefers SourceTexture over GlassTexture
        let mut b2 = Builder::default();
        let src = b2.texture("IceSrc", [180, 220, 255, 255], false);
        let glass = b2.texture("IceGlass", [255, 255, 255, 255], false);
        let ip = [b2.obj("SourceTexture", src), b2.obj("GlassTexture", glass)];
        let ice = b2.mat("IceTexture", "FrozenWall", &ip);
        let res2 = run(b2, ice, 0).unwrap();
        assert_eq!(res2.diffuse.as_ref().unwrap().name, "IceSrc");

        // IceTexture with only GlassTexture falls back to GlassTexture
        let mut b3 = Builder::default();
        let glass3 = b3.texture("IceGlassOnly", [210, 230, 255, 255], false);
        let ip3 = [b3.obj("GlassTexture", glass3)];
        let ice3 = b3.mat("IceTexture", "Glaze", &ip3);
        let res3 = run(b3, ice3, 0).unwrap();
        assert_eq!(res3.diffuse.as_ref().unwrap().name, "IceGlassOnly");

        // WetTexture without SourceTexture falls back to its own pixels (no export regression)
        let mut b4 = Builder::default();
        let own_wet = b4.texture("OwnWet", [10, 20, 30, 255], false);
        b4.classes.push("WetTexture".into());
        let wet_cls = b4.classes.len() - 1;
        b4.exports[own_wet as usize - 1].0 = wet_cls;
        let res4 = run(b4, own_wet, 0).unwrap();
        assert_eq!(res4.diffuse.as_ref().unwrap().name, "OwnWet");
        assert!(res4.summary.contains("WetTexture"), "{}", res4.summary);

        // Chained WetTexture -> IceTexture -> GlassTexture resolves to leaf texture
        let mut b5 = Builder::default();
        let leaf = b5.texture("ChainLeaf", [120, 180, 240, 255], false);
        let ip5 = [b5.obj("GlassTexture", leaf)];
        let ice5 = b5.mat("IceTexture", "ChainIce", &ip5);
        let wp5 = [b5.obj("SourceTexture", ice5)];
        let wet5 = b5.mat("WetTexture", "ChainWet", &wp5);
        let res5 = run(b5, wet5, 0).unwrap();
        assert_eq!(res5.diffuse.as_ref().unwrap().name, "ChainLeaf");

        // Cyclic WetTexture <-> WetTexture terminates cleanly (no stack overflow)
        let mut b6 = Builder::default();
        let wp6_a = [b6.obj("SourceTexture", 2)];
        let wet6_a = b6.mat("WetTexture", "CycleA", &wp6_a);
        let wp6_b = [b6.obj("SourceTexture", wet6_a)];
        let _wet6_b = b6.mat("WetTexture", "CycleB", &wp6_b);
        assert!(run(b6, wet6_a, 0).is_none());
    }
}
