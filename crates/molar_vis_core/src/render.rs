//! GPU rendering of the molecular scene.
//!
//! Strategy A: the 3D scene is rendered into our *own* offscreen color +
//! `Depth32Float` targets, then composited into the egui frame as a registered
//! texture (`egui::Image`). egui's own render pass has no depth attachment, so
//! this is what gives us full control of depth — required for the ray-cast
//! impostors, whose fragment shaders write analytic depth and must occlude
//! correctly against each other (and later the cartoon mesh).

#[cfg(all(test, not(target_arch = "wasm32")))]
mod appearance_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod camera_audit_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn test_gpu() -> RenderState { appearance_tests::gpu() }
mod background;
pub(crate) mod bond_profile;
mod camera_uniform;
mod chunks;
mod cylinder;
mod envelope;
mod emitters;
mod label_masks;
mod capture_labels;
use capture_labels::{CaptureLabels, CaptureLabelPool};
mod line;
mod mesh;
mod point;
mod raytrace;
mod shadow;
mod sphere;
mod lighting;
use lighting::LightingFrame;
mod ssao;
mod surface_effects;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod unobstructed;

pub use cylinder::CylinderInstance;
pub use line::LineVertex;
pub use mesh::MeshVertex;
pub use point::PointInstance;
#[cfg(not(target_arch = "wasm32"))]
pub use mesh::PickVertex;
pub use sphere::SphereInstance;

use background::BgUniform;
use camera_uniform::CameraUniform;
use ssao::SsaoUniform;
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use eframe::egui_wgpu::RenderState;
use egui::TextureId;

use crate::geometry::GeometryData;
use crate::scene::Scene;

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const NORMAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;

/// Weighted-blended OIT targets: `accum` holds the running sum of weighted
/// premultiplied color (RGB) + weight (A); `reveal` holds the running product of
/// `1 - alpha`. Both are float so the accumulation doesn't clamp/quantize.
const ACCUM_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const REVEAL_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;
/// GPU pick id-buffer format: `[x, y]` = `[mol+1, rep<<21 | atom]` per pixel
/// (x = 0 means no hit). Two 32-bit uints, rendered without blending. Native only.
#[cfg(not(target_arch = "wasm32"))]
const PICK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;

/// Scene background. Used both as the render-pass clear color and as the depth-cue
/// fog color, so distant geometry dissolves seamlessly into the background.
const BG: [f32; 4] = [0.02, 0.02, 0.05, 1.0];

/// Stride of one camera entry in the (dynamic-offset) camera uniform buffer. The
/// buffer holds the base camera plus one entry per periodic image (base view ×
/// lattice translation); each draw selects its entry with a dynamic offset. 256
/// satisfies `min_uniform_buffer_offset_alignment` on every target.
const CAMERA_STRIDE: u64 = 256;

// Supersampling factor (`SceneRenderer::ssaa`, from the program settings): the
// offscreen targets are rendered at `ssaa×` the viewport resolution, then egui's
// linear filter downsamples them into the (1×) image rect — a 2×2 box average that
// anti-aliases **everything**, including the ray-cast impostor silhouettes (decided
// per-pixel by `discard`, so MSAA can't touch them). The camera's viewport param
// stays at the *logical* size so fat-line pixel widths come out correct.
//
// Cast-shadow depth-map resolution (`SceneRenderer::shadow_res`, from the settings):
// square, light-space (doesn't track the viewport); 2048² is ample for the molecular
// scale with the disk PCF. The filter radius is set in nm (`shadow.rs`), so the
// resolution changes the detail of the edges but not their softness.

/// Use the same orientation for the depth map and the traced light disk.
fn light_up(axis: Vec3) -> Vec3 {
    if axis.y.abs() > 0.99 { Vec3::X } else { Vec3::Y }
}

/// Keep molecule/representation indices stable while omitting cameras for hidden draws.
/// The test-only reference instantiation preserves the previous preparation policy.
fn prepare_periodic_cameras<const VISIBLE_ONLY: bool>(
    scene: &Scene, view: Mat4, cameras: &mut Vec<CameraUniform>,
    make_cam: impl Fn(Mat4) -> CameraUniform,
) -> Vec<Vec<Vec<u32>>> {
    let mut images: Vec<Vec<Vec<u32>>> = Vec::with_capacity(scene.molecules.len());
    for mol in &scene.molecules {
        if VISIBLE_ONLY && !mol.visible {
            images.push(vec![Vec::new(); mol.reps.len()]);
            continue;
        }
        let box_vecs = mol.lattice_vectors();
        let mut mol_imgs = Vec::with_capacity(mol.reps.len());
        for rep in &mol.reps {
            if VISIBLE_ONLY && !rep.visible {
                mol_imgs.push(Vec::new());
                continue;
            }
            let mut idxs: Vec<u32> = Vec::new();
            match box_vecs {
                Some([a, b, c]) => {
                    // One camera per drawn image; the central (zero) offset reuses
                    // the base camera (entry 0). Shares `offsets` with the picker.
                    for off in rep.periodic.offsets(a, b, c) {
                        if off == Vec3::ZERO {
                            idxs.push(0);
                        } else {
                            cameras.push(make_cam(view * Mat4::from_translation(off)));
                            idxs.push(cameras.len() as u32 - 1);
                        }
                    }
                }
                // No box → periodic display is meaningless; just the central copy.
                None => idxs.push(0),
            }
            mol_imgs.push(idxs);
        }
        images.push(mol_imgs);
    }
    images
}

// Bound each retained CPU camera allocation; unusually large scenes keep the
// existing transient-allocation behavior instead of retaining their peak size.
const MAX_CAMERA_SCRATCH_BYTES: usize = 2 * 1024 * 1024;

fn pack_camera_bytes(cameras: &[CameraUniform], bytes: &mut Vec<u8>) {
    bytes.resize(cameras.len() * CAMERA_STRIDE as usize, 0);
    for (idx, cam) in cameras.iter().enumerate() {
        let off = idx * CAMERA_STRIDE as usize;
        bytes[off..off + std::mem::size_of::<CameraUniform>()]
            .copy_from_slice(bytemuck::bytes_of(cam));
    }
}

/// Bind-group binding size for one camera entry (the actual `CameraUniform`).
fn camera_binding_size() -> Option<std::num::NonZeroU64> {
    std::num::NonZeroU64::new(std::mem::size_of::<CameraUniform>() as u64)
}

/// Inject the conservative early-depth-test attribute onto an impostor shader's
/// opaque `fs_main` entry. The sphere/cylinder fragments write analytic
/// `frag_depth`, which normally disables early-Z so every overlapping fragment is
/// shaded — deep overdraw on close-up VDW/licorice. Their billboards are placed at
/// the geometry's *near point*, so the rasterized depth is a conservative lower
/// bound on the true hit depth; `@early_depth_test(greater_equal)` then lets the GPU
/// reject occluded fragments before the ray-cast + shading. Gated on the
/// `SHADER_EARLY_DEPTH_TEST` device feature (native, Vulkan/GLES 3.1+) — when
/// `enable` is false the source passes through unchanged (plain late-Z), so WebGL2/
/// wasm and unsupported adapters keep working. Opaque and shadow entries are
/// tagged; OIT/glow/pick entries retain their original depth behavior.
fn inject_early_z(src: &str, enable: bool) -> std::borrow::Cow<'static, str> {
    let src = lit_shader_source(src);
    if enable {
        std::borrow::Cow::Owned(src.replace(
            "@fragment\nfn fs_main",
            "@fragment @early_depth_test(greater_equal)\nfn fs_main",
        ).replace(
            "@fragment\nfn fs_shadow",
            "@fragment @early_depth_test(greater_equal)\nfn fs_shadow",
        ))
    } else {
        std::borrow::Cow::Owned(src)
    }
}

/// Compile every lit renderer with the same material lighting implementation.
fn lit_shader_source(src: &str) -> String {
    let constants = format!("const MATERIAL_FLAT_OUTLINE: u32 = {}u;\nconst MATERIAL_MOLECULAR_NODES: u32 = {}u;\nconst MATERIAL_VELVET: u32 = {}u;\nconst MATERIAL_GLOWING_PATH: u32 = {}u;\nconst MATERIAL_PATH_ANIMATION_BIT: u32 = {}u;\n",
        crate::material::FLAT_OUTLINE_WORD, crate::material::MOLECULAR_NODES_WORD, crate::material::VELVET_WORD, crate::material::GLOWING_PATH_WORD, crate::material::GLOWING_PATH_ANIMATION_BIT);
    let constants = format!("{constants}const LINE_DASH_LEN: f32 = {};\nconst LINE_DASH_PERIOD: f32 = {};\n",
        crate::geometry::DASH_LEN, crate::geometry::DASH_LEN + crate::geometry::DASH_GAP);
    format!("{}\n{}\n{}\n{}\n{}", constants, envelope::shader(src, false), include_str!("render/shaders/lighting.wgsl"), include_str!("render/shaders/bond_profile.wgsl"), include_str!("render/shaders/ao_kernel.wgsl"))
}

/// (Re)create the camera bind group over `buf` with a dynamic-offset binding.
fn make_camera_bind_group(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    buf: &wgpu::Buffer,
    lights: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("camera-bg"),
        layout: bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: buf,
                offset: 0,
                size: camera_binding_size(),
            }),
        }, wgpu::BindGroupEntry { binding: 11, resource: lights.as_entire_binding() }],
    })
}

/// (Re)create the SSAO bind group over the scene `depth_view` + the SSAO uniform.
/// Recreated whenever the targets (hence the depth view) change.
fn make_ssao_bind_group(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    depth_view: &wgpu::TextureView,
    normal_view: &wgpu::TextureView,
    buf: &wgpu::Buffer,
    shadow_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    lights: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("ssao-bg"),
        layout: bgl,
        entries: &[
            wgpu::BindGroupEntry { binding: 11, resource: lights.as_entire_binding() },
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(depth_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(shadow_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(shadow_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(normal_view),
            },
        ],
    })
}

/// Color-target descriptors for the opaque pass: shaded color plus the smooth
/// view-space normal consumed by SSAO.
fn opaque_targets(color_format: wgpu::TextureFormat, normal_target: bool) -> Vec<Option<wgpu::ColorTargetState>> {
    vec![
        Some(wgpu::ColorTargetState {
            format: color_format,
            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        normal_target.then_some(wgpu::ColorTargetState {
            format: NORMAL_FORMAT,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        }),
    ]
}

/// Whether the SSAO pass must fade opaque coverage by depth-cue fog: a transparent
/// background with fog on. The fade runs after the depth test, so it affects only the
/// nearest surface (as in the ray tracer) and does not depend on draw order.
fn fog_fade(background: crate::camera::Background, cue: [f32; 4]) -> bool {
    background.is_transparent() && cue[2] > 0.0
}

fn has_transparent_geometry(scene: &Scene) -> bool {
    scene.molecules.iter().any(|m| {
        m.visible && (m.reps.iter().any(|r| r.visible && (r.material.is_transparent() || r.params.has_glowing_path()))
            || m.meshes.iter().any(|s| s.state.visible && s.transparent()))
    })
}

/// Color-target descriptors for the weighted-blended OIT pass: `accum` is purely
/// additive, `reveal` multiplies the destination by `1 - src` (revealage).
fn oit_targets() -> Vec<Option<wgpu::ColorTargetState>> {
    let add = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::One,
        operation: wgpu::BlendOperation::Add,
    };
    let mul = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::Zero,
        dst_factor: wgpu::BlendFactor::OneMinusSrc,
        operation: wgpu::BlendOperation::Add,
    };
    vec![
        Some(wgpu::ColorTargetState {
            format: ACCUM_FORMAT,
            blend: Some(wgpu::BlendState { color: add, alpha: add }),
            write_mask: wgpu::ColorWrites::ALL,
        }),
        Some(wgpu::ColorTargetState {
            format: REVEAL_FORMAT,
            blend: Some(wgpu::BlendState { color: mul, alpha: mul }),
            write_mask: wgpu::ColorWrites::RED,
        }),
    ]
}

/// Color-target descriptor for the selection-glow pass: the Fresnel-weighted glow blended
/// **over** the already-composited scene color — `mix(dst, glow.rgb, glow.a)`.
///
/// It used to be *additive* (`dst + glow.rgb * glow.a`), which cannot work on a light background:
/// adding to white leaves white, so the glow vanished exactly where the user needed it. Blending
/// over works against any backdrop, and the shaders pick the glow color from the background
/// (`SceneRenderer::set_glow_color`), so a dark backdrop still gets the bright cyan it had.
fn glow_targets(color_format: wgpu::TextureFormat) -> Vec<Option<wgpu::ColorTargetState>> {
    let over = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::SrcAlpha,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    };
    let over_a = wgpu::BlendComponent {
        src_factor: wgpu::BlendFactor::One,
        dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
        operation: wgpu::BlendOperation::Add,
    };
    vec![Some(wgpu::ColorTargetState {
        format: color_format,
        blend: Some(wgpu::BlendState { color: over, alpha: over_a }),
        write_mask: wgpu::ColorWrites::ALL,
    })]
}

/// Offscreen render targets, recreated when the viewport size changes. Besides
/// the composited color + depth, this holds the weighted-blended OIT `accum` and
/// `reveal` targets and a bind group exposing them to the composite pass.
struct Targets {
    size: [u32; 2],
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    normal_view: wgpu::TextureView,
    accum_view: wgpu::TextureView,
    reveal_view: wgpu::TextureView,
    oit_bind_group: wgpu::BindGroup,
    /// The color texture itself, kept so a "Save image" capture can read it back
    /// (`copy_texture_to_buffer`); the on-screen path only uses `color_view`.
    color_tex: wgpu::Texture,
    _depth_tex: wgpu::Texture,
    _normal_tex: wgpu::Texture,
}

