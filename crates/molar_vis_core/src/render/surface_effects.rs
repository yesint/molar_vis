//! Optional exterior strokes and emissive bloom. Both renderers use the same
//! composition pass, after shading and transparency and before UI overlays.
use super::*;

pub(super) const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;

fn image(device: &wgpu::Device, size: [u32; 2], format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages) -> wgpu::TextureView {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("surface-effects"),
        size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format, usage, view_formats: &[],
    }).create_view(&Default::default())
}

struct Bloom {
    reduce: wgpu::RenderPipeline,
    horizontal: wgpu::RenderPipeline,
    vertical: wgpu::RenderPipeline,
    light: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
}

pub(super) struct Overlay {
    shader: wgpu::ShaderModule,
    format: wgpu::TextureFormat,
    settings: wgpu::Buffer,
    ink: wgpu::RenderPipeline,
    outlines: wgpu::Buffer,
    bloom: Option<Bloom>,
    pub mask: wgpu::TextureView,
    size: [u32; 2],
    blur: Option<[wgpu::TextureView; 2]>,
    depth: Option<wgpu::TextureView>,
    trace: bool,
}

impl Overlay {
    fn pipeline(device: &wgpu::Device, module: &wgpu::ShaderModule, entry: &str,
        format: wgpu::TextureFormat) -> wgpu::RenderPipeline {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(entry), layout: None,
            vertex: wgpu::VertexState {
                module, entry_point: Some("vs_main"), buffers: &[], compilation_options: Default::default(),
            },
            primitive: Default::default(), depth_stencil: None, multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module, entry_point: Some(entry), compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format, write_mask: wgpu::ColorWrites::ALL,
                    blend: matches!(entry, "fs_ink" | "fs_light" | "fs_depth_ink").then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                })],
            }),
            multiview_mask: None, cache: None,
        })
    }

    fn mask(device: &wgpu::Device, size: [u32; 2], trace: bool) -> wgpu::TextureView {
        let write = if trace { wgpu::TextureUsages::STORAGE_BINDING } else { wgpu::TextureUsages::RENDER_ATTACHMENT };
        image(device, size, MASK_FORMAT, write | wgpu::TextureUsages::TEXTURE_BINDING)
    }

    fn resources(device: &wgpu::Device) -> (wgpu::ShaderModule, wgpu::Buffer) {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("surface-effects"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/surface_effects.wgsl").into()),
        });
        let settings = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("effect-settings"), size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        (shader, settings)
    }

    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat, size: [u32; 2], trace: bool) -> Self {
        let (shader, settings) = Self::resources(device);
        Self {
            ink: Self::pipeline(device, &shader, "fs_ink", format),
            outlines: Self::outline_buffer(device, 1),
            settings, format, shader, mask: Self::mask(device, size, trace),
            size, trace, blur: None, depth: None, bloom: None,
        }
    }

    fn outline_buffer(device: &wgpu::Device, count: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("representation-outlines"), size: 4 * count as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    pub fn prepare(&mut self, rs: &RenderState, size: [u32; 2], outlines: &[u32], scale: u32, glow: bool, transparent_bg: bool) {
        let device = &rs.device;
        let width = outlines.iter().map(|w| w >> 24).max().unwrap_or(0);
        if width > 0 {
            if self.outlines.size() < outlines.len() as u64 * 4 {
                self.outlines = Self::outline_buffer(device, outlines.len());
            }
            rs.queue.write_buffer(&self.outlines, 0, bytemuck::cast_slice(outlines));
        }
        if size != self.size {
            self.size = size;
            self.mask = Self::mask(device, size, self.trace);
            self.depth = None;
            self.blur = None;
        }
        if !self.trace {
            self.depth.get_or_insert_with(|| image(device, size, DEPTH_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT));
        }
        if glow {
            self.bloom.get_or_insert_with(|| Bloom {
                reduce: Self::pipeline(device, &self.shader, "fs_reduce", NORMAL_FORMAT),
                horizontal: Self::pipeline(device, &self.shader, "fs_horizontal", NORMAL_FORMAT),
                vertical: Self::pipeline(device, &self.shader, "fs_vertical", NORMAL_FORMAT),
                light: Self::pipeline(device, &self.shader, "fs_light", self.format),
                sampler: device.create_sampler(&wgpu::SamplerDescriptor {
                    mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear,
                    ..Default::default()
                }),
            });
            let reduced = size.map(|n| n.div_ceil(2 * scale));
            if self.blur.as_ref().is_none_or(|[v, _]| v.texture().width() != reduced[0] || v.texture().height() != reduced[1]) {
                self.blur = Some(std::array::from_fn(|_| image(device, reduced, NORMAL_FORMAT,
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING)));
            }
        } else {
            self.blur = None;
        }
        rs.queue.write_buffer(&self.settings, 0, bytemuck::cast_slice(&[width * scale, scale, u32::from(transparent_bg), u32::from(self.format.is_srgb())]));
    }

    pub fn composite(&self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView) {
        let mask = wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&self.mask) };
        let settings = wgpu::BindGroupEntry { binding: 1, resource: self.settings.as_entire_binding() };
        let outlines = wgpu::BindGroupEntry { binding: 5, resource: self.outlines.as_entire_binding() };
        if let (Some(bloom), Some([a, b])) = (&self.bloom, &self.blur) {
            let clear = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
            fullscreen(device, encoder, &bloom.reduce, a, &[mask.clone(), settings.clone()], clear);
            for (pipeline, input, output) in [(&bloom.horizontal, a, b), (&bloom.vertical, b, a)] {
                fullscreen(device, encoder, pipeline, output, &[
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(input) },
                ], clear);
            }
            fullscreen(device, encoder, &bloom.light, target, &[mask, settings, outlines,
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(a) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(&bloom.sampler) },
            ], wgpu::LoadOp::Load);
        } else {
            fullscreen(device, encoder, &self.ink, target, &[mask, settings, outlines], wgpu::LoadOp::Load);
        }
    }
}

