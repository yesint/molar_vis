//! VMD-style and illustrative materials: a per-representation appearance preset controlling
//! lighting (ambient / diffuse / specular / shininess) and **opacity**.
//!
//! The values are GPU-packed per geometry element: the four lighting
//! coefficients pack into a single `u32` (`mat`, carried per instance/vertex) and
//! the opacity rides in the alpha channel of the element's color. Shaders unpack
//! both; transparent materials (`opacity < 1`) are drawn in a second,
//! depth-write-off, alpha-blended pass.

/// A representation's material preset. Values approximate VMD's built-in
/// materials (the real-time-relevant subset) and Molecular Nodes appearance recipes.
#[derive(Clone, Copy, PartialEq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Material {
    #[default]
    Opaque,
    Transparent,
    Glass,
    Translucent,
    Ghost,
    Glossy,
    Diffuse,
    Metal,
    /// VMD's `AOChalky`: matte, no specular, high diffuse — designed for
    /// ambient-occlusion rendering (AO supplies the crevice shading).
    AoChalky,
    /// VMD's `AOShiny`: like AOChalky but with a specular highlight.
    AoShiny,
    /// VMD's `AOEdgy`: matte like AOChalky, plus a dark silhouette **outline**
    /// (grazing-angle edge darkening) — an illustrative, "edgy" look.
    AoEdgy,
    /// Flat atom colors with crisp dark contour lines and no internal lighting effects.
    FlatOutline,
    /// Soft dielectric studio shading with gentle contact occlusion, inspired by
    /// Molecular Nodes' default Principled material.
    MolecularNodes,
    /// Matte cloth with a soft microfiber sheen at grazing angles.
    Velvet,
    /// Edited preset; the stable index refers to ALL, whose order must not change.
    Custom { preset: u8, options: MaterialOptions },
}

/// Specialized shading uses reserved material words; existing coefficient encodings
/// remain byte-identical. These words are injected into all shared shader sources.
pub(crate) const FLAT_OUTLINE_WORD: u32 = 0xffff_fffe;
pub(crate) const MOLECULAR_NODES_WORD: u32 = 0xffff_fffd;
pub(crate) const VELVET_WORD: u32 = 0xffff_fffc;
/// Internal emission profile for interaction paths.
pub(crate) const GLOWING_PATH_WORD: u32 = 0x9000_0000;
pub(crate) const GLOWING_PATH_ANIMATION_BIT: u32 = 0x0800_0000;

/// The unused 0x9 tag stores a 10-bit octahedral axis per component,
/// a 7-bit length (0–2 nm), and an animation flag. The normal stores the path center.
/// This keeps the glow payload inside the existing mesh vertex layout.
pub(crate) fn glowing_path_word(axis: glam::Vec3, length: f32) -> u32 {
    let p = axis / axis.abs().element_sum();
    let mut oct = p.truncate();
    if p.z < 0.0 {
        oct = (glam::Vec2::ONE - glam::Vec2::new(oct.y, oct.x).abs()) * glam::Vec2::new(
            if oct.x >= 0.0 { 1.0 } else { -1.0 },
            if oct.y >= 0.0 { 1.0 } else { -1.0 });
    }
    let q = |x: f32| ((x * 0.5 + 0.5) * 1023.0).round() as u32;
    let len = (length.clamp(0.0, 2.0) * 63.5).round().max(1.0) as u32;
    GLOWING_PATH_WORD | q(oct.x) | (q(oct.y) << 10) | (len << 20)
}

/// Match the shader's decoded frame when building the enclosing capsule. This
/// lets its radius carry the tube width without adding mesh vertex attributes.
pub(crate) fn glowing_path_frame(word: u32) -> (glam::Vec3, f32) {
    let x = (word & 1023) as f32 / 1023.0 * 2.0 - 1.0;
    let y = ((word >> 10) & 1023) as f32 / 1023.0 * 2.0 - 1.0;
    let mut axis = glam::Vec3::new(x, y, 1.0 - x.abs() - y.abs());
    let fold = (-axis.z).max(0.0);
    axis.x += if axis.x >= 0.0 { -fold } else { fold };
    axis.y += if axis.y >= 0.0 { -fold } else { fold };
    (axis.normalize(), ((word >> 20) & 127) as f32 / 63.5)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shading {
    Classic,
    FlatOutline,
    MolecularNodes,
    Velvet,
}

/// A width of zero disables the outline. Width is in output pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Silhouette {
    pub width: u32,
    pub custom_color: bool,
    pub color: [u8; 3],
}

