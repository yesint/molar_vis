//! Compact area-weighted sources for direct illumination. Aggregate the actual
//! emitter geometry in molecule coordinates so rotating or zooming the camera
//! cannot change the sampled colors, positions or total emitted power.
use super::*;
use crate::{geometry::GeometryRef, material::Material};
use std::collections::BTreeMap;

const LIMIT: usize = 64;
// Keep the light array within the 16 KiB downlevel uniform limit.
const MAX_OWNERS: usize = 256;

/// Area is expressed as the squared radius of a sphere of equal surface area.
/// Position, color and opacity are accumulated with this weight.
#[derive(Clone, Copy, Default)]
struct Patch {
    position: Vec3,
    area: f32,
    color: Vec3,
    opacity: f32,
}

impl Patch {
    fn center(self) -> Vec3 {
        self.position / self.area
    }
}

#[derive(Default)]
pub(super) struct Samples {
    cells: BTreeMap<[i32; 3], Patch>,
    spacing: f32,
}

impl Samples {
    fn add(&mut self, p: Patch) {
        if p.area <= 1e-12 || !p.area.is_finite() || !p.position.is_finite() {
            return;
        }
        self.spacing = self.spacing.max(0.055);
        let cell = (p.center() / self.spacing).floor().as_ivec3().to_array();
        let sum = self.cells.entry(cell).or_default();
        sum.position += p.position;
        sum.area += p.area;
        sum.color += p.color;
        sum.opacity += p.opacity;
        if self.cells.len() > LIMIT {
            self.spacing *= 2.0;
            for old in std::mem::take(&mut self.cells).into_values() {
                self.add(old);
            }
        }
    }

    pub fn from_geometry(g: GeometryRef<'_>) -> Self {
        let mut samples = Self::default();
        let mut add = |center: Vec3, area: f32, color: u32| {
            let [r, g, b, a] = color.to_le_bytes();
            let opacity = area * (a as f32 / 255.0);
            samples.add(Patch {
                position: center * area,
                area,
                opacity,
                color: Vec3::new(r as f32, g as f32, b as f32) * (opacity / 255.0),
            });
        };
        for s in g.spheres {
            add(s.center.into(), s.radius * s.radius, s.color);
        }
        for c in g.cylinders {
            let (a, b) = (Vec3::from(c.p0), Vec3::from(c.p1));
            // The two halves of a bond can have different colors.
            let half = c.radius * a.distance(b) * 0.25 + c.radius * c.radius * 0.5;
            add(a.lerp(b, 0.25), half, c.color);
            add(a.lerp(b, 0.75), half, c.color1);
        }
        // Give screen-sized points and lines a stable molecular scale.
        for point in g.points {
            add(point.pos.into(), 0.0004, point.color);
        }
        for line in g.lines.chunks_exact(2) {
            let (a, b) = (Vec3::from(line[0].pos), Vec3::from(line[1].pos));
            add(a.lerp(b, 0.5), 0.01 * a.distance(b), line[0].color);
        }
        for tri in g.mesh.indices.chunks_exact(3) {
            let vertices = [tri[0], tri[1], tri[2]].map(|i| g.mesh.vertices[i as usize]);
            let [a, b, c] = vertices.map(|v| Vec3::from(v.pos));
            let area = (b - a).cross(c - a).length() / (8.0 * std::f32::consts::PI);
            let center = (a + b + c) / 3.0;
            for v in vertices {
                add(center, area / 3.0, v.color);
            }
        }
        samples
    }

    pub fn append(&mut self, samples: &Self, material: Material, offset: Vec3) {
        let light = material.options().light;
        if light.emission <= 0.0 {
            return;
        }
        let tint = light
            .custom_emission_color
            .then_some(light.emission_color)
            .map(|c| Vec3::from(c.map(|v| v as f32 / 255.0)));
        for &p in samples.cells.values() {
            let color =
                tint.map_or(p.color, |rgb| rgb * p.opacity) * light.emission.clamp(0.05, 8.0);
            if color.max_element() > 0.0 {
                self.add(Patch {
                    position: p.position + offset * p.area,
                    color,
                    ..p
                });
            }
        }
    }
}

/// Reduce each representation independently. The normal list has 64
/// patches. When there are more owners, keep one patch per emitting owner.
#[derive(Default)]
pub(super) struct Sources {
    owners: BTreeMap<u32, Samples>,
}

impl Sources {
    pub fn append(&mut self, samples: &Samples, material: Material, offset: Vec3, owner: u32) {
        self.owners
            .entry(owner)
            .or_default()
            .append(samples, material, offset);
    }

