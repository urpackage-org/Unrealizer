// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
// Mesh + line shaders for the Unrealizer viewport.

struct Frame {
    view_proj: mat4x4<f32>,
    // xyz = direction towards the key light (render space), w = mode
    // mode: 0 lit, 1 unlit, 2 normals, 3 clay
    light_dir: vec4<f32>,
    // xyz = camera position, w = photo flags: +1 PBR photo mode,
    // +2 back light instead of an all-round rim, +4 linear HDR output,
    // +8 3-point studio area rig + cinematic character shaders
    eye: vec4<f32>,
    // rgb = key colour x intensity, w = specular strength
    key: vec4<f32>,
    // rgb = sky ambient, w = toon bands (0 = smooth)
    sky: vec4<f32>,
    // rgb = ground ambient, w = soft camera-axis fill light strength
    ground: vec4<f32>,
    // rgb = rim colour x intensity, w = viewport exposure multiplier
    rim: vec4<f32>,
    // xyz = opposite-side fill light direction, w = key softbox roughness floor
    fill_dir: vec4<f32>,
    // rgb = fill colour x intensity, w = fill diffuse wrap (0..0.5)
    fill_col: vec4<f32>,
    // xyz = behind+above rim light direction, w = rim specular multiplier
    back_dir: vec4<f32>,
    // x = procedural roughness blend (0..1), y = meters per UU, z = sss scale, w = coat scale
    studio: vec4<f32>,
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
    // y = lighting (0 lit, 1 unlit, 2 unlit with a separate glow map), z = alpha_cutoff, w = has metal_rough_map (0/1)
    params: vec4<f32>,
    // x = roughness, y = metalness, z = has an env-map reflection, w = class (0=default,1=skin,2=armor,3=eye)
    pbr: vec4<f32>,
    // rgb = glow colour, w = clearcoat roughness
    emissive: vec4<f32>,
    // rgb = subsurface scattering radius, w = subsurface weight
    sss: vec4<f32>,
    // x = clearcoat weight, y = dielectric F0, z = micro roughness min, w = micro roughness max
    coat: vec4<f32>,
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

fn hash31(p: vec3<f32>) -> f32 {
    var q = fract(p * 0.1031);
    q += dot(q, q.yzx + 33.33);
    return fract((q.x + q.y) * q.z);
}

fn value_noise3(p: vec3<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let n000 = hash31(i + vec3<f32>(0.0, 0.0, 0.0));
    let n100 = hash31(i + vec3<f32>(1.0, 0.0, 0.0));
    let n010 = hash31(i + vec3<f32>(0.0, 1.0, 0.0));
    let n110 = hash31(i + vec3<f32>(1.0, 1.0, 0.0));
    let n001 = hash31(i + vec3<f32>(0.0, 0.0, 1.0));
    let n101 = hash31(i + vec3<f32>(1.0, 0.0, 1.0));
    let n011 = hash31(i + vec3<f32>(0.0, 1.0, 1.0));
    let n111 = hash31(i + vec3<f32>(1.0, 1.0, 1.0));
    let nx00 = mix(n000, n100, u.x);
    let nx10 = mix(n010, n110, u.x);
    let nx01 = mix(n001, n101, u.x);
    let nx11 = mix(n011, n111, u.x);
    let nxy0 = mix(nx00, nx10, u.y);
    let nxy1 = mix(nx01, nx11, u.y);
    return mix(nxy0, nxy1, u.z);
}

fn fbm3(p: vec3<f32>) -> f32 {
    var val = 0.0;
    var amp = 0.5;
    var q = p;
    for (var i = 0; i < 3; i++) {
        val += amp * value_noise3(q);
        q = q * 2.07 + vec3<f32>(13.1, 7.7, 5.3);
        amp *= 0.5;
    }
    return clamp(val, 0.0, 1.0);
}

// Key light visibility, 0 = in shadow. Uses rotated 16-tap Vogel-disk PCF when
// soft shadows are requested (`shadow.params2.z > 1.0`), otherwise classic 4x4.
fn key_light(p: vec3<f32>, n: vec3<f32>, frag_xy: vec2<f32>) -> f32 {
    let s = shadow_uv(shadow.key_view_proj * vec4<f32>(p + n * shadow.params.z, 1.0));
    if (s.x <= 0.0 || s.y <= 0.0 || s.x >= 1.0 || s.y >= 1.0 || s.z >= 1.0) {
        return 1.0;
    }
    let texel = shadow.params2.x;
    let softness = shadow.params2.z;
    var lit = 0.0;
    if (softness > 1.01) {
        let ign = fract(52.9829189 * fract(dot(frag_xy, vec2<f32>(0.06711056, 0.00583715))));
        let rot = ign * 6.2831853;
        let radius = texel * softness;
        for (var i = 0; i < 16; i++) {
            let fi = f32(i);
            let r = sqrt((fi + 0.5) / 16.0) * radius;
            let theta = fi * 2.39996323 + rot;
            let offset = vec2<f32>(cos(theta), sin(theta)) * r;
            lit += textureSampleCompareLevel(key_map, shadow_cmp, s.xy + offset, s.z);
        }
        return lit / 16.0;
    }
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

// Single GGX direct-lighting specular lobe (radiance per incident light irradiance).
fn ggx_lobe(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, rough: f32, f0: vec3<f32>) -> vec3<f32> {
    let nl = max(dot(n, l), 0.0);
    if (nl <= 0.0) {
        return vec3<f32>(0.0);
    }
    let nv = max(dot(n, v), 1e-3);
    let h = normalize(l + v);
    let nh = max(dot(n, h), 0.0);
    let a2 = rough * rough * rough * rough;
    let dd = nh * nh * (a2 - 1.0) + 1.0;
    let d = a2 / (3.14159265 * dd * dd);
    let k = (rough + 1.0) * (rough + 1.0) / 8.0;
    let vis = 1.0 / ((nl * (1.0 - k) + k) * (nv * (1.0 - k) + k) * 4.0);
    let fr = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - clamp(dot(h, v), 0.0, 1.0), 5.0);
    return d * vis * fr * nl;
}

// Per-channel wrapped subsurface diffuse for skin and sclera.
fn sss_diffuse(ndotl: f32, shade: f32, radius: vec3<f32>, weight: f32) -> vec3<f32> {
    let lambert = max(ndotl, 0.0) * shade;
    let wrap = clamp(radius * (weight * 1.6), vec3<f32>(0.0), vec3<f32>(0.95));
    let soft = clamp((vec3<f32>(ndotl) + wrap) / (vec3<f32>(1.0) + wrap), vec3<f32>(0.0), vec3<f32>(1.0));
    // Soften shadow terminator subtly with redder scatter bleed.
    let s = soft * mix(0.45 + 0.55 * shade, 1.0, 0.12 * weight);
    return mix(vec3<f32>(lambert), s, clamp(weight * 2.2, 0.0, 0.85));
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
    var glow = material.emissive.rgb * textureSample(emissive_tex, base_sampler, in.uv).rgb;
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
        glow = vec3<f32>(0.0);
    } else if (mode > 1.5) {
        return vec4<f32>(n * 0.5 + vec3<f32>(0.5), 1.0);
    } else if (mode > 0.5 || is_modulate) {
        return vec4<f32>(albedo.rgb, out_alpha);
    } else if (material.params.y > 0.5) {
        // Unlit surfaces bypass lights. Only a separate glow map adds to the base.
        let color = albedo.rgb + select(vec3<f32>(0.0), glow, material.params.y > 1.5);
        let alpha = select(out_alpha, max(color.r, max(color.g, color.b)), is_additive);
        return vec4<f32>(color, alpha);
    }
    let l = normalize(frame.light_dir.xyz);
    var shade = 1.0;
    var ao = 1.0;
    if (shadow.params.x > 0.5) {
        shade = key_light(in.world, geo_n, in.clip.xy);
        ao = ambient_occlusion(in.world, geo_n);
    }
    var diffuse = max(dot(n, l), 0.0) * shade;
    var spec = pow(max(dot(n, normalize(l + to_eye)), 0.0), 48.0) * frame.key.w * shade;
    let pflags = u32(round(max(frame.eye.w, 0.0)));
    let photo = (pflags & 1u) != 0u;
    let back_light = (pflags & 2u) != 0u;
    let hdr_out = (pflags & 4u) != 0u;
    let three_point = (pflags & 8u) != 0u;
    let cin_mats = frame.studio.x > 0.001 || frame.studio.z > 0.001 || frame.studio.w > 0.001;
    let mask_coat = (pflags & 16u) != 0u;

