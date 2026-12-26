//! Secondary-structure cartoon mesh.
//!
//! For each protein chain we run a Catmull-Rom spline through the Cα atoms,
//! build a per-residue orientation frame from the carbonyl direction (with
//! flip-consistency so the ribbon doesn't twist 180° between residues), and
//! extrude an elliptical cross-section along the spline. The cross-section
//! morphs by DSSP class: a thin tube for coil/turn, a wide flat ribbon for
//! helices and sheets. Each β-strand C-terminus gets an arrowhead: a sharp barb
//! flaring to a wide base, then a linear taper to a point at the strand's last
//! Cα. β-strand interiors are smoothed to reduce the backbone zig-zag; their
//! endpoints stay on the actual Cα atoms so strand tips meet the atomic model.

use molar::prelude::*;

use std::collections::BTreeMap;

use super::MeshData;
use crate::color::Colorizer;
use crate::render::MeshVertex;
use crate::secstruct::{SsClass, SsMap};

/// Spline subdivisions per residue (along the backbone). Matches VMD's
/// `BONDRES` default of 12 — enough that the tight helix loops read as smooth.
pub(super) const fn default_subdivisions() -> usize { 12 }

#[cfg(test)]
const STEPS: usize = default_subdivisions();
/// Vertices around each cross-section ring.
const RING: usize = 12;
/// Catmull-Rom tension VMD uses for NewCartoon (`create_modified_CR_spline_basis`
/// slope): tangent = (P₂−P₀)/slope. 1.25 (vs standard CR's 2.0) gives fuller,
/// rounder loops through the helix turns, which is most of the "smoothness".
const CR_SLOPE: f32 = 1.25;
/// Arrowhead length, in residues, measured back from the strand's last Cα.
const ARROW_LEN: f32 = 1.6;
/// Arrowhead base half-width, as a multiple of the ribbon half-width.
const ARROW_BASE_SCALE: f32 = 1.7;

#[derive(Clone)]
struct Residue {
    ca: Vector3f,
    /// Carbonyl O position, if present (for the ribbon orientation).
    o: Option<Vector3f>,
    color: u32,
    class: SsClass,
    chain: char,
    resindex: usize,
    /// Global index of the trace atom (`ca`'s source). Stamped onto the mesh vertices
    /// this residue owns (`MeshData::vert_atom`), so a hit on the ribbon resolves to it.
    trace: u32,
}

pub fn build(
    bound: &impl ParticleIterProvider,
    colorizer: &Colorizer,
    ss: &SsMap,
    params: &super::RepParams,
    pbox: Option<&PeriodicBox>,
) -> MeshData {
    // Group atoms by residue (BTreeMap keeps ascending resindex order).
    struct Acc {
        ca: Option<(Vector3f, u32, u32)>, // (position, color, atom index)
        o: Option<Vector3f>,
        chain: char,
    }
    let mut by_res: BTreeMap<usize, Acc> = BTreeMap::new();
    // Coarse-grained (Martini) input — backbone is `BB`, orientation from `SC1`.
    // The ribbon frame is built differently for CG (see `sample`): the side-chain
    // reference is the ribbon's *thin* axis, not its wide one.
    let mut cg = false;
    for p in bound.iter_particle() {
        let acc = by_res.entry(p.atom.get_resindex()).or_insert(Acc {
            ca: None,
            o: None,
            chain: p.atom.get_chain(),
        });
        match p.atom.get_name() {
            // Backbone trace point: atomistic Cα, or the Martini CG backbone bead.
            "CA" | "BB" => {
                cg |= p.atom.get_name() == "BB";
                acc.ca = Some((v3(p.pos), colorizer.color(p.atom, p.id), p.id as u32));
            }
            // Ribbon-orientation reference: the atomistic carbonyl O, or (for CG, which
            // has no carbonyl) the first side-chain bead SC1 — the BB→SC1 vector gives
            // the side-chain direction, which drives the ribbon's flat face the way the
            // carbonyl does for all-atom (`D = (A×B)×A` in `build_run`).
            "O" | "OT1" | "OXT" | "SC1" => {
                if acc.o.is_none() {
                    acc.o = Some(v3(p.pos));
                }
            }
            _ => {}
        }
    }

    // Keep only residues with a Cα (the spline control points).
    let residues: Vec<Residue> = by_res
        .into_iter()
        .filter_map(|(ri, a)| {
            a.ca.map(|(ca, color, trace)| Residue {
                ca,
                trace,
                o: a.o,
                color,
                class: ss.class(ri),
                chain: a.chain,
                resindex: ri,
            })
        })
        .collect();

    let shape = Shape::from_params(params).expect("cartoon parameters");
    build_residues(&residues, &shape, pbox, cg, false)
}

fn build_residues(residues: &[Residue], shape: &Shape, pbox: Option<&PeriodicBox>, cg: bool, parallel: bool) -> MeshData {
    let mut mesh = MeshData::default();
    let mut runs = Vec::new();

    // Split into runs of consecutive, same-chain residues (break on chain change
    // or a gap in resindex — i.e. a chain break / missing residues) **and on a
    // periodic-box jump**: when consecutive Cα sit on opposite faces of the box
    // (a wrapped structure), the ribbon must not interpolate across the box. Such
    // a break is a *PBC break* — the chain actually continues across the boundary,
    // so the run end is faded out (vs. a hard cap at a real chain terminus).
    let mut start = 0;
    while start < residues.len() {
        let mut end = start + 1;
        while end < residues.len()
            && residues[end].chain == residues[start].chain
            && residues[end].resindex == residues[end - 1].resindex + 1
            && !is_pbc_jump(residues[end - 1].ca, residues[end].ca, pbox)
        {
            end += 1;
        }
        runs.push((start, end));
        start = end;
    }
    let build_one = |start: usize, end: usize, mesh: &mut MeshData| {
        // The chain continues across this boundary (only a PBC jump split it) iff
        // the neighbour residue is the contiguous next/prev one but wrapped.
        let pbc_break = |i: usize, j: usize| {
            residues[j].chain == residues[i].chain
                && residues[j].resindex == residues[i].resindex + 1
                && is_pbc_jump(residues[i].ca, residues[j].ca, pbox)
        };
        // Build the run, **extending it one residue past each PBC-break end** with a
        // "ghost" control point at the across-boundary neighbour's nearest image.
        // The ribbon then runs out through the face toward where the partner really
        // is (like the dashed bonds) and is striped/faded only there — staying 100%
        // opaque up to the boundary. `fade_lo`/`fade_hi` = ghosts prepended/appended.
        let mut run_vec: Vec<Residue> = Vec::with_capacity(end - start + 2);
        let mut ext_lo = 0;
        if start > 0 && pbc_break(start - 1, start) {
            run_vec.push(ghost_of(&residues[start - 1], residues[start].ca, pbox));
            ext_lo = 1;
        }
        run_vec.extend_from_slice(&residues[start..end]);
        let mut ext_hi = 0;
        if end < residues.len() && pbc_break(end - 1, end) {
            run_vec.push(ghost_of(&residues[end], residues[end - 1].ca, pbox));
            ext_hi = 1;
        }
        build_run(&run_vec, shape, ext_lo, ext_hi, pbox, cg, mesh);
    };
    #[cfg(not(target_arch = "wasm32"))]
    if parallel && residues.len() >= 1024 && runs.len() > 1 {
        use rayon::prelude::*;
        let parts: Vec<_> = runs.par_iter().map(|&(start, end)| {
            let mut part = MeshData::default();
            build_one(start, end, &mut part);
            part
        }).collect();
        for mut part in parts {
            let base = mesh.vertices.len() as u32;
            mesh.vertices.append(&mut part.vertices);
            mesh.vert_res.append(&mut part.vert_res);
            mesh.vert_atom.append(&mut part.vert_atom);
            mesh.indices.extend(part.indices.into_iter().map(|i| i + base));
        }
        return mesh;
    }
    #[cfg(target_arch = "wasm32")]
    let _ = parallel;
    for (start, end) in runs { build_one(start, end, &mut mesh); }
    mesh
}

struct CachedResidue {
    trace: usize,
    orientation: Option<usize>,
    color: u32,
    class: SsClass,
    chain: char,
    resindex: usize,
}
pub(crate) struct Cache {
    residues: Vec<CachedResidue>,
    full_steps: usize,
    playback_steps: usize,
    shape: Shape,
    cg: bool,
    material: crate::material::Material,
}
impl Cache {
    pub(crate) fn new(
        bound: &(impl ParticleIterProvider + AtomProvider), n_atoms: usize,
        params: &super::RepParams, color: crate::color::ColorSpec,
        material: crate::material::Material, ss: Option<&SsMap>,
    ) -> Option<Self> {
        let shape = Shape::from_params(params)?;
        let adaptive_detail = matches!(params, super::RepParams::Cartoon { adaptive_detail: true, .. });
        let ss = ss.expect("ss computed for cartoon");
        let colors = Colorizer::new(color, bound, n_atoms, Some(ss));
        let mut by_res = BTreeMap::new();
        let mut cg = false;
        for p in bound.iter_particle() {
            let entry = by_res.entry(p.atom.get_resindex()).or_insert((None, None, p.atom.get_chain()));
            match p.atom.get_name() {
                "CA" | "BB" => {
                    cg |= p.atom.get_name() == "BB";
                    entry.0 = Some((p.id, colors.color(p.atom, p.id)));
                }
                "O" | "OT1" | "OXT" | "SC1" if entry.1.is_none() => entry.1 = Some(p.id),
                _ => (),
            }
        }
        let residues = by_res.into_iter().filter_map(|(resindex, (trace, orientation, chain))| {
            trace.map(|(trace, color)| CachedResidue { trace, orientation, chain, resindex, color, class: ss.class(resindex) })
        }).collect();
        let full_steps = shape.steps;
        let playback_steps = if adaptive_detail { full_steps.div_ceil(2).max(4) } else { full_steps };
        Some(Self { residues, full_steps, playback_steps, cg, material, shape })
    }

    /// Only the spline sampling changes. Keep the cached residues, colors and SS.
    pub(crate) fn set_detail(&mut self, preview: bool) -> bool {
        let steps = if preview { self.playback_steps } else { self.full_steps };
        if steps == self.shape.steps { return false; }
        self.shape.steps = steps;
        true
    }

    pub(crate) fn reduced(&self) -> bool {
        self.shape.steps != self.full_steps
    }

    pub(crate) fn build(&self, state: &State, dashed: bool) -> super::GeometryData {
        self.snapshot(state, dashed).build()
    }
    pub(crate) fn snapshot(&self, state: &State, dashed: bool) -> Input {
        let residues: Vec<_> = self.residues.iter().map(|r| Residue {
            ca: v3(&state.coords[r.trace]), o: r.orientation.map(|id| v3(&state.coords[id])),
            color: r.color, class: r.class, chain: r.chain, resindex: r.resindex, trace: r.trace as u32,
        }).collect();
        let pbox = if dashed {
            state.pbox.as_ref().filter(|b| {
                let e = b.get_box_extents(); e.x.min(e.y).min(e.z) >= super::MIN_USABLE_BOX_NM
            })
        } else { None };
        Input { residues, shape: self.shape, pbox: pbox.cloned(), cg: self.cg, material: self.material }
    }
}

pub(crate) struct Input {
    residues: Vec<Residue>, shape: Shape, pbox: Option<PeriodicBox>, cg: bool,
    material: crate::material::Material,
}
impl Input {
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn residue_count(&self) -> usize { self.residues.len() }
    pub(crate) fn build(self) -> super::GeometryData {
        let _timing = crate::performance::span("cartoon-cache-build");
        let mut geom = super::GeometryData {
            mesh: build_residues(&self.residues, &self.shape, self.pbox.as_ref(), self.cg, true), ..Default::default()
        };
        super::stamp_material(&mut geom, self.material);
        geom
    }
}

/// A spline control point placed at `neighbour`'s nearest periodic image to
/// `anchor`, copying its appearance. Used to extend a ribbon one residue past a
/// PBC break, out through the box face toward where the chain continues.
fn ghost_of(neighbour: &Residue, anchor: Vector3f, pbox: Option<&PeriodicBox>) -> Residue {
    let ca = match pbox {
        Some(b) => b
            .closest_image(
                &Pos::new(neighbour.ca.x, neighbour.ca.y, neighbour.ca.z),
                &Pos::new(anchor.x, anchor.y, anchor.z),
            )
            .coords,
        None => neighbour.ca,
    };
    Residue { ca, o: None, ..neighbour.clone() }
}

/// Whether consecutive Cα cross a periodic-box face — i.e. `next`'s nearest image
/// to `prev` is not `next` itself. `false` with no box.
fn is_pbc_jump(prev: Vector3f, next: Vector3f, pbox: Option<&PeriodicBox>) -> bool {
    let Some(b) = pbox else { return false };
    let prev_p = Pos::new(prev.x, prev.y, prev.z);
    let next_p = Pos::new(next.x, next.y, next.z);
    let img = b.closest_image(&next_p, &prev_p);
    let (dx, dy, dz) = (img.x - next.x, img.y - next.y, img.z - next.z);
    dx * dx + dy * dy + dz * dz > 1e-8
}

/// Cross-section dimensions per DSSP class.
#[derive(Clone, Copy)]
struct Shape {
    steps: usize,
    coil_radius: f32,
    ribbon_width: f32,
    ribbon_thickness: f32,
    bevel_height: f32,
    cutouts: bool,
    cutout_membrane: bool,
}

