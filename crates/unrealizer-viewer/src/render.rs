// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Offscreen wgpu renderer for the viewport.
//!
//! The scene is drawn into our own MSAA colour + depth targets and the
//! resolved texture is handed to egui as an image, so the viewport is an
//! ordinary widget that can live in any panel (the part mixer embeds one too).

use std::collections::HashMap;
use std::sync::{Arc, Weak};

use bytemuck::Zeroable;
use eframe::egui_wgpu::{self, wgpu};
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::anim::Pose;
use crate::camera::OrbitCamera;
use crate::scene::{Scene, ViewImage, ViewMesh};

const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const HDR_COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;

/// Photo-mode shadow map sizes and how many directions ambient occlusion
/// looks along (one small depth map each).
const KEY_SHADOW_RES: u32 = 4096;
const AO_RES: u32 = 512;
pub(crate) const AO_DIRS: usize = 32;

/// Viewport shading, matching the Unreal editor's view-mode menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ViewMode {
    #[default]
    Lit,
    Clay,
    Unlit,
    Wireframe,
    LitWireframe,
    Normals,
}

impl ViewMode {
    pub const ALL: [ViewMode; 6] = [
        ViewMode::Lit,
        ViewMode::Clay,
        ViewMode::Unlit,
        ViewMode::LitWireframe,
        ViewMode::Wireframe,
        ViewMode::Normals,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::Lit => "Lit",
            ViewMode::Clay => "Clay (No Texture)",
            ViewMode::Unlit => "Unlit",
            ViewMode::Wireframe => "Wireframe",
            ViewMode::LitWireframe => "Lit Wireframe",
            ViewMode::Normals => "World Normals",
        }
    }

    fn shader_mode(self) -> f32 {
        match self {
            ViewMode::Unlit => 1.0,
            ViewMode::Normals => 2.0,
            ViewMode::Clay => 3.0,
            _ => 0.0,
        }
    }

    fn draws_surface(self) -> bool {
        self != ViewMode::Wireframe
    }

    fn draws_wire(self) -> bool {
        matches!(self, ViewMode::Wireframe | ViewMode::LitWireframe)
    }
}

/// Convert an sRGB byte triple (as chosen in a UI color picker) to linear RGB
/// for the `Rgba8UnormSrgb` swapchain / offscreen target.
pub fn srgb_to_linear(rgb: [u8; 3]) -> [f32; 3] {
    rgb.map(|c| {
        let s = c as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    })
}

/// Relative luminance in linear RGB (used to adapt grid and overlay ink).
pub fn linear_luma(rgb: [f32; 3]) -> f32 {
    0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2]
}

/// Default sRGB backdrop color shared with `ViewerPrefs::default()`.
pub const DEFAULT_STUDIO_BG_SRGB: [u8; 3] = [126, 132, 142];

