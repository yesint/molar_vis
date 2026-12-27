//! CPU geometry builders: turn a molecule's atom data (read directly from its
//! molar `System` via a bound all-selection) + a selection + representation into
//! GPU instance/vertex data. Bonds are split at their midpoint into two
//! half-bonds, each colored by its endpoint atom (VMD-style half-bond coloring).
//! Only selected atoms (and bonds whose endpoints are both selected) are emitted.

use molar::prelude::*;

use crate::color::{ColorMethod, ColorSpec, Colorizer};
use crate::material::Material;
use crate::render::{CylinderInstance, LineVertex, MeshVertex, SphereInstance};
use crate::secstruct::SsMap;

mod aromatic;
pub(crate) use aromatic::append_aromatic_circles;
mod cartoon;
pub(crate) use cartoon::Cache as CartoonCache;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use cartoon::Input as CartoonInput;
mod primitive_cache;
pub(crate) use primitive_cache::PrimitiveCache;
mod surface;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use surface::Input as SurfaceInput;

/// Shortest periodic-cell vector (nm) below which a box is treated as **absent** for
/// PBC-aware rendering. Cryo-EM / NMR PDB entries carry a placeholder
/// `CRYST1 1.000 1.000 1.000 90 90 90 P 1` (→ a 0.1 nm cell after molar's Å→nm scaling)
/// that means "no crystal cell", not a real periodic box. Such a cell is far smaller
/// than the bonds and the ~0.38 nm Cα spacing we render, so the minimum-image test wraps
/// *every* consecutive Cα and *every* covalent bond — shattering the cartoon into
/// per-residue confetti and collapsing lines/licorice into relocated stubs. No real
/// atomic periodic cell is anywhere near this small (the smallest are several nm), so the
/// floor rejects only placeholders and never a genuine crystal/MD box.
const MIN_USABLE_BOX_NM: f32 = 0.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RepKind {
    Vdw,
    Licorice,
    BallAndStick,
    Lines,
    Cartoon,
    Surface,
    /// Non-covalent interactions (H-bonds, hydrophobic) between this rep's selection
    /// and a chosen **partner** rep (possibly in another molecule). Drawn as dashed
    /// lines; built outside `build` (see `app::build::build_interactions`) because it
    /// reads two molecules.
    Interactions,
}

impl RepKind {
    pub fn default_color(self) -> ColorMethod {
        match self {
            Self::Cartoon => ColorMethod::SecStruct,
            _ => ColorMethod::Element,
        }
    }

    pub const ALL: [RepKind; 7] = [
        RepKind::Vdw,
        RepKind::Licorice,
        RepKind::BallAndStick,
        RepKind::Lines,
        RepKind::Cartoon,
        RepKind::Surface,
        RepKind::Interactions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            RepKind::Vdw => "VDW",
            RepKind::Licorice => "Licorice",
            RepKind::BallAndStick => "Balls+Sticks",
            RepKind::Lines => "Lines",
            RepKind::Cartoon => "Cartoon",
            RepKind::Surface => "Surface",
            RepKind::Interactions => "Interactions",
        }
    }

    /// Parse a rep name (used by the `MOLAR_VIS_DEBUG_REP` verification hook).
    pub fn from_name(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "vdw" => Some(RepKind::Vdw),
            "licorice" => Some(RepKind::Licorice),
            "ballstick" | "ball_and_stick" | "ball-and-stick" => Some(RepKind::BallAndStick),
            "lines" => Some(RepKind::Lines),
            "cartoon" => Some(RepKind::Cartoon),
            "surface" | "surf" | "sas" => Some(RepKind::Surface),
            "interactions" | "inter" => Some(RepKind::Interactions),
            _ => None,
        }
    }
}

/// Parameters for one style. Distances use nm (VMD's Å values / 10).
/// A representation remembers one set per visited style. The active variant
/// matches its `RepKind`. Use `for_kind` to restore factory defaults.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum RepParams {
    Vdw {
        /// VDW radius multiplier (1.0 = true van der Waals radii).
        scale: f32,
    },
    Licorice {
        /// Width of the color transition: 0 = sharp halves, 1 = full gradient.
        #[serde(default)]
        bond_color_blend: f32,
        /// Cylinder + cap radius.
        bond_radius: f32,
    },
    BallAndStick {
        /// Width of the color transition: 0 = sharp halves, 1 = full gradient.
        #[serde(default)]
        bond_color_blend: f32,
        /// VDW radius multiplier for the balls.
        sphere_scale: f32,
        /// Stick radius (waist radius with smooth joins enabled).
        bond_radius: f32,
        /// Spline blend length: 0 = straight bonds, 1 = broad tangent flares.
        #[serde(default, alias = "smooth_joins", deserialize_with = "deserialize_bond_smoothing")]
        bond_smoothing: f32,
    },
    Lines {
        /// Width of the color transition: 0 = sharp halves, 1 = full gradient.
        #[serde(default)]
        bond_color_blend: f32,
        /// Line width in pixels (screen-space, constant at any zoom — like VMD's
        /// line thickness).
        width: f32,
    },
    Cartoon {
        /// Spline intervals between consecutive backbone atoms at full detail.
        #[serde(default = "cartoon::default_subdivisions")]
        subdivisions: usize,
        #[serde(default)]
        adaptive_detail: bool,
        /// Coil/turn tube radius.
        coil_radius: f32,
        /// Helix/sheet ribbon half-width.
        ribbon_width: f32,
        /// Helix/sheet ribbon half-thickness.
        ribbon_thickness: f32,
        /// Height of raised edge ridges above the ribbon surface (nm). Zero disables them.
        #[serde(default, alias = "edge_ridges", alias = "bevel_edges",
            deserialize_with = "deserialize_bevel_height")]
        bevel_height: f32,
        /// Rounded windows between trace atoms in helices and sheets.
        #[serde(default)]
        cutouts: bool,
        /// Fill ribbon windows with a thin, smoothly recessed membrane.
        #[serde(default)]
        cutout_membrane: bool,
    },
    Surface {
        /// Probe radius added to each vdW radius (nm). 0 → vdW surface, 0.14 → SAS.
        probe: f32,
        /// Grid resolution level (0 = coarse/fast … 4 = fine/smooth).
        quality: u32,
        /// Distance-field blur passes before isosurfacing (0 = none, more = smoother).
        smoothing: u32,
    },
    Interactions {
        /// All per-type detection toggles + cutoffs + line width, edited in the
        /// Interactions **Settings** dialog (there are too many to fit inline).
        settings: crate::interactions::InteractionSettings,
    },
}

// Accept the earlier checkbox setting when loading saved sessions.
fn deserialize_bond_smoothing<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Smoothing { Value(f32), Enabled(bool) }
    Ok(match <Smoothing as serde::Deserialize>::deserialize(deserializer)? {
        Smoothing::Value(value) => value.clamp(0.0, 1.0),
        Smoothing::Enabled(enabled) => if enabled { 1.0 } else { 0.0 },
    })
}

fn deserialize_bevel_height<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Height { Height(f32), Enabled(bool) }
    Ok(match <Height as serde::Deserialize>::deserialize(deserializer)? {
        Height::Height(height) => height,
        Height::Enabled(true) => 0.0195,
        Height::Enabled(false) => 0.0,
    })
}