    fn patches(&self) -> Vec<(u32, Patch)> {
        let mut groups: Vec<_> = self
            .owners
            .iter()
            .filter(|(_, s)| !s.cells.is_empty())
            .map(|(&id, s)| {
                let power: f32 = s.cells.values().map(|p| p.color.max_element()).sum();
                (id, s, power, 1usize)
            })
            .collect();
        if groups.len() > MAX_OWNERS {
            log::warn!("Using the {MAX_OWNERS} most powerful emitting representations");
            groups.sort_by(|a, b| b.2.total_cmp(&a.2));
            groups.truncate(MAX_OWNERS);
        }
        // Split the patch with the highest estimated power per sample first.
        for _ in groups.len()..LIMIT {
            let Some(group) = groups
                .iter_mut()
                .filter(|g| g.3 < g.1.cells.len())
                .max_by(|a, b| (a.2 / a.3 as f32).total_cmp(&(b.2 / b.3 as f32)))
            else {
                break;
            };
            group.3 += 1;
        }
        let mut out = Vec::new();
        for (id, samples, _, budget) in groups {
            let mut cells: Vec<_> = samples.cells.values().copied().collect();
            // The input is already spatially clustered. Merge only the
            // nearest pair within this owner, preserving area and RGB power.
            while cells.len() > budget {
                let mut pair = (0, 1, f32::INFINITY);
                for i in 1..cells.len() {
                    let center = cells[i].center();
                    for j in 0..i {
                        let d = center.distance_squared(cells[j].center());
                        if d < pair.2 {
                            pair = (j, i, d);
                        }
                    }
                }
                let p = cells.swap_remove(pair.1);
                let q = &mut cells[pair.0];
                q.position += p.position;
                q.area += p.area;
                q.opacity += p.opacity;
                q.color += p.color;
            }
            out.extend(cells.into_iter().map(|p| (id, p)));
        }
        out
    }

    pub fn upload(&self, queue: &wgpu::Queue, buffer: &wgpu::Buffer, view: Mat4) {
        let lights = self.patches();
        let mut words = vec![[0f32; 4]; 1 + 2 * lights.len()];
        words[0][0] = lights.len() as f32;
        for (pair, (owner, p)) in words[1..].chunks_exact_mut(2).zip(lights) {
            pair[0] = view
                .transform_point3(p.center())
                .extend(p.area.sqrt())
                .to_array();
            pair[1] = p.color.extend(owner as f32).to_array();
        }
        queue.write_buffer(buffer, 0, bytemuck::cast_slice(&words));
    }
}

pub(super) fn buffer(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("emission-sources"),
        size: (1 + 2 * MAX_OWNERS) as u64 * 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

pub(super) fn layout(visibility: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 11,
        visibility,
        count: None,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::SphereInstance;

    #[test]
    fn coincident_sources_keep_separate_owners_and_total_power() {
        let mut sample = Samples::default();
        for i in 0..4 {
            sample.add(Patch {
                position: Vec3::X * i as f32,
                area: 1.0,
                opacity: 1.0,
                color: Vec3::X,
            });
        }
        let mut options = Material::Opaque.options();
        options.light.custom_emission_color = false;
        options.light.emission = 1.0;
        for count in [1, 2, 32, 65] {
            let mut list = Sources::default();
            for id in 1..=count {
                list.append(
                    &sample,
                    Material::Opaque.with_options(options),
                    Vec3::ZERO,
                    id,
                );
            }
            let patches = list.patches();
            assert!(patches.len() <= LIMIT.max(count as usize));
            for id in 1..=count {
                let power: Vec3 = patches
                    .iter()
                    .filter(|(owner, _)| *owner == id)
                    .map(|(_, p)| p.color)
                    .sum();
                assert_eq!(power, Vec3::X * 4.0);
            }
        }
    }

    #[test]
    fn clustering_preserves_power_and_respects_tint_and_offsets() {
        let mut geom = GeometryData::default();
        for i in 0..500 {
            geom.spheres.push(SphereInstance {
                center: [0.2 * i as f32, 0.0, 0.0],
                radius: 0.1,
                color: u32::from_le_bytes([255, 0, 0, 128]),
                mat: 0,
                pick: [0; 2],
            });
        }
        let patches = Samples::from_geometry(geom.as_ref());
        assert!(patches.cells.len() <= LIMIT);
        let mut opts = Material::Opaque.options();
        opts.light.emission = 2.0;
        for (tint, channel) in [(None, Vec3::X), (Some([0, 0, 255]), Vec3::Z)] {
            let mut lights = Samples::default();
            opts.light.custom_emission_color = tint.is_some();
            if let Some(rgb) = tint {
                opts.light.emission_color = rgb;
            }
            lights.append(&patches, Material::Opaque.with_options(opts), Vec3::Y);
            let power: Vec3 = lights.cells.values().map(|p| p.color).sum();
            assert!((power - channel * (10.0 * 128.0 / 255.0)).length() < 1e-4);
            assert!(lights
                .cells
                .values()
                .all(|p| (p.center().y - 1.0).abs() < 1e-6));
        }
    }
}
