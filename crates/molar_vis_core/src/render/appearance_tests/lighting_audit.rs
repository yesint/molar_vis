//! Small, opt-in measurements for docs/LIGHTING_AUDIT.md.
use super::*;
use crate::{geometry::RepKind, material::Material, settings::RenderingSettings};
use std::time::Instant;

/// Difference two images with identical camera, geometry, receiver and sample
/// sequence. Only the red source power changes. The centre patch stays
/// visible even when the light-to-surface segment is blocked.
#[test]
#[ignore = "GPU audit of direct light transfer between representations"]
fn receiver_response() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(
        &rs,
        &RenderingSettings {
            ssaa: 1,
            shadow_res: 256,
            ..Default::default()
        },
    );
    let mut scene = Scene::default();
    for (name, pos) in [
        ("receiver", Vec3::ZERO),
        ("source", Vec3::new(0.50, 0.0, 0.79)),
        ("blocker", Vec3::new(0.25, 0.0, 0.48)),
    ] {
        let atom = molar::prelude::Atom::new().with_name("C").guess();
        let raw = crate::data::RawMolecule::single_atom(name, atom, pos).unwrap();
        scene.add(raw, &crate::settings::RepDefaults::default());
    }
    for i in 1..=2 {
        populate_rep_at(
            &renderer,
            &rs,
            &mut scene,
            i,
            RepKind::Vdw,
            Material::Opaque,
        );
    }
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.74), Vec3::splat(0.74), 1.0);
    camera.background.kind = BgKind::Transparent;
    camera.depth_cue.enabled = false;
    camera.shadow.enabled = false;
    camera.ao.enabled = false;
    let center_red = |img: image::RgbaImage| {
        let mut sum = 0;
        for y in 60..68 {
            for x in 60..68 {
                let p = img.get_pixel(x, y);
                assert_eq!(p[3], 255, "the receiver must cover the measurement area");
                sum += u32::from(p[0]);
            }
        }
        sum as f32 / 64.0
    };
    for (name, base, glow, emission, blocker, gi) in [
        ("open", Material::Diffuse, 0.0, 0.0, false, 0.0),
        ("shadows off", Material::Diffuse, 0.0, 0.0, true, 0.0),
        ("blocked", Material::Diffuse, 0.0, 0.0, true, 0.0),
        ("glowing", Material::Diffuse, 0.05, 0.0, false, 0.0),
        ("emitting", Material::Diffuse, 0.0, 1.0, false, 0.0),
        ("velvet", Material::Velvet, 0.0, 0.0, false, 0.0),
        ("velvet-gi", Material::Velvet, 0.0, 0.0, false, 1.0),
    ] {
        camera.gi = gi;
        camera.shadow.enabled = name == "blocked";
        camera.shadow.strength = 1.0;
        scene.molecules[2].visible = blocker;
        let mut opts = base.options();
        opts.light.glow = glow;
        opts.light.emission = emission;
        opts.light.emission_color = [0, 0, 255];
        populate_rep_at(
            &renderer,
            &rs,
            &mut scene,
            0,
            RepKind::Vdw,
            base.with_options(opts),
        );
        let [off, on] = [0.0, 8.0].map(|power| {
            let mut opts = Material::Opaque.options();
            opts.light.emission = power;
            opts.light.emission_color = [255, 0, 0];
            scene.molecules[1].reps[0].material = Material::Opaque.with_options(opts);
            let raster = renderer.capture_begin(
                &rs,
                128,
                128,
                camera.view(),
                camera.proj(1.0),
                &camera,
                &scene,
            );
            renderer.prepare_raytrace(&rs, &scene, &camera, [128, 128], true);
            let trace = renderer
                .capture_begin_raytrace(&rs, 128, 128, &camera, 8)
                .unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            [center_red(raster.read()), center_red(trace.read())]
        });
        eprintln!(
            "{name} raster {:+.2}, RT {:+.2} (off {off:?}, on {on:?})",
            on[0] - off[0],
            on[1] - off[1]
        );
        if name == "blocked" {
            assert!(
                (on[1] - off[1]).abs() < 1.0,
                "a blocker must stop traced local light"
            );
        } else {
            assert!(
                on[0] > off[0] + 8.0 && on[1] > off[1] + 8.0,
                "{name} must receive light"
            );
            assert!(((on[0] - off[0]) - (on[1] - off[1])).abs() < 2.0);
        }
    }
}