impl RepKind {
    /// Whether the rep draws a triangle mesh (Cartoon, Surface) instead of per-atom
    /// impostors. A mesh rep's atoms are not where its geometry is, so picking hits the
    /// mesh itself (`Representation::mesh_cache`).
    pub fn draws_mesh(self) -> bool {
        matches!(self, RepKind::Cartoon | RepKind::Surface)
    }
}

impl RepParams {
    /// Apply one scripting parameter to the current style.
    pub(crate) fn set_named(&mut self, name: &str, value: &serde_json::Value) -> Result<(), String> {
        let number = |valid: fn(f32) -> bool, range: &str| {
            value.as_f64().map(|n| n as f32)
                .filter(|&n| n.is_finite() && valid(n))
                .ok_or_else(|| format!("{name} must be a finite number {range}"))
        };
        let positive = || number(|n| n > 0.0, "greater than zero");
        let fraction = || number(|n| (0.0..=1.0).contains(&n), "between 0 and 1");
        let pixels = || number(|n| n >= 1.0, "of at least 1 pixel");
        let level = |max: u32| value.as_u64().filter(|&n| n <= u64::from(max))
            .map(|n| n as u32).ok_or_else(|| format!("{name} must be an integer between 0 and {max}"));
        let boolean = || value.as_bool().ok_or_else(|| format!("{name} must be a boolean"));
        let style = self.kind();
        match (self, name) {
            (Self::Vdw { scale }, "scale" | "vdw_scale") => *scale = positive()?,
            (Self::Licorice { bond_radius, .. } | Self::BallAndStick { bond_radius, .. }, "bond_radius") =>
                *bond_radius = positive()?,
            (Self::BallAndStick { sphere_scale, .. }, "sphere_scale") => *sphere_scale = positive()?,
            (Self::BallAndStick { bond_smoothing, .. }, "bond_smoothing") => *bond_smoothing = fraction()?,
            (Self::Lines { bond_color_blend, .. } | Self::Licorice { bond_color_blend, .. }
                | Self::BallAndStick { bond_color_blend, .. }, "bond_color_blend") => *bond_color_blend = fraction()?,
            (Self::Cartoon { subdivisions, .. }, "subdivisions" | "spline_subdivisions") => {
                *subdivisions = value.as_u64().filter(|n| (4..=24).contains(n))
                    .ok_or_else(|| format!("{name} must be an integer between 4 and 24"))? as usize;
            }
            (Self::Cartoon { adaptive_detail, .. }, "adaptive_detail") => *adaptive_detail = boolean()?,
            (Self::Cartoon { coil_radius, .. }, "coil_radius") => *coil_radius = positive()?,
            (Self::Cartoon { ribbon_width, .. }, "ribbon_width") => *ribbon_width = positive()?,
            (Self::Cartoon { ribbon_thickness, .. }, "ribbon_thickness") => *ribbon_thickness = positive()?,
            (Self::Cartoon { bevel_height, .. }, "bevel_height") =>
                *bevel_height = number(|n| n >= 0.0, "greater than or equal to zero")?,
            (Self::Cartoon { cutouts, .. }, "cutouts") => *cutouts = boolean()?,
            (Self::Cartoon { cutout_membrane, .. }, "cutout_membrane") => *cutout_membrane = boolean()?,
            (Self::Surface { probe, .. }, "probe") => *probe = number(|n| (0.0..=0.3).contains(&n), "between 0 and 0.3 nm")?,
            (Self::Surface { quality, .. }, "quality") => *quality = level(4)?,
            (Self::Surface { smoothing, .. }, "smoothing") => *smoothing = level(5)?,
            (Self::Lines { width, .. }, "width") => *width = pixels()?,
            (Self::Interactions { settings }, "width") => settings.line_width = pixels()?,
            (Self::Interactions { settings }, "glowing_path") => settings.glowing_path = boolean()?,
            (Self::Interactions { settings }, "animate_glowing_path") => settings.animate_glowing_path = boolean()?,
            _ => return Err(format!("{} has no geometry parameter '{name}'", style.label())),
        }
        Ok(())
    }

    pub(crate) fn has_glowing_path(&self) -> bool {
        matches!(self, Self::Interactions { settings } if settings.glowing_path)
    }

    pub(crate) fn has_animated_glowing_path(&self) -> bool {
        matches!(self, Self::Interactions { settings } if settings.glowing_path && settings.animate_glowing_path)
    }

    pub fn kind(self) -> RepKind {
        match self {
            Self::Vdw { .. } => RepKind::Vdw, Self::Licorice { .. } => RepKind::Licorice,
            Self::BallAndStick { .. } => RepKind::BallAndStick, Self::Lines { .. } => RepKind::Lines,
            Self::Cartoon { .. } => RepKind::Cartoon, Self::Surface { .. } => RepKind::Surface,
            Self::Interactions { .. } => RepKind::Interactions,
        }
    }

    /// Conservative extent around an atom for framing before geometry is built.
    /// Mesh caches can additionally supply their exact vertex bounds.
    pub(crate) fn visual_radius(&self, vdw: f32) -> f32 {
        match *self {
            Self::Vdw { scale } => vdw * scale,
            Self::Licorice { bond_radius, .. } => bond_radius,
            Self::BallAndStick { sphere_scale, bond_radius, bond_smoothing, .. } => {
                let ball = vdw * sphere_scale;
                let strand = bond_radius * MULTI_SIZE_SCALE;
                ball.max(bond_radius).max(strand + BALLSTICK_STRAND_GAP)
                    + bond_smoothing.clamp(0.0, 1.0) * ball / 3.0
            }
            Self::Lines { .. } => LINES_CROSS_HALF_LEN,
            Self::Cartoon { coil_radius, ribbon_width, ribbon_thickness, bevel_height, .. } =>
                coil_radius.max(ribbon_width.hypot(ribbon_thickness + bevel_height)),
            Self::Surface { probe, .. } => vdw + probe,
            Self::Interactions { .. } => 0.0,
        }.max(0.0)
    }

    pub fn for_kind(kind: RepKind) -> Self {
        match kind {
            RepKind::Vdw => RepParams::Vdw { scale: 1.0 },
            RepKind::Licorice => RepParams::Licorice { bond_radius: 0.03, bond_color_blend: 0.0 },
            RepKind::BallAndStick => RepParams::BallAndStick {
                sphere_scale: 0.25,
                bond_radius: 0.015,
                bond_smoothing: 0.0,
                bond_color_blend: 0.0,
            },
            RepKind::Lines => RepParams::Lines { width: 1.0, bond_color_blend: 0.0 },
            RepKind::Cartoon => RepParams::Cartoon {
                subdivisions: cartoon::default_subdivisions(),
                adaptive_detail: false,
                coil_radius: 0.03,
                ribbon_width: 0.15,
                ribbon_thickness: 0.03,
                bevel_height: 0.0,
                cutouts: false,
                cutout_membrane: false,
            },
            RepKind::Surface => RepParams::Surface {
                probe: 0.14,
                quality: 2,
                // Off by default: the Laplacian mesh pass smooths the normals, so
                // the distance-field blur is now opt-in (extra geometric smoothing).
                smoothing: 0,
            },
            RepKind::Interactions => RepParams::Interactions {
                settings: crate::interactions::InteractionSettings::default(),
            },
        }
    }
}

#[derive(Default)]
pub struct GeometryData {
    pub spheres: Vec<SphereInstance>,
    pub cylinders: Vec<CylinderInstance>,
    pub lines: Vec<LineVertex>,
    pub points: Vec<crate::render::PointInstance>,
    pub mesh: MeshData,
}