impl Shape {
    fn from_params(params: &super::RepParams) -> Option<Self> {
        let super::RepParams::Cartoon {
            subdivisions, coil_radius, ribbon_width, ribbon_thickness,
            bevel_height, cutouts, cutout_membrane, ..
        } = *params else { return None; };
        Some(Self {
            steps: subdivisions.clamp(4, 24), coil_radius, ribbon_width, ribbon_thickness,
            bevel_height, cutouts, cutout_membrane,
        })
    }

    /// (half-width, half-thickness) of the cross-section for a class. Helix and
    /// sheet are the same flat ribbon (VMD); coil is a circular tube.
    fn dims(&self, class: SsClass) -> (f32, f32) {
        match class {
            SsClass::Helix | SsClass::Sheet => (self.ribbon_width, self.ribbon_thickness),
            SsClass::Coil => (self.coil_radius, self.coil_radius),
        }
    }
}

fn build_run(
    run: &[Residue],
    shape: &Shape,
    ext_lo: usize,
    ext_hi: usize,
    pbox: Option<&PeriodicBox>,
    cg: bool,
    mesh: &mut MeshData,
) {
    let steps = shape.steps;
    let n = run.len();
    if n < 2 {
        return;
    }

    // Per-residue SS class, with single-residue helix/sheet runs demoted to coil
    // (they render as spurious stubs/arrows otherwise).
    let mut classes: Vec<SsClass> = run.iter().map(|r| r.class).collect();
    demote_singletons(&mut classes);

    // Spline control points. β-strands get their pleat zig-zag cancelled with a
    // weighted neighbor average `(2·CAᵢ + CAᵢ₋₁ + CAᵢ₊₁)/4` (VMD), but keep strand
    // endpoints on their Cα so narrow tips do not detach from displayed bonds.
    // Helix and coil keep the raw Cα — for all-atom the smooth helix ribbon comes
    // from the carbonyl orientation, not from moving the centerline.
    let mut coords: Vec<Vector3f> = (0..n)
        .map(|i| {
            if i > 0 && i + 1 < n
                && classes[i - 1..=i + 1].iter().all(|&c| c == SsClass::Sheet)
            {
                let prev = run[i - 1].ca;
                let next = run[i + 1].ca;
                run[i].ca * 0.5 + (prev + next) * 0.25
            } else {
                run[i].ca
            }
        })
        .collect();

    // CG-only per-residue data for the analytic helix ribbon (filled in the `if cg`
    // block below): the outward radial (= ribbon normal, also overrides `perps`), and
    // the smooth helix axis / transported frame e1 / spiral phase / ribbon radius that
    // let `sample` evaluate the helix **analytically** (a CR spline through only ~3.7
    // control points per turn overshoots and the turns collide).
    let mut cg_helix_normal = vec![Vector3f::zeros(); n];
    let mut cg_axis: Vec<Vector3f> = Vec::new();
    let mut cg_e1: Vec<Vector3f> = Vec::new();
    let mut cg_phi: Vec<f32> = Vec::new();
    let mut cg_radius: Vec<f32> = Vec::new();

    // CG helices: render a flat ribbon **wrapped onto the helix cylinder's surface**
    // (the recognisable α-helix cartoon). The recipe needs a clean, reliable helix
    // *axis* — which a CG backbone alone can't orient — so we build it in two steps:
    //
    //   1. Collapse the spiralling BB trace onto its **local axis** (windowed centroid
    //      over ~a turn + a Laplacian low-pass; helix-only, clamped to the run), giving
    //      a smooth (possibly wavy, for a bent helix) centerline.
    //   2. Put the ribbon centerline back on the **cylinder surface**: for each residue
    //      the outward **radial** (raw BB minus the axis, ⟂ the axis tangent) is the
    //      ribbon **normal** (flat face faces out); the centerline is the axis + a
    //      fixed radius (each helix's own mean BB-to-axis distance) along that radial.
    //      The radial rotates ~100°/residue, so the ribbon coils around the cylinder.
    //
    // Because the surface point sits ~one radius off the axis ≈ where the BB bead is,
    // the ribbon rejoins the raw-backbone coil smoothly at the helix ends (no axis-
    // offset kink). `cg_helix_normal` carries the radial into the `perps` override
    // below. All-atom keeps the raw Cα + carbonyl frame.
    if cg {
        let raw: Vec<Vector3f> = run.iter().map(|r| r.ca).collect();
        let mut axis = coords.clone(); // raw Cα at helix residues (sheet already smoothed)
        // 1a. windowed centroid → collapse the spiral onto the axis.
        const AXIS_W: usize = 3;
        for i in 0..n {
            if classes[i] != SsClass::Helix {
                continue;
            }
            let (rs, re) = helix_run_bounds(&classes, i);
            let lo = i.saturating_sub(AXIS_W).max(rs);
            let hi = (i + AXIS_W).min(re);
            let mut c = Vector3f::zeros();
            for s in &raw[lo..=hi] {
                c += *s;
            }
            axis[i] = c / (hi - lo + 1) as f32;
        }
        // 1b. low-pass the axis (the centroid leaves a faint residual wave); helix-only,
        // clamped to the run so the coil keeps its faithful raw backbone.
        const LP_PASSES: usize = 8;
        for _ in 0..LP_PASSES {
            let src = axis.clone();
            for i in 0..n {
                if classes[i] != SsClass::Helix {
                    continue;
                }
                let prev =
                    if i > 0 && classes[i - 1] == SsClass::Helix { src[i - 1] } else { src[i] };
                let next =
                    if i + 1 < n && classes[i + 1] == SsClass::Helix { src[i + 1] } else { src[i] };
                axis[i] = src[i] * 0.5 + (prev + next) * 0.25;
            }
        }
        // 2. per helix run: lay the ribbon centerline on a clean **uniform spiral**
        // around the smooth axis (see `cg_helix_ribbon`), recording the axis / frame /
        // phase / radius per residue for the analytic evaluation in `sample`.
        cg_e1 = vec![Vector3f::zeros(); n];
        cg_phi = vec![0.0; n];
        cg_radius = vec![0.0; n];
        cg_helix_ribbon(
            &classes,
            &axis,
            &raw,
            &mut coords,
            &mut cg_helix_normal,
            &mut cg_e1,
            &mut cg_phi,
            &mut cg_radius,
        );
        cg_axis = axis;
    }

    // Ribbon orientation ("perp"). The all-atom and CG paths differ fundamentally
    // (see `cg_perps`): all-atom uses VMD's renormalized cumulative-average of the
    // carbonyl-derived peptide-plane normal; CG uses the raw side-chain radial.
    let mut perps = if cg {
        cg_perps(run, &classes)
    } else {
        // VMD's scheme: at each residue take the in-plane normal of the peptide plane
        // built from the *previous* carbonyl, `D = (A×B)×A` with `A = CAᵢ−CAᵢ₋₁`,
        // `B = Oᵢ₋₁−CAᵢ₋₁`; flip it to agree with the running direction `g`, then fold
        // it into a renormalized cumulative average. NOTE on scale: this mixes the
        // unit `g` with raw `D` (∝ length³), so VMD is calibrated for Ångström coords
        // (|D|~17 ≫ |g|=1, so D leads in sheets and `g` coasts through helices where
        // the carbonyl is ~axial and D is tiny). Our coords are nm, so scale to Å.
        const NM_TO_ANGSTROM: f32 = 10.0;
        let mut perps = vec![Vector3f::zeros(); n];
        let mut g = Vector3f::zeros();
        let mut last_ca = run[0].ca;
        let mut last_o = run[0].o.unwrap_or(run[0].ca);
        for i in 0..n {
            let ca = run[i].ca;
            let a = (ca - last_ca) * NM_TO_ANGSTROM;
            let b = (last_o - last_ca) * NM_TO_ANGSTROM;
            let d = a.cross(&b).cross(&a);
            let dd = if d.dot(&g) < 0.0 { -d } else { d };
            g = (g + dd).normalize_or_zero();
            perps[i] = g;
            last_ca = ca;
            last_o = run[i].o.unwrap_or(last_o);
        }
        perps[0] = perps[1]; // first residue had no previous data to work with
        perps
    };
    // CG helix: use the axis-derived outward radial (computed above on the smooth axis)
    // as the ribbon normal — cleaner than `cg_perps`' per-residue radial, and it matches
    // the surface centerline so the flat face lies tangent to the cylinder.
    if cg {
        for i in 0..n {
            if classes[i] == SsClass::Helix && cg_helix_normal[i].norm() > 1e-6 {
                perps[i] = cg_helix_normal[i];
            }
        }
    }

    // β-strand C-termini get an arrowhead. One (base, tip) span per contiguous
    // sheet run, in continuous residue coordinates (see `width_at`).
    let strands = arrow_regions(&classes);
    let arrow_base = shape.ribbon_width * ARROW_BASE_SCALE;

    let ctx = RunCtx {
        run,
        coords: &coords,
        perps: &perps,
        classes: &classes,
        shape,
        arrow_base,
        strands: &strands,
        cg,
        axis: &cg_axis,
        e1: &cg_e1,
        phi: &cg_phi,
        radius: &cg_radius,
    };

    // Sample the spline into cross-section rings, tagging each with its nearest
    // residue (`ring_owner`): its `resindex` lets the selection glow extract just the
    // sub-ribbon of chosen residues from this exact mesh, its trace atom is what a pick
    // on the ribbon resolves to.
    let mut rings: Vec<Ring> = Vec::with_capacity((n - 1) * steps + 1);
    let mut ring_owner: Vec<&Residue> = Vec::with_capacity((n - 1) * steps + 1);
    for i in 0..n - 1 {
        for s in 0..steps {
            let u = s as f32 / steps as f32;
            rings.push(sample(&ctx, i, u));
            let nearest = if u < 0.5 { i } else { i + 1 };
            ring_owner.push(&run[nearest]);
        }
    }
    rings.push(sample(&ctx, n - 2, 1.0));
    ring_owner.push(&run[n - 1]);

    // PBC-break ends: the ribbon is fully opaque up to the box face, then the
    // ghost extension *beyond* the face (rings whose center is outside the box) is
    // **dashed** — opaque stripe rings with transparent gap rings (matching the
    // dashed PBC bonds; no fade). `r = ring_index / steps` is the continuous
    // residue coordinate (0 … n-1); the ghost segments are `r < ext_lo` (start)
    // and `r > (n-1) - ext_hi` (end). Striping is per-ring (the finest the spline
    // sampling allows).
    if (ext_lo > 0 || ext_hi > 0) && pbox.is_some() {
        const STRIPE_RINGS: usize = 1;
        let b = pbox.unwrap();
        let max_r = (n - 1) as f32;
        for (idx, ring) in rings.iter_mut().enumerate() {
            let r = idx as f32 / steps as f32;
            let in_ghost = (ext_lo > 0 && r < ext_lo as f32)
                || (ext_hi > 0 && r > max_r - ext_hi as f32);
            if !in_ghost {
                continue; // a real residue → opaque
            }
            let center = Pos::new(ring.center.x, ring.center.y, ring.center.z);
            if b.is_inside(&center) {
                continue; // still inside the box → opaque (up to the face)
            }
            // Gap rings of the dash become transparent; stripe rings stay opaque.
            if (idx / STRIPE_RINGS) % 2 != 0 {
                ring.color &= 0x00ff_ffff;
            }
        }
    }

    let windows = if shape.cutouts { ribbon_windows(&ctx, &rings, ext_lo, ext_hi) } else { Vec::new() };
    emit_windows(&rings, &ring_owner, shape.bevel_height, &windows, shape.cutout_membrane, steps, mesh);
}

/// The `[start, end]` residue index span of the contiguous helix run containing
/// `i` (which must itself be a helix residue).
fn helix_run_bounds(classes: &[SsClass], i: usize) -> (usize, usize) {
    let mut rs = i;
    while rs > 0 && classes[rs - 1] == SsClass::Helix {
        rs -= 1;
    }
    let mut re = i;
    while re + 1 < classes.len() && classes[re + 1] == SsClass::Helix {
        re += 1;
    }
    (rs, re)
}

/// An arbitrary unit vector perpendicular to `t` (for seeding a transport frame).
fn perp_any(t: Vector3f) -> Vector3f {
    let a = if t.x.abs() < 0.9 { Vector3f::x() } else { Vector3f::y() };
    t.cross(&a).normalize_or_zero()
}