impl Targets {
    fn new(
        device: &wgpu::Device,
        color_format: wgpu::TextureFormat,
        oit_bgl: &wgpu::BindGroupLayout,
        size: [u32; 2],
    ) -> Self {
        Self::new_with_oit(device, color_format, oit_bgl, size, false)
    }

    fn new_with_oit(
        device: &wgpu::Device,
        color_format: wgpu::TextureFormat,
        oit_bgl: &wgpu::BindGroupLayout,
        size: [u32; 2],
        full_oit: bool,
    ) -> Self {
        Self::new_with_optional_targets(device, color_format, oit_bgl, size, full_oit, true)
    }

    fn new_with_optional_targets(
        device: &wgpu::Device,
        color_format: wgpu::TextureFormat,
        oit_bgl: &wgpu::BindGroupLayout,
        size: [u32; 2],
        full_oit: bool,
        full_normal: bool,
    ) -> Self {
        let extent = wgpu::Extent3d {
            width: size[0],
            height: size[1],
            depth_or_array_layers: 1,
        };
        let make = |label: &str, format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let attach_sample =
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        // The color target additionally allows COPY_SRC so "Save image" can read it
        // back; this is a free capability flag (no per-frame cost).
        let color_tex = make(
            "scene-color",
            color_format,
            attach_sample | wgpu::TextureUsages::COPY_SRC,
        );
        // The depth target is sampled by the SSAO pass, so it also needs TEXTURE_BINDING.
        let depth_tex = make("scene-depth", DEPTH_FORMAT, attach_sample);
        let normal_tex = Self::make_normal(device, if full_normal { size } else { [1, 1] });
        let view = |t: &wgpu::Texture| t.create_view(&wgpu::TextureViewDescriptor::default());
        let (accum_view, reveal_view, oit_bind_group) = Self::make_oit(
            device, oit_bgl, if full_oit { size } else { [1, 1] });

        Self {
            size,
            color_view: view(&color_tex),
            depth_view: view(&depth_tex),
            normal_view: view(&normal_tex),
            accum_view,
            reveal_view,
            oit_bind_group,
            color_tex,
            _depth_tex: depth_tex,
            _normal_tex: normal_tex,
        }
    }

    fn make_normal(device: &wgpu::Device, size: [u32; 2]) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("scene-normal"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format: NORMAL_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }

    /// Return whether the SSAO binding must be updated to a new normal view.
    fn ensure_normal(&mut self, device: &wgpu::Device) -> bool {
        if [self._normal_tex.width(), self._normal_tex.height()] == self.size { return false; }
        self._normal_tex = Self::make_normal(device, self.size);
        self.normal_view = self._normal_tex.create_view(&Default::default());
        true
    }

    fn make_oit(device: &wgpu::Device, oit_bgl: &wgpu::BindGroupLayout, size: [u32; 2])
        -> (wgpu::TextureView, wgpu::TextureView, wgpu::BindGroup)
    {
        let view = |label, format| device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
            format, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }).create_view(&Default::default());
        let accum_view = view("oit-accum", ACCUM_FORMAT);
        let reveal_view = view("oit-reveal", REVEAL_FORMAT);
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("oit-composite-bg"),
            layout: oit_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&accum_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&reveal_view),
                },
            ],
        });

        (accum_view, reveal_view, bind_group)
    }

    fn ensure_oit(&mut self, device: &wgpu::Device, oit_bgl: &wgpu::BindGroupLayout) {
        if [self.accum_view.texture().width(), self.accum_view.texture().height()] != self.size {
            (self.accum_view, self.reveal_view, self.oit_bind_group) = Self::make_oit(device, oit_bgl, self.size);
        }
    }
}

/// An in-flight "Save image" GPU→CPU readback (from [`SceneRenderer::capture_begin`]):
/// the copy of the rendered color target has been submitted and `map_async` requested.
/// Native callers `device.poll(PollType::Wait)` then [`read`](Self::read) immediately;
/// wasm callers poll [`is_ready`](Self::is_ready) each frame (the browser drives the map)
/// before reading.
pub struct CaptureReadback {
    labels: Option<CaptureLabels>,
    buffer: wgpu::Buffer,
    /// Final output size (the image returned by `read`).
    out: [u32; 2],
    /// Render size = `out * ssaa` (downsampled to `out` in `read`).
    render: [u32; 2],
    /// Padded bytes-per-row in `buffer` (256-byte aligned).
    padded_bpr: u32,
    /// Source texture format, including its channel order and transfer function.
    format: wgpu::TextureFormat,
    /// Set by the `map_async` callback; only *read* on wasm (`is_ready`), since native
    /// drives the map with a blocking `device.poll(Wait)` instead.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
}

impl CaptureReadback {
    /// Whether the map has completed (wasm polls this before `read`).
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn is_ready(&self) -> bool {
        self.ready.load(std::sync::atomic::Ordering::Acquire) && self.labels.as_ref().is_none_or(CaptureLabels::ready)
    }

    pub(crate) fn set_label_scale(&mut self, scale: f32) {
        if let Some(labels) = &mut self.labels { labels.set_scale(scale); }
    }

    pub fn error(&self) -> Option<String> { self.error.lock().unwrap().clone() }

    /// De-pad the readback rows, swizzle BGRA→RGBA if needed, and downsample the
    /// supersampled render to the requested output size. Consumes the readback (unmaps
    /// the buffer). Call only once the map has completed.
    pub fn read(self) -> image::RgbaImage {
        let data = self.buffer.slice(..).get_mapped_range();
        let (rw, rh) = (self.render[0] as usize, self.render[1] as usize);
        let row = rw * 4;
        let mut rgba = vec![0u8; row * rh];
        let bgra = matches!(self.format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
        for y in 0..rh {
            let base = y * self.padded_bpr as usize;
            let src = &data[base..base + row];
            let dst = &mut rgba[y * row..y * row + row];
            if bgra {
                for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = s[3];
                }
            } else {
                dst.copy_from_slice(src);
            }
        }
        drop(data);
        self.buffer.unmap();
        let full = image::RgbaImage::from_raw(self.render[0], self.render[1], rgba)
            .expect("readback buffer matches render size");
        let mut image = finish_capture(full, self.out, self.format.is_srgb());
        if let Some(labels) = self.labels { labels.paint(&mut image); }
        image
    }
}

fn finish_capture(full: image::RgbaImage, out: [u32; 2], srgb: bool) -> image::RgbaImage {
    use image::imageops::{resize, FilterType};
    let size = (out[0], out[1]);
    if srgb && full.pixels().any(|p| p[3] < 255) {
        use egui::ecolor::{gamma_u8_from_linear_f32, linear_f32_from_gamma_u8, linear_u8_from_linear_f32};
        // The GPU premultiplies before sRGB encoding. Filter and divide by coverage in linear light.
        let decode: [f32; 256] = std::array::from_fn(|i| linear_f32_from_gamma_u8(i as u8));
        let linear = image::Rgba32FImage::from_fn(full.width(), full.height(), |x, y| {
            let [r, g, b, a] = full.get_pixel(x, y).0;
            image::Rgba([decode[r as usize], decode[g as usize], decode[b as usize], f32::from(a) / 255.0])
        });
        drop(full);
        let filtered = if linear.dimensions() == size { linear } else {
            resize(&linear, out[0], out[1], FilterType::Triangle)
        };
        return image::RgbaImage::from_fn(out[0], out[1], |x, y| {
            let [r, g, b, a] = filtered.get_pixel(x, y).0;
            let alpha = linear_u8_from_linear_f32(a);
            if alpha == 0 { return image::Rgba([0; 4]); }
            let encode = |c: f32| gamma_u8_from_linear_f32(c / a);
            image::Rgba([encode(r), encode(g), encode(b), alpha])
        });
    }
    let mut img = if full.dimensions() == size { full } else {
        resize(&full, out[0], out[1], FilterType::Triangle)
    };
    unpremultiply(&mut img);
    img
}

/// Convert the render target's premultiplied RGB to the straight alpha PNG expects.
///
/// Every pass blends "over" with alpha, so a target cleared to transparent black holds
/// premultiplied color. The SSAA resize must run before this (averaging premultiplied color
/// is the correct filter). Opaque pixels (alpha 255) are unchanged, so this is a no-op for
/// solid and gradient backgrounds.
pub(crate) fn unpremultiply(img: &mut image::RgbaImage) {
    for p in img.pixels_mut() {
        let a = p.0[3] as u32;
        if a == 0 || a == 255 {
            continue;
        }
        for c in &mut p.0[..3] {
            *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
}

/// A vertex/instance buffer plus its element count.
struct DrawBuffer {
    buffer: wgpu::Buffer,
    count: u32,
    /// Spatial groups of a large instance buffer; empty for a buffer drawn whole.
    chunks: Vec<chunks::Chunk>,
}

impl DrawBuffer {
    /// Draw the impostors that `view` can see. `None` draws everything.
    fn draw_impostors(&self, pass: &mut wgpu::RenderPass, pipeline: &wgpu::RenderPipeline, view: Option<&chunks::View>) {
        pass.set_pipeline(pipeline);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        match view.filter(|_| !self.chunks.is_empty()) {
            Some(view) => for range in chunks::visible(&self.chunks, view) {
                pass.draw(0..4, range);
            },
            None => pass.draw(0..4, 0..self.count),
        }
    }
}

/// An indexed triangle mesh (vertex + u32 index buffer).
struct MeshBuffers {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    vertex_count: u32,
    index_count: u32,
}

/// A molecule's GPU **pick** geometry before upload (see [`SceneRenderer::update_pick`]):
/// sphere instances for the per-atom reps, and indexed id-stamped triangles for the mesh
/// reps. Native only.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct PickGeometry {
    pub spheres: Vec<SphereInstance>,
    pub vertices: Vec<PickVertex>,
    pub indices: Vec<u32>,
}

/// Per-representation GPU geometry (any subset may be present).
#[derive(Default)]
pub struct RepGpu {
    spheres: Option<DrawBuffer>,   // 4 verts/instance
    cylinders: Option<DrawBuffer>, // 4 verts/instance
    lines: Option<DrawBuffer>,     // vertex count (LineList)
    points: Option<DrawBuffer>,
    mesh: Option<MeshBuffers>,     // indexed triangles (cartoon)
    envelope: Option<envelope::Gpu>,
    emitters: std::sync::OnceLock<emitters::Samples>,
    /// Extent of the shadow casters, used to fit the light volume.
    bounds: Option<shadow::Bounds>,
}

impl RepGpu {
    fn draw_primitives(&self, pass: &mut wgpu::RenderPass, points: &wgpu::RenderPipeline,
        spheres: &wgpu::RenderPipeline, cylinders: &wgpu::RenderPipeline, lines: &wgpu::RenderPipeline,
        camera: &CameraUniform) {
        let view = chunks::View::new(camera);
        if let Some(b) = &self.points {
            pass.set_pipeline(points);
            pass.set_vertex_buffer(0, b.buffer.slice(..));
            pass.draw(0..4, 0..b.count);
        }
        if let Some(b) = &self.spheres { b.draw_impostors(pass, spheres, Some(&view)); }
        if let Some(b) = &self.cylinders { b.draw_impostors(pass, cylinders, Some(&view)); }
        if let Some(b) = &self.lines {
            pass.set_pipeline(lines);
            pass.set_vertex_buffer(0, b.buffer.slice(..));
            pass.draw(0..4, 0..b.count / 2);
        }
    }

    fn draw_mesh(&self, pass: &mut wgpu::RenderPass, pipeline: &wgpu::RenderPipeline) {
        if let Some(m) = &self.mesh {
            pass.set_pipeline(pipeline);
            pass.set_vertex_buffer(0, m.vertices.slice(..));
            pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..m.index_count, 0, 0..1);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_mesh_buffers(&self) -> Option<(wgpu::Buffer, wgpu::Buffer)> {
        self.mesh.as_ref().map(|m| (m.vertices.clone(), m.indices.clone()))
    }

    /// Whether any buffer holds drawable geometry (used to skip empty glow passes).
    pub fn has_geometry(&self) -> bool {
        self.spheres.is_some()
            || self.cylinders.is_some()
            || self.lines.is_some()
            || self.mesh.is_some()
            || self.points.is_some()
    }
}

fn upload_buf<T: bytemuck::Pod>(
    device: &wgpu::Device,
    data: &[T],
    label: &str,
) -> Option<DrawBuffer> {
    if data.is_empty() {
        return None;
    }
    if crate::performance::enabled() {
        crate::performance::counters(label, serde_json::json!({
            "upload_bytes": std::mem::size_of_val(data), "buffer_allocations": 1,
        }));
    }
    let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        // COPY_DST so an unchanged-size frame update can write in place (see `update`).
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
    });
    Some(DrawBuffer {
        buffer,
        count: data.len() as u32,
        chunks: Vec::new(),
    })
}

/// Upload impostors, in spatial groups if there are many. The transparent envelope
/// refers to instances by their original index, so its buffers keep that order.
fn update_impostors<T: chunks::Instance>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    slot: &mut Option<DrawBuffer>,
    data: &[T],
    label: &str,
    grouped: bool,
) {
    match grouped.then(|| chunks::group(data)).flatten() {
        Some((sorted, chunks)) => {
            update_buf(device, queue, slot, &sorted, label);
            if let Some(b) = slot { b.chunks = chunks; }
        }
        None => update_buf(device, queue, slot, data, label),
    }
}

