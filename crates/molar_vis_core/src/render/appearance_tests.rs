//! Appearance regressions compare actual raster and ray-traced pixels.
use super::*;
use crate::camera::{BgKind, Camera, Projection};

/// Reproducible end-to-end baseline for the rendering efficiency work. Run the
/// saved before/after release binaries alternately on the same adapter.
#[test]
#[ignore = "manual release performance and exact image/mesh comparison"]
fn audit_surface_and_render_baseline() {
    use crate::{geometry, scene::Representation};
    use std::{hint::black_box, time::Instant};
    let dir = std::path::PathBuf::from(std::env::var("MOLAR_VIS_AUDIT_OUTPUT")
        .expect("set MOLAR_VIS_AUDIT_OUTPUT to a separate before/after directory"));
    std::fs::create_dir_all(&dir).unwrap();
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type, wgpu::DeviceType::Cpu,
        "performance acceptance requires a physical GPU");
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    let raw = crate::data::load(path).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut metrics = Vec::new();
    let mut measure = |name: String, mut samples: Vec<f64>| {
        samples.sort_by(f64::total_cmp);
        let record = serde_json::json!({"stage": name, "n": samples.len(),
            "median_ms": samples[samples.len()/2],
            "p95_ms": samples[(samples.len()*95).div_ceil(100)-1], "samples_ms": samples});
        eprintln!("AUDIT {record}");
        metrics.push(record);
    };
    for quality in [0, 2, 4] {
        let mol = &mut scene.molecules[0];
        let mut rep = Representation::new(geometry::RepKind::Surface);
        if let geometry::RepParams::Surface { quality: q, .. } = &mut rep.params { *q = quality; }
        let sel = mol.data.select_all();
        let bound = mol.data.bind_with_state(&sel, mol.render_state());
        let mut times = Vec::new();
        let mut last = None;
        for iteration in 0..8 {
            let start = Instant::now();
            let geom = black_box(geometry::build(&bound, mol.n_atoms, &mol.bonds,
                &rep.params, rep.color_spec(), rep.material, None, true));
            if iteration > 0 { times.push(start.elapsed().as_secs_f64()*1000.0); }
            last = Some(geom);
        }
        measure(format!("surface-q{quality}"), times);
        let geom = last.unwrap();
        std::fs::write(dir.join(format!("surface-q{quality}-vertices.bin")), bytemuck::cast_slice(&geom.mesh.vertices)).unwrap();
        std::fs::write(dir.join(format!("surface-q{quality}-indices.bin")), bytemuck::cast_slice(&geom.mesh.indices)).unwrap();
        std::fs::write(dir.join(format!("surface-q{quality}-owners.bin")), bytemuck::cast_slice(&geom.mesh.vert_atom)).unwrap();
        rep.gpu = renderer.upload(&rs, &geom);
        rep.sel = Some(sel);
        rep.sel_dirty = false;
        rep.geom_dirty = false;
        rep.coords_dirty = false;
        rep.cache_geometry(geom, mol.n_atoms, true, false);
        mol.reps = vec![rep];
        for projection in [Projection::Orthographic, Projection::Perspective] {
            camera.projection = projection;
            for effects in [false, true] {
                camera.ao.enabled = effects;
                camera.shadow.enabled = effects;
                let mut times = Vec::new();
                for iteration in 0..24 {
                    // Exercise camera movement and shadow invalidation, excluding startup.
                    camera.orientation = glam::Quat::from_rotation_y(iteration as f32 * 0.01);
                    let start = Instant::now();
                    renderer.render_scene(&rs, [640,480], camera.view(), camera.proj(4.0/3.0),
                        &camera, 1.0, &scene);
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    if iteration >= 4 { times.push(start.elapsed().as_secs_f64()*1000.0); }
                }
                let label = format!("q{quality}-{projection:?}-effects{effects}");
                measure(format!("raster-{label}"), times);
                camera.orientation = glam::Quat::from_rotation_y(0.23);
                let cap = renderer.capture_begin(&rs, 640,480, camera.view(), camera.proj(4.0/3.0),
                    &camera, &scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                cap.read().save(dir.join(format!("{label}.png"))).unwrap();
            }
        }
    }
    std::fs::write(dir.join("metrics.json"), serde_json::to_vec_pretty(&metrics).unwrap()).unwrap();
}

#[test]
#[ignore = "physical GPU endpoint performance and before/after image comparison"]
fn audit_effect_endpoints() {
    use crate::{geometry::{self, RepKind}, material::Material, scene::Representation};
    let dir = std::path::PathBuf::from(std::env::var("MOLAR_VIS_AUDIT_OUTPUT").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let rep = Representation::new(RepKind::Surface);
    let mol = &scene.molecules[0];
    let sel = mol.data.select_all();
    let base = geometry::build(&mol.data.bind_with_state(&sel, mol.render_state()), mol.n_atoms,
        &mol.bonds, &rep.params, rep.color_spec(), Material::Opaque, None, true);
    let mut metrics = Vec::new();
    for material in Material::ALL {
        let mol = &mut scene.molecules[0];
        let mut rep = Representation::new(RepKind::Surface);
        rep.material = material;
        let mut geom = geometry::GeometryData { mesh: base.mesh.clone(), ..Default::default() };
        geometry::stamp_material(&mut geom, material);
        rep.gpu = renderer.upload(&rs, &geom);
        rep.sel = Some(mol.data.select_all());
        rep.sel_dirty = false; rep.geom_dirty = false; rep.coords_dirty = false;
        rep.cache_geometry(geom, mol.n_atoms, true, false);
        mol.reps = vec![rep];
        for projection in [Projection::Orthographic, Projection::Perspective] {
            camera.projection = projection;
            // Compare zero strength with disabling AO at a nonzero strength.
            for (case, (ao_enabled, ao, shadow, gi)) in [
                (true,0.0,0.0,0.0), (false,0.6,0.0,0.0), (true,0.6,0.0,0.0),
                (true,0.0,0.7,0.0), (true,0.6,0.7,1.0), (true,0.6,0.7,0.5),
                (true,0.00001,0.00001,0.99999),
            ].into_iter().enumerate() {
                camera.ao.enabled = ao_enabled; camera.ao.strength = ao;
                camera.shadow.enabled = true; camera.shadow.strength = shadow;
                camera.shadow.softness = 0.7; camera.gi = gi;
                camera.background.kind = BgKind::Gradient;
                camera.depth_cue.enabled = true;
                let label = format!("{material:?}-{projection:?}-{case}");
                let cap = renderer.capture_begin(&rs,192,144,camera.view(),camera.proj(4.0/3.0),
                    &camera,&scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                cap.read().save(dir.join(format!("raster-{label}.png"))).unwrap();
                renderer.prepare_raytrace(&rs,&scene,&camera,[192,144],true);
                let cap = renderer.capture_begin_raytrace(&rs,192,144,&camera,8).unwrap();
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                cap.read().save(dir.join(format!("trace-{label}.png"))).unwrap();
                if std::env::var_os("MOLAR_VIS_CAPTURE_ONLY").is_some() { continue; }
                if material != Material::Opaque || projection != Projection::Orthographic { continue; }
                for trace in [false,true] {
                    let mut samples = Vec::new();
                    for iteration in 0..18 {
                        // Rotate the view so moving-camera shadow work is included.
                        let mut moving = camera;
                        moving.orientation = glam::Quat::from_rotation_y(iteration as f32*0.01);
                        let start = std::time::Instant::now();
                        if trace {
                            renderer.rt_still_begin(&rs,&moving,[192,144],16);
                            while !renderer.rt_still_step(&rs,32) {
                                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                            }
                        } else {
                            renderer.render_scene(&rs,[640,480],moving.view(),moving.proj(4.0/3.0),
                                &moving,1.0,&scene);
                        }
                        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                        if iteration >= 3 { samples.push(start.elapsed().as_secs_f64()*1000.0); }
                    }
                    samples.sort_by(f64::total_cmp);
                    let record = serde_json::json!({"stage":format!("trace{trace}-{case}"),
                        "median_ms":samples[7],"p95_ms":samples[14],"samples_ms":samples});
                    eprintln!("EFFECT_BENCH {record}"); metrics.push(record);
                }
            }
        }
    }
    std::fs::write(dir.join("metrics.json"),serde_json::to_vec_pretty(&metrics).unwrap()).unwrap();
}

#[test]
#[ignore = "physical GPU paired raster shader timing and image comparison"]
fn zero_strength_raster_shader_paired_benchmark() {
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let mut renderer = SceneRenderer::new(&rs,&crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/../../tests/2lao.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min,raw.bbox_max,0.8);
    camera.ao.enabled = true; camera.shadow.enabled = true;
    camera.shadow.strength = 0.7; camera.shadow.softness = 0.7;
    let mut scene = Scene::default(); scene.add(raw,&crate::settings::RepDefaults::default());
    populate_rep(&renderer,&rs,&mut scene,crate::geometry::RepKind::Surface,crate::material::Material::Opaque);
    let current = renderer.lighting_pipeline.as_ref().unwrap().clone();
    let source = lit_shader_source(include_str!("shaders/ssao.wgsl"));
    let guard = "u.shadow_params.x <= 0.0";
    assert_eq!(source.matches(guard).count(),1);
    let original = ssao::build_pipeline_with_source(&rs.device,renderer.color_format,
        &renderer.ssao_bgl,&source.replace(guard,"false"));
    let pipelines = [original,current];
    for ao in [0.0,0.6] {
        camera.ao.strength = ao;
        let mut times = [Vec::new(),Vec::new()];
        let mut paired = Vec::new();
        for iteration in 0..56 {
            camera.orientation = glam::Quat::from_rotation_y(iteration as f32 * 0.003);
            let mut elapsed = [0.0;2];
            for mode in if iteration%2 == 0 { [0,1] } else { [1,0] } {
                renderer.lighting_pipeline = Some(pipelines[mode].clone());
                renderer.shadow_key = None;
                let start = std::time::Instant::now();
                renderer.render_scene(&rs,[640,480],camera.view(),camera.proj(4.0/3.0),
                    &camera,1.0,&scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                elapsed[mode] = start.elapsed().as_secs_f64()*1000.0;
                if iteration>=5 { times[mode].push(elapsed[mode]); }
            }
            if iteration>=5 { paired.push(100.0*(elapsed[1]/elapsed[0]-1.0)); }
        }
        let images = pipelines.each_ref().map(|pipeline| {
            renderer.lighting_pipeline = Some(pipeline.clone());
            let cap = renderer.capture_begin(&rs,192,144,camera.view(),camera.proj(4.0/3.0),
                &camera,&scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap(); cap.read()
        });
        assert_eq!(images[0],images[1]);
        paired.sort_by(f64::total_cmp);
        for (mode,samples) in times.iter_mut().enumerate() {
            samples.sort_by(f64::total_cmp);
            eprintln!("RASTER_GUARD {}",serde_json::json!({"ao":ao,"mode":mode,
                "median_ms":samples[25],"p95_ms":samples[48],"median_paired_percent":paired[25]}));
        }
    }
}

#[test]
#[ignore = "physical GPU target allocation, first-use timing, and image parity"]
fn transparency_targets_allocate_on_demand() {
    use crate::{geometry::RepKind,material::Material};
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type,wgpu::DeviceType::Cpu);
    let settings = crate::settings::RenderingSettings::default();
    let mut renderers = [SceneRenderer::new(&rs,&settings),SceneRenderer::new(&rs,&settings)];
    // The viewport must match the captures below, which calculate AO for every pixel.
    for renderer in &mut renderers { renderer.fast_occlusion = false; }
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/../../tests/2lao.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min,raw.bbox_max,0.8);
    camera.background.kind = BgKind::Gradient;
    let mut scene = Scene::default(); scene.add(raw,&crate::settings::RepDefaults::default());
    let install = |renderer: &mut SceneRenderer,size,full| {
        renderer.targets = Targets::new_with_oit(&rs.device,renderer.color_format,&renderer.oit_bgl,size,full);
        renderer.ssao_bind_group = make_ssao_bind_group(&rs.device,&renderer.ssao_bgl,
            &renderer.targets.depth_view,&renderer.targets.normal_view,&renderer.ssao_buf,
            &renderer.shadow_depth_view,&renderer.shadow_sampler,&renderer.sources);
    };
    let mut retained = None;
    for (case,(material,visible,size,effects)) in [
        (Material::Opaque,true,[160,120],false),
        (Material::Transparent,false,[160,120],false),
        (Material::Transparent,true,[160,120],true),
        (Material::Opaque,true,[160,120],true),
        (Material::Opaque,true,[192,144],false),
        (Material::Transparent,true,[192,144],false),
    ].into_iter().enumerate() {
        populate_rep(&renderers[1],&rs,&mut scene,RepKind::Surface,material);
        scene.molecules[0].reps[0].visible = visible;
        camera.ao.enabled = effects; camera.shadow.enabled = effects;
        let full_size = size.map(|n| n*settings.ssaa);
        if renderers[0].targets.size != full_size { install(&mut renderers[0],full_size,true); }
        let mut pictures = Vec::new();
        for renderer in &mut renderers {
            renderer.render_scene(&rs,size,camera.view(),camera.proj(4.0/3.0),
                &camera,1.0,&scene);
            let cap = renderer.begin_readback(&rs,&renderer.targets.color_tex,full_size,size);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap(); pictures.push(cap.read());
        }
        assert_eq!(pictures[0],pictures[1],"case {case}");
        let candidate = &mut renderers[1];
        let actual_size = [candidate.targets.accum_view.texture().width(),candidate.targets.accum_view.texture().height()];
        assert_eq!(actual_size,if matches!(case,0|1|4) { [1,1] } else { full_size });
        if case == 2 { retained = Some(candidate.targets.accum_view.clone()); }
        if case == 3 { assert_eq!(retained.as_ref().unwrap(),&candidate.targets.accum_view); }
        let live = candidate.targets.accum_view.clone();
        let cap = candidate.capture_begin(&rs,size[0],size[1],camera.view(),camera.proj(4.0/3.0),
            &camera,&scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        assert_eq!(pictures[0],cap.read());
        assert_eq!(live,candidate.targets.accum_view,"capture must restore live targets");
        if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
            std::fs::create_dir_all(&dir).unwrap();
            for (mode,picture) in pictures.iter().enumerate() {
                picture.save(format!("{dir}/oit-{case}-{mode}.png")).unwrap();
            }
        }
    }
    camera.ao.enabled = false; camera.shadow.enabled = false;
    for transparent in [false,true] {
        populate_rep(&renderers[1],&rs,&mut scene,RepKind::Surface,
            if transparent { Material::Transparent } else { Material::Opaque });
        for (resize,first_use) in [(true,false),(false,false),(false,true)] {
            if first_use && !transparent { continue; }
            let mut times = [Vec::new(),Vec::new()];
            let mut paired = Vec::new();
            for iteration in 0..36 {
                let mut elapsed = [0.0;2];
                for mode in if iteration%2 == 0 { [0,1] } else { [1,0] } {
                    let renderer = &mut renderers[mode];
                    if first_use { install(renderer,[640*settings.ssaa,480*settings.ssaa],mode==0); }
                    let start = std::time::Instant::now();
                    if resize || (iteration == 0 && !first_use) { install(renderer,[640*settings.ssaa,480*settings.ssaa],mode==0 || transparent); }
                    renderer.render_scene(&rs,[640,480],camera.view(),camera.proj(4.0/3.0),
                        &camera,1.0,&scene);
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    elapsed[mode] = start.elapsed().as_secs_f64()*1000.0;
                    if iteration>=5 { times[mode].push(elapsed[mode]); }
                }
                if iteration>=5 { paired.push(100.0*(elapsed[1]/elapsed[0]-1.0)); }
            }
            paired.sort_by(f64::total_cmp);
            for (mode,samples) in times.iter_mut().enumerate() {
                samples.sort_by(f64::total_cmp);
                eprintln!("OIT_TARGETS {}",serde_json::json!({"transparent":transparent,"resize":resize,"first_use":first_use,
                    "mode":mode,"median_ms":samples[15],"p95_ms":samples[29],"paired_percent":paired[15]}));
            }
        }
    }
}

#[test]
#[ignore = "physical GPU normal allocation lifecycle, timing, and image parity"]
fn normal_targets_allocate_on_demand() {
    use crate::{geometry::RepKind,material::Material};
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type,wgpu::DeviceType::Cpu);
    let settings = crate::settings::RenderingSettings::default();
    let mut renderers = [SceneRenderer::new(&rs,&settings),SceneRenderer::new(&rs,&settings)];
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/../../tests/2lao.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min,raw.bbox_max,0.8);
    camera.background.kind = BgKind::Gradient;
    camera.shadow.enabled = false;
    let mut scene = Scene::default(); scene.add(raw,&crate::settings::RepDefaults::default());
    let install = |renderer: &mut SceneRenderer,size,full| {
        renderer.targets = Targets::new_with_optional_targets(&rs.device,renderer.color_format,&renderer.oit_bgl,size,false,full);
        renderer.ssao_bind_group = make_ssao_bind_group(&rs.device,&renderer.ssao_bgl,
            &renderer.targets.depth_view,&renderer.targets.normal_view,&renderer.ssao_buf,
            &renderer.shadow_depth_view,&renderer.shadow_sampler,&renderer.sources);
    };
    for ssaa in [1,2] {
        for renderer in &mut renderers { renderer.ssaa=ssaa; install(renderer,[1,1],false); }
        let mut retained = None;
        for (case,(material,enabled,strength,size,full)) in [
            (Material::Opaque,false,0.0,[160,120],false),
            (Material::Opaque,true,0.6,[160,120],true),
            (Material::Opaque,false,0.0,[160,120],true),
            (Material::MolecularNodes,true,0.0,[192,144],false),
            (Material::MolecularNodes,false,0.6,[192,144],false),
            (Material::MolecularNodes,true,0.6,[192,144],true),
            (Material::Opaque,false,0.0,[160,120],false),
        ].into_iter().enumerate() {
            populate_rep(&renderers[1],&rs,&mut scene,RepKind::Surface,material);
            camera.ao.enabled = enabled; camera.ao.strength=strength;
            let full_size=size.map(|n| n*ssaa);
            if renderers[0].targets.size!=full_size {install(&mut renderers[0],full_size,true);}
            let mut pictures=Vec::new();
            for renderer in &mut renderers {
                renderer.render_scene(&rs,size,camera.view(),camera.proj(4.0/3.0),&camera,1.0,&scene);
                let cap=renderer.begin_readback(&rs,&renderer.targets.color_tex,full_size,size);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();pictures.push(cap.read());
            }
            assert_eq!(pictures[0],pictures[1],"ssaa {ssaa} case {case}");
            let renderer=&mut renderers[1];
            assert_eq!([renderer.targets._normal_tex.width(),renderer.targets._normal_tex.height()],
                if full {full_size} else {[1,1]});
            if case==1 {retained=Some(renderer.targets.normal_view.clone());}
            if case==2 {assert_eq!(retained.as_ref().unwrap(),&renderer.targets.normal_view);}
            let live=renderer.targets.normal_view.clone();
            // A temporary capture may need normals even while the live view does not.
            let mut capture_camera=camera; capture_camera.ao.enabled = true;capture_camera.ao.strength=0.6;
            let mut captures=Vec::new();
            for renderer in &mut renderers {
                let cap=renderer.capture_begin(&rs,192,144,capture_camera.view(),capture_camera.proj(4.0/3.0),
                    &capture_camera,&scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();captures.push(cap.read());
            }
            assert_eq!(captures[0],captures[1]);
            assert_eq!(live,renderers[1].targets.normal_view,"capture restores live normal bindings");
            // Render the live scene again to exercise the restored bind group.
            let renderer=&mut renderers[1];
            renderer.render_scene(&rs,size,camera.view(),camera.proj(4.0/3.0),&camera,1.0,&scene);
            let cap=renderer.begin_readback(&rs,&renderer.targets.color_tex,full_size,size);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();assert_eq!(pictures[0],cap.read());
            if let Ok(dir)=std::env::var("MOLAR_VIS_TEST_IMAGES") {
                std::fs::create_dir_all(&dir).unwrap();
                for (mode,picture) in pictures.iter().enumerate() {
                    picture.save(format!("{dir}/normal-{ssaa}-{case}-{mode}.png")).unwrap();
                }
            }
        }
    }
    populate_rep(&renderers[1],&rs,&mut scene,RepKind::Surface,Material::Opaque);
    for renderer in &mut renderers { renderer.ssaa=2; }
    for size in [[640,480],[1920,1080]] {
        let aspect=size[0] as f32/size[1] as f32;
        for (effects,resize,first_use) in [(false,true,false),(false,false,false),(true,true,false),(true,false,true)] {
            camera.ao.enabled = effects;camera.ao.strength=0.6;
            let mut times=[Vec::new(),Vec::new()]; let mut paired=Vec::new();
            for iteration in 0..36 {
                let mut elapsed=[0.0;2];
                for mode in if iteration%2==0 {[0,1]} else {[1,0]} {
                    let renderer=&mut renderers[mode];
                    // Keep steady targets; reset before timing first activation of effects.
                    if first_use || (iteration==0 && !resize) {
                        install(renderer,size.map(|n|n*2),mode==0 || (effects && !first_use));
                    }
                    let start=std::time::Instant::now();
                    if resize {install(renderer,size.map(|n|n*2),mode==0 || effects);}
                    renderer.render_scene(&rs,size,camera.view(),camera.proj(aspect),&camera,1.0,&scene);
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    elapsed[mode]=start.elapsed().as_secs_f64()*1000.0;
                    if iteration>=5 {times[mode].push(elapsed[mode]);}
                }
                if iteration>=5 {paired.push(100.0*(elapsed[1]/elapsed[0]-1.0));}
            }
            paired.sort_by(f64::total_cmp);
            for (mode,samples) in times.iter_mut().enumerate() {
                samples.sort_by(f64::total_cmp);
                eprintln!("NORMAL_TARGETS {}",serde_json::json!({"size":size,"effects":effects,"resize":resize,
                    "first_use":first_use,"mode":mode,"median_ms":samples[15],"p95_ms":samples[29],"paired_percent":paired[15]}));
            }
        }
    }
}

#[test]
#[ignore = "physical GPU normal attachment parity, frame timing, and startup cost"]
fn unused_normal_attachment_parity_and_performance() {
    use crate::{geometry::RepKind,material::Material};
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type,wgpu::DeviceType::Cpu);
    let settings = crate::settings::RenderingSettings::default();
    let mut startup = [Vec::new(),Vec::new()];
    for iteration in 0..14 {
        for mode in if iteration%2 == 0 { [0,1] } else { [1,0] } {
            let start = std::time::Instant::now();
            let renderer = SceneRenderer::new_with_color_only(&rs,&settings,mode==1);
            if iteration>=3 { startup[mode].push(start.elapsed().as_secs_f64()*1000.0); }
            drop(renderer);
        }
    }
    for (mode,times) in startup.iter_mut().enumerate() {
        times.sort_by(f64::total_cmp);
        eprintln!("NORMAL_STARTUP {}",serde_json::json!({"mode":mode,"median_ms":times[5],"p95_ms":times[10]}));
    }
    let mut renderers = [SceneRenderer::new_with_color_only(&rs,&settings,false),SceneRenderer::new(&rs,&settings)];
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/../../tests/2lao.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min,raw.bbox_max,0.8);
    camera.background.kind = BgKind::Gradient;
    let mut scene = Scene::default(); scene.add(raw,&crate::settings::RepDefaults::default());
    let capture = |renderer:&mut SceneRenderer,scene:&Scene,camera:&Camera| {
        let cap = renderer.capture_begin(&rs,192,144,camera.view(),camera.proj(4.0/3.0),
            camera,scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap(); cap.read()
    };
    for style in [RepKind::Vdw,RepKind::Licorice,RepKind::Lines,RepKind::Cartoon,RepKind::Surface] {
        for material in [Material::Opaque,Material::MolecularNodes,Material::FlatOutline,Material::Velvet,Material::Transparent] {
            populate_rep(&renderers[1],&rs,&mut scene,style,material);
            for projection in [Projection::Orthographic,Projection::Perspective] {
                camera.projection = projection;
                for (case,(enabled,strength,shadow)) in [(false,0.0,false),(true,0.0,false),
                    (true,0.6,false),(false,0.0,true)].into_iter().enumerate() {
                    camera.ao.enabled = enabled;camera.ao.strength=strength;camera.shadow.enabled=shadow;
                    let before = capture(&mut renderers[0],&scene,&camera);
                    let after = capture(&mut renderers[1],&scene,&camera);
                    assert_eq!(before,after,"{style:?}/{material:?}/{projection:?}/{case}");
                    if style==RepKind::Surface && projection==Projection::Orthographic {
                        if let Ok(dir)=std::env::var("MOLAR_VIS_TEST_IMAGES") {
                            std::fs::create_dir_all(&dir).unwrap();
                            before.save(format!("{dir}/{material:?}-{case}-before.png")).unwrap();
                            after.save(format!("{dir}/{material:?}-{case}-after.png")).unwrap();
                        }
                    }
                }
            }
        }
    }
    for style in [RepKind::Vdw,RepKind::Surface] {
        populate_rep(&renderers[1],&rs,&mut scene,style,Material::Opaque);
        camera.projection=Projection::Orthographic;
        for effects in [false,true] {
            camera.ao.enabled = effects;camera.ao.strength=0.6;camera.shadow.enabled=effects;
            let mut times=[Vec::new(),Vec::new()];
            let mut paired=Vec::new();
            for iteration in 0..36 {
                camera.orientation=glam::Quat::from_rotation_y(iteration as f32*0.003);
                let mut elapsed=[0.0;2];
                for mode in if iteration%2==0 { [0,1] } else { [1,0] } {
                    // Use identical target allocations for both attachment policies.
                    // Module sharing changes construction, not the resulting shader.
                    let renderer = &mut renderers[1];
                    renderer.force_normal = mode==0;
                    renderer.shadow_key = None;
                    let start=std::time::Instant::now();
                    renderer.render_scene(&rs,[640,480],camera.view(),camera.proj(4.0/3.0),
                        &camera,1.0,&scene);
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    elapsed[mode]=start.elapsed().as_secs_f64()*1000.0;
                    if iteration>=5 {times[mode].push(elapsed[mode]);}
                }
                if iteration>=5 {paired.push(100.0*(elapsed[1]/elapsed[0]-1.0));}
            }
            paired.sort_by(f64::total_cmp);
            for (mode,samples) in times.iter_mut().enumerate() {
                samples.sort_by(f64::total_cmp);
                eprintln!("NORMAL_FRAME {}",serde_json::json!({"style":format!("{style:?}"),"effects":effects,
                    "mode":mode,"median_ms":samples[15],"p95_ms":samples[29],"paired_percent":paired[15]}));
            }
        }
    }
    // The hover lens has a color-only render pass even when the base scene has effects.
    renderers[1].force_normal = false;
    // Give the legacy reference these compatible lens pipelines as well.
    renderers[0].sphere_pipeline[3]=renderers[1].sphere_pipeline[3].clone();
    renderers[0].cylinder_pipeline[3]=renderers[1].cylinder_pipeline[3].clone();
    let spheres = GeometryData { spheres:vec![SphereInstance {center:camera.target.to_array(),
        radius:0.2,color:0x80ff80ff,mat:Material::Opaque.pack_lighting(),pick:[0,0]}],..Default::default() };
    scene.molecules[0].hover_detail_gpu=renderers[1].upload(&rs,&spheres);
    scene.molecules[0].glow_gpu=renderers[1].upload(&rs,&spheres);
    assert_eq!(capture(&mut renderers[0],&scene,&camera),capture(&mut renderers[1],&scene,&camera));
}

