//! Spatial groups of opaque atoms and bonds. A large instance buffer is stored cell by
//! cell, so each pass can skip the cells outside its view and draw the near cells first.
//! The near cells then hide the far ones before their fragments are shaded.
use super::shadow::Bounds;
use super::{CylinderInstance, SphereInstance};
use glam::{Mat4, Vec3, Vec4};
use std::ops::Range;

/// Smaller buffers are cheap to draw whole, in one call.
const MIN_INSTANCES: usize = 8192;
/// Mean number of instances in a cell.
const CELL_INSTANCES: usize = 512;
/// Upper limit of the draw calls for one buffer.
const MAX_CELLS: usize = 4096;

pub(super) trait Instance: bytemuck::Pod + Send + Sync {
    fn anchor(&self) -> Vec3;
    fn grow(&self, bounds: &mut Bounds);
}

impl Instance for SphereInstance {
    fn anchor(&self) -> Vec3 { self.center.into() }
    fn grow(&self, bounds: &mut Bounds) { bounds.add_sphere(self); }
}

impl Instance for CylinderInstance {
    fn anchor(&self) -> Vec3 { (Vec3::from(self.p0) + Vec3::from(self.p1)) * 0.5 }
    fn grow(&self, bounds: &mut Bounds) { bounds.add_cylinder(self); }
}

pub(super) struct Chunk {
    range: Range<u32>,
    bounds: Bounds,
}

/// Parallel on the desktop; the browser has no threads.
fn map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync + Send) -> Vec<R> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        items.par_iter().map(f).collect()
    }
    #[cfg(target_arch = "wasm32")]
    items.iter().map(f).collect()
}

/// Sort instances into the cells of a regular grid, in linear time: trajectory playback
/// repeats this for every frame. The order inside a cell is the original one.
/// `None` keeps the buffer whole.
pub(super) fn group<T: Instance>(data: &[T]) -> Option<(Vec<T>, Vec<Chunk>)> {
    if data.len() < MIN_INSTANCES { return None; }
    let _timing = crate::performance::span("spatial-groups");
    let (mut lo, mut hi) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
    for v in data {
        let p = v.anchor();
        // Broken coordinates must stay in the buffer, but they fit in no cell.
        if !p.is_finite() { return None; }
        lo = lo.min(p);
        hi = hi.max(p);
    }
    let size = (hi - lo).max(Vec3::splat(1e-3));
    let cells = (data.len() / CELL_INSTANCES).min(MAX_CELLS / 2);
    let mut edge = (size.x * size.y * size.z / cells as f32).cbrt();
    // Rounding up adds cells along the short sides of a flat or long system.
    let dims = loop {
        let d = (size / edge).ceil().max(Vec3::ONE);
        if d.x * d.y * d.z <= MAX_CELLS as f32 { break d.as_uvec3(); }
        edge *= 1.1;
    };
    let cell_of = |v: &T| {
        let c = ((v.anchor() - lo) / edge).as_uvec3().min(dims - 1);
        (c.x + dims.x * (c.y + dims.y * c.z)) as usize
    };
    let ids: Vec<u32> = map(data, |v| cell_of(v) as u32);
    let mut start = vec![0u32; dims.element_product() as usize + 1];
    for &id in &ids { start[id as usize + 1] += 1; }
    for i in 1..start.len() { start[i] += start[i - 1]; }
    let mut next = start.clone();
    let mut order = vec![0u32; data.len()];
    for (i, &id) in ids.iter().enumerate() {
        order[next[id as usize] as usize] = i as u32;
        next[id as usize] += 1;
    }
    let sorted: Vec<T> = map(&order, |&i| data[i as usize]);
    let used: Vec<_> = start.windows(2).filter(|w| w[0] < w[1]).map(|w| w[0]..w[1]).collect();
    let chunks = map(&used, |range| {
        let mut bounds = Bounds::EMPTY;
        for v in &sorted[range.start as usize..range.end as usize] { v.grow(&mut bounds); }
        Chunk { range: range.clone(), bounds }
    });
    Some((sorted, chunks))
}

/// What a pass sees: the side planes of its view volume and the direction of its depth.
#[derive(Clone, Copy)]
pub(super) struct View {
    sides: [Vec4; 4],
    /// Eye-space z of a world point is `dot(depth.xyz, p) + depth.w`; nearer is larger.
    depth: Vec4,
}

impl View {
    pub fn new(camera: &super::CameraUniform) -> Self {
        let view = Mat4::from_cols_array_2d(&camera.view);
        let clip = Mat4::from_cols_array_2d(&camera.proj) * view;
        let (x, y, w) = (clip.row(0), clip.row(1), clip.row(3));
        Self { sides: [w + x, w - x, w + y, w - y], depth: view.row(2) }
    }

    /// Largest value of a plane equation inside a box.
    fn reach(plane: Vec4, b: &Bounds) -> f32 {
        let n = plane.truncate();
        n.dot(b.center()) + n.abs().dot(b.half()) + plane.w
    }