/// The halo and the light cast on other surfaces have independent colors.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LightEffects {
    pub glow: f32,
    pub emission: f32,
    pub custom_glow_color: bool,
    pub glow_color: [u8; 3],
    pub custom_emission_color: bool,
    pub emission_color: [u8; 3],
}

impl Default for LightEffects {
    fn default() -> Self {
        Self {
            glow: 0.0, emission: 0.0,
            custom_glow_color: true, glow_color: [255, 150, 30],
            custom_emission_color: true, emission_color: [255, 150, 30],
        }
    }
}

/// Persisted shader coefficients, written as full records when a preset is edited.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MaterialOptions {
    pub ambient: f32,
    pub diffuse: f32,
    pub specular: f32,
    pub shininess: f32,
    pub opacity: f32,
    pub outline: f32,
    pub outline_width: f32,
    /// Strength of the soft edge shading. Retained as `hairiness` in saved settings.
    #[serde(default)]
    pub hairiness: f32,
    #[serde(default)]
    pub light: LightEffects,
    #[serde(default)]
    pub silhouette: Silhouette,
}

/// Lighting + opacity coefficients (each 0..1).
pub struct MaterialParams {
    pub shading: Shading,
    pub ambient: f32,
    pub diffuse: f32,
    pub specular: f32,
    /// Classic: 0 = broad highlight, 1 = tight/sharp highlight.
    /// Molecular Nodes and Velvet instead use perceptual roughness (0 = smooth).
    pub shininess: f32,
    pub opacity: f32,
    /// VMD "Outline": silhouette/edge darkening at grazing angles (0 = off). Packed
    /// as a flag (the top bit of the shininess byte) with a fixed shader strength.
    pub outline: f32,
    pub outline_width: f32,
    pub hairiness: f32,
}

impl Material {
    pub fn preset(self) -> Self {
        match self {
            Self::Custom { preset, .. } => Self::ALL.get(preset as usize).copied().unwrap_or(Self::Opaque),
            _ => self,
        }
    }
    pub fn options(self) -> MaterialOptions {
        if let Self::Custom { options, .. } = self { return options; }
        let p = self.params();
        MaterialOptions { ambient: p.ambient, diffuse: p.diffuse, specular: p.specular,
            shininess: p.shininess, opacity: p.opacity, outline: p.outline, outline_width: 0.5, hairiness: p.hairiness,
            light: LightEffects::default(), silhouette: Silhouette::default() }
    }
    pub fn with_options(self, options: MaterialOptions) -> Self {
        let preset = Self::ALL.iter().position(|&m| m == self.preset()).unwrap_or(0) as u8;
        Self::Custom { preset, options }
    }

    /// Keep representation-specific effects when changing the base preset.
    pub(crate) fn with_effects_from(self, source: Self) -> Self {
        let effects = source.options();
        if effects.light == LightEffects::default() && effects.silhouette == Silhouette::default() {
            return self;
        }
        self.with_options(MaterialOptions {
            light: effects.light,
            silhouette: effects.silhouette, ..self.options()
        })
    }

    pub(crate) fn outline_word(self) -> u32 {
        let Self::Custom { options, .. } = self else { return 0 };
        let Silhouette { width, custom_color, color } = options.silhouette;
        let [r, g, b] = if custom_color { color } else { [0; 3] };
        if width > 0 { u32::from_le_bytes([r, g, b, width.min(4) as u8]) } else { 0 }
    }