/// Borrow CPU geometry without copying the existing mesh cache.
pub(crate) struct GeometryRef<'a> {
    pub spheres: &'a [SphereInstance],
    pub cylinders: &'a [CylinderInstance],
    pub lines: &'a [LineVertex],
    pub points: &'a [crate::render::PointInstance],
    pub mesh: &'a MeshData,
}

impl GeometryData {
    pub(crate) fn as_ref(&self) -> GeometryRef<'_> {
        GeometryRef { spheres: &self.spheres, cylinders: &self.cylinders, lines: &self.lines, points: &self.points, mesh: &self.mesh }
    }

    /// Concatenate another geometry into this one (mesh indices are offset by the
    /// current vertex count). Used to merge several reps' geometry into a single
    /// buffer set — e.g. the active-selection glow, built per rep but drawn as one.
    pub fn append(&mut self, mut other: GeometryData) {
        let base = self.mesh.vertices.len() as u32;
        self.spheres.append(&mut other.spheres);
        self.cylinders.append(&mut other.cylinders);
        self.lines.append(&mut other.lines);
        self.points.append(&mut other.points);
        self.mesh.vertices.append(&mut other.mesh.vertices);
        self.mesh.vert_res.append(&mut other.mesh.vert_res);
        self.mesh.vert_atom.append(&mut other.mesh.vert_atom);
        self.mesh
            .indices
            .extend(other.mesh.indices.iter().map(|i| i + base));
    }
}

/// An indexed triangle mesh (the Cartoon and Surface representations).
#[derive(Default, Clone)]
pub struct MeshData {
    pub vertices: Vec<MeshVertex>,
    pub indices: Vec<u32>,
    /// Per-vertex source residue index (`resindex`), parallel to `vertices`. Only
    /// the Cartoon builder fills this (for selecting the sub-ribbon of given
    /// residues when building the selection glow); empty for other meshes. Not
    /// uploaded to the GPU.
    pub vert_res: Vec<u32>,
    /// Per-vertex **source atom** (global atom index in the molecule's `System`),
    /// parallel to `vertices`: the atom the builder made this part of the mesh from —
    /// for Cartoon the trace atom (spline control point) of the vertex's residue, for
    /// Surface the nearest atom. `u32::MAX` = no atom. This is what picking resolves a
    /// hit on the mesh to, and its distinct values are the atoms the mesh is drawn
    /// from (see `scene::MeshCache`). Not uploaded to the GPU for drawing.
    pub vert_atom: Vec<u32>,
}

/// "No source atom" in [`MeshData::vert_atom`].
pub const NO_ATOM: u32 = u32::MAX;

/// Whether a representation needs secondary structure (for the Cartoon shape or
/// the SecStruct color scheme). The caller computes/caches the [`SsMap`] and
/// passes it to [`build`].
pub fn needs_ss(params: &RepParams, color: ColorMethod) -> bool {
    matches!(params, RepParams::Cartoon { .. }) || color.needs_ss()
}

/// Build GPU geometry for one representation from a `bound` selection (which may
/// be a [`molar::SelBoundParts`] reading coordinates from a trajectory frame held
/// apart from the topology — nothing is copied). `n_atoms` is the molecule's atom
/// count (for the per-atom bond lookup); `ss` is the precomputed secondary
/// structure (required for Cartoon / SecStruct color, else `None`). Spheres come
/// from the selected atoms; bonds are emitted only where both endpoints are selected.
pub fn build(
    bound: &(impl ParticleIterProvider + PosProvider + AtomProvider + BoxProvider),
    n_atoms: usize,
    bonds: &[Bond],
    params: &RepParams,
    color: ColorSpec,
    material: Material,
    ss: Option<&SsMap>,
    dashed_pbc: bool,
) -> GeometryData {
    build_with_reference(bound, n_atoms, bonds, params, color, material, ss, dashed_pbc, None)
}

pub(crate) fn build_with_reference(
    bound: &(impl ParticleIterProvider + PosProvider + AtomProvider + BoxProvider),
    n_atoms: usize,
    bonds: &[Bond],
    params: &RepParams,
    color: ColorSpec,
    material: Material,
    ss: Option<&SsMap>,
    dashed_pbc: bool,
    reference: Option<&State>,
) -> GeometryData {
    let _timing = crate::performance::span("geometry-full-build");
    let reference_lengths = reference.map(|state| bond_lengths(state, bonds));
    let colorizer = Colorizer::new(color, bound, n_atoms, ss);
    // The periodic box lets bond rendering use the minimum image, so a bond crossing
    // a box face is drawn as two dashed half-bond stubs (one from each atom toward its
    // partner's nearest image) instead of a long line across the box, and a cartoon
    // ribbon is split at the boundary. Only consult it when the dashed-PBC setting is
    // on — otherwise bonds draw as plain solid half-bonds (the cheap path). A degenerate
    // placeholder box (a cryo-EM `CRYST1 1 1 1` dummy) is ignored (see MIN_USABLE_BOX_NM):
    // wrapping against it corrupts every rep — most visibly the cartoon (per-residue
    // confetti) — so it must be treated as "no box".
    let pbox = if dashed_pbc {
        bound.get_box().filter(|b| {
            let e = b.get_box_extents();
            e.x.min(e.y).min(e.z) >= MIN_USABLE_BOX_NM
        })
    } else {
        None
    };
    let mut data = match *params {
        RepParams::Vdw { scale } => GeometryData {
            spheres: spheres(bound, &colorizer, |a| a.vdw() * scale),
            ..Default::default()
        },
        RepParams::Licorice { bond_radius, bond_color_blend } => {
            let lut = selected_lut(bound, &colorizer, n_atoms);
            // Bonds are drawn as capsules (rounded atom ends), which round every bonded
            // atom; only bondless atoms (ions, lone atoms) still need a ball.
            let bonded = bonded_mask(bonds, &lut);
            GeometryData {
                spheres: spheres_where(bound, &colorizer, |_| bond_radius, |i| !bonded[i]),
                cylinders: cylinders(&lut, bonds, bond_radius, pbox, None, 0.0, bond_color_blend, true, reference_lengths.as_deref()),
                ..Default::default()
            }
        }
        RepParams::BallAndStick { sphere_scale, bond_radius, bond_smoothing, bond_color_blend } => {
            let lut = selected_lut(bound, &colorizer, n_atoms);
            let radii = (bond_smoothing > 0.0).then(|| {
                let mut radii = vec![0.0; n_atoms];
                for particle in bound.iter_particle() {
                    radii[particle.id] = particle.atom.vdw() * sphere_scale;
                }
                radii
            });
            GeometryData {
                spheres: spheres(bound, &colorizer, |a| a.vdw() * sphere_scale),
                cylinders: cylinders(&lut, bonds, bond_radius, pbox, radii.as_deref(), bond_smoothing, bond_color_blend, false, reference_lengths.as_deref()),
                ..Default::default()
            }
        }
        RepParams::Lines { width, bond_color_blend } => {
            let lut = selected_lut(bound, &colorizer, n_atoms);
            let mut lines = lines(&lut, bonds, width, pbox, bond_color_blend, reference_lengths.as_deref());
            // Lines only draws bonds, so a selected atom with no drawn bond (an ion,
            // a lone water, …) would otherwise be invisible. VMD marks such atoms
            // with a tiny cross — emit one per bondless atom, at the same width.
            lines.extend(isolated_crosses(bound, &colorizer, &lut, bonds, width));
            GeometryData {
                lines,
                ..Default::default()
            }
        }
        RepParams::Cartoon { .. } => GeometryData {
            mesh: cartoon::build(bound, &colorizer, ss.expect("ss computed for cartoon"), params, pbox),
            ..Default::default()
        },
        RepParams::Surface { probe, quality, smoothing } => GeometryData {
            mesh: surface::build(bound, &colorizer, probe, quality, smoothing),
            ..Default::default()
        },
        // Interactions read two molecules, so they're built outside `build` (see
        // `app::build::build_interactions`); this path is never taken for them.
        RepParams::Interactions { .. } => GeometryData::default(),
    };

    stamp_material(&mut data, material);
    data
}