pub fn is_light_background(rgb: [f32; 3]) -> bool {
    linear_luma(rgb) > 0.175
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum BackdropPreset {
    #[default]
    StudioGrey,
    LightStudio,
    WarmStudio,
    SlateBlue,
    Charcoal,
    Midnight,
    Custom,
}

impl BackdropPreset {
    pub const ALL: [BackdropPreset; 7] = [
        BackdropPreset::StudioGrey,
        BackdropPreset::LightStudio,
        BackdropPreset::WarmStudio,
        BackdropPreset::SlateBlue,
        BackdropPreset::Charcoal,
        BackdropPreset::Midnight,
        BackdropPreset::Custom,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BackdropPreset::StudioGrey => "Studio Grey (Default)",
            BackdropPreset::LightStudio => "Light Studio",
            BackdropPreset::WarmStudio => "Warm Neutral",
            BackdropPreset::SlateBlue => "Slate Blue",
            BackdropPreset::Charcoal => "Dark Charcoal",
            BackdropPreset::Midnight => "Unreal Black",
            BackdropPreset::Custom => "Custom Color",
        }
    }

    pub fn linear_rgb(self, custom_srgb: [u8; 3]) -> [f32; 3] {
        match self {
            BackdropPreset::StudioGrey => srgb_to_linear(DEFAULT_STUDIO_BG_SRGB),
            BackdropPreset::LightStudio => srgb_to_linear([216, 220, 226]),
            BackdropPreset::WarmStudio => srgb_to_linear([212, 204, 192]),
            BackdropPreset::SlateBlue => srgb_to_linear([74, 90, 114]),
            BackdropPreset::Charcoal => srgb_to_linear([52, 54, 58]),
            BackdropPreset::Midnight => [0.030, 0.032, 0.036],
            BackdropPreset::Custom => srgb_to_linear(custom_srgb),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LightingPreset {
    #[default]
    StudioBright,
    SoftEven,
    DramaticRim,
    CinematicStudio,
    ClassicEditor,
}

impl LightingPreset {
    pub const ALL: [LightingPreset; 5] = [
        LightingPreset::StudioBright,
        LightingPreset::SoftEven,
        LightingPreset::DramaticRim,
        LightingPreset::CinematicStudio,
        LightingPreset::ClassicEditor,
    ];

    pub fn label(self) -> &'static str {
        match self {
            LightingPreset::StudioBright => "Studio Bright (Default)",
            LightingPreset::SoftEven => "Soft Inspection",
            LightingPreset::DramaticRim => "Dramatic Rim",
            LightingPreset::CinematicStudio => "Cinematic Studio",
            LightingPreset::ClassicEditor => "Classic UE",
        }
    }

    pub fn rig(self) -> Lighting {
        match self {
            LightingPreset::StudioBright => Lighting {
                key_yaw: 0.55,
                key_height: 0.75,
                key_world: None,
                key_color: [1.02, 0.99, 0.95],
                sky: [0.60, 0.63, 0.70],
                ground: [0.34, 0.33, 0.31],
                rim: [0.18, 0.20, 0.24],
                specular: 0.22,
                toon_bands: 0.0,
                headlight: 0.32,
                back_light: false,
                ..Lighting::default()
            },
            LightingPreset::SoftEven => Lighting {
                key_yaw: 0.35,
                key_height: 0.50,
                key_world: None,
                key_color: [0.68, 0.68, 0.68],
                sky: [0.76, 0.77, 0.79],
                ground: [0.58, 0.58, 0.58],
                rim: [0.10; 3],
                specular: 0.12,
                toon_bands: 0.0,
                headlight: 0.45,
                back_light: false,
                ..Lighting::default()
            },
            LightingPreset::DramaticRim => Lighting {
                key_yaw: 1.25,
                key_height: 0.65,
                key_world: None,
                key_color: [1.20, 1.12, 1.00],
                sky: [0.28, 0.32, 0.40],
                ground: [0.14, 0.13, 0.14],
                rim: [0.42, 0.48, 0.60],
                specular: 0.32,
                toon_bands: 0.0,
                headlight: 0.18,
                back_light: false,
                ..Lighting::default()
            },
            LightingPreset::CinematicStudio => Lighting {
                key_yaw: 0.785,
                key_height: 0.47,
                key_world: None,
                key_color: [1.95, 1.84, 1.70],
                sky: [0.065, 0.070, 0.080],
                ground: [0.035, 0.035, 0.040],
                rim: [0.78, 0.90, 1.08],
                specular: 0.30,
                toon_bands: 0.0,
                headlight: 0.0,
                back_light: true,
                fill_yaw: -0.90,
                fill_height: 0.15,
                fill_color: [0.54, 0.55, 0.57],
                rim_yaw: -2.45,
                rim_height: 0.70,
                key_softness: 0.12,
                shadow_softness: 12.0,
                three_point: true,
            },
            LightingPreset::ClassicEditor => Lighting::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RenderOptions {
    pub mode: ViewMode,
    pub show_grid: bool,
    pub show_bones: bool,
    pub background: [f32; 3],
    pub lighting: Lighting,
    pub exposure: f32,
    /// Filmic tone mapping (photo mode); the viewport keeps a plain clamp.
    pub filmic: bool,
    /// Key-light shadows and ambient occlusion (photo mode captures).
    pub shadows: bool,
    /// Capture linear HDR `Rgba16Float` without inline ACES clamping.
    pub hdr: bool,
    /// Enable character shader upgrades (skin SSS, armor clearcoat, glossy eyes).
    pub cinematic_materials: bool,
    /// Authoritative meters per Unreal unit for the loaded game profile.
    pub meters_per_unit: f32,
    /// Procedural micro-roughness noise weight `(0..1)`.
    pub procedural_roughness: f32,
    /// Subsurface scattering scale multiplier.
    pub sss_scale: f32,
    /// Clearcoat scale multiplier.
    pub coat_scale: f32,
    /// Modulate armor clearcoat & roughness using the UE2 specular mask.
    pub use_reflection_mask_for_coat: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions {
            mode: ViewMode::Lit,
            show_grid: true,
            show_bones: false,
            background: BackdropPreset::default().linear_rgb(DEFAULT_STUDIO_BG_SRGB),
            lighting: LightingPreset::default().rig(),
            exposure: 1.15,
            filmic: false,
            shadows: false,
            hdr: false,
            cinematic_materials: false,
            meters_per_unit: 0.01905,
            procedural_roughness: 0.55,
            sss_scale: 1.0,
            coat_scale: 1.0,
            use_reflection_mask_for_coat: false,
        }
    }
}

/// Lit-mode lighting rig. The default is the editor look; photo mode swaps
/// in its presets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lighting {
    /// Key light: radians around Z from the camera, and its height (added
    /// to the unit camera direction before normalising).
    pub key_yaw: f32,
    pub key_height: f32,
    /// Fixed key direction (towards the light, Unreal space) instead of
    /// following the camera; photo mode aims it at an HDRI's sun.
    pub key_world: Option<Vec3>,
    /// Key colour times intensity.
    pub key_color: [f32; 3],
    /// Hemisphere ambient above and below.
    pub sky: [f32; 3],
    pub ground: [f32; 3],
    /// Fresnel rim colour times intensity.
    pub rim: [f32; 3],
    pub specular: f32,
    /// Cel shading: quantise diffuse into this many bands (0 = smooth).
    pub toon_bands: f32,
    /// Soft fill light along the camera view direction so crevices and
    /// undersides stay readable while orbiting.
    pub headlight: f32,
    /// Photo mode only: `rim` is a lamp behind and above the subject that
    /// lights top and back edges in the surface colour, instead of a halo.
    pub back_light: bool,
    /// Opposite-side fill light yaw/height relative to camera view.
    pub fill_yaw: f32,
    pub fill_height: f32,
    pub fill_color: [f32; 3],
    /// Behind+above rim light yaw/height relative to camera view.
    pub rim_yaw: f32,
    pub rim_height: f32,
    /// Softbox specular roughness floor for the key area light.
    pub key_softness: f32,
    /// Shadow PCF kernel multiplier (`1.0` crisp 4x4, `3.5` soft studio area).
    pub shadow_softness: f32,
    /// Enable full positioned 3-point studio area lighting (Key + Fill + Back).
    pub three_point: bool,
}

impl Default for Lighting {
    fn default() -> Self {
        Lighting {
            key_yaw: 0.6,
            key_height: 0.9,
            key_world: None,
            key_color: [0.85, 0.8245, 0.782],
            sky: [0.42, 0.45, 0.52],
            ground: [0.18, 0.17, 0.16],
            rim: [0.12; 3],
            specular: 0.18,
            toon_bands: 0.0,
            headlight: 0.0,
            back_light: false,
            fill_yaw: -0.90,
            fill_height: 0.15,
            fill_color: [0.0; 3],
            rim_yaw: -2.45,
            rim_height: 0.70,
            key_softness: 0.0,
            shadow_softness: 1.0,
            three_point: false,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct FrameUniform {
    view_proj: [f32; 16],
    light_dir: [f32; 4],
    eye: [f32; 4],
    key: [f32; 4],
    sky: [f32; 4],
    ground: [f32; 4],
    rim: [f32; 4],
    fill_dir: [f32; 4],
    fill_col: [f32; 4],
    back_dir: [f32; 4],
    studio: [f32; 4],
}

/// Photo-mode shadows: the key light's shadow map and the ambient
/// occlusion maps, each an orthographic depth map around the subject.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ShadowUniform {
    key_view_proj: [f32; 16],
    ao_view_proj: [[f32; 16]; AO_DIRS],
    /// xyz = direction towards the sky sample.
    ao_dir: [[f32; 4]; AO_DIRS],
    /// x = key shadows on, y = AO direction count (0 = off),
    /// z = key normal offset (world units), w = AO normal offset.
    params: [f32; 4],
    /// x = key shadow texel size in UV, y = AO strength.
    params2: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct LightUniform {
    view_proj: [f32; 16],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ModelUniform {
    model: [f32; 16],
    normal_matrix: [f32; 16],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MaterialUniform {
    base_color: [f32; 4],
    flags: [f32; 4],
    // x = blend mode (0=opaque, 1=masked, 2=translucent, 3=additive, 4=modulate),
    // y = unlit (0/1), z = alpha_cutoff, w = has metal_rough_map (0/1)
    params: [f32; 4],
    // x = roughness, y = metalness (factors; the map multiplies them),
    // z = has an env-map reflection (bindings 6 and 7), w = class (0..3)
    pbr: [f32; 4],
    // rgb = glow colour (multiplies the glow map), w = clearcoat roughness
    emissive: [f32; 4],
    // rgb = subsurface scattering radius, w = subsurface weight
    sss: [f32; 4],
    // x = clearcoat weight, y = dielectric F0, z = micro rough min, w = micro rough max
    coat: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct LineVertex {
    position: [f32; 3],
    color: [f32; 4],
}

struct GpuModel {
    /// Vertex/index buffers, split so each fits `max_buffer_size`. Empty when
    /// the mesh has no drawable triangles.
    parts: Vec<GpuPart>,
    /// The mesh and pose the vertex buffers hold, so a scene edit that keeps
    /// them (moving, hiding or re-skinning another part) reuses the buffers.
    mesh: Weak<ViewMesh>,
    pose: Option<Weak<Pose>>,
    transform: Mat4,
    /// Photo-mode scenery: receives shadows but casts none.
    backdrop: bool,
    model_bind: wgpu::BindGroup,
    /// Model uniform, rewritten in place when only the transform changes.
    model_buf: wgpu::Buffer,
    materials: Vec<(wgpu::BindGroup, unrealizer_core::ir::material::BlendMode)>,
    /// Wireframe lines, built the first time a frame shows them and dropped
    /// when the pose changes (big maps never pay for them otherwise).
    wire: Option<Vec<(wgpu::Buffer, u32)>>,
}

struct GpuPart {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    sections: Vec<(usize, u32, u32)>,
    /// Source vertex of each GPU vertex when the mesh was split; `None` when
    /// the part holds every vertex in order.
    remap: Option<Vec<u32>>,
}

impl GpuModel {
    /// Whether the vertex buffers hold `mesh` in `pose`.
    fn holds(&self, mesh: &Arc<ViewMesh>, pose: Option<&Arc<Pose>>) -> bool {
        fn same<T>(weak: &Weak<T>, arc: &Arc<T>) -> bool {
            weak.upgrade().is_some_and(|w| Arc::ptr_eq(&w, arc))
        }
        same(&self.mesh, mesh)
            && match (&self.pose, pose) {
                (None, None) => true,
                (Some(w), Some(p)) => same(w, p),
                _ => false,
            }
    }
}

/// CPU side of a [`GpuPart`].
#[derive(Debug, PartialEq)]
struct PartData {
    indices: Vec<u32>,
    sections: Vec<(usize, u32, u32)>,
    remap: Option<Vec<u32>>,
}

struct Targets {
    size: [u32; 2],
    msaa: wgpu::TextureView,
    depth: wgpu::TextureView,
    resolve_texture: wgpu::Texture,
    resolve: wgpu::TextureView,
}

impl Targets {
    fn new(device: &wgpu::Device, size: [u32; 2]) -> Self {
        Self::new_with_format(device, size, COLOR_FORMAT)
    }

    fn new_hdr(device: &wgpu::Device, size: [u32; 2]) -> Self {
        Self::new_with_format(device, size, HDR_COLOR_FORMAT)
    }

    fn new_with_format(device: &wgpu::Device, size: [u32; 2], format: wgpu::TextureFormat) -> Self {
        let make = |label, format, samples, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let attach = wgpu::TextureUsages::RENDER_ATTACHMENT;
        let resolve_texture = make(
            "viewport-color",
            format,
            1,
            attach | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        );
        Targets {
            size,
            msaa: make("viewport-msaa", format, SAMPLES, attach).create_view(&Default::default()),
            depth: make("viewport-depth", DEPTH_FORMAT, SAMPLES, attach)
                .create_view(&Default::default()),
            resolve: resolve_texture.create_view(&Default::default()),
            resolve_texture,
        }
    }
}

/// Largest tile [`ViewportRenderer::capture`] renders in one pass.
pub(crate) const CAPTURE_TILE: u32 = 2048;

/// GPU state for one viewport.
pub struct ViewportRenderer {
    frame_buf: wgpu::Buffer,
    frame_bind: wgpu::BindGroup,
    frame_layout: wgpu::BindGroupLayout,
    shadow_buf: wgpu::Buffer,
    shadow_sampler: wgpu::Sampler,
    /// Full-size maps once a photo capture asked for shadows; 1×1
    /// stand-ins until then.
    shadow_maps: ShadowMaps,
    shadow_pipeline: wgpu::RenderPipeline,
    camera_depth_pipeline: wgpu::RenderPipeline,
    camera_depth_buf: wgpu::Buffer,
    camera_depth_bind: wgpu::BindGroup,
    light_layout: wgpu::BindGroupLayout,
    flat_normal: wgpu::TextureView,
    model_layout: wgpu::BindGroupLayout,
    material_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: wgpu::TextureView,
    mesh_pipeline: wgpu::RenderPipeline,
    translucent_pipeline: wgpu::RenderPipeline,
    additive_pipeline: wgpu::RenderPipeline,
    modulate_pipeline: wgpu::RenderPipeline,
    hdr_mesh_pipeline: wgpu::RenderPipeline,
    hdr_translucent_pipeline: wgpu::RenderPipeline,
    hdr_additive_pipeline: wgpu::RenderPipeline,
    hdr_modulate_pipeline: wgpu::RenderPipeline,
    line_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    models: Vec<GpuModel>,
    grid: Option<(wgpu::Buffer, u32, f32, bool)>,
    bones: Option<(wgpu::Buffer, u32)>,
    /// The bone lines are out of date; rebuilt only when shown.
    bones_stale: bool,
    scene_revision: Option<(u64, u64)>,
    pose_revision: Option<u64>,
    /// Scene and pose revisions the ambient occlusion maps were drawn for.
    /// AO directions are fixed in world space, so the maps only change with
    /// the geometry.
    ao_revision: Option<(u64, u64, u64)>,
    /// Photo mode's floor cast shadow pass, made on first use.
    floor_shadow: Option<crate::floor_shadow::FloorShadowPass>,
    targets: Option<Targets>,
    texture_id: Option<eframe::egui::TextureId>,
    /// What the live viewport texture shows now; an unchanged frame is not
    /// drawn again.
    last_frame: Option<FrameKey>,
    /// Uploaded textures, so a scene edit (moving a part, hiding a model,
    /// changing one material) does not rebuild every texture and mip chain.
    textures: TextureCache,
}

/// GPU copies of [`ViewImage`]s, keyed by the image's `Arc` address and
/// colour space. The `Weak` guards against a freed address being reused.
#[derive(Default)]
struct TextureCache {
    entries: HashMap<(usize, bool), (Weak<ViewImage>, wgpu::TextureView)>,
    /// Keys looked up since the last [`TextureCache::prune`].
    used: Vec<(usize, bool)>,
}

impl TextureCache {
    fn get(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        image: &Arc<ViewImage>,
        srgb: bool,
    ) -> wgpu::TextureView {
        let key = (Arc::as_ptr(image) as usize, srgb);
        self.used.push(key);
        if let Some((weak, view)) = self.entries.get(&key) {
            if weak.upgrade().is_some_and(|live| Arc::ptr_eq(&live, image)) {
                return view.clone();
            }
        }
        let view = upload_image(device, queue, image, srgb);
        self.entries
            .insert(key, (Arc::downgrade(image), view.clone()));
        view
    }

    /// Drop every texture the last scene sync did not use.
    fn prune(&mut self) {
        let used: std::collections::HashSet<_> = self.used.drain(..).collect();
        self.entries.retain(|k, _| used.contains(k));
    }
}

/// Everything a live viewport frame depends on.
#[derive(Clone, PartialEq)]
struct FrameKey {
    scene: (u64, u64, u64),
    camera: OrbitCamera,
    options: RenderOptions,
    size: [u32; 2],
}

impl ViewportRenderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("unrealizer-viewport"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let uniform_entry = |binding, visibility| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let vf = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let depth_entry = |binding, view_dimension| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Depth,
                view_dimension,
                multisampled: false,
            },
            count: None,
        };
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("frame"),
            entries: &[
                uniform_entry(0, vf),
                uniform_entry(1, wgpu::ShaderStages::FRAGMENT),
                depth_entry(2, wgpu::TextureViewDimension::D2),
                depth_entry(3, wgpu::TextureViewDimension::D2Array),
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
            ],
        });
        let light_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("light"),
            entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX)],
        });
        let model_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("model"),
            entries: &[uniform_entry(0, vf)],
        });
        let texture_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("material"),
            entries: &[
                uniform_entry(0, vf),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(3),
                texture_entry(4),
                texture_entry(5),
                texture_entry(6),
                texture_entry(7),
            ],
        });

        let frame_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame"),
            size: std::mem::size_of::<FrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow"),
            size: std::mem::size_of::<ShadowUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let shadow_maps = ShadowMaps::new(device, &light_layout, 1, 1);
        let frame_bind = frame_bind_group(
            device,
            &frame_layout,
            &frame_buf,
            &shadow_buf,
            &shadow_maps,
            &shadow_sampler,
        );

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("base"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let white = upload_image(
            device,
            queue,
            &Arc::new(ViewImage {
                name: "white".into(),
                width: 1,
                height: 1,
                pixels: vec![255; 4],
            }),
            true,
        );
        let flat_normal = upload_image(
            device,
            queue,
            &Arc::new(ViewImage {
                name: "flat-normal".into(),
                width: 1,
                height: 1,
                pixels: vec![128, 128, 255, 255],
            }),
            false,
        );

        let mesh_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh"),
            bind_group_layouts: &[
                Some(&frame_layout),
                Some(&model_layout),
                Some(&material_layout),
            ],
            ..Default::default()
        });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("line"),
            bind_group_layouts: &[Some(&frame_layout)],
            ..Default::default()
        });

        let multisample = wgpu::MultisampleState {
            count: SAMPLES,
            ..Default::default()
        };
        let color_target = [Some(wgpu::ColorTargetState {
            format: COLOR_FORMAT,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let depth = |write: bool, compare| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(write),
            depth_compare: Some(compare),
            stencil: Default::default(),
            bias: Default::default(),
        };
        // Push filled triangles back a little so wireframe and grid lines
        // drawn on the surface win the depth test (lines can't take a bias).
        let surface_depth = wgpu::DepthStencilState {
            bias: wgpu::DepthBiasState {
                constant: 2,
                slope_scale: 1.5,
                clamp: 0.0,
            },
            ..depth(true, wgpu::CompareFunction::Less)
        };

        let make_mesh_pipeline = |label, format, blend: wgpu::BlendState, depth_state| {
            let target = [Some(wgpu::ColorTargetState {
                format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })];
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&mesh_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_mesh"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<MeshVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(depth_state),
                multisample,
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_mesh"),
                    compilation_options: Default::default(),
                    targets: &target,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let additive_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let modulate_blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Dst,
                dst_factor: wgpu::BlendFactor::Src,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let alpha_depth = wgpu::DepthStencilState {
            bias: surface_depth.bias,
            ..depth(false, wgpu::CompareFunction::LessEqual)
        };
        let mesh_pipeline = make_mesh_pipeline(
            "mesh",
            COLOR_FORMAT,
            wgpu::BlendState::ALPHA_BLENDING,
            surface_depth.clone(),
        );
        let translucent_pipeline = make_mesh_pipeline(
            "mesh-translucent",
            COLOR_FORMAT,
            wgpu::BlendState::ALPHA_BLENDING,
            alpha_depth.clone(),
        );
        let additive_pipeline = make_mesh_pipeline(
            "mesh-additive",
            COLOR_FORMAT,
            additive_blend,
            alpha_depth.clone(),
        );
        let modulate_pipeline = make_mesh_pipeline(
            "mesh-modulate",
            COLOR_FORMAT,
            modulate_blend,
            alpha_depth.clone(),
        );
        let hdr_mesh_pipeline = make_mesh_pipeline(
            "hdr-mesh",
            HDR_COLOR_FORMAT,
            wgpu::BlendState::ALPHA_BLENDING,
            surface_depth,
        );
        let hdr_translucent_pipeline = make_mesh_pipeline(
            "hdr-mesh-translucent",
            HDR_COLOR_FORMAT,
            wgpu::BlendState::ALPHA_BLENDING,
            alpha_depth.clone(),
        );
        let hdr_additive_pipeline = make_mesh_pipeline(
            "hdr-mesh-additive",
            HDR_COLOR_FORMAT,
            additive_blend,
            alpha_depth.clone(),
        );
        let hdr_modulate_pipeline = make_mesh_pipeline(
            "hdr-mesh-modulate",
            HDR_COLOR_FORMAT,
            modulate_blend,
            alpha_depth,
        );
        let _ = &color_target;

        let shadow_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("unrealizer-shadow"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shadow.wgsl").into()),
        });
        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow"),
            bind_group_layouts: &[
                Some(&light_layout),
                Some(&model_layout),
                Some(&material_layout),
            ],
            ..Default::default()
        });
        let make_depth_pipeline = |label, bias| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&shadow_layout),
                vertex: wgpu::VertexState {
                    module: &shadow_shader,
                    entry_point: Some("vs_shadow"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<MeshVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(true),
                    depth_compare: Some(wgpu::CompareFunction::Less),
                    stencil: Default::default(),
                    bias,
                }),
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &shadow_shader,
                    entry_point: Some("fs_shadow"),
                    compilation_options: Default::default(),
                    targets: &[],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let shadow_pipeline = make_depth_pipeline(
            "shadow",
            wgpu::DepthBiasState {
                constant: 2,
                slope_scale: 2.0,
                clamp: 0.0,
            },
        );
        let camera_depth_pipeline = make_depth_pipeline("camera-depth", Default::default());
        let camera_depth_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera-depth"),
            size: std::mem::size_of::<LightUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let camera_depth_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("camera-depth"),
            layout: &light_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: camera_depth_buf.as_entire_binding(),
            }],
        });

        let line_pipeline_with = |label, depth_state| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&line_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_line"),
                    compilation_options: Default::default(),
                    buffers: &[Some(wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<LineVertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4],
                    })],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::LineList,
                    ..Default::default()
                },
                depth_stencil: Some(depth_state),
                multisample,
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_line"),
                    compilation_options: Default::default(),
                    targets: &color_target,
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let line_pipeline =
            line_pipeline_with("line", depth(false, wgpu::CompareFunction::LessEqual));
        let overlay_pipeline =
            line_pipeline_with("overlay", depth(false, wgpu::CompareFunction::Always));

        ViewportRenderer {
            frame_buf,
            frame_bind,
            frame_layout,
            shadow_buf,
            shadow_sampler,
            shadow_maps,
            shadow_pipeline,
            camera_depth_pipeline,
            camera_depth_buf,
            camera_depth_bind,
            light_layout,
            flat_normal,
            model_layout,
            material_layout,
            sampler,
            white,
            mesh_pipeline,
            translucent_pipeline,
            additive_pipeline,
            modulate_pipeline,
            hdr_mesh_pipeline,
            hdr_translucent_pipeline,
            hdr_additive_pipeline,
            hdr_modulate_pipeline,
            line_pipeline,
            overlay_pipeline,
            models: Vec::new(),
            grid: None,
            bones: None,
            bones_stale: true,
            scene_revision: None,
            pose_revision: None,
            ao_revision: None,
            floor_shadow: None,
            targets: None,
            texture_id: None,
            last_frame: None,
            textures: TextureCache::default(),
        }
    }

    /// How shadowed photo mode's painted floor is at each pixel of a `size`
    /// image seen through `view_proj`: the number of the 3×3 key shadow map
    /// taps around the floor point that are blocked (0 lit ..= 9), row-major.
    /// Reads the key shadow map of the last capture that returned `key`.
    #[allow(clippy::too_many_arguments)]
    pub fn floor_shadow(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key: &KeyShadow,
        view_proj: Mat4,
        floor_z: f32,
        bias: f32,
        size: [u32; 2],
    ) -> Vec<u8> {
        let pass = self
            .floor_shadow
            .get_or_insert_with(|| crate::floor_shadow::FloorShadowPass::new(device));
        pass.counts(
            device,
            queue,
            &self.shadow_maps.key_view,
            key.view_proj,
            key.res,
            view_proj,
            floor_z,
            bias,
            size,
        )
    }

    fn sync_scene(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, scene: &Scene) {
        let revision = (scene.id(), scene.revision());
        if self.scene_revision == Some(revision) {
            if self.pose_revision != Some(scene.pose_revision()) {
                self.pose_revision = Some(scene.pose_revision());
                self.update_poses(queue, scene);
            }
            return;
        }
        self.scene_revision = Some(revision);
        self.pose_revision = Some(scene.pose_revision());
        let mut textures = std::mem::take(&mut self.textures);
        // Buffers of the models drawn so far, for reuse by any model that
        // still shows the same mesh in the same pose.
        let started = std::time::Instant::now();
        let mut reused = 0usize;
        let mut old: Vec<Option<GpuModel>> = std::mem::take(&mut self.models)
            .into_iter()
            .map(Some)
            .collect();
        self.models = scene
            .models()
            .iter()
            .filter(|m| m.visible)
            .map(|m| {
                let reuse = old
                    .iter_mut()
                    .find_map(|slot| slot.take_if(|g| g.holds(&m.mesh, m.pose.as_ref())));
                reused += reuse.is_some() as usize;
                let mut gpu = self.upload_model(
                    device,
                    queue,
                    &mut textures,
                    &m.mesh,
                    m.transform,
                    m.pose.as_ref(),
                    reuse,
                );
                gpu.backdrop = m.backdrop;
                gpu
            })
            .collect();
        textures.prune();
        self.textures = textures;
        self.bones_stale = true;
        tracing::debug!(
            "scene sync: {} models ({reused} kept on the GPU) in {:?}",
            self.models.len(),
            started.elapsed()
        );
    }

    fn ensure_grid(&mut self, device: &wgpu::Device, scene: &Scene, light_bg: bool) {
        let extent = scene
            .bounds()
            .map(|(lo, hi)| (hi - lo).truncate().length().max(hi.z - lo.z))
            .unwrap_or(500.0);
        let spacing = grid_spacing(extent);
        let needs_rebuild = match &self.grid {
            Some((_, _, prev_spacing, prev_light)) => {
                *prev_spacing != spacing || *prev_light != light_bg
            }
            None => true,
        };
        if needs_rebuild {
            let grid = grid_vertices(spacing, light_bg);
            self.grid = Some((
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("grid"),
                    contents: bytemuck::cast_slice(&grid),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
                grid.len() as u32,
                spacing,
                light_bg,
            ));
        }
    }

    /// Build the wireframe and bone lines a frame with `options` shows, if
    /// they are missing or out of date.
    fn ensure_overlays(&mut self, device: &wgpu::Device, scene: &Scene, options: &RenderOptions) {
        if options.mode.draws_wire() {
            let visible = scene.models().iter().filter(|m| m.visible);
            for (gpu, m) in self.models.iter_mut().zip(visible) {
                if gpu.wire.is_none() {
                    gpu.wire = Some(line_buffers(
                        device,
                        &wire_vertices(&m.mesh, m.transform, m.pose.as_deref()),
                    ));
                }
            }
        }
        if options.show_bones && self.bones_stale {
            self.rebuild_bones(device, scene);
            self.bones_stale = false;
        }
    }

    fn rebuild_bones(&mut self, device: &wgpu::Device, scene: &Scene) {
        let mut bone_lines = Vec::new();
        for m in scene.models().iter().filter(|m| m.visible) {
            bone_lines.extend(bone_line_vertices(&m.mesh, m.transform, m.pose.as_deref()));
        }
        self.bones = (!bone_lines.is_empty()).then(|| {
            (
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("bones"),
                    contents: bytemuck::cast_slice(&bone_lines),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
                bone_lines.len() as u32,
            )
        });
    }

    /// Animation frame: rewrite vertex data in place, rebuild line overlays.
    /// Only models whose pose or transform changed are touched (a movie moves
    /// a few actors through a large static map).
    fn update_poses(&mut self, queue: &wgpu::Queue, scene: &Scene) {
        let visible = scene.models().iter().filter(|m| m.visible);
        for (gpu, m) in self.models.iter_mut().zip(visible) {
            let same_pose = match (&gpu.pose, &m.pose) {
                (None, None) => true,
                (Some(w), Some(p)) => w.upgrade().is_some_and(|w| Arc::ptr_eq(&w, p)),
                _ => false,
            };
            if gpu.transform != m.transform {
                let model_uniform = ModelUniform {
                    model: m.transform.to_cols_array(),
                    normal_matrix: m.transform.inverse().transpose().to_cols_array(),
                };
                queue.write_buffer(&gpu.model_buf, 0, bytemuck::bytes_of(&model_uniform));
                gpu.transform = m.transform;
                // The wireframe is in world space.
                gpu.wire = None;
            }
            if same_pose {
                continue;
            }
            let vertices = mesh_vertices(&m.mesh, m.pose.as_deref());
            for part in &gpu.parts {
                match &part.remap {
                    None => queue.write_buffer(&part.vertices, 0, bytemuck::cast_slice(&vertices)),
                    Some(remap) => {
                        let picked: Vec<MeshVertex> =
                            remap.iter().map(|&i| vertices[i as usize]).collect();
                        queue.write_buffer(&part.vertices, 0, bytemuck::cast_slice(&picked));
                    }
                }
            }
            gpu.pose = m.pose.as_ref().map(Arc::downgrade);
            gpu.wire = None;
        }
        self.bones_stale = true;
    }

    /// Upload `mesh` (or take `reuse`'s vertex and index buffers, which hold
    /// the same mesh and pose) with fresh transform and material bindings.
    /// Materials are always rebuilt: an edit changes them in place.
    #[allow(clippy::too_many_arguments)]
    fn upload_model(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &mut TextureCache,
        mesh_arc: &Arc<ViewMesh>,
        transform: Mat4,
        pose_arc: Option<&Arc<Pose>>,
        reuse: Option<GpuModel>,
    ) -> GpuModel {
        let mesh: &ViewMesh = mesh_arc;
        let (parts, wire) = match reuse {
            Some(old) => {
                // The wireframe is in world space.
                let wire = old.wire.filter(|_| old.transform == transform);
                (old.parts, wire)
            }
            None => (
                self.upload_geometry(device, mesh, pose_arc.map(|p| &**p)),
                None,
            ),
        };

        let model_uniform = ModelUniform {
            model: transform.to_cols_array(),
            normal_matrix: transform.inverse().transpose().to_cols_array(),
        };
        let model_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("model"),
            contents: bytemuck::bytes_of(&model_uniform),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let model_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("model"),
            layout: &self.model_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: model_buf.as_entire_binding(),
            }],
        });

        let materials = mesh
            .materials
            .iter()
            .map(|m| {
                let view = m
                    .texture
                    .as_ref()
                    .map(|img| textures.get(device, queue, img, true));
                let normal_view = m
                    .normal_map
                    .as_ref()
                    .map(|img| textures.get(device, queue, img, false));
                let metal_rough_view = m
                    .surface
                    .metal_rough_map
                    .as_ref()
                    .map(|img| textures.get(device, queue, img, false));
                let emissive_view = m
                    .surface
                    .emissive_map
                    .as_ref()
                    .map(|img| textures.get(device, queue, img, true));
                let reflection_view = m
                    .surface
                    .reflection
                    .as_ref()
                    .map(|img| textures.get(device, queue, img, true));
                let reflection_mask_view = m
                    .surface
                    .reflection_mask
                    .as_ref()
                    .map(|img| textures.get(device, queue, img, false));
                let has_reflection = reflection_view.is_some() && reflection_mask_view.is_some();
                let [er, eg, eb] = m.surface.emissive;
                let blend_code = match m.blend_mode {
                    unrealizer_core::ir::material::BlendMode::Opaque => 0.0,
                    unrealizer_core::ir::material::BlendMode::Masked => 1.0,
                    unrealizer_core::ir::material::BlendMode::Translucent => 2.0,
                    unrealizer_core::ir::material::BlendMode::Additive => 3.0,
                    unrealizer_core::ir::material::BlendMode::Modulate => 4.0,
                };
                let profile =
                    crate::photo::cinematic::classify_material_for_game(m, mesh.game, &mesh.source);
                let uniform = MaterialUniform {
                    base_color: m.base_color,
                    flags: [
                        view.is_some() as u32 as f32,
                        (m.masked
                            || m.blend_mode == unrealizer_core::ir::material::BlendMode::Masked)
                            as u32 as f32,
                        m.one_sided as u32 as f32,
                        normal_view.is_some() as u32 as f32,
                    ],
                    params: [
                        blend_code,
                        if m.unlit { 1.0 } else { 0.0 },
                        m.alpha_cutoff,
                        metal_rough_view.is_some() as u32 as f32,
                    ],
                    pbr: [
                        m.surface.roughness,
                        m.surface.metallic,
                        has_reflection as u32 as f32,
                        profile.class.as_code(),
                    ],
                    emissive: [er, eg, eb, profile.coat_roughness],
                    sss: [
                        profile.sss_radius[0],
                        profile.sss_radius[1],
                        profile.sss_radius[2],
                        profile.sss_weight,
                    ],
                    coat: [
                        profile.coat_weight,
                        profile.ior_f0,
                        profile.micro_rough_min,
                        profile.micro_rough_max,
                    ],
                };
                let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("material"),
                    contents: bytemuck::bytes_of(&uniform),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("material"),
                    layout: &self.material_layout,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: buf.as_entire_binding(),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(
                                view.as_ref().unwrap_or(&self.white),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 3,
                            resource: wgpu::BindingResource::TextureView(
                                normal_view.as_ref().unwrap_or(&self.flat_normal),
                            ),
                        },
                        // White stand-ins leave the factors as they are.
                        wgpu::BindGroupEntry {
                            binding: 4,
                            resource: wgpu::BindingResource::TextureView(
                                metal_rough_view.as_ref().unwrap_or(&self.white),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 5,
                            resource: wgpu::BindingResource::TextureView(
                                emissive_view.as_ref().unwrap_or(&self.white),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 6,
                            resource: wgpu::BindingResource::TextureView(
                                reflection_view.as_ref().unwrap_or(&self.white),
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 7,
                            resource: wgpu::BindingResource::TextureView(
                                reflection_mask_view.as_ref().unwrap_or(&self.white),
                            ),
                        },
                    ],
                });
                (bind, m.blend_mode)
            })
            .collect();

        GpuModel {
            parts,
            mesh: Arc::downgrade(mesh_arc),
            pose: pose_arc.map(Arc::downgrade),
            transform,
            backdrop: false,
            model_bind,
            model_buf,
            materials,
            wire,
        }
    }

    /// Vertex and index buffers for `mesh` in `pose`.
    fn upload_geometry(
        &self,
        device: &wgpu::Device,
        mesh: &ViewMesh,
        pose: Option<&Pose>,
    ) -> Vec<GpuPart> {
        let vertices = mesh_vertices(mesh, pose);
        let vertex_count = vertices.len() as u32;
        // Drop out-of-range triangles rather than fault on a bad reader.
        let mut indices = Vec::with_capacity(mesh.indices.len());
        let mut sections = Vec::new();
        for s in &mesh.sections {
            let start = indices.len() as u32;
            let end = (s.first_index + s.index_count).min(mesh.indices.len() as u32);
            for tri in mesh.indices[s.first_index.min(end) as usize..end as usize]
                .as_chunks::<3>()
                .0
            {
                if tri.iter().all(|&i| i < vertex_count) {
                    indices.extend_from_slice(tri);
                }
            }
            sections.push((s.material, start, indices.len() as u32 - start));
        }
        split_parts(
            vertices.len(),
            indices,
            sections,
            device.limits().max_buffer_size,
        )
        .into_iter()
        .map(|part| {
            let picked: Vec<MeshVertex>;
            let part_vertices = match &part.remap {
                None => &vertices,
                Some(remap) => {
                    picked = remap.iter().map(|&i| vertices[i as usize]).collect();
                    &picked
                }
            };
            GpuPart {
                vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("vertices"),
                    contents: bytemuck::cast_slice(part_vertices),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                }),
                indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("indices"),
                    contents: bytemuck::cast_slice(&part.indices),
                    usage: wgpu::BufferUsages::INDEX,
                }),
                sections: part.sections,
                remap: part.remap,
            }
        })
        .collect()
    }

    fn ensure_targets(&mut self, device: &wgpu::Device, size: [u32; 2]) -> bool {
        if self.targets.as_ref().is_some_and(|t| t.size == size) {
            return false;
        }
        self.targets = Some(Targets::new(device, size));
        true
    }

    /// Render the scene and return the egui texture showing it.
    pub fn render(
        &mut self,
        state: &egui_wgpu::RenderState,
        scene: &Scene,
        camera: &OrbitCamera,
        options: &RenderOptions,
        size: [u32; 2],
    ) -> eframe::egui::TextureId {
        let device = &state.device;
        let queue = &state.queue;
        let size = [size[0].clamp(1, 8192), size[1].clamp(1, 8192)];
        self.sync_scene(device, queue, scene);
        self.ensure_grid(device, scene, is_light_background(options.background));
        self.ensure_overlays(device, scene, options);
        let resized = self.ensure_targets(device, size);

        // egui repaints on every mouse move over any panel; only draw the 3D
        // view again when something it shows has changed.
        let key = FrameKey {
            scene: (scene.id(), scene.revision(), scene.pose_revision()),
            camera: *camera,
            options: *options,
            size,
        };
        if resized || self.texture_id.is_none() || self.last_frame.as_ref() != Some(&key) {
            let aspect = size[0] as f32 / size[1] as f32;
            let targets = self.targets.as_ref().expect("targets created above");
            self.encode(
                device,
                queue,
                camera,
                camera.view_proj(aspect),
                options,
                targets,
                1.0,
                false,
            );
            self.last_frame = Some(key);
        }
        let targets = self.targets.as_ref().expect("targets created above");

        let mut renderer = state.renderer.write();
        match self.texture_id {
            Some(id) if resized => renderer.update_egui_texture_from_wgpu_texture(
                device,
                &targets.resolve,
                wgpu::FilterMode::Linear,
                id,
            ),
            Some(_) => {}
            None => {
                self.texture_id = Some(renderer.register_native_texture(
                    device,
                    &targets.resolve,
                    wgpu::FilterMode::Linear,
                ))
            }
        }
        self.texture_id.expect("registered above")
    }

    /// Draw the scene into `targets` (the scene must already be synced).
    /// `clear_alpha` 0 leaves the background transparent, premultiplied.
    #[allow(clippy::too_many_arguments)]
    fn encode(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        camera: &OrbitCamera,
        view_proj: Mat4,
        options: &RenderOptions,
        targets: &Targets,
        clear_alpha: f64,
        hdr: bool,
    ) {
        let eye = camera.eye();
        let rig = &options.lighting;
        let light = key_direction(camera, rig);
        let fill = relative_light_direction(camera, rig.fill_yaw, rig.fill_height);
        let back = relative_light_direction(camera, rig.rim_yaw, rig.rim_height);
        let [kr, kg, kb] = rig.key_color;
        let mut pflags = 0u32;
        if options.filmic {
            pflags |= 1;
        }
        if rig.back_light {
            pflags |= 2;
        }
        if hdr || options.hdr {
            pflags |= 4;
        }
        if rig.three_point {
            pflags |= 8;
        }
        if options.use_reflection_mask_for_coat && options.cinematic_materials {
            pflags |= 16;
        }
        let studio = if options.cinematic_materials {
            [
                options.procedural_roughness.clamp(0.0, 1.0),
                options.meters_per_unit.max(0.001),
                options.sss_scale.max(0.0),
                options.coat_scale.max(0.0),
            ]
        } else {
            [0.0, options.meters_per_unit.max(0.001), 0.0, 0.0]
        };
        let frame = FrameUniform {
            view_proj: view_proj.to_cols_array(),
            light_dir: [light.x, light.y, light.z, options.mode.shader_mode()],
            eye: [eye.x, eye.y, eye.z, pflags as f32],
            key: [kr, kg, kb, rig.specular],
            sky: [rig.sky[0], rig.sky[1], rig.sky[2], rig.toon_bands],
            ground: [rig.ground[0], rig.ground[1], rig.ground[2], rig.headlight],
            rim: [
                rig.rim[0],
                rig.rim[1],
                rig.rim[2],
                options.exposure.clamp(0.25, 3.0),
            ],
            fill_dir: [fill.x, fill.y, fill.z, rig.key_softness],
            fill_col: [
                rig.fill_color[0],
                rig.fill_color[1],
                rig.fill_color[2],
                0.35,
            ],
            back_dir: [back.x, back.y, back.z, (rig.specular / 0.3).max(0.5)],
            studio,
        };
        queue.write_buffer(&self.frame_buf, 0, bytemuck::bytes_of(&frame));
        if !options.shadows {
            queue.write_buffer(
                &self.shadow_buf,
                0,
                bytemuck::bytes_of(&ShadowUniform::zeroed()),
            );
        }

        let (mesh_pipe, trans_pipe, add_pipe, mod_pipe) = if hdr {
            (
                &self.hdr_mesh_pipeline,
                &self.hdr_translucent_pipeline,
                &self.hdr_additive_pipeline,
                &self.hdr_modulate_pipeline,
            )
        } else {
            (
                &self.mesh_pipeline,
                &self.translucent_pipeline,
                &self.additive_pipeline,
                &self.modulate_pipeline,
            )
        };

        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let bg = options.background;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("viewport"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &targets.msaa,
                    depth_slice: None,
                    resolve_target: Some(&targets.resolve),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: bg[0] as f64 * clear_alpha,
                            g: bg[1] as f64 * clear_alpha,
                            b: bg[2] as f64 * clear_alpha,
                            a: clear_alpha,
                        }),
                        store: wgpu::StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &targets.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_bind_group(0, &self.frame_bind, &[]);

            if options.mode.draws_surface() {
                use unrealizer_core::ir::material::BlendMode;

                // Pass 1: opaque and alpha-tested (masked) surfaces write depth.
                pass.set_pipeline(mesh_pipe);
                for (m, p) in self
                    .models
                    .iter()
                    .flat_map(|m| m.parts.iter().map(move |p| (m, p)))
                {
                    pass.set_bind_group(1, &m.model_bind, &[]);
                    pass.set_vertex_buffer(0, p.vertices.slice(..));
                    pass.set_index_buffer(p.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for &(material, start, count) in &p.sections {
                        if count == 0 {
                            continue;
                        }
                        if let Some((bind, mode)) =
                            m.materials.get(material).or(m.materials.first())
                        {
                            if matches!(mode, BlendMode::Opaque | BlendMode::Masked) {
                                pass.set_bind_group(2, bind, &[]);
                                pass.draw_indexed(start..start + count, 0, 0..1);
                            }
                        }
                    }
                }

                // Pass 2: blended (translucent / additive / modulate) surfaces without depth writes.
                for (pipeline, target_mode) in [
                    (trans_pipe, BlendMode::Translucent),
                    (add_pipe, BlendMode::Additive),
                    (mod_pipe, BlendMode::Modulate),
                ] {
                    let mut bound_pipeline = false;
                    for (m, p) in self
                        .models
                        .iter()
                        .flat_map(|m| m.parts.iter().map(move |p| (m, p)))
                    {
                        let has_match = p.sections.iter().any(|&(mat, _, count)| {
                            count > 0
                                && m.materials
                                    .get(mat)
                                    .or(m.materials.first())
                                    .is_some_and(|(_, mode)| *mode == target_mode)
                        });
                        if !has_match {
                            continue;
                        }
                        if !bound_pipeline {
                            pass.set_pipeline(pipeline);
                            bound_pipeline = true;
                        }
                        pass.set_bind_group(1, &m.model_bind, &[]);
                        pass.set_vertex_buffer(0, p.vertices.slice(..));
                        pass.set_index_buffer(p.indices.slice(..), wgpu::IndexFormat::Uint32);
                        for &(material, start, count) in &p.sections {
                            if count == 0 {
                                continue;
                            }
                            if let Some((bind, mode)) =
                                m.materials.get(material).or(m.materials.first())
                            {
                                if *mode == target_mode {
                                    pass.set_bind_group(2, bind, &[]);
                                    pass.draw_indexed(start..start + count, 0, 0..1);
                                }
                            }
                        }
                    }
                }
            }
            if !hdr && options.show_grid {
                if let Some((buf, count, _, _)) = &self.grid {
                    pass.set_pipeline(&self.line_pipeline);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..*count, 0..1);
                }
            }
            if !hdr && options.mode.draws_wire() {
                pass.set_pipeline(&self.line_pipeline);
                for m in &self.models {
                    for (buf, count) in m.wire.iter().flatten() {
                        pass.set_vertex_buffer(0, buf.slice(..));
                        pass.draw(0..*count, 0..1);
                    }
                }
            }
            if !hdr && options.show_bones {
                if let Some((buf, count)) = &self.bones {
                    pass.set_pipeline(&self.overlay_pipeline);
                    pass.set_vertex_buffer(0, buf.slice(..));
                    pass.draw(0..*count, 0..1);
                }
            }
        }
        queue.submit([encoder.finish()]);
    }

    /// Render the scene at any size into premultiplied RGBA8 (transparent
    /// background), in tiles so large shots fit in GPU limits and memory.
    /// With `options.shadows` the key light's shadow map comes back too,
    /// so photo mode can cast the shadow onto its painted floor.
    pub fn capture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        camera: &OrbitCamera,
        options: &RenderOptions,
        size: [u32; 2],
    ) -> Capture {
        self.capture_with_alpha(device, queue, scene, camera, options, size, 0.0)
    }

    /// Render the scene into RGBA8 tiles with an explicit backdrop `clear_alpha`
    /// (`0.0` transparent premultiplied, `1.0` opaque backdrop).
    #[allow(clippy::too_many_arguments)]
    pub fn capture_with_alpha(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        camera: &OrbitCamera,
        options: &RenderOptions,
        size: [u32; 2],
        clear_alpha: f64,
    ) -> Capture {
        let size = [size[0].max(1), size[1].max(1)];
        self.sync_scene(device, queue, scene);
        self.ensure_grid(device, scene, is_light_background(options.background));
        self.ensure_overlays(device, scene, options);
        let key_shadow = if options.shadows && options.mode.draws_surface() {
            self.render_shadows(device, queue, scene, camera, options)
        } else {
            None
        };
        let mut options = *options;
        options.shadows = key_shadow.is_some();
        let options = &options;
        let full = camera.view_proj(size[0] as f32 / size[1] as f32);
        let tile = CAPTURE_TILE.min(device.limits().max_texture_dimension_2d);
        let mut out = vec![0u8; size[0] as usize * size[1] as usize * 4];
        let mut targets: Option<Targets> = None;
        for ty in (0..size[1]).step_by(tile as usize) {
            for tx in (0..size[0]).step_by(tile as usize) {
                let tw = tile.min(size[0] - tx);
                let th = tile.min(size[1] - ty);
                if targets.as_ref().map(|t| t.size) != Some([tw, th]) {
                    targets = Some(Targets::new(device, [tw, th]));
                }
                let t = targets.as_ref().expect("created above");
                let view_proj = tile_projection(size, [tx, ty, tw, th]) * full;
                self.encode(
                    device,
                    queue,
                    camera,
                    view_proj,
                    options,
                    t,
                    clear_alpha,
                    false,
                );
                let pixels = read_texture(device, queue, &t.resolve_texture, [tw, th]);
                for row in 0..th as usize {
                    let src = row * tw as usize * 4;
                    let dst = ((ty as usize + row) * size[0] as usize + tx as usize) * 4;
                    out[dst..dst + tw as usize * 4]
                        .copy_from_slice(&pixels[src..src + tw as usize * 4]);
                }
            }
        }
        Capture {
            pixels: out,
            key_shadow,
        }
    }

    /// Render the scene in linear `Rgba16Float` HDR at `size` (`[w * ss, h * ss]`)
    /// plus an optional single-sample camera `Depth32Float` map at `depth_size`.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_hdr(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        camera: &OrbitCamera,
        options: &RenderOptions,
        size: [u32; 2],
        depth_size: Option<[u32; 2]>,
    ) -> HdrCapture {
        let size = [size[0].max(1), size[1].max(1)];
        self.sync_scene(device, queue, scene);
        self.ensure_grid(device, scene, is_light_background(options.background));
        self.ensure_overlays(device, scene, options);
        let key_shadow = if options.shadows && options.mode.draws_surface() {
            self.render_shadows(device, queue, scene, camera, options)
        } else {
            None
        };
        let mut options = *options;
        options.shadows = key_shadow.is_some();
        options.hdr = true;
        let options = &options;
        let full = camera.view_proj(size[0] as f32 / size[1] as f32);
        let tile = CAPTURE_TILE.min(device.limits().max_texture_dimension_2d);
        let mut out = vec![[0f32; 4]; size[0] as usize * size[1] as usize];
        let mut targets: Option<Targets> = None;
        for ty in (0..size[1]).step_by(tile as usize) {
            for tx in (0..size[0]).step_by(tile as usize) {
                let tw = tile.min(size[0] - tx);
                let th = tile.min(size[1] - ty);
                if targets.as_ref().map(|t| t.size) != Some([tw, th]) {
                    targets = Some(Targets::new_hdr(device, [tw, th]));
                }
                let t = targets.as_ref().expect("created above");
                let view_proj = tile_projection(size, [tx, ty, tw, th]) * full;
                self.encode(device, queue, camera, view_proj, options, t, 0.0, true);
                let pixels = read_texture_hdr(device, queue, &t.resolve_texture, [tw, th]);
                for row in 0..th as usize {
                    let src = row * tw as usize;
                    let dst = (ty as usize + row) * size[0] as usize + tx as usize;
                    out[dst..dst + tw as usize].copy_from_slice(&pixels[src..src + tw as usize]);
                }
            }
        }
        let depth = depth_size.map(|dsize| self.capture_camera_depth(device, queue, camera, dsize));
        HdrCapture {
            pixels: out,
            depth,
            key_shadow,
        }
    }

    fn capture_camera_depth(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        camera: &OrbitCamera,
        size: [u32; 2],
    ) -> Vec<f32> {
        let size = [size[0].max(1), size[1].max(1)];
        let full = camera.view_proj(size[0] as f32 / size[1] as f32);
        let tile = CAPTURE_TILE.min(device.limits().max_texture_dimension_2d);
        let mut out = vec![1.0f32; size[0] as usize * size[1] as usize];
        let mut depth_tex: Option<(u32, u32, wgpu::Texture, wgpu::TextureView)> = None;

        for ty in (0..size[1]).step_by(tile as usize) {
            for tx in (0..size[0]).step_by(tile as usize) {
                let tw = tile.min(size[0] - tx);
                let th = tile.min(size[1] - ty);
                if depth_tex.as_ref().map(|t| (t.0, t.1)) != Some((tw, th)) {
                    let tex = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("camera-depth"),
                        size: wgpu::Extent3d {
                            width: tw,
                            height: th,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: DEPTH_FORMAT,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    });
                    let view = tex.create_view(&Default::default());
                    depth_tex = Some((tw, th, tex, view));
                }
                let (_, _, tex, view) = depth_tex.as_ref().expect("created above");
                let view_proj = tile_projection(size, [tx, ty, tw, th]) * full;
                queue.write_buffer(
                    &self.camera_depth_buf,
                    0,
                    bytemuck::bytes_of(&LightUniform {
                        view_proj: view_proj.to_cols_array(),
                    }),
                );
                let mut encoder = device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("camera-depth"),
                        color_attachments: &[],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        ..Default::default()
                    });
                    pass.set_pipeline(&self.camera_depth_pipeline);
                    pass.set_bind_group(0, &self.camera_depth_bind, &[]);
                    self.draw_casters(&mut pass, true);
                }
                queue.submit([encoder.finish()]);
                let tile_depth = read_depth_rect(device, queue, tex, [tw, th]);
                for row in 0..th as usize {
                    let src = row * tw as usize;
                    let dst = (ty as usize + row) * size[0] as usize + tx as usize;
                    out[dst..dst + tw as usize]
                        .copy_from_slice(&tile_depth[src..src + tw as usize]);
                }
            }
        }
        out
    }

    /// Full-size shadow maps, created on the first photo capture that
    /// wants them.
    fn ensure_shadow_maps(&mut self, device: &wgpu::Device) {
        if self.shadow_maps.key_res == KEY_SHADOW_RES {
            return;
        }
        self.shadow_maps = ShadowMaps::new(device, &self.light_layout, KEY_SHADOW_RES, AO_RES);
        self.ao_revision = None;
        self.frame_bind = frame_bind_group(
            device,
            &self.frame_layout,
            &self.frame_buf,
            &self.shadow_buf,
            &self.shadow_maps,
            &self.shadow_sampler,
        );
    }

    /// Draw the subject into the key shadow map and the AO maps, fill the
    /// shadow uniform, and read the key map back.
    fn render_shadows(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &Scene,
        camera: &OrbitCamera,
        options: &RenderOptions,
    ) -> Option<KeyShadow> {
        let (lo, hi) = scene.bounds()?;
        self.ensure_shadow_maps(device);
        let center = (lo + hi) * 0.5;
        // Posed limbs can leave the bind-pose box; keep a margin.
        let radius = ((hi - lo).length() * 0.5 * 1.25).max(1.0);
        let key = key_direction(camera, &options.lighting);
        // The key map also covers the floor around the subject, where its
        // shadow lands.
        let key_vp = light_view_proj(key, center, radius * 2.0);
        let ao_dirs = ao_directions();
        let ao_vp: Vec<Mat4> = ao_dirs
            .iter()
            .map(|d| light_view_proj(*d, center, radius))
            .collect();

        let mut uniform = ShadowUniform::zeroed();
        uniform.key_view_proj = key_vp.to_cols_array();
        for (i, (vp, d)) in ao_vp.iter().zip(&ao_dirs).enumerate() {
            uniform.ao_view_proj[i] = vp.to_cols_array();
            uniform.ao_dir[i] = [d.x, d.y, d.z, 0.0];
        }
        let key_texel = radius * 4.0 / KEY_SHADOW_RES as f32;
        let ao_texel = radius * 2.0 / AO_RES as f32;
        uniform.params = [1.0, AO_DIRS as f32, key_texel * 1.5, ao_texel * 2.0];
        uniform.params2 = [
            1.0 / KEY_SHADOW_RES as f32,
            1.0,
            options.lighting.shadow_softness.max(1.0),
            0.0,
        ];
        queue.write_buffer(&self.shadow_buf, 0, bytemuck::bytes_of(&uniform));

        // The AO maps only depend on the geometry (and its bounds), so they
        // are kept while the scene and pose stay the same.
        let ao_revision = (scene.id(), scene.revision(), scene.pose_revision());
        let ao_passes = if self.ao_revision == Some(ao_revision) {
            0
        } else {
            AO_DIRS
        };
        self.ao_revision = Some(ao_revision);
        let views = std::iter::once((&self.shadow_maps.key_view, key_vp)).chain(
            self.shadow_maps
                .ao_layers
                .iter()
                .zip(ao_vp.iter().copied())
                .take(ao_passes),
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        for (i, (target, vp)) in views.enumerate() {
            queue.write_buffer(
                &self.shadow_maps.light_bufs[i],
                0,
                bytemuck::bytes_of(&LightUniform {
                    view_proj: vp.to_cols_array(),
                }),
            );
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: target,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(&self.shadow_pipeline);
            pass.set_bind_group(0, &self.shadow_maps.light_binds[i], &[]);
            self.draw_casters(&mut pass, false);
        }
        queue.submit([encoder.finish()]);

        Some(KeyShadow {
            view_proj: key_vp,
            res: KEY_SHADOW_RES,
        })
    }

    /// Opaque and masked surfaces; skips scenery unless `include_backdrop`.
    fn draw_casters(&self, pass: &mut wgpu::RenderPass<'_>, include_backdrop: bool) {
        use unrealizer_core::ir::material::BlendMode;
        for m in self
            .models
            .iter()
            .filter(|m| include_backdrop || !m.backdrop)
        {
            pass.set_bind_group(1, &m.model_bind, &[]);
            for p in &m.parts {
                pass.set_vertex_buffer(0, p.vertices.slice(..));
                pass.set_index_buffer(p.indices.slice(..), wgpu::IndexFormat::Uint32);
                for &(material, start, count) in &p.sections {
                    if count == 0 {
                        continue;
                    }
                    if let Some((bind, mode)) = m.materials.get(material).or(m.materials.first()) {
                        if matches!(mode, BlendMode::Opaque | BlendMode::Masked) {
                            pass.set_bind_group(2, bind, &[]);
                            pass.draw_indexed(start..start + count, 0, 0..1);
                        }
                    }
                }
            }
        }
    }
}