#[test]
fn shared_shaders_validate_without_a_gpu() {
    let overlay = wgpu::naga::front::wgsl::parse_str(include_str!("shaders/surface_effects.wgsl")).unwrap();
    wgpu::naga::valid::Validator::new(wgpu::naga::valid::ValidationFlags::all(),
        wgpu::naga::valid::Capabilities::all()).validate(&overlay).unwrap();
    for (name, source) in [
        ("sphere", include_str!("shaders/sphere.wgsl")),
        ("cylinder", include_str!("shaders/cylinder.wgsl")),
        ("mesh", include_str!("shaders/mesh.wgsl")),
        ("line", include_str!("shaders/line.wgsl")),
        ("point", include_str!("shaders/point.wgsl")),
        ("ssao", include_str!("shaders/ssao.wgsl")),
        ("raytrace", include_str!("shaders/raytrace.wgsl")),
    ] {
        let source = lit_shader_source(source);
        let module = wgpu::naga::front::wgsl::parse_str(&source)
            .unwrap_or_else(|e| panic!("{name}: {}", e.emit_to_string(&source)));
        wgpu::naga::valid::Validator::new(
            wgpu::naga::valid::ValidationFlags::all(),
            wgpu::naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn envelope_shaders_validate_without_a_gpu() {
    for source in [
        include_str!("shaders/sphere.wgsl"),
        include_str!("shaders/cylinder.wgsl"),
    ] {
        for early_z in [false, true] {
            let source = inject_early_z(&envelope::shader(source, true), early_z);
            let module = wgpu::naga::front::wgsl::parse_str(&source)
                .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
            wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
}

#[test]
fn trace_effects_keep_world_units_and_the_raster_light_frame() {
    for radius in [0.1, 5.0, 50.0] {
        let mut camera = Camera::frame_bbox(Vec3::splat(-radius), Vec3::splat(radius), 0.8);
        camera.orientation = glam::Quat::from_rotation_y(0.7);
        let u = SceneRenderer::rt_uniform(&camera, 320, 240, 64, 0);
        assert_eq!(
            u.ao,
            camera.ao_uniform(),
            "AO must not change with scene size"
        );
        let direction = Vec3::from_slice(&u.light_dir[..3]);
        assert!((direction.length() - 1.0).abs() < 1e-6);
        assert_eq!(
            u.shadow[1], 0.0002,
            "ray bias must not grow with scene size"
        );
        let x = Vec3::from_slice(&u.shadow_u[..3]);
        let y = Vec3::from_slice(&u.shadow_v[..3]);
        assert!((x.length() - 1.0).abs() < 1e-6 && (y.length() - 1.0).abs() < 1e-6);
        assert!(x.cross(y).abs_diff_eq(direction, 1e-6));
    }
}

pub(super) fn gpu() -> RenderState {
    use std::sync::Arc;
    pollster::block_on(async {
        let instance = wgpu::Instance::default();
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions::default())
            .await
            .unwrap();
        eprintln!("Rendering on {:?}", adapter.get_info());
        let early_z = if std::env::var_os("MOLAR_VIS_TEST_EARLY_Z").is_some() {
            assert!(adapter.features().contains(wgpu::Features::SHADER_EARLY_DEPTH_TEST));
            wgpu::Features::SHADER_EARLY_DEPTH_TEST
        } else { wgpu::Features::empty() };
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                required_features: if crate::performance::enabled() {
                    adapter.features() & wgpu::Features::TIMESTAMP_QUERY
                } else { wgpu::Features::empty() } | early_z,
                ..Default::default()
            })
            .await
            .unwrap();
        let target_format = wgpu::TextureFormat::Rgba8Unorm;
        let renderer = Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
            &device,
            target_format,
            egui_wgpu::RendererOptions::default(),
        )));
        RenderState {
            available_adapters: vec![adapter.clone()],
            adapter,
            device,
            queue,
            target_format,
            renderer,
        }
    })
}