fn vdw_fixture() -> (RenderState, SceneRenderer, Camera, Scene) {
    let rs = gpu();
    let renderer = SceneRenderer::new(&rs, &RenderingSettings::default());
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    let raw = crate::data::load(path).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.9);
    camera.depth_cue.enabled = false;
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, Material::Opaque);
    let rep = &mut scene.molecules[0].reps[0];
    rep.sel_dirty = false;
    rep.geom_dirty = false;
    rep.coords_dirty = false;
    (rs, renderer, camera, scene)
}

/// Keep shadows and framing fixed so the only differences come from AO.
#[test]
#[ignore = "raster comparison, runs on software Vulkan"]
fn scene_ao_controls_contact_shading_across_materials() {
    let dir = std::env::var_os("MOLAR_VIS_AUDIT_OUTPUT").map(std::path::PathBuf::from);
    if let Some(dir) = &dir {
        std::fs::create_dir_all(dir).unwrap();
    }
    let (rs, mut renderer, mut camera, mut scene) = vdw_fixture();
    camera.distance *= 0.72;
    camera.background.kind = BgKind::Transparent;
    camera.shadow.strength = 1.0;
    camera.shadow.softness = 0.1;
    for (name, kind, material) in [
        ("vdw", RepKind::Vdw, Material::Opaque),
        ("nodes", RepKind::Vdw, Material::MolecularNodes),
        ("cartoon", RepKind::Cartoon, Material::Opaque),
    ] {
        populate_rep(&renderer, &rs, &mut scene, kind, material);
        let [off, zero, default, unit, mid, max] = [
            ("off", false, 5.0),
            ("zero", true, 0.0),
            ("default", true, 0.5),
            ("unit", true, 1.0),
            ("mid", true, 3.0),
            ("max", true, 5.0),
        ]
        .map(|(case, enabled, strength)| {
            camera.ao.enabled = enabled;
            camera.ao.strength = strength;
            // With no other effects, a material alone must never trigger the AO pass.
            camera.shadow.enabled = false;
            assert_eq!(
                renderer.effect_targets(&scene, &camera).0,
                enabled && strength > 0.0
            );
            camera.shadow.enabled = true;
            let cap = renderer.capture_begin(
                &rs,
                400,
                300,
                camera.view(),
                camera.proj(4.0 / 3.0),
                &camera,
                &scene,
            );
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let pixels = cap.read();
            if let Some(dir) = &dir {
                pixels.save(dir.join(format!("{name}-{case}.png"))).unwrap();
            }
            pixels
        });
        assert_eq!(off, zero, "zero strength should disable AO on {name}");
        let mut previous = 0;
        let mut unit_p95 = 0;
        for (strength, on) in [(0.5, default), (1.0, unit), (3.0, mid), (5.0, max)] {
            let mut differences: Vec<_> = off
                .pixels()
                .zip(on.pixels())
                .filter(|(a, _)| a[3] == 255)
                .map(|(a, b)| {
                    assert_eq!(a[3], b[3]);
                    (0..3).map(|i| a[i].saturating_sub(b[i])).max().unwrap()
                })
                .collect();
            differences.sort_unstable();
            let p95 = differences[differences.len() * 95 / 100];
            let p99 = differences[differences.len() * 99 / 100];
            eprintln!(
                "{name} strength {strength} channel darkening p95={p95}, p99={p99}, max={}",
                differences.last().unwrap()
            );
            if strength == 1.0 {
                unit_p95 = p95;
            } else if strength == 5.0 && material == Material::Opaque {
                assert!(
                    u16::from(p95) >= 4 * u16::from(unit_p95),
                    "weak contacts on {name}"
                );
            }
            assert!(
                p99 > previous,
                "AO stopped increasing on {name} at {strength}"
            );
            previous = p99;
        }
    }
}