pub(crate) fn stamp_material(data: &mut GeometryData, material: Material) {
    // Stamp the material onto every element: the packed lighting coefficients
    // (`mat`) drive the lit shaders (spheres/cylinders/mesh), and the opacity rides
    // in the color's alpha channel (read by all shaders; the renderer draws
    // transparent reps in a second, depth-write-off, blended pass). Lines are
    // unlit, so they carry opacity only.
    let lighting = material.pack_lighting();
    let a = material.opacity_u8();
    let with_opacity = |c: u32| (c & 0x00ff_ffff) | ((a as u32) << 24);
    for s in &mut data.spheres {
        s.color = with_opacity(s.color);
        s.mat = lighting;
    }
    for c in &mut data.cylinders {
        c.color = with_opacity(c.color);
        c.color1 = with_opacity(c.color1);
        c.mat = lighting;
    }
    for l in &mut data.lines {
        l.color = with_opacity(l.color);
    }
    for v in &mut data.mesh.vertices {
        // Multiply (not overwrite) the alpha so a per-vertex fade set by the
        // builder survives — the Cartoon ribbon fades its alpha to 0 at a PBC
        // break (a bond/ribbon crossing the box face); see `cartoon.rs`.
        let va = (v.color >> 24) & 0xff;
        let blended = (va * a as u32) / 255;
        v.color = (v.color & 0x00ff_ffff) | (blended << 24);
        v.mat = lighting;
    }
}

/// Fixed line colors per interaction type (Discovery-Studio style): the type, not the
/// rep's color scheme, picks the color.
pub fn interaction_color(kind: crate::interactions::InteractionKind) -> [u8; 4] {
    use crate::interactions::InteractionKind as K;
    match kind {
        K::HBond => [70, 200, 90, 255],       // green
        K::Hydrophobic => [150, 150, 150, 255], // grey
        K::SaltBridge => [235, 170, 40, 255],  // orange
        K::PiStacking => [175, 110, 225, 255], // purple
        K::PiCation => [235, 120, 175, 255],   // magenta
        K::Halogen => [60, 200, 200, 255],     // teal
    }
}

/// Dashed line vertices (line-list pairs) for a set of detected interactions, colored
/// by kind. Reuses the same dash cadence as PBC half-bonds via [`dashes`].
pub fn interaction_lines(
    interactions: &[crate::interactions::Interaction],
    settings: &crate::interactions::InteractionSettings,
) -> Vec<LineVertex> {
    if settings.glowing_path { return Vec::new(); }
    let mut out = Vec::new();
    for it in interactions {
        let color = crate::color::pack_rgba8(settings.color(it.kind));
        for (s, e) in dashes(it.a.to_array(), it.b.to_array()) {
            out.push(LineVertex { pos: s, color, width: settings.line_width, offset_px: 0.0, cap: 0.0 });
            out.push(LineVertex { pos: e, color, width: settings.line_width, offset_px: 0.0, cap: 0.0 });
        }
    }
    out
}

/// Shared live/capture/trace builder, preserving each interaction type’s color.
pub fn interaction_geometry(
    interactions: &[crate::interactions::Interaction],
    settings: &crate::interactions::InteractionSettings,
) -> GeometryData {
    let mut data = GeometryData {
        lines: interaction_lines(interactions, settings),
        ..Default::default()
    };
    if !settings.glowing_path { return data; }
    for it in interactions {
        let delta = it.b - it.a;
        let length = delta.length();
        if !length.is_finite() || length < 1e-5 { continue; }
        let axis = delta / length;
        let rgba = settings.color(it.kind);
        let mut path_material = crate::material::glowing_path_word(axis, length);
        if settings.animate_glowing_path {
            path_material |= crate::material::GLOWING_PATH_ANIMATION_BIT;
        }
        let (axis, length) = crate::material::glowing_path_frame(path_material);
        let u = axis.any_orthonormal_vector();
        let v = axis.cross(u);
        let center = (it.a + it.b) * 0.5;
        let color = crate::color::pack_rgba8([rgba[0], rgba[1], rgba[2], (rgba[3] as f32 * 0.9) as u8]);
        // One convex capsule bounds the analytic glow. Its boundary lies outside
        // the nonzero emission, so neither a silhouette nor a cap join can show.
        const SIDES: usize = 32;
        const CAP_STEPS: usize = 8;
        let tube_radius = 0.04 * settings.line_width.clamp(1.0, 20.0) / 3.0;
        let amplitude = (length * 0.03).min(0.009);
        let bound_radius = tube_radius + amplitude + 0.01;
        let base = data.mesh.vertices.len() as u32;
        let mut rings = Vec::new();
        for j in 0..=CAP_STEPS {
            let angle = std::f32::consts::FRAC_PI_2 * j as f32 / CAP_STEPS as f32;
            rings.push((-length * 0.5 - bound_radius * angle.cos(), bound_radius * angle.sin()));
        }
        for j in 0..=CAP_STEPS {
            let angle = std::f32::consts::FRAC_PI_2 * j as f32 / CAP_STEPS as f32;
            rings.push((length * 0.5 + bound_radius * angle.sin(), bound_radius * angle.cos()));
        }
        for &(along, radius) in &rings {
            for k in 0..SIDES {
                let angle = std::f32::consts::TAU * k as f32 / SIDES as f32;
                let radial = u * angle.cos() + v * angle.sin();
                data.mesh.vertices.push(MeshVertex {
                    pos: (center + axis * along + radial * radius).to_array(),
                    normal: center.to_array(), // analytic path center, not a lighting normal
                    color, mat: path_material,
                });
            }
        }
        for j in 0..rings.len() - 1 {
            for k in 0..SIDES {
                let a = base + (j * SIDES + k) as u32;
                let b = base + (j * SIDES + (k + 1) % SIDES) as u32;
                let c = a + SIDES as u32;
                let d = b + SIDES as u32;
                data.mesh.indices.extend_from_slice(&[a, b, c, b, d, c]);
            }
        }
    }
    data
}

