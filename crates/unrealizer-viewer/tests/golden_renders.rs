// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Golden-image tests for Photo Mode: a small synthetic figure rendered in
//! a few shots and styles, compared with saved PNGs in `tests/golden/`.
//!
//! They need a GPU adapter and are skipped without one. Pixels are only
//! compared with `UNREALIZER_GOLDEN=1`, which Linux CI sets after
//! installing Mesa's software Vulkan (lavapipe); the goldens come from that
//! renderer, and a missing adapter then fails the test. Elsewhere the
//! renders still run and the facing checks still apply.
//!
//! After a deliberate look change, refresh them with
//! `UNREALIZER_GOLDEN_UPDATE=1 cargo test -p unrealizer-viewer --test golden_renders`
//! and look at every changed image before committing it.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use glam::{Mat4, Vec3};
use unrealizer_core::ir::material::BlendMode;
use unrealizer_viewer::photo::{self, PhotoRenderer, PhotoSettings, Shot};
use unrealizer_viewer::scene::{AssetKind, ViewImage, ViewMaterial, ViewSection};
use unrealizer_viewer::{Scene, ViewMesh};

const W: u32 = 320;
const H: u32 = 180;

/// Mesh under construction: one section per material.
struct Builder {
    positions: Vec<[f32; 3]>,
    normals: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    per_material: Vec<Vec<u32>>,
}

impl Builder {
    fn new(materials: usize) -> Self {
        Builder {
            positions: Vec::new(),
            normals: Vec::new(),
            uvs: Vec::new(),
            per_material: vec![Vec::new(); materials],
        }
    }

    /// One quad: corner `o`, edges `u` and `v`; it faces `u × v`. UV (0,0)
    /// sits at the `o + v` corner, like glTF.
    fn quad(&mut self, material: usize, o: Vec3, u: Vec3, v: Vec3) {
        let n = u.cross(v).normalize();
        let base = self.positions.len() as u32;
        for (p, uv) in [
            (o, [0.0, 1.0]),
            (o + u, [1.0, 1.0]),
            (o + u + v, [1.0, 0.0]),
            (o + v, [0.0, 0.0]),
        ] {
            self.positions.push(p.to_array());
            self.normals.push(n.to_array());
            self.uvs.push(uv);
        }
        self.per_material[material].extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// Axis-aligned box from `lo` to `hi`, faces pointing out.
    fn cuboid(&mut self, material: usize, lo: Vec3, hi: Vec3) {
        let s = hi - lo;
        let (x, y, z) = (Vec3::X * s.x, Vec3::Y * s.y, Vec3::Z * s.z);
        self.quad(material, lo, z, y); // -X
        self.quad(material, lo + x, y, z); // +X
        self.quad(material, lo, x, z); // -Y
        self.quad(material, lo + y, z, x); // +Y
        self.quad(material, lo, y, x); // -Z
        self.quad(material, lo + z, x, y); // +Z
    }

    fn finish(self, materials: Vec<ViewMaterial>) -> ViewMesh {
        let mut indices = Vec::new();
        let mut sections = Vec::new();
        for (material, idx) in self.per_material.into_iter().enumerate() {
            sections.push(ViewSection {
                material,
                first_index: indices.len() as u32,
                index_count: idx.len() as u32,
            });
            indices.extend(idx);
        }
        ViewMesh {
            name: "GoldenFigure".into(),
            kind: AssetKind::StaticMesh,
            game: None,
            source: "golden test".into(),
            meters_per_unit: 0.01,
            positions: self.positions,
            normals: self.normals,
            uvs: self.uvs,
            indices,
            sections,
            materials,
            bones: Vec::new(),
            animation_names: Vec::new(),
            morph_target_count: 0,
            skin: None,
            spawns: Vec::new(),
        }
    }
}

fn image(name: &str, size: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Arc<ViewImage> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            pixels.extend(f(x, y));
        }
    }
    Arc::new(ViewImage {
        name: name.into(),
        width: size,
        height: size,
        pixels,
    })
}

fn material(name: &str, color: [f32; 4]) -> ViewMaterial {
    let mut m = ViewMaterial::untextured(name, 0);
    m.base_color = color;
    m
}