/// What [`ViewportRenderer::capture`] returns.
pub struct Capture {
    /// Premultiplied RGBA8, sRGB-encoded.
    pub pixels: Vec<u8>,
    pub key_shadow: Option<KeyShadow>,
}

/// What [`ViewportRenderer::capture_hdr`] returns.
pub struct HdrCapture {
    /// Premultiplied linear HDR `[r, g, b, a]` values decoded from `Rgba16Float`.
    pub pixels: Vec<[f32; 4]>,
    /// Optional single-sample camera `Depth32Float` (`[0..1]`, `1.0` = far/sky).
    pub depth: Option<Vec<f32>>,
    pub key_shadow: Option<KeyShadow>,
}

/// The key light's shadow map as drawn by the last capture. It stays on the
/// GPU; [`ViewportRenderer::floor_shadow`] reads it for photo mode's floor.
pub struct KeyShadow {
    pub view_proj: Mat4,
    pub res: u32,
}

struct ShadowMaps {
    key_res: u32,
    key_view: wgpu::TextureView,
    ao_view: wgpu::TextureView,
    ao_layers: Vec<wgpu::TextureView>,
    /// One light uniform per map: the key first, then each AO direction.
    light_bufs: Vec<wgpu::Buffer>,
    light_binds: Vec<wgpu::BindGroup>,
}