/// The 12 edges of the periodic box as a neutral gray line list.
pub fn box_wireframe(pbox: &PeriodicBox) -> Vec<LineVertex> {
    let m = pbox.get_matrix();
    // Columns of the box matrix are the three lattice vectors a, b, c.
    let a = [m[(0, 0)], m[(1, 0)], m[(2, 0)]];
    let b = [m[(0, 1)], m[(1, 1)], m[(2, 1)]];
    let c = [m[(0, 2)], m[(1, 2)], m[(2, 2)]];
    let corner = |i: f32, j: f32, k: f32| {
        [
            i * a[0] + j * b[0] + k * c[0],
            i * a[1] + j * b[1] + k * c[1],
            i * a[2] + j * b[2] + k * c[2],
        ]
    };
    let color = crate::color::pack_rgba8([170, 170, 170, 255]);
    // 12 edges as corner (i,j,k) pairs: bottom face, top face, then verticals.
    const EDGES: [((f32, f32, f32), (f32, f32, f32)); 12] = [
        ((0., 0., 0.), (1., 0., 0.)),
        ((1., 0., 0.), (1., 1., 0.)),
        ((1., 1., 0.), (0., 1., 0.)),
        ((0., 1., 0.), (0., 0., 0.)),
        ((0., 0., 1.), (1., 0., 1.)),
        ((1., 0., 1.), (1., 1., 1.)),
        ((1., 1., 1.), (0., 1., 1.)),
        ((0., 1., 1.), (0., 0., 1.)),
        ((0., 0., 0.), (0., 0., 1.)),
        ((1., 0., 0.), (1., 0., 1.)),
        ((1., 1., 0.), (1., 1., 1.)),
        ((0., 1., 0.), (0., 1., 1.)),
    ];
    let mut v = Vec::with_capacity(24);
    for ((i0, j0, k0), (i1, j1, k1)) in EDGES {
        v.push(LineVertex { pos: corner(i0, j0, k0), color, width: 1.0, offset_px: 0.0, cap: 0.0 });
        v.push(LineVertex { pos: corner(i1, j1, k1), color, width: 1.0, offset_px: 0.0, cap: 0.0 });
    }
    v
}

/// Half-length (nm) of each arm of the tiny "+" cross drawn for a Lines isolated
/// atom — much lighter than the old sphere dot. (Hover/lasso still treat such an
/// atom with the small Ball-and-Stick sphere radius; see `pick`.)
const LINES_CROSS_HALF_LEN: f32 = 0.025;

/// Tiny "+" crosses for selected atoms that take part in **no drawn bond** (a bond
/// with both endpoints selected). The Lines representation renders only bonds, so
/// without these an isolated atom (ion, lone water, …) would be invisible; VMD
/// marks the same atoms with a small cross. Each cross is three short segments
/// along the x/y/z axes through the atom, drawn at the rep's line `width` and the
/// atom's color. Bonded atoms are already marked by their meeting line segments,
/// so they get no cross.
fn isolated_crosses(
    bound: &impl ParticleIterProvider,
    colorizer: &Colorizer,
    lut: &[Option<([f32; 3], u32)>],
    bonds: &[Bond],
    width: f32,
) -> Vec<LineVertex> {
    // `lut[i].is_some()` == atom i is selected; mark every selected endpoint of a
    // drawn bond as bonded.
    let mut bonded = vec![false; lut.len()];
    for bond in bonds {
        let [a, b] = bond.pair();
        if lut[a].is_some() && lut[b].is_some() {
            bonded[a] = true;
            bonded[b] = true;
        }
    }
    let h = LINES_CROSS_HALF_LEN;
    let mut v = Vec::new();
    for p in bound.iter_particle() {
        if bonded[p.id] {
            continue;
        }
        let c = [p.pos.x, p.pos.y, p.pos.z];
        let color = colorizer.color(p.atom, p.id);
        // One short segment per axis (a 3-D "+" that reads as a cross from any view).
        for axis in 0..3 {
            let (mut lo, mut hi) = (c, c);
            lo[axis] -= h;
            hi[axis] += h;
            v.push(LineVertex { pos: lo, color, width, offset_px: 0.0, cap: 0.0 });
            v.push(LineVertex { pos: hi, color, width, offset_px: 0.0, cap: 0.0 });
        }
    }
    v
}

fn spheres(
    bound: &impl ParticleIterProvider,
    colorizer: &Colorizer,
    radius: impl Fn(AtomRef) -> f32,
) -> Vec<SphereInstance> {
    spheres_where(bound, colorizer, radius, |_| true)
}

/// Like [`spheres`] but only for atoms whose global index passes `keep`. Licorice
/// uses this to draw a ball **only for bondless atoms** — bonded atoms are rounded by
/// the capsule bond caps, so a separate atom sphere there would poke out and re-create
/// the dark "crescent" seam at end-on views.
fn spheres_where(
    bound: &impl ParticleIterProvider,
    colorizer: &Colorizer,
    radius: impl Fn(AtomRef) -> f32,
    keep: impl Fn(usize) -> bool,
) -> Vec<SphereInstance> {
    bound
        .iter_particle()
        .filter(|p| keep(p.id))
        .map(|p| SphereInstance {
            center: [p.pos.x, p.pos.y, p.pos.z],
            radius: radius(p.atom),
            color: colorizer.color(p.atom, p.id),
            mat: 0,
            pick: [0, 0],
        })
        .collect()
}

/// Which selected atoms have at least one bond (endpoints both in the LUT). Licorice
/// draws balls only for atoms **without** any bond.
fn bonded_mask(bonds: &[Bond], lut: &[Option<([f32; 3], u32)>]) -> Vec<bool> {
    let mut bonded = vec![false; lut.len()];
    for bond in bonds {
        let [a, b] = bond.pair();
        if a < lut.len() && b < lut.len() && lut[a].is_some() && lut[b].is_some() {
            bonded[a] = true;
            bonded[b] = true;
        }
    }
    bonded
}

/// Per-atom (position, color) lookup keyed by global atom index, populated only
/// for the selected atoms. `None` doubles as the "not selected" test for bonds.
fn selected_lut(
    bound: &impl ParticleIterProvider,
    colorizer: &Colorizer,
    n_atoms: usize,
) -> Vec<Option<([f32; 3], u32)>> {
    let mut lut = vec![None; n_atoms];
    for p in bound.iter_particle() {
        lut[p.id] = Some(([p.pos.x, p.pos.y, p.pos.z], colorizer.color(p.atom, p.id)));
    }
    lut
}

fn midpoint(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5, (a[2] + b[2]) * 0.5]
}

/// Dash geometry (nm): a wrapping half-bond stub is split into short solid pieces
/// with gaps so it reads as dashed.
pub(crate) const DASH_LEN: f32 = 0.02;
pub(crate) const DASH_GAP: f32 = 0.015;

/// Multi-order bond rendering. A bond with order ≥ 2 is drawn as several parallel
/// strands offset sideways in the **screen plane** (the offset direction is computed
/// per-frame in the shader from the camera — see `cylinder.wgsl`/`line.wgsl`), so the
/// cluster reads as one bond and stays legible from any angle. Each strand uses a
/// reduced size so the bundle has roughly the visual weight of a single bond.
///
/// Strand radius/width = single × this factor when order ≥ 2 (single bonds keep the
/// full size).
const MULTI_SIZE_SCALE: f32 = 0.5;

/// Fixed Ball-and-Stick lane spacing (nm), matching its default-radius spacing.
/// The bond-radius slider changes tube thickness without moving the strand axes.
/// Double bonds use slots −1/+1; triple bonds use −1/0/+1.
const BALLSTICK_STRAND_GAP: f32 = 0.015 * MULTI_SIZE_SCALE * 2.3;

/// Line strand gap in **pixels** (the line shader works in screen-px). Slots −1/+1 →
/// the two lines are `2·gap` px apart; tuned to read as a clear double/triple.
const LINE_STRAND_GAP_PX: f32 = 2.5;