/// A blocky figure that faces +Y like an Unreal mesh: a checker body, arms
/// held out (they cast shadows), a red visor on the front of the head, a
/// ribbed normal-mapped metal chest plate, a masked grille on its back
/// and a glowing strip on the back of the head.
fn figure() -> ViewMesh {
    let mut body = material("Body", [1.0; 4]);
    body.texture = Some(image("checker", 64, |x, y| {
        if (x / 8 + y / 8) % 2 == 0 {
            [200, 190, 170, 255]
        } else {
            [90, 100, 120, 255]
        }
    }));
    let visor = material("Visor", [0.9, 0.08, 0.05, 1.0]);
    let mut plate = material("Plate", [0.75, 0.75, 0.78, 1.0]);
    // Ribs across the plate: normals tilt up then down in bands (+Y up).
    plate.normal_map = Some(image("ribs", 64, |_, y| {
        let t = ((y % 16) as f32 / 16.0 - 0.5) * 2.0;
        let g = (128.0 + 100.0 * t) as u8;
        [128, g, 200, 255]
    }));
    // Polished metal, so the plate reflects the studio sky and floor.
    plate.surface.metallic = 1.0;
    plate.surface.roughness = 0.3;
    let mut grille = material("Grille", [0.3, 0.32, 0.35, 1.0]);
    grille.blend_mode = BlendMode::Masked;
    grille.masked = true;
    grille.texture = Some(image("holes", 32, |x, y| {
        let a = if (x / 4) % 2 == 0 && (y / 4) % 2 == 0 {
            0
        } else {
            255
        };
        [255, 255, 255, a]
    }));
    // A dark strip whose glow map lights a cyan band, like a UE3 emissive.
    let mut glow = material("Glow", [0.1, 0.1, 0.1, 1.0]);
    glow.surface.emissive = [0.2, 1.6, 1.8];
    glow.surface.emissive_map = Some(image("band", 32, |_, y| {
        let v = if (8..24).contains(&y) { 255 } else { 0 };
        [v, v, v, 255]
    }));

    let mut b = Builder::new(5);
    // Legs, torso, head, arms (Unreal units, feet on z = 0).
    b.cuboid(0, Vec3::new(-18.0, -8.0, 0.0), Vec3::new(-4.0, 8.0, 80.0));
    b.cuboid(0, Vec3::new(4.0, -8.0, 0.0), Vec3::new(18.0, 8.0, 80.0));
    b.cuboid(
        0,
        Vec3::new(-22.0, -11.0, 80.0),
        Vec3::new(22.0, 11.0, 140.0),
    );
    b.cuboid(
        0,
        Vec3::new(-11.0, -11.0, 145.0),
        Vec3::new(11.0, 11.0, 170.0),
    );
    b.cuboid(
        0,
        Vec3::new(-70.0, -6.0, 125.0),
        Vec3::new(-22.0, 6.0, 137.0),
    );
    b.cuboid(0, Vec3::new(22.0, -6.0, 125.0), Vec3::new(70.0, 6.0, 137.0));
    // Visor on the front (+Y) of the head.
    b.quad(
        1,
        Vec3::new(9.0, 11.5, 155.0),
        Vec3::new(-18.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 8.0),
    );
    // Chest plate on the front of the torso.
    b.quad(
        2,
        Vec3::new(18.0, 11.5, 95.0),
        Vec3::new(-36.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 40.0),
    );
    // Masked grille standing off the back.
    b.quad(
        3,
        Vec3::new(-18.0, -16.0, 90.0),
        Vec3::new(36.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 45.0),
    );
    // Glow strip on the back (-Y) of the head.
    b.quad(
        4,
        Vec3::new(-9.0, -11.5, 150.0),
        Vec3::new(18.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 16.0),
    );
    b.finish(vec![body, visor, plate, grille, glow])
}