    /// High to low bytes: emission, glow, optional RGB555 tint. Rasterization
    /// gets the emission power from the area samples and only needs the low 24 bits.
    pub(crate) fn light_word(self) -> u32 {
        let Self::Custom { options, .. } = self else { return 0 };
        let light = options.light;
        let quantize = |value: f32| {
            if value > 0.0 { (value.clamp(0.05, 8.0) * 20.0).round() as u32 } else { 0 }
        };
        let glow = quantize(light.glow);
        let emission = quantize(light.emission);
        if glow == 0 && emission == 0 { return 0; }
        let tint = if glow > 0 && light.custom_glow_color {
            let [r, g, b] = light.glow_color.map(|c| (c as u32 * 31 + 127) / 255);
            (1 << 15) | (b << 10) | (g << 5) | r
        } else { 0 };
        (emission << 24) | (glow << 16) | tint
    }

    pub(crate) fn emits(self) -> bool {
        self.light_word() >> 24 != 0
    }

    pub const ALL: [Material; 14] = [
        Material::Opaque,
        Material::Transparent,
        Material::Glass,
        Material::Translucent,
        Material::Ghost,
        Material::Glossy,
        Material::Diffuse,
        Material::Metal,
        Material::AoChalky,
        Material::AoShiny,
        Material::AoEdgy,
        Material::FlatOutline,
        Material::MolecularNodes,
        Material::Velvet,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Material::Opaque => "Opaque",
            Material::Transparent => "Transparent",
            Material::Glass => "Glass",
            Material::Translucent => "Translucent",
            Material::Ghost => "Ghost",
            Material::Glossy => "Glossy",
            Material::Diffuse => "Diffuse",
            Material::Metal => "Metal",
            Material::AoChalky => "AO Chalky",
            Material::AoShiny => "AO Shiny",
            Material::AoEdgy => "AO Edgy",
            Material::FlatOutline => "Outline",
            Material::MolecularNodes => "Mat. Nodes",
            Material::Velvet => "Velvet",
            Material::Custom { .. } => self.preset().label(),
        }
    }

    pub fn params(self) -> MaterialParams {
        let m = |ambient, diffuse, specular, shininess, opacity, outline| MaterialParams {
            shading: Shading::Classic,
            ambient,
            diffuse,
            specular,
            shininess,
            opacity,
            outline,
            outline_width: 0.5,
            hairiness: 0.0,
        };
        match self {
            Material::Custom { options: p, .. } => {
                let mut result = self.preset().params();
                result.ambient = p.ambient; result.diffuse = p.diffuse;
                result.specular = p.specular; result.shininess = p.shininess;
                result.opacity = p.opacity; result.outline = p.outline; result.outline_width = p.outline_width; result.hairiness = p.hairiness;
                result
            }
            Material::Opaque => m(0.10, 0.75, 0.45, 0.55, 1.00, 0.0),
            Material::Transparent => m(0.10, 0.75, 0.45, 0.55, 0.30, 0.0),
            Material::Glass => m(0.10, 0.45, 0.90, 0.85, 0.50, 0.0),
            Material::Translucent => m(0.10, 0.75, 0.45, 0.55, 0.70, 0.0),
            Material::Ghost => m(0.00, 0.20, 1.00, 0.55, 0.15, 0.0),
            Material::Glossy => m(0.05, 0.65, 1.00, 0.95, 1.00, 0.0),
            Material::Diffuse => m(0.18, 0.90, 0.00, 0.00, 1.00, 0.0),
            Material::Metal => m(0.10, 0.35, 0.95, 0.30, 1.00, 0.0),
            // VMD's AO materials use ambient 0 (AO + sky light fills the shadows);
            // we keep a small ambient so they're not pitch-black without AO yet.
            Material::AoChalky => m(0.12, 1.00, 0.00, 0.00, 1.00, 0.0),
            Material::AoShiny => m(0.08, 0.85, 0.50, 0.85, 1.00, 0.0),
            // AOChalky + a silhouette outline.
            Material::AoEdgy => m(0.12, 1.00, 0.00, 0.00, 1.00, 0.7),
            Material::FlatOutline => MaterialParams {
                shading: Shading::FlatOutline, ..m(1.0, 0.0, 0.0, 0.0, 1.0, 1.0)
            },
            Material::Velvet => MaterialParams {
                shading: Shading::Velvet, hairiness: 0.65, ..m(0.16, 0.55, 0.85, 0.65, 1.0, 0.0)
            },
            Material::MolecularNodes => MaterialParams {
                shading: Shading::MolecularNodes, ..m(0.34, 0.62, 0.3, 0.4, 1.0, 0.0)
            },
        }
    }

    /// Opacity as a u8 for the color's alpha channel.
    pub fn opacity_u8(self) -> u8 {
        (self.params().opacity.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    /// Pack the lighting coefficients into a `u32`:
    /// `ambient | diffuse<<8 | specular<<16 | shininess<<24` (each a u8). The
    /// shininess byte uses its low **7 bits** for shininess and the **top bit** as
    /// the VMD `outline` flag (silhouette darkening). The shaders unpack this per
    /// fragment (see the impostor/mesh shaders). Specialized shading presets use
    /// reserved words instead of coefficient packing.
    pub fn pack_lighting(self) -> u32 {
        match self {
            Self::Custom { options: p, .. } => {
                // Editing only surface effects or opacity must not requantize the lighting.
                let preset = self.preset();
                let factory = preset.options();
                if (MaterialOptions { opacity: factory.opacity, light: factory.light, silhouette: factory.silhouette, ..p }) == factory {
                    return preset.pack_lighting();
                }
                let q = |v: f32| (v.clamp(0.0, 1.0) * 127.0).round() as u32;
                if self.preset() == Self::Velvet {
                    // Five shader controls in 28 bits; no geometry or extra buffers.
                    let q5 = |v: f32| (v.clamp(0.0, 1.0) * 31.0).round() as u32;
                    let q6 = |v: f32| (v.clamp(0.0, 1.0) * 63.0).round() as u32;
                    return 0xe000_0000 | q5(p.ambient) | (q5(p.diffuse) << 5)
                        | (q6(p.specular) << 10) | (q6(p.shininess) << 16) | (q6(p.hairiness) << 22);
                }
                let mode = match self.preset() {
                    Self::FlatOutline => 0xa,
                    Self::MolecularNodes => 0xb,
                    _ => if p.outline > 0.5 { 0xd } else { 0xc },
                };
                let values = if mode == 0xa { [p.outline_width, p.outline, 0.0, 0.0] }
                    else { [p.ambient, p.diffuse, p.specular, p.shininess] };
                return (mode << 28) | q(values[0]) | (q(values[1]) << 7)
                    | (q(values[2]) << 14) | (q(values[3]) << 21);
            }
            Self::FlatOutline => return FLAT_OUTLINE_WORD,
            Self::MolecularNodes => return MOLECULAR_NODES_WORD,
            Self::Velvet => return VELVET_WORD,
            _ => {}
        }
        let p = self.params();
        let q = |x: f32| (x.clamp(0.0, 1.0) * 255.0).round() as u32;
        let q7 = |x: f32| (x.clamp(0.0, 1.0) * 127.0).round() as u32;
        let shin_byte = (q7(p.shininess) & 0x7f) | (u32::from(p.outline > 0.5) << 7);
        q(p.ambient) | (q(p.diffuse) << 8) | (q(p.specular) << 16) | (shin_byte << 24)
    }

    /// Whether this material needs the alpha-blended (transparent) pass.
    pub fn is_transparent(self) -> bool {
        self.params().opacity < 0.999
    }
}


/// CPU version of the studio shader, used by material picker previews.
pub(crate) fn shade_molecular_nodes(base: glam::Vec3, normal: glam::Vec3, view: glam::Vec3, params: &MaterialParams) -> glam::Vec3 {
    let light = |direction: glam::Vec3| {
        let l = direction.normalize();
        let nl = normal.dot(l).max(0.0);
        let nv = normal.dot(view).max(0.001);
        let h = (view + l).normalize();
        let nh = normal.dot(h).max(0.0);
        let vh = view.dot(h).max(0.0);
        let roughness = params.shininess.clamp(0.05, 1.0);
        let alpha2 = roughness.powi(4);
        let d = alpha2 / (std::f32::consts::PI * (nh * nh * (alpha2 - 1.0) + 1.0).powi(2));
        let k = (roughness + 1.0).powi(2) / 8.0;
        let g = nv / (nv * (1.0 - k) + k) * nl / (nl * (1.0 - k) + k);
        let f = 0.04 + 0.96 * (1.0 - vh).powi(5);
        let spec = d * g * f / (4.0 * nv).max(0.001);
        base * (1.0 - f) * nl + glam::Vec3::splat(spec * params.specular / 0.3)
    };
    let rig = crate::camera::Lighting::default();
    base * params.ambient + params.diffuse * (light(rig.key_axis()) * rig.intensity
        + light(crate::camera::Lighting::fill_axis()) * rig.fill)
}

/// CPU counterpart of the fuzzy shading model for small picker icons.
/// Matches the single-surface sheen used by both renderers.
pub(crate) fn shade_velvet(base: glam::Vec3, normal: glam::Vec3, view: glam::Vec3, params: &MaterialParams) -> glam::Vec3 {
    let fuzz = params.hairiness.clamp(0.0, 1.0);
    let nv = normal.dot(view).clamp(0.0, 1.0);
    let roughness = params.shininess.clamp(0.0, 1.0);
    let rim = (1.0 - nv).powf(3.5 + (1.2 - 3.5) * roughness);
    let light = |direction: glam::Vec3| ((normal.dot(direction.normalize()) + 0.5) / 1.5).clamp(0.0, 1.0);
    let rig = crate::camera::Lighting::default();
    let key = light(rig.key_axis()) * rig.intensity;
    let fill = light(crate::camera::Lighting::fill_axis()) * rig.fill;
    let body = base * (params.ambient + params.diffuse * (0.35 + 0.65 * key + fill));
    let tint = base.lerp(base.max(glam::Vec3::ZERO).sqrt(), 0.3);
    let soft_edge = tint * (params.ambient + params.diffuse * 0.85);
    let sheen = tint * (0.3 * params.specular * rim * (0.6 + 0.4 * key));
    body.lerp(soft_edge, fuzz * rim * 0.65) + sheen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn velvet_sheen_is_finite_and_softens_the_grazing_edge() {
        let base = glam::vec3(0.2, 0.05, 0.1);
        let mut p = Material::Velvet.params();
        let normal = glam::Vec3::Z;
        // Grazing sheen should lift the edge without an unbounded white highlight.
        let front = shade_velvet(base, normal, glam::Vec3::Z, &p);
        let grazing = shade_velvet(base, normal, glam::Vec3::X, &p);
        assert!(grazing.element_sum() > front.element_sum());
        assert!(grazing.max_element() < 1.0);
        for roughness in [0.0, 0.3, 1.0] {
            p.shininess = roughness;
            for normal in [glam::Vec3::X, glam::Vec3::Z, -glam::Vec3::Z] {
                let color = shade_velvet(base, normal, glam::Vec3::Z, &p);
                assert!(color.is_finite() && color.min_element() >= 0.0);
            }
        }
    }

    #[test]
    fn fuzz_is_packed_for_the_shader_and_never_adds_geometry() {
        let mut options = Material::Velvet.options();
        options.hairiness = 0.0;
        let smooth = Material::Velvet.with_options(options);
        options.hairiness = 1.0;
        let fuzzy = Material::Velvet.with_options(options);
        assert_eq!((smooth.pack_lighting() >> 22) & 63, 0);
        assert_eq!((fuzzy.pack_lighting() >> 22) & 63, 63);
        assert_eq!(smooth.pack_lighting() & 0x003f_ffff, fuzzy.pack_lighting() & 0x003f_ffff);
        let mut geom = crate::geometry::GeometryData::default();
        geom.spheres.push(crate::render::SphereInstance {
            center: [0.0; 3], radius: 0.2, color: 0xffff_ffff, mat: 0, pick: [0; 2],
        });
        geom.mesh.vertices = [[0.0, 0.0, 0.0], [0.5, 0.0, 0.0], [0.0, 0.5, 0.0]].map(|pos|
            crate::render::MeshVertex { pos, normal: [0.0, 0.0, 1.0], color: 0xffff_ffff, mat: 0 }).to_vec();
        geom.mesh.indices = vec![0, 1, 2];
        let positions: Vec<_> = geom.mesh.vertices.iter().map(|v| v.pos).collect();
        for material in [smooth, fuzzy, Material::Velvet] {
            crate::geometry::stamp_material(&mut geom, material);
            assert_eq!(geom.spheres.len(), 1);
            assert!(geom.cylinders.is_empty() && geom.lines.is_empty() && geom.points.is_empty());
            assert_eq!(geom.mesh.indices, [0, 1, 2]);
            assert_eq!(geom.mesh.vertices.iter().map(|v| v.pos).collect::<Vec<_>>(), positions);
        }
    }

    #[test]
    fn edited_velvet_preserves_shader_and_session_options() {
        let mut options = Material::Velvet.options();
        options.opacity = 0.5;
        options.shininess = 0.25;
        options.hairiness = 0.8;
        let material = Material::Velvet.with_options(options);
        let restored: Material = serde_json::from_str(&serde_json::to_string(&material).unwrap()).unwrap();
        assert_eq!(restored, material);
        assert_eq!(restored.preset(), Material::Velvet);
        assert!(restored.params().shading == Shading::Velvet);
        assert!(restored.is_transparent());
        assert_ne!(restored.pack_lighting(), Material::Velvet.pack_lighting());
        for other in Material::ALL {
            if other == Material::Velvet { continue; }
            assert_ne!(other.with_options(options).pack_lighting(), material.pack_lighting());
        }
    }

    #[test]
    fn emission_preserves_material_and_opacity_across_presets_and_sessions() {
        let mut options = Material::Glass.options();
        options.light.glow = 1.25;
        options.light.emission = 2.0;
        options.light.glow_color = [255, 0, 255];
        options.light.emission_color = [75, 120, 45];
        options.silhouette = Silhouette { custom_color: true, width: 3, color: [12, 72, 254] };
        let m = Material::Glass.with_options(options);
        assert_eq!(m.light_word(), (40 << 24) | (25 << 16) | (1 << 15) | (31 << 10) | 31);
        for preset in Material::ALL {
            let lit = preset.with_effects_from(m);
            assert_eq!(lit.light_word(), m.light_word());
            assert_eq!(lit.outline_word(), u32::from_le_bytes([12, 72, 254, 3]));
            assert_eq!(lit.preset(), preset);
            assert_eq!(lit.pack_lighting(), preset.pack_lighting());
            assert_eq!(lit.opacity_u8(), preset.opacity_u8());
            assert_eq!(serde_json::from_str::<Material>(&serde_json::to_string(&lit).unwrap()).unwrap(), lit);
        }
    }

    #[test]
    fn older_material_options_without_hairiness_stay_smooth() {
        let mut value = serde_json::to_value(Material::Velvet.options()).unwrap();
        value.as_object_mut().unwrap().remove("hairiness");
        let restored: MaterialOptions = serde_json::from_value(value).unwrap();
        assert_eq!(restored.hairiness, 0.0);
    }

    #[test]
    fn specialized_materials_round_trip_without_colliding_with_classic_words() {
        for material in [Material::FlatOutline, Material::MolecularNodes, Material::Velvet] {
            let restored: Material = serde_json::from_str(&serde_json::to_string(&material).unwrap()).unwrap();
            assert_eq!(material, restored);
            assert!(!material.is_transparent());
            assert!(Material::ALL.iter().all(|&other|
                other == material || other.pack_lighting() != material.pack_lighting()));
            assert_eq!(crate::script::command::parse_material(material.label()), Some(material));
        }
    }
}