/// Build the wrapping-ribbon centerline + outward normal for every **CG helix run**.
///
/// `axis` is the smooth helix centerline (collapsed + low-passed); `raw` the BB beads.
/// We lay the ribbon centerline on a **uniform spiral** around the axis rather than on
/// the raw beads: the raw per-residue radial jitters (thermal noise), which made the
/// ribbon wobble — turns came out non-uniform and overlapped where a wobble pulled two
/// turns together. Instead we build a **parallel-transported** frame `(e1, e2) ⟂ axis`
/// (no arbitrary twist), measure each bead's angular phase in it, **unwrap** it to a
/// monotonic progression and **low-pass** it (kills the jitter → uniform turns), then
/// place the centerline at `axis + radius·(cos φ·e1 + sin φ·e2)`. The radius is the
/// helix's own mean BB-to-axis distance scaled up (`RADIUS_SCALE`) toward the fatter
/// all-atom helix look. That outward radial is also the ribbon normal (flat face out).
#[allow(clippy::too_many_arguments)]
fn cg_helix_ribbon(
    classes: &[SsClass],
    axis: &[Vector3f],
    raw: &[Vector3f],
    coords: &mut [Vector3f],
    normal: &mut [Vector3f],
    e1_out: &mut [Vector3f],
    phi_out: &mut [f32],
    radius_out: &mut [f32],
) {
    use std::f32::consts::{PI, TAU};
    // CG BB sits ~0.18 nm off the axis; scale up to ~0.23 nm so the ribbon coils at the
    // same radius as an all-atom Cα helix (matching the AA cartoon — not fatter, which
    // blobs up when a turn is viewed face-on).
    const RADIUS_SCALE: f32 = 1.25;
    let n = classes.len();
    let mut i = 0;
    while i < n {
        if classes[i] != SsClass::Helix {
            i += 1;
            continue;
        }
        let (rs, re) = helix_run_bounds(classes, i);
        let m = re - rs + 1;

        // Local axis tangent per residue (windowed forward/back difference).
        let tang: Vec<Vector3f> = (rs..=re)
            .map(|k| {
                let prev = axis[k.saturating_sub(1).max(rs)];
                let next = axis[(k + 1).min(re)];
                (next - prev).normalize_or_zero()
            })
            .collect();

        // Parallel-transported frame e1 ⟂ tangent, seeded from the first bead's radial.
        let mut e1 = vec![Vector3f::zeros(); m];
        e1[0] = {
            let rr = raw[rs] - axis[rs];
            let v = rr - tang[0] * rr.dot(&tang[0]);
            if v.norm() < 1e-6 { perp_any(tang[0]) } else { v.normalize_or_zero() }
        };
        for k in 1..m {
            let t = tang[k];
            let v = e1[k - 1] - t * e1[k - 1].dot(&t);
            e1[k] = if v.norm() < 1e-6 { perp_any(t) } else { v.normalize_or_zero() };
        }

        // Measured phase of each bead in the transported frame, unwrapped to monotonic.
        let mut phi = vec![0f32; m];
        let mut sum_off = 0f32;
        for k in 0..m {
            let e2 = tang[k].cross(&e1[k]);
            let rr = raw[rs + k] - axis[rs + k];
            let rp = rr - tang[k] * rr.dot(&tang[k]);
            sum_off += rp.norm();
            let mut a = rp.dot(&e2).atan2(rp.dot(&e1[k]));
            if k > 0 {
                while a - phi[k - 1] > PI {
                    a -= TAU;
                }
                while a - phi[k - 1] < -PI {
                    a += TAU;
                }
            }
            phi[k] = a;
        }
        // Make the turns **uniform** (equal angular steps) by linearly interpolating the
        // phase — but **anchored to the actual measured phase at both ends**, not a
        // least-squares slope. A LS slope can place the first/last turn at an angle that
        // doesn't match the real backbone, landing the helix endpoint on the wrong side
        // of the cylinder; the coil then has to detour around it, which shows as a weird
        // ribbon "extension" jutting toward the neighbouring sheet/tube. Pinning the ends
        // to the measured phase keeps the endpoints on the real backbone while the
        // interior stays evenly spaced.
        if m >= 2 {
            let (p0, p1) = (phi[0], phi[m - 1]);
            for k in 0..m {
                phi[k] = p0 + (p1 - p0) * k as f32 / (m - 1) as f32;
            }
        }

        let radius = (sum_off / m as f32).max(0.05) * RADIUS_SCALE;
        for k in 0..m {
            let e2 = tang[k].cross(&e1[k]);
            let radial = (e1[k] * phi[k].cos() + e2 * phi[k].sin()).normalize_or_zero();
            normal[rs + k] = radial;
            coords[rs + k] = axis[rs + k] + radial * radius;
            // Record the frame/phase/radius so `cg_helix_sample` can evaluate the helix
            // analytically (avoiding CR overshoot through the sparse control points).
            e1_out[rs + k] = e1[k];
            phi_out[rs + k] = phi[k];
            radius_out[rs + k] = radius;
        }
        i = re + 1;
    }
}

/// Demote single-residue helix/sheet runs to coil.
fn demote_singletons(classes: &mut [SsClass]) {
    let n = classes.len();
    let mut i = 0;
    while i < n {
        let c = classes[i];
        let mut j = i + 1;
        while j < n && classes[j] == c {
            j += 1;
        }
        if c != SsClass::Coil && (j - i) < 2 {
            classes[i..j].fill(SsClass::Coil);
        }
        i = j;
    }
}

/// Contiguous β-strand runs → `(base, tip)` in continuous residue coordinates.
/// `tip` is the strand's last Cα (the arrow point); `base` is `ARROW_LEN`
/// residues before it (clamped to the strand start) where the barb flares out.
fn arrow_regions(classes: &[SsClass]) -> Vec<(f32, f32)> {
    let n = classes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        if classes[i] == SsClass::Sheet {
            let s = i;
            let mut e = i + 1;
            while e < n && classes[e] == SsClass::Sheet {
                e += 1;
            }
            let tip = (e - 1) as f32;
            let base = (tip - ARROW_LEN).max(s as f32);
            out.push((base, tip));
            i = e;
        } else {
            i += 1;
        }
    }
    out
}

/// Ribbon half-width at a class boundary (no arrow logic).
fn residue_width(c: &RunCtx, idx: usize) -> f32 {
    let idx = idx.min(c.classes.len() - 1);
    c.shape.dims(c.classes[idx]).0
}

/// Ribbon half-width at continuous residue coordinate `r`, arrowhead-aware.
/// Outside any arrow: linear blend of the class half-widths. Inside an arrow
/// span `[base, tip]`: a sharp barb (a width discontinuity at `base`, since
/// samples just below `base` keep the ribbon width) flaring to `arrow_base`,
/// then a linear taper to a point at `tip`; for the residue past `tip` the width
/// ramps from the point back up into the following coil tube.
fn width_at(c: &RunCtx, r: f32) -> f32 {
    let n = c.classes.len();
    for &(base, tip) in c.strands {
        if r >= base && r <= tip {
            let denom = (tip - base).max(1e-3);
            return (c.arrow_base * (tip - r) / denom).max(1e-3);
        }
        if r > tip && r < tip + 1.0 {
            // Arrow point (0) → following coil tube, over one residue.
            let next = residue_width(c, tip as usize + 1);
            return (next * (r - tip)).max(1e-3);
        }
    }
    let i = r.floor() as usize;
    let u = r - i as f32;
    let wa = residue_width(c, i);
    let wb = residue_width(c, (i + 1).min(n - 1));
    wa * (1.0 - u) + wb * u
}

/// CG ribbon half-width at residue `k`, **tapered toward the coil tube near a helix
/// run's ends** so the wide flat ribbon eases down into the thin loop tube instead of
/// staying full-size and ending abruptly. Non-helix residues just use their class width.
fn cg_res_width(c: &RunCtx, k: usize) -> f32 {
    let k = k.min(c.classes.len() - 1);
    if c.classes[k] != SsClass::Helix {
        return c.shape.dims(c.classes[k]).0;
    }
    // Smoothstep from the coil width at the run end up to the full ribbon width over
    // `TAPER` residues inward.
    const TAPER: f32 = 2.0;
    let (rs, re) = helix_run_bounds(c.classes, k);
    let d = (k - rs).min(re - k) as f32;
    let t = (d / TAPER).clamp(0.0, 1.0);
    let s = t * t * (3.0 - 2.0 * t);
    let coil = c.shape.coil_radius;
    coil + (c.shape.ribbon_width - coil) * s
}

/// Everything the per-sample cross-section builder needs for one run.
struct RunCtx<'a> {
    run: &'a [Residue],
    coords: &'a [Vector3f],
    perps: &'a [Vector3f],
    classes: &'a [SsClass],
    shape: &'a Shape,
    arrow_base: f32,
    /// β-strand arrow spans `(base, tip)`, in continuous residue coordinates.
    strands: &'a [(f32, f32)],
    /// CG input: `perps` is the SC1-derived **thin** axis (radial/normal), so the
    /// wide axis is `tangent × perp` — a 90° swap from all-atom, where the carbonyl
    /// `perp` is the wide axis.
    cg: bool,
    /// CG analytic-helix data, per residue (empty when `!cg`): the smooth helix axis,
    /// the transported frame `e1` ⟂ axis, the unwrapped spiral phase, and the ribbon
    /// radius. Used only for helix-interior segments (see `cg_helix_sample`).
    axis: &'a [Vector3f],
    e1: &'a [Vector3f],
    phi: &'a [f32],
    radius: &'a [f32],
}

/// One cross-section: a center frame + ellipse dimensions + color.
struct Ring {
    center: Vector3f,
    tangent: Vector3f,
    width: Vector3f,
    normal: Vector3f,
    hw: f32,
    ht: f32,
    color: u32,
}

/// Cubic Hermite interpolation: position + tangent at `u ∈ [0,1]` of the curve from `p0`
/// (tangent `m0`) to `p1` (tangent `m1`).
fn hermite(p0: Vector3f, m0: Vector3f, p1: Vector3f, m1: Vector3f, u: f32) -> (Vector3f, Vector3f) {
    let (u2, u3) = (u * u, u * u * u);
    let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
    let h10 = u3 - 2.0 * u2 + u;
    let h01 = -2.0 * u3 + 3.0 * u2;
    let h11 = u3 - u2;
    let pos = p0 * h00 + m0 * h10 + p1 * h01 + m1 * h11;
    let (d00, d10, d01, d11) =
        (6.0 * u2 - 6.0 * u, 3.0 * u2 - 4.0 * u + 1.0, -6.0 * u2 + 6.0 * u, 3.0 * u2 - 2.0 * u);
    let tan = p0 * d00 + m0 * d10 + p1 * d01 + m1 * d11;
    (pos, tan)
}

/// Centerline + unit tangent for a **CG helix↔coil boundary** segment `(i, i+1)`. A plain
/// CR spline here takes its helix-side tangent from a control point ~one turn back on the
/// cylinder, so it swings backward and lays a second ribbon stub over the last turn. We
/// instead Hermite-interpolate with the **true spiral tangent** on the helix side (so the
/// ribbon flows out of the last turn) and a CR-style tangent on the coil side. Tangent
/// magnitudes mimic CR's `(p₂−p₀)/slope ≈ 1.6·chord` so the curve fullness matches.
fn cg_boundary_centerline(c: &RunCtx, i: usize, u: f32, n: usize) -> (Vector3f, Vector3f) {
    let p0 = c.coords[i];
    let p1 = c.coords[i + 1];
    let scale = (p1 - p0).norm().max(1e-4) * 2.0 / CR_SLOPE;
    let (m0, m1) = if c.classes[i] == SsClass::Helix {
        // helix → coil: spiral tangent leaving residue i (= end of segment i-1,i).
        let st = cg_helix_sample(c, i - 1, 1.0, n).tangent;
        let cnext = c.coords[(i + 2).min(n - 1)];
        (st * scale, (cnext - p0) * (1.0 / CR_SLOPE))
    } else {
        // coil → helix: spiral tangent entering residue i+1 (= start of segment i+1,i+2).
        let st = cg_helix_sample(c, i + 1, 0.0, n).tangent;
        let cprev = c.coords[i.saturating_sub(1)];
        ((p1 - cprev) * (1.0 / CR_SLOPE), st * scale)
    };
    let (pos, tan) = hermite(p0, m0, p1, m1, u);
    (pos, tan.normalize_or_zero())
}

/// One cross-section ring for a **CG helix-interior** segment, evaluated as an analytic
/// helix: a CR spline along the **smooth axis** (well-spaced points → no overshoot) plus
/// an analytic rotation around it (`radius·(cos φ·e1 + sin φ·e2)`, the frame/phase from
/// `cg_helix_ribbon`). The ribbon's broad face faces radially out (`normal = radial`),
/// the wide axis is the helix binormal (`tangent × radial`); the spiral tangent is the
/// axis tangent plus the circumferential term `radius·dφ`.
fn cg_helix_sample(c: &RunCtx, i: usize, u: f32, n: usize) -> Ring {
    // Clamp the axis spline to this helix's own residues — letting p0/p3 reach into the
    // flanking coil (whose `axis` is the raw backbone, off the helix axis) pulls the last
    // turn toward the coil and distorts it.
    let a1 = c.axis[i];
    let a2 = c.axis[i + 1];
    let a0 = if i > 0 && c.classes[i - 1] == SsClass::Helix { c.axis[i - 1] } else { a1 };
    let a3 = if i + 2 < n && c.classes[i + 2] == SsClass::Helix { c.axis[i + 2] } else { a2 };
    let (ac, at) = cr_eval(a0, a1, a2, a3, u);
    let tan_axis = at.normalize_or_zero();

    // Interpolate the transported frame across the segment, re-orthogonalize to the axis.
    let e1i = c.e1[i] * (1.0 - u) + c.e1[i + 1] * u;
    let e1u = {
        let e = e1i - tan_axis * e1i.dot(&tan_axis);
        if e.norm() < 1e-6 { c.e1[i] } else { e.normalize_or_zero() }
    };
    let e2u = tan_axis.cross(&e1u);

    let phi = c.phi[i] * (1.0 - u) + c.phi[i + 1] * u;
    let (sphi, cphi) = phi.sin_cos();
    let radial = (e1u * cphi + e2u * sphi).normalize_or_zero();
    let radius = c.radius[i] * (1.0 - u) + c.radius[i + 1] * u;
    let center = ac + radial * radius;

    // Spiral tangent = axis tangent + the circumferential term (d/du of the offset).
    let dphi = c.phi[i + 1] - c.phi[i];
    let circ = -e1u * sphi + e2u * cphi;
    let tangent = (at + circ * (radius * dphi)).normalize_or_zero();
    let width = tangent.cross(&radial).normalize_or_zero();

    Ring {
        center,
        tangent,
        width,
        normal: radial,
        // Taper toward the coil near the helix ends so the ribbon blends into the tube.
        hw: cg_res_width(c, i) * (1.0 - u) + cg_res_width(c, i + 1) * u,
        ht: c.shape.ribbon_thickness,
        color: lerp_color(c.run[i].color, c.run[i + 1].color, u),
    }
}