impl ShadowMaps {
    fn new(
        device: &wgpu::Device,
        light_layout: &wgpu::BindGroupLayout,
        key_res: u32,
        ao_res: u32,
    ) -> Self {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_SRC;
        let make = |label, res, layers| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: res,
                    height: res,
                    depth_or_array_layers: layers,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage,
                view_formats: &[],
            })
        };
        let key_texture = make("key-shadow", key_res, 1);
        let ao_texture = make("ao-maps", ao_res, AO_DIRS as u32);
        let ao_view = ao_texture.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let ao_layers = (0..AO_DIRS as u32)
            .map(|layer| {
                ao_texture.create_view(&wgpu::TextureViewDescriptor {
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    base_array_layer: layer,
                    array_layer_count: Some(1),
                    ..Default::default()
                })
            })
            .collect();
        let light_bufs: Vec<wgpu::Buffer> = (0..=AO_DIRS)
            .map(|_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("light"),
                    size: std::mem::size_of::<LightUniform>() as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            })
            .collect();
        let light_binds = light_bufs
            .iter()
            .map(|buf| {
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("light"),
                    layout: light_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buf.as_entire_binding(),
                    }],
                })
            })
            .collect();
        ShadowMaps {
            key_res,
            key_view: key_texture.create_view(&Default::default()),
            ao_view,
            ao_layers,
            light_bufs,
            light_binds,
        }
    }
}

