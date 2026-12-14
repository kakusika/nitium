//! GPU format-conversion blit (`Bgra8UnormSrgb` -> `Rgba8UnormSrgb`) and popup overlay
//! compositing for Slint's `wgpu` image import.
//!
//! Slint's `Image::try_from(wgpu::Texture)` only accepts `Rgba8Unorm` / `Rgba8UnormSrgb`,
//! whereas CEF OSR frames are typically `Bgra8UnormSrgb`. A single fullscreen triangle pass
//! performs the channel swizzle on the GPU, and optionally composites an active CEF popup
//! widget (`<select>` dropdown, date picker, etc.) on top with alpha blending.

use welding::wgpu;
use welding::PopupRect;

const BLIT_WGSL: &str = r#"
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) idx: u32) -> VsOut {
    var out: VsOut;
    let x = f32((idx << 1u) & 2u);
    let y = f32(idx & 2u);
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_sampler: sampler;

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    return textureSample(src_tex, src_sampler, in.uv);
}
"#;

pub(crate) struct PopupOverlay<'a> {
    pub view: &'a wgpu::TextureView,
    pub rect: PopupRect,
}

const RING_LEN: usize = 3;

pub(crate) struct RgbaBlitter {
    base_pipeline: wgpu::RenderPipeline,
    overlay_pipeline: wgpu::RenderPipeline,
    bind_group_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    ring_size: wgpu::Extent3d,
    ring: Vec<(wgpu::Texture, wgpu::TextureView)>,
    ring_cursor: usize,
}

impl RgbaBlitter {
    pub fn new(device: &wgpu::Device) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("nitium_cef_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_WGSL.into()),
        });

        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("nitium_cef_blit_bgl"),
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

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("nitium_cef_blit_layout"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let make_pipeline = |label: &str, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: wgpu::TextureFormat::Rgba8UnormSrgb,
                        blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        let base_pipeline = make_pipeline("nitium_cef_blit_pipeline", None);
        let overlay_pipeline = make_pipeline(
            "nitium_cef_overlay_pipeline",
            Some(wgpu::BlendState::ALPHA_BLENDING),
        );

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("nitium_cef_blit_sampler"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        Self {
            base_pipeline,
            overlay_pipeline,
            bind_group_layout,
            sampler,
            ring_size: wgpu::Extent3d::default(),
            ring: Vec::with_capacity(RING_LEN),
            ring_cursor: 0,
        }
    }

    fn make_bind_group(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("nitium_cef_blit_bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn acquire_target(
        &mut self,
        device: &wgpu::Device,
        size: wgpu::Extent3d,
    ) -> (wgpu::Texture, wgpu::TextureView) {
        if self.ring_size != size {
            self.ring.clear();
            self.ring_size = size;
            self.ring_cursor = 0;
        }
        if self.ring.len() < RING_LEN {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("nitium_cef_rgba8_frame"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8UnormSrgb,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            self.ring.push((tex.clone(), view.clone()));
            return (tex, view);
        }
        let idx = self.ring_cursor % self.ring.len();
        self.ring_cursor = (idx + 1) % self.ring.len();
        let (tex, view) = &self.ring[idx];
        (tex.clone(), view.clone())
    }

    /// Blits `src_view` into a pooled `Rgba8UnormSrgb` texture for Slint, optionally
    /// compositing a CEF popup widget overlay on top.
    pub fn composite_to_rgba8(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src_view: &wgpu::TextureView,
        size: wgpu::Extent3d,
        popup: Option<PopupOverlay<'_>>,
    ) -> wgpu::Texture {
        let (dst, dst_view) = self.acquire_target(device, size);

        let base_bg = self.make_bind_group(device, src_view);
        let overlay_bg = popup.as_ref().map(|p| self.make_bind_group(device, p.view));

        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("nitium_cef_blit_encoder"),
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("nitium_cef_blit_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                occlusion_query_set: None,
                timestamp_writes: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.base_pipeline);
            pass.set_bind_group(0, &base_bg, &[]);
            pass.draw(0..3, 0..1);

            if let (Some(popup), Some(bg)) = (popup, overlay_bg.as_ref()) {
                let x = popup.rect.x.max(0) as f32;
                let y = popup.rect.y.max(0) as f32;
                let max_w = (size.width as f32 - x).max(0.0);
                let max_h = (size.height as f32 - y).max(0.0);
                let w = (popup.rect.width as f32).min(max_w);
                let h = (popup.rect.height as f32).min(max_h);
                if w >= 1.0 && h >= 1.0 {
                    pass.set_viewport(x, y, w, h, 0.0, 1.0);
                    pass.set_pipeline(&self.overlay_pipeline);
                    pass.set_bind_group(0, bg, &[]);
                    pass.draw(0..3, 0..1);
                }
            }
        }
        queue.submit(std::iter::once(encoder.finish()));

        dst
    }
}