/// Close-up, native-resolution reproducer for inner ribbon AO and shadow artifacts.
/// MOLAR_VIS_HELIX_PDB selects a real structure; output is kept for visual inspection.
#[test]
#[ignore = "requires GPU; writes helix close-ups for visual inspection"]
fn helix_closeup_render() {
    use crate::{
        geometry,
        scene::Representation,
        secstruct::{SsClass, SsMap},
    };
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let path = std::env::var("MOLAR_VIS_HELIX_PDB")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb").into());
    let raw = crate::data::load(std::path::Path::new(&path)).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mol = &mut scene.molecules[0];
    let mut rep = Representation::new(geometry::RepKind::Cartoon);
    let sel = mol.data.select_all();
    let bound = mol.data.bind_with_state(&sel, mol.render_state());
    let ss = SsMap::compute(&bound, rep.ss_algo);
    let mut residues: Vec<_> = ss.entries().map(|(i, _)| i).collect();
    residues.sort_unstable();
    let mut runs = Vec::new();
    let mut run = Vec::new();
    for i in residues {
        if ss.class(i) == SsClass::Helix && run.last().is_none_or(|last| i == last + 1) {
            run.push(i);
        } else {
            if !run.is_empty() {
                runs.push(std::mem::take(&mut run));
            }
            if ss.class(i) == SsClass::Helix {
                run.push(i);
            }
        }
    }
    runs.push(run);
    let run = runs.into_iter().max_by_key(Vec::len).unwrap();
    eprintln!("Helix residues: {run:?}");
    let mut geom = geometry::build(
        &bound,
        mol.n_atoms,
        &mol.bonds,
        &rep.params,
        rep.color_spec(),
        rep.material,
        Some(&ss),
        true,
    );
    geom.mesh.indices = geom
        .mesh
        .indices
        .chunks_exact(3)
        .filter(|tri| {
            tri.iter()
                .all(|&i| run.contains(&(geom.mesh.vert_res[i as usize] as usize)))
        })
        .flatten()
        .copied()
        .collect();
    let points: Vec<_> = geom
        .mesh
        .indices
        .iter()
        .map(|&i| Vec3::from_array(geom.mesh.vertices[i as usize].pos))
        .collect();
    let center = points.iter().copied().sum::<Vec3>() / points.len() as f32;
    let mut axis = Vec3::new(0.3, 0.8, 0.5);
    for _ in 0..32 {
        axis = points
            .iter()
            .map(|p| (*p - center) * (*p - center).dot(axis))
            .sum::<Vec3>()
            .normalize();
    }
    let orbit: f32 = std::env::var("MOLAR_VIS_HELIX_ORBIT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.5);
    let rotation = glam::Quat::from_rotation_z(-0.25)
        * glam::Quat::from_rotation_y(orbit)
        * glam::Quat::from_rotation_arc(axis, Vec3::Y);
    for v in &mut geom.mesh.vertices {
        v.pos = (rotation * (Vec3::from_array(v.pos) - center)).to_array();
        v.normal = (rotation * Vec3::from_array(v.normal)).to_array();
        v.color = 0xffb044a0;
    }
    let mut lo = Vec3::splat(f32::INFINITY);
    let mut hi = Vec3::splat(f32::NEG_INFINITY);
    for &i in &geom.mesh.indices {
        let p = Vec3::from_array(geom.mesh.vertices[i as usize].pos);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    rep.gpu = renderer.upload(&rs, &geom);
    rep.sel = Some(sel);
    mol.reps = vec![rep];
    let mut camera = Camera::frame_bbox(lo, hi, 0.9);
    camera.distance *= 0.42;
    if std::env::var_os("MOLAR_VIS_HELIX_PERSPECTIVE").is_some() {
        camera.projection = Projection::Perspective;
    }
    camera.depth_cue.enabled = false;
    camera.background = crate::camera::Background::for_theme(false);
    camera.ao.strength = 0.8;
    camera.shadow.strength = 0.8;
    let dir = std::env::var("MOLAR_VIS_TEST_IMAGES").unwrap_or_else(|_| {
        std::env::temp_dir()
            .join("molar-helix-closeup")
            .to_string_lossy()
            .into_owned()
    });
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (640, 800);
    for effect in ["base", "ao", "shadow", "combined"] {
        camera.ao.enabled = matches!(effect, "ao" | "combined");
        camera.shadow.enabled = matches!(effect, "shadow" | "combined");
        let cap = renderer.capture_begin(
            &rs,
            w,
            h,
            camera.view(),
            camera.proj(w as f32 / h as f32),
            &camera,
            &scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
            .save(format!("{dir}/{effect}_raster.png"))
            .unwrap();
        renderer
            .raytracer
            .as_mut()
            .unwrap()
            .upload(&rs, &raytrace::RtScene::from_test_mesh(&geom.mesh, geometry::RepKind::Cartoon));
        let cap = renderer
            .capture_begin_raytrace(&rs, w, h, &camera, 64)
            .unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
            .save(format!("{dir}/{effect}_trace.png"))
            .unwrap();
    }
    let mut metric_dirs = vec![dir.clone()];
    if let Ok(before) = std::env::var("MOLAR_VIS_COMPARE_IMAGES") {
        metric_dirs.push(before);
    }
    for metric_dir in metric_dirs {
        for mode in ["raster", "trace"] {
            let base = image::open(format!("{metric_dir}/base_{mode}.png"))
                .unwrap()
                .to_rgba8();
            for effect in ["ao", "shadow"] {
                let effected = image::open(format!("{metric_dir}/{effect}_{mode}.png"))
                    .unwrap()
                    .to_rgba8();
                let mut roughness = 0.0;
                let mut count = 0;
                for y in 5..h - 5 {
                    for x in 5..w - 5 {
                        let coords = [(x, y), (x - 4, y), (x + 4, y), (x, y - 4), (x, y + 4)];
                        let values: Vec<_> = coords
                            .iter()
                            .map(|&(xx, yy)| base.get_pixel(xx, yy)[0] as f32)
                            .collect();
                        if values
                            .iter()
                            .any(|&v| v < 40.0 || v > 230.0 || (v - values[0]).abs() > 8.0)
                        {
                            continue;
                        }
                        let f: Vec<_> = coords
                            .iter()
                            .zip(&values)
                            .map(|(&(xx, yy), &b)| effected.get_pixel(xx, yy)[0] as f32 / b)
                            .collect();
                        roughness += ((f[1] - 2.0 * f[0] + f[2]).abs()
                            + (f[3] - 2.0 * f[0] + f[4]).abs())
                            as f64;
                        count += 1;
                    }
                }
                let curvature = roughness / count as f64;
                eprintln!(
                    "{metric_dir}/{effect}/{mode}: interior factor curvature {curvature} ({count} pixels)"
                );
                if metric_dir == dir {
                    assert!(
                        count > 10_000,
                        "close-up must contain a substantial smooth surface"
                    );
                    let limit = match (mode, effect) {
                        ("raster", "ao") => 0.0075,
                        ("trace", "ao") => 0.016,
                        _ => 0.04,
                    };
                    assert!(
                        curvature < limit,
                        "{effect}: patchy interior occlusion ({curvature})"
                    );
                    assert!(
                        effected
                            .pixels()
                            .zip(base.pixels())
                            .any(|(e, b)| b[0] < 230 && (e[0] as f32) < b[0] as f32 * 0.9),
                        "effect must remain visible"
                    );
                }
            }
        }
    }
    if let Ok(before) = std::env::var("MOLAR_VIS_COMPARE_IMAGES") {
        for name in ["ao_raster", "combined_raster", "combined_trace"] {
            let old = image::open(format!("{before}/{name}.png"))
                .unwrap()
                .to_rgba8();
            let new = image::open(format!("{dir}/{name}.png")).unwrap().to_rgba8();
            let mut pair = image::RgbaImage::new(w * 2, h);
            image::imageops::overlay(&mut pair, &old, 0, 0);
            image::imageops::overlay(&mut pair, &new, w as i64, 0);
            pair.save(format!("{dir}/{name}_comparison.png")).unwrap();
        }
    }
}

fn raster_and_trace(
    renderer: &mut SceneRenderer,
    rs: &RenderState,
    scene: &Scene,
    camera: &Camera,
) -> (image::RgbaImage, image::RgbaImage) {
    raster_and_trace_at(renderer, rs, scene, camera, 320, 240)
}

fn raster_and_trace_at(
    renderer: &mut SceneRenderer,
    rs: &RenderState,
    scene: &Scene,
    camera: &Camera,
    w: u32,
    h: u32,
) -> (image::RgbaImage, image::RgbaImage) {
    let cap = renderer.capture_begin(
        rs,
        w,
        h,
        camera.view(),
        camera.proj(w as f32 / h as f32),
        camera,
        scene,
    );
    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let raster = cap.read();
    renderer.prepare_raytrace(rs, scene, camera, [w, h], true);
    let cap = renderer
        .capture_begin_raytrace(rs, w, h, camera, 128)
        .unwrap();
    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    (raster, cap.read())
}

fn populate_rep(
    renderer: &SceneRenderer,
    rs: &RenderState,
    scene: &mut Scene,
    style: crate::geometry::RepKind,
    material: crate::material::Material,
) {
    populate_rep_at(renderer, rs, scene, 0, style, material);
}

fn populate_rep_at(
    renderer: &SceneRenderer,
    rs: &RenderState,
    scene: &mut Scene,
    molecule: usize,
    style: crate::geometry::RepKind,
    material: crate::material::Material,
) {
    use crate::{geometry, scene::Representation, secstruct::SsMap};
    let mol = &mut scene.molecules[molecule];
    let mut rep = Representation::new(style);
    rep.material = material;
    let sel = mol.data.select_all();
    let bound = mol.data.bind_with_state(&sel, mol.render_state());
    let ss =
        geometry::needs_ss(&rep.params, rep.color).then(|| SsMap::compute(&bound, rep.ss_algo));
    let geom = geometry::build(
        &bound,
        mol.n_atoms,
        &mol.bonds,
        &rep.params,
        rep.color_spec(),
        rep.material,
        ss.as_ref(),
        true,
    );
    rep.gpu = renderer.upload(rs, &geom);
    rep.cache_geometry(geom, mol.n_atoms, true, false);
    rep.sel = Some(sel);
    mol.reps = vec![rep];
}

#[test]
#[ignore = "requires native GPU; compares actual raster and ray-traced molecular images"]
fn molecular_appearance_matches_for_materials_effects_and_projections() {
    use crate::geometry::RepKind;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    let raw = crate::data::load(path).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    for style in [RepKind::Vdw, RepKind::Licorice, RepKind::Cartoon] {
        populate_rep(
            &renderer,
            &rs,
            &mut scene,
            style,
            crate::material::Material::Opaque,
        );
        for projection in [Projection::Orthographic, Projection::Perspective] {
            camera.projection = projection;
            for effect in ["base", "ao", "shadow", "combined", "gradient"] {
                camera.ao.enabled = matches!(effect, "ao" | "combined");
                camera.ao.strength = crate::camera::Ao::default().strength;
                camera.shadow.enabled = matches!(effect, "shadow" | "combined");
                camera.shadow.strength = 1.0;
                camera.background.kind = if effect == "gradient" {
                    BgKind::Gradient
                } else {
                    BgKind::Solid
                };
                let (raster, trace) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
                if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                    let dir = std::path::Path::new(&dir);
                    std::fs::create_dir_all(dir).unwrap();
                    raster
                        .save(dir.join(format!("{style:?}_{projection:?}_{effect}_raster.png")))
                        .unwrap();
                    trace
                        .save(dir.join(format!("{style:?}_{projection:?}_{effect}_trace.png")))
                        .unwrap();
                }
                let mut error = 0.0;
                let mut foreground_error = 0.0;
                let mut foreground_count = 0;
                for (r, t) in raster.pixels().zip(trace.pixels()) {
                    let delta: f64 = (0..3).map(|i| (r[i] as f64 - t[i] as f64).abs()).sum();
                    error += delta;
                    if effect != "gradient" && r.0[..3].iter().any(|&v| v > 30) {
                        foreground_error += delta;
                        foreground_count += 3;
                    }
                }
                let mae = error / (raster.width() * raster.height() * 3) as f64;
                let fg = foreground_error / foreground_count.max(1) as f64;
                eprintln!("{style:?}/{projection:?}/{effect}: MAE {mae:.2}, foreground {fg:.2}");
                assert!(
                    // Analytic soft shadows legitimately differ from the map filter at contacts.
                    mae < 3.0
                        && fg
                            < if matches!(effect, "shadow" | "combined") {
                                12.0
                            } else {
                                10.0
                            },
                    "appearance changed: {style:?}/{projection:?}/{effect}"
                );
                if effect == "gradient" {
                    for p in [(0, 0), (0, 239), (319, 0), (319, 239)] {
                        let (r, t) = (raster.get_pixel(p.0, p.1), trace.get_pixel(p.0, p.1));
                        assert!((0..3).all(|i| r[i].abs_diff(t[i]) <= 1), "gradient changed");
                    }
                }
            }
        }
    }
    // GI must not tone-map the backdrop. Moving the slab completely past the
    // molecule also checks that primary rays honor the camera's far clip plane.
    camera.background.kind = BgKind::Gradient;
    camera.gi = 1.0;
    camera.clip_offset = Vec3::Z * (-camera.scene_radius * 10.0);
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    let (raster, trace) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    assert!(raster
        .pixels()
        .zip(trace.pixels())
        .all(|(r, t)| (0..3).all(|i| r[i].abs_diff(t[i]) <= 1)));
}

#[test]
#[ignore = "requires native GPU; compares outlines, transparency and color-space compositing"]
fn materials_match_in_linear_and_srgb_targets() {
    use crate::{geometry::RepKind, material::Material};
    let mut rs = gpu();
    let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
    let raw = crate::data::load(path).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    camera.ao.enabled = true;
    camera.shadow.enabled = true;
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    for format in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    ] {
        rs.target_format = format;
        let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
        for style in [RepKind::Vdw, RepKind::Licorice, RepKind::Cartoon] {
            for material in [
                Material::Glossy,
                Material::Metal,
                Material::AoEdgy,
                Material::Transparent,
                Material::Glass,
                Material::Ghost,
            ] {
                populate_rep(&renderer, &rs, &mut scene, style, material);
                let (raster, trace) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
                let error: f64 = raster
                    .pixels()
                    .zip(trace.pixels())
                    .map(|(r, t)| (0..3).map(|i| r[i].abs_diff(t[i]) as f64).sum::<f64>())
                    .sum();
                let mae = error / (raster.width() * raster.height() * 3) as f64;
                eprintln!("{format:?}/{style:?}/{material:?}: MAE {mae:.2}");
                assert!(
                    mae < 3.0,
                    "material changed: {format:?}/{style:?}/{material:?}"
                );
            }
        }
        for style in [RepKind::Lines, RepKind::BallAndStick, RepKind::Surface] {
            populate_rep(&renderer, &rs, &mut scene, style, Material::Opaque);
            let (raster, trace) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
            let error: f64 = raster
                .pixels()
                .zip(trace.pixels())
                .map(|(r, t)| (0..3).map(|i| r[i].abs_diff(t[i]) as f64).sum::<f64>())
                .sum();
            let mae = error / (raster.width() * raster.height() * 3) as f64;
            eprintln!("{format:?}/{style:?}: MAE {mae:.2}");
            assert!(
                mae < 3.0,
                "geometry appearance changed: {format:?}/{style:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires native GPU; verifies that traced AO sees off-screen occluders"]
fn traced_ao_detects_blockers_absent_from_the_depth_buffer() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let atom = molar::prelude::Atom::new().with_name("C").guess();
    let raw = crate::data::RawMolecule::single_atom("ao target", atom.clone(), Vec3::ZERO).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.1), Vec3::splat(0.1), 0.8);
    camera.scene_radius = 1.0; // clip bounds include blockers, without widening the view
    camera.depth_cue.enabled = false;
    camera.ao.enabled = true;
    camera.ao.radius = 0.8;
    camera.ao.strength = 1.0;
    // Strength 1 darkens ambient light only, so use a material that shows nothing else.
    let mut options = Material::Opaque.options();
    (options.ambient, options.diffuse, options.specular) = (1.0, 0.0, 0.0);
    let ambient = Material::Opaque.with_options(options);
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, ambient);
    let (raster_open, trace_open) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    for i in 0..8 {
        let angle = i as f32 * std::f32::consts::TAU / 8.0;
        let pos = Vec3::new(0.45 * angle.cos(), 0.45 * angle.sin(), 0.30);
        scene.molecules[0].add_atom(&atom, pos).unwrap();
    }
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, ambient);
    let (raster_blocked, trace_blocked) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    let mean = |image: &image::RgbaImage| {
        let mut sum = 0.0;
        for y in 110..130 {
            for x in 150..170 {
                sum += image.get_pixel(x, y).0[..3]
                    .iter()
                    .map(|&v| v as f64)
                    .sum::<f64>();
            }
        }
        sum / (20.0 * 20.0 * 3.0)
    };
    let raster_change = mean(&raster_open) - mean(&raster_blocked);
    let trace_change = mean(&trace_open) - mean(&trace_blocked);
    eprintln!("Off-screen blockers: raster darkening {raster_change:.2}, traced AO darkening {trace_change:.2}");
    assert!(
        raster_change.abs() < 1.0,
        "blockers must remain absent from the raster depth buffer"
    );
    assert!(trace_change > 5.0, "traced AO must detect the 3D occluders");
    camera.ao.radius = 0.1; // the same blockers now lie outside the user's AO range
    let (_, short_range) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    assert!(
        (mean(&short_range) - mean(&trace_open)).abs() < 1.0,
        "AO radius must limit the rays in nm"
    );
}

#[test]
#[ignore = "requires native GPU; checks shadow acne, scene-size bias and penumbrae"]
fn traced_shadows_keep_lit_surfaces_clean_and_soften_cast_edges() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let atom = molar::prelude::Atom::new().with_name("C").guess();
    let raw = crate::data::RawMolecule::single_atom("shadow target", atom, Vec3::ZERO).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, Material::AoChalky);
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.2), Vec3::splat(0.2), 0.8);
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    let (_, open) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    camera.shadow.enabled = true;
    camera.shadow.strength = 1.0;
    camera.shadow.softness = 0.0;
    let (zero_raster, hard) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    camera.shadow.softness = crate::camera::Shadow::MIN_SOFTNESS;
    let (minimum_raster, minimum_trace) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    assert_eq!(zero_raster, minimum_raster, "zero softness must use the raster minimum");
    assert_eq!(hard, minimum_trace, "zero softness must use the RT minimum");
    // Central, light-facing sphere surface must not acquire shadow acne.
    for y in 105..125 {
        for x in 150..170 {
            assert!((0..3).all(|c| open.get_pixel(x, y)[c].abs_diff(hard.get_pixel(x, y)[c]) <= 1));
        }
    }
    camera.scene_radius = 20.0;
    let (_, large_bounds) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    assert!(
        hard.pixels()
            .zip(large_bounds.pixels())
            .all(|(a, b)| (0..3).all(|c| a[c].abs_diff(b[c]) <= 1)),
        "shadow bias must not erase contacts or shift the terminator with scene bounds"
    );
    // The key fades to zero at the terminator, so measure the penumbra of a cast
    // shadow. The blocker is outside the view and its edge crosses the target.
    let axis = camera.lighting.key_axis();
    let position = axis + axis.any_orthonormal_vector() * 0.17;
    let atom = molar::prelude::Atom::new().with_name("C").guess();
    let raw = crate::data::RawMolecule::single_atom("shadow blocker", atom, position).unwrap();
    scene.add(raw, &crate::settings::RepDefaults::default());
    populate_rep_at(&renderer, &rs, &mut scene, 1, RepKind::Vdw, Material::AoChalky);
    let mut shoot = |camera: &Camera| raster_and_trace(&mut renderer, &rs, &scene, camera).1;
    let hard = shoot(&camera);
    camera.shadow.softness = 1.0;
    let soft = shoot(&camera);
    camera.shadow.enabled = false;
    let unshadowed = shoot(&camera);
    assert!(
        open.pixels().zip(unshadowed.pixels()).all(|(a, b)| (0..3).all(|c| a[c].abs_diff(b[c]) <= 1)),
        "the blocker must stay outside the view"
    );
    camera.lighting.intensity = 0.0;
    let keyless = shoot(&camera);
    // Count pixels that receive between 10% and 90% of the key light.
    let partial = |im: &image::RgbaImage| {
        open.pixels()
            .zip(keyless.pixels())
            .zip(im.pixels())
            .filter(|((open, dark), p)| {
                let key = open[0] as f32 - dark[0] as f32;
                let visible = (p[0] as f32 - dark[0] as f32) / key;
                key > 30.0 && visible > 0.1 && visible < 0.9
            })
            .count()
    };
    eprintln!(
        "Partially shadowed pixels: hard {}, soft {}",
        partial(&hard),
        partial(&soft)
    );
    assert!(
        partial(&soft) > partial(&hard) + 100,
        "finite light must soften the edge of a cast shadow"
    );
}

#[test]
#[ignore = "requires native GPU; checks capsule exits after rejecting the near hemisphere"]
fn capsule_shadow_rays_find_the_valid_exit() {
    let rs = gpu();
    let source = include_str!("shaders/raytrace.wgsl");
    let start = source.find("fn ray_cylinder(").unwrap();
    let end = source[start..].find("// Möller").unwrap() + start;
    let source = format!(
        "struct Cyl {{ profile: vec4<f32>, lane: vec4<f32>, c0: vec4<f32>, c1: vec4<f32>, m: vec4<u32> }};\n{}\n\
        @group(0) @binding(0) var<storage, read_write> result: array<f32>;\n\
        @compute @workgroup_size(1) fn main() {{\n\
            let c = Cyl(vec4<f32>(0.0),vec4<f32>(0.0),vec4<f32>(0.0,0.0,0.0,0.2),vec4<f32>(0.0,0.0,1.0,0.0),vec4<u32>(0u));\n\
            result[0] = ray_cylinder(c, vec3<f32>(0.1,0.0,0.5), vec3<f32>(0.0,0.0,1.0), true);\n\
            result[1] = ray_cylinder(c, vec3<f32>(0.1,0.0,-0.1), vec3<f32>(0.0,0.0,1.0), true);\n\
        }}",
        format!("{}\n{}", &source[start..end], include_str!("shaders/bond_profile.wgsl"))
    );
    let shader = rs
        .device
        .create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("capsule-shadow-regression"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
    let pipeline = rs
        .device
        .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: None,
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });
    let output = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 8,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let readback = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 8,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let group = rs.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: output.as_entire_binding(),
        }],
    });
    let mut encoder = rs
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    {
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, 8);
    rs.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
        tx.send(r).unwrap();
    });
    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let bytes = readback.slice(..).get_mapped_range();
    let values: &[f32] = bytemuck::cast_slice(&bytes);
    let cap_height = (0.2_f32.powi(2) - 0.1_f32.powi(2)).sqrt();
    assert!((values[0] - (0.5 + cap_height)).abs() < 1e-5);
    assert!((values[1] - (1.1 + cap_height)).abs() < 1e-5);
}

#[test]
#[ignore = "requires native GPU; checks smooth surface self-occlusion and saves close-ups"]
fn smooth_surface_secondary_rays_do_not_create_triangle_patches() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let atom = molar::prelude::Atom::new().with_name("C").guess();
    let raw = crate::data::RawMolecule::single_atom("surface target", atom, Vec3::ZERO).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    populate_rep(
        &renderer,
        &rs,
        &mut scene,
        RepKind::Surface,
        Material::AoChalky,
    );
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.2), Vec3::splat(0.2), 0.8);
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    let (_, open) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    camera.ao.enabled = true;
    camera.ao.strength = 1.0;
    let (_, ao) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    let mut darkening = 0.0;
    let mut count = 0;
    for (a, b) in open.pixels().zip(ao.pixels()) {
        if a[0] > 50 {
            darkening += a[0].saturating_sub(b[0]) as f64;
            count += 1;
        }
    }
    let mean = darkening / count as f64;
    eprintln!("Convex surface self-AO darkening: {mean:.2}");
    assert!(
        mean < 3.0,
        "smooth convex surface must not acquire false self-occlusion patches"
    );
    camera.ao.enabled = false;
    camera.shadow.enabled = true;
    camera.shadow.strength = 1.0;
    camera.shadow.softness = 0.0;
    let (_, hard) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    // Fill and ambient light remain on the side that faces away from the key.
    let mut keyless = camera;
    keyless.lighting.intensity = 0.0;
    let (_, keyless) = raster_and_trace(&mut renderer, &rs, &scene, &keyless);
    let mol = &scene.molecules[0];
    let rep = &mol.reps[0];
    let bound = mol
        .data
        .bind_with_state(rep.sel.as_ref().unwrap(), mol.render_state());
    let geom = crate::geometry::build(
        &bound,
        mol.n_atoms,
        &mol.bonds,
        &rep.params,
        rep.color_spec(),
        rep.material,
        None,
        true,
    );
    let inverse = (camera.proj(320.0 / 240.0) * camera.view()).inverse();
    let light = camera
        .view()
        .inverse()
        .transform_vector3(LightingFrame::new(camera.lighting, false).axis())
        .normalize();
    let mut checked = 0;
    for y in (40..200).step_by(3) {
        for x in (60..260).step_by(3) {
            let ndc = Vec3::new(
                (x as f32 + 0.5) / 320.0 * 2.0 - 1.0,
                1.0 - (y as f32 + 0.5) / 240.0 * 2.0,
                0.0,
            );
            let origin = inverse.project_point3(ndc);
            let direction = (inverse.project_point3(ndc + Vec3::Z) - origin).normalize();
            let mut nearest = f32::INFINITY;
            let mut normal = Vec3::ZERO;
            for tri in geom.mesh.indices.chunks_exact(3) {
                let [a, b, c] = [
                    geom.mesh.vertices[tri[0] as usize],
                    geom.mesh.vertices[tri[1] as usize],
                    geom.mesh.vertices[tri[2] as usize],
                ];
                let pa = Vec3::from_array(a.pos);
                let e1 = Vec3::from_array(b.pos) - pa;
                let e2 = Vec3::from_array(c.pos) - pa;
                let cross = direction.cross(e2);
                let det = e1.dot(cross);
                if det.abs() < 1e-9 {
                    continue;
                }
                let offset = origin - pa;
                let u = offset.dot(cross) / det;
                let q = offset.cross(e1);
                let v = direction.dot(q) / det;
                let t = e2.dot(q) / det;
                if u < 0.0 || v < 0.0 || u + v > 1.0 || t <= 0.0 || t >= nearest {
                    continue;
                }
                nearest = t;
                normal = ((1.0 - u - v) * Vec3::from_array(a.normal)
                    + u * Vec3::from_array(b.normal)
                    + v * Vec3::from_array(c.normal))
                .normalize();
            }
            let facing = normal.dot(light);
            // Exclude silhouettes and the finite-light penumbra: even zero softness
            // softness now uses the minimum filtered light (angular radius 0.45*s).
            if nearest.is_finite()
                && normal.dot(-direction) > 0.4
                && facing.abs() > camera.shadow_uniform()[3] * 0.45 + 0.04
                && open.get_pixel(x, y)[0] > 50
            {
                let [shadowed, open, dark] = [&hard, &open, &keyless].map(|im| im.get_pixel(x, y)[0]);
                assert!(if facing > 0.0 { shadowed as f32 > open as f32 * 0.98 } else { shadowed.abs_diff(dark) <= 1 },
                "smooth shadow terminator disagrees with the normal at ({x},{y}): {facing}, {shadowed}, {open}, {dark}");
                checked += 1;
            }
        }
    }
    assert!(checked > 100);
    camera.ao.enabled = true;
    camera.shadow.strength = 0.8;
    camera.shadow.softness = 0.4;
    let (_, shadow) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    // Rejecting artificial exit hits must still preserve entry hits on a real blocker.
    // Full strength also darkens the diffuse light that dominates this material.
    camera.scene_radius = 1.0;
    camera.shadow.enabled = false;
    camera.ao.radius = 0.8;
    camera.ao.strength = crate::camera::Ao::MAX_STRENGTH;
    let (_, unblocked) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    let blocker_atom = molar::prelude::Atom::new().with_name("C").guess();
    let blocker = crate::data::RawMolecule::single_atom(
        "surface blocker",
        blocker_atom,
        Vec3::new(0.35, 0.0, 0.3),
    )
    .unwrap();
    scene.add(blocker, &crate::settings::RepDefaults::default());
    populate_rep_at(
        &renderer,
        &rs,
        &mut scene,
        1,
        RepKind::Surface,
        Material::AoChalky,
    );
    let (_, blocked) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
    let mut blocker_darkening = 0.0;
    for y in 110..130 {
        for x in 150..170 {
            blocker_darkening += unblocked.get_pixel(x, y)[0] as f64 - blocked.get_pixel(x, y)[0] as f64;
        }
    }
    blocker_darkening /= 400.0;
    eprintln!("Closed surface blocker darkening: {blocker_darkening:.2}");
    assert!(
        blocker_darkening > 3.0,
        "real closed-surface blockers must still occlude"
    );
    if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
        let dir = std::path::Path::new(&dir);
        std::fs::create_dir_all(dir).unwrap();
        open.save(dir.join("surface_convex_open.png")).unwrap();
        ao.save(dir.join("surface_convex_ao.png")).unwrap();
        shadow.save(dir.join("surface_convex_shadow.png")).unwrap();
        let path =
            std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
        let raw = crate::data::load(path).unwrap();
        camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
        camera.target.z = raw.bbox_max.z - 0.5;
        camera.distance *= 0.35;
        camera.depth_cue.enabled = false;
        camera.ao.enabled = true;
        camera.shadow.enabled = true;
        camera.shadow.strength = 0.5;
        camera.background.color = [1.0, 1.0, 1.0, 1.0];
        scene = Scene::default();
        scene.add(raw, &crate::settings::RepDefaults::default());
        populate_rep(
            &renderer,
            &rs,
            &mut scene,
            RepKind::Surface,
            Material::AoChalky,
        );
        camera.shadow.enabled = false;
        let (_, unshadowed) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 640, 480);
        unshadowed.save(dir.join("surface_closeup_ao.png")).unwrap();
        camera.shadow.enabled = true;
        let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 640, 480);
        raster.save(dir.join("surface_closeup_raster.png")).unwrap();
        trace.save(dir.join("surface_closeup_trace.png")).unwrap();
        if std::env::var_os("MOLAR_VIS_SHADOW_SWEEP").is_some() {
            camera.ao.enabled = false;
            camera.shadow.strength = 0.6;
            for softness in [0.0, 0.05, 0.1, 0.15, 0.2] {
                camera.shadow.softness = softness;
                let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 640, 480);
                raster.save(dir.join(format!("surface_softness_{softness:.2}_raster.png"))).unwrap();
                trace.save(dir.join(format!("surface_softness_{softness:.2}_trace.png"))).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "requires native GPU; compares transparent envelope pixels"]