fn frame_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    frame_buf: &wgpu::Buffer,
    shadow_buf: &wgpu::Buffer,
    maps: &ShadowMaps,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("frame"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: frame_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: shadow_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&maps.key_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&maps.ao_view),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

/// Direction towards a light placed relative to the camera view ray (Unreal space).
pub(crate) fn relative_light_direction(camera: &OrbitCamera, yaw: f32, height: f32) -> Vec3 {
    let l = (camera.eye() - camera.target).normalize_or(Vec3::X) + Vec3::new(0.0, 0.0, height);
    Mat4::from_rotation_z(yaw)
        .transform_vector3(l)
        .normalize_or(Vec3::Z)
}

/// Direction towards the key light (Unreal space). By default it sits
/// behind the camera's shoulder and above, turned by `key_yaw`.
pub(crate) fn key_direction(camera: &OrbitCamera, rig: &Lighting) -> Vec3 {
    rig.key_world
        .map(|w| w.normalize_or(Vec3::Z))
        .unwrap_or_else(|| relative_light_direction(camera, rig.key_yaw, rig.key_height))
}

/// Orthographic view-projection looking along `-towards` at a sphere.
pub(crate) fn light_view_proj(towards: Vec3, center: Vec3, radius: f32) -> Mat4 {
    let d = towards.normalize_or(Vec3::Z);
    let up = if d.z.abs() > 0.99 { Vec3::Y } else { Vec3::Z };
    let eye = center + d * radius * 3.0;
    let view = Mat4::look_at_rh(eye, center, up);
    let proj = Mat4::orthographic_rh(-radius, radius, -radius, radius, 0.0, radius * 6.0);
    proj * view
}