/// Incrementally update an instance/vertex buffer for a coordinates-only change.
/// Retain existing capacity when geometry shrinks; draw counts track only the
/// active data. Empty geometry releases its buffer.
fn update_buf<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    slot: &mut Option<DrawBuffer>,
    data: &[T],
    label: &str,
) {
    match slot {
        Some(b) if std::mem::size_of_val(data) as u64 <= b.buffer.size() && !data.is_empty() => {
            if crate::performance::enabled() {
                crate::performance::counters(label, serde_json::json!({
                    "upload_bytes": std::mem::size_of_val(data), "buffer_allocations": 0,
                    "capacity_bytes": b.buffer.size(),
                }));
            }
            queue.write_buffer(&b.buffer, 0, bytemuck::cast_slice(data));
            b.count = data.len() as u32;
            b.chunks.clear();
        }
        _ => *slot = upload_buf(device, data, label),
    }
}

fn upload_indexed<T: bytemuck::Pod>(
    device: &wgpu::Device,
    vertices: &[T],
    indices: &[u32],
    label: &str,
) -> Option<MeshBuffers> {
    if indices.is_empty() {
        return None;
    }
    let bytes = std::mem::size_of_val(vertices) + std::mem::size_of_val(indices);
    crate::performance::upload(label, bytes, 2, bytes as u64);
    Some(MeshBuffers {
        vertices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mesh-verts"),
            contents: bytemuck::cast_slice(vertices),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        }),
        indices: device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("mesh-indices"),
            contents: bytemuck::cast_slice(indices),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
        }),
        vertex_count: vertices.len() as u32,
        index_count: indices.len() as u32,
    })
}

/// Retain capacity while updating both connectivity and active draw counts.
fn update_indexed<T: bytemuck::Pod>(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    slot: &mut Option<MeshBuffers>,
    vertices: &[T],
    indices: &[u32],
    label: &str,
) {
    match slot {
        Some(m)
            if std::mem::size_of_val(vertices) as u64 <= m.vertices.size()
                && std::mem::size_of_val(indices) as u64 <= m.indices.size()
                && !indices.is_empty() =>
        {
            crate::performance::upload(label,
                std::mem::size_of_val(vertices) + std::mem::size_of_val(indices),
                0, m.vertices.size() + m.indices.size());
            queue.write_buffer(&m.vertices, 0, bytemuck::cast_slice(vertices));
            queue.write_buffer(&m.indices, 0, bytemuck::cast_slice(indices));
            m.vertex_count = vertices.len() as u32;
            m.index_count = indices.len() as u32;
        }
        _ => *slot = upload_indexed(device, vertices, indices, label),
    }
}