fn sample(c: &RunCtx, i: usize, u: f32) -> Ring {
    let n = c.coords.len();
    let helix_i = c.cg && c.classes[i] == SsClass::Helix;
    let helix_j = c.cg && c.classes[i + 1] == SsClass::Helix;
    // CG helix interior: evaluate the centerline as an **analytic helix** on the smooth
    // axis instead of CR-splining the surface control points (only ~3.7 per turn, so CR
    // overshoots and the turns collide).
    if helix_i && helix_j {
        return cg_helix_sample(c, i, u, n);
    }
    // The remaining work needs a centerline + tangent. A CG helix↔coil **boundary** uses
    // a Hermite whose helix-side tangent is the true spiral tangent (so the ribbon flows
    // smoothly into the coil tube rather than the CR spline swinging back over the last
    // turn — its tangent there came from a control point ~one turn back on the cylinder).
    let (center, tangent) = if helix_i || helix_j {
        cg_boundary_centerline(c, i, u, n)
    } else {
        let p0 = c.coords[i.saturating_sub(1)];
        let p1 = c.coords[i];
        let p2 = c.coords[i + 1];
        let p3 = c.coords[(i + 2).min(n - 1)];
        let (center, tan) = cr_eval(p0, p1, p2, p3, u);
        (center, tan.normalize_or_zero())
    };

    // Interpolated orientation reference + its tangent-perpendicular partner. All
    // mutually ⟂ (the reference need not be exactly ⟂ tangent; `cross` is ⟂ both).
    // All-atom: the carbonyl reference is the **wide** axis (width=reference). CG: the
    // SC1 reference is the **thin** axis (radial in a helix), so the axes swap — width
    // = tangent × reference — else the helix ribbon shows its edge and screws.
    let reference = (c.perps[i] * (1.0 - u) + c.perps[i + 1] * u).normalize_or_zero();
    let cross = tangent.cross(&reference).normalize_or_zero();
    // CG: `reference` is the radial (thin) axis, so the broad face faces outward like
    // the all-atom carbonyl ribbon → width = tangent × reference. All-atom: the
    // carbonyl `reference` is already the wide axis.
    let (perp, normal) = if c.cg { (cross, reference) } else { (reference, cross) };

    let (_, ht_a) = c.shape.dims(c.classes[i]);
    let (_, ht_b) = c.shape.dims(c.classes[i + 1]);
    let ht = ht_a * (1.0 - u) + ht_b * u;
    // Arrowhead-aware ribbon half-width (β-strand barbs + taper to a point); see
    // `width_at`. A CG helix↔coil boundary instead uses the helix-end-tapered width so
    // the ribbon blends smoothly into the coil tube (no arrows there).
    let hw = if helix_i || helix_j {
        cg_res_width(c, i) * (1.0 - u) + cg_res_width(c, i + 1) * u
    } else {
        width_at(c, i as f32 + u)
    };

    Ring {
        center,
        tangent,
        width: perp,
        normal,
        hw,
        ht,
        color: lerp_color(c.run[i].color, c.run[i + 1].color, u),
    }
}

/// Turn the list of rings into a triangle mesh (ribbon body + end caps).
/// `owner[i]` is the source residue of ring `i`: its `resindex` and trace atom are
/// stamped onto every vertex of that ring (and the adjacent end cap) into
/// `mesh.vert_res` / `mesh.vert_atom`.
#[cfg(test)]
fn emit(rings: &[Ring], owner: &[&Residue], bevel_height: f32, mesh: &mut MeshData) {
    emit_windows(rings, owner, bevel_height, &[], false, STEPS, mesh);
}

fn emit_windows(rings: &[Ring], owner: &[&Residue], bevel_height: f32, windows: &[RibbonWindow], membrane: bool, steps: usize, mesh: &mut MeshData) {
    // Duplicate face endpoints for sharp ridge normals. Keep the same topology
    // throughout a run, including coils and transitions, for trajectory updates.
    let bevel_height = if bevel_height.is_finite() { bevel_height.max(0.0) } else { 0.0 };
    let edge_ridges = bevel_height > 0.0;
    let ring_size = if edge_ridges { 2 * RING } else { RING };
    let base = mesh.vertices.len() as u32;
    // Windows have disjoint longitudinal spans. Index them by spline strip so
    // clipping stays linear in the size of the ribbon.
    let profiles: Vec<_> = windows.iter().map(|w| membrane.then(|| MembraneProfile::new(w, rings, steps))).collect();
    let mut strip_windows = vec![None; rings.len() - 1];
    for (window, profile) in windows.iter().zip(&profiles) {
        let start = (window.min[0] * steps as f32).floor() as usize;
        let end = ((window.max[0] * steps as f32).ceil() as usize).min(strip_windows.len());
        for slot in strip_windows.iter_mut().take(end).skip(start) { *slot = Some((window, profile.as_ref())); }
    }

    for (ri, r) in rings.iter().enumerate() {
        // A flat ribbon (helix/sheet: half-thickness ≪ half-width) is shaded as a true
        // **flat tape**: the two broad faces get a constant ±normal so they read flat,
        // and only the thin edge tips get the side normal (a crisp edge). An elliptical
        // normal here instead fans ~180° across the broad face → it shades like a domed
        // lens, which is what made foreshortened helix turns look like solid blobs.
        // Round cross-sections (coil tube: thickness ≈ width) keep the smooth ellipse.
        let flat = r.ht < 0.6 * r.hw;
        for vertex in 0..ring_size {
            let k = if edge_ridges {
                (vertex / 2 + vertex % 2) % RING
            } else {
                vertex
            };
            let theta = std::f32::consts::TAU * k as f32 / RING as f32;
            let (s, c) = theta.sin_cos();
            let mut offset = r.width * (r.hw * c) + r.normal * (r.ht * s);
            let mut nrm = if flat {
                if s > 1e-4 {
                    r.normal
                } else if s < -1e-4 {
                    -r.normal
                } else {
                    r.width * c.signum() // edge tip
                }
            } else {
                (r.width * (c / r.hw.max(1e-4)) + r.normal * (s / r.ht.max(1e-4)))
                    .normalize_or_zero()
            };
            if edge_ridges && owner[ri].class != SsClass::Coil {
                let (x, y) = ridge_point(r, k, bevel_height);
                offset = r.width * x + r.normal * y;
                let face = vertex / 2;
                let (ax, ay) = ridge_point(r, face, bevel_height);
                let (bx, by) = ridge_point(r, (face + 1) % RING, bevel_height);
                nrm = (r.width * (by - ay) - r.normal * (bx - ax)).normalize_or_zero();
            }
            mesh.vertices.push(MeshVertex {
                pos: (r.center + offset).to_array(),
                normal: nrm.to_array(),
                color: r.color,
                mat: 0,
            });
            mesh.vert_res.push(owner[ri].resindex as u32);
            mesh.vert_atom.push(owner[ri].trace);
        }
    }

    // Quad strip between consecutive rings.
    for r in 0..rings.len() - 1 {
        let a0 = base + (r * ring_size) as u32;
        let b0 = base + ((r + 1) * ring_size) as u32;
        for k in (0..ring_size).step_by(if edge_ridges { 2 } else { 1 }) {
            let k2 = (k + 1) % ring_size;
            let a = a0 + k as u32;
            let b = a0 + k2 as u32;
            let c = b0 + k2 as u32;
            let d = b0 + k as u32;
            if let Some((window, profile)) = strip_windows[r] {
                cut_window_quad(mesh, [a, b, c, d], [&rings[r], &rings[r + 1]],
                    r, steps, edge_ridges, k / if edge_ridges { 2 } else { 1 }, window, profile);
            } else {
                mesh.indices.extend_from_slice(&[a, b, c, a, c, d]);
            }
        }
    }

    // Flat end caps (fan around a center vertex).
    add_cap(
        mesh,
        rings.first().unwrap(),
        owner[0],
        base,
        ring_size,
        true,
    );
    let last_base = base + ((rings.len() - 1) * ring_size) as u32;
    add_cap(
        mesh,
        rings.last().unwrap(),
        owner[rings.len() - 1],
        last_base,
        ring_size,
        false,
    );
}

/// A vertex in ribbon coordinates, with the matching point on the lower face.
/// Clipping the existing triangles preserves the original spline surface.
#[derive(Clone)]
struct WindowVertex {
    uv: [f32; 2],
    pos: Vector3f,
    bottom: Vector3f,
    normal: Vector3f,
    color: u32,
    residue: u32,
    atom: u32,
    /// Clipping planes this vertex lies on. Shared bits identify real hole
    /// edges without confusing nearby triangle seams with short corner edges.
    boundary_planes: u32,
}

impl WindowVertex {
    fn mix(&self, other: &Self, t: f32) -> Self {
        let owner = if t < 0.5 { self } else { other };
        Self {
            uv: [self.uv[0] * (1.0 - t) + other.uv[0] * t,
                 self.uv[1] * (1.0 - t) + other.uv[1] * t],
            pos: self.pos * (1.0 - t) + other.pos * t,
            bottom: self.bottom * (1.0 - t) + other.bottom * t,
            normal: self.normal * (1.0 - t) + other.normal * t,
            color: lerp_color(self.color, other.color, t),
            residue: owner.residue, atom: owner.atom,
            boundary_planes: self.boundary_planes & other.boundary_planes,
        }
    }
}

/// An opening in spline coordinates. Physical width coordinates let the
/// triangular opening retain its shape as the surrounding arrow widens.
struct RibbonWindow {
    boundary: Vec<[f32; 2]>,
    pieces: Vec<WindowPiece>,
    min: [f32; 2],
    max: [f32; 2],
}

impl RibbonWindow {
    fn new(boundary: Vec<[f32; 2]>) -> Self {
        let mut min = [f32::INFINITY; 2];
        let mut max = [f32::NEG_INFINITY; 2];
        for p in &boundary {
            for axis in 0..2 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
        let pieces = window_pieces(&boundary);
        Self { boundary, pieces, min, max }
    }
}

struct WindowPiece {
    boundary: Vec<[f32; 2]>,
    wall_edges: u32,
}

/// Decompose a simple counterclockwise outline into convex pieces. Only the
/// original perimeter gets walls; shared partition edges remain open.
fn window_pieces(boundary: &[[f32; 2]]) -> Vec<WindowPiece> {
    let convex = |ids: &[usize]| (0..ids.len()).all(|i| {
        window_distance(boundary[ids[(i + 2) % ids.len()]], boundary[ids[i]],
            boundary[ids[(i + 1) % ids.len()]]) >= 0.0
    });
    let all: Vec<_> = (0..boundary.len()).collect();
    let mut polygons = Vec::new();
    if all.len() <= 32 && convex(&all) {
        polygons.push(all);
    } else {
        let mut remaining = all;
        while remaining.len() > 3 {
            let ear = (0..remaining.len()).find(|&i| {
                let ids = [remaining[(i + remaining.len() - 1) % remaining.len()],
                    remaining[i], remaining[(i + 1) % remaining.len()]];
                if window_distance(boundary[ids[2]], boundary[ids[0]], boundary[ids[1]]) <= 0.0 { return false; }
                !remaining.iter().any(|j| !ids.contains(j) && (0..3).all(|k| {
                    window_distance(boundary[*j], boundary[ids[k]], boundary[ids[(k + 1) % 3]]) >= 0.0
                }))
            }).expect("rounded window outline must be simple");
            polygons.push(vec![remaining[(ear + remaining.len() - 1) % remaining.len()],
                remaining[ear], remaining[(ear + 1) % remaining.len()]]);
            remaining.remove(ear);
        }
        polygons.push(remaining);
        // Merge adjacent triangles to keep per-frame clipping inexpensive.
        'merge: loop {
            for a in 0..polygons.len() {
                for b in a + 1..polygons.len() {
                    let (p, q) = (&polygons[a], &polygons[b]);
                    for i in 0..p.len() {
                        for j in 0..q.len() {
                            if p[i] != q[(j + 1) % q.len()] || p[(i + 1) % p.len()] != q[j] { continue; }
                            let joined: Vec<_> = (0..p.len()).map(|k| p[(i + 1 + k) % p.len()])
                                .chain((1..q.len() - 1).map(|k| q[(j + 1 + k) % q.len()])).collect();
                            if joined.len() <= 32 && convex(&joined) {
                                polygons[a] = joined;
                                polygons.remove(b);
                                continue 'merge;
                            }
                        }
                    }
                }
            }
            break;
        }
    }
    polygons.into_iter().map(|ids| {
        let wall_edges = (0..ids.len()).fold(0, |mask, i| {
            if (ids[i] + 1) % boundary.len() == ids[(i + 1) % ids.len()] { mask | (1 << i) } else { mask }
        });
        WindowPiece { boundary: ids.iter().map(|&i| boundary[i]).collect(), wall_edges }
    }).collect()
}