    var rim = pow(1.0 - clamp(dot(n, to_eye), 0.0, 1.0), 3.0);
    if (three_point) {
        let rim_dir = normalize(frame.back_dir.xyz);
        rim = rim * pow(max(dot(n, rim_dir) * 0.65 + 0.35, 0.0), 1.4);
    } else if (back_light) {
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
            // Metal/roughness shading (GGX), with procedural micro-roughness,
            // skin SSS, hard-surface clearcoat, and glossy eye cornea support.
            var rough = clamp(material.pbr.x * metal_rough.g, 0.04, 1.0);
            let has_mr_map = material.params.w > 0.5;
            if (cin_mats && !has_mr_map && frame.studio.x > 0.001) {
                let nval = fbm3(in.world * max(frame.studio.y, 0.001) * 150.0);
                let proc_r = mix(material.coat.z, material.coat.w, nval);
                rough = clamp(mix(rough, proc_r, frame.studio.x), 0.025, 1.0);
            }
            if (mask_coat && material.pbr.z > 0.5) {
                rough = clamp(mix(rough, rough * 0.55, reflect_strength), 0.025, 1.0);
            }
            let metal = clamp(material.pbr.y * metal_rough.b, 0.0, 1.0);
            let dielectric_f0 = select(0.04, material.coat.y, cin_mats);
            let f0 = mix(vec3<f32>(dielectric_f0), albedo.rgb, metal);
            let nv = max(dot(n, to_eye), 1e-3);
            let spec_scale = frame.key.w / 0.3;
            let key_rough = select(rough, max(rough, frame.fill_dir.w), three_point);
            let key_spec = ggx_lobe(n, to_eye, l, key_rough, f0) * shade * spec_scale;

            let r = reflect(-to_eye, n);
            let horizon = mix(smoothstep(-0.15, 0.25, r.z), r.z * 0.5 + 0.5, rough);
            let env = mix(frame.ground.rgb, frame.sky.rgb, horizon);
            let env_spec = env * env_brdf(f0, rough, nv) * ao * 2.0 * spec_scale;

            var base_energy = 1.0;
            var coat_spec = vec3<f32>(0.0);
            var coat_w = select(0.0, material.coat.x * frame.studio.w, cin_mats);
            if (coat_w > 0.001 && mask_coat && material.pbr.z > 0.5) {
                coat_w = coat_w * mix(0.12, 1.0, reflect_strength);
            }
            if (coat_w > 0.001) {
                let coat_r = clamp(material.emissive.w, 0.04, 0.5);
                let fc = 0.04 + 0.96 * pow(clamp(1.0 - nv, 0.0, 1.0), 5.0);
                base_energy = 1.0 - 0.5 * coat_w * fc;
                coat_spec += frame.key.rgb * ggx_lobe(n, to_eye, l, max(coat_r, frame.fill_dir.w * 0.35), vec3<f32>(0.04)) * shade * coat_w * spec_scale;
                coat_spec += env * env_brdf(vec3<f32>(0.04), coat_r, nv) * ao * coat_w * 1.4;
            }

            let diffuse_color = albedo.rgb * (1.0 - metal) * base_energy;
            let sss_w = select(0.0, material.sss.w * frame.studio.z, cin_mats);
            let ndotl = dot(n, l);
            let key_diff = select(
                vec3<f32>(diffuse),
                sss_diffuse(ndotl, shade, material.sss.rgb, sss_w),
                sss_w > 0.001,
            );
            lit = diffuse_color * (hemi + frame.key.rgb * key_diff + vec3<f32>(headlight))
                + (frame.key.rgb * key_spec + env_spec) * base_energy
                + coat_spec;

            if (three_point) {
                let fl = normalize(frame.fill_dir.xyz);
                let wrap = frame.fill_col.w;
                let fill_raw = clamp((dot(n, fl) + wrap) / (1.0 + wrap), 0.0, 1.0) * ao;
                let fill_diff = select(
                    vec3<f32>(fill_raw),
                    mix(vec3<f32>(fill_raw), material.sss.rgb * pow(fill_raw, 0.8), sss_w * 0.45),
                    sss_w > 0.001,
                );
                let fill_spec = ggx_lobe(n, to_eye, fl, max(rough, 0.30), f0) * ao * spec_scale;
                lit += diffuse_color * (frame.fill_col.rgb * fill_diff)
                    + frame.fill_col.rgb * fill_spec * base_energy;

                let bl = normalize(frame.back_dir.xyz);
                let back_diff = max(dot(n, bl), 0.0) * ao;
                let back_spec = ggx_lobe(n, to_eye, bl, max(rough * 0.7, 0.06), f0) * ao * frame.back_dir.w;
                lit += diffuse_color * frame.rim.rgb * back_diff * 0.25
                    + frame.rim.rgb * back_spec * base_energy;
                if (coat_w > 0.001) {
                    let coat_r = clamp(material.emissive.w, 0.04, 0.5);
                    lit += frame.fill_col.rgb * ggx_lobe(n, to_eye, fl, max(coat_r, 0.20), vec3<f32>(0.04)) * ao * coat_w * 0.6;
                    lit += frame.rim.rgb * ggx_lobe(n, to_eye, bl, coat_r, vec3<f32>(0.04)) * ao * coat_w * 0.85;
                }
                if (sss_w > 0.001) {
                    let back_trans = pow(clamp(dot(to_eye, -bl), 0.0, 1.0), 3.0) * (0.3 + 0.7 * clamp(1.0 - max(dot(n, to_eye), 0.0), 0.0, 1.0));
                    lit += albedo.rgb * material.sss.rgb * frame.rim.rgb * back_trans * sss_w * 0.35;
                }
            }
        }
        if (back_light) {
            // A back light is a lamp like the others: it tints by the
            // surface colour instead of drawing a white halo.
            let rim_mult = select(2.0, 0.40, three_point);
            lit += albedo.rgb * frame.rim.rgb * rim * rim_mult * ao;
        } else {
            lit += frame.rim.rgb * rim;
        }
        lit += glow;
        if (mode < 2.5) {
            lit += env_reflection;
        }
        if (hdr_out) {
            return vec4<f32>(clamp(lit * exposure, vec3<f32>(0.0), vec3<f32>(65000.0)), out_alpha);
        }
        return vec4<f32>(filmic(lit * exposure), out_alpha);
    }
    var fill_extra = vec3<f32>(0.0);
    if (three_point) {
        let fl = normalize(frame.fill_dir.xyz);
        let fill_ndotl = clamp((dot(n, fl) + frame.fill_col.w) / (1.0 + frame.fill_col.w), 0.0, 1.0);
        fill_extra = albedo.rgb * frame.fill_col.rgb * fill_ndotl * ao;
    }
    let color = (albedo.rgb * (hemi + frame.key.rgb * diffuse + vec3<f32>(headlight)) + fill_extra + vec3<f32>(spec) + frame.rim.rgb * rim + glow + select(env_reflection, vec3<f32>(0.0), mode > 2.5)) * exposure;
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
