//! One camera-relative light rig for the forward, deferred and traced paths.
use crate::camera::Lighting;
use bytemuck::{Pod, Zeroable};
use glam::Vec3;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct LightingFrame {
    /// Eye-space direction and intensity.
    key: [f32; 4],
    /// Fill intensity, deferred flag, representation owner, local lights enabled.
    pub(super) params: [f32; 4],
}

impl LightingFrame {
    pub fn new(rig: Lighting, deferred: bool) -> Self {
        Self {
            key: rig.key_axis().extend(rig.intensity.max(0.0)).to_array(),
            params: [rig.fill.max(0.0), u8::from(deferred) as f32, 0.0, 0.0],
        }
    }

    pub fn axis(self) -> Vec3 {
        Vec3::from_array([self.key[0], self.key[1], self.key[2]])
    }
}

/// Only emitting draws need a private camera entry. Periodic copies receive
/// the same owner but have separate positions. Imported meshes follow reps.
pub(super) fn collect_sources(
    scene: &crate::scene::Scene,
    images: &mut [Vec<Vec<u32>>],
    cameras: &mut Vec<super::CameraUniform>,
) -> super::emitters::Sources {
    let mut sources = super::emitters::Sources::default();
    let mut owner = 0u32;
    let mut tag = |idx: &mut u32, owner: u32| {
        let mut camera = cameras[*idx as usize];
        camera.lighting.params[2] = owner as f32;
        *idx = cameras.len() as u32;
        cameras.push(camera);
    };
    for (mol, indices) in scene
        .molecules
        .iter()
        .zip(images)
        .filter(|(m, _)| m.visible)
    {
        for (rep, imgs) in mol.reps.iter().zip(indices.iter_mut()) {
            if !rep.visible
                || !rep.material.emits()
                || rep.params.has_glowing_path()
                || imgs.is_empty()
            {
                continue;
            }
            owner += 1;
            for idx in imgs {
                tag(idx, owner);
            }
            let samples = rep.gpu.emitters.get_or_init(|| {
                rep.displayed_geometry()
                    .map(super::emitters::Samples::from_geometry)
                    .unwrap_or_default()
            });
            if let Some([a, b, c]) = mol.lattice_vectors() {
                for offset in rep.periodic.offsets(a, b, c) {
                    sources.append(samples, rep.material, offset, owner);
                }
            } else {
                sources.append(samples, rep.material, Vec3::ZERO, owner);
            }
        }
        for mesh in &mol.meshes {
            let mut idx = 0;
            if mesh.state.visible && mesh.state.material.emits() {
                owner += 1;
                tag(&mut idx, owner);
                let samples = mesh.gpu.emitters.get_or_init(|| {
                    super::emitters::Samples::from_geometry(mesh.draw_geometry().as_ref())
                });
                sources.append(samples, mesh.state.material, Vec3::ZERO, owner);
            }
            indices.push(vec![idx]);
        }
    }
    sources
}