fn ribbon_windows(c: &RunCtx, rings: &[Ring], ext_lo: usize, ext_hi: usize) -> Vec<RibbonWindow> {
    let steps = c.shape.steps;
    let mut windows = Vec::new();
    let n = c.classes.len();
    for i in ext_lo..n - 1 - ext_hi {
        if c.classes[i] == SsClass::Coil || c.classes[i] != c.classes[i + 1] { continue; }
        let arrow = c.strands.iter().copied().find(|&(base, tip)| {
            let midpoint = i as f32 + 0.5;
            midpoint >= base && midpoint < tip
        });
        let in_arrow = arrow.is_some();
        // Keep the broad base just inside the sampled barb and extend the
        // apex toward the arrow tip. Scale its length and base width together
        // so the triangle sides follow the arrow's taper. A Cα boundary must
        // not truncate the triangular outline.
        let (lo, hi) = if let Some((base, tip)) = arrow {
            let after_barb = (base * steps as f32).ceil() / steps as f32 + 0.02;
            let lo = (i as f32 + 0.22).max(after_barb);
            // Move the head–stem junction forward while retaining the apex.
            (lo + 0.10, (lo + 0.48 * (tip - lo)).min(tip - 0.25))
        } else {
            (i as f32 + 0.12, i as f32 + 0.88)
        };
        if hi - lo < 0.25 { continue; }
        let (first, last) = if in_arrow {
            (i * steps, (i + 1) * steps)
        } else {
            ((lo * steps as f32).floor() as usize, (hi * steps as f32).ceil() as usize)
        };
        let span = &rings[first..=last];
        if span.iter().any(|r| r.hw <= 2.0 * r.ht) { continue; }
        let width = span.iter().map(|r| r.hw).fold(f32::INFINITY, f32::min);
        let boundary = if in_arrow {
            // Size the base from the head at the opening, not from the narrow
            // shaft elsewhere in this residue interval.
            let head_width = 0.48 * width_at(c, lo);
            let stem_lo = (lo - 0.40).max(i as f32 + 0.10);
            let stem_width = (head_width * 0.55).min(width * 0.48);
            rounded_stem_arrow_window(stem_lo, lo, hi, head_width, stem_width)
        } else {
            window_boundary(lo, hi, width)
        };
        windows.push(RibbonWindow::new(boundary));
    }
    windows
}

#[cfg(test)]
fn rounded_arrow_window(lo: f32, hi: f32, half_width: f32) -> Vec<[f32; 2]> {
    rounded_window_outline(&[[lo, half_width], [lo, -half_width], [hi, 0.0]])
}

fn rounded_stem_arrow_window(stem_lo: f32, lo: f32, hi: f32, half_width: f32, stem_width: f32) -> Vec<[f32; 2]> {
    rounded_window_outline(&[
        [lo, half_width], [lo, stem_width], [stem_lo, stem_width],
        [stem_lo, -stem_width], [lo, -stem_width], [lo, -half_width], [hi, 0.0],
    ])
}

fn rounded_window_outline(corners: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut points = Vec::with_capacity(corners.len() * 7);
    for i in 0..corners.len() {
        let corner = corners[i];
        let prev = corners[(i + corners.len() - 1) % corners.len()];
        let next = corners[(i + 1) % corners.len()];
        let start = [corner[0] * 0.92 + prev[0] * 0.08, corner[1] * 0.92 + prev[1] * 0.08];
        let end = [corner[0] * 0.92 + next[0] * 0.08, corner[1] * 0.92 + next[1] * 0.08];
        for step in 0..=6 {
            let t = step as f32 / 6.0;
            let a = (1.0 - t) * (1.0 - t);
            let b = 2.0 * t * (1.0 - t);
            let d = t * t;
            points.push([a * start[0] + b * corner[0] + d * end[0],
                         a * start[1] + b * corner[1] + d * end[1]]);
        }
    }
    points
}

fn window_boundary(lo: f32, hi: f32, width: f32) -> Vec<[f32; 2]> {
    // Counterclockwise rounded rectangle in (residue coordinate, physical width).
    // The straight sections leave bridges at each Cα and rails at both edges.
    let mut points = Vec::with_capacity(24);
    for (u, x, start) in [(hi - 0.09, 0.32, 0.0_f32), (lo + 0.09, 0.32, 90.0),
                           (lo + 0.09, -0.32, 180.0), (hi - 0.09, -0.32, 270.0)] {
        for step in 0..=5 {
            let angle = (start + step as f32 * 18.0).to_radians();
            points.push([u + 0.09 * angle.cos(), width * (x + 0.16 * angle.sin())]);
        }
    }
    points
}

fn window_distance(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])
}

fn window_clip(poly: &[WindowVertex], a: [f32; 2], b: [f32; 2], plane: usize, inside: bool) -> Vec<WindowVertex> {
    let mut out = Vec::new();
    if poly.is_empty() { return out; }
    let mut prev = poly.last().unwrap();
    let sign = if inside { 1.0 } else { -1.0 };
    let mut prev_d = sign * window_distance(prev.uv, a, b);
    for next in poly {
        let next_d = sign * window_distance(next.uv, a, b);
        if (prev_d >= 0.0) != (next_d >= 0.0) {
            let mut intersection = prev.mix(next, prev_d / (prev_d - next_d));
            intersection.boundary_planes |= 1 << plane;
            out.push(intersection);
        }
        if next_d >= 0.0 {
            let mut vertex = next.clone();
            if next_d == 0.0 { vertex.boundary_planes |= 1 << plane; }
            out.push(vertex);
        }
        prev = next;
        prev_d = next_d;
    }
    out
}

fn push_window_vertex(mesh: &mut MeshData, v: &WindowVertex, pos: Vector3f, normal: Vector3f) -> u32 {
    let index = mesh.vertices.len() as u32;
    mesh.vertices.push(MeshVertex { pos: pos.to_array(), normal: normal.normalize_or_zero().to_array(), color: v.color, mat: 0 });
    mesh.vert_res.push(v.residue);
    mesh.vert_atom.push(v.atom);
    index
}

fn emit_window_polygon(mesh: &mut MeshData, poly: &[WindowVertex]) {
    if poly.len() < 3 { return; }
    let base = mesh.vertices.len() as u32;
    for v in poly { push_window_vertex(mesh, v, v.pos, v.normal); }
    for i in 1..poly.len() - 1 {
        if (poly[i].pos - poly[0].pos).cross(&(poly[i + 1].pos - poly[0].pos)).norm_squared() > 1e-18 {
            mesh.indices.extend_from_slice(&[base, base + i as u32, base + i as u32 + 1]);
        }
    }
}

/// Distances are measured in nm, using one longitudinal scale for the whole
/// window so adjacent spline strips and convex pieces share exactly one bevel.
struct MembraneProfile {
    boundary: Vec<[f32; 2]>,
    origin: [f32; 2],
    u_scale: f32,
    bevel: f32,
}

impl MembraneProfile {
    fn new(window: &RibbonWindow, rings: &[Ring], steps: usize) -> Self {
        let start = (window.min[0] * steps as f32).floor() as usize;
        let end = ((window.max[0] * steps as f32).ceil() as usize).min(rings.len() - 1);
        let length: f32 = rings[start..=end].windows(2).map(|r| (r[1].center - r[0].center).norm()).sum();
        let u_scale = (length * steps as f32 / (end - start).max(1) as f32).max(1e-5);
        let width = window.max[1] - window.min[1];
        // Leave a broad thin center, including inside the narrower arrow stem.
        let bevel = (width * 0.22).min((window.max[0] - window.min[0]) * u_scale * 0.22).max(1e-6);
        let origin = window.min;
        let boundary = window.boundary.iter().map(|p| [(p[0] - origin[0]) * u_scale, p[1] - origin[1]]).collect();
        Self { boundary, origin, u_scale, bevel }
    }

    /// Fraction of the half-thickness removed and its UV gradient. Smoothstep
    /// gives zero slope at both the original surface and the thin membrane.
    fn recess(&self, uv: [f32; 2]) -> (f32, [f32; 2]) {
        let p = [(uv[0] - self.origin[0]) * self.u_scale, uv[1] - self.origin[1]];
        let mut distance2 = f32::INFINITY;
        let mut delta = [0.0; 2];
        for i in 0..self.boundary.len() {
            let a = self.boundary[i];
            let b = self.boundary[(i + 1) % self.boundary.len()];
            let edge = [b[0] - a[0], b[1] - a[1]];
            let len2 = edge[0] * edge[0] + edge[1] * edge[1];
            let t = (((p[0] - a[0]) * edge[0] + (p[1] - a[1]) * edge[1]) / len2.max(1e-20)).clamp(0.0, 1.0);
            let d = [p[0] - a[0] - t * edge[0], p[1] - a[1] - t * edge[1]];
            let d2 = d[0] * d[0] + d[1] * d[1];
            if d2 < distance2 { distance2 = d2; delta = d; }
        }
        let distance = distance2.sqrt();
        let t = (distance / self.bevel).clamp(0.0, 1.0);
        // Six percent of the original thickness remains: two distinct faces,
        // with no coplanar overlap or vertical wall through the membrane.
        let depth = 0.94 * t * t * (3.0 - 2.0 * t);
        let slope = 0.94 * 6.0 * t * (1.0 - t) / (self.bevel * distance.max(1e-12));
        (depth, [slope * delta[0] * self.u_scale, slope * delta[1]])
    }
}

fn emit_membrane_polygon(mesh: &mut MeshData, poly: &[WindowVertex], source: &[WindowVertex], profile: &MembraneProfile) {
    // A shared UV grid resolves the curved bevel and gives matching samples
    // across triangle, ring and convex-partition seams, including concave arrows.
    let spacing = [profile.bevel / (3.0 * profile.u_scale), profile.bevel / 3.0];
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for v in poly {
        for axis in 0..2 { min[axis] = min[axis].min(v.uv[axis]); max[axis] = max[axis].max(v.uv[axis]); }
    }
    let first: [i32; 2] = std::array::from_fn(|i| ((min[i] - profile.origin[i]) / spacing[i]).floor() as i32);
    let last: [i32; 2] = std::array::from_fn(|i| ((max[i] - profile.origin[i]) / spacing[i]).ceil() as i32);
    let a = &source[0];
    let b = &source[1];
    let c = &source[2];
    let (bu, bv) = (b.uv[0] - a.uv[0], b.uv[1] - a.uv[1]);
    let (cu, cv) = (c.uv[0] - a.uv[0], c.uv[1] - a.uv[1]);
    let det = bu * cv - bv * cu;
    if det.abs() < 1e-14 { return; }
    let du = ((b.pos - a.pos) * cv - (c.pos - a.pos) * bv) / det;
    let dv = ((c.pos - a.pos) * bu - (b.pos - a.pos) * cu) / det;
    let cross = du.cross(&dv);
    let norm2 = cross.norm_squared();
    if norm2 < 1e-20 { return; }
    let dual_u = dv.cross(&cross) / norm2;
    let dual_v = cross.cross(&du) / norm2;
    let displace = |v: &mut WindowVertex| {
        let (depth, gradient) = profile.recess(v.uv);
        let half = (v.pos - v.bottom) * 0.5;
        v.pos -= half * depth;
        v.normal = (v.normal + (dual_u * gradient[0] + dual_v * gradient[1]) * half.dot(&v.normal)).normalize_or_zero();
    };
    for u in first[0]..last[0] {
        for x in first[1]..last[1] {
            let lo = [profile.origin[0] + u as f32 * spacing[0], profile.origin[1] + x as f32 * spacing[1]];
            let hi = [profile.origin[0] + (u + 1) as f32 * spacing[0], profile.origin[1] + (x + 1) as f32 * spacing[1]];
            let corners = [lo, [hi[0], lo[1]], hi, [lo[0], hi[1]]];
            let mut cell = poly.to_vec();
            for i in 0..4 {
                cell = window_clip(&cell, corners[i], corners[(i + 1) % 4], i, true);
                if cell.len() < 3 { break; }
            }
            if cell.len() < 3 { continue; }
            let mut center = cell[0].clone();
            for (i, v) in cell.iter().enumerate().skip(1) { center = center.mix(v, 1.0 / (i + 1) as f32); }
            displace(&mut center);
            for v in &mut cell { displace(v); }
            let base = push_window_vertex(mesh, &center, center.pos, center.normal);
            for v in &cell { push_window_vertex(mesh, v, v.pos, v.normal); }
            for i in 0..cell.len() {
                let next = (i + 1) % cell.len();
                if (cell[i].pos - center.pos).cross(&(cell[next].pos - center.pos)).norm_squared() > 1e-18 {
                    mesh.indices.extend_from_slice(&[base, base + 1 + i as u32, base + 1 + next as u32]);
                }
            }
        }
    }
}

