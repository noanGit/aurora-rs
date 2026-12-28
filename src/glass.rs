//! Inline surfaces sample the softened canvas. Floating panels also sample
//! a low-resolution layer of the page beneath them.
mod page;
pub use page::begin_content;
use page::{Page, PageRenderer};
use std::sync::atomic::{AtomicU32, Ordering};

use eframe::egui_wgpu::{
    Callback, CallbackResources, CallbackTrait, RenderState, ScreenDescriptor,
};
use egui::{Color32, Context, Id, PaintCallbackInfo, Painter, Rect, Shape, TextureId};

use crate::theme::Theme;

pub enum Surface {
    Panel,
    Control,
    Overlay,
    Transport,
    Artwork(TextureId),
}

#[derive(Clone)]
struct Backdrop {
    group: wgpu::BindGroup,
    rect: Rect,
    tint: Color32,
    textured: bool,
    cover: bool,
}

pub fn install(ctx: &Context, state: &RenderState) {
    let gpu = GlassGpu::new(&state.device, state.target_format);
    state.renderer.write().callback_resources.insert(gpu);
    ctx.data_mut(|d| d.insert_temp(Id::new("glass_renderer"), state.clone()));
}

/// Snapshot the binding once per background, before egui locks the renderer for
/// painting. Partial texture updates keep this binding valid, including this frame's.
pub fn backdrop(
    ctx: &Context,
    rect: Rect,
    texture: Option<TextureId>,
    tint: Option<Color32>,
    cover: bool,
) {
    let source = binding(ctx, rect, texture, tint, cover);
    ctx.data_mut(|d| d.insert_temp(Id::new("glass_backdrop"), source));
}

fn binding(
    ctx: &Context,
    rect: Rect,
    texture: Option<TextureId>,
    tint: Option<Color32>,
    cover: bool,
) -> Option<Backdrop> {
    let state = ctx.data(|d| d.get_temp::<RenderState>(Id::new("glass_renderer")))?;
    let renderer = state.renderer.read();
    let image = texture.and_then(|id| renderer.texture(&id));
    // New egui textures aren't uploaded until the end of their first frame.
    if texture.is_some() && image.is_none() {
        ctx.request_repaint();
    }
    // Solid and tinted canvases don't sample, but still need a valid binding.
    image
        .or_else(|| renderer.texture(&TextureId::default()))
        .map(|t| Backdrop {
            group: t.bind_group.clone(),
            rect,
            tint: tint.unwrap_or(Color32::TRANSPARENT),
            textured: image.is_some(),
            cover,
        })
}

pub fn shape(painter: &Painter, rect: Rect, radius: f32, theme: &Theme, surface: Surface) -> Shape {
    let visible = rect.intersect(painter.clip_rect());
    if !visible.is_positive() || !painter.is_visible() {
        return Shape::Noop;
    }
    let ctx = painter.ctx();
    let bg = if let Surface::Artwork(id) = surface {
        let source = binding(ctx, rect, Some(id), None, true);
        let Some(image) = source.filter(|s| s.textured) else {
            let uv = Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
            return egui::epaint::RectShape::filled(rect, radius, Color32::WHITE)
                .with_texture(id, uv)
                .into();
        };
        image
    } else {
        let source = ctx
            .data(|d| d.get_temp::<Option<Backdrop>>(Id::new("glass_backdrop")))
            .flatten();
        let Some(bg) = source else {
            return Shape::rect_filled(rect, radius, theme.glass_base);
        };
        bg
    };
    let (transmission, alpha) = match surface {
        Surface::Panel => (0.78, 0.88),
        Surface::Control => (0.64, 0.62), // let the parent panel show through
        Surface::Overlay => (0.68, 0.98),
        Surface::Transport => (0.65, 0.92),
        Surface::Artwork(_) => (1.0, 1.0),
    };
    let page = if matches!(surface, Surface::Artwork(_)) {
        None
    } else {
        Page::behind(ctx, rect)
    };
    let tint = bg.tint.to_array().map(|c| c as f32 / 255.0);
    let data = [
        [rect.left(), rect.top(), rect.width(), rect.height()],
        [
            bg.rect.left(),
            bg.rect.top(),
            bg.rect.width(),
            bg.rect.height(),
        ],
        [
            radius,
            painter.pixels_per_point(),
            transmission,
            alpha * painter.opacity(),
        ],
        [
            theme.accent_r,
            theme.accent_g,
            theme.accent_b,
            theme.dark as u8 as f32,
        ],
        [
            bg.textured as u8 as f32,
            bg.cover as u8 as f32,
            matches!(surface, Surface::Transport) as u8 as f32,
            if page.is_some() {
                -1.0
            } else {
                matches!(surface, Surface::Artwork(_)) as u8 as f32
            },
        ],
        tint,
    ];
    Shape::Callback(Callback::new_paint_callback(
        visible,
        Glass {
            data,
            group: bg.group,
            index: AtomicU32::new(0),
            page,
            page_slot: AtomicU32::new(0),
        },
    ))
}

