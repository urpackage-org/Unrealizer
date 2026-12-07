// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
// Mesh + line shaders for the Unrealizer viewport.

struct Frame {
    view_proj: mat4x4<f32>,
    // xyz = direction towards the key light (render space), w = mode
    // mode: 0 lit, 1 unlit, 2 normals, 3 clay
    light_dir: vec4<f32>,
    // xyz = camera position, w = photo flags: +1 filmic tone mapping,
    // +2 back light instead of an all-round rim

    eye: vec4<f32>,
    // rgb = key colour x intensity, w = specular strength
    key: vec4<f32>,
    // rgb = sky ambient, w = toon bands (0 = smooth)
    sky: vec4<f32>,
    // rgb = ground ambient, w = soft camera-axis fill light strength
    ground: vec4<f32>,
    // rgb = rim colour x intensity, w = viewport exposure multiplier
    rim: vec4<f32>,
};

const AO_DIRS: u32 = 32u;

// Photo mode only (all zero in the viewport).
struct Shadow {
    key_view_proj: mat4x4<f32>,
    ao_view_proj: array<mat4x4<f32>, 32>,
    ao_dir: array<vec4<f32>, 32>,
    // x = key shadows on, y = AO direction count, z = key normal offset,
    // w = AO normal offset (world units)
    params: vec4<f32>,
    // x = key shadow texel (UV), y = AO strength
    params2: vec4<f32>,
};

struct Model {
    model: mat4x4<f32>,
    normal_matrix: mat4x4<f32>,
};

struct Material {
    base_color: vec4<f32>,
    // x = has texture, y = masked, z = one-sided (by normal), w = has normal map
    flags: vec4<f32>,
    // x = blend_mode (0=opaque, 1=masked, 2=translucent, 3=additive, 4=modulate),
    // y = unlit (0/1), z = alpha_cutoff
    params: vec4<f32>,
    // x = roughness, y = metalness, z = has an env-map reflection
    pbr: vec4<f32>,
    // rgb = glow colour
    emissive: vec4<f32>,
};

@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<uniform> shadow: Shadow;
@group(0) @binding(2) var key_map: texture_depth_2d;
@group(0) @binding(3) var ao_maps: texture_depth_2d_array;
@group(0) @binding(4) var shadow_cmp: sampler_comparison;
@group(1) @binding(0) var<uniform> model: Model;
@group(2) @binding(0) var<uniform> material: Material;
@group(2) @binding(1) var base_tex: texture_2d<f32>;
@group(2) @binding(2) var base_sampler: sampler;
@group(2) @binding(3) var normal_tex: texture_2d<f32>;
@group(2) @binding(4) var metal_rough_tex: texture_2d<f32>;
@group(2) @binding(5) var emissive_tex: texture_2d<f32>;
// UE2 env-map specular: latitude-longitude environment (Unreal axes, +Z up)
// and its per-texel strength in R.
@group(2) @binding(6) var reflection_tex: texture_2d<f32>;
@group(2) @binding(7) var reflection_mask_tex: texture_2d<f32>;

struct MeshIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

struct MeshOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

@vertex
fn vs_mesh(v: MeshIn) -> MeshOut {
    var out: MeshOut;
    let world = model.model * vec4<f32>(v.position, 1.0);
    out.clip = frame.view_proj * world;
    out.world = world.xyz;
    out.normal = (model.normal_matrix * vec4<f32>(v.normal, 0.0)).xyz;
    out.uv = v.uv;
    return out;
}

