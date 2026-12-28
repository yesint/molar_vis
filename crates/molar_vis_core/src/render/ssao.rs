//! Resolve lighting on visible opaque surfaces using depth and surface records.

use bytemuck::{Pod, Zeroable};
use glam::Mat4;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct SsaoUniform {
    pub proj: [[f32; 4]; 4],
    pub inv_proj: [[f32; 4]; 4],
    /// View space → light clip space (`light_proj · light_view · inv_view`), for
    /// the deferred shadow test.
    pub shadow_matrix: [[f32; 4]; 4],
    /// `[radius, bias, ambient AO weight, perspective(1/0)]`.
    pub params: [f32; 4],
    /// `[render_w, render_h, shadow filter radius, diffuse AO weight]` (SSAA target size in
    /// pixels; the filter radius is a fraction of the shadow-map width).
    pub misc: [f32; 4],
    /// `[strength, bias, _, softness]` for the cast-shadow test. Zero strength disables it.
    pub shadow_params: [f32; 4],
    /// Depth-cue `[near, far, strength, mode]`, as in `CameraUniform::cue`.
    pub cue: [f32; 4],
    /// `[transparent-background fog fade (1/0), occlusion step, _, _]`. The step is the
    /// distance in pixels between AO/shadow samples; 1 calculates every pixel.
    pub fog: [f32; 4],
    pub lighting: super::LightingFrame,
    pub fog_color: [f32; 4],
}

impl SsaoUniform {
    /// `ao` is `[radius, bias, ambient weight, diffuse weight]`, `shadow` is `[strength, bias,
    /// _, softness]`, as in `Camera::shadow_uniform`. `cue` is the depth cue;
    /// `fog_fade` makes the pass fade coverage by it (transparent background).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        proj: Mat4,
        perspective: bool,
        ao: [f32; 4],
        shadow_matrix: Mat4,
        shadow: [f32; 4],
        render_size: [u32; 2],
        shadow_filter: f32,
        cue: [f32; 4],
        fog_fade: bool,
        occlusion_step: u32,
        lighting: super::LightingFrame,
        fog_color: [f32; 4],
    ) -> Self {
        Self {
            proj: proj.to_cols_array_2d(),
            inv_proj: proj.inverse().to_cols_array_2d(),
            shadow_matrix: shadow_matrix.to_cols_array_2d(),
            params: [ao[0], ao[1], ao[2], if perspective { 1.0 } else { 0.0 }],
            misc: [render_size[0] as f32, render_size[1] as f32, shadow_filter, ao[3]],
            shadow_params: shadow,
            cue,
            lighting,
            fog_color,
            fog: [if fog_fade { 1.0 } else { 0.0 }, occlusion_step as f32, 0.0, 0.0],
        }
    }
}

/// Bind group 0: the scene depth texture + the SSAO uniform + the shadow map
/// (depth) and its comparison sampler.
pub fn bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("ssao-bgl"),
        entries: &[
            super::emitters::layout(wgpu::ShaderStages::FRAGMENT),
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            // Shadow map (depth) + comparison sampler.
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

/// AO coverage and key visibility, one value for each window pixel.
const OCCLUSION_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg16Float;

fn occlusion_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("occlusion-bgl"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    })
}

/// The occlusion pass and its target. The lighting pass always binds the target, so a
/// 1×1 texture stands in while the pass does not run.
pub(super) struct Occlusion {
    pipeline: wgpu::RenderPipeline,
    view: wgpu::TextureView,
    pub binding: wgpu::BindGroup,
}

impl Occlusion {
    pub fn new(device: &wgpu::Device, scene_bgl: &wgpu::BindGroupLayout) -> Self {
        let source = super::lit_shader_source(include_str!("shaders/ssao.wgsl"));
        let pipeline = fullscreen_pipeline(device, OCCLUSION_FORMAT, &[Some(scene_bgl)], &source, "fs_occlusion");
        let (view, binding) = Self::target(device, [1, 1]);
        Self { pipeline, view, binding }
    }

    fn target(device: &wgpu::Device, size: [u32; 2]) -> (wgpu::TextureView, wgpu::BindGroup) {
        let view = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("occlusion"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: OCCLUSION_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }).create_view(&Default::default());
        let binding = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("occlusion"),
            layout: &occlusion_layout(device),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        (view, binding)
    }

    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        scene: &wgpu::BindGroup,
        render_size: [u32; 2],
        step: u32,
        timestamp_writes: Option<wgpu::RenderPassTimestampWrites<'_>>,
    ) {
        let size = render_size.map(|n| n.div_ceil(step));
        let current = self.view.texture();
        if [current.width(), current.height()] != size {
            (self.view, self.binding) = Self::target(device, size);
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("occlusion-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, scene, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Resolve opaque shading.
pub fn build_pipeline(
    device: &wgpu::Device,
    color_format: wgpu::TextureFormat,
    bgl: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    build_pipeline_with_source(device, color_format, bgl,
        &super::lit_shader_source(include_str!("shaders/ssao.wgsl")))
}

pub(super) fn build_pipeline_with_source(
    device: &wgpu::Device,
    color_format: wgpu::TextureFormat,
    bgl: &wgpu::BindGroupLayout,
    source: &str,
) -> wgpu::RenderPipeline {
    fullscreen_pipeline(device, color_format, &[Some(bgl), Some(&occlusion_layout(device))], source, "fs_main")
}

fn fullscreen_pipeline(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    layouts: &[Option<&wgpu::BindGroupLayout>],
    source: &str,
    entry: &str,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("ssao-shader"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("ssao-layout"),
        bind_group_layouts: layouts,
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("ssao-pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(entry),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}