/// The slot multipliers (which screen-offset lane each strand rides) for a bond of a
/// given chemical order, paired with whether that strand is **dashed**. Slot 0 = the
/// single-bond center. Aromatic = one solid + one dashed parallel strand (the classic
/// look). Returns a single centered solid strand for Single/Unspecified.
fn strand_slots(order: BondOrder) -> &'static [(f32, bool)] {
    match order {
        BondOrder::Double => &[(-1.0, false), (1.0, false)],
        BondOrder::Triple => &[(-1.0, false), (0.0, false), (1.0, false)],
        // Aromatic: a single solid bond — the aromatic character is shown by the ring
        // circle drawn inside the ring (the classic depiction), not solid+dashed.
        // Single / Unspecified: one centered solid strand (full size).
        _ => &[(0.0, false)],
    }
}

pub(crate) fn bond_lengths(state: &State, bonds: &[Bond]) -> Vec<f32> {
    bonds.iter().map(|bond| {
        let a = &state.coords[bond.i1];
        let b = &state.coords[bond.i2];
        let image = state.pbox.as_ref().filter(|b| {
            let e = b.get_box_extents();
            e.x.min(e.y).min(e.z) >= MIN_USABLE_BOX_NM
        }).map_or(*b, |pbox| pbox.closest_image(b, a));
        (image - a).norm()
    }).collect()
}

/// Periodic bonds use dashed stubs directed toward the partner's nearest image.
/// Each stub is at most half the reference bond length, independent of box size
/// or separation in a trajectory frame. Stretched links also use short stubs,
/// even when the nearest image is unchanged. Normal bonds split at the midpoint.
fn half_bond_ends(
    pa: [f32; 3],
    pb: [f32; 3],
    pbox: Option<&PeriodicBox>,
    wrap_thresh2: f32,
    reference_length: Option<f32>,
) -> ([f32; 3], [f32; 3], bool) {
    if let Some(b) = pbox {
        // A link can become implausibly long before crossing half the box.
        // This occurs when a guessed contact separates during a trajectory.
        // Keep ordinary bond fluctuations solid, but do not draw links longer
        // than twice their reference length through the system.
        let stretch_limit2 = reference_length.map_or(f32::INFINITY, |length| {
            (2.0 * length.max(1e-6)).powi(2)
        });
        let (rx, ry, rz) = (pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]);
        let raw_length2 = rx * rx + ry * ry + rz * rz;
        if raw_length2 > wrap_thresh2.min(stretch_limit2) {
            let pa_p = Pos::new(pa[0], pa[1], pa[2]);
            let pb_p = Pos::new(pb[0], pb[1], pb[2]);
            // `closest_image(point, target)` = the image of `point` nearest `target`.
            let b_img = b.closest_image(&pb_p, &pa_p); // image of b nearest a
            // Split both image-crossing and stretched links into bounded stubs.
            let (dx, dy, dz) = (b_img.x - pb[0], b_img.y - pb[1], b_img.z - pb[2]);
            let image_changed = dx * dx + dy * dy + dz * dz > 1e-8;
            if image_changed || raw_length2 > stretch_limit2 {
                // A stretched link whose nearest image did not change must
                // indicate the outside connection, not point into the box
                // along the spurious long segment between the displayed atoms.
                let delta = if image_changed { b_img - pa_p } else { pa_p - pb_p };
                let length = delta.norm();
                let half = 0.5 * reference_length.unwrap_or(length).min(length);
                let direction = if length > 1e-8 { delta / length } else { delta };
                let a_end = pa_p + direction * half;
                let b_end = pb_p - direction * half;
                let a_end = [a_end.x, a_end.y, a_end.z];
                let b_end = [b_end.x, b_end.y, b_end.z];
                return (a_end, b_end, true);
            }
        }
    }
    (midpoint(pa, pb), midpoint(pa, pb), false)
}

/// Squared half-box threshold for [`half_bond_ends`]: a bond whose raw separation
/// stays within `½·(shortest lattice vector)` cannot wrap (minimum image == raw),
/// so it skips the `closest_image` work. Computed once per build.
fn wrap_thresh2(b: &PeriodicBox) -> f32 {
    let m = b.get_matrix();
    let len = |j: usize| (m[(0, j)].powi(2) + m[(1, j)].powi(2) + m[(2, j)].powi(2)).sqrt();
    let l_min = len(0).min(len(1)).min(len(2));
    let half = 0.5 * l_min;
    half * half
}

/// Split `p0 → p1` into dash segments (`DASH_LEN` on, `DASH_GAP` off). Always
/// emits at least one segment.
pub(crate) fn dashes(p0: [f32; 3], p1: [f32; 3]) -> Vec<([f32; 3], [f32; 3])> {
    let d = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if len < 1e-6 {
        return Vec::new();
    }
    let dir = [d[0] / len, d[1] / len, d[2] / len];
    let at = |t: f32| [p0[0] + dir[0] * t, p0[1] + dir[1] * t, p0[2] + dir[2] * t];
    let period = DASH_LEN + DASH_GAP;
    let mut out = Vec::new();
    let mut t = 0.0;
    while t < len {
        out.push((at(t), at((t + DASH_LEN).min(len))));
        t += period;
    }
    if out.is_empty() {
        out.push((p0, p1));
    }
    out
}

fn cylinders(
    lut: &[Option<([f32; 3], u32)>],
    bonds: &[Bond],
    radius: f32,
    pbox: Option<&PeriodicBox>,
    sphere_radii: Option<&[f32]>,
    smoothing: f32,
    color_blend: f32,
    touching_strands: bool,
    reference_lengths: Option<&[f32]>,
) -> Vec<CylinderInstance> {
    let wrap2 = pbox.map_or(f32::INFINITY, wrap_thresh2);
    let mut v = Vec::new();
    // Emit one strand at a screen-offset lane. `offset = [slot, gap_nm]`; the shader
    // shifts by `slot*gap` along the screen-plane perpendicular (`[0,0]` = no shift).
    // A normal strand is a single **two-tone capsule** `pa → pb` (the shader colors the
    // pa half `color`, the pb half `color1`, and rounds both ends). A PBC-wrapping bond
    // is instead two single-color dashed stubs.
    let mut push = |p0, p1, color, color1, rad: f32, offset: [f32; 2], dashed: bool, profile: [f32; 4]| {
        if dashed {
            for (s, e) in dashes(p0, p1) {
                v.push(CylinderInstance { p0: s, radius: rad, p1: e, color, color1, mat: 0, offset, profile, smoothing, color_blend: color_blend.clamp(0.0, 1.0) });
            }
        } else {
            v.push(CylinderInstance { p0, radius: rad, p1, color, color1, mat: 0, offset, profile, smoothing, color_blend: color_blend.clamp(0.0, 1.0) });
        }
    };
    for (index, bond) in bonds.iter().enumerate() {
        let [a, b] = bond.pair();
        if let (Some((pa, ca)), Some((pb, cb))) = (lut[a], lut[b]) {
            let (a_end, b_end, wrapped) = half_bond_ends(pa, pb, pbox, wrap2, reference_lengths.map(|lengths| lengths[index]));
            // A bond that wraps a periodic box face is drawn as two single-color dashed
            // stubs (half the reference length toward the nearest image). A normal bond is one
            // two-tone capsule per chemical-order strand.
            if wrapped {
                push(pa, a_end, ca, ca, radius, [0.0, 0.0], true, [0.0; 4]);
                push(pb, b_end, cb, cb, radius, [0.0, 0.0], true, [0.0; 4]);
                continue;
            }
            let slots = strand_slots(bond.order);
            let multi = slots.len() > 1;
            let rad = if multi {
                if touching_strands { radius / slots.len() as f32 }
                else { radius * MULTI_SIZE_SCALE }
            } else {
                radius
            };
            let gap = if multi {
                if touching_strands { rad * (slots.len() - 1) as f32 }
                else { BALLSTICK_STRAND_GAP }
            } else { 0.0 };
            for &(slot, dash) in slots {
                let profile = sphere_radii.filter(|_| !dash).map_or([0.0; 4], |radii| {
                    let length = glam::Vec3::from_array(pa).distance(glam::Vec3::from_array(pb));
                    crate::render::bond_profile::tangent_joins(
                        length, radii[a], radii[b], rad, smoothing, (slot * gap).abs(),
                    )
                });
                push(pa, pb, ca, cb, rad, [slot, gap], dash, profile);
            }
        }
    }
    v
}

