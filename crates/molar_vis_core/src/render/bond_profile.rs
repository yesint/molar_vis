//! Analytical bond flares, tangent to atom spheres and to a parallel cylindrical shaft.
/// [left join position, left join radius, right join position, right join radius].
/// Zero disables the profile when a ball is no wider than the requested neck.
pub(crate) fn tangent_joins(
    length: f32,
    r0: f32,
    r1: f32,
    neck: f32,
    smoothing: f32,
    offset: f32,
) -> [f32; 4] {
    // The offset strand must reach both atoms and leave room for its waist.
    let inner = (neck - offset).max(0.0);
    let largest = r0.max(r1);
    if offset >= r0.min(r1) + neck
        || largest * largest - inner * inner >= 0.25 * length * length
        || smoothing <= 0.0
        || !length.is_finite()
        || length <= 1e-6
        || neck <= 0.0
        || r0 <= neck
        || r1 <= neck
    {
        return [0.0; 4];
    }
    let join = |radius: f32| {
        let tip = (radius * radius - neck * neck).sqrt();
        let waist = tip + smoothing.clamp(0.0, 1.0) * (length * 0.5 - tip);
        if waist <= tip {
            return None;
        }
        // At the atom join the envelope and the atom sphere have the same
        // normal. On a centered strand this gives waist * x = r² - neck².
        let x = tip * tip / waist;
        Some((x, ((radius - x) * (radius + x)).sqrt()))
    };
    let (Some((x0, y0)), Some((x1, y1))) = (join(r0), join(r1)) else {
        return [0.0; 4];
    };
    [x0, y0, length - x1, y1]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bond_smoothing_is_optional_and_session_compatible() {
        use crate::geometry::{RepKind, RepParams};
        let legacy: RepParams =
            serde_json::from_str(r#"{"BallAndStick":{"sphere_scale":0.25,"bond_radius":0.015}}"#)
                .unwrap();
        assert_eq!(
            serde_json::to_value(legacy).unwrap(),
            serde_json::to_value(RepParams::for_kind(RepKind::BallAndStick)).unwrap()
        );
        for (enabled, value) in [(true, 1.0), (false, 0.0)] {
            let legacy: RepParams = serde_json::from_str(&format!(r#"{{"BallAndStick":{{"sphere_scale":0.25,"bond_radius":0.015,"smooth_joins":{enabled}}}}}"#)).unwrap();
            assert!(
                matches!(legacy, RepParams::BallAndStick { bond_smoothing, .. } if bond_smoothing == value)
            );
        }
        let enabled = RepParams::BallAndStick {
            sphere_scale: 0.25,
            bond_radius: 0.015,
            bond_smoothing: 0.35,
            bond_color_blend: 0.0,
        };
        let restored: RepParams =
            serde_json::from_str(&serde_json::to_string(&enabled).unwrap()).unwrap();
        assert!(matches!(
            restored,
            RepParams::BallAndStick {
                bond_smoothing: 0.35,
                ..
            }
        ));
    }

    #[test]
    fn analytical_joins_stay_outside_atoms_and_never_narrow_below_the_waist() {
        for (length, r0, r1, neck) in [
            (0.15, 0.0425, 0.038, 0.015),
            (0.13, 0.06, 0.055, 0.02),
            (0.3, 0.05, 0.07, 0.02),
            (0.15, 0.051, 0.051, 0.04),
        ] {
            for smoothing in [1.0, 0.75, 0.25, 0.1, 0.01, 0.001] {
                let p = tangent_joins(length, r0, r1, neck, smoothing, 0.0);
                assert!(
                    p[1] > 0.0,
                    "missing profile: {length} {r0} {r1} at {smoothing}"
                );
                for (x, y, radius) in [(p[0], p[1], r0), (length - p[2], p[3], r1)] {
                    assert!((x * x + y * y - radius * radius).abs() < 1e-7);
                    let tip = (radius * radius - neck * neck).sqrt();
                    let waist = tip + smoothing * (length * 0.5 - tip);
                    let span = waist - x;
                    for i in 0..=100 {
                        let axial = x + span * i as f32 / 100.0;
                        let radius2 = neck * neck + x / span * (waist - axial).powi(2);
                        assert!(radius2 >= neck * neck);
                        assert!(radius2 + axial * axial >= radius * radius - 1e-7);
                    }
                }
            }
        }
        assert_eq!(
            tangent_joins(0.15, 0.0425, 0.038, 0.015, 0.0, 0.0),
            [0.0; 4]
        );
        assert_eq!(tangent_joins(0.15, 0.03, 0.04, 0.04, 1.0, 0.0), [0.0; 4]);
    }

    #[test]
    #[ignore = "requires native GPU; checks analytical depths and normals against sampled crossings"]
    fn analytical_bond_intersections_gpu() {
        let rs = crate::render::appearance_tests::gpu();
        for smoothing in [1.0, 0.25, 0.01] {
            let p = tangent_joins(0.15, 0.0425, 0.038, 0.015, smoothing, 0.0);
            let source = format!(
                r#"
            {}
            @group(0) @binding(0) var<storage, read_write> result: array<vec4<f32>>;
            @compute @workgroup_size(32) fn main(@builtin(global_invocation_id) id: vec3<u32>) {{
                let i = id.x;
                let p = vec4<f32>({}, {}, {}, {});
                let smoothing: f32 = {smoothing};
                let base = vec3<f32>(0.0); let axis = vec3<f32>(1.0,0.0,0.0);
                let angle = f32(i)*2.39996323;
                let offset = i%3u != 0u;
                let shift = vec3<f32>(0.0,select(0.0,select(0.018,-0.018,i%3u==2u),offset),0.0);
                let neck = select(0.015,0.006,offset);
                let inside = i%5u<2u;
                var ro = vec3<f32>(f32(i%67u)*0.003-0.025,cos(angle),sin(angle))
                    * vec3<f32>(1.0,select(0.1,0.002,inside),select(0.1,0.002,inside));
                var rd = normalize(vec3<f32>(sin(angle*0.3)*0.7,-cos(angle),-sin(angle)));
                if (i%11u==0u) {{ rd = axis; ro = vec3<f32>(-0.06,shift.y+0.006*sin(angle),0.0); }}
                let hit = bond_profile_ray(base,axis,0.15,neck,p,smoothing,shift,ro,rd,inside);
                let ref_t = reference_ray(ro,rd,neck,shift,smoothing,inside);
                var ref_normal = vec3<f32>(0.0);
                if (ref_t > 0.0) {{
                    let pos = ro+rd*ref_t;
                    let eps = 2e-6;
                    for (var k=0u;k<3u;k++) {{
                        var d=vec3<f32>(0.0); d[k]=eps;
                        ref_normal[k]=reference_field(pos+d,0.15,vec2<f32>(0.0425,0.038),neck,smoothing,shift)
                            -reference_field(pos-d,0.15,vec2<f32>(0.0425,0.038),neck,smoothing,shift);
                    }}
                    ref_normal=normalize(ref_normal);
                }}
                // Sample the known tangency of the moving sphere to the envelope.
                // Approaching the waist or atom tests continuity at both joins.
                if (i<8u) {{
                    let v = array<f32,4>(0.0,0.001,0.6,0.999)[i%4u];
                    let lane = select(vec3<f32>(0.0),vec3<f32>(0.0,-0.018,0.0),i>=4u);
                    let w = mix(sqrt(0.0425*0.0425-pow(max(0.015-length(lane),0.0),2.0)),0.075,smoothing);
                    let delta = 0.0425*0.0425-0.015*0.015-dot(lane,lane);
                    let r = sqrt(0.015*0.015+delta*v*v+dot(lane,lane)*v*v*v*v);
                    let velocity = w*axis+2.0*v*lane;
                    let cosine = v*(delta+2.0*v*v*dot(lane,lane))/(r*length(velocity));
                    let normal = cosine*normalize(velocity)+vec3<f32>(0.0,0.0,sqrt(1.0-cosine*cosine));
                    let point = w*(1.0-v)*axis+(1.0-v*v)*lane+r*normal;
                    result[1024u+2u*i] = bond_profile_ray(base,axis,0.15,0.015,p,smoothing,lane,
                        point+0.002*normal,-normal,false);
                    result[1025u+2u*i] = vec4<f32>(0.002,normal);
                }}
                result[i*2u]=hit;
                result[i*2u+1u]=vec4<f32>(ref_t,ref_normal);
            }}"#,
                format!(
                    "{}\n{}",
                    include_str!("shaders/bond_profile.wgsl"),
                    include_str!("shaders/bond_profile_ray_reference.wgsl")
                ),
                p[0],
                p[1],
                p[2],
                p[3]
            );
            let shader = rs
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: None,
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
                size: 16640,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let readback = rs.device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: 16640,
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
                pass.dispatch_workgroups(16, 1, 1);
            }
            encoder.copy_buffer_to_buffer(&output, 0, &readback, 0, 16640);
            rs.queue.submit([encoder.finish()]);
            let (tx, rx) = std::sync::mpsc::channel();
            readback.slice(..).map_async(wgpu::MapMode::Read, move |r| {
                tx.send(r).unwrap();
            });
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            rx.recv().unwrap().unwrap();
            let bytes = readback.slice(..).get_mapped_range();
            let v: &[[f32; 4]] = bytemuck::cast_slice(&bytes);
            for (i, pair) in v.chunks_exact(2).enumerate() {
                let (actual, reference) = (pair[0], pair[1]);
                assert!(
                    (actual[0] - reference[0]).abs() < 1e-5,
                    "depth at ray {i}, smoothing {smoothing}: {actual:?} vs {reference:?}"
                );
                if reference[0] > 0.0 {
                    let normal = |hit: [f32; 4]| glam::Vec3::new(hit[1], hit[2], hit[3]);
                    assert!(
                        normal(actual).dot(normal(reference)) > 0.995,
                        "normal at ray {i}, smoothing {smoothing}: {actual:?} vs {reference:?}"
                    );
                }
            }
        }
    }
}