fn transparent_envelope_renders_duplicate_primitives_once() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    assert!(renderer.envelope_bgl.is_some());
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/2lao.pdb"
    )))
    .unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let material = crate::material::Material::Transparent;
    let color = ((material.opacity_u8() as u32) << 24) | 0x00b06030;
    let capsule = CylinderInstance {
        p0: [-0.4, 0.0, 0.0],
        p1: [0.4, 0.0, 0.0],
        radius: 0.1,
        color,
        color1: color,
        mat: material.pack_lighting(),
        offset: [0.0; 2],
                    profile: [0.0; 4],
                    smoothing: 0.0,
                    color_blend: 0.0,
    };
    let mut geom = GeometryData {
        cylinders: vec![capsule],
        ..Default::default()
    };
    let mut rep = crate::scene::Representation::new(crate::geometry::RepKind::Licorice);
    rep.material = material;
    rep.gpu = renderer.upload(&rs, &geom);
    scene.molecules[0].reps = vec![rep];
    let mut camera = Camera::frame_bbox(Vec3::new(-0.6, -0.3, -0.2), Vec3::new(0.6, 0.3, 0.2), 0.8);
    camera.projection = Projection::Orthographic;
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.background = crate::camera::Background::for_theme(false);
    let capture = |renderer: &mut SceneRenderer, scene: &Scene| {
        let cap = renderer.capture_begin(
            &rs,
            320,
            240,
            camera.view(),
            camera.proj(320.0 / 240.0),
            &camera,
            scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
    };
    let single = capture(&mut renderer, &scene);
    geom.cylinders.push(capsule);
    scene.molecules[0].reps[0].gpu = renderer.upload(&rs, &geom);
    let union = capture(&mut renderer, &scene);
    scene.molecules[0].reps[0].gpu.envelope = None;
    let overlapping = capture(&mut renderer, &scene);
    let error = |a: &image::RgbaImage, b: &image::RgbaImage| -> u64 {
        a.as_raw()
            .iter()
            .zip(b.as_raw())
            .map(|(x, y)| x.abs_diff(*y) as u64)
            .sum()
    };
    assert!(
        error(&single, &overlapping) > 10000,
        "baseline must reproduce overlap darkening"
    );
    assert!(
        error(&single, &union) < 100,
        "duplicate surfaces must contribute exactly once"
    );
    let dir =
        std::env::var("MOLAR_VIS_TEST_IMAGES").unwrap_or_else(|_| "/tmp/molar-envelope".into());
    std::fs::create_dir_all(&dir).unwrap();
    single.save(format!("{dir}/single.png")).unwrap();
    union.save(format!("{dir}/envelope.png")).unwrap();
    overlapping.save(format!("{dir}/overlap.png")).unwrap();
}

#[test]
#[ignore = "requires native GPU; saves molecule envelope comparisons and measures frames"]
fn transparent_envelope_molecule_preview() {
    let rs = gpu();
    let mut settings = crate::settings::RenderingSettings::default();
    settings.ssaa = 1;
    let mut renderer = SceneRenderer::new(&rs, &settings);
    let input = std::env::var("MOLAR_VIS_ENVELOPE_INPUT").unwrap_or_else(|_| concat!(
        env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"
    ).into());
    let raw = crate::data::load(std::path::Path::new(&input))
    .unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let dir =
        std::env::var("MOLAR_VIS_TEST_IMAGES").unwrap_or_else(|_| "/tmp/molar-envelope".into());
    std::fs::create_dir_all(&dir).unwrap();
    for kind in [
        crate::geometry::RepKind::BallAndStick,
        crate::geometry::RepKind::Licorice,
    ] {
        let mol = &mut scene.molecules[0];
        let mut rep = crate::scene::Representation::new(kind);
        rep.material = crate::material::Material::Transparent;
        if let crate::geometry::RepParams::BallAndStick { bond_smoothing, .. } = &mut rep.params {
            *bond_smoothing = std::env::var("MOLAR_VIS_SMOOTH_JOINS").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0);
        }
        let selection =
            std::env::var("MOLAR_VIS_ENVELOPE_SELECTION").unwrap_or_else(|_| "resid 1:3".into());
        let (expr, sel) = mol.data.evaluate(&selection).unwrap();
        let bound = mol.data.bind_with_state(&sel, mol.render_state());
        let geom = crate::geometry::build(
            &bound,
            mol.n_atoms,
            &mol.bonds,
            &rep.params,
            rep.color_spec(),
            rep.material,
            None,
            false,
        );
        let mut lo = Vec3::splat(f32::INFINITY);
        let mut hi = Vec3::splat(f32::NEG_INFINITY);
        for s in &geom.spheres {
            let p = Vec3::from_array(s.center);
            lo = lo.min(p - Vec3::splat(s.radius));
            hi = hi.max(p + Vec3::splat(s.radius));
        }
        for c in &geom.cylinders {
            for p in [c.p0, c.p1] {
                let p = Vec3::from_array(p);
                lo = lo.min(p - Vec3::splat(c.radius));
                hi = hi.max(p + Vec3::splat(c.radius));
            }
        }
        drop(bound);
        rep.gpu = renderer.upload(&rs, &geom);
        rep.expr = Some(expr);
        rep.sel = Some(sel);
        mol.reps = vec![rep];
        let mut camera = Camera::frame_bbox(lo, hi, 0.8);
        camera.orientation = glam::Quat::from_rotation_y(0.5) * glam::Quat::from_rotation_x(0.3);
        camera.projection = Projection::Orthographic;
        camera.depth_cue.enabled = false;
        camera.ao.enabled = false;
        camera.shadow.enabled = false;
        camera.background = crate::camera::Background::for_theme(false);
        let (w, h) = (640, 480);
        let capture = |renderer: &mut SceneRenderer, scene: &Scene| {
            let cap = renderer.capture_begin(
                &rs,
                w,
                h,
                camera.view(),
                camera.proj(w as f32 / h as f32),
                &camera,
                scene,
            );
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            cap.read()
        };
        let envelope = scene.molecules[0].reps[0].gpu.envelope.take();
        let before = capture(&mut renderer, &scene);
        let mut times = Vec::new();
        for _ in 0..9 {
            let t = std::time::Instant::now();
            capture(&mut renderer, &scene);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let baseline = times[4];
        scene.molecules[0].reps[0].gpu.envelope = envelope;
        let after = capture(&mut renderer, &scene);
        times.clear();
        for _ in 0..9 {
            let t = std::time::Instant::now();
            capture(&mut renderer, &scene);
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        eprintln!("{kind:?}: baseline {baseline:.2} ms, envelope {:.2} ms (capture + GPU wait + readback)", times[4]);
        let mut pair = image::RgbaImage::new(w * 2, h);
        image::imageops::overlay(&mut pair, &before, 0, 0);
        image::imageops::overlay(&mut pair, &after, w as i64, 0);
        pair.save(format!("{dir}/{kind:?}_comparison.png")).unwrap();
        if kind == crate::geometry::RepKind::BallAndStick || std::env::var_os("MOLAR_VIS_ENVELOPE_INPUT").is_none() {
            assert!(before.as_raw() != after.as_raw(), "envelope must remove intersection layers");
        }
        renderer.prepare_raytrace(&rs, &scene, &camera, [w, h], false);
        let rt = renderer
            .capture_begin_raytrace(&rs, w, h, &camera, 16)
            .unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rt.read()
            .save(format!("{dir}/{kind:?}_raytrace.png"))
            .unwrap();
    }
}


#[test]
#[ignore = "requires a GPU adapter; checks same-size mesh connectivity updates"]
fn mesh_update_replaces_indices_when_counts_match() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/2lao.pdb"
    )))
    .unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut rep = crate::scene::Representation::new(crate::geometry::RepKind::Surface);
    let mut geom = GeometryData::default();
    geom.mesh.vertices = [
        [-1.0, -1.0, 0.0],
        [1.0, -1.0, 0.0],
        [1.0, 1.0, 0.0],
        [-1.0, 1.0, 0.0],
    ]
    .into_iter()
    .map(|pos| MeshVertex {
        pos,
        normal: [0.0, 0.0, 1.0],
        color: 0xffffffff,
        mat: crate::material::Material::default().pack_lighting(),
    })
    .collect();
    geom.mesh.indices = vec![0, 1, 2];
    rep.gpu = renderer.upload(&rs, &geom);
    scene.molecules[0].reps = vec![rep];
    let camera = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.8);
    let capture = |renderer: &mut SceneRenderer, scene: &Scene| {
        let cap = renderer.capture_begin(
            &rs,
            64,
            64,
            camera.view(),
            camera.proj(1.0),
            &camera,
            scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
    };
    let before = capture(&mut renderer, &scene);
    geom.mesh.indices = vec![0, 2, 3];
    renderer.update(&rs, &mut scene.molecules[0].reps[0].gpu, &geom);
    let updated = capture(&mut renderer, &scene);
    scene.molecules[0].reps[0].gpu = renderer.upload(&rs, &geom);
    let fresh = capture(&mut renderer, &scene);
    assert_ne!(before, fresh, "fixture must expose the connectivity change");
    assert_eq!(updated, fresh, "in-place update must match a fresh upload");
}

#[test]
#[ignore = "requires a GPU adapter; checks cached trace bindings across uploads and resizes"]
fn raytrace_bindings_follow_scene_and_accumulator_replacement() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let camera = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.8);
    let mut mesh = crate::geometry::MeshData::default();
    mesh.vertices = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]]
        .into_iter()
        .map(|pos| MeshVertex {
            pos,
            normal: [0.0, 0.0, 1.0],
            color: 0xff0000ff,
            mat: crate::material::Material::default().pack_lighting(),
        })
        .collect();
    mesh.indices = vec![0, 1, 2];
    let upload = |renderer: &mut SceneRenderer, mesh: &crate::geometry::MeshData| {
        renderer.raytracer.as_mut().unwrap().upload(
            &rs,
            &raytrace::RtScene::from_test_mesh(mesh, crate::geometry::RepKind::Cartoon),
        );
    };
    let capture = |renderer: &mut SceneRenderer, size| {
        // 64 samples span multiple chunks, exercising both ping-pong bindings.
        let cap = renderer
            .capture_begin_raytrace(&rs, size, size, &camera, 64)
            .unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
    };
    upload(&mut renderer, &mesh);
    let red = capture(&mut renderer, 16);
    assert_eq!(red, capture(&mut renderer, 16));
    for vertex in &mut mesh.vertices {
        vertex.color = 0xff00ff00;
    }
    upload(&mut renderer, &mesh);
    let green = capture(&mut renderer, 16);
    assert_ne!(
        red, green,
        "scene replacement must update the bound buffers"
    );
    capture(&mut renderer, 32);
    assert_eq!(
        green,
        capture(&mut renderer, 16),
        "resizing must rebind accumulators"
    );
}

#[test]
#[ignore = "requires a GPU adapter; compares depth-only and color-output shadow pipelines"]
fn depth_only_shadows_match_opaque_pipeline_depth() {
    use crate::geometry::RepKind;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/2lao.pdb"
    )))
    .unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let depth_pipelines = [
        renderer.sphere_shadow_pipeline.clone(),
        renderer.cylinder_shadow_pipeline.clone(),
        renderer.mesh_shadow_pipeline.clone(),
    ];
    let legacy_pipelines = [
        renderer.sphere_pipeline[0].clone(),
        renderer.cylinder_pipeline[0].clone(),
        mesh::build_pipeline(
            &rs.device,
            DEPTH_FORMAT,
            &renderer.camera_bgl,
            &opaque_targets(renderer.color_format, renderer.oit_enabled),
            true,
            wgpu::CompareFunction::Less,
            "fs_shadow",
            None,
        ),
    ];
    let extent = wgpu::Extent3d {
        width: 64,
        height: 64,
        depth_or_array_layers: 1,
    };
    let texture = |format, usage| {
        rs.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let depth = texture(
        DEPTH_FORMAT,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let depth_view = depth.create_view(&Default::default());
    let color = texture(
        renderer.color_format,
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    )
    .create_view(&Default::default());
    let normal = texture(NORMAL_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT)
        .create_view(&Default::default());
    let readback = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64 * 256,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let read = |renderer: &mut SceneRenderer, legacy: bool, scene: &Scene| {
        let pipelines = if legacy {
            &legacy_pipelines
        } else {
            &depth_pipelines
        };
        renderer.sphere_shadow_pipeline = pipelines[0].clone();
        renderer.cylinder_shadow_pipeline = pipelines[1].clone();
        renderer.mesh_shadow_pipeline = pipelines[2].clone();
        let colors: Vec<_> = if legacy {
            [&color, &normal]
                .into_iter()
                .map(|view| {
                    Some(wgpu::RenderPassColorAttachment {
                        view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Discard,
                        },
                    })
                })
                .collect()
        } else {
            Vec::new()
        };
        let mut encoder = rs.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &colors,
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let images: Vec<_> = scene.molecules.iter().map(|m| vec![vec![0]; m.reps.len()]).collect();
            renderer.draw_shadow_casters(&mut pass, scene, 0, &images, &[bytemuck::Zeroable::zeroed()]);
        }
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &depth,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::DepthOnly,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(64),
                },
            },
            extent,
        );
        rs.queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| tx.send(result).unwrap());
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rx.recv().unwrap().unwrap();
        let bytes = readback.slice(..).get_mapped_range().to_vec();
        readback.unmap();
        bytes
    };
    for style in [
        RepKind::Vdw,
        RepKind::Licorice,
        RepKind::BallAndStick,
        RepKind::Cartoon,
        RepKind::Surface,
    ] {
        populate_rep(
            &renderer,
            &rs,
            &mut scene,
            style,
            crate::material::Material::Opaque,
        );
        for projection in [Projection::Orthographic, Projection::Perspective] {
            camera.projection = projection;
            let uniform = CameraUniform::new(
                camera.view(),
                camera.proj(1.0),
                camera.is_perspective(),
                [64.0, 64.0],
                camera.cue_uniform(),
                camera.background.fog_color(),
                camera.eye_depth_range(),
                1.0,
                [0.0; 4],
            );
            rs.queue
                .write_buffer(&renderer.camera_buf, 0, bytemuck::bytes_of(&uniform));
            let before = read(&mut renderer, true, &scene);
            let after = read(&mut renderer, false, &scene);
            assert!(
                before
                    .chunks_exact(4)
                    .any(|b| f32::from_le_bytes(b.try_into().unwrap()) < 1.0),
                "fixture must draw shadow depth: {style:?}"
            );
            assert_eq!(
                before, after,
                "{style:?} {projection:?}: depth must remain exact"
            );
        }
    }
}

#[test]
#[ignore = "requires a GPU adapter; checks pick buffer reuse and active draw counts"]
fn pick_buffers_reuse_capacity_and_drop_removed_atoms() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/2lao.pdb"
    )))
    .unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let uniform = CameraUniform::new(
        Mat4::IDENTITY,
        Mat4::orthographic_rh(-2.0, 2.0, -2.0, 2.0, 0.1, 10.0),
        false,
        [64.0, 64.0],
        [0.0; 4],
        [0.0; 4],
        [0.1, 10.0],
        1.0,
        [0.0; 4],
    );
    rs.queue
        .write_buffer(&renderer.camera_buf, 0, bytemuck::bytes_of(&uniform));
    let mut pick = PickGeometry::default();
    pick.spheres = [-1.0, 1.0]
        .into_iter()
        .enumerate()
        .map(|(id, x)| SphereInstance {
            center: [x, 0.0, -3.0],
            radius: 0.4,
            color: 0,
            mat: 0,
            pick: [1, id as u32],
        })
        .collect();
    pick.vertices = (0..6)
        .map(|i| PickVertex {
            pos: [i as f32 * 0.1, -1.5, -3.0],
            pick: [1, 0],
        })
        .collect();
    pick.indices = vec![0, 1, 2, 3, 4, 5];
    let all_spheres = pick.spheres.clone();
    let all_vertices = pick.vertices.clone();
    let all_indices = pick.indices.clone();
    renderer.update_pick(&rs, &mut scene.molecules[0].pick_gpu, &pick);
    let gpu = &scene.molecules[0].pick_gpu;
    let sphere_buffer = gpu.spheres.as_ref().unwrap().buffer.clone();
    let vertex_buffer = gpu.mesh.as_ref().unwrap().vertices.clone();
    let index_buffer = gpu.mesh.as_ref().unwrap().indices.clone();
    let query = |renderer: &mut SceneRenderer, scene: &Scene| {
        renderer.request_pick(&rs, scene, 48, 32, [64, 64]);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        renderer.poll_pick(&rs).expect("readback must complete")
    };
    assert_eq!(query(&mut renderer, &scene), Some((0, 0, 1)));
    for count in [1, 2] {
        pick.spheres = all_spheres[..count].to_vec();
        pick.vertices = all_vertices[..count * 3].to_vec();
        pick.indices = all_indices[..count * 3].to_vec();
        renderer.update_pick(&rs, &mut scene.molecules[0].pick_gpu, &pick);
        let gpu = &scene.molecules[0].pick_gpu;
        assert_eq!(gpu.spheres.as_ref().unwrap().buffer, sphere_buffer);
        assert_eq!(gpu.mesh.as_ref().unwrap().vertices, vertex_buffer);
        assert_eq!(gpu.mesh.as_ref().unwrap().indices, index_buffer);
        assert_eq!(gpu.spheres.as_ref().unwrap().count, count as u32);
        assert_eq!(gpu.mesh.as_ref().unwrap().index_count, (count * 3) as u32);
        assert_eq!(
            query(&mut renderer, &scene),
            if count == 1 { None } else { Some((0, 0, 1)) }
        );
    }
    pick.spheres.push(all_spheres[0]);
    renderer.update_pick(&rs, &mut scene.molecules[0].pick_gpu, &pick);
    assert_ne!(
        scene.molecules[0].pick_gpu.spheres.as_ref().unwrap().buffer,
        sphere_buffer
    );
    renderer.update_pick(
        &rs,
        &mut scene.molecules[0].pick_gpu,
        &PickGeometry::default(),
    );
    assert!(!scene.molecules[0].pick_gpu.has_geometry());
    assert_eq!(query(&mut renderer, &scene), None);
}