fn lines(
    lut: &[Option<([f32; 3], u32)>],
    bonds: &[Bond],
    width: f32,
    pbox: Option<&PeriodicBox>,
    color_blend: f32,
    reference_lengths: Option<&[f32]>,
) -> Vec<LineVertex> {
    let wrap2 = pbox.map_or(f32::INFINITY, wrap_thresh2);
    let mut v = Vec::new();
    // Emit one half-bond segment (solid or PBC-dashed) at a screen-px offset lane.
    // `offset_px` shifts the line sideways along the segment's screen perpendicular
    // (computed per-frame in the shader). `0.0` = the single-bond center.
    let mut push = |p0: [f32; 3], p1: [f32; 3], color, color1, offset_px: f32, dashed: bool, caps: [f32; 2]| {
        // The raster shader cuts gaps in one segment, avoiding hundreds of
        // CPU dash vertices for stretched periodic bonds during playback.
        let width = if dashed { -width.abs() } else { width };
        v.push(LineVertex { pos: p0, color, width, offset_px, cap: caps[0] });
        v.push(LineVertex { pos: p1, color: color1, width, offset_px, cap: caps[1] });
    };
    for (index, bond) in bonds.iter().enumerate() {
        let [a, b] = bond.pair();
        if let (Some((pa, ca)), Some((pb, cb))) = (lut[a], lut[b]) {
            let (a_end, b_end, wrapped) = half_bond_ends(pa, pb, pbox, wrap2, reference_lengths.map(|lengths| lengths[index]));
            // PBC-wrapping bond → the single dashed PBC half-bonds (the rare PBC +
            // multi-order combo falls back to one strand). Otherwise split by order.
            if wrapped {
                push(pa, a_end, ca, ca, 0.0, true, [0.0; 2]);
                push(pb, b_end, cb, cb, 0.0, true, [0.0; 2]);
                continue;
            }
            for &(slot, dash) in strand_slots(bond.order) {
                let off = slot * LINE_STRAND_GAP_PX;
                let blend = color_blend.clamp(0.0, 1.0);
                if blend <= 0.0 {
                    // Keep the same direction for both halves so their screen offsets agree.
                    push(pa, a_end, ca, ca, off, dash, [1.0, 0.0]);
                    push(b_end, pb, cb, cb, off, dash, [0.0, 1.0]);
                } else {
                    let a = glam::Vec3::from_array(pa);
                    let b = glam::Vec3::from_array(pb);
                    let lo = a.lerp(b, (1.0 - blend) * 0.5).to_array();
                    let hi = a.lerp(b, (1.0 + blend) * 0.5).to_array();
                    if blend < 1.0 {
                        push(pa, lo, ca, ca, off, dash, [1.0, 0.0]);
                    }
                    push(lo, hi, ca, cb, off, dash, [if blend == 1.0 { 1.0 } else { 0.0 }; 2]);
                    if blend < 1.0 {
                        push(hi, pb, cb, cb, off, dash, [0.0, 1.0]);
                    }
                }
            }
        }
    }
    v
}

#[cfg(test)]
mod material_tests {
    use super::*;

    #[test]
    fn material_opacity_applies_to_both_bond_halves() {
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"
        ))).unwrap();
        let mut scene = crate::scene::Scene::default();
        scene.add(raw, &crate::settings::RepDefaults::default());
        let mol = &scene.molecules[0];
        let sel = mol.data.select_all();
        let bound = mol.data.bind_with_state(&sel, mol.render_state());
        for kind in [RepKind::BallAndStick, RepKind::Licorice] {
            let params = RepParams::for_kind(kind);
            let opaque = build(&bound, mol.n_atoms, &mol.bonds, &params,
                crate::color::ColorMethod::Element.into(), Material::Opaque, None, false);
            assert!(!opaque.cylinders.is_empty());
            assert!(opaque.cylinders.iter().any(|c| c.color != c.color1));
            for material in [Material::Transparent, Material::Glass, Material::Translucent, Material::Ghost] {
                let data = build(&bound, mol.n_atoms, &mol.bonds, &params,
                    crate::color::ColorMethod::Element.into(), material, None, false);
                let alpha = material.opacity_u8() as u32;
                assert!(alpha < 255);
                assert_eq!(data.cylinders.len(), opaque.cylinders.len());
                for (cylinder, original) in data.cylinders.iter().zip(&opaque.cylinders) {
                    assert_eq!(cylinder.color >> 24, alpha, "first bond half: {kind:?}");
                    assert_eq!(cylinder.color1 >> 24, alpha, "second bond half: {kind:?}");
                    assert_eq!(cylinder.color & 0x00ff_ffff, original.color & 0x00ff_ffff);
                    assert_eq!(cylinder.color1 & 0x00ff_ffff, original.color1 & 0x00ff_ffff);
                    assert_eq!(cylinder.mat, material.pack_lighting());
                }
                assert!(data.spheres.iter().all(|s| s.color >> 24 == alpha));
            }
        }
    }
}

#[cfg(test)]
mod bond_display_tests {
    use super::*;

    fn endpoints() -> Vec<Option<([f32; 3], u32)>> {
        vec![Some(([0.0, 0.0, 0.0], 0xff0000ff)), Some(([1.0, 0.0, 0.0], 0xffff0000))]
    }

    #[test]
    fn line_caps_round_atoms_without_overlapping_color_splits() {
        for order in [BondOrder::Single, BondOrder::Double, BondOrder::Triple] {
            for blend in [0.0, 0.4, 1.0] {
                let vertices = lines(&endpoints(), &[Bond::with_order(0, 1, order)],
                    12.0, None, blend, None);
                for vertex in vertices {
                    let at_atom = vertex.pos[0] == 0.0 || vertex.pos[0] == 1.0;
                    assert_eq!(vertex.cap == 1.0, at_atom,
                        "only atom endpoints can extend: {order:?}, blend={blend}");
                }
            }
        }
    }

    #[test]
    fn licorice_multiple_bonds_preserve_full_width_and_touch() {
        for radius in [0.005, 0.03, 0.1] {
            for order in [BondOrder::Double, BondOrder::Triple] {
                let tubes = cylinders(&endpoints(), &[Bond::with_order(0, 1, order)],
                    radius, None, None, 0.0, 0.4, true, None);
                let extent = tubes.iter().map(|c| c.offset[0].abs() * c.offset[1] + c.radius)
                    .fold(0.0_f32, f32::max);
                assert!((extent - radius).abs() < 1e-7);
                for pair in tubes.windows(2) {
                    let separation = (pair[1].offset[0] - pair[0].offset[0]) * pair[0].offset[1];
                    assert!((separation - pair[0].radius - pair[1].radius).abs() < 1e-7);
                }
                assert!(tubes.iter().all(|c| c.color_blend == 0.4));
            }
        }
    }

