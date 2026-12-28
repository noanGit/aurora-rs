//! Floating glass needs more than the canvas. Replay just the intersecting
//! page geometry at quarter resolution, before the main egui pass. No screen
//! readback, previous-frame feedback, or extra work for inline controls.
use eframe::egui_wgpu::RenderState;
use egui::{
    Color32, Context, Id, LayerId, Painter, Rect, Shape,
    epaint::{Primitive, Vertex},
};
use std::ops::Range;

/// The background has its own sampler; skip the glow and full-window grid.
pub fn begin_content(painter: &Painter) {
    let ctx = painter.ctx();
    let layer = painter.layer_id();
    let start = ctx.graphics(|g| g.get(layer).map_or(0, |l| l.all_entries().len()));
    ctx.data_mut(|d| d.insert_temp(Id::new("glass_page"), (layer, start)));
}

pub(super) struct Page {
    size: [u32; 2],
    vertices: Vec<Vertex>,
    draws: Vec<(wgpu::BindGroup, Range<u32>, [u32; 4])>,
}

impl Page {
    pub fn behind(ctx: &Context, rect: Rect) -> Option<Self> {
        let (layer, start) = ctx.data(|d| d.get_temp::<(LayerId, usize)>(Id::new("glass_page")))?;
        let shapes = ctx.graphics(|g| {
            let list = g.get(layer)?;
            let mut shapes = Vec::new();
            for entry in list.all_entries().skip(start) {
                let clip = rect.intersect(entry.clip_rect);
                if !clip.is_positive() || !entry.shape.visual_bounding_rect().intersects(clip) {
                    continue;
                }
                let mut item = entry.clone();
                item.clip_rect = clip;
                match &item.shape {
                    // Keep foreground type legible: refract row fills and artwork,
                    // not a second set of glyphs. Never recurse into GPU callbacks.
                    Shape::Text(_) | Shape::Noop => continue,
                    Shape::Callback(cb) => {
                        item.shape =
                            Shape::rect_filled(cb.rect, 8.0, Color32::from_white_alpha(24));
                    }
                    _ => {}
                }
                shapes.push(item);
            }
            Some(shapes)
        })?;
        if shapes.is_empty() {
            return None;
        }
        let meshes = ctx.tessellate(shapes, ctx.pixels_per_point());
        let state = ctx.data(|d| d.get_temp::<RenderState>(Id::new("glass_renderer")))?;
        let renderer = state.renderer.read();
        let size = (rect.size() * 0.25).ceil().max(egui::Vec2::splat(1.0));
        let mut page = Self {
            size: [size.x as u32, size.y as u32],
            vertices: Vec::new(),
            draws: Vec::new(),
        };
        for primitive in meshes {
            let Primitive::Mesh(mesh) = primitive.primitive else {
                continue;
            };
            let Some(texture) = renderer.texture(&mesh.texture_id) else {
                continue;
            };
            let clip = primitive.clip_rect.intersect(rect);
            if !clip.is_positive() {
                continue;
            }
            let min = ((clip.min - rect.min) / rect.size() * size).floor();
            let max = ((clip.max - rect.min) / rect.size() * size)
                .ceil()
                .min(size);
            let extent = max - min;
            let first = page.vertices.len() as u32;
            for i in mesh.indices {
                let mut v = mesh.vertices[i as usize];
                v.pos = ((v.pos - rect.min) / rect.size()).to_pos2();
                page.vertices.push(v);
            }
            page.draws.push((
                texture.bind_group.clone(),
                first..page.vertices.len() as u32,
                [min.x as u32, min.y as u32, extent.x as u32, extent.y as u32],
            ));
        }
        (!page.vertices.is_empty()).then_some(page)
    }
}

pub(super) struct PageRenderer {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    targets: Vec<Target>,
}

struct Target {
    size: [u32; 2],
    view: wgpu::TextureView,
    group: wgpu::BindGroup,
    vertices: wgpu::Buffer,
}

impl PageRenderer {
    pub fn new(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        layout: wgpu::BindGroupLayout,
    ) -> Self {
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("glass page"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glass page"), layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: shader, entry_point: Some("page_vertex"), compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Unorm8x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: shader, entry_point: Some("page_fragment"), compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8Unorm, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            multiview_mask: None, cache: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            pipeline,
            layout,
            sampler,
            targets: Vec::new(),
        }
    }

    pub fn prepare(
        &mut self,
        slot: usize,
        page: &Page,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        let bytes = bytemuck::cast_slice(&page.vertices);
        if self.targets.get(slot).is_none_or(|t| t.size != page.size) {
            let [width, height] = page.size;
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("glass page"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("glass page"),
                layout: &self.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            let vertices = super::GlassGpu::buffer(device, bytes.len().next_power_of_two() as u64);
            let target = Target {
                size: page.size,
                view,
                group,
                vertices,
            };
            if slot == self.targets.len() {
                self.targets.push(target);
            } else {
                self.targets[slot] = target;
            }
        }
        let target = &mut self.targets[slot];
        if target.vertices.size() < bytes.len() as u64 {
            target.vertices =
                super::GlassGpu::buffer(device, bytes.len().next_power_of_two() as u64);
        }
        queue.write_buffer(&target.vertices, 0, bytes);
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("glass page"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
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
        pass.set_vertex_buffer(0, target.vertices.slice(..));
        for (group, range, [x, y, w, h]) in &page.draws {
            pass.set_scissor_rect(*x, *y, *w, *h);
            pass.set_bind_group(0, group, &[]);
            pass.draw(range.clone(), 0..1);
        }
    }

    pub fn group(&self, slot: usize) -> &wgpu::BindGroup {
        &self.targets[slot].group
    }
}