fn render(style: &str, shot: Shot) -> Option<image::RgbaImage> {
    static GPU: OnceLock<Result<Mutex<(eframe::wgpu::Device, eframe::wgpu::Queue)>, String>> =
        OnceLock::new();
    let gpu = GPU.get_or_init(|| {
        photo::headless_device()
            .map(Mutex::new)
            .map_err(|e| format!("{e:#}"))
    });
    let guard = match gpu {
        Ok(m) => m.lock().unwrap_or_else(|e| e.into_inner()),
        Err(e) => {
            if std::env::var_os("UNREALIZER_GOLDEN").is_some() {
                panic!("UNREALIZER_GOLDEN is set but there is no GPU adapter: {e}");
            }
            eprintln!("skipping golden render: no GPU adapter ({e})");
            return None;
        }
    };
    let (ref device, ref queue) = *guard;
    let mut scene = Scene::default();
    scene.add(figure(), Mat4::IDENTITY);
    let mut settings = PhotoSettings::default();
    settings.apply_style(style).expect("known style");
    settings.width = W;
    settings.height = H;
    settings.supersample = 2;
    settings.camera.shot = shot;
    let camera = photo::shot_camera(&scene, &settings.camera, W as f32 / H as f32);
    let mut renderer = PhotoRenderer::new(device, queue);
    Some(
        renderer
            .render(device, queue, &scene, &settings, &camera, [W, H], 2)
            .expect("render"),
    )
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

/// Compare with `tests/golden/<name>.png`. A pixel counts as different when
/// any channel is off by more than 24 levels; up to 1.5% may differ (edges
/// and soft shadows move a little between drivers).
fn check(name: &str, img: &image::RgbaImage) {
    let update = std::env::var_os("UNREALIZER_GOLDEN_UPDATE").is_some();
    if !update && std::env::var_os("UNREALIZER_GOLDEN").is_none() {
        // Another driver: the render ran, but its pixels aren't comparable.
        return;
    }
    let path = golden_dir().join(format!("{name}.png"));
    if std::env::var_os("UNREALIZER_GOLDEN_UPDATE").is_some() || !path.exists() {
        std::fs::create_dir_all(golden_dir()).expect("golden dir");
        img.save(&path).expect("write golden");
        if std::env::var_os("UNREALIZER_GOLDEN_UPDATE").is_none() {
            panic!(
                "no golden image yet; wrote {}, look at it and commit it",
                path.display()
            );
        }
        return;
    }
    let want = image::open(&path).expect("read golden").into_rgba8();
    assert_eq!(want.dimensions(), img.dimensions(), "{name}: size changed");
    let mut bad = 0usize;
    let mut total_diff = 0u64;
    for (a, b) in want.pixels().zip(img.pixels()) {
        let d = (0..4)
            .map(|c| (a[c] as i32 - b[c] as i32).unsigned_abs())
            .max()
            .unwrap_or(0);
        total_diff += d as u64;
        if d > 24 {
            bad += 1;
        }
    }
    let n = (W * H) as usize;
    let frac = bad as f64 / n as f64;
    let mean = total_diff as f64 / n as f64;
    if frac > 0.015 || mean > 4.0 {
        let out = std::env::temp_dir().join(format!("unrealizer-golden-{name}.png"));
        let _ = img.save(&out);
        panic!(
            "{name}: {:.2}% of pixels differ (mean {mean:.2} levels) from {}; new render at {}",
            frac * 100.0,
            path.display(),
            out.display()
        );
    }
}

fn is_visor(p: &image::Rgba<u8>) -> bool {
    p[0] > 60 && p[0] as u32 > 2 * p[1] as u32 && p[0] as u32 > 2 * p[2] as u32
}

#[test]
fn studio_front_shows_the_face() {
    let Some(img) = render("showcase", Shot::Front) else {
        return;
    };
    // The red visor is on the mesh's +Y side: a front shot must see it.
    let red = img.pixels().filter(|p| is_visor(p)).count();
    assert!(red > 20, "front shot shows no visor ({red} red pixels)");
    check("studio-front", &img);
}

#[test]
fn studio_back_hides_the_face() {
    let Some(img) = render("showcase", Shot::Back) else {
        return;
    };
    let red = img.pixels().filter(|p| is_visor(p)).count();
    assert!(red < 5, "back shot sees the visor ({red} red pixels)");
    // The glow strip lights up even though the key light is behind it.
    let cyan = img
        .pixels()
        .filter(|p| p[1] > 170 && p[2] > 170 && (p[0] as u32) + 60 < p[1] as u32)
        .count();
    assert!(cyan > 20, "back shot shows no glow ({cyan} cyan pixels)");
    check("studio-back", &img);
}

#[test]
fn studio_three_quarter() {
    if let Some(img) = render("showcase", Shot::ThreeQuarter) {
        check("studio-three-quarter", &img);
    }
}

#[test]
fn neon_three_quarter() {
    if let Some(img) = render("neon", Shot::ThreeQuarter) {
        check("neon-three-quarter", &img);
    }
}

#[test]
fn cinematic_portrait_renders_hdr_dof_and_agx() {
    let Some(img) = render("cinematic", Shot::Portrait) else {
        return;
    };
    assert_eq!(img.dimensions(), (W, H));
    let red = img.pixels().filter(|p| is_visor(p)).count();
    assert!(
        red > 20,
        "cinematic portrait shows no visor ({red} red pixels)"
    );
    assert!(img.pixels().any(|p| p[0] > 40 || p[1] > 40 || p[2] > 40));
}