#[test]
#[ignore = "requires native GPU; compares fixed kernels against the original shader"]
fn precomputed_effect_kernel_matches_original_images() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"
    ))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let original = lit_shader_source(include_str!("shaders/ssao.wgsl"))
        .replace("return AO_DISK[u32(index)];", "let fi = index + 0.5; let angle = fi * 2.3999632; return vec2<f32>(cos(angle), sin(angle)) * sqrt(fi / AO_KERNEL_SIZE);")
        .replace("let o = ao_disk_offset(f32(i)) * filter_width;", "let fi = f32(i) + 0.5; let angle = fi * 2.3999632; let o = vec2<f32>(cos(angle), sin(angle)) * sqrt(fi / AO_KERNEL_SIZE) * filter_width;");
    for ssaa in [1, 4] {
        let mut settings = crate::settings::RenderingSettings::default();
        settings.ssaa = ssaa;
        let mut renderer = SceneRenderer::new(&rs, &settings);
        let fixed = renderer.lighting_pipeline.as_ref().unwrap().clone();
        let reference = ssao::build_pipeline_with_source(&rs.device, renderer.color_format, &renderer.ssao_bgl, &original);
        for style in [RepKind::Vdw, RepKind::Cartoon, RepKind::Surface] {
            populate_rep(&renderer, &rs, &mut scene, style, Material::Opaque);
            for projection in [Projection::Orthographic, Projection::Perspective] {
                camera.projection = projection;
                for (ao, shadow, softness) in [(true, false, 0.0), (false, true, 0.0), (false, true, 0.7), (true, true, 0.7)] {
                    camera.ao.enabled = ao;
                    camera.shadow.enabled = shadow;
                    camera.shadow.softness = softness;
                    let capture = |renderer: &mut SceneRenderer| {
                        let cap = renderer.capture_begin(&rs, 160, 120, camera.view(),
                            camera.proj(160.0/120.0), &camera, &scene);
                        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                        cap.read()
                    };
                    renderer.lighting_pipeline = Some(reference.clone());
                    let expected = capture(&mut renderer);
                    renderer.lighting_pipeline = Some(fixed.clone());
                    let actual = capture(&mut renderer);
                    let mut total = 0u64;
                    let mut differing_pixels = 0usize;
                    for (a, b) in actual.pixels().zip(expected.pixels()) {
                        let delta = (0..3).map(|c| a[c].abs_diff(b[c]) as u64).sum::<u64>();
                        total += delta;
                        differing_pixels += usize::from(delta > 12);
                    }
                    // CPU/GPU trig implementations can round offsets differently.
                    // Permit <0.1 byte mean error and <0.1% noticeably changed pixels.
                    let pixels = actual.width() as usize * actual.height() as usize;
                    assert!(total as f64 / ((pixels * 3) as f64) < 0.1,
                        "kernel mean error: {style:?}/{projection:?}, SSAA {ssaa}, {ao}/{shadow}/{softness}");
                    assert!(differing_pixels as f64 / (pixels as f64) < 0.001,
                        "kernel edge error: {style:?}/{projection:?}, SSAA {ssaa}");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires GPU; verifies shadow reuse and dependency invalidation against fresh images"]
fn shadow_maps_reuse_only_matching_casters_and_light_inputs() {
    let rs = gpu();
    let settings = crate::settings::RenderingSettings::default();
    let mut renderer = SceneRenderer::new(&rs, &settings);
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/2lao.pdb"
    )))
    .unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
    camera.shadow.enabled = true;
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    populate_rep(
        &renderer,
        &rs,
        &mut scene,
        crate::geometry::RepKind::BallAndStick,
        crate::material::Material::default(),
    );
    let mol = &mut scene.molecules[0];
    let rep = &mut mol.reps[0];
    let bound = mol
        .data
        .bind_with_state(rep.sel.as_ref().unwrap(), mol.data.state());
    let geom = crate::geometry::build(
        &bound,
        mol.n_atoms,
        &mol.bonds,
        &rep.params,
        rep.color_spec(),
        rep.material,
        None,
        true,
    );
    rep.cache_geometry(geom, mol.n_atoms, true, false);
    rep.sel_dirty = false;
    rep.geom_dirty = false;
    rep.coords_dirty = false;
    let capture = |renderer: &mut SceneRenderer, scene: &Scene, camera: &Camera| {
        let cap = renderer.capture_begin(
            &rs,
            96,
            72,
            camera.view(),
            camera.proj(96.0 / 72.0),
            camera,
            scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
    };
    assert_eq!(renderer._shadow_depth_tex.width(), 1);
    let first = capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer._shadow_depth_tex.width(), renderer.shadow_res);
    assert_eq!(renderer.shadow_draw_count, 1);
    let mut changed_light = camera;
    changed_light.lighting.fill = 0.8;
    changed_light.depth_cue.enabled = !camera.depth_cue.enabled;
    assert_ne!(first, capture(&mut renderer, &scene, &changed_light));
    assert_eq!(renderer.shadow_draw_count, 1, "fill and fog cannot move a caster");
    assert_eq!(first, capture(&mut renderer, &scene, &camera));
    assert_eq!(renderer.shadow_draw_count, 1);
    renderer.shadow_key = None;
    assert_eq!(first, capture(&mut renderer, &scene, &camera));
    assert_eq!(renderer.shadow_draw_count, 2);
    camera.orientation = glam::Quat::from_rotation_y(0.2);
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 3);
    scene.molecules[0].reps[0].geometry_revision += 100;
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 4);
    scene.molecules[0].reps[0].visible = false;
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 5);
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 5);
    scene.molecules[0].reps[0].visible = true;
    scene.molecules[0].reps[0].coords_dirty = true;
    capture(&mut renderer, &scene, &camera);
    capture(&mut renderer, &scene, &camera);
    assert_eq!(
        renderer.shadow_draw_count, 7,
        "untracked/pending changes must always render fresh"
    );
    scene.molecules[0].reps[0].coords_dirty = false;
    let mut changed = settings;
    changed.shadow_res /= 2;
    renderer.reconfigure(&rs, &changed);
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 8);
    scene.molecules[0].reps[0].material = crate::material::Material::Transparent;
    let transparent = capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 9);
    assert_eq!(transparent, capture(&mut renderer, &scene, &camera));
    assert_eq!(renderer.shadow_draw_count, 9);
    renderer.shadow_key = None;
    assert_eq!(transparent, capture(&mut renderer, &scene, &camera));
    assert_eq!(renderer.shadow_draw_count, 10);
    scene.molecules[0].reps[0].material = crate::material::Material::Opaque;
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 11);
    camera.shadow.strength = 0.0;
    camera.orientation = glam::Quat::from_rotation_y(0.7);
    let zero = capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 11);
    camera.shadow.enabled = false;
    assert_eq!(zero, capture(&mut renderer, &scene, &camera));
    camera.shadow.enabled = true;
    camera.shadow.strength = 1.0;
    let restored = capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 12);
    renderer.shadow_key = None;
    assert_eq!(restored, capture(&mut renderer, &scene, &camera));
    assert_eq!(renderer.shadow_draw_count, 13);
    scene.molecules.clear();
    capture(&mut renderer, &scene, &camera);
    assert_eq!(renderer.shadow_draw_count, 14);
}

#[test]
#[ignore = "requires GPU; compares bond color blends and touching strands in raster and trace"]
fn bond_color_blends_match_between_raster_and_trace() {
    use crate::{geometry::RepKind, material::Material, scene::Representation};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut camera = Camera::frame_bbox(Vec3::new(-0.6, -0.5, -0.15), Vec3::new(0.6, 0.5, 0.15), 0.8);
    camera.orientation = glam::Quat::IDENTITY;
    camera.projection = Projection::Orthographic;
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.background = crate::camera::Background::for_theme(false);
    let mut mixed_counts = Vec::new();
    for blend in [0.0, 0.5, 1.0] {
        let mut geom = GeometryData::default();
        for count in 1..=3 {
            let radius = 0.08 / count as f32;
            for strand in 0..count {
                geom.cylinders.push(CylinderInstance {
                    p0: [-0.4, (count as f32 - 2.0) * 0.3, 0.0],
                    p1: [0.4, (count as f32 - 2.0) * 0.3, 0.0],
                    radius,
                    color: 0xff0000ff,
                    color1: 0xffff0000,
                    mat: Material::AoChalky.pack_lighting(),
                    offset: [strand as f32 - (count - 1) as f32 * 0.5, 2.0 * radius],
                    profile: [0.0; 4],
                    smoothing: 0.0,
                    color_blend: blend,
                });
            }
        }
        let mol = &mut scene.molecules[0];
        let mut rep = Representation::new(RepKind::Licorice);
        rep.material = Material::AoChalky;
        rep.sel = Some(mol.data.select_all());
        rep.gpu = renderer.upload(&rs, &geom);
        rep.cache_geometry(geom, mol.n_atoms, true, false);
        rep.sel_dirty = false;
        rep.geom_dirty = false;
        rep.coords_dirty = false;
        mol.reps = vec![rep];
        let (raster, trace) = raster_and_trace(&mut renderer, &rs, &scene, &camera);
        let error: f64 = raster.pixels().zip(trace.pixels()).map(|(r, t)|
            (0..3).map(|i| r[i].abs_diff(t[i]) as f64).sum::<f64>()).sum();
        let mae = error / (raster.width() * raster.height() * 3) as f64;
        assert!(mae < 2.0, "bond blend {blend}: raster/trace MAE {mae}");
        mixed_counts.push(raster.pixels().filter(|p| p[0] > 30 && p[2] > 30 && p[1] < 10).count());
        if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
            let dir = std::path::Path::new(&dir);
            std::fs::create_dir_all(dir).unwrap();
            raster.save(dir.join(format!("bonds_blend_{blend}_raster.png"))).unwrap();
            trace.save(dir.join(format!("bonds_blend_{blend}_trace.png"))).unwrap();
        }
    }
    assert!(mixed_counts[0] < mixed_counts[1] && mixed_counts[1] < mixed_counts[2],
        "increasing blend must increase the visible transition: {mixed_counts:?}");
}

#[test]
#[ignore = "requires GPU; renders actual Ball-and-Stick multiple bonds across radius settings"]
fn ball_and_stick_multiple_bond_radius_preview() {
    use crate::{geometry::{self, RepKind, RepParams}, material::Material, scene::Representation};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load_records(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),
        "/../../tests/ligands20.sdf")), &Default::default()).unwrap().remove(0);
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut camera = Camera::default();
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.background = crate::camera::Background::for_theme(false);
    let mut areas = Vec::new();
    for (radius, smoothing) in [(0.05, 0.0), (0.025, 0.0), (0.01, 0.0), (0.01, 0.15)] {
        let mol = &mut scene.molecules[0];
        let mut rep = Representation::new(RepKind::BallAndStick);
        rep.params = RepParams::BallAndStick {
            sphere_scale: 0.25, bond_radius: radius, bond_smoothing: smoothing, bond_color_blend: 0.0,
        };
        let sel = mol.data.select_all();
        let bound = mol.data.bind_with_state(&sel, mol.render_state());
        let geom = geometry::build(&bound, mol.n_atoms, &mol.bonds, &rep.params,
            rep.color_spec(), Material::Opaque, None, true);
        assert!(mol.bonds.iter().any(|b| b.order == molar::prelude::BondOrder::Double));
        if smoothing > 0.0 {
            assert!(geom.cylinders.iter().any(|c| c.offset[0] != 0.0 && c.profile[1] > 0.0));
            assert!(geom.cylinders.iter().any(|c| c.offset[0] == 0.0 && c.profile[1] > 0.0));
        }
        if radius == 0.05 {
            let atoms: Vec<_> = geom.spheres.iter().map(|s| (Vec3::from_array(s.center), s.radius / 0.25)).collect();
            let direction = crate::unobstructed::best_unobstructed_direction(&atoms, &[], 256);
            camera.orientation = crate::unobstructed::look_along_quat(direction);
            let mut bounds: Vec<_> = geom.spheres.iter().map(|s| (Vec3::from_array(s.center), s.radius)).collect();
            for c in &geom.cylinders {
                let extent = c.radius + (c.offset[0] * c.offset[1]).abs();
                bounds.push((Vec3::from_array(c.p0), extent));
                bounds.push((Vec3::from_array(c.p1), extent));
            }
            camera.focus_visual_bounds(&bounds, 585.0 / 687.0, 1.0);
        }
        rep.gpu = renderer.upload(&rs, &geom);
        rep.sel = Some(sel);
        rep.cache_geometry(geom, mol.n_atoms, true, false);
        rep.sel_dirty = false; rep.geom_dirty = false; rep.coords_dirty = false;
        mol.reps = vec![rep];
        let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 585, 687);
        let error: f64 = raster.pixels().zip(trace.pixels()).map(|(r, t)|
            (0..3).map(|i| r[i].abs_diff(t[i]) as f64).sum::<f64>()).sum();
        assert!(error / ((585 * 687 * 3) as f64) < 3.0, "radius {radius}, smoothing {smoothing}: raster/trace mismatch");
        areas.push(raster.pixels().filter(|p| p[0] < 240 || p[1] < 240 || p[2] < 240).count());
        if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
            let dir = std::path::Path::new(&dir);
            std::fs::create_dir_all(dir).unwrap();
            let prefix = if smoothing > 0.0 { "ballstick_smooth_radius" } else { "ballstick_radius" };
            raster.save(dir.join(format!("{prefix}_{radius}_raster.png"))).unwrap();
            trace.save(dir.join(format!("{prefix}_{radius}_trace.png"))).unwrap();
        }
    }
    assert!(areas[0] > areas[1] && areas[1] > areas[2], "radius must change visible bond area: {areas:?}");
}

#[test]
#[ignore = "requires GPU; verifies flat contours and Molecular Nodes studio shading in raster and trace"]
fn illustrative_materials_match_in_actual_molecular_renders() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    for style in [RepKind::Licorice, RepKind::Vdw, RepKind::Cartoon, RepKind::Surface] {
        let raw = if style == RepKind::Cartoon {
            crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap()
        } else {
            crate::data::load_records(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),
                "/../../tests/ligands20.sdf")), &Default::default()).unwrap().remove(0)
        };
        let mut scene = Scene::default();
        scene.add(raw, &crate::settings::RepDefaults::default());
        let mut camera = Camera::frame_bbox(scene.molecules[0].bbox_min, scene.molecules[0].bbox_max, 0.72);
        camera.orientation = glam::Quat::from_rotation_y(0.6) * glam::Quat::from_rotation_x(0.3);
        camera.depth_cue.enabled = false;
        camera.ao.enabled = false;
        camera.shadow.enabled = false;
        camera.background = crate::camera::Background::for_theme(false);
        let mut factory_images = Vec::new();
        let mut outline = Material::FlatOutline.options(); outline.outline_width = 0.75; outline.outline = 0.65;
        let mut nodes = Material::MolecularNodes.options(); nodes.shininess = 0.8; nodes.specular = 0.8;
        let mut velvet = Material::Velvet.options(); velvet.hairiness = 0.0;
        let mut glass = Material::Opaque.options(); glass.opacity = 0.55; glass.specular = 0.85;
        for material in [Material::FlatOutline, Material::MolecularNodes, Material::Opaque, Material::Velvet,
            Material::Velvet.with_options(velvet),
            Material::FlatOutline.with_options(outline), Material::MolecularNodes.with_options(nodes),
            Material::Opaque.with_options(glass)] {
            populate_rep(&renderer, &rs, &mut scene, style, material);
            let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 640, 480);
            let mae = |a: &image::RgbaImage, b: &image::RgbaImage| {
                let error: f64 = a.pixels().zip(b.pixels()).map(|(a, b)|
                    (0..3).map(|i| a[i].abs_diff(b[i]) as f64).sum::<f64>()).sum();
                error / (a.width() * a.height() * 3) as f64
            };
            if matches!(material, Material::Custom { .. }) {
                let baseline = factory_images.iter().find(|(preset, _)| *preset == material.preset()).unwrap();
                assert!(mae(&raster, &baseline.1) > 0.01, "shader options have no visible effect: {style:?}/{material:?}");
            } else {
                factory_images.push((material, raster.clone()));
            }
            let error = mae(&raster, &trace);
            eprintln!("{style:?}/{material:?}: raster/trace MAE {error:.2}");
            assert!(error < 4.0, "material appearance mismatch: {style:?}/{material:?}: {error}");
            if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                std::fs::create_dir_all(&dir).unwrap();
                let dir = std::path::Path::new(&dir);
                raster.save(dir.join(format!("{style:?}_{}_{:08x}_raster.png", material.label().replace(' ', "_"), material.pack_lighting()))).unwrap();
                trace.save(dir.join(format!("{style:?}_{}_{:08x}_trace.png", material.label().replace(' ', "_"), material.pack_lighting()))).unwrap();
            }
            if material.preset() == Material::FlatOutline {
                camera.ao.enabled = true;
                camera.shadow.enabled = true;
                camera.depth_cue.enabled = true;
                camera.gi = 0.8;
                let (effects_raster, effects_trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 640, 480);
                assert!(mae(&raster, &effects_raster) < 0.05, "illustrative raster gained lighting effects: {style:?}/{material:?}");
                assert!(mae(&trace, &effects_trace) < 0.05, "illustrative trace gained lighting effects: {style:?}/{material:?}");
                camera.ao.enabled = false;
                camera.shadow.enabled = false;
                camera.depth_cue.enabled = false;
                camera.gi = 0.0;
            }
        }
    }
}

#[test]
#[ignore = "requires GPU; checks transparent VdW union in raster and ray tracing"]
fn transparent_vdw_hides_enclosed_sphere_surfaces() {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings { ssaa: 1, shadow_res: 256, ..Default::default() });
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.22), Vec3::splat(0.22), 0.8);
    camera.background.color = [1.0; 4];
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    let mut reference = Scene::default();
    reference.add(crate::data::RawMolecule::single_atom("outer", Atom::new().with_name("C").guess(), Vec3::ZERO).unwrap(),
        &crate::settings::RepDefaults::default());
    populate_rep(&renderer, &rs, &mut reference, RepKind::Vdw, Material::Transparent);
    let (base_raster, base_trace) = raster_and_trace(&mut renderer, &rs, &reference, &camera);
    reference.molecules[0].add_atom(&Atom::new().with_name("H").guess(), Vec3::new(0.0, 0.0, 0.025));
    populate_rep(&renderer, &rs, &mut reference, RepKind::Vdw, Material::Transparent);
    assert!(reference.molecules[0].reps[0].gpu.envelope.is_some());
    let (raster, trace) = raster_and_trace(&mut renderer, &rs, &reference, &camera);
    for (label, base, actual) in [("raster", base_raster, raster), ("trace", base_trace, trace)] {
        let error: u64 = base.as_raw().iter().zip(actual.as_raw()).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
        assert!(error as f64 / (base.as_raw().len() as f64) < 0.1, "{label}: enclosed bead changed visible surfaces");
        assert!(actual.pixels().any(|p| p[0] < 230), "{label}: molecule is invisible");
        actual.save(format!("/tmp/transparent_vdw_{label}.png")).unwrap();
    }
}

