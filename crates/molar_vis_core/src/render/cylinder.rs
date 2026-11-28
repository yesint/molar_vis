//! Cylinder impostor: one instance per **bond**, drawn as a camera-facing billboard
//! whose fragment shader ray-casts a **capsule** (finite cylinder + a hemispherical
//! cap at each end) and writes analytic depth. The two ends are the two bonded atoms
//! and the capsule is two-tone (colored by position along the axis), so a bond reads
//! as one smooth capped tube with VMD half-bond coloring — no separate atom sphere to
//! seam against (which showed as a dark "crescent" at end-on views).

use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct CylinderInstance {
    /// Start point (atom A), world space (nm).
    pub p0: [f32; 3],
    pub radius: f32,
    /// End point (atom B), world space (nm).
    pub p1: [f32; 3],
    /// RGBA8 packed color of the **p0 half** (h < mid); alpha carries the opacity.
    pub color: u32,
    /// RGBA8 packed color of the **p1 half** (h ≥ mid). Equal to `color` for a
    /// single-colored piece (e.g. a PBC dash stub).
    pub color1: u32,
    /// Packed material lighting (ambient|diffuse<<8|specular<<16|shininess<<24).
    pub mat: u32,
    /// Multi-order strand offset: `x` = signed slot (−1, 0, +1 …) and `y` = gap
    /// distance (nm). The shader shifts both endpoints by `slot * gap * perp`,
    /// where `perp` is the bond's screen-plane perpendicular computed per-frame
    /// from the camera, so the parallel strands of a double/triple/aromatic bond
    /// stay side-by-side and legible from any view angle (never collapsing edge-on).
    /// Single/Unspecified bonds use `[0, 0]` → the shift is a no-op.
    pub offset: [f32; 2],
    /// Centered tangent-circle positions and radii; all zero for a straight capsule.
    pub profile: [f32; 4],
    pub smoothing: f32,
    /// Fraction of bond length occupied by the color transition.
    pub color_blend: f32,
}

impl CylinderInstance {
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<CylinderInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &[
            wgpu::VertexAttribute { offset: 68, shader_location: 9, format: wgpu::VertexFormat::Float32 },
            wgpu::VertexAttribute { offset: 64, shader_location: 8, format: wgpu::VertexFormat::Float32 },
            wgpu::VertexAttribute {
                offset: 48,
                shader_location: 7,
                format: wgpu::VertexFormat::Float32x4,
            },
            wgpu::VertexAttribute {
                offset: 0,
                shader_location: 0,
                format: wgpu::VertexFormat::Float32x3,
            },
            wgpu::VertexAttribute {
                offset: 12,
                shader_location: 1,
                format: wgpu::VertexFormat::Float32,
            },
            wgpu::VertexAttribute {
                offset: 16,
                shader_location: 2,
                format: wgpu::VertexFormat::Float32x3,
            },
            // color (p0 half): u32 @location(3)
            wgpu::VertexAttribute {
                offset: 28,
                shader_location: 3,
                format: wgpu::VertexFormat::Uint32,
            },
            // color1 (p1 half): u32 @location(6)
            wgpu::VertexAttribute {
                offset: 32,
                shader_location: 6,
                format: wgpu::VertexFormat::Uint32,
            },
            // mat: u32 @location(4)
            wgpu::VertexAttribute {
                offset: 36,
                shader_location: 4,
                format: wgpu::VertexFormat::Uint32,
            },
            // offset: vec2<f32> @location(5) — [slot, gap_nm] for multi-order bonds
            wgpu::VertexAttribute {
                offset: 40,
                shader_location: 5,
                format: wgpu::VertexFormat::Float32x2,
            },
        ],
    };
}

pub fn build_pipeline(
    device: &wgpu::Device,
    depth_format: wgpu::TextureFormat,
    camera_bgl: &wgpu::BindGroupLayout,
    envelope_bgl: Option<&wgpu::BindGroupLayout>,
    targets: &[Option<wgpu::ColorTargetState>],
    depth_write: bool,
    depth_compare: wgpu::CompareFunction,
    fs_entry: &str,
    early_z: bool,
    precompiled: Option<&wgpu::ShaderModule>,
) -> wgpu::RenderPipeline {
    let _timing = crate::performance::span("pipeline-cylinder");
    let owned_shader;
    let shader = if let Some(shader) = precompiled { shader } else {
        owned_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("cylinder-shader"),
            source: wgpu::ShaderSource::Wgsl(super::inject_early_z(
                &super::envelope::shader(include_str!("shaders/cylinder.wgsl"), envelope_bgl.is_some()),
                early_z,
            )),
        });
        &owned_shader
    };

    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("cylinder-pipeline-layout"),
        bind_group_layouts: &std::iter::once(Some(camera_bgl)).chain(envelope_bgl.map(Some)).collect::<Vec<_>>(),
        immediate_size: 0,
    });

    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("cylinder-pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            buffers: &[CylinderInstance::LAYOUT],
            compilation_options: Default::default(),
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: depth_format,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(depth_compare),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fs_entry),
            targets,
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}