fn fullscreen(device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder,
    pipeline: &wgpu::RenderPipeline, output: &wgpu::TextureView, entries: &[wgpu::BindGroupEntry],
    load: wgpu::LoadOp<wgpu::Color>) {
    let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("surface-effects"), layout: &pipeline.get_bind_group_layout(0), entries,
    });
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("surface-effects"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: output, depth_slice: None, resolve_target: None,
            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
        })],
        ..Default::default()
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &group, &[]);
    pass.draw(0..3, 0..1);
}

// A single opaque representation can reuse its depth buffer. All other
// scenes need a mask only when a visible material requests an effect.
#[derive(Default)]
pub(super) struct Effects {
    glow: bool,
    emission: bool,
    pub mask: bool,
    pub depth_outline: u32,
}

pub(super) fn effects(scene: &Scene, transparent: bool) -> Effects {
    let mut fx = Effects::default();
    let mut count = 0;
    let mut outline = 0;
    let mut inspect = |mat: crate::material::Material| {
        count += 1;
        let word = mat.light_word();
        fx.glow |= word & 0x00ff_0000 != 0;
        fx.emission |= word >> 24 != 0;
        outline = outline.max(mat.outline_word());
    };
    let mut boxes = false;
    for mol in scene.molecules.iter().filter(|m| m.visible) {
        boxes |= mol.box_gpu.lines.is_some() && (mol.show_box || mol.reps.iter().any(|r| r.visible && r.periodic.show_box));
        for r in mol.reps.iter().filter(|r| r.visible && !r.params.has_glowing_path()) { inspect(r.material); }
        for m in mol.meshes.iter().filter(|m| m.state.visible) { inspect(m.state.material); }
    }
    // A lone emitter has no other surface to illuminate in raster mode.
    fx.emission &= count > 1;
    if count == 1 && !transparent && !boxes && !fx.glow {
        fx.depth_outline = outline;
    } else {
        fx.mask = outline != 0 || fx.glow || fx.emission;
    }
    fx
}

pub(super) struct DepthOutline {
    pipeline: wgpu::RenderPipeline,
    settings: wgpu::Buffer,
}

impl DepthOutline {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let (shader, settings) = Overlay::resources(device);
        Self { pipeline: Overlay::pipeline(device, &shader, "fs_depth_ink", format), settings }
    }

    pub fn draw(&self, rs: &RenderState, encoder: &mut wgpu::CommandEncoder, depth: &wgpu::TextureView,
        target: &wgpu::TextureView, outline: u32, scale: u32) {
        rs.queue.write_buffer(&self.settings, 0, bytemuck::cast_slice(&[(outline >> 24) * scale, scale, outline, u32::from(target.texture().format().is_srgb())]));
        fullscreen(&rs.device, encoder, &self.pipeline, target, &[
            wgpu::BindGroupEntry { binding: 1, resource: self.settings.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(depth) },
        ], wgpu::LoadOp::Load);
    }
}

pub(super) struct RasterMask {
    layout: wgpu::BindGroupLayout,
    lights: wgpu::Buffer,
    sphere: wgpu::RenderPipeline,
    cylinder: wgpu::RenderPipeline,
    line: wgpu::RenderPipeline,
    mesh: wgpu::RenderPipeline,
    cartoon_light: wgpu::RenderPipeline,
    point: wgpu::RenderPipeline,
}

impl RasterMask {
    fn new(device: &wgpu::Device, env: Option<&wgpu::BindGroupLayout>) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("emission-mask"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true, min_binding_size: camera_binding_size() },
                count: None,
            }, emitters::layout(wgpu::ShaderStages::VERTEX_FRAGMENT)],
        });
        let cam = &layout;
        let colors = &[Some(wgpu::ColorTargetState {
            format: MASK_FORMAT, blend: None, write_mask: wgpu::ColorWrites::ALL,
        })];
        let cmp = wgpu::CompareFunction::Less;
        Self {
            sphere: sphere::build_pipeline(device, DEPTH_FORMAT, cam, env, colors, true, cmp, "fs_mask", false, None),
            cylinder: cylinder::build_pipeline(device, DEPTH_FORMAT, cam, env, colors, true, cmp, "fs_mask", false, None),
            point: point::build_pipeline(device, DEPTH_FORMAT, cam, colors, true, cmp, "fs_mask", None),
            line: line::build_pipeline(device, DEPTH_FORMAT, cam, colors, true, cmp, "fs_mask", None),
            mesh: mesh::build_pipeline(device, DEPTH_FORMAT, cam, colors, true, cmp, "fs_mask", None),
            cartoon_light: mesh::build_pipeline(device, DEPTH_FORMAT, cam, colors, true, cmp, "fs_cartoon_light", None),
            layout, lights: emitters::buffer(device),
        }
    }
}