type Instance = [[f32; 4]; 6];

struct Glass {
    data: Instance,
    group: wgpu::BindGroup,
    index: AtomicU32,
    page: Option<Page>,
    page_slot: AtomicU32,
}

struct GlassGpu {
    pipeline: wgpu::RenderPipeline,
    instances: wgpu::Buffer,
    pending: Vec<Instance>,
    pages: PageRenderer,
    page_count: usize,
}

impl GlassGpu {
    fn buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glass instances"),
            size,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::include_wgsl!("glass.wgsl"));
        // Match egui-wgpu's texture layout to reuse its texture + filtering sampler.
        let textures = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glass backdrop"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("glass"),
            bind_group_layouts: &[Some(&textures), Some(&textures)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("liquid glass"), layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader, entry_point: Some("vertex"), compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<Instance>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader, entry_point: Some("fragment"),
                compilation_options: wgpu::PipelineCompilationOptions {
                    constants: &[("srgb_target", format.is_srgb() as u8 as f64)],
                    ..Default::default()
                },
                targets: &[Some(wgpu::ColorTargetState {
                    format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            multiview_mask: None, cache: None,
        });
        Self {
            pipeline,
            instances: Self::buffer(device, 4096),
            pending: Vec::new(),
            pages: PageRenderer::new(device, &shader, textures),
            page_count: 0,
        }
    }
}

impl CallbackTrait for Glass {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &ScreenDescriptor,
        encoder: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let gpu = resources.get_mut::<GlassGpu>().unwrap();
        self.index
            .store(gpu.pending.len() as u32, Ordering::Relaxed);
        gpu.pending.push(self.data);
        if let Some(page) = &self.page {
            self.page_slot
                .store(gpu.page_count as u32, Ordering::Relaxed);
            gpu.pages
                .prepare(gpu.page_count, page, device, queue, encoder);
            gpu.page_count += 1;
        }
        Vec::new()
    }

    fn finish_prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _: &mut wgpu::CommandEncoder,
        resources: &mut CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        // egui finishes all prepares before the first finish_prepare: one small
        // upload for every panel, while individual draws retain egui's z-order.
        let gpu = resources.get_mut::<GlassGpu>().unwrap();
        if !gpu.pending.is_empty() {
            let bytes = bytemuck::cast_slice(&gpu.pending);
            if bytes.len() as u64 > gpu.instances.size() {
                gpu.instances = GlassGpu::buffer(device, bytes.len().next_power_of_two() as u64);
            }
            queue.write_buffer(&gpu.instances, 0, bytes);
            gpu.pending.clear();
            gpu.page_count = 0;
        }
        Vec::new()
    }

    fn paint(
        &self,
        _: PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        resources: &CallbackResources,
    ) {
        let gpu = resources.get::<GlassGpu>().unwrap();
        let index = self.index.load(Ordering::Relaxed);
        pass.set_pipeline(&gpu.pipeline);
        pass.set_bind_group(0, &self.group, &[]);
        let page = if self.page.is_some() {
            gpu.pages
                .group(self.page_slot.load(Ordering::Relaxed) as usize)
        } else {
            &self.group
        };
        pass.set_bind_group(1, page, &[]);
        pass.set_vertex_buffer(0, gpu.instances.slice(..));
        pass.draw(0..3, index..index + 1);
    }
}