#[test]
#[ignore = "requires native GPU; verifies custom mesh raster and ray-traced output"]
fn custom_mesh_renders_colors_transparency_and_visibility() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = crate::mesh::tests::scene();
    let mut mesh = crate::mesh::tests::triangle();
    for v in &mut std::sync::Arc::make_mut(&mut mesh.state.source).vertices {
        v.color = [255, 0, 0, 255];
    }
    scene.molecules[0].meshes.push(mesh);
    let upload = |scene: &mut Scene| {
        let mesh = &mut scene.molecules[0].meshes[0];
        let geom = mesh.draw_geometry();
        mesh.gpu = renderer.upload(&rs, &geom);
        mesh.uploaded();
    };
    upload(&mut scene);
    let mut camera = Camera::frame_bbox(Vec3::new(-1.0, -1.0, -0.1), Vec3::new(1.0, 1.0, 0.1), 0.8);
    camera.projection = Projection::Orthographic;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.background = crate::camera::Background::for_theme(false);
    let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 96, 96);
    let red_pixels = |img: &image::RgbaImage| img.pixels().filter(|p| p[0] > 50 && p[0] > p[1].saturating_add(30) && p[0] > p[2].saturating_add(30)).count();
    assert!(red_pixels(&raster) > 100);
    assert!(red_pixels(&trace) > 100);
    let opaque_pixel = *raster.get_pixel(48, 48);
    let mesh = &mut scene.molecules[0].meshes[0];
    mesh.state.material = crate::material::Material::Transparent;
    mesh.dirty = true;
    let geom = mesh.draw_geometry();
    renderer.update(&rs, &mut mesh.gpu, &geom);
    mesh.uploaded();
    let (transparent, _) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 96, 96);
    assert_ne!(*transparent.get_pixel(48, 48), opaque_pixel);
    scene.molecules[0].meshes[0].state.visible = false;
    let capture = |renderer: &mut SceneRenderer, scene: &Scene| {
        let cap = renderer.capture_begin(&rs, 96, 96, camera.view(), camera.proj(1.0), &camera, scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        cap.read()
    };
    let hidden = capture(&mut renderer, &scene);
    assert_eq!(red_pixels(&hidden), 0);
    scene.molecules[0].meshes[0].state.visible = true;
    scene.molecules[0].visible = false;
    let hidden_mol = capture(&mut renderer, &scene);
    assert_eq!(red_pixels(&hidden_mol), 0);
}

#[test]
#[ignore = "requires native GPU; renders the supplied COSMO SDF/PLY fixtures"]
fn cosmo_mesh_styles_render_sizes_and_smoothing() {
    use crate::mesh::{tests::{scene, fixture_mesh}, MeshStyle};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = scene();
    scene.molecules[0].meshes.push(fixture_mesh());
    let source = &scene.molecules[0].meshes[0].state.source;
    let (min, max) = source.vertices.iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(min, max), v| {
        let p = Vec3::from(v.position);
        (min.min(p), max.max(p))
    });
    let mut camera = Camera::frame_bbox(min, max, 0.8);
    camera.projection = Projection::Orthographic;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.background.kind = BgKind::Solid;
    camera.background.top = [0.0, 0.0, 0.0, 1.0];
    camera.background.bottom = [0.0, 0.0, 0.0, 1.0];
    let mut images = Vec::new();
    for (style, value) in [(MeshStyle::Points, 1), (MeshStyle::Points, 6),
        (MeshStyle::Wireframe, 1), (MeshStyle::Wireframe, 6),
        (MeshStyle::Surface, 0), (MeshStyle::Surface, 5)] {
        let mesh = &mut scene.molecules[0].meshes[0];
        mesh.state.style = style;
        mesh.state.point_size = value.max(1) as f32;
        mesh.state.line_width = value.max(1) as f32;
        mesh.state.smoothing = value;
        let geom = mesh.draw_geometry();
        renderer.update(&rs, &mut mesh.gpu, &geom);
        mesh.uploaded();
        let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 256, 256);
        let visible = |img: &image::RgbaImage| img.pixels().filter(|p| p[0].max(p[1]).max(p[2]) > 20).count();
        assert!(visible(&raster) > 100, "{} {value}: raster is empty", style.label());
        assert!(visible(&trace) > 100, "{} {value}: ray trace is empty", style.label());
        raster.save(format!("/tmp/cosmo_mesh_{}_{value}_raster.png", style.label().to_lowercase())).unwrap();
        trace.save(format!("/tmp/cosmo_mesh_{}_{value}_trace.png", style.label().to_lowercase())).unwrap();
        images.push((raster, trace));
    }
    let visible = |img: &image::RgbaImage| img.pixels().filter(|p| p[0].max(p[1]).max(p[2]) > 20).count();
    for first in [0, 2] {
        assert!(visible(&images[first + 1].0) > visible(&images[first].0), "size slider must increase raster coverage");
        assert!(visible(&images[first + 1].1) > visible(&images[first].1), "size slider must increase ray-traced coverage");
    }
    assert!(images[4].0.pixels().zip(images[5].0.pixels()).filter(|(a,b)| a != b).count() > 100,
        "surface smoothing must change the rendered mesh");
}

#[test]
#[ignore = "requires GPU; verifies single-surface velvet sheen without a geometry halo"]
fn velvet_sheen_softens_shading_without_expanding_the_surface() {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("density", Atom::new().with_name("C").guess(), Vec3::ZERO).unwrap(),
        &crate::settings::RepDefaults::default());
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.3), Vec3::splat(0.3), 0.9);
    camera.background = crate::camera::Background::for_theme(false);
    camera.ao.enabled = false; camera.shadow.enabled = false; camera.depth_cue.enabled = false;
    let mut options = Material::Velvet.options(); options.hairiness = 0.0;
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, Material::Velvet.with_options(options));
    let (hard, _) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 256, 256);
    options.hairiness = 1.0;
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, Material::Velvet.with_options(options));
    let (fluffy, traced) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 256, 256);
    // Softness changes the lighting, while coverage remains that of one surface.
    let x_hard = (0..128).find(|&x| hard.get_pixel(x, 128)[0] < 252).unwrap();
    let x_soft = (0..128).find(|&x| fluffy.get_pixel(x, 128)[0] < 252).unwrap();
    assert!(x_hard.abs_diff(x_soft) <= 1, "softness must not expand geometry: {x_hard}/{x_soft}");
    let outside = hard.pixels().zip(fluffy.pixels()).filter(|(a, b)|
        a[0] == 255 && a[1] == 255 && a[2] == 255 && b[0] < 252).count();
    assert_eq!(outside, 0, "single-surface sheen must not create a halo");
    let edge = x_hard + 3;
    assert!(fluffy.get_pixel(edge, 128)[0] > hard.get_pixel(edge, 128)[0],
        "edge softness should lift the dark grazing region");
    let error: f64 = fluffy.pixels().zip(traced.pixels()).map(|(a,b)|
        (0..3).map(|i| (a[i] as f64 - b[i] as f64).abs()).sum::<f64>()).sum::<f64>() / (256.0 * 256.0 * 3.0);
    assert!(error < 4.0, "velvet raster/trace mismatch: {error}");
    if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
        std::fs::create_dir_all(&dir).unwrap();
        hard.save(format!("{dir}/velvet_softness_zero.png")).unwrap();
        fluffy.save(format!("{dir}/velvet_softness_one.png")).unwrap();
        traced.save(format!("{dir}/velvet_sheen_trace.png")).unwrap();
    }
}

#[test]
#[ignore = "requires GPU; renders ribbon cutout membranes with and without edge ridges"]
fn ribbon_cutout_membrane_preview() {
    use crate::{geometry::{self, RepKind, RepParams}, scene::Representation, secstruct::SsMap};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/cartoon-preview.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.9);
    camera.orientation = glam::Quat::from_rotation_y(0.6) * glam::Quat::from_rotation_x(0.3);
    camera.background = crate::camera::Background::for_theme(false);
    camera.depth_cue.enabled = false;
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    for bevel in [0.0, 0.02] {
        let mut images = Vec::new();
        for membrane in [false, true] {
            let mol = &mut scene.molecules[0];
            let mut rep = Representation::new(RepKind::Cartoon);
            if let RepParams::Cartoon { cutouts, cutout_membrane, bevel_height, .. } = &mut rep.params {
                *cutouts = true; *cutout_membrane = membrane; *bevel_height = bevel;
            }
            let sel = mol.data.select_all();
            let bound = mol.data.bind_with_state(&sel, mol.render_state());
            let ss = SsMap::compute(&bound, rep.ss_algo);
            let geom = geometry::build(&bound, mol.n_atoms, &mol.bonds, &rep.params,
                rep.color_spec(), rep.material, Some(&ss), true);
            rep.gpu = renderer.upload(&rs, &geom);
            rep.sel = Some(sel);
            rep.cache_geometry(geom, mol.n_atoms, true, false);
            rep.sel_dirty = false; rep.geom_dirty = false; rep.coords_dirty = false;
            mol.reps = vec![rep];
            let (raster, trace) = raster_and_trace_at(&mut renderer, &rs, &scene, &camera, 800, 600);
            if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                std::fs::create_dir_all(&dir).unwrap();
                raster.save(format!("{dir}/ribbon_membrane_{membrane}_bevel_{bevel}.png")).unwrap();
                trace.save(format!("{dir}/ribbon_membrane_{membrane}_bevel_{bevel}_trace.png")).unwrap();
            }
            images.push(raster);
        }
        let changed = images[0].pixels().zip(images[1].pixels()).filter(|(a, b)| a != b).count();
        assert!(changed > 1000, "membranes must visibly fill the openings");
    }
}

#[test]
#[ignore = "requires GPU; records live velvet-cartoon pass timings and a close-up"]
fn velvet_cartoon_raster_timings() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut camera = Camera::frame_bbox(scene.molecules[0].bbox_min, scene.molecules[0].bbox_max, 0.9);
    camera.distance *= 0.55;
    camera.orientation = glam::Quat::from_rotation_y(0.6) * glam::Quat::from_rotation_x(0.3);
    camera.background = crate::camera::Background::for_theme(false);
    camera.depth_cue.enabled = false;
    camera.ao.enabled = true; camera.shadow.enabled = true;
    populate_rep(&renderer, &rs, &mut scene, RepKind::Cartoon, Material::Velvet);
    let mut times = Vec::new();
    for frame in 0..8 {
        let start = std::time::Instant::now();
        let cap = renderer.capture_begin(&rs, 1000, 800, camera.view(), camera.proj(1.25), &camera, &scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let image = cap.read();
        if frame >= 3 { times.push(start.elapsed().as_secs_f64() * 1000.0); }
        if frame == 7 {
            if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                std::fs::create_dir_all(&dir).unwrap();
                image.save(format!("{dir}/velvet_cartoon_closeup.png")).unwrap();
            }
        }
    }
    times.sort_by(f64::total_cmp);
    eprintln!("VELVET_RASTER_MEDIAN_MS {:.3}", times[times.len()/2]);
}

/// A single isolated path must retain a luminous center through end-on views.
#[test]
#[ignore = "requires GPU; renders glowing paths from side-on to exactly end-on"]
fn glowing_path_stays_visible_end_on() {
    use crate::{geometry, interactions::{Interaction, InteractionKind, InteractionSettings}, scene::Representation};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("path", Atom::new().with_name("C").guess(), Vec3::ZERO).unwrap(),
        &crate::settings::RepDefaults::default());
    let settings = InteractionSettings { glowing_path: true, ..Default::default() };
    let geom = geometry::interaction_geometry(&[Interaction { atoms: Default::default(),
        kind: InteractionKind::HBond, a: -Vec3::Z * 0.15, b: Vec3::Z * 0.15, angle: None, offset: None,
    }], &settings);
    renderer.raytracer.as_mut().unwrap().upload(&rs,
        &raytrace::RtScene::from_test_mesh(&geom.mesh, geometry::RepKind::Interactions));
    let mut rep = Representation::new(geometry::RepKind::Interactions);
    rep.params = geometry::RepParams::Interactions { settings };
    rep.gpu = renderer.upload(&rs, &geom);
    scene.molecules[0].reps = vec![rep];
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.25), Vec3::splat(0.25), 0.9);
    camera.projection = Projection::Orthographic;
    camera.depth_cue.enabled = false;
    camera.background.kind = BgKind::Solid;
    let dir = std::env::temp_dir().join("glowing-path-angles");
    std::fs::create_dir_all(&dir).unwrap();
    for light in [false, true] {
        camera.background.color = if light { [0.94, 0.94, 0.94, 1.0] } else { [0.02, 0.02, 0.05, 1.0] };
        for degrees in [0.0_f32, 1.0, 5.0, 20.0, 45.0, 90.0] {
            camera.orientation = glam::Quat::from_rotation_y(degrees.to_radians());
            let cap = renderer.capture_begin(&rs, 320, 320, camera.view(), camera.proj(1.0), &camera, &scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let image = cap.read();
            let trace = renderer.capture_begin_raytrace(&rs, 320, 320, &camera, 8).unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            for (mode, image) in [("raster", image), ("trace", trace.read())] {
                image.save(dir.join(format!("{}_{}_{}.png", mode, if light { "light" } else { "dark" }, degrees as u32))).unwrap();
                if degrees == 90.0 {
                    // Check alternating crests of the requested six-turn wave,
                    // rather than accepting a straight glow as visible enough.
                    let project = |point: Vec3| {
                        let p = camera.proj(1.0) * camera.view() * point.extend(1.0);
                        (((p.x / p.w * 0.5 + 0.5) * 320.0) as i32,
                         ((0.5 - p.y / p.w * 0.5) * 320.0) as i32)
                    };
                    let sample_contrast = |point| {
                        let (x, y) = project(point);
                        let pixels = (x-1..=x+1).flat_map(move |px| (y-1..=y+1).map(move |py| (px, py)));
                        let channels = pixels.map(|(px, py)| image.get_pixel(px as u32, py as u32)[if light { 0 } else { 1 }]);
                        if light { 255 - channels.min().unwrap() } else { channels.max().unwrap() }
                    };
                    let center_glow = sample_contrast(Vec3::new(0.0, -0.009, -0.0375)); // inner crest
                    let attachment_glow = sample_contrast(-Vec3::Z * 0.15);
                    assert!(center_glow > attachment_glow.saturating_add(25),
                        "{mode}: glow should be stronger in the bond center than at the atoms");
                    for turn in 1..5 {
                        for quarter in [0.25_f32, 0.75] {
                            let t = (turn as f32 + quarter) / 6.0;
                            let y = if quarter < 0.5 { -0.009 } else { 0.009 };
                            let (x, y_peak) = project(Vec3::new(0.0, y, (t - 0.5) * 0.3));
                            let (_, y_other) = project(Vec3::new(0.0, -y, (t - 0.5) * 0.3));
                            let peak = |py| (x-1..=x+1).flat_map(move |px| (py-1..=py+1).map(move |yy| (px, yy)))
                                .map(|(px, yy)| image.get_pixel(px as u32, yy as u32)[if light { 0 } else { 1 }]);
                            if light {
                                assert!(peak(y_peak).min().unwrap().saturating_add(12) < peak(y_other).min().unwrap(),
                                    "{mode}: missing spiral crest {turn}/{quarter} on light background");
                            } else {
                                assert!(peak(y_peak).max().unwrap() > peak(y_other).max().unwrap().saturating_add(20),
                                    "{mode}: missing spiral crest {turn}/{quarter} on dark background");
                            }
                        }
                    }
                }
                // A spiral moves the core off the straight axis. Check its small
                // central neighborhood, including the projected end-on coil.
                let radius = 8;
                let samples = (160-radius..=160+radius).flat_map(|x| (160-radius..=160+radius).map(move |y| (x, y)));
                if light {
                    assert!(samples.map(|(x,y)| image.get_pixel(x,y)[0]).min().unwrap() < 150,
                        "{mode}, light background, {degrees} deg: path vanished");
                } else {
                    assert!(samples.map(|(x,y)| image.get_pixel(x,y)[1]).max().unwrap() > 110,
                        "{mode}, dark background, {degrees} deg: path vanished");
                }
            }
        }
    }
}

/// The connected atoms must retain their opaque colors over the glow.
#[test]
#[ignore = "requires GPU; checks endpoint atom occlusion in raster and trace"]
fn glowing_path_stays_below_connected_atoms() {
    use crate::{geometry, interactions::{Interaction, InteractionKind, InteractionSettings}, scene::Representation};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("path", Atom::new().with_name("C").guess(), Vec3::ZERO).unwrap(),
        &crate::settings::RepDefaults::default());
    let settings = InteractionSettings { glowing_path: true, hbonds: false, ..Default::default() };
    let endpoints = [-Vec3::Z * 0.15, Vec3::Z * 0.15];
    let mut geom = geometry::interaction_geometry(&[Interaction { atoms: Default::default(),
        kind: InteractionKind::PiStacking, a: endpoints[0], b: endpoints[1], angle: None, offset: None,
    }], &settings);
    geom.spheres = endpoints.map(|p| SphereInstance { center: p.to_array(), radius: 0.06,
        color: crate::color::pack_rgba8([210, 80, 40, 255]), mat: 255, pick: [0, 0] }).to_vec();
    let mut path_mesh = std::mem::take(&mut geom.mesh);
    let mut rep = Representation::new(geometry::RepKind::Interactions);
    rep.params = geometry::RepParams::Interactions { settings };
    scene.molecules[0].reps = vec![rep];
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.25), Vec3::splat(0.25), 0.9);
    camera.projection = Projection::Orthographic;
    camera.depth_cue.enabled = false;
    camera.background.kind = BgKind::Solid;
    camera.background.color = [0.94, 0.94, 0.94, 1.0];
    let dir = std::env::temp_dir().join("glowing-path-occlusion");
    std::fs::create_dir_all(&dir).unwrap();
    let mut baseline = Vec::new();
    for show_path in [false, true] {
        if show_path { geom.mesh = std::mem::take(&mut path_mesh); }
        scene.molecules[0].reps[0].gpu = renderer.upload(&rs, &geom);
        renderer.raytracer.as_mut().unwrap().upload(&rs,
            &raytrace::RtScene::from_test_mesh_and_spheres(&geom.mesh, geometry::RepKind::Interactions, &geom.spheres));
        for (angle_index, degrees) in [0.0_f32, 45.0, 90.0].into_iter().enumerate() {
            camera.orientation = glam::Quat::from_rotation_y(degrees.to_radians());
            let cap = renderer.capture_begin(&rs, 320, 320, camera.view(), camera.proj(1.0), &camera, &scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let raster = cap.read();
            let trace = renderer.capture_begin_raytrace(&rs, 320, 320, &camera, 8).unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            for (mode_index, (mode, image)) in [("raster", raster), ("trace", trace.read())].into_iter().enumerate() {
                image.save(dir.join(format!("{mode}_{degrees}_{show_path}.png"))).unwrap();
                if !show_path { baseline.push(image); continue; }
                let reference = &baseline[angle_index * 2 + mode_index];
                for atom in endpoints {
                    let clip = camera.proj(1.0) * camera.view() * atom.extend(1.0);
                    let x = ((clip.x / clip.w * 0.5 + 0.5) * 320.0) as u32;
                    let y = ((0.5 - clip.y / clip.w * 0.5) * 320.0) as u32;
                    for dx in -2..=2 { for dy in -2..=2 {
                        let (px, py) = ((x as i32 + dx) as u32, (y as i32 + dy) as u32);
                        let actual = image.get_pixel(px, py);
                        let expected = reference.get_pixel(px, py);
                        assert!((0..3).all(|c| actual[c].abs_diff(expected[c]) <= 8),
                            "{mode}, {degrees} deg: glow tinted endpoint atom: {actual:?} vs {expected:?}");
                    }}
                }
                if degrees == 90.0 {
                    assert!((152..=168).any(|y| image.get_pixel(160, y)[0].saturating_add(40)
                        < reference.get_pixel(160, y)[0]), "{mode}: path disappeared from the gap between atoms");
                }
            }
        }
    }
}

#[test]
#[ignore = "requires GPU; compares visible tube thickness at three width settings"]
fn glowing_path_width_scales_core_and_halo() {
    use crate::{geometry, interactions::{Interaction, InteractionKind, InteractionSettings}, scene::Representation};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("path", Atom::new().with_name("C").guess(), Vec3::ZERO).unwrap(),
        &crate::settings::RepDefaults::default());
    scene.molecules[0].reps = vec![Representation::new(geometry::RepKind::Interactions)];
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.25), Vec3::splat(0.25), 0.9);
    camera.projection = Projection::Orthographic;
    camera.depth_cue.enabled = false;
    camera.background.kind = BgKind::Solid;
    camera.background.color = [0.02, 0.02, 0.05, 1.0];
    let dir = std::env::temp_dir().join("glowing-path-widths");
    std::fs::create_dir_all(&dir).unwrap();
    let mut areas = [Vec::new(), Vec::new()];
    for width in [1.5, 3.0, 6.0] {
        let settings = InteractionSettings { glowing_path: true, line_width: width, ..Default::default() };
        let geom = geometry::interaction_geometry(&[Interaction { atoms: Default::default(),  kind: InteractionKind::HBond,
            a: -Vec3::X * 0.15, b: Vec3::X * 0.15, angle: None, offset: None }], &settings);
        scene.molecules[0].reps[0].params = geometry::RepParams::Interactions { settings };
        scene.molecules[0].reps[0].gpu = renderer.upload(&rs, &geom);
        renderer.raytracer.as_mut().unwrap().upload(&rs,
            &raytrace::RtScene::from_test_mesh(&geom.mesh, geometry::RepKind::Interactions));
        let raster = renderer.capture_begin(&rs, 320, 320, camera.view(), camera.proj(1.0), &camera, &scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let raster = raster.read();
        let trace = renderer.capture_begin_raytrace(&rs, 320, 320, &camera, 8).unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        for (i, (mode, image)) in [("raster", raster), ("trace", trace.read())].into_iter().enumerate() {
            areas[i].push(image.pixels().filter(|p| p[1] > 35).count());
            image.save(dir.join(format!("{mode}_{width}.png"))).unwrap();
        }
    }
    for (mode, area) in ["raster", "trace"].into_iter().zip(areas) {
        assert!(area[1] > area[0] * 12 / 10 && area[2] > area[1] * 12 / 10,
            "{mode}: visible tube area must grow with width: {area:?}");
    }
}

