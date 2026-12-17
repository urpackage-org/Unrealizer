// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Jared Fisher and Unrealizer contributors
//! Photo mode's floor cast shadow, worked out on the GPU from the key
//! shadow map. Only a byte per output pixel comes back to the CPU, where the
//! 4096² depth map (64 MB) used to.

use eframe::egui_wgpu::wgpu;
use glam::Mat4;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniform {
    inv_view_proj: [f32; 16],
    key_view_proj: [f32; 16],
    full: [f32; 2],
    offset: [f32; 2],
    floor_z: f32,
    bias: f32,
    res: i32,
    _pad: i32,
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Uint;

pub(crate) struct FloorShadowPass {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    uniform: wgpu::Buffer,
}

impl FloorShadowPass {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("floor-shadow"),
            source: wgpu::ShaderSource::Wgsl(include_str!("floor_shadow.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("floor-shadow"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("floor-shadow"),
            bind_group_layouts: &[Some(&layout)],
            ..Default::default()
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("floor-shadow"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_full"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_floor"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("floor-shadow"),
            size: std::mem::size_of::<Uniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        FloorShadowPass {
            pipeline,
            layout,
            uniform,
        }
    }

    /// Shadowed-tap counts (0..=9) per pixel of a `size` image seen through
    /// `view_proj`, for the floor plane at height `floor_z`. Row-major.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn counts(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        key_view: &wgpu::TextureView,
        key_view_proj: Mat4,
        key_res: u32,
        view_proj: Mat4,
        floor_z: f32,
        bias: f32,
        size: [u32; 2],
    ) -> Vec<u8> {
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("floor-shadow"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(key_view),
                },
            ],
        });
        let inv = view_proj.inverse();
        let tile = super::render::CAPTURE_TILE.min(device.limits().max_texture_dimension_2d);
        let mut out = vec![0u8; size[0] as usize * size[1] as usize];
        let mut target: Option<([u32; 2], wgpu::Texture)> = None;
        for ty in (0..size[1]).step_by(tile as usize) {
            for tx in (0..size[0]).step_by(tile as usize) {
                let tw = tile.min(size[0] - tx);
                let th = tile.min(size[1] - ty);
                if target.as_ref().map(|t| t.0) != Some([tw, th]) {
                    let texture = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("floor-shadow"),
                        size: wgpu::Extent3d {
                            width: tw,
                            height: th,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: FORMAT,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                            | wgpu::TextureUsages::COPY_SRC,
                        view_formats: &[],
                    });
                    target = Some(([tw, th], texture));
                }
                let texture = &target.as_ref().expect("created above").1;
                queue.write_buffer(
                    &self.uniform,
                    0,
                    bytemuck::bytes_of(&Uniform {
                        inv_view_proj: inv.to_cols_array(),
                        key_view_proj: key_view_proj.to_cols_array(),
                        full: [size[0] as f32, size[1] as f32],
                        offset: [tx as f32, ty as f32],
                        floor_z,
                        bias,
                        res: key_res as i32,
                        _pad: 0,
                    }),
                );
                let view = texture.create_view(&Default::default());
                let mut encoder = device.create_command_encoder(&Default::default());
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("floor-shadow"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    });
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &bind, &[]);
                    pass.draw(0..3, 0..1);
                }
                queue.submit([encoder.finish()]);
                let mut row_i = 0usize;
                super::render::copy_texture_rows(
                    device,
                    queue,
                    texture,
                    wgpu::TextureAspect::All,
                    1,
                    [tw, th],
                    |row| {
                        let dst = (ty as usize + row_i) * size[0] as usize + tx as usize;
                        out[dst..dst + tw as usize].copy_from_slice(row);
                        row_i += 1;
                    },
                );
            }
        }
        out
    }
}