#[test]
#[ignore = "renders automatic label masks and exports using software or hardware Vulkan"]
fn whole_cartoon_label_survives_deferred_lighting() {
    let (rs, mut renderer, mut camera, mut scene) = vdw_fixture();
    populate_rep(
        &renderer,
        &rs,
        &mut scene,
        RepKind::Cartoon,
        Material::Opaque,
    );
    let rep = &mut scene.molecules[0].reps[0];
    rep.label = Some(crate::labels::Label::new("My representation".into()));
    let owner = rep.id;
    let [w, h] = [512, 512];
    for (name, shadow, ao) in [
        ("plain", false, false),
        ("shadow", true, false),
        ("ao", false, true),
    ] {
        camera.shadow.enabled = shadow;
        camera.ao.enabled = ao;
        let (view, proj) = (camera.view(), camera.proj(1.0));
        assert!(renderer.label_masks.prepare(&scene, true));
        renderer.render_scene(&rs, [w, h], view, proj, &camera, 0.0, &scene);
        assert!(!renderer.label_masks.collect(&rs.device));
        let footprint = renderer.label_masks.get(&owner).is_some();
        let live = renderer.read_live_for_test(&rs, [w, h]);
        let cap = renderer.capture_begin(&rs, w, h, view, proj, &camera, &scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let pixels = cap.read();
        if let Some(dir) = std::env::var_os("MOLAR_VIS_AUDIT_OUTPUT") {
            std::fs::create_dir_all(&dir).unwrap();
            pixels
                .save(std::path::PathBuf::from(dir).join(format!("label-{name}.png")))
                .unwrap();
        }
        assert!(footprint, "missing live cartoon label mask with {name}");
        let changed = live
            .read()
            .pixels()
            .zip(pixels.pixels())
            .filter(|(a, b)| a != b)
            .count();
        assert!(changed > 100, "missing exported label with {name}");
    }
}

#[test]
#[ignore = "compares a small ray-traced still with and without diffuse bounces"]
fn indirect_light_changes_traced_contacts() {
    let (rs, mut renderer, mut camera, scene) = vdw_fixture();
    camera.distance *= 0.6;
    camera.ao.enabled = false;
    let [w, h] = [96, 72];
    renderer.prepare_raytrace(&rs, &scene, &camera, [w, h], true);
    let [ambient, bounced] = [0.0, 1.0].map(|gi| {
        camera.gi = gi;
        let capture = renderer
            .capture_begin_raytrace(&rs, w, h, &camera, 8)
            .unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let image = capture.read();
        if let Some(dir) = std::env::var_os("MOLAR_VIS_AUDIT_OUTPUT") {
            std::fs::create_dir_all(&dir).unwrap();
            image
                .save(std::path::PathBuf::from(dir).join(format!("indirect-{gi}.png")))
                .unwrap();
        }
        image
    });
    let changes = ambient
        .pixels()
        .zip(bounced.pixels())
        .filter(|(a, b)| (0..3).any(|i| a[i].abs_diff(b[i]) > 5))
        .count();
    eprintln!("{changes} pixels changed by more than five channel levels");
    assert!(changes > 100);
}

fn report(name: &str, mut samples: Vec<f64>) {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let median = (samples[(n - 1) / 2] + samples[n / 2]) / 2.0;
    let p95 = samples[(n * 95).div_ceil(100) - 1];
    eprintln!("{name} n={n}, median {median:.3} ms, p95 {p95:.3} ms");
}

/// Rotate the order of the four lighting configurations. Each shadowed
/// frame is immediately repeated to separate map generation from filtering.
#[test]
#[ignore = "physical GPU audit of completed raster frame times"]
fn raster_frame_costs() {
    let (rs, mut renderer, mut camera, scene) = vdw_fixture();
    assert_ne!(rs.adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let names = [
        "plain",
        "AO",
        "shadow fresh",
        "shadow reused",
        "both fresh",
        "both reused",
    ];
    let mut times = names.map(|_| Vec::new());
    for i in 0..24 {
        camera.orientation = glam::Quat::from_rotation_y(i as f32 * 0.01);
        for j in 0..4 {
            let mode = (j + i) % 4;
            camera.ao.enabled = mode % 2 == 1;
            camera.shadow.enabled = mode >= 2;
            if camera.shadow.enabled {
                renderer.shadow_key = None;
            }
            for repeat in 0..=usize::from(camera.shadow.enabled) {
                let before = renderer.shadow_draw_count;
                let start = Instant::now();
                renderer.render_scene(
                    &rs,
                    [320, 240],
                    camera.view(),
                    camera.proj(4.0 / 3.0),
                    &camera,
                    1.0,
                    &scene,
                );
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                let ms = start.elapsed().as_secs_f64() * 1e3;
                assert_eq!(
                    renderer.shadow_draw_count - before,
                    u64::from(camera.shadow.enabled && repeat == 0)
                );
                if i >= 4 {
                    times[[0, 1, 2, 4][mode] + repeat].push(ms);
                }
            }
        }
    }
    for (name, samples) in names.into_iter().zip(times) {
        report(name, samples);
    }
}

/// Hold the enabled bit fixed so changing AO strength does not change the
/// tiling budget. Compare captures outside the timed interval.
#[test]
#[ignore = "physical GPU audit of AO cost and visible contribution at each GI setting"]
fn traced_ao_costs() {
    let (rs, mut renderer, mut camera, scene) = vdw_fixture();
    assert_ne!(rs.adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let size = [128, 96];
    let spp = 4;
    renderer.prepare_raytrace(&rs, &scene, &camera, size, true);
    camera.ao.enabled = true;
    camera.shadow.enabled = false;
    for gi in [0.0, 0.5, 1.0] {
        camera.gi = gi;
        let strengths = [0.0, 0.5];
        let mut times = strengths.map(|_| Vec::new());
        for i in 0..24 {
            for mode in [i % 2, 1 - i % 2] {
                camera.ao.strength = strengths[mode];
                let start = Instant::now();
                renderer.rt_still_begin(&rs, &camera, size, spp);
                assert!(renderer.rt_still_step(&rs, u32::MAX));
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                let ms = start.elapsed().as_secs_f64() * 1e3;
                assert_eq!(renderer.raytrace_samples(), spp);
                if i >= 4 {
                    times[mode].push(ms);
                }
            }
        }
        for (strength, samples) in strengths.into_iter().zip(times) {
            report(&format!("GI {gi}, AO {strength}"), samples);
        }
        let [zero, active] = strengths.map(|strength| {
            camera.ao.strength = strength;
            let cap = renderer
                .capture_begin_raytrace(&rs, size[0], size[1], &camera, spp)
                .unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            cap.read()
        });
        let changed = zero
            .pixels()
            .zip(active.pixels())
            .filter(|(a, b)| a != b)
            .count();
        eprintln!("GI {gi}, {changed} pixels changed");
    }
}

/// Matched views for visual review. Save the actual view with each pair so
/// that a reviewer can rotate the molecule or change the light in the app.
#[test]
#[ignore = "writes PNGs and desktop sessions into MOLAR_VIS_AUDIT_OUTPUT"]
fn comparison_views() {
    use crate::session::{Session, ViewState};
    let dir = std::path::PathBuf::from(std::env::var("MOLAR_VIS_AUDIT_OUTPUT").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let (rs, mut renderer, mut camera, mut scene) = vdw_fixture();
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    scene.molecules[0].source = crate::scene::MoleculeSource::File(path.canonicalize().unwrap());
    camera.distance *= 0.72;
    camera.shadow.enabled = true;
    camera.shadow.strength = 0.65;
    camera.ao.enabled = true;
    camera.ao.strength = 0.7;
    camera.background.kind = BgKind::Gradient;
    for (name, kind, material) in [
        ("vdw", RepKind::Vdw, Material::Opaque),
        ("sticks", RepKind::Licorice, Material::Opaque),
        ("ribbon", RepKind::Cartoon, Material::Opaque),
        ("surface", RepKind::Surface, Material::Opaque),
        ("nodes", RepKind::Vdw, Material::MolecularNodes),
        ("velvet", RepKind::Cartoon, Material::Velvet),
        ("glass", RepKind::Vdw, Material::Transparent),
    ] {
        populate_rep(&renderer, &rs, &mut scene, kind, material);
        let rep = &mut scene.molecules[0].reps[0];
        rep.sel_dirty = false;
        rep.geom_dirty = false;
        rep.coords_dirty = false;
        camera.gi = 0.0;
        let view = ViewState {
            camera: Some(camera),
            ..Default::default()
        };
        let session = Session::capture(&scene, view);
        std::fs::write(dir.join(format!("{name}.mvs")), session.to_json().unwrap()).unwrap();
        let cap = renderer.capture_begin(
            &rs,
            400,
            300,
            camera.view(),
            camera.proj(4.0 / 3.0),
            &camera,
            &scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read().save(dir.join(format!("{name}.png"))).unwrap();
        if std::env::var_os("MOLAR_VIS_RASTER_ONLY").is_some() {
            continue;
        }
        renderer.prepare_raytrace(&rs, &scene, &camera, [240, 180], true);
        for (i, gi) in [0.0, 0.5, 1.0].into_iter().enumerate() {
            camera.gi = gi;
            let cap = renderer
                .capture_begin_raytrace(&rs, 240, 180, &camera, 8)
                .unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            cap.read()
                .save(dir.join(format!("{name}-rt{i}.png")))
                .unwrap();
        }
    }
}

#[test]
fn saved_view_preserves_the_shared_light_axis() {
    let mut cam = Camera::frame_bbox(-Vec3::ONE, Vec3::ONE, 0.9);
    cam.orientation = glam::Quat::from_rotation_x(-0.4);
    cam.lighting.key_x = -0.75;
    cam.lighting.fill = 0.0;
    let encoded = serde_json::to_string(&cam).unwrap();
    assert!(!encoded.contains("\"unified\""));
    assert_eq!(cam, serde_json::from_str::<Camera>(&encoded).unwrap());
    cam.gi = 0.5;
    let u = SceneRenderer::rt_uniform(&cam, 160, 120, 4, 0);
    assert_eq!(u.bg[3], 0.5);
    let world = Vec3::from_slice(&u.light_dir[..3]);
    let axis = cam.view().transform_vector3(world);
    assert!(axis.abs_diff_eq(u.lighting.axis(), 1e-6));
    let (light_view, light_proj) =
        shadow_camera(cam.view(), cam.eye_depth_range(), cam.lighting.key_axis());
    let mapped = (light_proj * light_view).transform_vector3(world);
    assert!(mapped.x.abs() < 1e-6 && mapped.y.abs() < 1e-6 && mapped.z < 0.0);
    assert_eq!(std::mem::size_of::<CameraUniform>() as u64, CAMERA_STRIDE);
}

#[test]
fn ao_toggle_preserves_parameters_and_secondary_ray_bias() {
    let mut cam = Camera::default();
    assert!(!cam.ao.enabled);
    cam.ao.radius = 0.72;
    cam.ao.strength = 0.63;
    for (enabled, strength) in [(false, 0.0), (true, 0.63), (false, 0.0)] {
        cam.ao.enabled = enabled;
        let expected = [0.72, 0.015, strength, 0.0];
        assert_eq!(cam.ao_uniform(), expected);
        assert_eq!(SceneRenderer::rt_uniform(&cam, 160, 120, 4, 0).ao, expected);
    }
    cam.ao.enabled = true;
    for (strength, weights) in [
        (1.0, [1.0, 0.0]),
        (3.0, [1.0, 0.5]),
        (5.0, [1.0, 1.0]),
        (8.0, [1.0, 1.0]),
    ] {
        cam.ao.strength = strength;
        assert_eq!(cam.ao_uniform()[2..], weights);
        assert_eq!(
            SceneRenderer::rt_uniform(&cam, 160, 120, 4, 0).ao[2..],
            weights
        );
    }
}

/// Block the key while keeping a fixed view of a diffuse sphere. Even a
/// completely blocked key must leave the broad fill and ambient light intact.
#[test]
#[ignore = "native raster test, also runs on software Vulkan"]
fn key_shadows_preserve_fill() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(
        &rs,
        &RenderingSettings {
            ssaa: 1,
            shadow_res: 512,
            ..Default::default()
        },
    );
    let mut scene = Scene::default();
    for (i, p) in [Vec3::ZERO, Vec3::new(0.35, 0.0, 0.52)]
        .into_iter()
        .enumerate()
    {
        let atom = molar::prelude::Atom::new().with_name("C").guess();
        let data = crate::data::RawMolecule::single_atom("carbon", atom, p).unwrap();
        scene.add(data, &crate::settings::RepDefaults::default());
        populate_rep_at(
            &renderer,
            &rs,
            &mut scene,
            i,
            RepKind::Vdw,
            Material::Diffuse,
        );
    }
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.74), Vec3::splat(0.74), 1.0);
    camera.depth_cue.enabled = false;
    camera.lighting.key_x = 1.0;
    camera.lighting.key_y = 0.0;
    camera.lighting.fill = 0.5;
    camera.shadow.enabled = true;
    camera.shadow.strength = 1.0;
    camera.shadow.softness = crate::camera::Shadow::MIN_SOFTNESS;
    let mut read = |key, fill, intensity, blocker| {
        camera.lighting.key_x = key;
        camera.lighting.fill = fill;
        camera.lighting.intensity = intensity;
        scene.molecules[1].visible = blocker;
        let cap = renderer.capture_begin(
            &rs,
            128,
            128,
            camera.view(),
            camera.proj(1.0),
            &camera,
            &scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read().get_pixel(64, 64)[0]
    };
    let ambient = read(1.0, 0.0, 0.0, true);
    let fill = read(1.0, 0.5, 0.0, true);
    let blocked = read(1.0, 0.5, 1.0, true);
    let open = read(1.0, 0.5, 1.0, false);
    let moved = read(-1.0, 0.5, 1.0, true);
    eprintln!("ambient {ambient}, fill {fill}, blocked {blocked}, open {open}, moved {moved}");
    assert!(fill > ambient + 5);
    assert!(blocked.abs_diff(fill) <= 1);
    assert!(open > blocked + 20 && moved > blocked + 20);
}