#[test]
#[ignore = "requires GPU; checks animated glow motion and static-path stability in raster and trace"]
fn glowing_path_animation_changes_only_enabled_paths() {
    use crate::{geometry, interactions::{Interaction, InteractionKind, InteractionSettings}, scene::Representation};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("path", Atom::new().with_name("C").guess(), Vec3::ZERO).unwrap(),
        &crate::settings::RepDefaults::default());
    scene.molecules[0].reps = vec![Representation::new(geometry::RepKind::Interactions)];
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.25), Vec3::splat(0.25), 0.9);
    camera.projection = Projection::Orthographic;
    camera.depth_cue.enabled = false;
    camera.background.kind = BgKind::Solid;
    camera.background.color = [0.94, 0.94, 0.94, 1.0];
    for animate in [false, true] {
        let settings = InteractionSettings { glowing_path: true, animate_glowing_path: animate,
            line_width: 1.5, ..Default::default() };
        let geom = geometry::interaction_geometry(&[Interaction { atoms: Default::default(), kind: InteractionKind::HBond,
            a: -Vec3::X * 0.15, b: Vec3::X * 0.15, angle: None, offset: None }], &settings);
        scene.molecules[0].reps[0].params = geometry::RepParams::Interactions { settings };
        scene.molecules[0].reps[0].gpu = renderer.upload(&rs, &geom);
        renderer.raytracer.as_mut().unwrap().upload(&rs,
            &raytrace::RtScene::from_test_mesh(&geom.mesh, geometry::RepKind::Interactions));
        let mut baseline: Option<[image::RgbaImage; 2]> = None;
        for time in [0.0, 0.5, 1.0, 1.5, 2.0] {
            renderer.set_interaction_animation_time(time);
            let cap = renderer.capture_begin(&rs, 320, 320, camera.view(), camera.proj(1.0), &camera, &scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let raster = cap.read();
            let trace = renderer.capture_begin_raytrace(&rs, 320, 320, &camera, 8).unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let images = [raster, trace.read()];
            if let Some(base) = &baseline {
                for (mode, (a, b)) in ["raster", "trace"].into_iter().zip(base.iter().zip(&images)) {
                    let changed = a.pixels().zip(b.pixels()).filter(|(a,b)|
                        (0..3).any(|c| a[c].abs_diff(b[c]) > 8)).count();
                    if animate && time < 2.0 {
                        assert!(changed > 30, "{mode} at {time}: animated path did not move");
                    } else {
                        assert_eq!(changed, 0, "{mode} at {time}: static path or full rotation changed");
                    }
                }
            } else { baseline = Some(images); }
        }
    }
}

#[test]
#[ignore = "requires GPU; compares bounded helix search against all 72 segments"]
fn glowing_path_bounded_search_matches_full_search() {
    let rs = gpu();
    let lighting = include_str!("shaders/lighting.wgsl");
    let start = lighting.find("fn glowing_path_sample(").unwrap();
    let end = lighting.find("fn glowing_path_profile(").unwrap();
    let reference = lighting[start..end]
        .replace("fn glowing_path_sample(", "fn glowing_path_reference(")
        .replace("if (projected_length2 > 1e-8)", "if (false)");
    let source = lit_shader_source(&format!(r#"
        {reference}
        @group(0) @binding(0) var<storage, read_write> results: array<vec4<f32>>;
        @compute @workgroup_size(64) fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
            let i = id.x;
            let angle = f32(i % 97u) / 96.0 * 1.5707963268;
            let azimuth = f32(i) * 2.39996323;
            let view = vec3<f32>(sin(angle) * cos(azimuth), sin(angle) * sin(azimuth), cos(angle));
            let right = normalize(cross(view, vec3<f32>(0.0, 1.0, 0.0)));
            let up = cross(view, right);
            let material = ((10u + (i * 17u) % 110u) << 20u) | select(0u, MATERIAL_PATH_ANIMATION_BIT, i % 2u == 0u);
            let half_length = f32((material >> 20u) & 127u) / 127.0;
            let width = f32(1u + (i * 13u) % 20u) * 0.04 / 3.0;
            let hit = right * ((f32((i * 37u) % 251u) / 250.0 - 0.5) * (2.0 * half_length + width))
                    + up * ((f32((i * 53u) % 241u) / 240.0 - 0.5) * width * 3.0);
            let phase = f32(i % 71u) * 0.1;
            let animation = vec4<f32>(cos(phase), sin(phase), 0.8660254, 0.5);
            let a = glowing_path_sample(hit, vec3<f32>(0.0), view, vec3<f32>(0.0,0.0,1.0), vec3<f32>(1.0,0.0,0.0), material, width, animation);
            let b = glowing_path_reference(hit, vec3<f32>(0.0), view, vec3<f32>(0.0,0.0,1.0), vec3<f32>(1.0,0.0,0.0), material, width, animation);
            let visible_a = a.radius2 < 1.0;
            let visible_b = b.radius2 < 1.0;
            results[i] = vec4<f32>(select(0.0, 1.0, visible_a != visible_b),
                select(0.0, abs(a.radius2 - b.radius2), visible_a && visible_b),
                abs(a.intensity - b.intensity),
                select(0.0, distance(a.depth_point, b.depth_point), visible_a && visible_b));
        }}
    "#));
    let shader = rs.device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("glowing-path-search-comparison"), source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    let pipeline = rs.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None, layout: None, module: &shader, entry_point: Some("main"),
        compilation_options: Default::default(), cache: None,
    });
    let size = 8192 * 16;
    let output = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: None, size, usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC, mapped_at_creation: false,
    });
    let readback = rs.device.create_buffer(&wgpu::BufferDescriptor {
        label: None, size, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    let group = rs.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None, layout: &pipeline.get_bind_group_layout(0),
        entries: &[wgpu::BindGroupEntry { binding: 0, resource: output.as_entire_binding() }],
    });
    let mut encoder = rs.device.create_command_encoder(&Default::default());
    {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(128, 1, 1);
    }
    encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, size);
    rs.queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    readback.slice(..).map_async(wgpu::MapMode::Read, move |r| { tx.send(r).unwrap(); });
    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let bytes = readback.slice(..).get_mapped_range();
    for (ray, error) in bytemuck::cast_slice::<u8, [f32; 4]>(&bytes).iter().enumerate() {
        assert!(error.iter().all(|v| v.abs() < 1e-4), "ray {ray}: bounded/full search difference {error:?}");
    }
}

#[test]
#[ignore = "requires GPU; compares procedural line dashes with explicit segments in raster and trace"]
fn procedural_line_dashes_match_explicit_segments() {
    use crate::{geometry::RepKind, scene::Representation};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let raw = crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.6), Vec3::splat(0.6), 0.8);
    camera.orientation = glam::Quat::IDENTITY;
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.background = crate::camera::Background::for_theme(false);
    for projection in [Projection::Orthographic, Projection::Perspective] {
        camera.projection = projection;
        for alpha in [255u32, 128] {
            let v0 = LineVertex { pos: [-0.4, 0.0, -0.2], color: (alpha << 24) | 0x0000ff, width: -4.0, offset_px: 0.0, cap: 0.0 };
            let v1 = LineVertex { pos: [0.4, 0.0, 0.2], ..v0 };
            let explicit: Vec<_> = crate::geometry::dashes(v0.pos, v1.pos).into_iter()
                .flat_map(|(a, b)| [LineVertex { pos: a, width: 4.0, ..v0 }, LineVertex { pos: b, width: 4.0, ..v1 }]).collect();
            let mut images = Vec::new();
            for vertices in [vec![v0, v1], explicit] {
                let geom = GeometryData { lines: vertices, ..Default::default() };
                let mol = &mut scene.molecules[0];
                let mut rep = Representation::new(RepKind::Lines);
                rep.sel = Some(mol.data.select_all());
                rep.gpu = renderer.upload(&rs, &geom);
                rep.cache_geometry(geom, mol.n_atoms, true, false);
                rep.sel_dirty = false;
                rep.geom_dirty = false;
                rep.coords_dirty = false;
                mol.reps = vec![rep];
                images.push(raster_and_trace(&mut renderer, &rs, &scene, &camera));
            }
            for (kind, a, b) in [("raster", &images[0].0, &images[1].0), ("trace", &images[0].1, &images[1].1)] {
                let error: f64 = a.pixels().zip(b.pixels()).map(|(a,b)|
                    (0..3).map(|i| a[i].abs_diff(b[i]) as f64).sum::<f64>()).sum();
                let mae = error / (a.width() * a.height() * 3) as f64;
                assert!(mae < 0.5, "{kind}, {projection:?}, alpha={alpha}: MAE={mae}");
                assert!(a.pixels().filter(|p| p[0] > p[1].saturating_add(30)).count() > 50,
                    "dashed line must remain visible");
            }
        }
    }
}

#[test]
fn unpremultiply_restores_straight_alpha() {
    let mut img = image::RgbaImage::from_raw(3, 1, vec![100, 50, 25, 128, 7, 8, 9, 255, 0, 0, 0, 0]).unwrap();
    unpremultiply(&mut img);
    assert_eq!(img.as_raw(), &vec![199, 100, 50, 128, 7, 8, 9, 255, 0, 0, 0, 0]);
}

#[test]
#[ignore = "requires GPU; checks transparent-background alpha in raster and ray tracing"]
fn transparent_background_keeps_alpha_in_raster_and_trace() {
    let mut rs = gpu();
    for format in [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Rgba8UnormSrgb] {
        rs.target_format = format;
        check_transparent_capture(&rs);
    }
}

fn check_transparent_capture(rs: &RenderState) {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let mut renderer = SceneRenderer::new(rs, &crate::settings::RenderingSettings { ssaa: 2, shadow_res: 256, ..Default::default() });
    let near = Vec3::new(-0.12, 0.0, 0.25);
    let far = Vec3::new(0.12, 0.0, -0.25);
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("pair", Atom::new().with_name("C").guess(), near).unwrap(),
        &crate::settings::RepDefaults::default());
    scene.molecules[0].add_atom(&Atom::new().with_name("C").guess(), far);
    populate_rep(&renderer, rs, &mut scene, RepKind::Vdw, Material::Opaque);
    let mut camera = Camera::frame_bbox(Vec3::new(-0.35, -0.25, -0.45), Vec3::new(0.35, 0.25, 0.45), 0.9);
    camera.projection = Projection::Orthographic;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.depth_cue.enabled = false;
    let (w, h) = (320u32, 240u32);
    let project = |p: Vec3| {
        let c = camera.proj(w as f32 / h as f32) * camera.view() * p.extend(1.0);
        (((c.x / c.w * 0.5 + 0.5) * w as f32) as u32, ((0.5 - c.y / c.w * 0.5) * h as f32) as u32)
    };
    let (near_px, far_px) = (project(near), project(far));
    let dir = std::env::temp_dir().join("transparent-background").join(format!("{:?}", rs.target_format));
    std::fs::create_dir_all(&dir).unwrap();

    // A solid background stays fully opaque everywhere.
    let (raster, trace) = raster_and_trace_at(&mut renderer, rs, &scene, &camera, w, h);
    for (mode, image) in [("raster", &raster), ("trace", &trace)] {
        assert!(image.pixels().all(|p| p[3] == 255), "{mode}: solid background lost opacity");
    }

    camera.background.kind = BgKind::Transparent;
    let (raster, trace) = raster_and_trace_at(&mut renderer, rs, &scene, &camera, w, h);
    let unfogged = [raster.clone(), trace.clone()];
    for (mode, image) in [("raster", &raster), ("trace", &trace)] {
        image.save(dir.join(format!("{mode}_plain.png"))).unwrap();
        assert_eq!(image.get_pixel(2, 2)[3], 0, "{mode}: empty corner must be transparent");
        assert_eq!(image.get_pixel(near_px.0, near_px.1)[3], 255, "{mode}: near atom must be opaque");
        assert_eq!(image.get_pixel(far_px.0, far_px.1)[3], 255, "{mode}: far atom must be opaque without fog");
        let edges = image.pixels().filter(|p| p[3] > 0 && p[3] < 255).count();
        assert!(edges > 0, "{mode}: antialiased edges should be partly transparent");
    }

    // Fog fades the far atom's alpha, not its color.
    camera.depth_cue = crate::camera::DepthCue { enabled: true, start: 0.0, strength: 0.8, ..Default::default() };
    let (raster, trace) = raster_and_trace_at(&mut renderer, rs, &scene, &camera, w, h);
    for ((mode, image), plain) in [("raster", &raster), ("trace", &trace)].into_iter().zip(&unfogged) {
        image.save(dir.join(format!("{mode}_fog.png"))).unwrap();
        let (n, f) = (image.get_pixel(near_px.0, near_px.1), image.get_pixel(far_px.0, far_px.1));
        assert!(f[3] < 200 && n[3] > f[3].saturating_add(40), "{mode}: fog must lower far alpha (near {n:?}, far {f:?})");
        let p = plain.get_pixel(far_px.0, far_px.1);
        for c in 0..3 {
            assert!(f[c].abs_diff(p[c]) <= 12, "{mode}: fog must not tint the far atom ({f:?} vs {p:?})");
        }
    }

    // A transparent material over a transparent background is partly covered and not darkened.
    camera.depth_cue.enabled = false;
    populate_rep(&renderer, rs, &mut scene, RepKind::Vdw, Material::Transparent);
    let (raster, trace) = raster_and_trace_at(&mut renderer, rs, &scene, &camera, w, h);
    for ((mode, image), plain) in [("raster", &raster), ("trace", &trace)].into_iter().zip(&unfogged) {
        image.save(dir.join(format!("{mode}_glass.png"))).unwrap();
        let (n, p) = (image.get_pixel(near_px.0, near_px.1), plain.get_pixel(near_px.0, near_px.1));
        assert!(n[3] > 20 && n[3] < 235, "{mode}: transparent rep coverage {n:?}");
        let (lum, plain_lum) = (n[0] as u32 + n[1] as u32 + n[2] as u32, p[0] as u32 + p[1] as u32 + p[2] as u32);
        assert!(lum * 2 > plain_lum, "{mode}: transparent rep darkened by the empty backdrop ({n:?} vs {p:?})");
    }
}

#[test]
#[ignore = "requires GPU; transparent-background fog must not depend on draw order"]
fn transparent_background_fog_ignores_draw_order() {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings { ssaa: 2, shadow_res: 256, ..Default::default() });
    // Two atoms that overlap on screen: the near one hides part of the far one.
    let near = Vec3::new(-0.06, 0.0, 0.12);
    let far = Vec3::new(0.06, 0.0, -0.12);
    let mut camera = Camera::frame_bbox(Vec3::new(-0.3, -0.22, -0.32), Vec3::new(0.3, 0.22, 0.32), 0.9);
    camera.projection = Projection::Orthographic;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    camera.depth_cue = crate::camera::DepthCue { enabled: true, start: 0.0, strength: 0.85, ..Default::default() };
    camera.background.kind = BgKind::Transparent;
    let (w, h) = (320u32, 240u32);
    let project = |p: Vec3| {
        let c = camera.proj(w as f32 / h as f32) * camera.view() * p.extend(1.0);
        (((c.x / c.w * 0.5 + 0.5) * w as f32) as u32, ((0.5 - c.y / c.w * 0.5) * h as f32) as u32)
    };
    // Inside the near atom, in front of the far one.
    let overlap = project(Vec3::new(0.02, 0.0, 0.0));
    let far_px = project(far + Vec3::new(0.1, 0.0, 0.0));
    let render = |renderer: &mut SceneRenderer, order: [Vec3; 2], material: Material| {
        let mut scene = Scene::default();
        scene.add(crate::data::RawMolecule::single_atom("pair", Atom::new().with_name("C").guess(), order[0]).unwrap(),
            &crate::settings::RepDefaults::default());
        scene.molecules[0].add_atom(&Atom::new().with_name("C").guess(), order[1]);
        populate_rep(renderer, &rs, &mut scene, RepKind::Vdw, material);
        raster_and_trace_at(renderer, &rs, &scene, &camera, w, h)
    };

    let (near_first, trace) = render(&mut renderer, [near, far], Material::Opaque);
    let (far_first, _) = render(&mut renderer, [far, near], Material::Opaque);
    let worst = near_first.pixels().zip(far_first.pixels())
        .flat_map(|(a, b)| (0..4).map(move |c| a[c].abs_diff(b[c]))).max().unwrap();
    assert!(worst <= 2, "raster depends on draw order (max channel difference {worst})");
    let (r, t) = (near_first.get_pixel(overlap.0, overlap.1), trace.get_pixel(overlap.0, overlap.1));
    assert!(r[3] < 250, "fog must fade the near atom ({r:?})");
    assert!(r[3].abs_diff(t[3]) <= 12, "raster coverage must match the ray tracer ({r:?} vs {t:?})");
    let (r, t) = (near_first.get_pixel(far_px.0, far_px.1), trace.get_pixel(far_px.0, far_px.1));
    assert!(r[3] < 200 && r[3].abs_diff(t[3]) <= 12, "far atom coverage ({r:?} vs {t:?})");

    // Flat outline is never fogged, so it stays opaque in both renderers.
    let (raster, trace) = render(&mut renderer, [near, far], Material::FlatOutline);
    for (mode, image) in [("raster", &raster), ("trace", &trace)] {
        let p = image.get_pixel(far_px.0, far_px.1);
        assert_eq!(p[3], 255, "{mode}: flat outline must not fade ({p:?})");
    }
}

#[test]
fn srgb_capture_preserves_color_at_a_supersampled_edge() {
    // An opaque sample next to an uncovered sample keeps its RGB at half coverage.
    let samples = image::RgbaImage::from_raw(2, 1, vec![191, 100, 40, 255, 0, 0, 0, 0]).unwrap();
    let result = finish_capture(samples, [1, 1], true);
    assert_eq!(result.get_pixel(0, 0).0, [191, 100, 40, 128]);
}

#[test]
#[ignore = "requires GPU; checks depth cueing on a translucent PLY point mesh"]
fn transparent_background_fades_translucent_points() {
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings::default());
    let mut scene = crate::mesh::tests::scene();
    let mut mesh = crate::mesh::tests::triangle();
    mesh.state.style = crate::mesh::MeshStyle::Points;
    mesh.state.point_size = 10.0;
    mesh.state.material = crate::material::Material::Transparent;
    mesh.gpu = renderer.upload(&rs, &mesh.draw_geometry());
    scene.molecules[0].meshes.push(mesh);

    let mut camera = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.8);
    camera.projection = Projection::Orthographic;
    camera.background.kind = BgKind::Transparent;
    let mut max_alpha = |enabled| {
        camera.depth_cue = crate::camera::DepthCue { enabled, start: 0.0, strength: 1.0, ..Default::default() };
        let capture = renderer.capture_begin(
            &rs, 200, 200, camera.view(), camera.proj(1.0), &camera, &scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        capture.read().pixels().map(|p| p[3]).max().unwrap()
    };
    let plain = max_alpha(false);
    let fogged = max_alpha(true);
    assert!(fogged > 0 && fogged < plain, "point alpha with fog {fogged}, without fog {plain}");
}


