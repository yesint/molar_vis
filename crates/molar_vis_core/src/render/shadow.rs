//! Light volume and edge filter of the cast-shadow map. Both depend on the
//! displayed casters only, so moving the camera along or across its view axis
//! preserves the map and the appearance of the shadows.
use super::*;

/// Filter radius in nm at softness 1. It matches the former map-relative filter
/// on a scene of about 3.5 nm radius at the default 2048² resolution.
const FILTER_NM: f32 = 0.17;
/// Narrower filters expose the texels of the map on grazing surfaces.
const MIN_FILTER_TEXELS: f32 = 5.0;

pub(super) fn rep_casts(rep: &crate::scene::Representation) -> bool {
    rep.visible && !rep.material.is_transparent() && !rep.params.has_glowing_path()
}

pub(super) fn mesh_casts(mesh: &crate::mesh::Mesh) -> bool {
    mesh.state.visible && !mesh.transparent() && mesh.state.style == crate::mesh::MeshStyle::Surface
}

/// Box around the primitives that can cast, in molecule coordinates (nm).
#[derive(Clone, Copy)]
pub(super) struct Bounds {
    min: Vec3,
    max: Vec3,
}

impl Bounds {
    pub const EMPTY: Self = Self { min: Vec3::INFINITY, max: Vec3::NEG_INFINITY };

    fn add(&mut self, p: Vec3, radius: f32) {
        if p.is_finite() && radius.is_finite() {
            self.min = self.min.min(p - radius);
            self.max = self.max.max(p + radius);
        }
    }

    pub fn add_sphere(&mut self, s: &SphereInstance) {
        self.add(s.center.into(), s.radius);
    }

    pub fn add_cylinder(&mut self, c: &CylinderInstance) {
        let (p0, p1) = (Vec3::from(c.p0), Vec3::from(c.p1));
        // Flared strands bulge beyond the nominal radius. Parallel strands
        // shift sideways in a direction that depends on the view.
        let flare = if c.profile[1] > 0.0 {
            let r0 = c.profile[0].hypot(c.profile[1]);
            let r1 = (p0.distance(p1) - c.profile[2]).hypot(c.profile[3]);
            r0.max(r1) + c.smoothing * r0.min(r1) / 3.0
        } else {
            0.0
        };
        let radius = c.radius.max(flare) + (c.offset[0] * c.offset[1]).abs();
        self.add(p0, radius);
        self.add(p1, radius);
    }

    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    pub fn half(&self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    fn finish(self) -> Option<Self> {
        (self.min.x <= self.max.x).then_some(self)
    }

    /// Lines and points never cast.
    pub fn of(geom: &GeometryData) -> Option<Self> {
        let mut b = Self::EMPTY;
        for s in &geom.spheres {
            b.add_sphere(s);
        }
        for c in &geom.cylinders {
            b.add_cylinder(c);
        }
        for v in &geom.mesh.vertices {
            b.add(v.pos.into(), 0.0);
        }
        b.finish()
    }
}

/// Sphere around every displayed caster, in world space (nm).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Volume {
    pub center: Vec3,
    pub radius: f32,
}

impl Volume {
    pub fn new(scene: &Scene) -> Self {
        let mut all = Bounds::EMPTY;
        for mol in scene.molecules.iter().filter(|m| m.visible) {
            let lattice = mol.lattice_vectors();
            for rep in mol.reps.iter().filter(|r| rep_casts(r)) {
                let Some(b) = rep.gpu.bounds else { continue };
                let offsets = lattice.map_or_else(|| vec![Vec3::ZERO], |[a, b, c]| rep.periodic.offsets(a, b, c));
                for off in offsets {
                    all.add(b.min + off, 0.0);
                    all.add(b.max + off, 0.0);
                }
            }
            for b in mol.meshes.iter().filter(|m| mesh_casts(m)).filter_map(|m| m.gpu.bounds) {
                all.add(b.min, 0.0);
                all.add(b.max, 0.0);
            }
        }
        match all.finish() {
            Some(b) => Self {
                center: (b.min + b.max) * 0.5,
                radius: (b.min.distance(b.max) * 0.5).max(0.1),
            },
            None => Self { center: Vec3::ZERO, radius: 0.1 },
        }
    }

    /// View and projection of the key light. `light` points toward it in world space.
    pub fn camera(self, light: Vec3) -> (Mat4, Mat4) {
        let Self { center, radius: r } = self;
        (
            Mat4::look_at_rh(center + light * (r * 2.0), center, light_up(light)),
            Mat4::orthographic_rh(-r, r, -r, r, r * 0.5, r * 3.5),
        )
    }

    /// Filter radius as a fraction of the map width.
    pub fn filter_radius(self, softness: f32, resolution: u32) -> f32 {
        (softness * FILTER_NM / (2.0 * self.radius)).max(MIN_FILTER_TEXELS / resolution as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_keeps_its_width_in_nm_across_resolutions_and_scene_sizes() {
        for radius in [0.6, 3.5, 6.0] {
            let v = Volume { center: Vec3::ZERO, radius };
            for resolution in [2048, 4096] {
                let nm = v.filter_radius(0.5, resolution) * 2.0 * radius;
                assert!((nm - 0.5 * FILTER_NM).abs() < 1e-6, "{radius} nm, {resolution}");
            }
        }
        // The filter never drops below the texel limit, even on a huge scene.
        let v = Volume { center: Vec3::ZERO, radius: 200.0 };
        assert_eq!(v.filter_radius(0.1, 1024), MIN_FILTER_TEXELS / 1024.0);
    }

    #[test]
    fn bounds_enclose_radii_and_strand_shifts() {
        let mut geom = GeometryData::default();
        assert!(Bounds::of(&geom).is_none());
        geom.spheres.push(SphereInstance {
            center: [1.0, 0.0, 0.0], radius: 0.2, color: 0, mat: 0, pick: [0; 2],
        });
        geom.cylinders.push(CylinderInstance {
            p0: [0.0; 3], radius: 0.05, p1: [0.0, 1.0, 0.0], color: 0, color1: 0, mat: 0,
            offset: [-1.0, 0.1], profile: [0.0; 4], smoothing: 0.0, color_blend: 0.0,
        });
        let b = Bounds::of(&geom).unwrap();
        assert!(b.min.abs_diff_eq(Vec3::new(-0.15, -0.2, -0.2), 1e-6), "{:?}", b.min);
        assert!(b.max.abs_diff_eq(Vec3::new(1.2, 1.15, 0.2), 1e-6), "{:?}", b.max);
    }
}
