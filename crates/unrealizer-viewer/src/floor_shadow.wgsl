// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
// Photo mode's painted floor: for each output pixel, find where its camera
// ray meets the floor plane and count how many of the 3x3 key shadow map
// texels around that point are in shadow (0 = lit .. 9 = fully shadowed).

struct FloorShadow {
    inv_view_proj: mat4x4<f32>,
    key_view_proj: mat4x4<f32>,
    // Whole output size, and where this tile starts in it.
    full: vec2<f32>,
    offset: vec2<f32>,
    floor_z: f32,
    bias: f32,
    res: i32,
    _pad: i32,
};

@group(0) @binding(0) var<uniform> u: FloorShadow;
@group(0) @binding(1) var key_depth: texture_depth_2d;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn unproject(p: vec3<f32>) -> vec3<f32> {
    let c = u.inv_view_proj * vec4<f32>(p, 1.0);
    return c.xyz / c.w;
}

@fragment
fn fs_floor(@builtin(position) pos: vec4<f32>) -> @location(0) u32 {
    let px = pos.xy + u.offset;
    let nx = px.x / u.full.x * 2.0 - 1.0;
    let ny = 1.0 - px.y / u.full.y * 2.0;
    let near = unproject(vec3<f32>(nx, ny, 0.0));
    let far = unproject(vec3<f32>(nx, ny, 1.0));
    let dz = far.z - near.z;
    if (abs(dz) < 1e-6) {
        return 0u;
    }
    let t = (u.floor_z - near.z) / dz;
    if (!(t >= 0.0 && t <= 1.0)) {
        return 0u;
    }
    let p = near + (far - near) * t;
    let c = u.key_view_proj * vec4<f32>(p, 1.0);
    let n = c.xyz / c.w;
    let res = f32(u.res);
    let cu = i32((n.x * 0.5 + 0.5) * res);
    let cv = i32((0.5 - n.y * 0.5) * res);
    var shadowed = 0u;
    for (var dy = -1; dy <= 1; dy++) {
        for (var dx = -1; dx <= 1; dx++) {
            let x = cu + dx;
            let y = cv + dy;
            if (x < 0 || y < 0 || x >= u.res || y >= u.res) {
                continue;
            }
            let d = textureLoad(key_depth, vec2<i32>(x, y), 0);
            if (!(n.z - u.bias <= d)) {
                shadowed += 1u;
            }
        }
    }
    return shadowed;
}