// Filmic curve (Narkowicz's ACES fit, the shape of Unreal's default tone
// mapper): highlights roll off instead of clipping to flat white.
fn filmic(x: vec3<f32>) -> vec3<f32> {
    let c = max(x, vec3<f32>(0.0));
    return clamp((c * (2.51 * c + 0.03)) / (c * (2.43 * c + 0.59) + 0.14), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn shadow_uv(clip: vec4<f32>) -> vec3<f32> {
    let ndc = clip.xyz / clip.w;
    return vec3<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5, ndc.z);
}

// Key light visibility, 0 = in shadow, with a soft 4x4 PCF.
fn key_light(p: vec3<f32>, n: vec3<f32>) -> f32 {
    let s = shadow_uv(shadow.key_view_proj * vec4<f32>(p + n * shadow.params.z, 1.0));
    if (s.x <= 0.0 || s.y <= 0.0 || s.x >= 1.0 || s.y >= 1.0 || s.z >= 1.0) {
        return 1.0;
    }
    let texel = shadow.params2.x;
    var lit = 0.0;
    for (var y = -1.5; y <= 1.5; y += 1.0) {
        for (var x = -1.5; x <= 1.5; x += 1.0) {
            lit += textureSampleCompareLevel(key_map, shadow_cmp, s.xy + vec2<f32>(x, y) * texel, s.z);
        }
    }
    return lit / 16.0;
}

// Sky visibility: how much of the upper hemisphere the point sees, from
// one small depth map per direction.
fn ambient_occlusion(p: vec3<f32>, n: vec3<f32>) -> f32 {
    let count = u32(shadow.params.y);
    var seen = 0.0;
    var total = 0.0;
    for (var i = 0u; i < count; i++) {
        let d = shadow.ao_dir[i].xyz;
        let w = max(dot(n, d), 0.0);
        if (w <= 0.0) {
            continue;
        }
        let s = shadow_uv(shadow.ao_view_proj[i] * vec4<f32>(p + n * shadow.params.w, 1.0));
        var v = 1.0;
        if (s.x > 0.0 && s.y > 0.0 && s.x < 1.0 && s.y < 1.0 && s.z < 1.0) {
            v = textureSampleCompareLevel(ao_maps, shadow_cmp, s.xy, i32(i), s.z);
        }
        seen += v * w;
        total += w;
    }
    // Faces that point down see no sky samples; the ground ambient covers them.
    let ao = (seen + 0.15) / (total + 0.15);
    return mix(1.0, ao, shadow.params2.y);
}

// Split-sum environment BRDF, Karis' analytic fit (UE4 mobile).
fn env_brdf(f0: vec3<f32>, rough: f32, nv: f32) -> vec3<f32> {
    let c0 = vec4<f32>(-1.0, -0.0275, -0.572, 0.022);
    let c1 = vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let r = rough * c0 + c1;
    let a004 = min(r.x * r.x, exp2(-9.28 * nv)) * r.x + r.y;
    let ab = vec2<f32>(-1.04, 1.04) * a004 + r.zw;
    return f0 * ab.x + vec3<f32>(ab.y);
}

@fragment
fn fs_mesh(in: MeshOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    // Screen-space derivatives first, while control flow is uniform.
    let dp1 = dpdx(in.world);
    let dp2 = dpdy(in.world);
    let duv1 = dpdx(in.uv);
    let duv2 = dpdy(in.uv);
    let tangent_normal = textureSample(normal_tex, base_sampler, in.uv).xyz * 2.0 - vec3<f32>(1.0);
    let metal_rough = textureSample(metal_rough_tex, base_sampler, in.uv);
    let glow = material.emissive.rgb * textureSample(emissive_tex, base_sampler, in.uv).rgb;
    let reflect_strength = textureSample(reflection_mask_tex, base_sampler, in.uv).r * material.pbr.z;
    var albedo = material.base_color;
    if (material.flags.x > 0.5) {
        albedo = albedo * textureSample(base_tex, base_sampler, in.uv);
    }
    let cutoff = material.params.z;
    if (material.flags.y > 0.5 && albedo.a < cutoff) {
        discard;
    }
    var n = normalize(in.normal);
    // Legacy meshes are two-sided and mirrored for display; light the side we see.
    let to_eye = normalize(frame.eye.xyz - in.world);
    if (material.flags.z > 0.5 && dot(n, to_eye) < 0.0) {
        discard;
    }
    if (dot(n, to_eye) < 0.0) {
        n = -n;
    }
    let geo_n = n;
    if (material.flags.w > 0.5) {
        // Tangent frame from screen derivatives (no stored tangents needed;
        // mirrored UVs come out right). glTF normal maps are +Y up, and V
        // runs down the image, so green follows -dV.
        let dp2perp = cross(dp2, n);
        let dp1perp = cross(n, dp1);
        let t = dp2perp * duv1.x + dp1perp * duv2.x;
        let b = dp2perp * duv1.y + dp1perp * duv2.y;
        let m = max(dot(t, t), dot(b, b));
        if (m > 1e-20) {
            let inv = inverseSqrt(m);
            let mapped = t * inv * tangent_normal.x - b * inv * tangent_normal.y + n * max(tangent_normal.z, 0.0);
            n = normalize(mix(n, mapped, select(0.0, 1.0, dot(mapped, mapped) > 1e-8)));
        }
    }
    // UE2 adds Specular x SpecularityMask on top of the lit surface, unlit.
    // Sampled at mip 0: the ray direction is not continuous across the seam.
    let rv = reflect(-to_eye, n);
    let env_uv = vec2<f32>(atan2(rv.y, rv.x) * 0.15915494 + 0.5, acos(clamp(rv.z, -1.0, 1.0)) * 0.31830989);
    let env_reflection = textureSampleLevel(reflection_tex, base_sampler, env_uv, 0.0).rgb * reflect_strength;
    let blend = material.params.x;
    let is_translucent = blend > 1.5 && blend < 2.5;
    let is_additive = blend > 2.5 && blend < 3.5;
    let is_modulate = blend > 3.5;
    let glow_alpha = max(albedo.r, max(albedo.g, albedo.b));
    let out_alpha = select(select(1.0, albedo.a, is_translucent), glow_alpha, is_additive);
    let mode = frame.light_dir.w;
    let exposure = max(frame.rim.w, 0.01);
    if (mode > 2.5) {
        // Clay mode: uniform neutral sculptor surface so geometry & details stand out clearly.
        albedo = vec4<f32>(0.68, 0.69, 0.71, albedo.a);
    } else if (mode > 1.5) {
        return vec4<f32>(n * 0.5 + vec3<f32>(0.5), 1.0);
    } else if (mode > 0.5 || material.params.y > 0.5 || is_modulate) {
        return vec4<f32>(albedo.rgb, out_alpha);
    }
    let l = normalize(frame.light_dir.xyz);
    var shade = 1.0;
    var ao = 1.0;
    if (shadow.params.x > 0.5) {
        shade = key_light(in.world, geo_n);
        ao = ambient_occlusion(in.world, geo_n);
    }
    var diffuse = max(dot(n, l), 0.0) * shade;
    var spec = pow(max(dot(n, normalize(l + to_eye)), 0.0), 48.0) * frame.key.w * shade;
    let photo = frame.eye.w > 0.5;
    let back_light = frame.eye.w > 1.5;
    var rim = pow(1.0 - max(dot(n, to_eye), 0.0), 3.0);
    if (back_light) {
        // Back light: lights edges that face up and away from the camera,
        // like a studio rim lamp above and behind the subject, not a halo.
        let rim_dir = normalize(-to_eye + vec3<f32>(0.0, 0.0, 0.7));
        rim = rim * max(dot(n, rim_dir), 0.0);
    }
    let bands = frame.sky.w;
    if (bands > 0.5) {
        // Cel shading: hard light bands, a hard highlight and a hard rim.
        diffuse = min(floor(diffuse * bands + 0.5) / bands, 1.0);
        spec = step(0.5, spec / max(frame.key.w, 1e-4) * 4.0) * frame.key.w;
        rim = step(0.55, rim);
    }
    // Soft camera-axis fill light keeps crevices and dark undersides readable when orbiting.
    let headlight = max(dot(n, to_eye), 0.0) * frame.ground.w * ao;
    // Sky/ground hemisphere ambient, like the editor's default lighting.
    let hemi = mix(frame.ground.rgb, frame.sky.rgb, n.z * 0.5 + 0.5) * ao;
    if (photo) {
        var lit: vec3<f32>;
        if (bands > 0.5) {
            lit = albedo.rgb * (hemi + frame.key.rgb * diffuse + vec3<f32>(headlight)) + frame.key.rgb * spec;
        } else {
            // Metal/roughness shading (GGX), with the studio sky and floor
            // as the environment reflected by smooth and metal surfaces.
            let rough = clamp(material.pbr.x * metal_rough.g, 0.04, 1.0);
            let metal = clamp(material.pbr.y * metal_rough.b, 0.0, 1.0);
            let f0 = mix(vec3<f32>(0.04), albedo.rgb, metal);
            let nv = max(dot(n, to_eye), 1e-3);
            let h = normalize(l + to_eye);
            let nl = max(dot(n, l), 0.0);
            let nh = max(dot(n, h), 0.0);
            let a2 = rough * rough * rough * rough;
            let dd = nh * nh * (a2 - 1.0) + 1.0;
            let d = a2 / (3.14159265 * dd * dd);
            let k = (rough + 1.0) * (rough + 1.0) / 8.0;
            let vis = 1.0 / ((nl * (1.0 - k) + k) * (nv * (1.0 - k) + k) * 4.0);
            let fr = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - max(dot(h, to_eye), 0.0), 5.0);
            let spec_scale = frame.key.w / 0.3;
            let key_spec = d * vis * fr * nl * shade * spec_scale;
            let r = reflect(-to_eye, n);
            let horizon = mix(smoothstep(-0.15, 0.25, r.z), r.z * 0.5 + 0.5, rough);
            let env = mix(frame.ground.rgb, frame.sky.rgb, horizon);
            let env_spec = env * env_brdf(f0, rough, nv) * ao * 2.0 * spec_scale;
            let diffuse_color = albedo.rgb * (1.0 - metal);
            lit = diffuse_color * (hemi + frame.key.rgb * diffuse + vec3<f32>(headlight)) + frame.key.rgb * key_spec + env_spec;
        }
        if (back_light) {
            // A back light is a lamp like the others: it tints by the
            // surface colour instead of drawing a white halo.
            lit += albedo.rgb * frame.rim.rgb * rim * 2.0;
        } else {
            lit += frame.rim.rgb * rim;
        }
        lit += glow;
        if (mode < 2.5) {
            lit += env_reflection;
        }
        return vec4<f32>(filmic(lit * exposure), out_alpha);
    }
    let reflection = select(env_reflection, vec3<f32>(0.0), mode > 2.5);
    let color = (albedo.rgb * (hemi + frame.key.rgb * diffuse + vec3<f32>(headlight)) + vec3<f32>(spec) + frame.rim.rgb * rim + glow + reflection) * exposure;
    return vec4<f32>(color, out_alpha);
}

struct LineIn {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn vs_line(v: LineIn) -> LineOut {
    var out: LineOut;
    out.clip = frame.view_proj * vec4<f32>(v.position, 1.0);
    out.color = v.color;
    return out;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return in.color;
}