fn cut_window_quad(mesh: &mut MeshData, ids: [u32; 4], rings: [&Ring; 2], step: usize, steps: usize, ridges: bool, face: usize, window: &RibbonWindow, membrane: Option<&MembraneProfile>) {
    let top = if ridges { face < 5 } else { face < RING / 2 };
    let vertices: Vec<_> = ids.iter().enumerate().map(|(i, &id)| {
        let r = rings[usize::from(i >= 2)];
        let v = &mesh.vertices[id as usize];
        let pos = Vector3f::from(v.pos);
        // The orientation axes can be slightly nonorthogonal, so obtain the
        // exact profile coordinates rather than projecting world positions.
        let k = (face + usize::from(i == 1 || i == 2)) % RING;
        let (x, y) = if ridges {
            ridge_point(r, k, 0.0) // ridge heights do not change profile x
        } else {
            let (s, c) = (std::f32::consts::TAU * k as f32 / RING as f32).sin_cos();
            (r.hw * c, r.ht * s)
        };
        WindowVertex {
            uv: [(step + usize::from(i >= 2)) as f32 / steps as f32, x],
            pos, bottom: pos - r.normal * (2.0 * y), normal: Vector3f::from(v.normal),
            color: v.color, residue: mesh.vert_res[id as usize], atom: mesh.vert_atom[id as usize],
            boundary_planes: 0,
        }
    }).collect();
    // Most quads are outside the window's bounding rectangle.
    if step as f32 / steps as f32 >= window.max[0] || (step + 1) as f32 / steps as f32 <= window.min[0]
        || vertices.iter().all(|v| v.uv[1] >= window.max[1])
        || vertices.iter().all(|v| v.uv[1] <= window.min[1]) {
        mesh.indices.extend_from_slice(&[ids[0], ids[1], ids[2], ids[0], ids[2], ids[3]]);
        return;
    }
    // Mirror the diagonal on the lower face so inner walls meet both surfaces.
    let triangles = if top { [[0, 1, 2], [0, 2, 3]] } else { [[0, 1, 3], [1, 2, 3]] };
    for triangle in triangles {
        let source: Vec<_> = triangle.iter().map(|&i| vertices[i].clone()).collect();
        let mut exterior = vec![source.clone()];
        for piece in &window.pieces {
            let boundary = &piece.boundary;
            let mut next_exterior = Vec::new();
            for mut remaining in exterior {
                for vertex in &mut remaining { vertex.boundary_planes = 0; }
                for i in 0..boundary.len() {
                    let a = boundary[i];
                    let b = boundary[(i + 1) % boundary.len()];
                    let outside = window_clip(&remaining, a, b, i, false);
                    if outside.len() >= 3 { next_exterior.push(outside); }
                    remaining = window_clip(&remaining, a, b, i, true);
                    if remaining.len() < 3 { break; }
                }
                if remaining.len() < 3 { continue; }
                // Adjacent pieces can touch along an edge without sharing
                // area. Such degenerate intersections must not emit walls.
                let origin = remaining[0].uv;
                let area: f64 = (1..remaining.len() - 1).map(|j| {
                    let a = remaining[j].uv;
                    let b = remaining[j + 1].uv;
                    (a[0] as f64 - origin[0] as f64) * (b[1] as f64 - origin[1] as f64)
                        - (a[1] as f64 - origin[1] as f64) * (b[0] as f64 - origin[0] as f64)
                }).sum();
                if area.abs() < 1e-12 { continue; }
                if let Some(profile) = membrane {
                    emit_membrane_polygon(mesh, &remaining, &source, profile);
                    continue;
                }
                if !top { continue; }
                // Only edges on the hole boundary need walls; triangle and ring seams
                // inside the opening are deliberately excluded.
                for i in 0..remaining.len() {
                    let a = &remaining[i];
                    let b = &remaining[(i + 1) % remaining.len()];
                    if (b.pos - a.pos).norm_squared() < 1e-16 { continue; }
                    if a.boundary_planes & b.boundary_planes & piece.wall_edges == 0 { continue; }
                    let normal = (b.pos - a.pos).cross(&(a.pos - a.bottom)).normalize_or_zero();
                    let ia = push_window_vertex(mesh, a, a.pos, normal);
                    let ib = push_window_vertex(mesh, a, a.bottom, normal);
                    let ic = push_window_vertex(mesh, b, b.bottom, normal);
                    let id = push_window_vertex(mesh, b, b.pos, normal);
                    mesh.indices.extend_from_slice(&[ia, ib, ic, ia, ic, id]);
                }
            }
            exterior = next_exterior;
        }
        for polygon in exterior { emit_window_polygon(mesh, &polygon); }
    }
}

/// A flat ribbon with triangular raised rails on both faces of each edge.
/// Keep the broad faces at ±ht; ridge peaks protrude beyond those surfaces.
/// Scale the rails down at sheet arrow tips and narrow helix/coil transitions.
fn ridge_point(r: &Ring, k: usize, bevel_height: f32) -> (f32, f32) {
    let ridge = (r.ht * 0.65).min(r.hw * 0.2);
    // Fade the ridge to zero at narrow arrow tips while keeping its specified
    // height over the full-width ribbon. Its width is independent of its height.
    let height = bevel_height * (r.hw / r.ht.max(1e-4)).min(1.0);
    let (w, t) = (r.hw, r.ht);
    [
        (w, t), (w - ridge, t + height), (w - 2.0 * ridge, t),
        (-w + 2.0 * ridge, t), (-w + ridge, t + height), (-w, t),
        (-w, -t), (-w + ridge, -t - height), (-w + 2.0 * ridge, -t),
        (w - 2.0 * ridge, -t), (w - ridge, -t - height), (w, -t),
    ][k]
}

fn add_cap(
    mesh: &mut MeshData,
    ring: &Ring,
    owner: &Residue,
    ring_base: u32,
    ring_size: usize,
    front: bool,
) {
    // Skip near-degenerate rings (e.g. an arrow point that lands on a run end):
    // their fan would be slivers with unstable normals and ~zero area anyway.
    if ring.hw < 1e-3 || ring.ht < 1e-3 {
        return;
    }
    let normal = if front { -ring.tangent } else { ring.tangent };
    let center_idx = mesh.vertices.len() as u32;
    mesh.vertices.push(MeshVertex {
        pos: ring.center.to_array(),
        normal: normal.to_array(),
        color: ring.color,
        mat: 0,
    });
    mesh.vert_res.push(owner.resindex as u32);
    mesh.vert_atom.push(owner.trace);
    let mut triangle = |a: u32, b: u32, c: u32| {
        if front {
            mesh.indices.extend_from_slice(&[a, c, b]);
        } else {
            mesh.indices.extend_from_slice(&[a, b, c]);
        }
    };
    if ring_size == 2 * RING && owner.class != SsClass::Coil {
        // This profile is concave: cap the rectangular body and the four raised
        // rails separately. A fan through ridge peaks would extend outside it.
        let core = [0, 2, 3, 5, 6, 8, 9, 11];
        let vertex = |k: usize| ring_base + (2 * k) as u32;
        for k in 0..core.len() {
            triangle(center_idx, vertex(core[k]), vertex(core[(k + 1) % core.len()]));
        }
        for [a, b, c] in [[0, 1, 2], [3, 4, 5], [6, 7, 8], [9, 10, 11]] {
            triangle(vertex(a), vertex(b), vertex(c));
        }
    } else {
        for k in (0..ring_size).step_by(ring_size / RING) {
            let k2 = (k + 1) % ring_size;
            triangle(center_idx, ring_base + k as u32, ring_base + k2 as u32);
        }
    }
}

//──────────────────────────────────────────────────────────────────────────────
// Math helpers
//──────────────────────────────────────────────────────────────────────────────

fn v3(p: &Pos) -> Vector3f {
    p.coords
}

/// A unit vector ⟂ to a CG run's initial tangent, to seed the coasting ribbon
/// frame (so a chain that starts mid-helix isn't degenerate). Uses the first
/// residue's SC1 direction if it has a usable perpendicular component, else an
/// arbitrary perpendicular to the tangent.
fn seed_perp(run: &[Residue]) -> Vector3f {
    let t = if run.len() > 1 { run[1].ca - run[0].ca } else { Vector3f::x() };
    let t = t.normalize_or_zero();
    let reference = run[0].o.map(|o| o - run[0].ca).unwrap_or_else(Vector3f::x);
    let mut p = reference - t * reference.dot(&t);
    if p.norm() < 1e-6 {
        p = t.cross(&Vector3f::y());
    }
    if p.norm() < 1e-6 {
        p = t.cross(&Vector3f::x());
    }
    p.normalize_or_zero()
}

/// Per-residue ribbon orientation (the **thin**/normal axis — see `sample`'s `cg`
/// swap) for a **CG** run. The all-atom carbonyl machinery doesn't transfer, so:
///
/// - **Helix**: orient the normal **radially outward from the local helix axis** so
///   the flat face always faces out (and the ribbon coils cleanly instead of
///   screwing). The outward radial is the negative curvature `2·BBᵢ − BBᵢ₋₁ − BBᵢ₊₁`
///   (the chord midpoint sits toward the axis, so `BBᵢ` minus it points out),
///   projected ⟂ the **local axis direction** (a windowed tangent `BBᵢ₊₂ − BBᵢ₋₂`)
///   to strip the axial component. It rotates with the helix — that's intended.
/// - **Sheet**: the SC1 side-chain ≈ the sheet normal; use it, flipped to stay
///   consistent across the strand's alternating side chains.
/// - **Coil**: a tube (orientation invisible) — just parallel-transport for smoothness.
fn cg_perps(run: &[Residue], classes: &[SsClass]) -> Vec<Vector3f> {
    let n = run.len();
    let mut perps = vec![Vector3f::zeros(); n];
    let transport = |v: Vector3f, axis: Vector3f| (v - axis * v.dot(&axis)).normalize_or_zero();
    let mut prev = seed_perp(run);
    for i in 0..n {
        let ca = run[i].ca;
        let prev_ca = run[i.saturating_sub(1)].ca;
        let next_ca = run[(i + 1).min(n - 1)].ca;
        let mut cur = match classes[i] {
            SsClass::Helix => {
                // Fit the **local helix axis** over a window of ~one turn: the axis
                // direction is the windowed tangent and a point on it is the window
                // **centroid** (which sits on the axis once the window spans a turn).
                // The ribbon normal is the outward radial `BBᵢ − axis point` ⟂ the
                // axis — the flat face faces out and the ribbon coils cleanly. Built
                // from the smooth centroid (not per-residue curvature), so the radial
                // varies smoothly and points consistently outward → no sign flips, no
                // pinches, no continuity hacks needed.
                //
                // Clamp the window to **this helix's own residues** — letting it bleed
                // into the flanking coil skews the centroid off the axis and the radial
                // tilts, so the ribbon splays/“unwidens” at the helix ends.
                const W: usize = 7;
                let mut rs = i;
                while rs > 0 && classes[rs - 1] == SsClass::Helix {
                    rs -= 1;
                }
                let mut re = i;
                while re + 1 < n && classes[re + 1] == SsClass::Helix {
                    re += 1;
                }
                let lo = i.saturating_sub(W).max(rs);
                let hi = (i + W).min(re);
                let dir = (run[hi].ca - run[lo].ca).normalize_or_zero();
                let mut centroid = Vector3f::zeros();
                for r in &run[lo..=hi] {
                    centroid += r.ca;
                }
                centroid /= (hi - lo + 1) as f32;
                let radial = ca - centroid;
                let r = (radial - dir * radial.dot(&dir)).normalize_or_zero();
                let coast = transport(prev, dir);
                if r.norm() < 1e-4 {
                    coast
                } else {
                    // A *pure* radial normal tracks the helix at ~100°/residue, which
                    // reads as a candy-twist (and is spiky where the centroid is noisy).
                    // So blend mostly the **parallel-transported** (minimal-twist, smooth
                    // like the all-atom ribbon) frame with a light radial **anchor** that
                    // keeps the flat face biased outward instead of drifting to an
                    // arbitrary roll. `A` = the radial-anchor weight.
                    const A: f32 = 1.0;
                    (r * A + coast * (1.0 - A)).normalize_or_zero()
                }
            }
            SsClass::Sheet => {
                // SC1 ≈ the sheet normal; flip to stay consistent across the strand's
                // alternating side chains.
                let t = (next_ca - prev_ca).normalize_or_zero();
                let s = run[i].o.map(|o| o - ca).unwrap_or(prev);
                let mut nrm = (s - t * s.dot(&t)).normalize_or_zero();
                if nrm.norm() < 1e-6 {
                    nrm = transport(prev, t);
                }
                if nrm.dot(&prev) < 0.0 {
                    nrm = -nrm;
                }
                nrm
            }
            SsClass::Coil => {
                // A tube — orientation is invisible; just keep the frame smooth.
                let t = (next_ca - prev_ca).normalize_or_zero();
                transport(prev, t)
            }
        };
        if cur.norm() < 1e-6 {
            cur = if prev.norm() > 1e-6 { prev } else { seed_perp(run) };
        }
        perps[i] = cur;
        prev = cur;
    }
    perps
}

/// Two small conveniences nalgebra's `Vector3` doesn't provide, used by the
/// spline/cross-section math: a zero-safe normalize and a plain `[f32; 3]`.
trait Vec3Ext {
    fn normalize_or_zero(self) -> Vector3f;
    fn to_array(self) -> [f32; 3];
}

impl Vec3Ext for Vector3f {
    fn normalize_or_zero(self) -> Vector3f {
        self.try_normalize(1e-9).unwrap_or_else(Vector3f::zeros)
    }
    fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }
}

/// Evaluate VMD's modified Catmull-Rom (slope `CR_SLOPE`) on the segment from
/// `p1` to `p2`, returning (position, tangent) at `w ∈ [0,1]`. Interpolates the
/// control points; the slope controls loop fullness. Matches VMD's
/// `create_modified_CR_spline_basis` + `make_spline_interpolation`.
fn cr_eval(p0: Vector3f, p1: Vector3f, p2: Vector3f, p3: Vector3f, w: f32) -> (Vector3f, Vector3f) {
    let is = 1.0 / CR_SLOPE;
    let q0 = p0 * (-is) + p1 * (2.0 - is) + p2 * (is - 2.0) + p3 * is; // w³
    let q1 = p0 * (2.0 * is) + p1 * (is - 3.0) + p2 * (3.0 - 2.0 * is) + p3 * (-is); // w²
    let q2 = p0 * (-is) + p2 * is; // w¹
    let q3 = p1; // w⁰
    let pos = ((q0 * w + q1) * w + q2) * w + q3;
    let tan = (q0 * (3.0 * w) + q1 * 2.0) * w + q2;
    (pos, tan)
}

