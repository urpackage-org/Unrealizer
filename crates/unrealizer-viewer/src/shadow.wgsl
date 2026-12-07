// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
// Depth-only pass for photo-mode shadow and ambient-occlusion maps.

struct Light {
    view_proj: mat4x4<f32>,
};

struct Model {
    model: mat4x4<f32>,
    normal_matrix: mat4x4<f32>,
};

struct Material {
    base_color: vec4<f32>,
    flags: vec4<f32>,
    params: vec4<f32>,
};

@group(0) @binding(0) var<uniform> light: Light;
@group(1) @binding(0) var<uniform> model: Model;
@group(2) @binding(0) var<uniform> material: Material;
@group(2) @binding(1) var base_tex: texture_2d<f32>;
@group(2) @binding(2) var base_sampler: sampler;

struct ShadowIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct ShadowOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_shadow(v: ShadowIn) -> ShadowOut {
    var out: ShadowOut;
    out.clip = light.view_proj * model.model * vec4<f32>(v.position, 1.0);
    out.uv = v.uv;
    return out;
}

@fragment
fn fs_shadow(in: ShadowOut) {
    // Masked cut-outs (hair cards, grilles) cast shadows with their holes.
    if (material.flags.y > 0.5) {
        var a = material.base_color.a;
        if (material.flags.x > 0.5) {
            a = a * textureSampleLevel(base_tex, base_sampler, in.uv, 0.0).a;
        }
        if (a < material.params.z) {
            discard;
        }
    }
}