/// Build the OIT resolve pipeline: a vertex-buffer-less fullscreen triangle that
/// samples the accum + reveal targets (bind group 0) and blends the resolved
/// transparent color over the opaque scene color with `(SrcAlpha, 1-SrcAlpha)`.
fn build_composite_pipeline(
    device: &wgpu::Device,
    color_format: wgpu::TextureFormat,
    oit_bgl: &wgpu::BindGroupLayout,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("oit-composite-shader"),
        source: wgpu::ShaderSource::Wgsl(include_str!("render/shaders/oit_composite.wgsl").into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("oit-composite-layout"),
        bind_group_layouts: &[Some(oit_bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("oit-composite-pipeline"),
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
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Only light transforms and the opaque instances drawn into the map affect depth.
/// Untracked/direct uploads and pending edits always take the fresh-pass fallback.
#[derive(Clone, PartialEq, Eq)]
struct ShadowKey {
    camera: Vec<u8>,
    casters: Vec<(crate::scene::MolId, bool, usize, u64)>,
}

impl ShadowKey {
    fn new(scene: &Scene, cameras: &[CameraUniform], light: u32, images: &[Vec<Vec<u32>>]) -> Option<Self> {
        let camera = &cameras[light as usize];
        let mut transforms = bytemuck::bytes_of(&[camera.view, camera.proj]).to_vec();
        let mut casters = Vec::new();
        for (mi, mol) in scene.molecules.iter().enumerate() {
            if !mol.visible {
                continue;
            }
            for (index, rep) in mol.reps.iter().enumerate() {
                if !shadow::rep_casts(rep) {
                    continue;
                }
                if rep.geometry_revision == 0
                    || (rep.cached_geometry(true).is_none() && rep.cached_geometry(false).is_none())
                {
                    return None;
                }
                let ids = &images[mi][index];
                transforms.extend_from_slice(&ids.len().to_le_bytes());
                for &id in ids {
                    transforms.extend_from_slice(bytemuck::bytes_of(&cameras[id as usize].view));
                }
                casters.push((mol.id, false, index, rep.geometry_revision));
            }
            for (index, mesh) in mol.meshes.iter().enumerate() {
                if !shadow::mesh_casts(mesh) { continue; }
                if mesh.dirty { return None; }
                casters.push((mol.id, true, index, mesh.revision));
            }
        }
        Some(Self {
            camera: transforms,
            casters,
        })
    }
}

pub struct SceneRenderer {
    pub(crate) label_masks: label_masks::LabelMasks,
    label_pipelines: Option<label_masks::Pipelines>,
    capture_label_pool: Option<CaptureLabelPool>,
    save_labels: Option<CaptureLabels>,
    color_format: wgpu::TextureFormat,
    targets: Targets,
    egui_texture: TextureId,
    /// Supersampling factor (1 = off). From the program settings; `reconfigure`
    /// changes it live and the next render recreates the targets at the new size.
    ssaa: u32,
    /// Cast-shadow depth-map resolution (square). From the program settings.
    shadow_res: u32,
    shadow_key: Option<ShadowKey>,
    #[cfg(test)]
    shadow_draw_count: u64,
    /// Selection-glow color, set by the app from the active theme + viewport background
    /// ([`set_glow_color`](Self::set_glow_color)); rides the camera uniform into the glow shaders.
    glow_color: [f32; 4],
    path_animation: [f32; 4],

    sources: wgpu::Buffer,
    camera_bgl: wgpu::BindGroupLayout,
    camera_buf: wgpu::Buffer,
    camera_bind_group: wgpu::BindGroup,
    /// Number of camera entries `camera_buf` can hold (grows with periodic images).
    camera_capacity: u32,
    camera_entries: Vec<CameraUniform>,
    camera_bytes: Vec<u8>,
    #[cfg(test)]
    audit_include_hidden_cameras: bool,

    // Each geometry has an opaque pipeline `[0]` (single alpha-blended target,
    // depth-write on), a weighted-blended OIT pipeline `[1]` (accum+reveal targets,
    // depth-write off, depth-test on), and a selection-glow pipeline `[2]` (additive
    // cyan over the color target, depth-test `≤` against the scene, no depth-write).
    // The OIT pipelines are resolved into the color target by `composite_pipeline`
    // after the transparent pass; the glow pipelines run in a final pass.
    // Slot 3 is the opaque color-only variant, also used by the hover lens.
    envelope_bgl: Option<wgpu::BindGroupLayout>,
    empty_envelope: Option<envelope::Gpu>,
    sphere_pipeline: [wgpu::RenderPipeline; 4],
    cylinder_pipeline: [wgpu::RenderPipeline; 4],
    line_pipeline: [wgpu::RenderPipeline; 4],
    point_pipeline: [wgpu::RenderPipeline; 4],
    mesh_pipeline: [wgpu::RenderPipeline; 4],
    path_mesh_pipeline: [wgpu::RenderPipeline; 4],
    #[cfg(test)]
    force_normal: bool,
    sphere_shadow_pipeline: wgpu::RenderPipeline,
    cylinder_shadow_pipeline: wgpu::RenderPipeline,
    mesh_shadow_pipeline: wgpu::RenderPipeline,
    open_mesh_shadow_pipeline: wgpu::RenderPipeline,
    oit_bgl: wgpu::BindGroupLayout,
    composite_pipeline: wgpu::RenderPipeline,
    /// The fullscreen lighting pass binds depth, surface data and the shadow map.
    ssao_bgl: wgpu::BindGroupLayout,
    ssao_buf: wgpu::Buffer,
    /// `None` when the device can't support the SSAO pass (WebGL2 — sampling the
    /// depth texture isn't reliable there); the pass is then skipped.
    lighting_pipeline: Option<wgpu::RenderPipeline>,
    /// Exists whenever `lighting_pipeline` does.
    occlusion: Option<ssao::Occlusion>,
    /// Calculate AO and shadows once for each window pixel instead of each supersampled
    /// one. Off for exported images.
    fast_occlusion: bool,
    depth_outline: Option<surface_effects::DepthOutline>,
    mask_pipelines: Option<surface_effects::RasterMask>,
    overlay: Option<surface_effects::Overlay>,
    ssao_bind_group: wgpu::BindGroup,
    /// Depth-only shadow map sampled by the deferred AO/shadow pass.
    shadow_depth_view: wgpu::TextureView,
    shadow_sampler: wgpu::Sampler,
    _shadow_depth_tex: wgpu::Texture,
    /// Fullscreen background-gradient pass (drawn first in the opaque pass when the
    /// background is a gradient; a solid background just uses the clear color).
    bg_buf: wgpu::Buffer,
    bg_pipeline: [wgpu::RenderPipeline; 2],
    bg_bind_group: wgpu::BindGroup,
    /// Whether the device supports weighted-blended OIT (needs `INDEPENDENT_BLEND`).
    /// False on WebGL2: transparent reps then render with plain alpha blending in the
    /// opaque pass, and the OIT/composite passes are skipped.
    oit_enabled: bool,
    early_depth_test: bool,
    /// GPU ray tracer (compute + storage buffers); `None` on WebGL2 (no compute). Drives
    /// the raytraced "Save image" and the in-place incremental render.
    raytracer: Option<raytrace::Raytracer>,
    /// Independent, lazily created compute scorer for native unobstructed view.
    #[cfg(not(target_arch = "wasm32"))]
    unobstructed: Option<unobstructed::UnobstructedGpu>,
    /// In-place ray-trace output, kept **separate** from the SSAA raster target and sized
    /// to the **1× viewport** (not SSAA×) so the per-frame trace is cheap. `rt_egui` is its
    /// egui texture id — what the viewport paints while the ray-traced view is shown.
    rt_color: Option<(wgpu::Texture, wgpu::TextureView)>,
    rt_egui: Option<egui::TextureId>,
    rt_color_size: [u32; 2],
    /// Offscreen target for an in-progress "Save image" ray trace (COPY_SRC, at the output
    /// resolution), held across the frames the trace is pumped over, then read back.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    save_target: Option<(wgpu::Texture, wgpu::TextureView)>,

    // GPU atom picking (native only — needs a synchronous readback, which WebGPU
    // can't do, and integer render targets WebGL2 may not support): sphere impostors
    // (one per eligible atom, id-stamped — each molecule's `pick_gpu`) rendered into
    // an Rg32Uint id target at 1× resolution; the pixel under the cursor is read back
    // to identify the front-most atom. Lazily sized; rendered only on a pick request.
    // wasm falls back to the CPU ray-cast.
    #[cfg(not(target_arch = "wasm32"))]
    pick_pipeline: wgpu::RenderPipeline,
    /// Mesh reps' pick triangles ([`PickVertex`], each molecule's `pick_gpu.mesh`) into
    /// the same id + depth targets, after the spheres.
    #[cfg(not(target_arch = "wasm32"))]
    pick_mesh_pipeline: wgpu::RenderPipeline,
    #[cfg(not(target_arch = "wasm32"))]
    pick_id_tex: wgpu::Texture,
    #[cfg(not(target_arch = "wasm32"))]
    pick_id_view: wgpu::TextureView,
    #[cfg(not(target_arch = "wasm32"))]
    pick_depth_view: wgpu::TextureView,
    #[cfg(not(target_arch = "wasm32"))]
    pick_size: [u32; 2],
    #[cfg(not(target_arch = "wasm32"))]
    pick_readback: wgpu::Buffer,
    /// In-flight async pick: the readback is mapped; the flag flips when the GPU
    /// finishes (set in the `map_async` callback, read in `poll_pick`).
    #[cfg(not(target_arch = "wasm32"))]
    pick_pending: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// Pipeline-array index for the selection-glow pass.
const GLOW: usize = 2;

/// Create the pick id target (Rg32Uint, COPY_SRC) + its depth target at `size`.
#[cfg(not(target_arch = "wasm32"))]
fn make_pick_targets(
    device: &wgpu::Device,
    size: [u32; 2],
) -> (wgpu::Texture, wgpu::TextureView, wgpu::TextureView) {
    let extent = wgpu::Extent3d {
        width: size[0].max(1),
        height: size[1].max(1),
        depth_or_array_layers: 1,
    };
    let id_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pick-id"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: PICK_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("pick-depth"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let id_view = id_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
    (id_tex, id_view, depth_view)
}

impl SceneRenderer {
    pub fn new(rs: &RenderState, settings: &crate::settings::RenderingSettings) -> Self {
        Self::new_with_color_only(rs, settings, true)
    }

    fn new_with_color_only(rs: &RenderState, settings: &crate::settings::RenderingSettings, color_only: bool) -> Self {
        let _timing = crate::performance::span("renderer-init");
        let device = &rs.device;
        if crate::performance::enabled() {
            crate::performance::counters("adapter", serde_json::json!({
                "adapter": format!("{:?}", rs.adapter.get_info()),
                "features": format!("{:?}", device.features()),
                "debug": cfg!(debug_assertions),
                "threads": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1),
            }));
        }
        let color_format = rs.target_format;
        let settings = settings.sanitized();
        let ssaa = settings.ssaa;
        let shadow_res = settings.shadow_res;

        // Camera uniform = bind group 0, shared by every pipeline. It's a
        // **dynamic-offset** buffer: a base camera at entry 0 plus one entry per
        // periodic image (base view × lattice translation), selected per draw.
        let camera_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("camera-bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: camera_binding_size(),
                },
                count: None,
            }, emitters::layout(wgpu::ShaderStages::FRAGMENT)],
        });
        let camera_capacity = 1u32;
        let camera_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("camera-uniform"),
            size: camera_capacity as u64 * CAMERA_STRIDE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let sources = emitters::buffer(device);
        let camera_bind_group = make_camera_bind_group(device, &camera_bgl, &camera_buf, &sources);

        // Weighted-blended OIT needs **independent per-target blend** (the accum
        // target blends additively while reveal blends multiplicatively). WebGL2
        // lacks this downlevel feature, so detect it: when absent, OIT is disabled
        // and transparent reps fall back to plain alpha blending in the opaque pass.
        let oit_enabled = rs
            .adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::INDEPENDENT_BLEND);
        // The GPU ray tracer needs compute + storage buffers (WebGL2 has neither).
        let raytracer = rs
            .adapter
            .get_downlevel_capabilities()
            .flags
            .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            .then(|| raytrace::Raytracer::new(rs, color_format))
            .flatten();
        if !oit_enabled {
            log::warn!(
                "device lacks INDEPENDENT_BLEND (e.g. WebGL2): order-independent \
                 transparency disabled; transparent reps use plain alpha blending"
            );
        }
        // Conservative early depth-test for the impostor opaque pass (kills close-up
        // sphere/cylinder overdraw). Native + adapter-gated; requested in `launch.rs`
        // and only present here if the device actually got it (WebGL2/wasm never do).
        let early_z = device
            .features()
            .contains(wgpu::Features::SHADER_EARLY_DEPTH_TEST)
            && std::env::var_os("MOLAR_VIS_NO_EARLY_Z").is_none();
        if early_z {
            log::info!("SHADER_EARLY_DEPTH_TEST enabled: impostors use early-Z (greater_equal)");
        }

        // Opaque pass: single alpha-blended target, depth-write on, `fs_main`.
        // OIT pass: accum+reveal targets, depth-write off (test on), `fs_oit`.
        let f = color_format;
        // WebGL2 has no independent blending and does not run SSAO. Do not
        // attach its unused normal target: its blend state differs from color.
        let opaque_t = opaque_targets(f, oit_enabled);
        let oit_t = oit_targets();
        let glow_t = glow_targets(f);
        let less = wgpu::CompareFunction::Less;
        // Glow depth-tests `≤` (the glow geometry is identical to the scene's, so it
        // sits at exactly the scene depth → it must pass on equality), no depth-write.
        let lequal = wgpu::CompareFunction::LessEqual;
        let pipelines = |b: &dyn Fn(&[Option<wgpu::ColorTargetState>], bool, wgpu::CompareFunction, &str) -> wgpu::RenderPipeline| {
            let main = b(&opaque_t, true, less, "fs_main");
            let color = if color_only && oit_enabled {
                b(&opaque_targets(f, false), true, less, "fs_main")
            } else { main.clone() };
            [
                main,
                // OIT slot. Without INDEPENDENT_BLEND this pipeline would fail to
                // create, so build a harmless single-target placeholder (never bound:
                // `render_scene` skips the OIT pass when `oit_enabled` is false).
                if oit_enabled {
                    b(&oit_t, false, less, "fs_oit")
                } else {
                    b(&opaque_t, true, less, "fs_main")
                },
                b(&glow_t, false, lequal, "fs_glow"),
                color,
            ]
        };
        // Early-Z applies only to the opaque pass (`fs_main`); the OIT/glow slots
        // keep late-Z (depth-write off there anyway).
        let envelope_bgl = (device.limits().max_storage_buffers_per_shader_stage >= 2
            && rs.adapter.get_downlevel_capabilities().flags.contains(wgpu::DownlevelFlags::FRAGMENT_STORAGE))
            .then(|| envelope::layout(device));
        let empty_envelope = envelope_bgl.as_ref()
            .map(|layout| envelope::Gpu::new(device, layout, &GeometryData::default()));
        // Share modules across pass variants during this renderer's construction.
        // Early-depth attributes affect only opaque/shadow entry points; other
        // entry points in the same module keep their original depth behavior.
        let compile = |label, source: String| device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(label), source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let sphere_shader = color_only.then(|| compile("sphere-shader", inject_early_z(
            &envelope::shader(include_str!("render/shaders/sphere.wgsl"), envelope_bgl.is_some()), early_z).into_owned()));
        let cylinder_shader = color_only.then(|| compile("cylinder-shader", inject_early_z(
            &envelope::shader(include_str!("render/shaders/cylinder.wgsl"), envelope_bgl.is_some()), early_z).into_owned()));
        let line_shader = color_only.then(|| compile("line-shader", lit_shader_source(include_str!("render/shaders/line.wgsl"))));
        let point_shader = color_only.then(|| compile("point-shader", lit_shader_source(include_str!("render/shaders/point.wgsl"))));
        let mesh_shader = color_only.then(|| compile("mesh-shader", lit_shader_source(include_str!("render/shaders/mesh.wgsl"))));
        let sphere_pipeline = pipelines(&|t, dw, dc, fs| {
            sphere::build_pipeline(device, DEPTH_FORMAT, &camera_bgl, envelope_bgl.as_ref(), t, dw, dc, fs, early_z && fs == "fs_main", sphere_shader.as_ref())
        });
        let cylinder_pipeline = pipelines(&|t, dw, dc, fs| {
            cylinder::build_pipeline(device, DEPTH_FORMAT, &camera_bgl, envelope_bgl.as_ref(), t, dw, dc, fs, early_z && fs == "fs_main", cylinder_shader.as_ref())
        });
        let line_pipeline = pipelines(&|t, dw, dc, fs| {
            line::build_pipeline(device, DEPTH_FORMAT, &camera_bgl, t, dw, dc, fs, line_shader.as_ref())
        });
        let point_pipeline = pipelines(&|t, dw, dc, fs| {
            point::build_pipeline(device, DEPTH_FORMAT, &camera_bgl, t, dw, dc, fs, point_shader.as_ref())
        });
        let mesh_pipeline = pipelines(&|t, dw, dc, fs| {
            mesh::build_pipeline(device, DEPTH_FORMAT, &camera_bgl, t, dw, dc, fs, mesh_shader.as_ref())
        });
        let path_mesh_pipeline = pipelines(&|t, dw, dc, fs| {
            let entry = match fs { "fs_main" => "fs_path_main", "fs_oit" => "fs_path_oit", _ => fs };
            mesh::build_pipeline(device, DEPTH_FORMAT, &camera_bgl, t, dw, dc, entry, mesh_shader.as_ref())
        });
        let sphere_shadow_pipeline = sphere::build_pipeline(
            device, DEPTH_FORMAT, &camera_bgl, envelope_bgl.as_ref(), &[], true, less,
            "fs_shadow", early_z, sphere_shader.as_ref(),
        );
        let cylinder_shadow_pipeline = cylinder::build_pipeline(
            device, DEPTH_FORMAT, &camera_bgl, envelope_bgl.as_ref(), &[], true, less,
            "fs_shadow", early_z, cylinder_shader.as_ref(),
        );
        let mesh_shadow_pipeline = mesh::build_pipeline(
            device, DEPTH_FORMAT, &camera_bgl, &[], true, less, "fs_shadow", mesh_shader.as_ref(),
        );

        let open_mesh_shadow_pipeline = mesh::build_pipeline(
            device, DEPTH_FORMAT, &camera_bgl, &[], true, less, "fs_shadow_open", mesh_shader.as_ref(),
        );

        // OIT resolve: a fullscreen pass that reads the accum + reveal targets
        // (bind group 0 here, *not* the camera) and blends the order-independent
        // transparent color over the opaque scene color.
        let oit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("oit-composite-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let composite_pipeline = build_composite_pipeline(device, f, &oit_bgl);

        // SSAO: bind-group layout, uniform buffer, fullscreen multiply-blend pipeline.
        let ssao_bgl = ssao::bind_group_layout(device);
        let ssao_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ssao-uniform"),
            size: std::mem::size_of::<SsaoUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        // Only on a full-WebGPU device (WebGL2 — `!oit_enabled` — can't reliably
        // sample the depth texture the SSAO pass needs).
        let lighting_pipeline =
            oit_enabled.then(|| ssao::build_pipeline(device, color_format, &ssao_bgl));
        let occlusion = oit_enabled.then(|| ssao::Occlusion::new(device, &ssao_bgl));

        #[cfg(not(target_arch = "wasm32"))]
        let pick_pipeline =
            sphere::build_pick_pipeline(device, PICK_FORMAT, DEPTH_FORMAT, &camera_bgl);
        #[cfg(not(target_arch = "wasm32"))]
        let pick_mesh_pipeline =
            mesh::build_pick_pipeline(device, PICK_FORMAT, DEPTH_FORMAT, &camera_bgl);
        #[cfg(not(target_arch = "wasm32"))]
        let (pick_id_tex, pick_id_view, pick_depth_view) = make_pick_targets(device, [1, 1]);
        #[cfg(not(target_arch = "wasm32"))]
        let pick_readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pick-readback"),
            size: 256, // one Rg32Uint texel (8 B), padded
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        // Cast-shadow map: depth-only rendering from the light, sampled later
        // through a comparison sampler for the PCF lookup.
        // A placeholder satisfies the bind group for scenes without shadows.
        let shadow_extent = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        let _shadow_depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow-depth"),
            size: shadow_extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_depth_view =
            _shadow_depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow-cmp-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        // Background-gradient pass: uniform (top/bottom colors), bind group, pipeline.
        let bg_bgl = background::bind_group_layout(device);
        let bg_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bg-uniform"),
            size: std::mem::size_of::<BgUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg_shader = color_only.then(|| compile("bg-shader", include_str!("render/shaders/background.wgsl").into()));
        let bg_pipeline = background::build_pipeline(device, color_format, DEPTH_FORMAT, &bg_bgl, oit_enabled, bg_shader.as_ref());
        let bg_color_pipeline = if color_only && oit_enabled {
            background::build_pipeline(device, color_format, DEPTH_FORMAT, &bg_bgl, false, bg_shader.as_ref())
        } else { bg_pipeline.clone() };
        let bg_pipeline = [bg_pipeline, bg_color_pipeline];
        let bg_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bg-bg"),
            layout: &bg_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: bg_buf.as_entire_binding(),
            }],
        });

        let targets = Targets::new(device, color_format, &oit_bgl, [1, 1]);
        let ssao_bind_group = make_ssao_bind_group(
            device,
            &ssao_bgl,
            &targets.depth_view,
            &targets.normal_view,
            &ssao_buf,
            &shadow_depth_view,
            &shadow_sampler, &sources,
        );
        let egui_texture = rs.renderer.write().register_native_texture(
            device,
            &targets.color_view,
            wgpu::FilterMode::Linear,
        );

        Self {
            color_format,
            targets,
            egui_texture,
            ssaa,
            shadow_res,
            shadow_key: None,
            #[cfg(test)]
            shadow_draw_count: 0,
            // Overwritten from the theme before the first render; this is the dark-backdrop cyan.
            glow_color: [0.51, 0.84, 1.0, 1.0],
            path_animation: crate::interactions::glowing_path_animation(0.0),
            sources,
            camera_bgl,
            camera_buf,
            camera_bind_group,
            camera_capacity,
            label_masks: Default::default(),
            label_pipelines: None,
            capture_label_pool: Default::default(),
            save_labels: None,
            camera_entries: Vec::new(),
            camera_bytes: Vec::new(),
            #[cfg(test)]
            audit_include_hidden_cameras: false,
            envelope_bgl,
            empty_envelope,
            sphere_pipeline,
            cylinder_pipeline,
            line_pipeline,
            point_pipeline,
            mesh_pipeline,
            path_mesh_pipeline,
            #[cfg(test)]
            force_normal: !color_only,
            sphere_shadow_pipeline,
            cylinder_shadow_pipeline,
            mesh_shadow_pipeline,
            open_mesh_shadow_pipeline,
            oit_bgl,
            composite_pipeline,
            ssao_bgl,
            ssao_buf,
            lighting_pipeline,
            occlusion,
            fast_occlusion: std::env::var_os("MOLAR_VIS_FULL_OCCLUSION").is_none(),
            depth_outline: None,
            mask_pipelines: None,
            overlay: None,
            ssao_bind_group,
            shadow_depth_view,
            shadow_sampler,
            _shadow_depth_tex,
            bg_buf,
            bg_pipeline,
            bg_bind_group,
            oit_enabled,
            early_depth_test: early_z,
            raytracer,
            #[cfg(not(target_arch = "wasm32"))]
            unobstructed: None,
            rt_color: None,
            rt_egui: None,
            rt_color_size: [0, 0],
            save_target: None,
            #[cfg(not(target_arch = "wasm32"))]
            pick_pipeline,
            #[cfg(not(target_arch = "wasm32"))]
            pick_mesh_pipeline,
            #[cfg(not(target_arch = "wasm32"))]
            pick_id_tex,
            #[cfg(not(target_arch = "wasm32"))]
            pick_id_view,
            #[cfg(not(target_arch = "wasm32"))]
            pick_depth_view,
            #[cfg(not(target_arch = "wasm32"))]
            pick_size: [1, 1],
            #[cfg(not(target_arch = "wasm32"))]
            pick_readback,
            #[cfg(not(target_arch = "wasm32"))]
            pick_pending: None,
        }
    }

    /// Apply changed render settings live (from the settings dialog). SSAA just
    /// updates the field — the next `render_scene` recreates the offscreen targets
    /// when the computed size differs. The first shadowed view after a resolution
    /// change allocates its map and recreates the bind group. The caller should force a
    /// re-render afterward (e.g. clear `last_render_camera`).
    pub fn reconfigure(&mut self, _rs: &RenderState, settings: &crate::settings::RenderingSettings) {
        let settings = settings.sanitized();
        self.ssaa = settings.ssaa;
        if settings.shadow_res != self.shadow_res {
            self.shadow_res = settings.shadow_res;
            self.shadow_key = None;
        }
    }

    fn ensure_shadow_map(&mut self, rs: &RenderState, camera: &crate::camera::Camera) {
        if self.lighting_pipeline.is_none() || camera.shadow_uniform()[0] <= 0.0 { return; }
        if self._shadow_depth_tex.width() != self.shadow_res {
            self.shadow_key = None;
            let device = &rs.device;
            let extent = wgpu::Extent3d {
                width: self.shadow_res,
                height: self.shadow_res,
                depth_or_array_layers: 1,
            };
            let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("shadow-depth"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            self.shadow_depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
            self._shadow_depth_tex = depth_tex;
            // The SSAO bind group references the (new) shadow depth view → rebuild.
            self.ssao_bind_group = make_ssao_bind_group(
                device,
                &self.ssao_bgl,
                &self.targets.depth_view,
                &self.targets.normal_view,
                &self.ssao_buf,
                &self.shadow_depth_view,
                &self.shadow_sampler, &self.sources,
            );
        }
    }

    /// GPU atom pick: render the pick id-buffer (each molecule's `pick_gpu` sphere
    /// impostors, one per eligible atom, id-stamped) at `size` (1× logical px), then
    /// read back the texel under `(px, py)` and decode the front-most atom. Returns
    /// `(mol, rep, atom)` (indices into `scene.molecules` / `mol.reps` / the System),
    /// Whether an async pick is in flight (its readback hasn't been consumed yet).
    /// While true, callers should keep repainting so `poll_pick` runs and the result
    /// is picked up.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pick_in_flight(&self) -> bool {
        self.pick_pending.is_some()
    }

    /// Start an async GPU pick: render the pick id-buffer (each molecule's `pick_gpu`
    /// sphere impostors, id-stamped, periodic images baked in) at `size` (1× logical
    /// px) and kick off a non-blocking readback of the texel under `(px, py)`. No-op
    /// if one is already in flight. Reuses camera entry 0 (the current view). The
    /// result is collected later by [`poll_pick`]. Native only.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn request_pick(
        &mut self,
        rs: &RenderState,
        scene: &Scene,
        px: u32,
        py: u32,
        size: [u32; 2],
    ) {
        if self.pick_pending.is_some() {
            return; // one at a time; the latest cursor is picked when this completes
        }
        let size = [size[0].max(1), size[1].max(1)];
        if self.pick_size != size {
            let (t, v, d) = make_pick_targets(&rs.device, size);
            self.pick_id_tex = t;
            self.pick_id_view = v;
            self.pick_depth_view = d;
            self.pick_size = size;
        }
        let (px, py) = (px.min(size[0] - 1), py.min(size[1] - 1));

        let mut gpu_timing = crate::performance::GpuFrame::begin(&rs.device);
        let mut encoder = rs
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("pick") });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pick-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.pick_id_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        // Clear to (0, 0) → x = 0 = "no hit".
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.pick_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("pick")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.camera_bind_group, &[0]);
            // Only this pixel is copied back; preserve the full viewport projection.
            pass.set_scissor_rect(px, py, 1, 1);
            pass.set_pipeline(&self.pick_pipeline);
            for mol in &scene.molecules {
                if !mol.visible {
                    continue;
                }
                if let Some(s) = &mol.pick_gpu.spheres {
                    pass.set_vertex_buffer(0, s.buffer.slice(..));
                    pass.draw(0..4, 0..s.count);
                }
            }
            // Mesh reps (Cartoon / Surface): their drawn triangles, id-stamped per vertex.
            pass.set_pipeline(&self.pick_mesh_pipeline);
            for mol in &scene.molecules {
                if !mol.visible {
                    continue;
                }
                if let Some(m) = &mol.pick_gpu.mesh {
                    pass.set_vertex_buffer(0, m.vertices.slice(..));
                    pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &self.pick_id_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: px, y: py, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &self.pick_readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: None, // single row
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        crate::performance::submit(rs, encoder, gpu_timing);

        // Kick off the async map; the callback flips `ready` when the GPU is done.
        // `poll_pick` (driven each frame) advances the device and collects it.
        let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ready.clone();
        self.pick_readback
            .slice(0..8)
            .map_async(wgpu::MapMode::Read, move |res| {
                if res.is_ok() {
                    flag.store(true, std::sync::atomic::Ordering::Release);
                }
            });
        self.pick_pending = Some(ready);
    }

    /// Drive the device and, if an async pick has completed, read + decode it.
    /// Returns `Some(hit)` when a pick finished this call (`hit` = `Some((mol, rep,
    /// atom))` or `None` for a miss), or `None` if nothing completed. Native only.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_pick(&mut self, rs: &RenderState) -> Option<Option<(usize, usize, usize)>> {
        self.pick_pending.as_ref()?; // nothing in flight → skip the device poll
        // Non-blocking: lets the map callback fire without stalling on the GPU.
        if let Err(error) = rs.device.poll(wgpu::PollType::Poll) {
            log::error!("GPU polling failed: {}", crate::errors::error_chain(&error));
        }
        if !self
            .pick_pending
            .as_ref()
            .unwrap()
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        let (x, y) = {
            let data = self.pick_readback.slice(0..8).get_mapped_range();
            let x = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
            let y = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
            (x, y)
        };
        self.pick_readback.unmap();
        self.pick_pending = None;

        if x == 0 {
            return Some(None); // a pick completed, but it was a miss
        }
        let mol = (x - 1) as usize;
        let rep = (y >> 21) as usize;
        let atom = (y & ((1 << 21) - 1)) as usize;
        Some(Some((mol, rep, atom)))
    }

    /// The egui texture id of the offscreen color target (for `egui::Image`).
    pub fn texture_id(&self) -> TextureId {
        self.egui_texture
    }

    /// Build GPU buffers for one representation's geometry.
    pub fn upload(&self, rs: &RenderState, geom: &GeometryData) -> RepGpu {
        let mut gpu = RepGpu::default();
        self.update(rs, &mut gpu, geom);
        gpu
    }

    /// Reuse pick buffers on coordinate changes and shrinking selections.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn update_pick(&self, rs: &RenderState, gpu: &mut RepGpu, pick: &PickGeometry) {
        update_buf(&rs.device, &rs.queue, &mut gpu.spheres, &pick.spheres, "pick-spheres");
        update_indexed(&rs.device, &rs.queue, &mut gpu.mesh, &pick.vertices, &pick.indices, "pick-mesh");
    }

    /// Incrementally update a representation's existing GPU buffers from new
    /// geometry. Buffers with sufficient capacity are written in place; growth
    /// allocates replacement buffers, and empty geometry releases them.
    pub fn update(&self, rs: &RenderState, gpu: &mut RepGpu, geom: &GeometryData) {
        let _timing = crate::performance::span("geometry-update");
        gpu.emitters.take();
        gpu.bounds = shadow::Bounds::of(geom);
        let (device, queue) = (&rs.device, &rs.queue);
        let envelope = envelope::needed(geom);
        update_impostors(device, queue, &mut gpu.spheres, &geom.spheres, "spheres", !envelope);
        update_impostors(device, queue, &mut gpu.cylinders, &geom.cylinders, "cylinders", !envelope);
        update_buf(device, queue, &mut gpu.lines, &geom.lines, "lines");
        update_buf(device, queue, &mut gpu.points, &geom.points, "points");
        update_indexed(device, queue, &mut gpu.mesh, &geom.mesh.vertices, &geom.mesh.indices, "mesh");
        if let Some(layout) = self.envelope_bgl.as_ref().filter(|_| envelope && envelope::fits(device, geom)) {
            match &mut gpu.envelope {
                Some(envelope) => envelope.update(device, queue, layout, geom),
                None => gpu.envelope = Some(envelope::Gpu::new(device, layout, geom)),
            }
        } else {
            gpu.envelope = None;
        }
    }

    /// Return whether deferred effects run and whether the opaque pass needs normals.
    fn effect_targets(&self, scene: &Scene, camera: &crate::camera::Camera) -> (bool, bool) {
        let fog_fade = fog_fade(camera.background, camera.cue_uniform());
        let (ao, shadow) = (camera.ao_uniform(), camera.shadow_uniform());
        let ao_active = ao[2] > 0.0;
        let local = scene.molecules.iter().any(|m| m.visible &&
            (m.reps.iter().any(|r| r.visible && r.material.emits() && !r.params.has_glowing_path())
             || m.meshes.iter().any(|s| s.state.visible && s.state.material.emits())));
        let lighting = local || ao_active || shadow[0] > 0.0;
        let effects = self.lighting_pipeline.is_some() && (fog_fade || lighting);
        // On the measured late-depth path, removing an analytic impostor's
        // second output can slow its fragment shader. Keep that path unchanged;
        // mesh-only scenes and early-depth impostors can omit the unused target.
        let late_impostors = !effects && !self.early_depth_test && self.oit_enabled
            && scene.molecules.iter().any(|mol| mol.visible && mol.reps.iter().any(|rep|
                rep.visible && !rep.material.is_transparent()
                    && (rep.gpu.spheres.is_some() || rep.gpu.cylinders.is_some())));
        let normals = self.oit_enabled && (effects || late_impostors);
        #[cfg(test)]
        let normals = normals || (self.oit_enabled && self.force_normal);
        (effects, normals)
    }

    /// Render every visible representation of every visible molecule into the
    /// offscreen target with the given camera. Returns the egui texture id.
    pub fn render_scene(
        &mut self,
        rs: &RenderState,
        size_px: [u32; 2],
        view: Mat4,
        proj: Mat4,
        camera: &crate::camera::Camera,
        glow_pulse: f32,
        scene: &Scene,
    ) -> TextureId {
        let (ao, shadow) = (camera.ao_uniform(), camera.shadow_uniform());
        self.ensure_shadow_map(rs, camera);
        // Render into SSAA× targets (clamped to the device's max texture size),
        // then let egui's linear filter downsample to the (1×) image rect.
        let max_dim = rs.device.limits().max_texture_dimension_2d;
        let render_size = [
            (size_px[0] * self.ssaa).clamp(1, max_dim),
            (size_px[1] * self.ssaa).clamp(1, max_dim),
        ];
        let _timing = crate::performance::span("raster-submit");
        if crate::performance::enabled() {
            let mut spheres = 0u64;
            let mut cylinders = 0u64;
            let mut triangles = 0u64;
            for rep in scene.molecules.iter().filter(|m| m.visible)
                .flat_map(|m| m.reps.iter()).filter(|r| r.visible)
            {
                spheres += rep.gpu.spheres.as_ref().map_or(0, |b| b.count as u64);
                cylinders += rep.gpu.cylinders.as_ref().map_or(0, |b| b.count as u64);
                triangles += rep.gpu.mesh.as_ref().map_or(0, |m| m.index_count as u64 / 3);
            }
            crate::performance::counters("raster", serde_json::json!({
                "viewport": size_px, "target": render_size, "ssaa": self.ssaa,
                "ao": ao, "shadow": shadow, "spheres": spheres,
                "cylinders": cylinders, "triangles": triangles,
            }));
        }
        if render_size != self.targets.size {
            self.targets = Targets::new_with_optional_targets(&rs.device, self.color_format, &self.oit_bgl,
                render_size, self.oit_enabled && has_transparent_geometry(scene),
                self.effect_targets(scene, camera).1);
            // The SSAO bind group references the (new) depth view → recreate it.
            self.ssao_bind_group = make_ssao_bind_group(
                &rs.device,
                &self.ssao_bgl,
                &self.targets.depth_view,
                &self.targets.normal_view,
                &self.ssao_buf,
                &self.shadow_depth_view,
                &self.shadow_sampler, &self.sources,
            );
            rs.renderer.write().update_egui_texture_from_wgpu_texture(
                &rs.device,
                &self.targets.color_view,
                wgpu::FilterMode::Linear,
                self.egui_texture,
            );
        }

        self.render_core(
            rs, size_px, render_size, view, proj, camera, glow_pulse, scene, self.label_masks.requested(),
        );
        self.egui_texture
    }

    /// Record the whole scene into `self.targets` — the live targets, or a temporary
    /// capture target swapped in by [`capture_begin`]. Splitting this out of
    /// `render_scene` (which owns the target (re)allocation + egui-texture update) lets
    /// the "Save image" path reuse the *exact* pass sequence at a different resolution
    /// without disturbing the on-screen view.
    #[allow(clippy::too_many_arguments)]
    fn render_core(
        &mut self,
        rs: &RenderState,
        size_px: [u32; 2],
        render_size: [u32; 2],
        view: Mat4,
        proj: Mat4,
        camera: &crate::camera::Camera,
        glow_pulse: f32,
        scene: &Scene,
        capture_label_masks: bool,
    ) {
        let perspective = camera.is_perspective();
        let (ao, shadow) = (camera.ao_uniform(), camera.shadow_uniform());
        let (cue, background, depth_range) = (camera.cue_uniform(), camera.background, camera.eye_depth_range());
        let clear = background.clear_color();

        // Build the camera entries. Entry 0 = the base camera; periodic images add
        // one entry each, its view post-multiplied by a lattice translation
        // (`i·a + j·b + k·c`) so the *same* uploaded geometry is re-drawn shifted —
        // no data is duplicated. `images[mi][j]` lists the camera indices to draw
        // rep `j` of molecule `mi` at (empty = nothing; `[0]` = just the central copy).
        let viewport = [size_px[0] as f32, size_px[1] as f32];
        // Depth-cue fog fades geometry toward the background color.
        let fog = background.fog_color();
        let glow = self.glow_color;
        let make_cam = |v: Mat4| {
            CameraUniform::new(
                v, proj, perspective, viewport, cue, fog, depth_range, glow_pulse, glow,
            )
        };
        // Entry 0 = base camera with the (animated) glow pulse; entry 1 = the same
        // base camera but with a *steady* pulse (1.0), used to draw the hover
        // highlight without it breathing. Periodic-image cameras follow from index 2.
        let mut cameras = std::mem::take(&mut self.camera_entries);
        cameras.clear();
        cameras.extend([
            make_cam(view),
            CameraUniform::new(view, proj, perspective, viewport, cue, fog, depth_range, 1.0, glow),
        ]);
        #[cfg(not(test))]
        let images = prepare_periodic_cameras::<true>(scene, view, &mut cameras, make_cam);
        #[cfg(test)]
        let images = if self.audit_include_hidden_cameras {
            prepare_periodic_cameras::<false>(scene, view, &mut cameras, make_cam)
        } else {
            prepare_periodic_cameras::<true>(scene, view, &mut cameras, make_cam)
        };

        // Cast-shadow map: add a light-space camera entry (rendered into the shadow
        // depth target below) and compute `shadow_matrix`, which maps any image's
        // view space → the light's clip space for the deferred shadow test. The
        // light is a directional key. Its orthographic frustum fits the bounding sphere
        // of the displayed casters, independently of the camera position.
        let (effects, normals) = self.effect_targets(scene, camera);
        let mut images = images;
        let has_transparent = has_transparent_geometry(scene);
        let fx = surface_effects::effects(scene, has_transparent);
        let mut lighting = LightingFrame::new(camera.lighting, effects);
        if fx.emission {
            lighting.params[3] = 1.0;
        }
        let mut shadow_filter = 0.0;
        let shadow_on = shadow[0] > 0.0 && self.lighting_pipeline.is_some();
        let (shadow_light_idx, shadow_matrix, shadow_images) = if shadow_on {
            // Take the direction from the orientation itself. Inverting the view
            // rounds differently at each zoom step and would miss the cached map.
            let light = (camera.orientation * lighting.axis()).normalize();
            let volume = shadow::Volume::new(scene);
            shadow_filter = volume.filter_radius(shadow[3], self.shadow_res);
            let (light_view, light_proj) = volume.camera(light);
            // Ortho (perspective = false) so the impostors ray-cast with parallel
            // rays in light space when filling the depth map.
            let light_cam = |v: Mat4| CameraUniform::new(
                v, light_proj, false, viewport, cue, BG, depth_range, 1.0, glow,
            );
            cameras.push(light_cam(light_view));
            let light_idx = cameras.len() as u32 - 1;
            let mut copies = prepare_periodic_cameras::<true>(scene, light_view, &mut cameras, light_cam);
            // Entry 0 stands for the central copy in the shared helper.
            for index in copies.iter_mut().flatten().flatten().filter(|i| **i == 0) {
                *index = light_idx;
            }
            (light_idx, light_proj * light_view * view.inverse(), copies)
        } else {
            (0, Mat4::IDENTITY, Vec::new())
        };

        let shadow_key = shadow_on.then(|| ShadowKey::new(scene, &cameras, shadow_light_idx, &shadow_images)).flatten();
        let reuse_shadow = shadow_key.is_some() && shadow_key == self.shadow_key;
        if crate::performance::enabled() && shadow_on {
            crate::performance::counters("shadow-cache", serde_json::json!({"reused": reuse_shadow}));
        }

        // Motion never changes shadow casters. Set this after computing the
        // shadow key so the cached shadow map remains reusable while paths animate.
        for entry in &mut cameras {
            entry.path_animation = self.path_animation;
            entry.lighting = lighting;
        }

        if lighting.params[3] > 0.5 {
            lighting::collect_sources(scene, &mut images, &mut cameras).upload(&rs.queue, &self.sources, view);
        }
        let mask_draws = (self.oit_enabled && fx.mask).then(||
            surface_effects::draws(scene, &images, &mut cameras));

        // Grow the dynamic camera buffer if needed, then upload all entries
        // (each padded to CAMERA_STRIDE so dynamic offsets stay aligned).
        if cameras.len() as u32 > self.camera_capacity {
            self.camera_capacity = cameras.len() as u32;
            self.camera_buf = rs.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("camera-uniform"),
                size: self.camera_capacity as u64 * CAMERA_STRIDE,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.camera_bind_group =
                make_camera_bind_group(&rs.device, &self.camera_bgl, &self.camera_buf, &self.sources);
        }
        pack_camera_bytes(&cameras, &mut self.camera_bytes);
        rs.queue.write_buffer(&self.camera_buf, 0, &self.camera_bytes);
        if self.camera_bytes.capacity() > MAX_CAMERA_SCRATCH_BYTES {
            self.camera_bytes = Vec::new();
        }

        // Skip the OIT + composite passes entirely when nothing transparent is
        // visible (idle scenes pay nothing for the transparency machinery). When the
        // device can't do OIT (WebGL2), transparent reps are drawn in the opaque pass
        // with plain alpha blending instead, so the dedicated OIT pass never runs.
        let use_oit = has_transparent && self.oit_enabled;
        // Retain full-size targets after first use, and release them on resize.
        // Opaque-only targets keep minimal valid textures for the unused bindings.
        if use_oit { self.targets.ensure_oit(&rs.device, &self.oit_bgl); }

        let fade = fog_fade(background, cue);
        if normals && self.targets.ensure_normal(&rs.device) {
            self.ssao_bind_group = make_ssao_bind_group(&rs.device, &self.ssao_bgl,
                &self.targets.depth_view, &self.targets.normal_view, &self.ssao_buf,
                &self.shadow_depth_view, &self.shadow_sampler, &self.sources);
        }
        let opaque_pipeline = if normals { 0 } else { 3 };

        let mut gpu_timing = crate::performance::GpuFrame::begin(&rs.device);
        let mut encoder = rs
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("scene-encoder"),
            });

        // Pass 0 — depth-only shadow map. Keep the same analytic intersections
        // and mesh exit-face rule without allocating or writing color targets.
        if shadow_on && !reuse_shadow {
            #[cfg(test)]
            { self.shadow_draw_count += 1; }
            self.shadow_key = shadow_key;
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow-pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("shadow-pass")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.draw_shadow_casters(&mut pass, scene, shadow_light_idx, &shadow_images, &cameras);
        }

        // Pass 1 — opaque geometry into the color + depth targets.
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("opaque-pass"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.color_view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: clear[0] as f64,
                                g: clear[1] as f64,
                                b: clear[2] as f64,
                                a: clear[3] as f64,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                    normals.then_some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.normal_view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("opaque-pass")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // Background gradient (color only, behind everything) over the flat clear.
            if background.is_gradient() {
                let bgu = BgUniform { top: background.top, bottom: background.bottom };
                rs.queue.write_buffer(&self.bg_buf, 0, bytemuck::bytes_of(&bgu));
                pass.set_pipeline(&self.bg_pipeline[usize::from(!normals)]);
                pass.set_bind_group(0, &self.bg_bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            self.draw_reps(&mut pass, scene, false, opaque_pipeline, &images, &cameras);
            // No-OIT fallback (WebGL2): draw transparent reps here too, with the
            // opaque pipeline (alpha blend, depth-write on) — order-dependent, but it
            // renders. With OIT they go to the dedicated pass below instead.
            if has_transparent && !self.oit_enabled {
                self.draw_reps(&mut pass, scene, true, opaque_pipeline, &images, &cameras);
            }
        }

        // Pass 1.5 — Deferred AO, cast shadows and fog coverage.
        let scale = (render_size[1] as f32 / size_px[1].max(1) as f32).round().max(1.0) as u32;
        if let (Some(pipeline), Some(occlusion)) = (self.lighting_pipeline.as_ref().filter(|_| effects), &mut self.occlusion) {
            let occlusion_step = if self.fast_occlusion && (ao[2] > 0.0 || shadow_on) { scale } else { 1 };
            let su = SsaoUniform::new(
                proj,
                perspective,
                ao,
                shadow_matrix,
                shadow,
                render_size,
                shadow_filter,
                cue,
                fade,
                occlusion_step,
                lighting,
                fog,
            );
            rs.queue.write_buffer(&self.ssao_buf, 0, bytemuck::bytes_of(&su));
            if occlusion_step > 1 {
                occlusion.draw(&rs.device, &mut encoder, &self.ssao_bind_group, render_size, occlusion_step,
                    gpu_timing.as_mut().and_then(|f| f.render("occlusion-pass")));
            }
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ssao-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.color_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("ssao-pass")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &self.ssao_bind_group, &[]);
            pass.set_bind_group(1, &occlusion.binding, &[]);
            pass.draw(0..3, 0..1);
        }

        // Pass 2 — transparent geometry into the weighted-blended OIT targets
        // (accum cleared to 0, reveal to 1). Depth-tests against the opaque depth,
        // but writes no depth, so transparent fragments don't cull each other.
        if use_oit {
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("oit-pass"),
                    color_attachments: &[
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.targets.accum_view,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.targets.reveal_view,
                            resolve_target: None,
                            depth_slice: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                    ],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.targets.depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("oit-pass")),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                self.draw_reps(&mut pass, scene, true, 1, &images, &cameras);
            }

            // Pass 3 — resolve the OIT targets over the opaque color.
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("oit-composite-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &self.targets.color_view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("oit-composite-pass")),
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.composite_pipeline);
                pass.set_bind_group(0, &self.targets.oit_bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }

        if let Some(draws) = mask_draws {
            self.surface_effects(rs, &mut encoder, &draws, &cameras, scale, fx, background.is_transparent());
        } else {
            self.overlay = None;
            if self.oit_enabled && fx.depth_outline != 0 {
                self.depth_outline.get_or_insert_with(|| surface_effects::DepthOutline::new(&rs.device, self.color_format))
                    .draw(rs, &mut encoder, &self.targets.depth_view, &self.targets.color_view, fx.depth_outline, scale);
            }
        }

        // Pass 4 — active-selection glow: a background-aware cyan blended over the composited color,
        // depth-tested `≤` against the scene depth (so occluded selection atoms
        // don't glow) with no depth-write. Drawn at the central image only.
        let has_glow = scene
            .molecules
            .iter()
            .any(|m| m.visible && (m.glow_gpu.has_geometry() || m.hover_gpu.has_geometry()));
        if has_glow {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("glow-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.color_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("glow-pass")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.draw_glow(&mut pass, scene);
        }

        if capture_label_masks {
            self.encode_label_masks(rs, &mut encoder, scene, &images, &cameras);
        }

        // Pass 5 — hover detail lens: the faded CPK ball-and-stick of atoms near the
        // cursor view-line, over a Cartoon/Surface rep. Drawn last with the opaque
        // (alpha-blending) pipelines over the composited image, with a **freshly
        // cleared** depth so the lens reveals the hidden atoms *over* the ribbon
        // (depth-testing against the scene depth would let the opaque ribbon occlude
        // the very atoms we're trying to expose). The lens still depth-tests against
        // itself, so its own atoms occlude correctly; the distance fade softens it.
        let has_lens = scene
            .molecules
            .iter()
            .any(|m| m.visible && m.hover_detail_gpu.has_geometry());
        if has_lens {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("hover-detail-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.targets.color_view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                }), None],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.targets.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: gpu_timing.as_mut().and_then(|f| f.render("hover-detail-pass")),
                occlusion_query_set: None,
                multiview_mask: None,
            });
            self.draw_hover_detail(&mut pass, scene);
        }

        crate::performance::submit(rs, encoder, gpu_timing);
        if cameras.capacity() * std::mem::size_of::<CameraUniform>() <= MAX_CAMERA_SCRATCH_BYTES {
            self.camera_entries = cameras;
        }
    }

    /// Render the scene at `out_w × out_h` (× SSAA internally) into a throwaway target
    /// and kick off a GPU→CPU readback of the color, for "Save image". Returns a
    /// [`CaptureReadback`]: on native, `rs.device.poll(PollType::Wait)` then call
    /// [`CaptureReadback::read`]; on wasm the browser drives the map, so poll
    /// [`CaptureReadback::is_ready`] each frame before reading.
    #[allow(clippy::too_many_arguments)]
    pub fn capture_begin(
        &mut self,
        rs: &RenderState,
        out_w: u32,
        out_h: u32,
        view: Mat4,
        proj: Mat4,
        camera: &crate::camera::Camera,
        scene: &Scene,
    ) -> CaptureReadback {
        let out = [out_w, out_h];
        let mut labels = CaptureLabels::snapshot(self.capture_label_pool.as_ref(), scene, proj * view, out);
        if let Some(l) = &mut labels { l.masks().prepare(scene, true); }
        let target = self.capture_raster_target(rs, out_w, out_h, view, proj, camera, scene, &mut labels);
        let mut capture = self.begin_readback(rs, &target.color_tex, target.size, out);
        capture.labels = labels;
        capture
    }

    /// Reuse mask buffers and fonts for successive movie frames, then release them
    /// when the export finishes. Single-image captures own their resources.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn cache_movie_labels(&mut self, enabled: bool) {
        self.capture_label_pool = enabled.then(CaptureLabelPool::default);
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_raster_target(
        &mut self,
        rs: &RenderState,
        out_w: u32,
        out_h: u32,
        view: Mat4,
        proj: Mat4,
        camera: &crate::camera::Camera,
        scene: &Scene,
        labels: &mut Option<CaptureLabels>,
    ) -> Targets {
        let max_dim = rs.device.limits().max_texture_dimension_2d;
        let render_size = [
            (out_w * self.ssaa).clamp(1, max_dim),
            (out_h * self.ssaa).clamp(1, max_dim),
        ];

        self.ensure_shadow_map(rs, camera);
        // Swap a temporary target (+ a matching SSAO bind group bound to its depth) in
        // for the live targets, render without the selection pulse, then restore the viewport.
        let temp = Targets::new_with_optional_targets(&rs.device, self.color_format, &self.oit_bgl,
            render_size, self.oit_enabled && has_transparent_geometry(scene),
            self.effect_targets(scene, camera).1);
        let temp_ssao = make_ssao_bind_group(
            &rs.device,
            &self.ssao_bgl,
            &temp.depth_view,
            &temp.normal_view,
            &self.ssao_buf,
            &self.shadow_depth_view,
            &self.shadow_sampler, &self.sources,
        );
        let saved_targets = std::mem::replace(&mut self.targets, temp);
        let saved_ssao = std::mem::replace(&mut self.ssao_bind_group, temp_ssao);

        // A still or movie frame can have a different size/camera from the live viewport,
        // and on the web its maps may complete after the viewport changes again.
        let mut masks = labels.as_mut().map(CaptureLabels::masks).filter(|m| m.requested());
        if let Some(m) = masks.as_deref_mut() {
            std::mem::swap(&mut self.label_masks, m);
        }
        let fast = std::mem::replace(&mut self.fast_occlusion, false);
        self.render_core(
            rs,
            [out_w, out_h],
            render_size,
            view,
            proj,
            camera,
            0.0,
            scene,
            masks.is_some(),
        );
        self.fast_occlusion = fast;

        if let Some(m) = masks {
            std::mem::swap(&mut self.label_masks, m);
        }
        self.ssao_bind_group = saved_ssao;
        std::mem::replace(&mut self.targets, saved_targets)
    }

    fn trace_label_snapshot(&mut self, rs: &RenderState, camera: &crate::camera::Camera, out: [u32; 2], scene: &Scene) -> Option<CaptureLabels> {
        let view = camera.view();
        let proj = camera.proj(out[0] as f32 / out[1] as f32);
        let mut labels = CaptureLabels::snapshot(self.capture_label_pool.as_ref(), scene, proj * view, out);
        if labels.as_mut().is_some_and(|l| l.masks().prepare(scene, true)) {
            self.capture_raster_target(rs, out[0], out[1], view, proj, camera, scene, &mut labels);
        }
        labels
    }

    /// Read the live viewport so tests can include the selection pulse, which
    /// file captures deliberately suppress.
    #[cfg(test)]
    pub(crate) fn read_live_for_test(&self, rs: &RenderState, out: [u32; 2]) -> CaptureReadback {
        self.begin_readback(rs, &self.targets.color_tex, self.targets.size, out)
    }

    /// Copy `color_tex` into a mappable buffer (rows padded to the 256-byte
    /// `copy_texture_to_buffer` alignment) and request the async map → a
    /// [`CaptureReadback`] that `read`s back at output size `out` (downsampling from the
    /// `render` size if they differ). Shared by the rasterized and raytraced captures.
    pub(crate) fn begin_readback(
        &self,
        rs: &RenderState,
        color_tex: &wgpu::Texture,
        render: [u32; 2],
        out: [u32; 2],
    ) -> CaptureReadback {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = (render[0] * 4).div_ceil(align) * align;
        let buffer = rs.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture-readback"),
            size: (padded_bpr * render[1]) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = rs
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("capture-copy") });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(render[1]),
                },
            },
            wgpu::Extent3d { width: render[0], height: render[1], depth_or_array_layers: 1 },
        );
        rs.queue.submit(std::iter::once(encoder.finish()));

        let ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ready.clone();
        let error = std::sync::Arc::new(std::sync::Mutex::new(None));
        let map_error = error.clone();
        buffer.slice(..).map_async(wgpu::MapMode::Read, move |res| {
            if let Err(e) = res { *map_error.lock().unwrap() = Some(format!("GPU readback failed: {}", crate::errors::error_chain(&e))); }
            flag.store(true, std::sync::atomic::Ordering::Release);
        });
        CaptureReadback { labels: None, buffer, out, render, padded_bpr, format: color_tex.format(), ready, error }
    }

    /// Large native searches use compute; small selections and unsupported devices
    /// keep the CPU scorer. Nothing in this path accesses the ray tracer.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn try_unobstructed_direction(
        &mut self,
        rs: &RenderState,
        target: &[(Vec3, f32)],
        occluders: &[(Vec3, f32)],
        resolution: usize,
    ) -> Option<Vec3> {
        if target.len() < 1024
            || rs.adapter.get_info().device_type == wgpu::DeviceType::Cpu
            || std::env::var_os("MOLAR_VIS_DEBUG_UNOBSTRUCTED_CPU").is_some()
            || !rs
                .adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
        {
            return None;
        }
        if self.unobstructed.is_none() {
            self.unobstructed = unobstructed::UnobstructedGpu::new(&rs.device);
        }
        match self
            .unobstructed
            .as_ref()?
            .best_direction(&rs.device, &rs.queue, target, occluders, resolution)
        {
            Ok(dir) => Some(dir),
            Err(e) => {
                log::warn!("unobstructed GPU search failed; using CPU: {e}");
                None
            }
        }
    }

    /// Set the color of the active-selection glow. The app derives it from the theme's
    /// `[extras]` and the *viewport background* (see `theme::glow_color`), so the shaders don't
    /// have to know either — and the egui-drawn cues can't drift away from the 3-D glow.
    pub(crate) fn set_interaction_animation_time(&mut self, seconds: f64) {
        self.path_animation = crate::interactions::glowing_path_animation(seconds);
    }

    pub fn set_glow_color(&mut self, c: egui::Color32) {
        let f = |v: u8| v as f32 / 255.0;
        self.glow_color = [f(c.r()), f(c.g()), f(c.b()), 1.0];
    }

    /// Whether the GPU ray tracer is available (WebGPU/native; not WebGL2).
    pub fn raytrace_supported(&self) -> bool {
        self.raytracer.is_some()
    }

    /// Gather the scene's primitives + build the BVH and upload them to the ray tracer.
    /// Call when geometry changes (or before a file render). No-op without a ray tracer.
    ///
    /// The camera is needed because some geometry is view-dependent — multi-order bond strand
    /// offsets and the pixel widths of lines are both resolved against the screen — so the scene
    /// must be re-gathered when the camera moves; see `App::rt_scene_dirty`. `viewport` is the
    /// **logical** viewport size, which is what those pixel quantities are measured against.
    pub fn prepare_raytrace(
        &mut self,
        rs: &RenderState,
        scene: &Scene,
        camera: &crate::camera::Camera,
        viewport: [u32; 2],
        dashed_pbc: bool,
    ) {
        if let Some(rt) = self.raytracer.as_mut() {
            let (w, h) = (viewport[0].max(1) as f32, viewport[1].max(1) as f32);
            let view = raytrace::RtView {
                view: camera.view(),
                proj: camera.proj(w / h),
                viewport_h: h,
            };
            rt.prepare(rs, scene, view, dashed_pbc);
        }
    }

    /// Build the per-render ray-tracing uniform from the camera + output size.
    fn rt_uniform(
        camera: &crate::camera::Camera,
        w: u32,
        h: u32,
        samples: u32,
        frame_seed: u32,
    ) -> raytrace::RtUniform {
        let aspect = w as f32 / h.max(1) as f32;
        let view = camera.view();
        let proj = camera.proj(aspect);
        let inv_vp = (proj * view).inverse();
        let eye = camera.eye();
        let persp = if camera.is_perspective() { 1.0 } else { 0.0 };
        // Transform the rig used by the live view once for world-space rays.
        let lighting = LightingFrame::new(camera.lighting, false);
        let light = (camera.orientation * lighting.axis()).normalize();
        let bg = camera.background.clear_color();
        let shadow_u = light_up(light).cross(light).normalize();
        let shadow_v = light.cross(shadow_u);
        let mut shadow = camera.shadow_uniform();
        // Analytic rays need only a numerical surface offset, independent of map size.
        shadow[1] = 0.0002;
        raytrace::RtUniform {
            inv_view_proj: inv_vp.to_cols_array_2d(),
            view: view.to_cols_array_2d(),
            proj: proj.to_cols_array_2d(),
            shadow_u: [shadow_u.x, shadow_u.y, shadow_u.z, 0.0],
            shadow_v: [shadow_v.x, shadow_v.y, shadow_v.z, 0.0],
            bg_top: if camera.background.is_gradient() { camera.background.top } else { bg },
            bg_bottom: if camera.background.is_gradient() { camera.background.bottom } else { bg },
            depth_range: [camera.eye_depth_range()[0], camera.eye_depth_range()[1],
                0.0, 0.0],
            eye: [eye.x, eye.y, eye.z, persp],
            lighting,
            light_dir: [light.x, light.y, light.z, 0.0],
            ao: camera.ao_uniform(),
            shadow,
            // bg.w selects the traced fraction of indirect light.
            bg: [bg[0], bg[1], bg[2], camera.gi.clamp(0.0, 1.0)],
            // Depth cue: the same values (and the same three falloff curves in the shader) the
            // rasterizer fogs with, so a traced still keeps the fog of the view it was taken from.
            cue: camera.cue_uniform(),
            fog_color: camera.background.fog_color(),
            dims: [w, h, samples.max(1), frame_seed],
            accum: [0, 0, 0, 0], // set by Raytracer::render
            path_animation: crate::interactions::glowing_path_animation(0.0),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn capture_traced_image(&mut self, rs: &RenderState, out: [u32; 2],
        camera: &crate::camera::Camera, samples: u32, scene: &Scene) -> Option<CaptureReadback> {
        let mut capture = self.capture_begin_raytrace(rs, out[0], out[1], camera, samples)?;
        capture.labels = self.trace_label_snapshot(rs, camera, out, scene);
        Some(capture)
    }

    /// Raytraced "Save image": trace the scene to `samples` paths/pixel at `out_w × out_h`,
    /// resolve into a throwaway color target, and kick off its readback. Returns `None`
    /// if the ray tracer is unavailable or no scene is uploaded (caller falls back to the
    /// rasterized capture).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn capture_begin_raytrace(
        &mut self,
        rs: &RenderState,
        out_w: u32,
        out_h: u32,
        camera: &crate::camera::Camera,
        samples: u32,
    ) -> Option<CaptureReadback> {
        if self.raytracer.as_ref().is_none_or(|rt| !rt.has_scene()) {
            return None;
        }
        // The offline "Save image" render honors the GI (global-illumination) strength slider.
        let mut uniform = Self::rt_uniform(camera, out_w, out_h, samples, 0);
        uniform.path_animation = self.path_animation;
        let tex = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rt-capture-color"),
            size: wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        // Trace tiled over many short submits (block sweep × sample chunks) so a huge scene
        // can't hang one giant dispatch and lose the GPU device; resolves once at the end.
        self.raytracer.as_mut().unwrap().render_tiled(rs, &view, [out_w, out_h], uniform, samples);
        Some(self.begin_readback(rs, &tex, [out_w, out_h], [out_w, out_h]))
    }

    /// (Re)create the dedicated 1× ray-trace output texture + its egui registration on a
    /// size change. Painted via [`rt_texture_id`](Self::rt_texture_id).
    fn ensure_rt_color(&mut self, rs: &RenderState, size: [u32; 2]) {
        if self.rt_color.is_some() && self.rt_color_size == size {
            return;
        }
        let tex = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rt-still-color"),
            size: wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        match self.rt_egui {
            Some(id) => rs.renderer.write().update_egui_texture_from_wgpu_texture(
                &rs.device,
                &view,
                wgpu::FilterMode::Linear,
                id,
            ),
            None => {
                self.rt_egui = Some(rs.renderer.write().register_native_texture(
                    &rs.device,
                    &view,
                    wgpu::FilterMode::Linear,
                ));
            }
        }
        self.rt_color = Some((tex, view));
        self.rt_color_size = size;
    }

    /// Begin a **viewport ray-traced still** (PyMOL-`ray`, R key): set up the 1× output
    /// texture and start a tiled trace of `samples` paths into it. Honors the camera's AO /
    /// shadows / GI. Drive with [`rt_still_step`](Self::rt_still_step) each frame; paint via
    /// [`rt_texture_id`](Self::rt_texture_id) once [`raytrace_samples`](Self::raytrace_samples)
    /// > 0. No-op if the ray tracer is unavailable / no scene.
    pub fn rt_still_begin(
        &mut self,
        rs: &RenderState,
        camera: &crate::camera::Camera,
        size: [u32; 2],
        samples: u32,
    ) {
        if self.raytracer.as_ref().is_none_or(|rt| !rt.has_scene()) {
            return;
        }
        let size = [size[0].max(1), size[1].max(1)];
        self.ensure_rt_color(rs, size);
        let mut uniform = Self::rt_uniform(camera, size[0], size[1], samples, 0);
        uniform.path_animation = self.path_animation;
        self.raytracer.as_mut().unwrap().trace_begin(rs, size, uniform, samples);
    }

    /// Advance the in-progress still by up to `max_submits` tile dispatches and resolve into
    /// the 1× texture. Returns `true` when converged. No-op (returns true) if none in progress.
    pub fn rt_still_step(&mut self, rs: &RenderState, max_submits: u32) -> bool {
        // Disjoint field borrows: the raytracer (mut) traces into rt_color's view (shared).
        let Self { raytracer, rt_color, .. } = self;
        let (Some(rt), Some((_, view))) = (raytracer.as_mut(), rt_color.as_ref()) else {
            return true;
        };
        rt.trace_step(rs, view, max_submits)
    }

    /// Samples accumulated in the in-progress / finished still (0 until the first chunk lands).
    pub fn raytrace_samples(&self) -> u32 {
        self.raytracer.as_ref().map_or(0, |rt| rt.samples())
    }

    /// Abort an in-progress trace (the camera moved): stop issuing submits.
    pub fn rt_trace_cancel(&mut self) {
        self.save_target = None;
        self.save_labels = None;
        if let Some(rt) = self.raytracer.as_mut() {
            rt.trace_cancel();
        }
    }

    /// The egui texture id of the ray-traced still, if one has been rendered.
    pub fn rt_texture_id(&self) -> Option<egui::TextureId> {
        self.rt_egui
    }

    /// Begin a **"Save image" ray trace** into an offscreen `out_w × out_h` target (honoring
    /// AO / shadows / GI), pumped across frames with [`save_step`](Self::save_step) so the UI
    /// stays responsive, then read back with [`save_finish`](Self::save_finish). Returns
    /// `false` (nothing started) if the ray tracer is unavailable / no scene — the caller then
    /// falls back to the rasterized capture. Tiled, so any resolution is safe.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn save_begin(
        &mut self,
        rs: &RenderState,
        camera: &crate::camera::Camera,
        out_w: u32,
        out_h: u32,
        samples: u32,
        scene: &Scene,
    ) -> bool {
        if self.raytracer.as_ref().is_none_or(|rt| !rt.has_scene()) {
            return false;
        }
        self.save_labels = self.trace_label_snapshot(rs, camera, [out_w, out_h], scene);
        let tex = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rt-save-target"),
            size: wgpu::Extent3d { width: out_w, height: out_h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut uniform = Self::rt_uniform(camera, out_w, out_h, samples, 0);
        uniform.path_animation = self.path_animation;
        self.raytracer.as_mut().unwrap().trace_begin(rs, [out_w, out_h], uniform, samples);
        self.save_target = Some((tex, view));
        true
    }

    /// Advance the in-progress save trace by up to `max_submits` tile dispatches. Returns
    /// `true` when the trace has converged (then call [`save_finish`](Self::save_finish)).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn save_step(&mut self, rs: &RenderState, max_submits: u32) -> bool {
        let Self { raytracer, save_target, .. } = self;
        let (Some(rt), Some((_, view))) = (raytracer.as_mut(), save_target.as_ref()) else {
            return true;
        };
        rt.trace_step(rs, view, max_submits)
    }

    /// Read back the finished save trace (call once `save_step` returns true). Releases the
    /// offscreen target. Returns `None` if there was no in-progress save.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn save_finish(&mut self, rs: &RenderState, out_w: u32, out_h: u32) -> Option<CaptureReadback> {
        let (tex, _) = self.save_target.take()?;
        let mut capture = self.begin_readback(rs, &tex, [out_w, out_h], [out_w, out_h]);
        capture.labels = self.save_labels.take();
        Some(capture)
    }

    fn bind_envelope(&self, pass: &mut wgpu::RenderPass, envelope: Option<&envelope::Gpu>) {
        if let Some(envelope) = envelope.or(self.empty_envelope.as_ref()) {
            pass.set_bind_group(1, &envelope.binding, &[]);
        }
    }

    /// Draw the shadow casters: every visible **opaque** rep's spheres / cylinders /
    /// mesh at each displayed instance, viewed from the key light.
    /// Depth-only impostors keep analytic depth; closed meshes use smooth-normal exit
    /// faces to avoid self-shadow acne. Lines and the box wireframe don't cast
    /// (too thin to read as shadows). Transparent reps are skipped.
    fn draw_shadow_casters(&self, pass: &mut wgpu::RenderPass, scene: &Scene, light_idx: u32, images: &[Vec<Vec<u32>>], cameras: &[CameraUniform]) {
        let off = light_idx * CAMERA_STRIDE as u32;
        self.bind_envelope(pass, None);
        for (mi, mol) in scene.molecules.iter().enumerate() {
            if !mol.visible {
                continue;
            }
            pass.set_bind_group(0, &self.camera_bind_group, &[off]);
            for mesh in &mol.meshes {
                if !shadow::mesh_casts(mesh) { continue; }
                if let Some(m) = &mesh.gpu.mesh {
                    pass.set_pipeline(if mesh.closed { &self.mesh_shadow_pipeline } else { &self.open_mesh_shadow_pipeline });
                    pass.set_vertex_buffer(0, m.vertices.slice(..));
                    pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
            for (ri, rep) in mol.reps.iter().enumerate() {
                if !shadow::rep_casts(rep) {
                    continue;
                }
                for &id in &images[mi][ri] {
                    pass.set_bind_group(0, &self.camera_bind_group, &[id * CAMERA_STRIDE as u32]);
                    let view = chunks::View::new(&cameras[id as usize]);
                    if let Some(s) = &rep.gpu.spheres {
                        s.draw_impostors(pass, &self.sphere_shadow_pipeline, Some(&view));
                    }
                    if let Some(c) = &rep.gpu.cylinders {
                        c.draw_impostors(pass, &self.cylinder_shadow_pipeline, Some(&view));
                    }
                    if let Some(m) = &rep.gpu.mesh {
                        pass.set_pipeline(&self.mesh_shadow_pipeline);
                        pass.set_vertex_buffer(0, m.vertices.slice(..));
                        pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..m.index_count, 0, 0..1);
                    }
                }
            }
        }
    }

    /// Draw the additive selection glows at the central image: each molecule's
    /// **pending** glow (`glow_gpu`) with the pulsing camera (entry 0) and its
    /// **hover** highlight (`hover_gpu`) with the steady camera (entry 1) — so the
    /// lasso/pending selection breathes while the hover highlight holds still.
    fn draw_glow(&self, pass: &mut wgpu::RenderPass, scene: &Scene) {
        let stride = CAMERA_STRIDE as u32;
        // Pending (pulsing) at entry 0.
        pass.set_bind_group(0, &self.camera_bind_group, &[0]);
        for mol in &scene.molecules {
            if mol.visible && mol.glow_gpu.has_geometry() {
                self.draw_glow_geom(pass, &mol.glow_gpu);
            }
        }
        // Hover (steady) at entry 1.
        pass.set_bind_group(0, &self.camera_bind_group, &[stride]);
        for mol in &scene.molecules {
            if mol.visible && mol.hover_gpu.has_geometry() {
                self.draw_glow_geom(pass, &mol.hover_gpu);
            }
        }
    }

    /// Draw one glow geometry with the additive `GLOW` pipelines (camera bind group
    /// already set by the caller).
    fn draw_glow_geom(&self, pass: &mut wgpu::RenderPass, g: &RepGpu) {
        self.bind_envelope(pass, None);
        if let Some(p) = &g.points {
            pass.set_pipeline(&self.point_pipeline[GLOW]);
            pass.set_vertex_buffer(0, p.buffer.slice(..));
            pass.draw(0..4, 0..p.count);
        }
        if let Some(s) = &g.spheres {
            pass.set_pipeline(&self.sphere_pipeline[GLOW]);
            pass.set_vertex_buffer(0, s.buffer.slice(..));
            pass.draw(0..4, 0..s.count);
        }
        if let Some(c) = &g.cylinders {
            pass.set_pipeline(&self.cylinder_pipeline[GLOW]);
            pass.set_vertex_buffer(0, c.buffer.slice(..));
            pass.draw(0..4, 0..c.count);
        }
        if let Some(l) = &g.lines {
            pass.set_pipeline(&self.line_pipeline[GLOW]);
            pass.set_vertex_buffer(0, l.buffer.slice(..));
            pass.draw(0..4, 0..l.count / 2);
        }
        if let Some(m) = &g.mesh {
            pass.set_pipeline(&self.mesh_pipeline[GLOW]);
            pass.set_vertex_buffer(0, m.vertices.slice(..));
            pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..m.index_count, 0, 0..1);
        }
    }

    /// Draw the hover detail lens (each molecule's `hover_detail_gpu` ball-and-stick)
    /// with color-only opaque pipelines at the base camera. The pass clears depth
    /// so faded atoms blend over the scene while still occluding one another.
    fn draw_hover_detail(&self, pass: &mut wgpu::RenderPass, scene: &Scene) {
        pass.set_bind_group(0, &self.camera_bind_group, &[0]);
        for mol in &scene.molecules {
            if !mol.visible {
                continue;
            }
            let g = &mol.hover_detail_gpu;
            self.bind_envelope(pass, g.envelope.as_ref());
            if let Some(s) = &g.spheres {
                pass.set_pipeline(&self.sphere_pipeline[3]);
                pass.set_vertex_buffer(0, s.buffer.slice(..));
                pass.draw(0..4, 0..s.count);
            }
            if let Some(c) = &g.cylinders {
                pass.set_pipeline(&self.cylinder_pipeline[3]);
                pass.set_vertex_buffer(0, c.buffer.slice(..));
                pass.draw(0..4, 0..c.count);
            }
        }
    }

    /// Draw every visible representation whose transparency matches `transparent`,
    /// using pipeline-array slot `pipeline_idx` (0 = opaque with normals,
    /// 1 = OIT, 3 = opaque color-only). These are
    /// decoupled so the WebGL2 fallback can draw transparent reps with the *opaque*
    /// pipeline (alpha blend, depth-write on). Each rep is drawn once per periodic
    /// image listed in `images[mi][j]`, selecting that image's camera via a dynamic
    /// offset — same buffers, no data duplication. The box wireframe is drawn only
    /// in the opaque (`!transparent`) call.
    fn draw_reps(
        &self,
        pass: &mut wgpu::RenderPass,
        scene: &Scene,
        transparent: bool,
        pipeline_idx: usize,
        images: &[Vec<Vec<u32>>],
        cameras: &[CameraUniform],
    ) {
        let i = pipeline_idx;
        let stride = CAMERA_STRIDE as u32;
        for (mi, mol) in scene.molecules.iter().enumerate() {
            if !mol.visible {
                continue;
            }
            for j in 0..mol.reps.len() {
                let rep = &mol.reps[j];
                let path = rep.params.has_glowing_path();
                let draw_base = rep.material.is_transparent() == transparent;
                let draw_mesh = (rep.material.is_transparent() || path) == transparent;
                if !rep.visible || (!draw_base && !draw_mesh) { continue; }
                let mut order = images[mi][j].clone();
                // The nearest periodic copies hide the others, as the cells do within one copy.
                if let (false, Some(b)) = (transparent, &rep.gpu.bounds) {
                    let nearness = |&cam: &u32| chunks::View::new(&cameras[cam as usize]).nearness(b);
                    order.sort_by(|a, b| nearness(b).total_cmp(&nearness(a)));
                }
                for cam in order {
                    pass.set_bind_group(0, &self.camera_bind_group, &[cam * stride]);
                    self.bind_envelope(pass, rep.gpu.envelope.as_ref());
                    if draw_base {
                        rep.gpu.draw_primitives(pass, &self.point_pipeline[i], &self.sphere_pipeline[i],
                            &self.cylinder_pipeline[i], &self.line_pipeline[i], &cameras[cam as usize]);
                    }
                    if draw_mesh {
                        rep.gpu.draw_mesh(pass, if path { &self.path_mesh_pipeline[i] } else { &self.mesh_pipeline[i] });
                    }
                }
            }
            pass.set_bind_group(0, &self.camera_bind_group, &[0]);
            self.bind_envelope(pass, None);
            for (j, mesh) in mol.meshes.iter().enumerate() {
                if !mesh.state.visible || mesh.transparent() != transparent { continue; }
                let index = images[mi].get(mol.reps.len() + j).map_or(0, |cams| cams[0]);
                pass.set_bind_group(0, &self.camera_bind_group, &[index * stride]);
                if let Some(points) = mesh.gpu.points.as_ref() {
                    pass.set_pipeline(&self.point_pipeline[i]);
                    pass.set_vertex_buffer(0, points.buffer.slice(..));
                    pass.draw(0..4, 0..points.count);
                }
                if let Some(lines) = mesh.gpu.lines.as_ref() {
                    pass.set_pipeline(&self.line_pipeline[i]);
                    pass.set_vertex_buffer(0, lines.buffer.slice(..));
                    pass.draw(0..4, 0..lines.count / 2);
                }
                if let Some(m) = &mesh.gpu.mesh {
                    pass.set_pipeline(&self.mesh_pipeline[i]);
                    pass.set_vertex_buffer(0, m.vertices.slice(..));
                    pass.set_index_buffer(m.indices.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.index_count, 0, 0..1);
                }
            }
            pass.set_bind_group(0, &self.camera_bind_group, &[0]);
            // Periodic-box wireframe (opaque grey): the molecule-level box at the
            // base camera, plus a replica at each image cell of any rep whose
            // `Box` toggle is on.
            if !transparent {
                if let Some(l) = &mol.box_gpu.lines {
                    // Collect the camera indices the box should be drawn at.
                    let mut box_cams: Vec<u32> = Vec::new();
                    if mol.show_box {
                        box_cams.push(0);
                    }
                    for (j, rep) in mol.reps.iter().enumerate() {
                        if rep.visible && rep.periodic.show_box {
                            box_cams.extend_from_slice(&images[mi][j]);
                        }
                    }
                    box_cams.sort_unstable();
                    box_cams.dedup();
                    if !box_cams.is_empty() {
                        pass.set_pipeline(&self.line_pipeline[i]);
                        pass.set_vertex_buffer(0, l.buffer.slice(..));
                        for cam in box_cams {
                            pass.set_bind_group(0, &self.camera_bind_group, &[cam * stride]);
                            pass.draw(0..4, 0..l.count / 2);
                        }
                    }
                }
            }
        }
    }
}