pub(super) struct Draws<'a> {
    items: Vec<(&'a RepGpu, u32, bool)>,
    outlines: Vec<u32>,
    lights: emitters::Samples,
}

// One uniform per visible representation and image. Keep the usual camera
// indices unchanged for the main pass, box, picking and label placement.
pub(super) fn draws<'a>(scene: &'a Scene, images: &[Vec<Vec<u32>>], cameras: &mut Vec<CameraUniform>)
    -> Draws<'a> {
    let mut draws = Vec::new();
    let mut outlines = Vec::new();
    let mut lights = emitters::Samples::default();
    let mut add = |gpu: &'a RepGpu, material: crate::material::Material, indices: &[u32], cartoon: bool| {
        outlines.push(material.outline_word());
        let word = material.light_word();
        // Keep the uniform exactly representable. An emission-only source needs
        // a nonzero tag so it does not receive its own reflected light.
        let mask_word = (word & 0x00ff_ffff).max(u32::from(word != 0));
        for &idx in indices {
            let mut camera = cameras[idx as usize];
            camera.depth_range[2] = outlines.len() as f32;
            camera.depth_range[3] = mask_word as f32;
            draws.push((gpu, cameras.len() as u32, cartoon && word == 0));
            cameras.push(camera);
        }
    };
    for (mol, indices) in scene.molecules.iter().zip(images).filter(|(m, _)| m.visible) {
        for (rep, imgs) in mol.reps.iter().zip(indices) {
            if rep.visible && !rep.params.has_glowing_path() {
                add(&rep.gpu, rep.material, imgs, rep.kind == crate::geometry::RepKind::Cartoon);
                if rep.material.emits() {
                    let samples = rep.gpu.emitters.get_or_init(|| rep.displayed_geometry()
                        .map(emitters::Samples::from_geometry).unwrap_or_default());
                    if let Some([a, b, c]) = mol.lattice_vectors() {
                        for offset in rep.periodic.offsets(a, b, c) {
                            lights.append(samples, rep.material, offset);
                        }
                    } else {
                        lights.append(samples, rep.material, Vec3::ZERO);
                    }
                }
            }
        }
        for mesh in mol.meshes.iter().filter(|m| m.state.visible) {
            add(&mesh.gpu, mesh.state.material, &[0], false);
            if mesh.state.material.emits() {
                let samples = mesh.gpu.emitters.get_or_init(||
                    emitters::Samples::from_geometry(mesh.draw_geometry().as_ref()));
                lights.append(samples, mesh.state.material, Vec3::ZERO);
            }
        }
    }
    Draws { items: draws, outlines, lights }
}

impl SceneRenderer {
    pub(super) fn surface_effects(&mut self, rs: &RenderState, encoder: &mut wgpu::CommandEncoder,
        draws: &Draws<'_>, view: Mat4, scale: u32, effects: Effects, transparent_bg: bool) {
        let device = &rs.device;
        let size = self.targets.size;
        let pipes = self.mask_pipelines.get_or_insert_with(||
            RasterMask::new(device, self.envelope_bgl.as_ref()));
        draws.lights.upload(&rs.queue, &pipes.lights, view);
        let bindings = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("emission-mask"), layout: &pipes.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &self.camera_buf, offset: 0, size: camera_binding_size(),
                }) },
                wgpu::BindGroupEntry { binding: 11, resource: pipes.lights.as_entire_binding() },
            ],
        });
        let fx = self.overlay.get_or_insert_with(|| Overlay::new(device, self.color_format, size, false));
        fx.prepare(rs, size, &draws.outlines, scale, effects.glow, transparent_bg);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("visible-representations"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &fx.mask, resolve_target: None, depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: fx.depth.as_ref().unwrap(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            for &(gpu, cam, cartoon) in &draws.items {
                if let Some(env) = gpu.envelope.as_ref().or(self.empty_envelope.as_ref()) {
                    pass.set_bind_group(1, &env.binding, &[]);
                }
                pass.set_bind_group(0, &bindings, &[cam * CAMERA_STRIDE as u32]);
                gpu.draw_primitives(&mut pass, &pipes.point, &pipes.sphere, &pipes.cylinder, &pipes.line);
                gpu.draw_mesh(&mut pass, if effects.emission && cartoon { &pipes.cartoon_light } else { &pipes.mesh });
            }
        }
        fx.composite(device, encoder, &self.targets.color_view);
    }
}