    /// The near and far planes are not tested: the shaders clamp the depth of impostors
    /// that cross them.
    pub fn sees(&self, b: &Bounds) -> bool {
        // The margin covers the rounding of the tests above, not any geometry.
        let margin = 1e-4;
        self.sides.iter().all(|&s| Self::reach(s, b) >= -margin * (s.w.abs() + s.truncate().length()))
    }

    pub fn nearness(&self, b: &Bounds) -> f32 { Self::reach(self.depth, b) }
}

/// Instance ranges to draw, nearest cell first.
pub(super) fn visible(chunks: &[Chunk], view: &View) -> Vec<Range<u32>> {
    let mut seen: Vec<_> = chunks.iter().filter(|c| view.sees(&c.bounds))
        .map(|c| (view.nearness(&c.bounds), c.range.clone())).collect();
    seen.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.start.cmp(&b.1.start)));
    seen.into_iter().map(|(_, range)| range).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::camera::{Camera, Projection};

    fn atoms(n: usize, size: Vec3) -> Vec<SphereInstance> {
        // Low-discrepancy points fill the box without a random generator.
        (0..n).map(|i| {
            let f = Vec3::new(0.8191725, 0.6710436, 0.5497005) * (i as f32 + 0.5);
            SphereInstance { center: ((f - f.floor()) * size).into(), radius: 0.15, color: i as u32, mat: 0, pick: [0; 2] }
        }).collect()
    }

    fn uniform(camera: &Camera, aspect: f32) -> super::super::CameraUniform {
        super::super::CameraUniform::new(camera.view(), camera.proj(aspect), camera.is_perspective(),
            [1.0; 2], [0.0; 4], [0.0; 4], [0.0; 2], 0.0, [0.0; 4])
    }

    #[test]
    fn groups_keep_every_instance_once_and_enclose_it() {
        assert!(group(&atoms(MIN_INSTANCES - 1, Vec3::ONE)).is_none());
        for size in [Vec3::splat(10.0), Vec3::new(100.0, 100.0, 0.0), Vec3::new(300.0, 0.1, 0.1)] {
            let data = atoms(40_000, size);
            let (sorted, chunks) = group(&data).unwrap();
            assert!(chunks.len() > 20 && chunks.len() <= MAX_CELLS, "{size}: {}", chunks.len());
            let mut seen: Vec<_> = sorted.iter().map(|s| s.color).collect();
            seen.sort_unstable();
            assert!(seen.iter().enumerate().all(|(i, &c)| i as u32 == c));
            let mut next = 0;
            for c in &chunks {
                assert_eq!(c.range.start, next);
                next = c.range.end;
                for s in &sorted[c.range.start as usize..c.range.end as usize] {
                    let d = (Vec3::from(s.center) - c.bounds.center()).abs() + s.radius;
                    assert!(d.cmple(c.bounds.half() + 1e-4).all());
                }
            }
            assert_eq!(next as usize, data.len());
        }
        let mut broken = atoms(10_000, Vec3::ONE);
        broken[7].center[1] = f32::NAN;
        assert!(group(&broken).is_none());
        // All atoms at one point stay in one cell.
        assert_eq!(group(&atoms(10_000, Vec3::ZERO)).unwrap().1.len(), 1);
    }

    /// A cell may be skipped only if no atom in it reaches the image.
    #[test]
    fn visible_cells_hold_every_atom_in_the_image_and_start_with_the_nearest() {
        let data = atoms(40_000, Vec3::splat(12.0));
        let (sorted, chunks) = group(&data).unwrap();
        let mut camera = Camera::frame_bbox(Vec3::ZERO, Vec3::splat(12.0), 0.9);
        camera.orientation = glam::Quat::from_euler(glam::EulerRot::XYZ, 0.4, 0.6, 0.2);
        for projection in [Projection::Orthographic, Projection::Perspective] {
            camera.projection = projection;
            for zoom in [1.0, 0.3, 0.08] {
                let mut c = camera;
                c.distance *= zoom;
                let u = uniform(&c, 1.6);
                let view = View::new(&u);
                let ranges = visible(&chunks, &view);
                let mut drawn = vec![false; sorted.len()];
                for r in &ranges { drawn[r.start as usize..r.end as usize].fill(true); }
                for (s, drawn) in sorted.iter().zip(&drawn) {
                    // Points on the atom surface, compared with the image borders.
                    let inside = [Vec3::ZERO, Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y].iter().any(|d| {
                        let eye = c.view().transform_point3(s.center.into()) + *d * s.radius;
                        let p = c.proj(1.6) * eye.extend(1.0);
                        p.w > 0.0 && p.x.abs() <= p.w && p.y.abs() <= p.w
                    });
                    assert!(*drawn || !inside, "{projection:?} zoom {zoom}");
                }
                assert!(zoom > 0.2 || ranges.len() < chunks.len() / 2, "{projection:?} zoom {zoom}");
                let near: Vec<_> = ranges.iter().map(|r| {
                    let c = chunks.iter().find(|c| c.range == *r).unwrap();
                    view.nearness(&c.bounds)
                }).collect();
                assert!(near.is_sorted_by(|a, b| a >= b));
            }
        }
    }
}