#[test]
#[ignore = "GPU comparison of exterior coverage and overlapping parts of one representation"]
fn silhouette_is_outside_the_visible_representation() {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings {
        ssaa: 2, shadow_res: 256, ..Default::default()
    });
    let atom = Atom::new().with_name("C").guess();
    let mut scene = Scene::default();
    scene.add(crate::data::RawMolecule::single_atom("pair", atom.clone(), Vec3::new(-0.1, 0.0, 0.2)).unwrap(),
        &crate::settings::RepDefaults::default());
    scene.molecules[0].add_atom(&atom, Vec3::new(0.1, 0.0, -0.2));
    populate_rep(&renderer, &rs, &mut scene, RepKind::Vdw, Material::Opaque);
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.39), Vec3::splat(0.39), 0.9);
    camera.background.kind = BgKind::Transparent;
    camera.depth_cue.enabled = false;
    camera.shadow.enabled = false;
    for projection in [Projection::Orthographic, Projection::Perspective] {
        camera.projection = projection;
        camera.ao.enabled = projection == Projection::Perspective;
        let mut render = |width| {
            let rep = &mut scene.molecules[0].reps[0];
            let mut opts = rep.material.options();
            opts.silhouette = crate::material::Silhouette { custom_color: true, width, color: [0; 3] };
            rep.material = rep.material.with_options(opts);
            let (w, h) = (144, 120);
            let cap = renderer.capture_begin(&rs, w, h, camera.view(), camera.proj(w as f32 / h as f32), &camera, &scene);
            renderer.prepare_raytrace(&rs, &scene, &camera, [w, h], true);
            let traced = renderer.capture_begin_raytrace(&rs, w, h, &camera, 8).unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            [cap.read(), traced.read()]
        };
        let plain = render(0);
        let thin = render(1);
        let wide = render(3);
        let restored = render(0);
        for i in 0..2 {
            assert!(plain[i] == restored[i]);
            let ink = |img: &image::RgbaImage| img.pixels().zip(plain[i].pixels())
                .filter(|(p, q)| q[3] == 0 && p[3] > 0 && p[0] == 0 && p[1] == 0 && p[2] == 0).count();
            assert!(ink(&thin[i]) > 50);
            assert!(ink(&wide[i]) > ink(&thin[i]));
            // Fully covered pixels include the steep sides and the large depth
            // discontinuity where the front sphere overlaps the rear sphere.
            let changed = wide[i].pixels().zip(plain[i].pixels()).filter(|(p, q)| q[3] == 255 && p != q).count();
            assert!(changed <= 2, "{projection:?}, renderer {i}: {changed} interior pixels changed");
        }
    }
}

#[test]
#[ignore = "GPU comparison at a boundary between two different representations"]
fn silhouette_separates_visible_representations() {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings {
        ssaa: 2, shadow_res: 256, ..Default::default()
    });
    let mut scene = Scene::default();
    for (i, z) in [-0.2, 0.2].into_iter().enumerate() {
        let atom = Atom::new().with_name("C").guess();
        let pos = Vec3::new(z * 0.32, 0.0, z);
        scene.add(crate::data::RawMolecule::single_atom("atom", atom, pos).unwrap(),
            &crate::settings::RepDefaults::default());
        populate_rep_at(&renderer, &rs, &mut scene, i, RepKind::Vdw, Material::Opaque);
    }
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.4), Vec3::splat(0.4), 0.9);
    camera.projection = Projection::Orthographic;
    camera.background.kind = BgKind::Transparent;
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    let mut render = |back, outline| {
        scene.molecules[0].visible = back;
        let rep = &mut scene.molecules[1].reps[0];
        let mut opts = rep.material.options();
        opts.silhouette = crate::material::Silhouette { custom_color: true, width: if outline { 3 } else { 0 }, color: [0, 255, 0] };
        rep.material = rep.material.with_options(opts);
        let raster = renderer.capture_begin(&rs, 128, 128, camera.view(), camera.proj(1.0), &camera, &scene);
        renderer.prepare_raytrace(&rs, &scene, &camera, [128, 128], true);
        let trace = renderer.capture_begin_raytrace(&rs, 128, 128, &camera, 8).unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        [raster.read(), trace.read()]
    };
    let front = render(false, false);
    let plain = render(true, false);
    let outlined = render(true, true);
    for i in 0..2 {
        let mut ink = 0;
        for (x, y, p) in outlined[i].enumerate_pixels() {
            let prev = plain[i].get_pixel(x, y);
            // The traced edge can contain a mix of foreground and background
            // samples. Compare the fully covered and fully uncovered regions.
            match front[i].get_pixel(x, y)[3] {
                255 => assert_eq!(prev, p, "outline covered foreground at {x},{y} in renderer {i}"),
                0 if prev[3] == 255 && prev[0] > 5 && p.0 == [0, 255, 0, 255] => ink += 1,
                _ => {}
            }
        }
        assert!(ink > 20, "renderer {i}: expected a stroke on the rear surface, found {ink} pixels");
    }
}

#[test]
#[ignore = "requires GPU; measures red light transferred to neighboring atoms"]
fn emission_adds_visible_glow_and_indirect_light() {
    use crate::{geometry::RepKind, material::Material};
    use molar::prelude::Atom;
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings {
        ssaa: 1, shadow_res: 256, ..Default::default()
    });
    let atom = Atom::new().with_name("C").guess();
    let mut scene = Scene::default();
    let receivers = crate::data::RawMolecule::single_atom("receivers", atom.clone(), Vec3::X * 0.35).unwrap();
    let defaults = crate::settings::RepDefaults::default();
    scene.add(receivers, &defaults);
    for p in [-Vec3::X, Vec3::Y, -Vec3::Y] {
        scene.molecules[0].add_atom(&atom, p * 0.35);
    }
    scene.add(crate::data::RawMolecule::single_atom("source", atom.clone(), Vec3::Z * 0.24).unwrap(), &defaults);
    scene.add(crate::data::RawMolecule::single_atom("cover", atom, Vec3::Z * 0.60).unwrap(), &defaults);
    populate_rep_at(&renderer, &rs, &mut scene, 0, RepKind::Vdw, Material::Diffuse);
    populate_rep_at(&renderer, &rs, &mut scene, 1, RepKind::Vdw, Material::Glossy);
    populate_rep_at(&renderer, &rs, &mut scene, 2, RepKind::Vdw, Material::Opaque);
    let mut camera = Camera::frame_bbox(Vec3::splat(-0.55), Vec3::splat(0.55), 0.95);
    camera.depth_cue.enabled = false;
    camera.ao.enabled = false;
    camera.shadow.enabled = false;
    let mut render = |gi, glow: f32, emission: f32, covered, background| {
        camera.background.kind = background;
        camera.background.color = [1.0; 4];
        scene.molecules[2].visible = covered;
        let mut opts = Material::Glossy.options();
        opts.light.emission_color = [255, 0, 0];
        opts.light.glow_color = [255, 0, 0];
        opts.light.glow = glow;
        opts.light.emission = emission;
        scene.molecules[1].reps[0].material = Material::Glossy.with_options(opts);
        camera.gi = gi;
        let raster = renderer.capture_begin(&rs, 192, 192, camera.view(), camera.proj(1.0), &camera, &scene);
        renderer.prepare_raytrace(&rs, &scene, &camera, [192, 192], true);
        let cap = renderer.capture_begin_raytrace(&rs, 192, 192, &camera, 48).unwrap();
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        [raster.read(), cap.read()]
    };
    let covered = render(0.0, 0.0, 0.0, true, BgKind::Transparent);
    let covered_lit = render(0.0, 0.0, 2.0, true, BgKind::Transparent);
    for i in 0..2 {
        // The cover hides the emitter from the camera, while light can
        // travel sideways to the receivers. Bloom must not change coverage.
        assert!(covered[i].pixels().zip(covered_lit[i].pixels()).all(|(p, q)| p[3] == q[3]));
        assert_eq!(covered[i].get_pixel(96, 96), covered_lit[i].get_pixel(96, 96));
        let lit = covered[i].pixels().zip(covered_lit[i].pixels()).filter(|(p, q)|
            p[3] == 255 && q[0] > p[0].saturating_add(5) && q[1] == p[1] && q[2] == p[2]).count();
        eprintln!("renderer {i}: {lit} receiver pixels lit by the hidden source");
        assert!(lit > 100, "renderer {i}: hidden source failed to illuminate adjacent atoms");
    }
    let plain = render(0.0, 0.0, 0.0, false, BgKind::Transparent);
    let direct = render(0.0, 0.0, 2.0, false, BgKind::Transparent);
    let luminous = render(0.0, 2.0, 0.0, false, BgKind::Transparent);
    let both = render(0.0, 2.0, 2.0, false, BgKind::Transparent);
    let high = render(0.0, 8.0, 2.0, false, BgKind::Transparent);
    for i in 0..2 {
        assert_eq!(direct[i].get_pixel(96, 96), plain[i].get_pixel(96, 96));
        assert_eq!(both[i].get_pixel(96, 96), luminous[i].get_pixel(96, 96));
        assert_ne!(luminous[i].get_pixel(96, 96), plain[i].get_pixel(96, 96));
        assert!(direct[i].pixels().zip(plain[i].pixels()).all(|(p, q)| p[3] == q[3]));
        let glow = luminous[i].pixels().zip(plain[i].pixels()).filter(|(p,q)|
            q[3] == 0 && p[3] > 5 && p[0] > p[1]).count();
        assert!(glow > 40, "only {glow} halo pixels in renderer {i}");
        let mut lit = 0;
        for (x, y, p) in plain[i].enumerate_pixels() {
            let d2 = (x as i32 - 96).pow(2) + (y as i32 - 96).pow(2);
            let q = direct[i].get_pixel(x, y);
            // The halo must never darken a receiver, even at maximum strength.
            if d2 > 32 * 32 && p[3] == 255 {
                let h = high[i].get_pixel(x, y);
                assert!((0..3).all(|c| h[c] >= q[c]), "dark halo at {x},{y}: {q:?} -> {h:?}");
            }
            if d2 > 50 * 50 {
                assert_eq!(luminous[i].get_pixel(x, y), p);
                assert_eq!(both[i].get_pixel(x, y), q);
                lit += usize::from(q[0] > p[0].saturating_add(5));
            }
        }
        assert!(lit > 100, "renderer {i}: only {lit} pixels lit by emission alone");
    }
    let white = render(0.0, 8.0, 2.0, false, BgKind::Solid);
    for i in 0..2 {
        let mut halo_pixels = 0;
        for (x, y, p) in plain[i].enumerate_pixels() {
            if p[3] == 0 && high[i].get_pixel(x, y)[3] > 20 {
                let rgb = white[i].get_pixel(x, y);
                assert!(rgb.0[..3].iter().all(|&c| c >= 254), "dark rim on white at {x},{y}: {rgb:?}");
                halo_pixels += 1;
            }
        }
        assert!(halo_pixels > 40);
    }
    let off = render(1.0, 0.0, 0.0, false, BgKind::Transparent);
    let on = render(1.0, 0.0, 6.0, false, BgKind::Transparent);
    let dim = &off[1];
    let bright = &on[1];
    let spill = dim.enumerate_pixels().filter(|(x, y, p)| {
        let q = bright.get_pixel(*x, *y);
        // The projected radius is 29 pixels. A 50-pixel exclusion covers
        // the complete bloom kernel, including its diagonal extent.
        (*x as i32 - 96).pow(2) + (*y as i32 - 96).pow(2) > 50 * 50
            && p[3] == 255 && q[0] > p[0].saturating_add(5) && q[1] == p[1] && q[2] == p[2]
    }).count();
    eprintln!("{spill} receiver pixels brightened outside the halo");
    assert!(spill > 100, "only {spill} receiver pixels brightened");
}

#[test]
#[ignore = "physical GPU, silhouette and emission timings with optional PNG comparisons"]
fn silhouette_molecular_frames() {
    use crate::{geometry::RepKind, material::Material};
    let rs = gpu();
    assert_ne!(rs.adapter.get_info().device_type, wgpu::DeviceType::Cpu);
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings {
        ssaa: 2, shadow_res: 256, ..Default::default()
    });
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
    let mut camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.9);
    camera.background = crate::camera::Background::for_theme(false);
    camera.depth_cue.enabled = false;
    camera.shadow.enabled = false;
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    for (style, ao) in [(RepKind::Cartoon, false), (RepKind::Vdw, false), (RepKind::Vdw, true)] {
        populate_rep(&renderer, &rs, &mut scene, style, Material::Opaque);
        camera.ao.enabled = ao;
        let mut opts = Material::Opaque.options();
        opts.light.glow = 2.0;
        let glowing = Material::Opaque.with_options(opts);
        // Warm each mode before measuring steady-state frames. Switching
        // glow off releases the mask and blur targets.
        for (name, ink, material) in [("plain", false, Material::Opaque), ("ink", true, Material::Opaque),
            ("glow", false, glowing)] {
            let mut opts = material.options();
            opts.silhouette.width = u32::from(ink);
            scene.molecules[0].reps[0].material = if ink { material.with_options(opts) } else { material };
            let mut times = Vec::new();
            for frame in 0..25 {
                let start = std::time::Instant::now();
                renderer.render_scene(&rs, [480, 360], camera.view(), camera.proj(4.0 / 3.0),
                    &camera, 0.0, &scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                if frame >= 4 { times.push(start.elapsed().as_secs_f64() * 1e3); }
            }
            times.sort_by(f64::total_cmp);
            eprintln!("{style:?} ao={ao} {name} median = {:.3} ms", times[times.len()/2]);
            if let Ok(dir) = std::env::var("MOLAR_VIS_AUDIT_OUTPUT") {
                std::fs::create_dir_all(&dir).unwrap();
                let cap = renderer.capture_begin(&rs, 480, 360, camera.view(), camera.proj(4.0 / 3.0), &camera, &scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                cap.read().save(format!("{dir}/{style:?}-{ao}-{name}.png")).unwrap();
            }
        }
    }
}

#[test]
#[ignore = "GPU comparison of direct illumination on a cartoon by ball-and-stick residues"]
fn emission_lights_cartoon_beyond_the_halo() {
    use crate::{geometry::{self, RepKind}, material::Material, scene::Representation};
    let rs = gpu();
    let mut renderer = SceneRenderer::new(&rs, &crate::settings::RenderingSettings {
        ssaa: 2, shadow_res: 256, ..Default::default()
    });
    let raw = crate::data::load(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
    let mut scene = Scene::default();
    scene.add(raw, &crate::settings::RepDefaults::default());
    populate_rep(&renderer, &rs, &mut scene, RepKind::Cartoon, Material::Opaque);
    let mut source = Representation::new(RepKind::BallAndStick);
    source.sel_text = "resid 117 122 126 130 135 162 180 189".into();
    let sel = scene.select(0, &source.sel_text).unwrap();
    scene.molecules[0].source = crate::scene::MoleculeSource::File(
        std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))
            .canonicalize().unwrap());
    let mol = &mut scene.molecules[0];
    let bound = mol.data.bind_with_state(&sel, mol.render_state());
    let geom = geometry::build(&bound, mol.n_atoms, &mol.bonds, &source.params, source.color_spec(),
        Material::Opaque, None, true);
    source.gpu = renderer.upload(&rs, &geom);
    source.cache_geometry(geom, mol.n_atoms, true, false);
    source.sel = Some(sel);
    mol.reps.push(source);
    let mut camera = Camera::frame_bbox(Vec3::new(2.1, 5.2, 0.0), Vec3::new(3.9, 7.0, 6.0), 1.0);
    camera.depth_cue.enabled = false;
    camera.shadow.enabled = false;
    camera.ao.enabled = false;
    camera.gi = 0.0;
    camera.background.kind = BgKind::Transparent;
    camera.distance *= 0.35;
    camera.background.color = [0.0, 0.0, 0.0, 1.0];
    let mut render = |cartoon, glow, emission, glow_tint: Option<[u8; 3]>, tint: Option<[u8; 3]>, name| {
        camera.background.kind = if cartoon { BgKind::Solid } else { BgKind::Transparent };
        scene.molecules[0].reps[0].visible = cartoon;
        let mut opts = Material::Opaque.options();
        opts.light.custom_emission_color = tint.is_some();
        opts.light.custom_glow_color = glow_tint.is_some();
        if let Some(rgb) = tint { opts.light.emission_color = rgb; }
        if let Some(rgb) = glow_tint { opts.light.glow_color = rgb; }
        opts.light.glow = if glow { 2.0 } else { 0.0 };
        opts.light.emission = if emission { 2.0 } else { 0.0 };
        scene.molecules[0].reps[1].material = Material::Opaque.with_options(opts);
        let cap = renderer.capture_begin(&rs, 512, 512, camera.view(), camera.proj(1.0), &camera, &scene);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let image = cap.read();
        if let Ok(dir) = std::env::var("MOLAR_VIS_AUDIT_OUTPUT") {
            std::fs::create_dir_all(&dir).unwrap();
            image.save(format!("{dir}/{name}.png")).unwrap();
            if name == "ribbon-on" {
                use crate::session::{Session, ViewState};
                let mut review = camera;
                review.shadow.enabled = true;
                review.shadow.strength = 0.65;
                review.ao.enabled = true;
                review.ao.strength = 0.7;
                review.distance *= 1.18;
                let view = ViewState { camera: Some(review), ..Default::default() };
                let session = Session::capture(&scene, view);
                std::fs::write(format!("{dir}/emission.mvs"), session.to_json().unwrap()).unwrap();
            }
        }
        image
    };
    let tint = Some([255, 44, 12]);
    let source = render(false, true, false, tint, tint, "emitters");
    let plain = render(true, false, false, tint, tint, "ribbon-off");
    let glow = render(true, true, false, tint, tint, "ribbon-glow");
    let emission = render(true, false, true, tint, tint, "ribbon-emission");
    let lit = render(true, true, true, tint, tint, "ribbon-on");
    let split = render(true, true, true, Some([25, 82, 255]), tint, "ribbon-split");
    let element = render(true, true, true, None, None, "ribbon-element");
    assert_ne!(split, lit, "a blue glow must change the halo");
    assert!(glow != emission);
    for (x, y, pixel) in source.enumerate_pixels() {
        if pixel[3] != 0 { continue; }
        // At the edge of the blur, SSAA can round coverage down to zero
        // while the same contribution rounds a color channel up by one.
        for (before, after) in [(&plain, &glow), (&emission, &lit), (&emission, &split)] {
            let p = before.get_pixel(x, y);
            let q = after.get_pixel(x, y);
            assert!((0..3).all(|c| (p[c]..=p[c].saturating_add(1)).contains(&q[c])),
                "unexpected light outside the halo at {x},{y}: {p:?} -> {q:?}");
        }
    }
    assert!(lit != element);
    // Disregard every pixel touched by the emitter or its halo in isolation.
    let changed = plain.pixels().zip(lit.pixels()).zip(source.pixels()).filter(|((p, q), s)|
        s[3] == 0 && p[3] == 255 && q[0] > p[0].saturating_add(8) && q[1] < q[0]).count();
    eprintln!("{changed} cartoon pixels lit outside the bloom");
    assert!(changed > 150);
    if std::env::var_os("MOLAR_VIS_CAPTURE_ONLY").is_some() { return; }
    // Warm each mode independently, as disabling the effects releases the mask.
    for (glow, emission) in [(false, false), (true, false), (false, true), (true, true)] {
        let rep = &mut scene.molecules[0].reps[1];
        let mut opts = rep.material.options();
        opts.light.glow = if glow { 2.0 } else { 0.0 };
        opts.light.emission = if emission { 2.0 } else { 0.0 };
        rep.material = rep.material.with_options(opts);
        let mut times = Vec::new();
        for frame in 0..25 {
            let start = std::time::Instant::now();
            renderer.render_scene(&rs, [512, 512], camera.view(), camera.proj(1.0), &camera, 0.0, &scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            if frame >= 4 { times.push(start.elapsed().as_secs_f64() * 1e3); }
        }
        times.sort_by(f64::total_cmp);
        eprintln!("Cartoon + ball and stick, glow={glow} emission={emission} median = {:.3} ms", times[times.len()/2]);
    }
}

mod lighting_audit;
mod large_scene;