    #[test]
    fn ball_and_stick_multiple_bonds_scale_thickness_without_moving_strands() {
        for order in [BondOrder::Double, BondOrder::Triple] {
            let mut previous_extent = 0.0;
            let mut previous_lanes = None;
            for radius in [0.005, 0.015, 0.025, 0.05] {
                let tubes = cylinders(&endpoints(), &[Bond::with_order(0, 1, order)],
                    radius, None, None, 0.0, 0.0, false, None);
                let extent = tubes.iter().map(|c| c.offset[0].abs() * c.offset[1] + c.radius)
                    .fold(0.0_f32, f32::max);
                assert!(extent > previous_extent);
                for tube in &tubes {
                    assert!((tube.radius / radius - MULTI_SIZE_SCALE).abs() < 1e-6);
                }
                let lanes: Vec<_> = tubes.iter().map(|c| c.offset[0] * c.offset[1]).collect();
                if let Some(previous) = &previous_lanes {
                    assert_eq!(&lanes, previous, "bond radius must not move the strand axes");
                }
                previous_lanes = Some(lanes);
                let params = RepParams::BallAndStick {
                    sphere_scale: 0.25, bond_radius: radius, bond_smoothing: 0.0, bond_color_blend: 0.0,
                };
                assert!(params.visual_radius(0.17) >= extent);
                previous_extent = extent;
            }
        }
    }

    #[test]
    fn periodic_stubs_end_at_the_half_bond_midpoint_in_large_boxes() {
        for size in [4.0, 40.0, 400.0] {
            let pbox = PeriodicBox::from_vectors_angles(size, size, size, 90.0, 90.0, 90.0).unwrap();
            let a = [0.05, 1.0, 1.0];
            let b = [size - 0.09, 1.0, 1.0];
            let (ae, be, wraps) = half_bond_ends(a, b, Some(&pbox), wrap_thresh2(&pbox), Some(0.14));
            assert!(wraps);
            assert!((ae[0] + 0.02).abs() < 3e-5);
            assert!((be[0] - (size - 0.02)).abs() < 1e-4);
            // Even a spurious, stretched link must stay at the reference length.
            let far = [size * 0.75, 1.0, 1.0];
            let (ae, be, wraps) = half_bond_ends(a, far, Some(&pbox), wrap_thresh2(&pbox), Some(0.14));
            assert!(wraps);
            assert!((ae[0] - a[0]).abs() <= 0.07003);
            assert!((be[0] - far[0]).abs() <= 0.07003);
        }
    }

    #[test]
    fn long_periodic_lines_keep_constant_vertex_count() {
        let pbox = PeriodicBox::from_vectors_angles(40.0, 40.0, 40.0, 90.0, 90.0, 90.0).unwrap();
        let lut = [Some(([5.0, 0.0, 0.0], 0xff0000ff)), Some(([35.0, 0.0, 0.0], 0xffff0000))];
        let vertices = lines(&lut, &[Bond::new(0, 1)], 2.0, Some(&pbox), 0.0, Some(&[0.14]));
        assert_eq!(vertices.len(), 4, "two periodic stubs, independent of dash count");
        assert!(vertices.iter().all(|v| v.width == -2.0));
        assert!(vertices.iter().all(|v| v.cap == 0.0), "dash ends must stay flat");
        assert!((vertices[1].pos[0] - 4.93).abs() < 1e-5);
        assert!((vertices[3].pos[0] - 35.07).abs() < 1e-5);
        let tubes = cylinders(&lut, &[Bond::new(0, 1)], 0.02, Some(&pbox), None,
            0.0, 0.0, true, Some(&[0.14]));
        assert!(!tubes.is_empty());
        for tube in tubes {
            let origin = if tube.color == 0xff0000ff { 5.0 } else { 35.0 };
            assert!((tube.p0[0] - origin).abs() <= 0.07001);
            assert!((tube.p1[0] - origin).abs() <= 0.07001);
        }
    }

    #[test]
    fn stretched_links_below_half_box_use_short_stubs() {
        let pbox = PeriodicBox::from_vectors_angles(40.0, 40.0, 40.0, 90.0, 90.0, 90.0).unwrap();
        let a = [5.0, 1.0, 1.0];
        let b = [15.0, 1.0, 1.0];
        let (ae, be, dashed) = half_bond_ends(a, b, Some(&pbox), wrap_thresh2(&pbox), Some(0.14));
        assert!(dashed, "a stretched link must not span the box just because its nearest image is unchanged");
        assert!((ae[0] - 4.93).abs() < 1e-5);
        assert!((be[0] - 15.07).abs() < 1e-5);
        // Small length fluctuations are still rendered as ordinary solid bonds.
        let (ae, be, dashed) = half_bond_ends(a, [5.2, 1.0, 1.0], Some(&pbox), wrap_thresh2(&pbox), Some(0.14));
        assert!(!dashed);
        assert_eq!(ae, be);
        assert!((ae[0] - 5.1).abs() < 1e-5);
        // Disabling periodic bond handling keeps the plain-bond behavior.
        assert!(!half_bond_ends(a, b, None, f32::INFINITY, Some(0.14)).2);
    }

    #[test]
    fn line_color_transition_covers_requested_fraction_without_gaps() {
        for blend in [0.0, 0.25, 0.5, 1.0] {
            let vertices = lines(&endpoints(), &[Bond::new(0, 1)], 2.0, None, blend, None);
            let pieces: Vec<_> = vertices.chunks_exact(2).collect();
            assert_eq!(pieces.first().unwrap()[0].pos[0], 0.0);
            assert_eq!(pieces.last().unwrap()[1].pos[0], 1.0);
            for pair in pieces.windows(2) {
                assert_eq!(pair[0][1].pos, pair[1][0].pos);
            }
            let transitions: Vec<_> = pieces.iter().filter(|p| p[0].color != p[1].color).collect();
            if blend == 0.0 {
                assert!(transitions.is_empty());
                assert_eq!(pieces[0][1].pos[0], 0.5);
            } else {
                assert_eq!(transitions.len(), 1);
                assert_eq!(transitions[0][1].pos[0] - transitions[0][0].pos[0], blend);
            }
        }
    }

    #[test]
    fn old_sessions_default_to_sharp_bonds_and_blend_round_trips() {
        for json in [r#"{"Licorice":{"bond_radius":0.03}}"#,
            r#"{"Lines":{"width":1.0}}"#,
            r#"{"BallAndStick":{"sphere_scale":0.25,"bond_radius":0.015}}"#] {
            let mut params: RepParams = serde_json::from_str(json).unwrap();
            let blend = match &mut params {
                RepParams::Licorice { bond_color_blend, .. }
                | RepParams::BallAndStick { bond_color_blend, .. }
                | RepParams::Lines { bond_color_blend, .. } => bond_color_blend,
                _ => unreachable!(),
            };
            assert_eq!(*blend, 0.0);
            *blend = 0.65;
            let restored: RepParams = serde_json::from_str(&serde_json::to_string(&params).unwrap()).unwrap();
            assert_eq!(params, restored);
        }
    }
}