/// Sky directions for ambient occlusion: evenly spread over the upper
/// hemisphere (a golden-angle spiral).
pub(crate) fn ao_directions() -> Vec<Vec3> {
    let golden = std::f32::consts::PI * (3.0 - 5f32.sqrt());
    (0..AO_DIRS)
        .map(|i| {
            let z = 1.0 - (i as f32 + 0.5) / AO_DIRS as f32 * 0.97;
            let r = (1.0 - z * z).max(0.0).sqrt();
            let phi = i as f32 * golden;
            Vec3::new(r * phi.cos(), r * phi.sin(), z)
        })
        .collect()
}

pub(crate) fn copy_texture_rows(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    aspect: wgpu::TextureAspect,
    bytes_per_pixel: u32,
    size: [u32; 2],
    mut push_row: impl FnMut(&[u8]),
) {
    let row = size[0] * bytes_per_pixel;
    let padded =
        row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("texture-readback"),
        size: padded as u64 * size[1] as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(size[1]),
            },
        },
        wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        },
    );
    queue.submit([encoder.finish()]);
    buffer.map_async(wgpu::MapMode::Read, .., |_| {});
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let mapped = buffer.get_mapped_range(..).expect("readback buffer mapped");
    for r in 0..size[1] as usize {
        let start = r * padded as usize;
        push_row(&mapped[start..start + row as usize]);
    }
}

/// Copy a single-sample Depth32Float texture back to the CPU.
fn read_depth_rect(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    size: [u32; 2],
) -> Vec<f32> {
    let mut out = Vec::with_capacity((size[0] * size[1]) as usize);
    copy_texture_rows(
        device,
        queue,
        texture,
        wgpu::TextureAspect::DepthOnly,
        4,
        size,
        |row| {
            let (chunks, _) = row.as_chunks::<4>();
            out.extend(chunks.iter().map(|&b| f32::from_le_bytes(b)));
        },
    );
    out
}

/// Clip-space transform that zooms the full frame onto one pixel tile
/// `[x, y, w, h]` (y down), for tiled captures.
pub(crate) fn tile_projection(full: [u32; 2], tile: [u32; 4]) -> Mat4 {
    let (fw, fh) = (full[0] as f32, full[1] as f32);
    let [x, y, w, h] = tile.map(|v| v as f32);
    // Tile centre in NDC (y up) and its scale up to the whole NDC square.
    let cx = (x + w * 0.5) / fw * 2.0 - 1.0;
    let cy = 1.0 - (y + h * 0.5) / fh * 2.0;
    let (sx, sy) = (fw / w, fh / h);
    Mat4::from_cols(
        glam::Vec4::new(sx, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, sy, 0.0, 0.0),
        glam::Vec4::Z,
        glam::Vec4::new(-sx * cx, -sy * cy, 0.0, 1.0),
    )
}

/// Copy a single-sample RGBA8 texture back to the CPU, tightly packed.
fn read_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    size: [u32; 2],
) -> Vec<u8> {
    let mut out = Vec::with_capacity((size[0] * size[1] * 4) as usize);
    copy_texture_rows(
        device,
        queue,
        texture,
        wgpu::TextureAspect::All,
        4,
        size,
        |row| {
            out.extend_from_slice(row);
        },
    );
    out
}

/// Copy a single-sample `Rgba16Float` texture back to CPU as linear `f32` quads.
fn read_texture_hdr(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    size: [u32; 2],
) -> Vec<[f32; 4]> {
    use crate::photo::cinematic::f16_to_f32;
    let mut out = Vec::with_capacity((size[0] * size[1]) as usize);
    copy_texture_rows(
        device,
        queue,
        texture,
        wgpu::TextureAspect::All,
        8,
        size,
        |row| {
            let (chunks, _) = row.as_chunks::<8>();
            out.extend(chunks.iter().map(|px| {
                [
                    f16_to_f32(u16::from_le_bytes([px[0], px[1]])),
                    f16_to_f32(u16::from_le_bytes([px[2], px[3]])),
                    f16_to_f32(u16::from_le_bytes([px[4], px[5]])),
                    f16_to_f32(u16::from_le_bytes([px[6], px[7]])).clamp(0.0, 1.0),
                ]
            }));
        },
    );
    out
}