fn lerp_color(a: u32, b: u32, t: f32) -> u32 {
    let mix = |sa: u32, sb: u32| -> u32 {
        let fa = sa as f32;
        let fb = sb as f32;
        (fa + (fb - fa) * t).round().clamp(0.0, 255.0) as u32
    };
    let chan = |c: u32, sh: u32| (c >> sh) & 0xff;
    mix(chan(a, 0), chan(b, 0))
        | (mix(chan(a, 8), chan(b, 8)) << 8)
        | (mix(chan(a, 16), chan(b, 16)) << 16)
        | (0xff << 24)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_mesh_equal(a: &MeshData, b: &MeshData) {
        assert_eq!(bytemuck::cast_slice::<_,u8>(&a.vertices), bytemuck::cast_slice::<_,u8>(&b.vertices));
        assert_eq!(a.indices, b.indices);
        assert_eq!(a.vert_res, b.vert_res);
        assert_eq!(a.vert_atom, b.vert_atom);
    }

    #[test]
    fn window_walls_cover_only_the_cutout_perimeter() {
        // A flat broad face makes the expected wall area exact: perimeter ×
        // thickness. Extra walls along triangle/ring seams increase this area.
        // Large residue indices exercise the precision of spline coordinates.
        for residue in [0, 100, 1000] {
            for boundary in [
                rounded_arrow_window(residue as f32 + 0.12, residue as f32 + 0.88, 0.072),
                rounded_stem_arrow_window(residue as f32 + 0.12, residue as f32 + 0.4,
                    residue as f32 + 0.88, 0.072, 0.036),
                window_boundary(residue as f32 + 0.12, residue as f32 + 0.88, 0.15),
            ] {
                let window = RibbonWindow::new(boundary);
                let mut mesh = MeshData::default();
                for step in 0..STEPS {
                    let rings: Vec<_> = [step, step + 1].into_iter().map(|s| Ring {
                        center: Vector3f::new(0.0, 0.0, s as f32 / STEPS as f32),
                        tangent: Vector3f::z(), width: Vector3f::x(), normal: Vector3f::y(),
                        hw: 0.15, ht: 0.03, color: u32::MAX,
                    }).collect();
                    let mut ids = [0; 4];
                    for (i, (r, k)) in [(0, 2), (0, 3), (1, 3), (1, 2)].into_iter().enumerate() {
                        let (x, y) = ridge_point(&rings[r], k, 0.0);
                        ids[i] = mesh.vertices.len() as u32;
                        mesh.vertices.push(MeshVertex {
                            pos: (rings[r].center + Vector3f::new(x, y, 0.0)).to_array(),
                            normal: [0.0, 1.0, 0.0], color: u32::MAX, mat: 0,
                        });
                        mesh.vert_res.push(residue as u32);
                        mesh.vert_atom.push(42);
                    }
                    cut_window_quad(&mut mesh, ids, [&rings[0], &rings[1]],
                        residue * STEPS + step, STEPS, true, 2, &window, None);
                }
                let perimeter: f32 = (0..window.boundary.len()).map(|i| {
                    let a = window.boundary[i];
                    let b = window.boundary[(i + 1) % window.boundary.len()];
                    (b[0] - a[0]).hypot(b[1] - a[1])
                }).sum();
                let area: f32 = mesh.indices.chunks_exact(3).filter_map(|tri| {
                    let a = mesh.vertices[tri[0] as usize];
                    if a.normal[1].abs() > 0.1 { return None; }
                    let b = Vector3f::from(mesh.vertices[tri[1] as usize].pos);
                    let c = Vector3f::from(mesh.vertices[tri[2] as usize].pos);
                    let a = Vector3f::from(a.pos);
                    Some((b - a).cross(&(c - a)).norm() * 0.5)
                }).sum();
                let expected = perimeter * 0.06;
                assert!((area - expected).abs() < expected * 0.002,
                    "residue {residue}: inner wall area {area}, expected {expected}");
            }
        }
    }

    #[test]
    fn windows_are_open_with_solid_bridges_rails_and_inner_walls() {
        use glam::Vec3;
        for bevel in [0.0, 0.02] {
            for rotation in [glam::Quat::IDENTITY, glam::Quat::from_rotation_x(0.7) * glam::Quat::from_rotation_z(0.9)] {
                let turn = |p: [f32; 3]| Vector3f::from((rotation * Vec3::from(p)).to_array());
                let residue = Residue { ca: Vector3f::zeros(), o: None, color: u32::MAX,
                    class: SsClass::Helix, chain: 'A', resindex: 7, trace: 42 };
                let rings: Vec<_> = (0..=STEPS).map(|i| Ring {
                    center: turn([0.0, 0.0, 0.38 * i as f32 / STEPS as f32]),
                    tangent: turn([0.0, 0.0, 1.0]), width: turn([1.0, 0.0, 0.0]),
                    normal: turn([0.0, 1.0, 0.0]), hw: 0.15, ht: 0.03, color: u32::MAX,
                }).collect();
                let owners = vec![&residue; rings.len()];
                let mut mesh = MeshData::default();
                emit_windows(&rings, &owners, bevel, &[RibbonWindow::new(window_boundary(0.12, 0.88, 0.15))], false, STEPS, &mut mesh);
                let ray = |x, z| crate::pick::ray_mesh(&mesh,
                    rotation * Vec3::new(x, -1.0, z), rotation * Vec3::Y);
                assert!(ray(0.0, 0.19).is_none(), "window center is open");
                assert!(ray(0.0, 0.06).is_none(), "window extends along the ribbon");
                assert!(ray(0.0, 0.32).is_none(), "window extends at both ends");
                assert!(ray(0.0, 0.02).is_some(), "Cα bridge remains solid");
                assert!(ray(0.12, 0.19).is_some(), "edge rail remains solid");
                assert!(ray(0.069, 0.049).is_some(), "rounded corner retains material");
                assert!(ray(0.04, 0.11).is_none(), "opening extends beside the corner");
                for direction in [Vec3::X, -Vec3::X, Vec3::Z, -Vec3::Z] {
                    let hit = crate::pick::ray_mesh(&mesh, rotation * Vec3::new(0.0, 0.0, 0.19), rotation * direction).unwrap();
                    assert!(hit.0 < 0.16, "ray from opening must hit an inner wall");
                    assert_eq!(hit.1, 42);
                }
                assert_eq!(mesh.vertices.len(), mesh.vert_atom.len());
                assert_eq!(mesh.vertices.len(), mesh.vert_res.len());
                for v in &mesh.vertices {
                    assert!(v.pos.iter().chain(v.normal.iter()).all(|x| x.is_finite()));
                }
            }
        }
    }

    #[test]
    fn membranes_fill_windows_with_two_thin_faces_and_smooth_bevels() {
        use glam::Vec3;
        for bevel in [0.0, 0.02] {
            for rotation in [glam::Quat::IDENTITY, glam::Quat::from_rotation_x(0.7) * glam::Quat::from_rotation_z(0.9)] {
                let turn = |p: [f32; 3]| Vector3f::from((rotation * Vec3::from(p)).to_array());
                let residue = Residue { ca: Vector3f::zeros(), o: None, color: u32::MAX,
                    class: SsClass::Helix, chain: 'A', resindex: 7, trace: 42 };
                let rings: Vec<_> = (0..=STEPS).map(|i| Ring {
                    center: turn([0.0, 0.0, 0.38 * i as f32 / STEPS as f32]),
                    tangent: turn([0.0, 0.0, 1.0]), width: turn([1.0, 0.0, 0.0]),
                    normal: turn([0.0, 1.0, 0.0]), hw: 0.15, ht: 0.03, color: u32::MAX,
                }).collect();
                for boundary in [window_boundary(0.12, 0.88, 0.15),
                    rounded_stem_arrow_window(0.12, 0.4, 0.88, 0.072, 0.036)] {
                    let window = RibbonWindow::new(boundary);
                    let profile = MembraneProfile::new(&window, &rings, STEPS);
                    for &uv in &window.boundary {
                        let (depth, gradient) = profile.recess(uv);
                        assert!(depth < 1e-8 && gradient.iter().all(|v| v.abs() < 1e-3),
                            "bevel must meet original surface tangentially");
                    }
                    let mut mesh = MeshData::default();
                    emit_windows(&rings, &vec![&residue; rings.len()], bevel, &[window], true, STEPS, &mut mesh);
                    let height = |x, z, side: f32| {
                        let hit = crate::pick::ray_mesh(&mesh, rotation * Vec3::new(x, side, z),
                            rotation * Vec3::new(0.0, -side, 0.0)).unwrap_or_else(|| panic!(
                                "membrane must close the opening: x={x}, z={z}, side={side}, bevel={bevel}, rotation={rotation:?}"));
                        assert_eq!(hit.1, 42);
                        1.0 - hit.0
                    };
                    for side in [-1.0, 1.0] {
                        let center = height(0.0013, 0.1917, side);
                        assert!(center > 0.001 && center < 0.0021, "membrane has small positive thickness: {center}");
                        // Avoid an exact outer-profile seam in the two-sided ray test.
                        let bridge = height(0.001, 0.02, side);
                        assert!(bridge > 0.029, "Cα bridge keeps its thickness: {bridge}, bevel {bevel}, side {side}, rotation {rotation:?}");
                        assert!(height(0.12, 0.1917, side) > 0.015, "edge rail keeps its thickness");
                        // Sample across partition, ring and triangle seams, including
                        // the concave head/stem join: neither face may have holes.
                        for i in 0..11 {
                            // Offset from exact profile edges: ray_mesh uses strict
                            // barycentric bounds and can miss shared edges after rotation.
                            for j in 0..9 { height(-0.0597 + j as f32 * 0.015, 0.0502 + i as f32 * 0.028, side); }
                        }
                    }
                    assert_eq!(mesh.vert_res, vec![7; mesh.vertices.len()]);
                    assert_eq!(mesh.vert_atom, vec![42; mesh.vertices.len()]);
                    for v in &mesh.vertices {
                        assert!(v.pos.iter().chain(&v.normal).all(|x| x.is_finite()));
                        assert!((Vec3::from(v.normal).length() - 1.0).abs() < 1e-4);
                    }
                }
            }
        }
    }

    #[test]
    fn cutouts_apply_to_helices_and_sheets_but_leave_coils_solid() {
        for class in [SsClass::Coil, SsClass::Helix, SsClass::Sheet] {
            let residues: Vec<_> = (0..8).map(|i| Residue {
                ca: Vector3f::new(0.0, 0.0, i as f32 * 0.38),
                o: Some(Vector3f::new(0.15, 0.0, i as f32 * 0.38)),
                color: u32::MAX, class, chain: 'A', resindex: i, trace: i as u32,
            }).collect();
            let mut shape = Shape { steps: STEPS, coil_radius: 0.03, ribbon_width: 0.15,
                ribbon_thickness: 0.03, bevel_height: 0.0, cutouts: false, cutout_membrane: false };
            let solid = build_residues(&residues, &shape, None, false, false);
            shape.cutout_membrane = true;
            assert_mesh_equal(&solid, &build_residues(&residues, &shape, None, false, false));
            shape.cutouts = true;
            let windows = build_residues(&residues, &shape, None, false, false);
            if class == SsClass::Coil { assert_mesh_equal(&solid, &windows); }
            else { assert!(windows.indices.len() > solid.indices.len()); }
        }
    }

    #[test]
    fn sheet_arrow_window_has_a_connected_stem_and_head() {
        use glam::Vec3;
        let residues: Vec<_> = (0..8).map(|i| Residue {
            ca: Vector3f::new(0.0, 0.0, i as f32 * 0.38),
            o: Some(Vector3f::new(0.15, 0.0, i as f32 * 0.38)),
            color: u32::MAX, class: SsClass::Sheet, chain: 'A', resindex: i, trace: i as u32,
        }).collect();
        for bevel_height in [0.0, 0.02] {
            let shape = Shape { steps: STEPS, coil_radius: 0.03, ribbon_width: 0.15,
                ribbon_thickness: 0.03, bevel_height, cutouts: true, cutout_membrane: false };
            let mesh = build_residues(&residues, &shape, None, false, false);
            let ray = |x: f32, r: f32| crate::pick::ray_mesh(&mesh, Vec3::new(x, -1.0, r * 0.38), Vec3::Y);
            assert!(ray(0.0, 5.5).is_none(), "the original arrow cutout remains open");
            assert!(ray(0.07, 5.55).is_none(), "the triangle base uses the broad head width");
            assert!(ray(0.0, 5.25).is_none(), "the rectangular stem extends into the shaft");
            assert!(ray(0.09, 5.25).is_some(), "the stem is narrower than the head");
            assert!(ray(0.08, 5.6).is_none(), "the head widens beyond the stem");
            let through_join = crate::pick::ray_mesh(&mesh,
                Vec3::new(0.0, 0.0, 5.25 * 0.38), Vec3::Z).unwrap();
            assert!(through_join.0 > 0.30 && through_join.0 < 0.42,
                "the head–stem junction must be open, without an internal wall");
            assert!(ray(0.0, 5.75).is_none(), "the triangle points along the arrow");
            assert!(ray(0.08, 5.75).is_some(), "the opening narrows toward its apex");
            assert!(ray(0.0, 5.1).is_some(), "the bridge before the arrow remains solid");
            assert!(ray(0.13, 5.55).is_some(), "extending the apex does not widen the base");
            assert!(ray(0.0, 5.9).is_none(), "the apex extends along the arrowhead");
            assert!(ray(0.0, 6.0).is_none(), "the residue boundary does not truncate the triangle");
            assert!(ray(0.05, 6.0).is_some(), "the extension tapers toward its point");
            assert!(ray(0.0, 6.3).is_some(), "the opening does not fill the arrowhead");
            assert!(ray(0.0, 6.5).is_some(), "no extra opening is added near the arrow tip");
            assert!(ray(0.0, 6.9).is_some(), "the arrow tip remains solid");
            for dir in [Vec3::X, -Vec3::X] {
                let hit = crate::pick::ray_mesh(&mesh, Vec3::new(0.0, 0.0, 5.6 * 0.38), dir).unwrap();
                assert!(hit.0 < 0.11, "the compact triangular opening has inner walls");
            }
        }
    }

    #[test]
    fn jak2_strand_endpoints_meet_ca_atoms() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/jak2.pdb");
        let system = System::from_file(path).unwrap();
        let bound = system.select_all_bound();
        let ss = SsMap::compute(&bound, SsAlgorithm::Dssp);
        let run: Vec<_> = bound.iter_particle()
            .filter(|p| p.atom.get_chain() == 'A' && p.atom.get_name() == "CA"
                && (920..=935).contains(&p.atom.get_resid()))
            .map(|p| Residue {
                ca: v3(p.pos), o: None, color: u32::MAX,
                class: ss.class(p.atom.get_resindex()), chain: 'A',
                resindex: p.atom.get_resindex(), trace: p.id as u32,
            })
            .collect();
        let glu_atom = bound.iter_particle()
            .find(|p| p.atom.get_chain() == 'A' && p.atom.get_resid() == 930
                && p.atom.get_name() == "CA").unwrap().id as u32;
        let end = run.iter().position(|r| r.trace == glu_atom).unwrap();
        assert_eq!(run[end].class, SsClass::Sheet);
        assert_eq!(run[end + 1].class, SsClass::Coil);
        let mut start = end;
        while start > 0 && run[start - 1].class == SsClass::Sheet { start -= 1; }
        assert!(start > 0 && end > start + 1);

        let shape = Shape {
            steps: STEPS, coil_radius: 0.03, ribbon_width: 0.15,
            ribbon_thickness: 0.03, bevel_height: 0.0, cutouts: false, cutout_membrane: false,
        };
        let mut mesh = MeshData::default();
        build_run(&run, &shape, 0, 0, None, false, &mut mesh);
        // Measure the emitted mesh, including the narrow arrow tip at GLU 930.
        let center = |i: usize| {
            mesh.vertices[i * STEPS * RING..i * STEPS * RING + RING].iter()
                .fold(Vector3f::zeros(), |sum, v| sum + Vector3f::from(v.pos)) / RING as f32
        };
        for i in [start, end, end + 1] {
            assert!((center(i) - run[i].ca).norm() < 1e-5, "detached residue {}", run[i].resindex);
        }
        // Preserve the existing smoothing inside the strand.
        let i = end - 1;
        let smoothed = run[i].ca * 0.5 + (run[i - 1].ca + run[i + 1].ca) * 0.25;
        assert!((center(i) - smoothed).norm() < 1e-5);
        assert!((center(i) - run[i].ca).norm() > 0.01);
    }

    #[test]
    #[ignore = "manual CPU cartoon cache benchmark"]
    fn benchmark_cartoon_coordinate_cache() {
        use std::{hint::black_box, time::Instant};
        for file in ["2lao.pdb", "2lao_cg.pdb"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests").join(file);
            let raw = crate::data::load(&path).unwrap();
            let mut scene = crate::scene::Scene::default(); scene.add(raw, &crate::settings::RepDefaults::default());
            let mol = &scene.molecules[0]; let sel = mol.data.select_all();
            let bound = mol.data.bind_with_state(&sel, mol.render_state());
            let ss = SsMap::compute(&bound, Default::default());
            let params = super::super::RepParams::for_kind(super::super::RepKind::Cartoon);
            let cache = Cache::new(&bound, mol.n_atoms, &params, crate::color::ColorMethod::Element.into(), crate::material::Material::Opaque, Some(&ss)).unwrap();
            let mut old = Vec::new(); let mut new = Vec::new();
            for _ in 0..6 {
                let start = Instant::now();
                for _ in 0..50 { black_box(super::super::build(&bound, mol.n_atoms, &mol.bonds, &params,
                    crate::color::ColorMethod::Element.into(), crate::material::Material::Opaque, Some(&ss), false)); }
                old.push(start.elapsed());
                let start = Instant::now();
                for _ in 0..50 { black_box(cache.build(mol.render_state(), false)); }
                new.push(start.elapsed());
            }
            old.remove(0); new.remove(0); old.sort(); new.sort();
            eprintln!("Cartoon {file}: old={:?}, cache={:?}, speedup={:.2}x", old[2], new[2], old[2].as_secs_f64()/new[2].as_secs_f64());
        }
    }

    #[test]
    fn cartoon_cache_matches_atomistic_and_martini_frames_and_colors() {
        for file in ["2lao.pdb", "2lao_cg.pdb"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests").join(file);
            let raw = crate::data::load(&path).unwrap();
            let mut scene = crate::scene::Scene::default();
            scene.add(raw, &crate::settings::RepDefaults::default());
            let mol = &scene.molecules[0];
            let sel = mol.data.select_all();
            let bound = mol.data.bind_with_state(&sel, mol.render_state());
            let ss = SsMap::compute(&bound, Default::default());
            for (enabled, membrane) in [(false, false), (true, false), (true, true)] {
                let mut params = super::super::RepParams::for_kind(super::super::RepKind::Cartoon);
                if let super::super::RepParams::Cartoon { cutouts, cutout_membrane, .. } = &mut params {
                    *cutouts = enabled; *cutout_membrane = membrane;
                }
                for color in crate::color::ColorMethod::ALL {
                    // One color exercises the denser membrane on all frames;
                    // the existing cases cover every color method independently.
                    if membrane && color != crate::color::ColorMethod::ALL[0] { continue; }
                    let cache = Cache::new(&bound, mol.n_atoms, &params, color.into(), crate::material::Material::Transparent, Some(&ss)).unwrap();
                    for frame in 0..3 {
                        let mut state = mol.render_state().clone();
                        state.pbox = match frame {
                            0 => None,
                            1 => Some(PeriodicBox::from_vectors_angles(2.0, 2.0, 2.0, 90.0,90.0,90.0).unwrap()),
                            _ => Some(PeriodicBox::from_vectors_angles(0.1,0.1,0.1,90.0,90.0,90.0).unwrap()),
                        };
                        for (i,p) in state.coords.iter_mut().enumerate() {
                            p.x += (i as f32 * 0.17 + frame as f32).sin() * 0.03;
                        }
                        let moved = mol.data.bind_with_state(&sel, &state);
                        let expected = super::super::build(&moved, mol.n_atoms, &mol.bonds, &params,
                            color.into(), crate::material::Material::Transparent, Some(&ss), true);
                        assert_mesh_equal(&cache.build(&state, true).mesh, &expected.mesh);
                    }
                }
            }
        }
    }

    #[test]
    fn parallel_cartoon_runs_preserve_connectivity_and_source_tags() {
        let residues: Vec<_> = (0..1536).map(|i| Residue {
            ca: Vector3f::new((i as f32 * 0.1).cos(), (i as f32 * 0.1).sin(), (i % 512) as f32 * 0.038),
            o: (i % 4 != 0).then(|| Vector3f::new(0.2, 0.3, (i % 512) as f32 * 0.038)),
            color: u32::MAX, class: if i % 100 < 40 { SsClass::Helix } else if i % 100 < 60 { SsClass::Sheet } else { SsClass::Coil },
            chain: char::from_u32('A' as u32 + i as u32 / 512).unwrap(), resindex: i, trace: i as u32 * 3,
        }).collect();
        for cutouts in [false, true] {
            let shape = Shape { steps: STEPS, coil_radius: 0.03, ribbon_width: 0.15, ribbon_thickness:0.025, bevel_height:0.015, cutouts, cutout_membrane: false };
            for cg in [false, true] {
                let serial = build_residues(&residues, &shape, None, cg, false);
                let parallel = build_residues(&residues, &shape, None, cg, true);
                assert_mesh_equal(&parallel, &serial);
            }
        }
    }

    #[test]
    fn ribbon_ridge_height_is_adjustable() {
        for height in [0.005, 0.0195, 0.06] {
            for class in [SsClass::Helix, SsClass::Sheet, SsClass::Coil] {
                let residue = Residue {
                    ca: Vector3f::zeros(),
                    o: None,
                    color: u32::MAX,
                    class,
                    chain: 'A',
                    resindex: 7,
                    trace: 42,
                };
                let rings: Vec<_> = [0.0, 1.0]
                    .into_iter()
                    .map(|z| Ring {
                        center: Vector3f::new(0.0, 0.0, z),
                        tangent: Vector3f::new(0.0, 0.0, 1.0),
                        width: Vector3f::new(1.0, 0.0, 0.0),
                        normal: Vector3f::new(0.0, 1.0, 0.0),
                        hw: 0.15,
                        ht: 0.03,
                        color: u32::MAX,
                    })
                    .collect();
                let mut plain = MeshData::default();
                let mut ridged = MeshData::default();
                emit(&rings, &[&residue, &residue], 0.0, &mut plain);
                emit(&rings, &[&residue, &residue], height, &mut ridged);
                assert_eq!(plain.indices.len(), ridged.indices.len());
                assert_eq!(ridged.vert_res, vec![7; ridged.vertices.len()]);
                assert_eq!(ridged.vert_atom, vec![42; ridged.vertices.len()]);
                assert!(ridged
                    .indices
                    .iter()
                    .all(|&i| (i as usize) < ridged.vertices.len()));
                if class == SsClass::Coil {
                    // Duplicating vertices leaves the coil's shape and shading intact.
                    for k in 0..RING {
                        assert_eq!(plain.vertices[k].pos, ridged.vertices[2 * k].pos);
                        assert_eq!(plain.vertices[k].normal, ridged.vertices[2 * k].normal);
                    }
                } else {
                    // The broad face stays flat; both edges have raised peaks on both sides.
                    assert_eq!(ridged.vertices[4].normal, [0.0, 1.0, 0.0]);
                    let diagonal = ridged.vertices[0].normal;
                    assert!(diagonal[0] > 0.0 && diagonal[1] > 0.0);
                    assert_eq!(diagonal, ridged.vertices[1].normal);
                    assert!((ridged.vertices[4].pos[1] - 0.03).abs() < 1e-6);
                    assert!((ridged.vertices[5].pos[1] - 0.03).abs() < 1e-6);
                    for k in [1, 4] {
                        assert!(
                            (ridged.vertices[2 * k].pos[1] - rings[0].ht - height).abs() < 1e-6
                        );
                    }
                    for k in [7, 10] {
                        assert!(
                            (ridged.vertices[2 * k].pos[1] + rings[0].ht + height).abs() < 1e-6
                        );
                    }
                }
                // Body and cap triangles retain nonzero area and valid outward normals.
                for triangle in ridged.indices.chunks_exact(3) {
                    let vertex = |i: u32| {
                        let p = ridged.vertices[i as usize].pos;
                        Vector3f::new(p[0], p[1], p[2])
                    };
                    let a = vertex(triangle[0]);
                    let cross = (vertex(triangle[1]) - a).cross(&(vertex(triangle[2]) - a));
                    assert!(cross.norm() > 1e-6);
                }
            }
        }
    }

    #[test]
    fn adaptive_sampling_matches_full_builder_with_cutouts_and_preserves_owners() {
        use crate::geometry::{RepKind, RepParams};
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
        let mut scene = crate::scene::Scene::default();
        scene.add(raw, &crate::settings::RepDefaults::default());
        let mol = &scene.molecules[0];
        let sel = mol.data.select_all();
        let state = mol.render_state();
        let bound = mol.data.bind_with_state(&sel, state);
        let ss = SsMap::compute(&bound, Default::default());
        let mut params = RepParams::for_kind(RepKind::Cartoon);
        for value in [3, 25, -1] {
            assert!(params.set_named("subdivisions", &value.into()).is_err());
        }
        let color = crate::color::ColorMethod::Element;
        let mat = crate::material::Material::Glossy;
        for (steps, preview) in [(4, 4), (5, 4), (11, 6), (12, 6), (24, 12)] {
            params.set_named("subdivisions", &steps.into()).unwrap();
            params.set_named("adaptive_detail", &true.into()).unwrap();
            params.set_named("cutouts", &true.into()).unwrap();
            params.set_named("cutout_membrane", &true.into()).unwrap();
            let mut cache = Cache::new(&bound, mol.n_atoms, &params, color.into(), mat, Some(&ss)).unwrap();
            for (playing, expected) in [(true, preview), (false, steps)] {
                assert_eq!(cache.set_detail(playing), steps != preview);
                assert!(!cache.set_detail(playing));
                assert_eq!(cache.reduced(), playing && steps != preview);
                let mut reference = params;
                reference.set_named("subdivisions", &expected.into()).unwrap();
                let full = super::super::build(&bound, mol.n_atoms, &mol.bonds, &reference,
                    color.into(), mat, Some(&ss), false);
                let sampled = cache.build(state, false);
                assert!(!sampled.mesh.vertices.is_empty());
                assert!(sampled.mesh.vertices.iter().all(|v| v.pos.iter().all(|x| x.is_finite())));
                assert_mesh_equal(&sampled.mesh, &full.mesh);
            }
        }
    }

    #[test]
    fn cartoon_ridge_defaults_and_session_compatibility() {
        use crate::geometry::{RepKind, RepParams};
        let old = r#"{"Cartoon":{"coil_radius":0.03,"ribbon_width":0.15,"ribbon_thickness":0.03}}"#;
        let mut params: RepParams = serde_json::from_str(old).unwrap();
        assert_eq!(params, RepParams::for_kind(RepKind::Cartoon));
        if let RepParams::Cartoon { bevel_height, cutouts, cutout_membrane, .. } = &mut params {
            *bevel_height = 0.045;
            *cutouts = true;
            *cutout_membrane = true;
        }
        for field in ["edge_ridges", "bevel_edges"] {
            for (enabled, height) in [(false, 0.0), (true, 0.0195)] {
                let legacy = old.replace("0.03}}", &format!("0.03,\"{field}\":{enabled}}}}}"));
                let loaded: RepParams = serde_json::from_str(&legacy).unwrap();
                assert!(
                    matches!(loaded, RepParams::Cartoon { bevel_height, .. } if bevel_height == height)
                );
            }
        }
        let saved = serde_json::to_string(&params).unwrap();
        assert_eq!(params, serde_json::from_str::<RepParams>(&saved).unwrap());
    }
}
