//! Re-rasterize each labeled object's actual geometry against the opaque scene
//! depth. Each mask is independent, so coincident and transparent objects can
//! contribute to several labels at the same sample.
use super::*;
use crate::{labels::Footprint, scene::RepId};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

const PACKED_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

pub(super) struct Pipelines {
    pack: wgpu::RenderPipeline,
    point: wgpu::RenderPipeline,
    sphere: wgpu::RenderPipeline,
    cylinder: wgpu::RenderPipeline,
    line: wgpu::RenderPipeline,
    mesh: wgpu::RenderPipeline,
    path: wgpu::RenderPipeline,
}

impl Pipelines {
    fn new(
        device: &wgpu::Device,
        cam: &wgpu::BindGroupLayout,
        env: Option<&wgpu::BindGroupLayout>,
    ) -> Self {
        // Accumulate remaining transmittance in a white mask wherever the shader
        // survives clipping, fragment discard and the read-only depth test.
        let transmittance = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Zero,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        };
        let targets = &[
            Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: Some(wgpu::BlendState { color: transmittance, alpha: transmittance }),
                write_mask: wgpu::ColorWrites::RED,
            }),
            None,
        ];
        let cmp = wgpu::CompareFunction::LessEqual;
        Self {
            pack: packing_pipeline(device),
            point: point::build_pipeline(
                device,
                DEPTH_FORMAT,
                cam,
                targets,
                false,
                cmp,
                "fs_main",
                None,
            ),
            sphere: sphere::build_pipeline(
                device,
                DEPTH_FORMAT,
                cam,
                env,
                targets,
                false,
                cmp,
                "fs_main",
                false,
                None,
            ),
            cylinder: cylinder::build_pipeline(
                device,
                DEPTH_FORMAT,
                cam,
                env,
                targets,
                false,
                cmp,
                "fs_main",
                false,
                None,
            ),
            line: line::build_pipeline(
                device,
                DEPTH_FORMAT,
                cam,
                targets,
                false,
                cmp,
                "fs_main",
                None,
            ),
            mesh: mesh::build_pipeline(
                device,
                DEPTH_FORMAT,
                cam,
                targets,
                false,
                cmp,
                "fs_main",
                None,
            ),
            path: mesh::build_pipeline(
                device,
                DEPTH_FORMAT,
                cam,
                targets,
                false,
                cmp,
                "fs_path_main",
                None,
            ),
        }
    }
}

fn packing_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("label-mask-pack"),
        source: wgpu::ShaderSource::Wgsl(include_str!("shaders/label_mask_pack.wgsl").into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("label-mask-pack"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &[],
            compilation_options: Default::default(),
        },
        primitive: Default::default(),
        multisample: Default::default(),
        depth_stencil: None,
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(PACKED_FORMAT.into())],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

struct MaskTargets {
    coverage: wgpu::TextureView,
    packed: wgpu::TextureView,
    pack_input: wgpu::BindGroup,
    stride: u32,
}

impl MaskTargets {
    fn new(
        device: &wgpu::Device,
        pipeline: &wgpu::RenderPipeline,
        coverage: wgpu::TextureView,
    ) -> Self {
        let size = coverage.texture().size();
        let words = size.width.div_ceil(32);
        let packed = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("packed-label-mask"),
                size: wgpu::Extent3d { width: words, ..size },
                format: PACKED_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let pack_input = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("label-mask-pack-input"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&coverage),
            }],
        });
        Self {
            coverage,
            packed,
            pack_input,
            stride: (words * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT),
        }
    }

    fn pack_and_copy(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        pipeline: &wgpu::RenderPipeline,
        buffer: &wgpu::Buffer,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("pack-label-mask"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.packed,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.pack_input, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        let packed = self.packed.texture();
        encoder.copy_texture_to_buffer(
            packed.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(self.stride),
                    rows_per_image: None,
                },
            },
            packed.size(),
        );
    }
}

fn needs_mask(rep: &crate::scene::Representation) -> bool {
    rep.visible
        && rep.gpu.has_geometry()
        && rep.label.as_ref().is_some_and(|label| {
            matches!(label.position, crate::labels::LabelPosition::Automatic { .. })
        })
}

struct Readback {
    owner: RepId,
    buffer: wgpu::Buffer,
    result: Receiver<Result<(), wgpu::BufferAsyncError>>,
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Default)]
pub(crate) struct LabelMasks {
    footprints: HashMap<RepId, Footprint>,
    target: Option<MaskTargets>,
    pending: Vec<Readback>,
    available: Vec<wgpu::Buffer>,
    dirty: bool,
}

impl LabelMasks {
    pub(crate) fn get(&self, id: &RepId) -> Option<&Footprint> {
        self.footprints.get(id)
    }