/// Upload an RGBA8 image with a CPU-built box-filtered mip chain.
fn upload_image(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    image: &Arc<ViewImage>,
    srgb: bool,
) -> wgpu::TextureView {
    let mips = take_mips(image);
    let mips = fitting_mips(&mips, device.limits().max_texture_dimension_2d);
    let (width, height, _) = mips[0];
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(&image.name),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, (w, h, pixels)) in mips.iter().enumerate() {
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(*h),
            },
            wgpu::Extent3d {
                width: *w,
                height: *h,
                depth_or_array_layers: 1,
            },
        );
    }
    texture.create_view(&Default::default())
}

type Mip = (u32, u32, Arc<[u8]>);
pub(crate) type MipChain = Vec<Mip>;

/// Use the largest supported mip as level zero. Every chain ends at 1×1.
fn fitting_mips(chain: &[Mip], limit: u32) -> &[Mip] {
    let first = chain.partition_point(|&(w, h, _)| w > limit || h > limit);
    &chain[first..]
}

pub(crate) fn mip_chain(image: &ViewImage) -> MipChain {
    use rayon::prelude::*;
    let (mut w, mut h) = (image.width.max(1), image.height.max(1));
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(4));
    if expected.map(|n| n as usize) != Some(image.pixels.len()) {
        // Don't allocate a full-size placeholder for malformed dimensions.
        return vec![(1, 1, Arc::from([255, 0, 255, 255]))];
    }
    let base: Arc<[u8]> = image.pixels.clone().into();
    let mut chain = vec![(w, h, base)];
    while w > 1 || h > 1 {
        let (pw, ph, prev) = chain.last().cloned().unwrap();
        w = (pw / 2).max(1);
        h = (ph / 2).max(1);
        let mut next = vec![0u8; (w * h * 4) as usize];
        // A 2×2 box filter; an odd last row or column repeats its edge.
        let row = |y: u32, out: &mut [u8]| {
            let r0 = &prev[(y * 2 * pw * 4) as usize..][..(pw * 4) as usize];
            let r1 = &prev[((y * 2 + 1).min(ph - 1) * pw * 4) as usize..][..(pw * 4) as usize];
            for x in 0..w as usize {
                let a = x * 8;
                let b = ((x * 2 + 1).min(pw as usize - 1)) * 4;
                for c in 0..4 {
                    let sum =
                        r0[a + c] as u32 + r0[b + c] as u32 + r1[a + c] as u32 + r1[b + c] as u32;
                    out[x * 4 + c] = (sum / 4) as u8;
                }
            }
        };
        let stride = (w * 4) as usize;
        if w * h >= 64 * 1024 {
            next.par_chunks_mut(stride)
                .enumerate()
                .for_each(|(y, out)| row(y as u32, out));
        } else {
            for (y, out) in next.chunks_mut(stride).enumerate() {
                row(y as u32, out);
            }
        }
        chain.push((w, h, next.into()));
    }
    chain
}

/// Mip chains built ahead of time by [`prepare_textures`], waiting for
/// their upload. Keyed like [`TextureCache`].
type PreparedMips = HashMap<usize, (Weak<ViewImage>, Arc<MipChain>)>;

fn prepared_mips() -> &'static std::sync::Mutex<PreparedMips> {
    static PREPARED: std::sync::OnceLock<std::sync::Mutex<PreparedMips>> =
        std::sync::OnceLock::new();
    PREPARED.get_or_init(Default::default)
}

/// Build the mip chains of `mesh`'s textures now, on all cores, so its
/// first draw only copies them to the GPU. Call it on the thread that
/// loaded the mesh to keep the work off the UI thread.
pub fn prepare_textures(mesh: &ViewMesh) {
    let mut images: Vec<&Arc<ViewImage>> = Vec::new();
    for m in &mesh.materials {
        let s = &m.surface;
        for img in [
            m.texture.as_ref(),
            m.normal_map.as_ref(),
            s.metal_rough_map.as_ref(),
            s.emissive_map.as_ref(),
            s.reflection.as_ref(),
            s.reflection_mask.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if !images.iter().any(|i| Arc::ptr_eq(i, img)) {
                images.push(img);
            }
        }
    }
    prepare_images(&images);
}

fn prepare_images(images: &[&Arc<ViewImage>]) {
    use rayon::prelude::*;
    let built: Vec<_> = images
        .par_iter()
        .map(|img| {
            (
                Arc::as_ptr(img) as usize,
                (Arc::downgrade(img), Arc::new(mip_chain(img))),
            )
        })
        .collect();
    let mut prepared = prepared_mips().lock().unwrap_or_else(|e| e.into_inner());
    // Forget chains of meshes that were dropped before they were drawn.
    prepared.retain(|_, (weak, _)| weak.strong_count() > 0);
    prepared.extend(built);
}

/// The mip chain of `image`: prepared ahead of time if possible.
fn take_mips(image: &Arc<ViewImage>) -> Arc<MipChain> {
    let key = Arc::as_ptr(image) as usize;
    let ready = {
        let mut prepared = prepared_mips().lock().unwrap_or_else(|e| e.into_inner());
        if prepared.is_empty() {
            None
        } else {
            prepared
                .remove(&key)
                .filter(|(weak, _)| weak.upgrade().is_some_and(|w| Arc::ptr_eq(&w, image)))
                .map(|(_, chain)| chain)
        }
    };
    ready.unwrap_or_else(|| Arc::new(mip_chain(image)))
}

/// Grid spacing (cm) for a scene of the given extent: 1, 10, 100, ...
pub(crate) fn grid_spacing(extent: f32) -> f32 {
    10f32
        .powf((extent.max(1.0) / 10.0).log10().floor())
        .max(1.0)
}

fn grid_vertices(spacing: f32, light_bg: bool) -> Vec<LineVertex> {
    const HALF: i32 = 100;
    let size = spacing * HALF as f32;
    // Fade lines out with distance so the grid has no hard far edge.
    let fade = |x: f32, y: f32| {
        (1.0 - (x * x + y * y).sqrt() / size)
            .clamp(0.0, 1.0)
            .powf(1.5)
    };
    let (major, minor, axis_x, axis_y) = if light_bg {
        (
            [0.20, 0.21, 0.23],
            [0.36, 0.37, 0.39],
            [0.72, 0.16, 0.16],
            [0.14, 0.50, 0.18],
        )
    } else {
        (
            [0.34, 0.35, 0.37],
            [0.19, 0.20, 0.22],
            [0.82, 0.26, 0.24],
            [0.34, 0.72, 0.26],
        )
    };
    let mut out = Vec::new();
    for i in -HALF..=HALF {
        let t = i as f32 * spacing;
        let base = if i % 10 == 0 { major } else { minor };
        // Unreal axis colours: the X axis (y = 0) red, the Y axis (x = 0) green.
        let along_x = if i == 0 { axis_x } else { base };
        let along_y = if i == 0 { axis_y } else { base };
        for j in -HALF..HALF {
            let (a, b) = (j as f32 * spacing, (j + 1) as f32 * spacing);
            let rgba = |c: [f32; 3], alpha: f32| [c[0], c[1], c[2], alpha];
            out.push(LineVertex {
                position: [a, t, 0.0],
                color: rgba(along_x, fade(a, t)),
            });
            out.push(LineVertex {
                position: [b, t, 0.0],
                color: rgba(along_x, fade(b, t)),
            });
            out.push(LineVertex {
                position: [t, a, 0.0],
                color: rgba(along_y, fade(t, a)),
            });
            out.push(LineVertex {
                position: [t, b, 0.0],
                color: rgba(along_y, fade(t, b)),
            });
        }
    }
    out
}

fn mesh_vertices(mesh: &ViewMesh, pose: Option<&Pose>) -> Vec<MeshVertex> {
    let positions = pose.map_or(&mesh.positions, |p| &p.positions);
    let normals = pose.map_or(&mesh.normals, |p| &p.normals);
    (0..mesh.positions.len())
        .map(|i| MeshVertex {
            position: positions.get(i).copied().unwrap_or(mesh.positions[i]),
            normal: normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]),
            uv: mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
        })
        .collect()
}

/// Line-list buffers, chunked (whole line pairs) to fit `max_buffer_size`.
/// Empty input gives no buffers (wgpu cannot bind an empty slice).
fn line_buffers(device: &wgpu::Device, lines: &[LineVertex]) -> Vec<(wgpu::Buffer, u32)> {
    let max = device.limits().max_buffer_size / std::mem::size_of::<LineVertex>() as u64;
    let chunk = (max.min(u32::MAX as u64) as usize & !1).max(2);
    lines
        .chunks(chunk)
        .map(|c| {
            (
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("lines"),
                    contents: bytemuck::cast_slice(c),
                    usage: wgpu::BufferUsages::VERTEX,
                }),
                c.len() as u32,
            )
        })
        .collect()
}

/// Split a mesh's triangles into parts whose vertex and index buffers each fit
/// in `max_bytes`. A mesh that fits stays one part with no remap; a mesh with
/// no triangles gives no parts (wgpu cannot bind an empty buffer slice).
fn split_parts(
    vertex_count: usize,
    indices: Vec<u32>,
    sections: Vec<(usize, u32, u32)>,
    max_bytes: u64,
) -> Vec<PartData> {
    if indices.is_empty() {
        return Vec::new();
    }
    let vertex_size = std::mem::size_of::<MeshVertex>() as u64;
    if vertex_count as u64 * vertex_size <= max_bytes && indices.len() as u64 * 4 <= max_bytes {
        return vec![PartData {
            indices,
            sections,
            remap: None,
        }];
    }
    let max_verts = (max_bytes / vertex_size).max(3) as usize;
    let max_indices = ((max_bytes / 4) as usize / 3 * 3).max(3);
    let mut slot = vec![u32::MAX; vertex_count];
    let mut parts = Vec::new();
    let mut part = PartData {
        indices: Vec::new(),
        sections: Vec::new(),
        remap: Some(Vec::new()),
    };
    for &(material, start, count) in &sections {
        let (tris, _) = indices[start as usize..(start + count) as usize].as_chunks::<3>();
        for tri in tris {
            let remap = part.remap.as_mut().expect("split parts remap");
            let mut fresh = 0;
            for (k, &v) in tri.iter().enumerate() {
                if slot[v as usize] == u32::MAX && !tri[..k].contains(&v) {
                    fresh += 1;
                }
            }
            if remap.len() + fresh > max_verts || part.indices.len() + 3 > max_indices {
                for &v in remap.iter() {
                    slot[v as usize] = u32::MAX;
                }
                parts.push(std::mem::replace(
                    &mut part,
                    PartData {
                        indices: Vec::new(),
                        sections: Vec::new(),
                        remap: Some(Vec::new()),
                    },
                ));
            }
            if part.sections.last().is_none_or(|s| s.0 != material) {
                part.sections.push((material, part.indices.len() as u32, 0));
            }
            let remap = part.remap.as_mut().expect("split parts remap");
            for &v in tri {
                if slot[v as usize] == u32::MAX {
                    slot[v as usize] = remap.len() as u32;
                    remap.push(v);
                }
                part.indices.push(slot[v as usize]);
            }
            part.sections.last_mut().expect("section pushed above").2 += 3;
        }
    }
    if !part.indices.is_empty() {
        parts.push(part);
    }
    parts
}

fn wire_vertices(mesh: &ViewMesh, transform: Mat4, pose: Option<&Pose>) -> Vec<LineVertex> {
    let color = [0.55, 0.78, 1.0, 0.85];
    let positions = pose.map_or(&mesh.positions, |p| &p.positions);
    let n = positions.len().min(mesh.positions.len()) as u32;
    let p = |i: u32| {
        transform
            .transform_point3(Vec3::from(positions[i as usize]))
            .to_array()
    };
    let mut out = Vec::with_capacity(mesh.indices.len() * 2);
    for tri in mesh.indices.as_chunks::<3>().0 {
        if tri.iter().any(|&i| i >= n) {
            continue;
        }
        for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
            out.push(LineVertex {
                position: p(a),
                color,
            });
            out.push(LineVertex {
                position: p(b),
                color,
            });
        }
    }
    out
}

