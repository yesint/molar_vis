//! Image checks of the shortcuts that keep large scenes fast.
use super::*;
use crate::{geometry::RepKind, material::Material, settings::RenderingSettings};

fn live(renderer: &mut SceneRenderer, rs: &RenderState, size: [u32; 2], camera: &Camera, scene: &Scene) -> image::RgbaImage {
    let aspect = size[0] as f32 / size[1] as f32;
    renderer.render_scene(rs, size, camera.view(), camera.proj(aspect), camera, 1.0, scene);
    let shot = renderer.read_live_for_test(rs, size);
    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    shot.read()
}

/// Mean absolute difference and the share of pixels that differ by more than `limit`
/// in any channel, over the pixels that either image covers.
fn difference(a: &image::RgbaImage, b: &image::RgbaImage, limit: u8) -> (f64, f64) {
    let (mut sum, mut far, mut n) = (0.0, 0, 0);
    for (a, b) in a.pixels().zip(b.pixels()).filter(|(a, b)| a[3] > 0 || b[3] > 0) {
        let d = (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap();
        sum += f64::from(d);
        far += usize::from(d > limit);
        n += 1;
    }
    assert!(n > 1000);
    (sum / n as f64, far as f64 / n as f64)
}

/// Cells skipped by their bounds, and the changed draw order, must not change the image.
#[test]
#[ignore = "requires a GPU"]
fn spatial_groups_do_not_change_the_image() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &RenderingSettings { ssaa: 1, ..Default::default() });
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    let raw = crate::data::load(path).unwrap();
    let (lo, hi) = (raw.bbox_min, raw.bbox_max);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let step = (hi - lo) * 1.02;
    for kind in [RepKind::Vdw, RepKind::Licorice] {
        populate_rep(&renderer, &rs, &mut scene, kind, Material::Opaque);
        let one = scene.molecules[0].reps[0].displayed_geometry().unwrap();
        let mut geom = GeometryData::default();
        for i in 0..27 {
            let d = Vec3::new((i % 3) as f32, (i / 3 % 3) as f32, (i / 9) as f32) * step;
            let shift = |p: [f32; 3]| (Vec3::from(p) + d).to_array();
            geom.spheres.extend(one.spheres.iter().map(|s| SphereInstance { center: shift(s.center), ..*s }));
            geom.cylinders.extend(one.cylinders.iter().map(|c| CylinderInstance { p0: shift(c.p0), p1: shift(c.p1), ..*c }));
        }
        let grouped = renderer.upload(&rs, &geom);
        let cells = |g: &RepGpu| [&g.spheres, &g.cylinders].into_iter().flatten().map(|b| b.chunks.len()).sum::<usize>();
        assert!(cells(&grouped) > 20);
        let whole = RepGpu {
            spheres: upload_buf(&rs.device, &geom.spheres, "spheres"),
            cylinders: upload_buf(&rs.device, &geom.cylinders, "cylinders"),
            bounds: grouped.bounds,
            ..Default::default()
        };
        let mut buffers = [grouped, whole];
        let mut camera = Camera::frame_bbox(lo, lo + step * 3.0, 0.9);
        camera.orientation = glam::Quat::from_euler(glam::EulerRot::XYZ, 0.4, 0.6, 0.0);
        camera.ao.enabled = true;
        camera.shadow.enabled = true;
        for projection in [Projection::Orthographic, Projection::Perspective] {
            for zoom in [1.0, 0.25, 0.06] {
                let mut camera = Camera { projection, ..camera };
                camera.distance *= zoom;
                if projection == Projection::Perspective && zoom < 1.0 {
                    // Keep atoms out of the gap before the near plane (see `Camera::proj`).
                    camera.target += camera.orientation * Vec3::Z * camera.scene_radius;
                }
                let images = buffers.each_mut().map(|b| {
                    std::mem::swap(&mut scene.molecules[0].reps[0].gpu, b);
                    renderer.shadow_key = None;
                    let image = live(&mut renderer, &rs, [400, 300], &camera, &scene);
                    std::mem::swap(&mut scene.molecules[0].reps[0].gpu, b);
                    image
                });
                let (mean, far) = difference(&images[0], &images[1], 2);
                eprintln!("{} {projection:?} zoom {zoom}: mean {mean:.4}, changed {:.4} %", kind.label(), far * 100.0);
                if let Some(out) = std::env::var_os("MOLAR_VIS_AUDIT_OUTPUT") {
                    for (image, name) in images.iter().zip(["grouped", "whole"]) {
                        image.save(std::path::Path::new(&out).join(format!("{}-{projection:?}-{zoom}-{name}.png", kind.label()))).unwrap();
                    }
                }
                // Bonds share the surface of their common atom. Rounding decides which one
                // owns a pixel there, and both have the same color.
                assert!(mean < 0.02 && far < 2e-4);
            }
        }
    }
}

/// The viewport calculates AO and shadows once for each window pixel. Compare it with the
/// exported image, which calculates them for every supersampled pixel.
#[test]
#[ignore = "requires a GPU"]
fn window_resolution_occlusion_follows_the_exported_image() {
    let rs = gpu();
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    let raw = crate::data::load(path).unwrap();
    let mut base = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.9);
    base.background.kind = BgKind::Transparent;
    base.ao.enabled = true;
    base.shadow.enabled = true;
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let out = std::env::var_os("MOLAR_VIS_AUDIT_OUTPUT").map(std::path::PathBuf::from);
    for ssaa in [2, 3] {
        let mut renderer = SceneRenderer::new(&rs, &RenderingSettings { ssaa, ..Default::default() });
        for kind in [RepKind::Vdw, RepKind::Licorice, RepKind::Lines, RepKind::Cartoon, RepKind::Surface] {
            populate_rep(&renderer, &rs, &mut scene, kind, Material::Opaque);
            for (projection, zoom) in [(Projection::Orthographic, 1.0), (Projection::Perspective, 0.4)] {
                let mut camera = Camera { projection, ..base };
                camera.distance *= zoom;
                let [fast, full] = [true, false].map(|fast| {
                    renderer.fast_occlusion = fast;
                    live(&mut renderer, &rs, [480, 360], &camera, &scene)
                });
                let (mean, far) = difference(&fast, &full, 8);
                eprintln!("{} ssaa {ssaa} {projection:?}: mean {mean:.3}, above 8 levels {:.3} %", kind.label(), far * 100.0);
                assert!(mean < 1.0 && far < 0.015);
                if let Some(out) = &out {
                    for (name, image) in [("fast", &fast), ("full", &full)] {
                        image.save(out.join(format!("{}-{ssaa}-{zoom}-{name}.png", kind.label()))).unwrap();
                    }
                }
            }
        }
    }
}