    pub(crate) fn prepare(&mut self, scene: &Scene, changed: bool) -> bool {
        if changed {
            self.dirty =
                scene.molecules.iter().filter(|m| m.visible).flat_map(|m| &m.reps).any(needs_mask);
            if !self.dirty {
                self.footprints.clear();
                self.target = None;
                self.pending.clear();
                self.available.clear();
            }
        }
        self.requested()
    }

    pub(crate) fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(super) fn requested(&self) -> bool {
        self.dirty && self.pending.is_empty()
    }

    /// Native wgpu can finish the mask in the same frame as the scene. The
    /// browser completes maps on its event loop. Coalesce changes that arrive
    /// during a map and request another frame until the latest view is ready.
    pub(crate) fn collect(&mut self, device: &wgpu::Device) -> bool {
        if self.pending.is_empty() {
            return self.dirty;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(e) = device.poll(wgpu::PollType::wait_indefinitely()) {
            log::warn!("Could not read label masks: {e}");
            self.pending.clear();
            return false;
        }
        #[cfg(target_arch = "wasm32")]
        let _ = device;
        self.collect_ready()
    }

    pub(super) fn maps_ready(&self) -> bool {
        self.pending.iter().all(|r| r.ready.load(std::sync::atomic::Ordering::Acquire))
    }

    pub(super) fn collect_ready(&mut self) -> bool {
        let Some(target) = self.target.as_ref() else { return false };
        let texture = target.coverage.texture();
        let size = [texture.width(), texture.height()];
        let stride = target.stride as usize;
        self.pending.retain(|read| {
            match read.result.try_recv() {
                Ok(Ok(())) => {
                    {
                        let data = read.buffer.slice(..).get_mapped_range();
                        let mask = self.footprints.entry(read.owner).or_default();
                        if !mask.update_from_packed_mask(size, stride, &data) {
                            self.footprints.remove(&read.owner);
                        }
                    }
                    read.buffer.unmap();
                    self.available.push(read.buffer.clone());
                }
                Ok(Err(e)) => log::warn!("Could not read label mask: {e}"),
                Err(TryRecvError::Disconnected) => log::warn!("Label mask readback interrupted"),
                Err(TryRecvError::Empty) => return true,
            }
            false
        });
        !self.pending.is_empty() || self.dirty
    }
}

impl SceneRenderer {
    pub(super) fn encode_label_masks(
        &mut self,
        rs: &RenderState,
        encoder: &mut wgpu::CommandEncoder,
        scene: &Scene,
        images: &[Vec<Vec<u32>>],
    ) {
        let [width, height] = self.targets.size;
        let extent = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let state = &mut self.label_masks;
        state.dirty = false;
        state.footprints.retain(|id, _| {
            scene
                .molecules
                .iter()
                .filter(|m| m.visible)
                .flat_map(|m| &m.reps)
                .any(|r| r.id == *id && needs_mask(r))
        });
        let pipes = self.label_pipelines.get_or_insert_with(|| {
            Pipelines::new(&rs.device, &self.camera_bgl, self.envelope_bgl.as_ref())
        });
        if state.target.as_ref().is_none_or(|t| t.coverage.texture().size() != extent) {
            let coverage = rs
                .device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("label-coverage"),
                    size: extent,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            state.target = Some(MaskTargets::new(&rs.device, &pipes.pack, coverage));
        }
        let target = state.target.as_ref().unwrap();
        let bytes = u64::from(target.stride) * u64::from(height);
        for (mi, mol) in scene.molecules.iter().enumerate().filter(|(_, m)| m.visible) {
            for (ri, rep) in mol.reps.iter().enumerate().filter(|(_, r)| needs_mask(r)) {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("label-coverage"),
                    color_attachments: &[
                        Some(wgpu::RenderPassColorAttachment {
                            view: &target.coverage,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                        None,
                    ],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.targets.depth_view,
                        depth_ops: None,
                        stencil_ops: None,
                    }),
                    ..Default::default()
                });
                if let Some(env) = rep.gpu.envelope.as_ref().or(self.empty_envelope.as_ref()) {
                    pass.set_bind_group(1, &env.binding, &[]);
                }
                for &cam in &images[mi][ri] {
                    pass.set_bind_group(0, &self.camera_bind_group, &[cam * CAMERA_STRIDE as u32]);
                    rep.gpu.draw_primitives(
                        &mut pass,
                        &pipes.point,
                        &pipes.sphere,
                        &pipes.cylinder,
                        &pipes.line,
                    );
                    rep.gpu.draw_mesh(
                        &mut pass,
                        if rep.params.has_glowing_path() { &pipes.path } else { &pipes.mesh },
                    );
                }
                drop(pass);
                let buffer =
                    state.available.pop().filter(|b| b.size() == bytes).unwrap_or_else(|| {
                        rs.device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some("label-coverage-readback"),
                            size: bytes,
                            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        })
                    });
                target.pack_and_copy(encoder, &pipes.pack, &buffer);
                let (send, result) = channel();
                let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let flag = ready.clone();
                encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Read, .., move |r| {
                    let _ = send.send(r);
                    flag.store(true, std::sync::atomic::Ordering::Release);
                });
                state.pending.push(Readback { owner: rep.id, buffer, result, ready });
            }
        }
        state.available.clear();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::{
        camera::Camera, geometry::RepKind, labels::Label, material::Material, scene::Representation,
    };

    #[test]
    #[ignore = "requires a wgpu adapter"]
    fn packed_label_mask_preserves_every_covered_sample() {
        let rs = test_gpu();
        let size = wgpu::Extent3d { width: 2053, height: 7, depth_or_array_layers: 1 };
        let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            format: FORMAT,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            view_formats: &[],
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        });
        let mut pixels = vec![255; (size.width * size.height) as usize];
        for (y, row) in pixels.chunks_exact_mut(size.width as usize).enumerate() {
            for (x, pixel) in row.iter_mut().enumerate() {
                *pixel = match y {
                    0 => 255,
                    1 => 0,
                    2 => x as u8,
                    _ if (x + y) % 3 == 0 => 254,
                    _ => 255,
                };
            }
        }
        rs.queue.write_texture(
            texture.as_image_copy(),
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width),
                rows_per_image: None,
            },
            size,
        );
        let pipeline = packing_pipeline(&rs.device);
        let target =
            MaskTargets::new(&rs.device, &pipeline, texture.create_view(&Default::default()));
        let readback = rs.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(target.stride) * u64::from(size.height),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = rs.device.create_command_encoder(&Default::default());
        target.pack_and_copy(&mut encoder, &pipeline, &readback);
        let (send, result) = channel();
        encoder.map_buffer_on_submit(&readback, wgpu::MapMode::Read, .., move |r| {
            send.send(r).unwrap()
        });
        rs.queue.submit([encoder.finish()]);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        result.recv().unwrap().unwrap();
        let data = readback.slice(..).get_mapped_range();
        for (src, packed) in
            pixels.chunks_exact(size.width as usize).zip(data.chunks_exact(target.stride as usize))
        {
            for x in 0..size.width.next_multiple_of(32) as usize {
                assert_eq!(
                    packed[x / 8] & (1 << (x % 8)) != 0,
                    src.get(x).is_some_and(|&p| p < 255)
                );
            }
        }
    }

    #[test]
    #[ignore = "requires a wgpu adapter"]
    fn label_mask_uses_scene_depth_and_keeps_coincident_labels() {
        let rs = test_gpu();
        let mut renderer = SceneRenderer::new(&rs, &Default::default());
        let camera = Camera::default();
        let mut scene = Scene::default();
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/2lao.pdb"
        )))
        .unwrap();
        scene.add(raw, &Default::default());
        let sphere = |z, radius| {
            let mut r = Representation::new(RepKind::Vdw);
            r.label = Some(Label::new("atom".into()));
            r.gpu = renderer.upload(
                &rs,
                &GeometryData {
                    spheres: vec![SphereInstance {
                        center: [0.0, 0.0, z],
                        radius,
                        color: 0xffffffff,
                        mat: Material::Opaque.pack_lighting(),
                        pick: [0; 2],
                    }],
                    ..Default::default()
                },
            );
            r
        };
        let reps = vec![sphere(-0.5, 0.15), sphere(0.5, 0.3), sphere(0.5, 0.3)];
        let ids: Vec<_> = reps.iter().map(|r| r.id).collect();
        scene.molecules[0].reps = reps;
        let mut render = |scene: &Scene| {
            assert!(renderer.label_masks.prepare(scene, true));
            renderer.render_scene(
                &rs,
                [91, 83],
                camera.view(),
                camera.proj(91.0 / 83.0),
                camera.is_perspective(),
                camera.cue_uniform(),
                camera.ao_uniform(),
                camera.shadow_uniform(),
                camera.background,
                camera.eye_depth_range(),
                1.0,
                scene,
            );
            assert!(!renderer.label_masks.collect(&rs.device));
            ids.iter().map(|id| renderer.label_masks.get(id).is_some()).collect::<Vec<_>>()
        };
        assert_eq!(render(&scene), [false, true, true]);
        scene.molecules[0].reps[1].visible = false;
        scene.molecules[0].reps[2].visible = false;
        assert_eq!(render(&scene), [true, false, false]);
    }
}