fn bone_line_vertices(mesh: &ViewMesh, transform: Mat4, pose: Option<&Pose>) -> Vec<LineVertex> {
    let bone = [1.0, 0.78, 0.25, 1.0];
    let joint = [1.0, 1.0, 1.0, 0.9];
    let extent = mesh
        .bounds()
        .map(|(lo, hi)| (hi - lo).length())
        .unwrap_or(100.0);
    let r = extent * 0.006;
    let mut out = Vec::new();
    let at = |i: usize| {
        pose.and_then(|p| p.bones.get(i).copied())
            .unwrap_or(mesh.bones[i].position)
    };
    for (i, b) in mesh.bones.iter().enumerate() {
        let p = transform.transform_point3(at(i));
        if let Some(parent) = b.parent.filter(|&i| i < mesh.bones.len()) {
            out.push(LineVertex {
                position: transform.transform_point3(at(parent)).to_array(),
                color: bone,
            });
            out.push(LineVertex {
                position: p.to_array(),
                color: bone,
            });
        }
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            out.push(LineVertex {
                position: (p - axis * r).to_array(),
                color: joint,
            });
            out.push(LineVertex {
                position: (p + axis * r).to_array(),
                color: joint,
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clay_hides_emissive_textures() {
        use unrealizer_core::ir::{IrSkeletalMesh, IrVertex};
        let Ok((device, queue)) = crate::photo::headless_device() else {
            eprintln!("no headless adapter");
            return;
        };
        let mut mesh = IrSkeletalMesh::new("triangle");
        for p in [[0.0, -40.0, -40.0], [0.0, 40.0, -40.0], [0.0, 0.0, 40.0]] {
            mesh.add_vertex(IrVertex::new(p, [0.0; 2]));
        }
        mesh.indices = vec![0, 1, 2];
        let mut scene = Scene::default();
        scene.set_single(ViewMesh::from_ir(
            &mesh,
            crate::scene::AssetKind::StaticMesh,
            "test",
            &[],
        ));
        let camera = OrbitCamera {
            target: Vec3::ZERO,
            yaw: 0.0,
            pitch: 0.0,
            distance: 100.0,
            ..Default::default()
        };
        let mut renderer = ViewportRenderer::new(&device, &queue);
        let mut pixels = |scene: &Scene, mode| {
            let options = RenderOptions {
                mode,
                show_grid: false,
                exposure: 0.25,
                ..Default::default()
            };
            renderer
                .capture(&device, &queue, scene, &camera, &options, [32, 32])
                .pixels
        };
        let clay = pixels(&scene, ViewMode::Clay);
        let lit = pixels(&scene, ViewMode::Lit);
        scene.update_material(0, 0, |m| {
            m.surface.emissive = [1.0; 3];
            m.surface.emissive_map = Some(Arc::new(ViewImage {
                name: "red".into(),
                width: 1,
                height: 1,
                pixels: vec![255, 0, 0, 255],
            }));
        });
        assert!(lit != pixels(&scene, ViewMode::Lit));
        assert!(clay == pixels(&scene, ViewMode::Clay));

        // An authored unlit sign still has a separate glow texture. ViewMode::Unlit
        // deliberately shows just the base colour for inspection.
        scene.update_material(0, 0, |m| {
            m.unlit = true;
            m.base_color = [0.0, 0.0, 0.0, 1.0];
        });
        let red = pixels(&scene, ViewMode::Lit);
        let base = pixels(&scene, ViewMode::Unlit);
        assert!(red != base);
        scene.update_material(0, 0, |m| {
            m.surface.emissive_map = None;
            m.surface.emissive = [2.0, 0.25, 0.125];
        });
        assert_ne!(base, pixels(&scene, ViewMode::Lit));
        assert_eq!(base, pixels(&scene, ViewMode::Unlit));
        assert_eq!(clay, pixels(&scene, ViewMode::Clay));
        scene.update_material(0, 0, |m| m.surface.emissive = [0.0; 3]);
        assert!(base == pixels(&scene, ViewMode::Lit));
    }

    #[test]
    fn split_parts_skips_empty_meshes() {
        assert!(split_parts(0, Vec::new(), vec![(0, 0, 0)], 1 << 20).is_empty());
    }

    #[test]
    fn split_parts_keeps_small_meshes_whole() {
        let parts = split_parts(3, vec![0, 1, 2], vec![(0, 0, 3)], 1 << 20);
        assert_eq!(
            parts,
            vec![PartData {
                indices: vec![0, 1, 2],
                sections: vec![(0, 0, 3)],
                remap: None,
            }]
        );
    }

    #[test]
    fn split_parts_fits_every_part_under_the_limit() {
        // A 4x4 grid quad strip: 25 vertices, 32 triangles, two materials.
        let mut indices = Vec::new();
        for y in 0..4u32 {
            for x in 0..4u32 {
                let v = y * 5 + x;
                indices.extend([v, v + 1, v + 5, v + 1, v + 6, v + 5]);
            }
        }
        let sections = vec![(0, 0, 48), (1, 48, 48)];
        let vsize = std::mem::size_of::<MeshVertex>() as u64;
        let max_bytes = 8 * vsize; // 8 vertices, 8 indices per part
        let parts = split_parts(25, indices.clone(), sections, max_bytes);
        assert!(parts.len() > 1);
        let mut rebuilt = Vec::new();
        for p in &parts {
            let remap = p.remap.as_ref().unwrap();
            assert!(remap.len() as u64 * vsize <= max_bytes);
            assert!(p.indices.len() as u64 * 4 <= max_bytes);
            let mut covered = 0;
            for &(material, start, count) in &p.sections {
                assert_eq!(start, covered);
                covered += count;
                for &i in &p.indices[start as usize..(start + count) as usize] {
                    rebuilt.push((material, remap[i as usize]));
                }
            }
            assert_eq!(covered as usize, p.indices.len());
        }
        let expected: Vec<(usize, u32)> = indices
            .iter()
            .enumerate()
            .map(|(k, &v)| (usize::from(k >= 48), v))
            .collect();
        assert_eq!(rebuilt, expected);
    }

    #[test]
    fn grid_spacing_scales_by_decades() {
        assert_eq!(grid_spacing(5.0), 1.0);
        assert_eq!(grid_spacing(200.0), 10.0);
        assert_eq!(grid_spacing(5_000.0), 100.0);
    }

    #[test]
    fn ao_directions_cover_the_sky() {
        let dirs = ao_directions();
        assert_eq!(dirs.len(), AO_DIRS);
        for d in &dirs {
            assert!((d.length() - 1.0).abs() < 1e-4);
            assert!(d.z > 0.0);
        }
        let mean = dirs.iter().copied().sum::<Vec3>() / AO_DIRS as f32;
        assert!(
            mean.truncate().length() < 0.1,
            "spread evenly round: {mean}"
        );
    }

    #[test]
    fn light_view_keeps_the_subject_inside() {
        for towards in [Vec3::Z, Vec3::new(1.0, 0.3, 0.6), Vec3::new(0.0, -1.0, 0.1)] {
            let center = Vec3::new(10.0, -5.0, 40.0);
            let vp = light_view_proj(towards, center, 50.0);
            for p in [
                center,
                center + Vec3::splat(28.0),
                center - Vec3::splat(28.0),
            ] {
                let c = vp * p.extend(1.0);
                let n = c.truncate() / c.w;
                assert!(n.x.abs() <= 1.0 && n.y.abs() <= 1.0, "{towards} {p} -> {n}");
                assert!((0.0..=1.0).contains(&n.z), "{towards} {p} -> {n}");
            }
            // Nearer the light means smaller depth.
            let near = vp * (center + towards.normalize() * 20.0).extend(1.0);
            let far = vp * (center - towards.normalize() * 20.0).extend(1.0);
            assert!(near.z / near.w < far.z / far.w);
        }
    }

    #[test]
    fn mip_chain_matches_a_plain_box_filter() {
        // Odd sizes repeat the last row or column; big ones take the
        // parallel path.
        for (w, h) in [(7u32, 5u32), (1, 9), (513, 257)] {
            let pixels: Vec<u8> = (0..w * h * 4).map(|i| (i * 37 % 251) as u8).collect();
            let img = ViewImage {
                name: "t".into(),
                width: w,
                height: h,
                pixels: pixels.clone(),
            };
            let chain = mip_chain(&img);
            let (mut pw, mut ph, mut prev) = (w, h, pixels);
            for (cw, ch, got) in chain.iter().skip(1) {
                let (nw, nh) = ((pw / 2).max(1), (ph / 2).max(1));
                let mut want = vec![0u8; (nw * nh * 4) as usize];
                for y in 0..nh {
                    for x in 0..nw {
                        for c in 0..4 {
                            let mut sum = 0u32;
                            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                                let sx = (x * 2 + dx).min(pw - 1);
                                let sy = (y * 2 + dy).min(ph - 1);
                                sum += prev[((sy * pw + sx) * 4 + c) as usize] as u32;
                            }
                            want[((y * nw + x) * 4 + c) as usize] = (sum / 4) as u8;
                        }
                    }
                }
                assert_eq!((*cw, *ch), (nw, nh));
                assert_eq!(&got[..], &want[..], "{w}x{h} level {nw}x{nh}");
                (pw, ph, prev) = (nw, nh, want);
            }
        }
    }

    #[test]
    fn prepared_mips_are_used_once_then_rebuilt() {
        let img = Arc::new(ViewImage {
            name: "p".into(),
            width: 4,
            height: 4,
            pixels: vec![90; 64],
        });
        prepare_images(&[&img]);
        let first = take_mips(&img);
        let again = take_mips(&img);
        assert_eq!(first.len(), 3);
        assert!(
            !Arc::ptr_eq(&first, &again),
            "a prepared chain is handed out once"
        );
        assert_eq!(first[2].2[..], again[2].2[..]);
    }

    #[test]
    fn upload_uses_the_largest_mip_that_fits_both_dimensions() {
        for (width, height) in [(17, 5), (5, 17)] {
            let chain = mip_chain(&ViewImage {
                name: "oversized".into(),
                width,
                height,
                pixels: vec![90; (width * height * 4) as usize],
            });
            assert_eq!(fitting_mips(&chain, 17), &chain[..]);
            assert_eq!(fitting_mips(&chain, 4), &chain[2..]);
            assert_eq!(fitting_mips(&chain, 1).len(), 1);
        }
    }

    #[test]
    fn mip_chain_ends_at_one_pixel() {
        let img = ViewImage {
            name: "t".into(),
            width: 8,
            height: 2,
            pixels: vec![200; 8 * 2 * 4],
        };
        let chain = mip_chain(&img);
        assert_eq!(chain.len(), 4);
        assert_eq!((chain[3].0, chain[3].1), (1, 1));
        assert_eq!(chain[3].2[0], 200);
    }

    #[test]
    fn backdrops_and_lighting_presets_stay_valid() {
        for preset in BackdropPreset::ALL {
            let rgb = preset.linear_rgb([10, 200, 30]);
            assert!(rgb.iter().all(|c| (0.0..=1.0).contains(c)));
        }
        assert!(is_light_background(
            BackdropPreset::LightStudio.linear_rgb([0; 3])
        ));
        assert!(!is_light_background(
            BackdropPreset::Midnight.linear_rgb([0; 3])
        ));
        for lp in LightingPreset::ALL {
            let rig = lp.rig();
            assert!(rig.key_color.iter().all(|&c| c > 0.0));
        }
        assert_ne!(ViewMode::Clay.shader_mode(), ViewMode::Lit.shader_mode());
    }
}
