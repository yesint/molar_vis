//! Free-function builders for hover-detail, glow, pick id-buffer geometry.
use super::*;

use crate::interaction_source::gather_set;
use molar::prelude::IndexSliceProvider;


/// Build the hover detail "lens": a distance-faded CPK ball-and-stick of the atoms
/// near the cursor view-line (`detail.atoms`, found by the spatial grid). Rendered
/// over a Cartoon/Surface rep to reveal local atomic detail the abstraction hides.
pub(super) fn build_hover_detail(
    data: &crate::moldata::MolData,
    bonds: &[Bond],
    detail: &crate::scene::HoverDetail,
    state: &molar::prelude::State,
    n_atoms: usize,
    dashed_pbc: bool,
    preferences: std::sync::Arc<crate::color::ColorPreferences>,
) -> geometry::GeometryData {
    let Some(index_str) = pick::index_selection_string(&detail.atoms) else {
        return geometry::GeometryData::default();
    };
    let Ok((_, sel)) = data.evaluate(&index_str) else {
        return geometry::GeometryData::default();
    };
    let bound = data.bind_with_state(&sel, state);
    let params = RepParams::BallAndStick {
        sphere_scale: 0.25, bond_radius: 0.04, bond_smoothing: 0.0, bond_color_blend: 0.0,
    };
    let mut geom = geometry::build_with_reference(
        &bound,
        n_atoms,
        bonds,
        &params,
        crate::color::ColorSpec { method: ColorMethod::Element, preferences, ..Default::default() },
        crate::material::Material::Opaque,
        None,
        dashed_pbc, Some(data.state()));
    fade_by_ray(&mut geom, detail.ray_o, detail.ray_d, detail.radius);
    geom
}

/// Set each element's alpha by its perpendicular distance from the ray `o + t·d`:
/// opaque on-axis, fading to 0 at `radius` — so the lens dissolves softly into the
/// ribbon. The alpha is the color's top byte (matching the geometry packing).
pub(super) fn fade_by_ray(geom: &mut geometry::GeometryData, o: glam::Vec3, d: glam::Vec3, radius: f32) {
    const MAX_A: f32 = 235.0;
    let d = d.normalize_or_zero();
    let radius = radius.max(1e-3);
    let alpha_of = |p: [f32; 3]| -> u32 {
        let w = glam::Vec3::from(p) - o;
        let perp = (w - d * w.dot(d)).length();
        let f = (1.0 - perp / radius).clamp(0.0, 1.0);
        (f * MAX_A) as u32
    };
    let set = |c: u32, a: u32| (c & 0x00ff_ffff) | (a << 24);
    for s in &mut geom.spheres {
        s.color = set(s.color, alpha_of(s.center));
    }
    for c in &mut geom.cylinders {
        let mid = [
            (c.p0[0] + c.p1[0]) * 0.5,
            (c.p0[1] + c.p1[1]) * 0.5,
            (c.p0[2] + c.p1[2]) * 0.5,
        ];
        c.color = set(c.color, alpha_of(mid));
    }
}

/// Desaturate + dim every element's colour so a representation reads as **inactive**.
/// Used in Draw mode for every rep except the one being edited, to show at a glance that
/// the others are not active and can't be interacted with. Opacity (the alpha byte) is
/// left as-is so the draw order does not change.
pub(super) fn gray_out(geom: &mut geometry::GeometryData) {
    // Blend each channel most of the way to the colour's own luminance (desaturate),
    // then darken — a dim, near-grey version of the original colour.
    fn gray(c: u32) -> u32 {
        let a = c & 0xff00_0000;
        let r = (c & 0xff) as f32;
        let g = ((c >> 8) & 0xff) as f32;
        let b = ((c >> 16) & 0xff) as f32;
        let l = 0.299 * r + 0.587 * g + 0.114 * b;
        const DESAT: f32 = 0.85; // fraction blended toward grey
        const DIM: f32 = 0.55; // brightness kept
        let ch = |v: f32| (((v * (1.0 - DESAT) + l * DESAT) * DIM) as u32).min(255);
        a | (ch(b) << 16) | (ch(g) << 8) | ch(r)
    }
    for s in &mut geom.spheres {
        s.color = gray(s.color);
    }
    for c in &mut geom.cylinders {
        c.color = gray(c.color);
        c.color1 = gray(c.color1);
    }
    for l in &mut geom.lines {
        l.color = gray(l.color);
    }
    for v in &mut geom.mesh.vertices {
        v.color = gray(v.color);
    }
}

/// Build the selection glow geometry for one molecule: for each visible rep, the
/// rep's selection intersected with the highlighted `atoms`, built in that rep's
/// own style/params, merged into one geometry. Used for both the pending (lasso)
/// selection and the hover highlight. The element colors/materials are irrelevant
/// (the glow shaders emit a fixed cyan Fresnel rim). Surface glows use a uniform
/// color to omit color diffusion, while retaining their ordinary material tags.
/// Cartoon/SecStruct reps are skipped until their SS cache exists (it's
/// filled by the same `rebuild_dirty` pass, just before this).
pub(super) fn build_glow(
    data: &crate::moldata::MolData,
    bonds: &[Bond],
    reps: &[Representation],
    atoms: &[usize],
    state: &State,
    n_atoms: usize,
    dashed_pbc: bool,
) -> geometry::GeometryData {
    build_glow_impl::<true>(data,bonds,reps,atoms,state,n_atoms,dashed_pbc)
}

fn build_glow_impl<const UNIFORM_SURFACE: bool>(
    data: &crate::moldata::MolData,
    bonds: &[Bond],
    reps: &[Representation],
    atoms: &[usize],
    state: &State,
    n_atoms: usize,
    dashed_pbc: bool,
) -> geometry::GeometryData {
    if atoms.is_empty() { return geometry::GeometryData::default(); }
    let highlighted: std::collections::HashSet<_> = atoms.iter().copied().collect();
    // Highlighted residues (resindex), for extracting the Cartoon sub-ribbon.
    let topo = data.topology();
    let res_set: std::collections::HashSet<u32> = atoms
        .iter()
        .filter_map(|&a| topo.get_atom(a).map(|at| at.get_resindex() as u32))
        .collect();
    let mut out = geometry::GeometryData::default();
    for rep in reps {
        if !rep.visible {
            continue;
        }
        // Cartoon: don't rebuild a (degenerate, divergent) subset ribbon — extract the
        // chosen residues' triangles straight from the parent's *exact* cached mesh.
        // Coincident geometry passes the glow pass's `≤` depth test cleanly (no z-fight,
        // no inflation) and a single residue still yields its ribbon segment.
        if matches!(rep.kind, RepKind::Cartoon) {
            if let Some(cache) = &rep.mesh_cache {
                out.append(cartoon_submesh(&cache.mesh, &res_set));
            }
            continue;
        }
        if geometry::needs_ss(&rep.params, rep.color) && rep.ss_cache.is_none() {
            continue;
        }
        // (rep selection) ∩ (pending atoms): glow only this rep's own atoms, in its
        // own style. Skip on an empty/invalid intersection.
        let Some(selected) = &rep.sel else { continue };
        let ids = selected.get_index_slice().iter().copied()
            .filter(|id| highlighted.contains(id)).collect();
        let Ok(sel) = molar::prelude::Sel::from_vec(ids) else { continue };
        let bound = data.bind_with_state(&sel, state);
        let mut color = rep.color_spec();
        if UNIFORM_SURFACE && matches!(rep.params, RepParams::Surface { .. }) {
            color.method = ColorMethod::Solid([255; 4]);
        }
        let mut geom = geometry::build_with_reference(
            &bound, n_atoms, bonds, &rep.params, color, rep.material,
            rep.ss_cache.as_ref(), dashed_pbc, Some(data.state()));
        // Surface re-builds the glow over the *subset* of selected atoms, so its mesh
        // nearly — but not exactly — coincides with the parent's (the grid isosurface
        // shifts at the subset boundary). Two near-coplanar surfaces z-fight, so push
        // the glow mesh a hair *outward* along its normals into a thin shell just in
        // front of the parent. (The glow pass writes no depth, so the shell's back
        // still fails the depth test and stays hidden.) Impostor glows coincide
        // exactly and need no offset; Cartoon reuses the parent mesh (handled above).
        inflate_mesh(&mut geom.mesh, GLOW_INFLATE);
        out.append(geom);
    }
    out
}

/// Extract the sub-ribbon of a cached Cartoon mesh for the residues in `res_set`:
/// keep a triangle when a majority (≥2) of its vertices belong to chosen residues
/// (a clean cut at residue boundaries), compacting the referenced vertices. The
/// result shares the parent's exact vertex positions, so the glow is coincident.
pub(super) fn cartoon_submesh(
    mesh: &geometry::MeshData,
    res_set: &std::collections::HashSet<u32>,
) -> geometry::GeometryData {
    let mut vertices: Vec<crate::render::MeshVertex> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut remap: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    for tri in mesh.indices.chunks_exact(3) {
        let chosen = tri
            .iter()
            .filter(|&&v| res_set.contains(&mesh.vert_res[v as usize]))
            .count();
        if chosen < 2 {
            continue;
        }
        for &v in tri {
            let nv = *remap.entry(v).or_insert_with(|| {
                vertices.push(mesh.vertices[v as usize]);
                (vertices.len() - 1) as u32
            });
            indices.push(nv);
        }
    }
    geometry::GeometryData {
        mesh: geometry::MeshData { vertices, indices, ..Default::default() },
        ..Default::default()
    }
}

/// Atom-index bits in a pick id's y channel (the rest hold the rep index). 21 bits
/// → up to ~2M atoms/molecule and 2048 reps; ample for interactive systems.
#[cfg(not(target_arch = "wasm32"))]
pub(super) const PICK_ATOM_BITS: u32 = 21;

/// The molecule's GPU pick geometry: what each visible rep **draws**, id-stamped with the
/// atom a hit resolves to (`[mol + 1, rep << PICK_ATOM_BITS | atom]`; x = 0 = no atom).
/// Per-atom reps give one sphere per drawn atom; a mesh rep (Cartoon / Surface) gives its
/// cached mesh, each vertex stamped with its source atom (`MeshData::vert_atom`), so the
/// pick hits the ribbon / surface itself. Periodic images are baked in. Mirrors the CPU
/// [`pick::pick`].
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn build_pick(
    mol: &scene::Molecule,
    mi: usize,
    state: &State,
) -> crate::render::PickGeometry {
    let _timing = crate::performance::span("pick-prepare");
    // Box lattice vectors (columns of the box matrix), for periodic image offsets.
    let box_vecs = state.pbox.as_ref().map(|pb| {
        let m = pb.get_matrix();
        [
            glam::Vec3::new(m[(0, 0)], m[(1, 0)], m[(2, 0)]),
            glam::Vec3::new(m[(0, 1)], m[(1, 1)], m[(2, 1)]),
            glam::Vec3::new(m[(0, 2)], m[(1, 2)], m[(2, 2)]),
        ]
    });
    let mut out = crate::render::PickGeometry::default();
    let pick_x = mi as u32 + 1;
    let mut smoothed_states = std::collections::HashMap::new();
    for (rj, rep) in mol.reps.iter().enumerate() {
        if !rep.visible {
            continue;
        }
        let offsets = match box_vecs {
            Some([a, b, c]) => rep.periodic.offsets(a, b, c),
            None => vec![glam::Vec3::ZERO],
        };
        let pick_rep = (rj as u32) << PICK_ATOM_BITS;
        if rep.kind.draws_mesh() {
            let Some(cache) = &rep.mesh_cache else { continue };
            let mesh = &cache.mesh;
            for off in &offsets {
                let base = out.vertices.len() as u32;
                for (v, &a) in mesh.vertices.iter().zip(&mesh.vert_atom) {
                    let p = glam::Vec3::from(v.pos) + *off;
                    // A vertex with no source atom still occludes, but never hits.
                    let pick = if a == geometry::NO_ATOM { [0, 0] } else { [pick_x, pick_rep | a] };
                    out.vertices.push(crate::render::PickVertex { pos: p.to_array(), pick });
                }
                out.indices.extend(mesh.indices.iter().map(|i| i + base));
            }
            continue;
        }
        let Some(sel) = &rep.sel else { continue };
        let disp_state: &State = if rep.smooth_window > 1 {
            smoothed_states
                .entry(rep.smooth_window)
                .or_insert_with(|| mol.trajectory.smoothed_state(rep.smooth_window))
                .as_ref()
                .unwrap_or(state)
        } else {
            state
        };
        let bound = mol.data.bind_with_state(sel, disp_state);
        for p in bound.iter_particle() {
            if !pick::rep_draws_atom(rep, p.id) {
                continue;
            }
            let base = glam::Vec3::new(p.pos.x, p.pos.y, p.pos.z);
            let radius = pick::effective_radius(&rep.params, p.atom);
            let id = [pick_x, pick_rep | (p.id as u32)];
            for off in &offsets {
                let c = base + *off;
                out.spheres.push(SphereInstance {
                    center: [c.x, c.y, c.z],
                    radius,
                    color: 0,
                    mat: 0,
                    pick: id,
                });
            }
        }
    }
    for mesh in mol.meshes.iter().filter(|m| m.state.visible && !m.transparent() && m.state.style == crate::mesh::MeshStyle::Surface) {
        let base = out.vertices.len() as u32;
        let source = mesh.surface_source();
        out.vertices.extend(source.vertices.iter().map(|v| crate::render::PickVertex {
            pos: v.position, pick: [0, 0],
        }));
        out.indices.extend(mesh.state.source.indices.iter().map(|i| i + base));
    }
    out
}

/// A molecule's currently displayed coordinates: the active trajectory frame, or the
/// static structure state. (Per-rep smoothing is ignored for interaction detection.)
fn displayed_state(mol: &scene::Molecule) -> &State {
    mol.trajectory
        .frames
        .get(mol.trajectory.current)
        .unwrap_or_else(|| mol.data.state())
}

#[cfg(test)]
fn v3(p: &molar::prelude::Pos) -> glam::Vec3 {
    glam::Vec3::new(p.x, p.y, p.z)
}

/// Which molecule index (in `scene.molecules`) an Interactions rep's partner resolves to,
/// and its rep index — matched by [`MoleculeSource`]. `None` = unset / partner lost (the
/// molecule is gone or the rep index is out of range).
///
/// **Group-following:** if the partner molecule belongs to a [`MolGroup`], the reference
/// is redirected to the group's **currently-shown member** (same rep index — shared reps
/// are the identical prefix on every shown member). So an interactions rep pointing at a
/// group's ligand automatically follows the group slider to the newly-shown molecule.
pub(super) fn partner_index(scene: &Scene, rep: &Representation) -> Option<(usize, usize)> {
    let (src, pr) = rep.partner.as_ref()?;
    let mut pmi = scene.molecules.iter().position(|m| &m.source == src)?;
    if let Some(gid) = scene.molecules[pmi].group {
        if let Some(gi) = scene.group_index(gid) {
            let g = &scene.groups[gi];
            if let Some(shown_mi) = g.members.get(g.current).and_then(|&id| scene.mol_index(id)) {
                pmi = shown_mi;
            }
        }
    }
    // Validate the (possibly redirected) rep actually exists.
    scene.molecules.get(pmi)?.reps.get(*pr)?;
    Some((pmi, *pr))
}

/// Build the dashed contact-line geometry for an **Interactions** rep (`mol[self_mi]
/// .reps[rep_idx]`): detect the enabled interaction types between this rep's selection and
/// its partner rep's selection (possibly in another molecule) and emit colored dashed
/// lines. Returns empty geometry if the partner is unset / stale / self / has no selection.
/// Reads two molecules, so it runs outside the `&mut`-iterator rebuild loop (the ring
/// caches of both molecules must already be populated — see `rebuild_dirty`).
pub(crate) fn build_interactions(
    scene: &Scene,
    self_mi: usize,
    rep_idx: usize,
) -> geometry::GeometryData {
    let found = detect_interactions(scene, self_mi, rep_idx);
    let Some(RepParams::Interactions { settings }) = scene.molecules.get(self_mi)
        .and_then(|mol| mol.reps.get(rep_idx)).map(|rep| &rep.params) else {
        return geometry::GeometryData::default();
    };
    geometry::interaction_geometry(&found, settings)
}

fn detect_interactions(scene: &Scene, self_mi: usize, rep_idx: usize) -> Vec<crate::interactions::Interaction> {
    let empty = Vec::new;
    let Some(mol) = scene.molecules.get(self_mi) else {
        return empty();
    };
    let Some(rep) = mol.reps.get(rep_idx) else {
        return empty();
    };
    let RepParams::Interactions { settings } = rep.params else {
        return empty();
    };
    let Some((pmi, prep_idx)) = partner_index(scene, rep) else {
        return empty(); // unset / partner lost
    };
    if pmi == self_mi && prep_idx == rep_idx {
        return empty(); // a rep can't point at itself
    }
    let Some(pmol) = scene.molecules.get(pmi) else {
        return empty();
    };
    let Some(prep) = pmol.reps.get(prep_idx) else {
        return empty();
    };
    let (Some(sel_a), Some(sel_b)) = (&rep.sel, &prep.sel) else {
        return empty();
    };

    let set_a = gather_set(mol, self_mi, sel_a, displayed_state(mol));
    let set_b = gather_set(pmol, pmi, sel_b, displayed_state(pmol));
    crate::interactions::detect(&set_a, &set_b, &settings.detect())
}

/// World-space (nm) outward shell offset for the active-selection glow mesh — large
/// enough to dominate the sub-Ångström divergence between the subset and parent
/// cartoon splines (so no z-fighting), small enough to read as a tight halo.
pub(super) const GLOW_INFLATE: f32 = 0.025;

/// Offset every mesh vertex outward along its normal by `d` nm (a thin shell).
pub(super) fn inflate_mesh(mesh: &mut geometry::MeshData, d: f32) {
    for v in &mut mesh.vertices {
        v.pos[0] += v.normal[0] * d;
        v.pos[1] += v.normal[1] * d;
        v.pos[2] += v.normal[2] * d;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tpath(f: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/")).join(f)
    }

    #[test]
    #[ignore = "requires GPU; writes isolated JAK2 group visibility diagnostics"]
    fn jak2_group_members_remain_visible_when_cycling() {
        let rs = crate::render::test_gpu();
        let ctx = egui::Context::default();
        let mut cc = eframe::CreationContext::_new_kittest(ctx);
        cc.wgpu_render_state = Some(rs.clone());
        let mut app = App::new(&cc, AppLaunch {
            files: vec![vec![tpath("jak2.pdb")], vec![tpath("jak2_inhs.sd")]],
            ..Default::default()
        }).unwrap();
        app.finish_loading();
        let output = tpath("../target/jak2-group-debug");
        std::fs::create_dir_all(&output).unwrap();
        assert_eq!(app.scene.groups.len(), 1);
        app.set_rep_style(0, 0, "cartoon").unwrap();
        app.set_rep_color(0, 0, "solid:180,180,180").unwrap();
        let first = app.scene.mol_index(app.scene.groups[0].members[0]).unwrap();
        let group = app.scene.groups[0].id.0;
        let owner = app.scene.molecules[first].id.0;
        let ligand_rep = app.scene.molecules[first].reps[0].id.0;
        let contacts = scene::reserve_rep_id().0;
        app.add_group_interactions_with_id(group, contacts,
            app.scene.molecules[0].id.0, app.scene.molecules[0].reps[0].id.0).unwrap();
        assert_eq!(app.scene.molecules[0].reps.len(), 2, "one receptor pocket representation");
        app.set_rep_color(first, 0, "solid:255,0,255").unwrap();
        rebuild_dirty(&mut app.scene, &app.renderer, &app.settings, true, &rs, None, false);
        app.unobstructed_view_multi_immediate(&[(first, 0)], 2.0, 256).unwrap();
        app.camera.ao.enabled = false;
        app.camera.shadow.enabled = false;
        app.camera.depth_cue.enabled = false;
        app.camera.background = crate::camera::Background::for_theme(false);
        for member in 0..10 {
            app.show_group_member(group, member).unwrap();
            rebuild_dirty(&mut app.scene, &app.renderer, &app.settings, true, &rs, None, false);
            let mi = app.scene.mol_index(app.scene.groups[0].members[member]).unwrap();
            assert_eq!(app.resolve_rep(owner, ligand_rep).unwrap(), (mi, 0));
            assert_eq!(app.resolve_rep(owner, contacts).unwrap(), (mi, 1));
            assert_eq!(app.scene.molecules.iter().flat_map(|m| &m.reps)
                .filter(|r| r.kind == RepKind::Interactions).count(), 1);
            let mol = &app.scene.molecules[mi];
            let rep = &mol.reps[0];
            assert!(mol.visible && rep.visible, "member {member}: visibility");
            assert!(rep.sel.as_ref().is_some_and(|s| !s.get_index_slice().is_empty()),
                "member {member}: selection {:?}", rep.sel_error);
            assert!(rep.gpu.has_geometry(), "member {member}: no GPU geometry");
            app.camera.depth_bounds = app.scene.visible_depth_bounds();
            let camera = &app.camera;
            let capture = app.renderer.capture_begin(&rs, 480, 360,
                camera.view(), camera.proj(480.0 / 360.0), camera, &app.scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            let image = capture.read();
            image.save(output.join(format!("member-{member:02}.png"))).unwrap();
            let ligand_pixels = image.pixels().filter(|p|
                p[0] > p[1].saturating_add(40) && p[2] > p[1].saturating_add(40)).count();
            eprintln!("member {member}: {} atoms, {} selected, {ligand_pixels} ligand pixels",
                mol.n_atoms, rep.sel.as_ref().unwrap().get_index_slice().len());
            assert!(ligand_pixels > 50, "member {member}: inhibitor is not visible");
        }
    }

    /// An Interactions rep whose partner is a MolGroup member follows the group's
    /// currently-shown member — so sliding the group updates the interactions target.
    #[test]
    fn partner_follows_group_shown_member() {
        let rd = crate::settings::RepDefaults::default();
        let bp = crate::data::bonds::BondParams::default();
        let host = crate::data::load(&tpath("2lao.pdb")).expect("load 2lao.pdb");
        let records = crate::data::load_records(&tpath("ligands20.sdf"), &bp).expect("load sdf");
        assert!(records.len() >= 3, "need a few group members");

        let mut scene = scene::Scene::default();
        scene.add(host, &rd); // mol 0 = host, carries the interactions rep
        scene.add_group(
            records,
            scene::MoleculeSource::File(tpath("ligands20.sdf")),
            "ligands".into(),
            &rd,
        );

        // Interactions rep on the host, partner = group member 0's shared rep (index 0).
        let member0_src = scene.molecules[1].source.clone();
        let mut rep = Representation::new(RepKind::Interactions);
        rep.partner = Some((member0_src, 0));
        scene.molecules[0].reps.push(rep);
        let irep = scene.molecules[0].reps.len() - 1;

        // Shown member is 0 → resolves to member 0's molecule.
        let (pmi0, _) = partner_index(&scene, &scene.molecules[0].reps[irep]).unwrap();
        assert_eq!(pmi0, scene.mol_index(scene.groups[0].members[0]).unwrap());

        // Slide to member 2 → the partner follows the newly-shown member.
        assert!(scene.switch_group_member(0, 2));
        let (pmi2, _) = partner_index(&scene, &scene.molecules[0].reps[irep]).unwrap();
        assert_eq!(pmi2, scene.mol_index(scene.groups[0].members[2]).unwrap());
        assert_ne!(pmi0, pmi2, "partner molecule changed with the group slider");
    }
}


pub(super) struct UnobstructedAtoms {
    pub target: Vec<(glam::Vec3, f32)>,
    pub occluders: Vec<(glam::Vec3, f32)>,
    pub visual_bounds: Vec<(glam::Vec3, f32)>,
    pub triangles: Vec<[glam::Vec3; 3]>,
    pub pixels: Option<crate::unobstructed::PixelScene>,
}

/// Gather each atom once, refreshing only selections relevant to this view.
pub(super) fn gather_unobstructed_atoms(
    scene: &mut Scene,
    targets: &[(usize, usize)],
) -> Result<UnobstructedAtoms, String> {
    if targets.is_empty() {
        return Err("no target reps given".to_string());
    }
    for &(mi, ri) in targets {
        let mol = scene
            .molecules
            .get(mi)
            .ok_or_else(|| format!("no molecule {mi}"))?;
        if mol.reps.get(ri).is_none() {
            return Err(format!("no rep {ri} on molecule {mi}"));
        }
    }
    // Interactions are annotations, even when a caller includes them in a
    // combined target. Their source selection must not become target blockers
    // or enlarge the framing just because glowing paths now contain triangles.
    let molecular_targets: Vec<_> = targets.iter().copied()
        .filter(|&(mi, ri)| scene.molecules[mi].reps[ri].kind != RepKind::Interactions)
        .collect();
    if molecular_targets.is_empty() {
        return Err("unobstructed view needs an atom representation; interactions are annotations".into());
    }
    let targets = molecular_targets.as_slice();
    let target_reps: std::collections::HashSet<_> = targets.iter().copied().collect();
    let requested = scene.molecules.iter().enumerate().flat_map(|(mi, mol)| {
        let targets = &target_reps;
        mol.reps.iter().enumerate().filter_map(move |(ri, rep)| {
            (targets.contains(&(mi, ri)) || (mol.visible && rep.visible && rep.kind != RepKind::Interactions))
                .then_some((mi, ri))
        })
    }).collect();
    scene.refresh_selections_for(&requested);
    let mut out = UnobstructedAtoms {
        target: Vec::new(),
        occluders: Vec::new(),
        visual_bounds: Vec::new(),
        triangles: Vec::new(),
        pixels: None,
    };
    let mut target_indices = std::collections::HashMap::new();
    let mut occluder_indices = std::collections::HashMap::new();
    for &(mi, ri) in targets {
        let mol = &scene.molecules[mi];
        let rep = &mol.reps[ri];
        let sel = rep
            .sel
            .as_ref()
            .ok_or("target rep has no evaluated selection")?;
        let smoothed = (rep.smooth_window > 1)
            .then(|| mol.trajectory.smoothed_state(rep.smooth_window)).flatten();
        let bound = mol.data.bind_with_state(sel, smoothed.as_ref().unwrap_or(mol.render_state()));
        for p in bound.iter_particle() {
            let pos = glam::Vec3::new(p.pos.x, p.pos.y, p.pos.z);
            // Bounds belong to representations: overlapping selections may render the
            // same atom at different sizes. Deduplicate only the visibility search.
            let radius = rep.params.visual_radius(p.atom.vdw());
            out.visual_bounds.push((pos, radius));
            if let Some(&i) = target_indices.get(&(mi, p.id)) {
                let entry: &mut (glam::Vec3, f32) = &mut out.target[i];
                entry.1 = entry.1.max(radius);
            } else {
                target_indices.insert((mi, p.id), out.target.len());
                out.target.push((pos, radius));
            }
        }
        if let Some(geom) = rep.cached_geometry(false) {
            for vertex in &geom.mesh.vertices {
                let pos = glam::Vec3::from_array(vertex.pos);
                out.visual_bounds.push((pos, 0.0));
            }
        }
    }
    if out.target.is_empty() {
        return Err("target reps select no atoms".to_string());
    }
    // Small solid targets are scored by rendered area, including finite bonds
    // and self-occlusion. Large targets retain the accelerated atom search.
    if out.target.len() <= 512 {
        let mut pixels = crate::unobstructed::PixelScene::default();
        for (mi, mol) in scene.molecules.iter().enumerate() {
            for (ri, rep) in mol.reps.iter().enumerate() {
                let is_target = target_reps.contains(&(mi, ri));
                if (!is_target && (!mol.visible || !rep.visible)) || rep.kind == RepKind::Interactions { continue; }
                let Some(sel) = &rep.sel else { continue };
                let smoothed = (rep.smooth_window > 1).then(|| mol.trajectory.smoothed_state(rep.smooth_window)).flatten();
                let bound = mol.data.bind_with_state(sel, smoothed.as_ref().unwrap_or(mol.render_state()));
                let built;
                let geom = if let Some(geom) = rep.cached_geometry(true) { geom } else {
                    let ss = geometry::needs_ss(&rep.params, rep.color).then(|| SsMap::compute(&bound, rep.ss_algo));
                    built = geometry::build_with_reference(&bound, mol.n_atoms, &mol.bonds, &rep.params, rep.color_spec(), rep.material, ss.as_ref(), true, Some(mol.trajectory.frames.first().unwrap_or_else(|| mol.data.state())));
                    built.as_ref()
                };
                if is_target { pixels.target.extend(geom); } else { pixels.occluders.extend(geom); }
            }
        }
        if !pixels.target.is_empty() { out.pixels = Some(pixels); }
    }
    for (mi, mol) in scene.molecules.iter().enumerate() {
        if !mol.visible {
            continue;
        }
        for (ri, rep) in mol.reps.iter().enumerate() {
            if target_reps.contains(&(mi, ri)) || !rep.visible || rep.kind == RepKind::Interactions
            {
                continue;
            }
            let Some(sel) = &rep.sel else { continue };
            let smoothed = (rep.smooth_window > 1).then(|| mol.trajectory.smoothed_state(rep.smooth_window)).flatten();
            let state = smoothed.as_ref().unwrap_or(mol.render_state());
            let bound = mol.data.bind_with_state(sel, state);
            if rep.kind.draws_mesh() {
                let built;
                let mesh = if !rep.geom_dirty && !rep.coords_dirty {
                    rep.mesh_cache.as_ref().map(|cache| &cache.mesh)
                } else { None };
                let mesh = if let Some(mesh) = mesh { mesh } else {
                    let ss = geometry::needs_ss(&rep.params, rep.color).then(|| SsMap::compute(&bound, rep.ss_algo));
                    built = geometry::build_with_reference(&bound, mol.n_atoms, &mol.bonds, &rep.params, rep.color_spec(), rep.material, ss.as_ref(), true, Some(mol.trajectory.frames.first().unwrap_or_else(|| mol.data.state())));
                    &built.mesh
                };
                for triangle in mesh.indices.chunks_exact(3) {
                    out.triangles.push([0,1,2].map(|i| glam::Vec3::from_array(mesh.vertices[triangle[i] as usize].pos)));
                }
                continue;
            }
            for p in bound.iter_particle() {
                // Target atoms are already blockers in the combined projection.
                if target_indices.contains_key(&(mi, p.id)) { continue; }
                let radius = rep.params.visual_radius(p.atom.vdw());
                if let Some(&i) = occluder_indices.get(&(mi, p.id)) {
                    let entry: &mut (glam::Vec3, f32) = &mut out.occluders[i];
                    entry.1 = entry.1.max(radius);
                } else {
                    occluder_indices.insert((mi, p.id), out.occluders.len());
                    out.occluders
                        .push((glam::Vec3::new(p.pos.x, p.pos.y, p.pos.z), radius));
                }
            }
        }
    }
    Ok(out)
}

enum GeometryBuild {
    Ready(geometry::GeometryData),
    #[cfg(not(target_arch = "wasm32"))]
    Background(crate::geometry_jobs::Input),
}

fn prepare_geometry(
    bound: &(impl ParticleIterProvider + AtomProvider),
    state: &State,
    n_atoms: usize,
    params: &geometry::RepParams,
    color: crate::color::ColorSpec,
    material: crate::material::Material,
    ss: Option<&SsMap>,
    cartoon: Option<&geometry::CartoonCache>,
    dashed: bool,
    background: bool,
    build: impl FnOnce() -> geometry::GeometryData,
) -> GeometryBuild {
    #[cfg(not(target_arch = "wasm32"))]
    if background {
        use crate::geometry_jobs::Input;
        let input = if let Some(cartoon) = cartoon {
            Some(Input::Cartoon(cartoon.snapshot(state, dashed)))
        } else if let geometry::RepParams::Surface {
            probe,
            quality,
            smoothing,
        } = *params
        {
            let colors = crate::color::Colorizer::new(color, bound, n_atoms, ss);
            Some(Input::Surface(
                geometry::SurfaceInput::new(bound, &colors, probe, quality, smoothing),
                material,
            ))
        } else {
            None
        };
        if let Some(input) = input {
            return if input.worth_offloading() {
                GeometryBuild::Background(input)
            } else {
                // The owned snapshot is already complete. Small builds can consume it
                // here instead of gathering the same coordinates and colors again.
                GeometryBuild::Ready(input.build(&std::sync::atomic::AtomicBool::new(false)))
            };
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (
        bound, state, n_atoms, params, color, material, ss, cartoon, dashed, background,
    );
    GeometryBuild::Ready(build())
}

#[cfg(not(target_arch = "wasm32"))]
fn queue_geometry(rep: &mut Representation, input: crate::geometry_jobs::Input) {
    match crate::geometry_jobs::Job::try_start(input) {
        Ok(job) => {
            rep.geometry_job = Some(job);
            rep.geometry_waiting = false;
            rep.geom_dirty = false;
            rep.coords_dirty = false;
        }
        Err(_) => rep.geometry_waiting = true, // Retry latest input; never queue stale frames.
    }
}

/// Recompile dirty selections and rebuild/reupload dirty geometry. Returns true if any
/// geometry was uploaded (so the frame needs re-rendering).
///
/// A free function rather than an `App` method: it reaches exactly four of `App`'s fields,
/// and they are disjoint at every call site — so naming them in the signature says what the
/// hottest function in the app actually touches, and lets a caller keep the rest of `self`
/// borrowed while it runs.
pub(super) fn rebuild_dirty(
    scene: &mut Scene, renderer: &SceneRenderer, settings: &Settings,
    view_dirty: bool, rs: &eframe::egui_wgpu::RenderState,
    gray_active: Option<crate::scene::MolId>, background: bool,
) -> bool {
    rebuild_dirty_inner(scene,renderer,settings,view_dirty,rs,gray_active,RebuildOptions { background, preserve_cached_ss: false })
}

/// Preserve frozen secondary structure when first reconstructing a movie snapshot.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn rebuild_movie_snapshot(
    scene: &mut Scene, renderer: &SceneRenderer, settings: &Settings,
    rs: &eframe::egui_wgpu::RenderState,
) -> bool {
    rebuild_dirty_inner(scene,renderer,settings,true,rs,None,RebuildOptions { background: false, preserve_cached_ss: true })
}

struct RebuildOptions {
    background: bool,
    preserve_cached_ss: bool,
}

fn rebuild_dirty_inner(
scene: &mut Scene,
renderer: &SceneRenderer,
settings: &Settings,
view_dirty: bool,
rs: &eframe::egui_wgpu::RenderState,
// The molecule currently open in the drawing editor. When set,
// representations of other molecules are greyed out to show they are inactive
// in Draw mode. `None` when not drawing → nothing greyed. The caller marks all reps
// `geom_dirty` when this changes, so a rebuild reaches every rep.
gray_active: Option<crate::scene::MolId>,
options: RebuildOptions,
) -> bool {
    let RebuildOptions { background, preserve_cached_ss } = options;
    if let RepParams::Interactions { settings: interactions } = settings.reps.style_params(RepKind::Interactions) {
        scene.interaction_settings = interactions;
    }
    let mut changed = scene.refresh_selections();
    // Whether wrapping bonds are drawn as dashed minimum-image half-bonds (read
    // once: the molecule loop below borrows `self.scene` mutably).
    let dashed = settings.behavior.dashed_pbc_bonds;
    let preferences = std::sync::Arc::new(settings.colors.clone());
    // A structural change (molecule add/remove/reorder/visibility) shifts molecule
    // indices, so the GPU pick geometry's baked `mol+1` ids must be rebuilt.
    #[cfg(not(target_arch = "wasm32"))]
    let structure_changed = view_dirty;
    // Which molecules had geometry/coords (re)built this pass — used by the
    // Interactions second pass to rebuild a contact rep when either endpoint
    // molecule changed (its own or the partner's coords/selection).
    let mut mol_changed = vec![false; scene.molecules.len()];
    for (mi, mol) in scene.molecules.iter_mut().enumerate() {
        // Rebuild on play/pause even if the trajectory index has not changed.
        let preview = background && mol.trajectory.playing && gray_active.is_none();
        for rep in &mut mol.reps {
            if let Some(cache) = &mut rep.cartoon_cache {
                rep.coords_dirty |= cache.set_detail(preview);
            }
            if rep.color_preferences != preferences {
                rep.color_preferences = preferences.clone();
                rep.geom_dirty = true;
                mol.hover_detail_dirty = true;
            }
        }
        for mesh in &mut mol.meshes {
            if mesh.dirty {
                let geom = mesh.draw_geometry();
                renderer.update(rs, &mut mesh.gpu, &geom);
                mesh.uploaded();
                changed = true;
            }
        }
        // Only visible molecules are drawn into the pick id-buffer, so don't build
        // pick geometry for hidden ones (e.g. the N−1 unshown members of a group).
        // A hidden molecule made visible later sets `view_dirty`, re-marking it.
        #[cfg(not(target_arch = "wasm32"))]
        if structure_changed && mol.visible {
            mol.pick_dirty = true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let pick_pending = mol.pick_dirty;
        #[cfg(target_arch = "wasm32")]
        let pick_pending = false;
        // Ring perception changes representation geometry, including cached trace data.
        if mol.aromatic_dirty {
            for rep in &mut mol.reps { rep.geom_dirty = true; }
            mol.aromatic_dirty = false;
        }
        let any_rep_dirty = mol
            .reps
            .iter()
            .any(|r| r.sel_dirty || r.geom_dirty || r.coords_dirty || r.appearance_dirty || r.geometry_pending());
        if !(any_rep_dirty
            || (mol.show_box && mol.box_dirty)
            || mol.glow_dirty
            || mol.hover_dirty
            || mol.hover_detail_dirty
            || pick_pending)
        {
            continue;
        }
        // The coordinates to render: the current trajectory frame, read by
        // reference (no copy into the System), or the static structure state.
        let render_state: &State = match mol.trajectory.frames.get(mol.trajectory.current) {
            Some(frame) => frame,
            None => mol.data.state(),
        };
        let n_atoms = mol.n_atoms;
        let mol_id = mol.id;
        // Whether any rep's geometry was (re)built this pass — if so and there's
        // an active selection, its glow must follow the new style/coords.
        let mut rep_geom_changed = false;
        // Reuse each smoothing window within this rebuild; no stale frame cache.
        let mut smoothed_states = std::collections::HashMap::new();
        for rep in &mut mol.reps {
            // Grey out representations of other molecules while editing.
            let grayed = matches!(gray_active, Some(tid) if mol_id != tid);
            #[cfg(not(target_arch = "wasm32"))]
            let background_allowed = background && gray_active.is_none()
                && mol.trajectory.frames.len() <= 1 && !mol.trajectory.playing
                && !rep.geometry_jobs_disabled;
            #[cfg(target_arch = "wasm32")]
            let background_allowed = false;
            #[cfg(not(target_arch = "wasm32"))]
            {
                if rep.geometry_job.is_some() && (rep.geom_dirty || rep.coords_dirty || !background_allowed) {
                    rep.geometry_job = None;
                    rep.geometry_waiting = false;
                    // A synchronous capture/edit must install the current state now.
                    if !background_allowed { rep.geom_dirty = true; }
                }
                if let Some(job) = &rep.geometry_job {
                    match job.poll() {
                        crate::geometry_jobs::Poll::Pending => continue,
                        crate::geometry_jobs::Poll::Complete(geom) => {
                            rep.geometry_job = None;
                            renderer.update(rs, &mut rep.gpu, &geom);
                            rep.cache_geometry(geom, n_atoms, dashed, false);
                            changed = true;
                            rep_geom_changed = true;
                            continue;
                        }
                        crate::geometry_jobs::Poll::Failed => {
                            rep.geometry_job = None;
                            rep.geometry_jobs_disabled = true;
                            rep.geom_dirty = true;
                            log::warn!("geometry worker failed; reverting to synchronous builds");
                        }
                    }
                }
                if !background_allowed { rep.geometry_waiting = false; }
                if background_allowed && rep.geometry_waiting
                    && matches!(rep.kind, RepKind::Cartoon | RepKind::Surface)
                    && !crate::geometry_jobs::Job::capacity_available()
                { continue; }
            }
            // Interactions reps read a *partner* molecule, so they can't be built
            // inside this `&mut`-iterator loop — a second pass below handles them.
            // Their selection was just evaluated (above); leave the geometry dirty
            // flags for that pass to consume.
            if matches!(rep.kind, RepKind::Interactions) {
                continue;
            }
            if rep.appearance_dirty && !rep.geom_dirty && !rep.coords_dirty {
                if !grayed {
                    if let Some(geom) = rep.take_material_update(dashed) {
                        renderer.update(rs, &mut rep.gpu, &geom);
                        rep.cache_material_update(geom, dashed);
                        changed = true;
                        // Positions, pick ownership, and glow geometry are unchanged.
                        continue;
                    }
                }
                rep.geom_dirty = true;
            }
            let Some(sel) = &rep.sel else {
                rep.geom_dirty = false;
                rep.coords_dirty = false;
                rep.appearance_dirty = false;
                continue;
            };

            if !rep.geom_dirty && !rep.coords_dirty {
                continue;
            }
            let state: &State = if rep.smooth_window > 1 {
                smoothed_states
                    .entry(rep.smooth_window)
                    .or_insert_with(|| mol.trajectory.smoothed_state(rep.smooth_window))
                    .as_ref()
                    .unwrap_or(render_state)
            } else {
                render_state
            };

            if rep.geom_dirty {
                // Recompute structural geometry. Surface connectivity can change,
                // but its existing GPU storage can still hold the new arrays.
                let (geom, fresh_ss, primitive_cache, cartoon_cache) = {
                    let bound = mol.data.bind_with_state(sel, state);
                    let ss = geometry::needs_ss(&rep.params, rep.color).then(|| {
                        if preserve_cached_ss && !rep.ss_per_frame && !rep.dynamic {
                            rep.ss_cache.clone().unwrap_or_else(|| SsMap::compute(&bound, rep.ss_algo))
                        } else { SsMap::compute(&bound, rep.ss_algo) }
                    });
                    let primitive_cache = geometry::PrimitiveCache::new(
                        &bound, n_atoms, &mol.bonds, &rep.params, rep.color_spec(), rep.material,
                        ss.as_ref(),
                        mol.trajectory.frames.first().unwrap_or_else(|| mol.data.state()),
                    );
                    let mut cartoon_cache = geometry::CartoonCache::new(
                        &bound, n_atoms, &rep.params, rep.color_spec(), rep.material, ss.as_ref(),
                    );
                    if let Some(cache) = &mut cartoon_cache {
                        cache.set_detail(preview);
                    }
                    let mut result = prepare_geometry(&bound, state, n_atoms, &rep.params,
                        rep.color_spec(), rep.material, ss.as_ref(), cartoon_cache.as_ref(), dashed,
                        background_allowed, || primitive_cache.as_ref().map_or_else(
                            || cartoon_cache.as_ref().map_or_else(
                                || geometry::build_with_reference(&bound, n_atoms, &mol.bonds, &rep.params, rep.color_spec(), rep.material, ss.as_ref(), dashed, Some(mol.trajectory.frames.first().unwrap_or_else(|| mol.data.state()))),
                                |cache| cache.build(state, dashed),
                            ),
                            |cache| cache.build(state, dashed),
                        ));
                    match &mut result {
                        GeometryBuild::Ready(geom) => {
                            geometry::append_aromatic_circles(
                                geom, &bound, &mol.aromatic_rings, &rep.params, rep.material,
                            );
                            if grayed { gray_out(geom); }
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        GeometryBuild::Background(_) => (),
                    }
                    (result, ss, primitive_cache, cartoon_cache)
                };
                rep.ss_cache = fresh_ss;
                rep.primitive_cache = primitive_cache;
                rep.cartoon_cache = cartoon_cache;
                let geom = match geom {
                    GeometryBuild::Ready(geom) => geom,
                    #[cfg(not(target_arch = "wasm32"))]
                    GeometryBuild::Background(input) => { queue_geometry(rep, input); continue; }
                };
                if rep.kind == RepKind::Surface {
                    renderer.update(rs, &mut rep.gpu, &geom);
                } else {
                    rep.gpu = renderer.upload(rs, &geom);
                }
                rep.cache_geometry(geom, n_atoms, dashed, grayed);
                rep.geom_dirty = false;
                rep.coords_dirty = false;
                changed = true;
                rep_geom_changed = true;
            } else if rep.coords_dirty {
                // Coordinates-only frame change: rebuild geometry reusing the
                // cached secondary structure (no DSSP), then update the
                // existing GPU buffers in place (no reallocation).
                let geom = {
                    let bound = mol.data.bind_with_state(sel, state);
                    let mut result = prepare_geometry(&bound, state, n_atoms, &rep.params,
                        rep.color_spec(), rep.material, rep.ss_cache.as_ref(), rep.cartoon_cache.as_ref(),
                        dashed, background_allowed, || rep.primitive_cache.as_ref().map_or_else(
                            || rep.cartoon_cache.as_ref().map_or_else(
                                || geometry::build_with_reference(&bound, n_atoms, &mol.bonds, &rep.params, rep.color_spec(), rep.material, rep.ss_cache.as_ref(), dashed, Some(mol.trajectory.frames.first().unwrap_or_else(|| mol.data.state()))),
                                |cache| cache.build(state, dashed),
                            ),
                            |cache| cache.build(state, dashed),
                        ));
                    match &mut result {
                        GeometryBuild::Ready(geom) => {
                            geometry::append_aromatic_circles(
                                geom, &bound, &mol.aromatic_rings, &rep.params, rep.material,
                            );
                            if grayed { gray_out(geom); }
                        }
                        #[cfg(not(target_arch = "wasm32"))]
                        GeometryBuild::Background(_) => (),
                    }
                    result
                };
                let geom = match geom {
                    GeometryBuild::Ready(geom) => geom,
                    #[cfg(not(target_arch = "wasm32"))]
                    GeometryBuild::Background(input) => { queue_geometry(rep, input); continue; }
                };
                renderer.update(rs, &mut rep.gpu, &geom);
                rep.cache_geometry(geom, n_atoms, dashed, grayed);
                rep.coords_dirty = false;
                changed = true;
                rep_geom_changed = true;
            }
        }
        drop(smoothed_states);
        mol_changed[mi] = rep_geom_changed;
        // Periodic-box wireframe: (re)build when dirty, regardless of whether
        // it's currently shown — both the molecule-level box toggle *and* a
        // rep's periodic `Box` toggle draw this geometry, and the latter isn't
        // tracked by `box_dirty`, so keep `box_gpu` ready whenever a box exists.
        // Use the current frame's box (tracks NPT box changes); fall back to the
        // structure's own box when a trajectory frame carries none.
        if mol.box_dirty {
            let pb = render_state
                .pbox
                .as_ref()
                .or_else(|| mol.data.state().pbox.as_ref());
            let lines = pb.map(geometry::box_wireframe).unwrap_or_default();
            let geom = geometry::GeometryData { lines, ..Default::default() };
            renderer.update(rs, &mut mol.box_gpu, &geom);
            mol.box_dirty = false;
            changed = true;
        }

        // If any rep's geometry was rebuilt (style/selection/coords changed) and
        // there's a pending/hover highlight, rebuild its glow so it follows.
        if rep_geom_changed && mol.pending.is_some() {
            mol.glow_dirty = true;
        }
        if rep_geom_changed && mol.hover.is_some() {
            mol.hover_dirty = true;
        }
        if rep_geom_changed && mol.hover_detail.is_some() {
            mol.hover_detail_dirty = true;
        }
        if rep_geom_changed {
            mol.hover_grid = None; // its filtered atom set depends on the reps/coords
        }

        // Active-selection glow: rebuild the pending atoms in each rep's own
        // style (so the highlight glows in the current style), or clear it. Runs
        // after the rep loop so Cartoon reps' `ss_cache` is already populated.
        if mol.glow_dirty {
            let geom = match &mol.pending {
                Some(pending) => build_glow(
                    &mol.data, &mol.bonds, &mol.reps, &pending.atoms, render_state, n_atoms,
                    dashed,
                ),
                None => geometry::GeometryData::default(),
            };
            renderer.update(rs, &mut mol.glow_gpu, &geom);
            mol.glow_dirty = false;
            changed = true;
        }
        // Hover highlight: same builder, the hovered residue's atoms (steady glow).
        if mol.hover_dirty {
            let geom = match &mol.hover {
                Some(atoms) => build_glow(
                    &mol.data, &mol.bonds, &mol.reps, atoms, render_state, n_atoms, dashed,
                ),
                None => geometry::GeometryData::default(),
            };
            renderer.update(rs, &mut mol.hover_gpu, &geom);
            mol.hover_dirty = false;
            changed = true;
        }
        // Hover detail lens: faded CPK ball-and-stick of the atoms near the
        // cursor view-line (built from `hover_detail`), over a Cartoon/Surface rep.
        if mol.hover_detail_dirty {
            let geom = match &mol.hover_detail {
                Some(d) => {
                    build_hover_detail(&mol.data, &mol.bonds, d, render_state, n_atoms, dashed, preferences.clone())
                }
                None => geometry::GeometryData::default(),
            };
            renderer.update(rs, &mut mol.hover_detail_gpu, &geom);
            mol.hover_detail_dirty = false;
            changed = true;
        }
        // GPU pick geometry (native): rebuild when the molecule's geometry/coords
        // changed (rep_geom_changed covers both) or it was flagged dirty (init /
        // structure change). Mirrors the atoms CPU `pick` would ray-cast.
        #[cfg(not(target_arch = "wasm32"))]
        if rep_geom_changed || mol.pick_dirty {
            let geom = build_pick(mol, mi, render_state);
            renderer.update_pick(rs, &mut mol.pick_gpu, &geom);
            mol.pick_dirty = false;
            // No `changed = true`: pick geometry isn't drawn in render_scene, so
            // it doesn't require a scene re-render on its own.
        }
    }

    // --- Second pass: Interactions reps ---
    // They render contacts between their own selection and a *partner* rep in
    // (possibly) another molecule, so they must read two molecules at once —
    // impossible inside the `&mut`-iterator loop above. Rebuild one when its own
    // flags are dirty OR either endpoint molecule's geometry/coords changed.
    let mut inter_jobs: Vec<(usize, usize)> = Vec::new();
    let mut need_rings: std::collections::HashSet<usize> = std::collections::HashSet::new();
    // A structural change (visibility toggle, group member switch via the slider,
    // molecule add/remove) doesn't rebuild any rep's geometry, but it can change
    // which molecule a partner resolves to (group-following) or its visibility — so
    // rebuild every interactions rep on it too.
    let structural = view_dirty;
    for (mi, mol) in scene.molecules.iter().enumerate() {
        for (ri, rep) in mol.reps.iter().enumerate() {
            if !matches!(rep.kind, RepKind::Interactions) {
                continue;
            }
            let partner = partner_index(scene, rep).map(|(p, _)| p);
            let self_changed =
                rep.geom_dirty || rep.coords_dirty || mol_changed[mi] || structural;
            let partner_changed = partner.is_some_and(|pmi| mol_changed[pmi]);
            if self_changed || partner_changed {
                inter_jobs.push((mi, ri));
                // Both endpoint molecules need their aromatic-ring cache for the π
                // interactions (populated mutably here, before the immutable build).
                need_rings.insert(mi);
                if let Some(pmi) = partner {
                    need_rings.insert(pmi);
                }
            }
        }
    }
    for mi in need_rings {
        scene.molecules[mi].ensure_interaction_rings();
    }
    for (mi, ri) in inter_jobs {
        // Compute (immutable scene borrow), then upload + store (drops the borrow
        // first, so mutating the rep afterwards is fine).
        let found = detect_interactions(scene, mi, ri);
        let RepParams::Interactions { settings } = scene.molecules[mi].reps[ri].params else { continue };
        let geom = geometry::interaction_geometry(&found, &settings);
        log::debug!(
            "interactions rep {mi}:{ri} → {} dashed line vertices",
            geom.lines.len()
        );
        let gpu = renderer.upload(rs, &geom);
        let rep = &mut scene.molecules[mi].reps[ri];
        rep.interaction_cache = found.into_iter().map(crate::pick::InteractionGeometry::new).collect();
        rep.gpu = gpu;
        rep.geom_dirty = false;
        rep.coords_dirty = false;
        changed = true;
    }
    changed
}

#[cfg(test)]
mod gray_out_tests {
    use super::*;
    use crate::render::SphereInstance;

    /// A saturated colour comes back desaturated (its channels pulled toward each other),
    /// dimmed (its dominant channel darker), with its opacity (alpha) untouched.
    #[test]
    fn gray_out_desaturates_dims_and_keeps_alpha() {
        // Saturated red, fully opaque (RGBA little-endian: R=0xFF, A=0xFF).
        let red = 0xFF00_00FFu32;
        let mut geom = geometry::GeometryData {
            spheres: vec![SphereInstance {
                center: [0.0; 3],
                radius: 1.0,
                color: red,
                mat: 0,
                pick: [0, 0],
            }],
            ..Default::default()
        };
        gray_out(&mut geom);
        let c = geom.spheres[0].color;
        let (r, g, b, a) = (
            c & 0xff,
            (c >> 8) & 0xff,
            (c >> 16) & 0xff,
            (c >> 24) & 0xff,
        );
        assert_eq!(a, 0xff, "opacity must be preserved");
        assert!(r < 0xff, "dominant channel must be dimmed: {r}");
        assert!(g > 0 && b > 0, "grey channels must lift toward luminance");
        // Much closer to neutral grey than the original (|R−G| was 255).
        assert!((r as i32 - g as i32).abs() < 64, "must read as desaturated");
    }
}

#[cfg(test)]
mod unobstructed_tests {
    use super::*;
    use molar::prelude::LenProvider;

    fn fixture_scene() -> Scene {
        let path =
            std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"));
        let mut scene = Scene::default();
        for _ in 0..2 {
            let raw = crate::data::load_records(path, &crate::data::bonds::BondParams::default())
                .unwrap()
                .remove(0);
            scene.add(raw, &crate::settings::RepDefaults::default());
        }
        scene
    }

    fn rep(selection: &str) -> Representation {
        let mut rep = Representation::new(RepKind::Vdw);
        rep.sel_text = selection.into();
        rep.geom_dirty = false;
        rep
    }

    #[test]
    fn deduplicates_targets_and_blockers_without_merging_distinct_molecules() {
        let mut scene = fixture_scene();
        scene.molecules[0].reps = vec![
            rep("index 0 1"),
            rep("index 1 2"),
            rep("index 0 1 2 3"),
            rep("index 3 4"),
        ];
        scene.molecules[1].reps = vec![rep("index 0 1")];
        let atoms = gather_unobstructed_atoms(&mut scene, &[(0, 0), (0, 1), (0, 0)]).unwrap();
        assert_eq!(atoms.target.len(), 3);
        assert_eq!(atoms.occluders.len(), 4); // 3,4 on mol 0; 0,1 on mol 1.
        assert!(scene.molecules[0].reps.iter().all(|r| !r.gpu.has_geometry()));
        assert!(scene.molecules[0]
            .reps
            .iter()
            .all(|r| !r.sel_dirty && r.geom_dirty));
    }

    #[test]
    fn framing_includes_visual_radii_for_overlapping_targets() {
        let mut scene = fixture_scene();
        scene.molecules[0].reps = vec![rep("index 0"), rep("index 0")];
        scene.molecules[0].reps[0].params = RepParams::Licorice {
            bond_radius: 0.03, bond_color_blend: 0.0,
        };
        scene.molecules[0].reps[1].params = RepParams::Vdw { scale: 2.0 };
        let small = gather_unobstructed_atoms(&mut scene, &[(0, 0)]).unwrap();
        let bounds = |atoms: &UnobstructedAtoms| atoms.visual_bounds.iter().fold(
            (glam::Vec3::splat(f32::INFINITY), glam::Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), &(p, r)| (min.min(p - glam::Vec3::splat(r)), max.max(p + glam::Vec3::splat(r))));
        let (min, max) = bounds(&small);
        assert!((max - min - glam::Vec3::splat(0.06)).length() < 1e-5);
        let both = gather_unobstructed_atoms(&mut scene, &[(0, 0), (0, 1)]).unwrap();
        assert_eq!(both.target.len(), 1);
        let (pos, radius) = both.target[0];
        let (min, max) = bounds(&both);
        assert!((min - (pos - glam::Vec3::splat(radius))).length() < 1e-5);
        assert!((max - (pos + glam::Vec3::splat(radius))).length() < 1e-5);
        let reverse = gather_unobstructed_atoms(&mut scene, &[(0, 1), (0, 0)]).unwrap();
        assert_eq!(bounds(&both), bounds(&reverse));
        assert_eq!(both.target, reverse.target);
        assert_eq!(small.target[0].1, 0.03);
    }

    #[test]
    fn skips_hidden_molecules_reps_and_interactions() {
        let mut scene = fixture_scene();
        let mut hidden = rep("index 3");
        hidden.visible = false;
        let mut interactions = rep("index 4");
        interactions.kind = RepKind::Interactions;
        scene.molecules[0].reps = vec![rep("index 0"), rep("index 1"), hidden, interactions];
        scene.molecules[1].visible = false;
        let atoms = gather_unobstructed_atoms(&mut scene, &[(0, 0)]).unwrap();
        assert_eq!(atoms.target.len(), 1);
        assert_eq!(atoms.occluders.len(), 1);
        assert!(scene.molecules[0].reps[2].sel_dirty);
        assert!(scene.molecules[0].reps[3].sel_dirty);
        assert!(scene.molecules[1].reps[0].sel_dirty);
    }

    #[test]
    fn glowing_and_dashed_interactions_never_obstruct_or_expand_combined_targets() {
        use crate::interactions::{Interaction, InteractionKind, InteractionSettings};
        use glam::Vec3;
        // Cover both the small-target pixel scorer and the large-target atom scorer.
        for selection in ["index 0:2", "index 0:599"] {
            let mut scene = fixture_scene();
            scene.molecules[0].reps = vec![rep(selection), rep("index 700:710")];
            scene.molecules[1].visible = false;
            let baseline = gather_unobstructed_atoms(&mut scene, &[(0, 0)]).unwrap();
            let direction = |atoms: &UnobstructedAtoms| {
                if let Some(pixels) = &atoms.pixels {
                    pixels.best_direction(32, None, &|| false).unwrap()
                } else {
                    crate::unobstructed::best_unobstructed_direction(&atoms.target, &atoms.occluders, 32)
                }
            };
            let expected_direction = direction(&baseline);
            let origin = baseline.target[0].0;
            for glowing in [false, true] {
                let settings = InteractionSettings { glowing_path: glowing, line_width: 20.0, ..Default::default() };
                let geometry = geometry::interaction_geometry(&[Interaction { atoms: Default::default(),  kind: InteractionKind::HBond,
                    a: origin + Vec3::new(-0.3, 0.0, 0.1), b: origin + Vec3::new(0.3, 0.0, 0.1),
                    angle: None, offset: None }], &settings);
                assert_eq!(!geometry.mesh.vertices.is_empty(), glowing);
                assert_eq!(!geometry.lines.is_empty(), !glowing);
                let mol = &mut scene.molecules[0];
                let mut annotation = Representation::new(RepKind::Interactions);
                annotation.params = RepParams::Interactions { settings };
                annotation.sel = Some(mol.data.select_all());
                annotation.sel_dirty = false;
                annotation.geom_dirty = false;
                annotation.coords_dirty = false;
                annotation.cache_geometry(geometry, mol.n_atoms, true, false);
                assert!(annotation.cached_geometry(true).is_some(), "exercise populated, clean annotation geometry");
                mol.reps.push(annotation);
                for targets in [vec![(0, 0)], vec![(0, 0), (0, 2)]] {
                    let actual = gather_unobstructed_atoms(&mut scene, &targets).unwrap();
                    assert_eq!(actual.target, baseline.target);
                    assert_eq!(actual.occluders, baseline.occluders);
                    assert_eq!(actual.visual_bounds, baseline.visual_bounds);
                    assert_eq!(actual.triangles, baseline.triangles);
                    assert_eq!(actual.pixels.is_some(), baseline.pixels.is_some());
                    assert_eq!(direction(&actual), expected_direction);
                }
                assert!(gather_unobstructed_atoms(&mut scene, &[(0, 2)]).err().unwrap().contains("interactions are annotations"));
                scene.molecules[0].reps.pop();
            }
        }
    }

    #[test]
    fn selection_refresh_preserves_invalid_selection_and_handles_empty_selection() {
        let mut scene = fixture_scene();
        scene.molecules[0].reps = vec![rep("index 0:1")];
        scene.refresh_selections();
        assert_eq!(scene.molecules[0].reps[0].sel.as_ref().unwrap().len(), 2);
        scene.molecules[0].reps[0].sel_text = "  definitely_invalid_keyword".into();
        scene.molecules[0].reps[0].sel_dirty = true;
        scene.refresh_selections();
        assert_eq!(scene.molecules[0].reps[0].sel.as_ref().unwrap().len(), 2);
        assert!(scene.molecules[0].reps[0].sel_error.is_some());
        scene.molecules[0].reps[0].sel_text = "index 999999".into();
        scene.molecules[0].reps[0].sel_dirty = true;
        assert!(scene.refresh_selections());
        let r = &scene.molecules[0].reps[0];
        assert!(r.sel.is_none() && r.sel_empty && r.sel_error.is_none());
        assert!(!r.sel_dirty);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "preparation_audit_tests.rs"]
mod preparation_audit_tests;

#[cfg(all(test, not(target_arch = "wasm32")))]
mod geometry_job_tests {
    use super::*;

    fn surface_glow_scene(selection: &str) -> Scene {
        let raw=crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/../../tests/2lao.pdb"))).unwrap();
        let mut scene=Scene::default();scene.add(raw,&Settings::default().reps);
        let mut rep=Representation::new(RepKind::Surface);
        rep.params=RepParams::Surface {probe:0.14,quality:0,smoothing:1};
        rep.sel_text=selection.into();rep.color=ColorMethod::Element;
        scene.molecules[0].reps=vec![rep];scene.refresh_selections();scene
    }

    fn surface_glow_subsets(mol: &crate::scene::Molecule) -> [Vec<usize>;3] {
        let all=mol.reps[0].sel.as_ref().unwrap().get_index_slice();
        let topo=mol.data.topology();let residue=topo.get_atom(all[0]).unwrap().get_resindex();
        [vec![all[0]],all.iter().copied().filter(|&i|topo.get_atom(i).unwrap().get_resindex()==residue).collect(),all.to_vec()]
    }

    fn glow_build<const UNIFORM: bool>(mol: &crate::scene::Molecule, atoms: &[usize]) -> geometry::GeometryData {
        build_glow_impl::<UNIFORM>(&mol.data,&mol.bonds,&mol.reps,atoms,mol.render_state(),mol.n_atoms,false)
    }

    fn assert_glow_shape(a: &geometry::GeometryData,b: &geometry::GeometryData) {
        assert_eq!(a.mesh.indices,b.mesh.indices);assert_eq!(a.mesh.vert_atom,b.mesh.vert_atom);
        assert_eq!(a.mesh.vert_res,b.mesh.vert_res);assert_eq!(a.mesh.vertices.len(),b.mesh.vertices.len());
        for (a,b) in a.mesh.vertices.iter().zip(&b.mesh.vertices) {
            assert_eq!(a.pos,b.pos);assert_eq!(a.normal,b.normal);assert_eq!(a.mat,b.mat);
        }
        assert_eq!(bytemuck::cast_slice::<_,u8>(&a.spheres),bytemuck::cast_slice::<_,u8>(&b.spheres));
        assert_eq!(bytemuck::cast_slice::<_,u8>(&a.cylinders),bytemuck::cast_slice::<_,u8>(&b.cylinders));
    }

    #[test]
    fn surface_glow_uniform_color_preserves_geometry() {
        let mut scene=surface_glow_scene("resid 1:3");
        let mol=&mut scene.molecules[0];let subsets=surface_glow_subsets(mol);
        for quality in [0,2,4] {
            mol.reps[0].params=RepParams::Surface {probe:0.14,quality,smoothing:1};
            for atoms in &subsets {assert_glow_shape(&glow_build::<false>(mol,atoms),&glow_build::<true>(mol,atoms));}
        }
        // Other representation styles keep their original color and material data.
        let mut rep=Representation::new(RepKind::Licorice);
        rep.sel=Some(mol.data.evaluate("resid 1:3").unwrap().1);rep.color=ColorMethod::Element;
        mol.reps.push(rep);
        assert_glow_shape(&glow_build::<false>(mol,&subsets[2]),&glow_build::<true>(mol,&subsets[2]));
    }

    #[test]
    #[ignore = "CPU measurement of surface glow color work"]
    fn surface_glow_color_paired_benchmark() {
        let mut scene=surface_glow_scene("all");let mol=&mut scene.molecules[0];
        mol.reps[0].params=RepParams::Surface {probe:0.14,quality:2,smoothing:1};
        let atoms=mol.reps[0].sel.as_ref().unwrap().get_index_slice().to_vec();
        for uniform in [false,true] {
            mol.reps[0].color=if uniform {ColorMethod::Solid([90,120,180,255])} else {ColorMethod::Element};
            let mut times=[Vec::new(),Vec::new()];let mut paired=Vec::new();
            for iteration in 0..9 {
                let mut results=[None,None];let mut elapsed=[0.0;2];
                for mode in if iteration%2==0 {[0,1]} else {[1,0]} {
                    eprintln!("GLOW_CASE {uniform} {iteration} {mode}");
                    let start=std::time::Instant::now();
                    let geom=if mode==0 {glow_build::<false>(mol,&atoms)} else {glow_build::<true>(mol,&atoms)};
                    elapsed[mode]=start.elapsed().as_secs_f64()*1000.0;
                    if iteration>=2 {times[mode].push(elapsed[mode]);}
                    results[mode]=Some(geom);
                }
                assert_glow_shape(results[0].as_ref().unwrap(),results[1].as_ref().unwrap());
                if iteration>=2 {paired.push(100.0*(elapsed[1]/elapsed[0]-1.0));}
            }
            paired.sort_by(f64::total_cmp);
            for (mode,samples) in times.iter_mut().enumerate() {
                samples.sort_by(f64::total_cmp);
                eprintln!("GLOW_BUILD {}",serde_json::json!({"uniform":uniform,"mode":mode,
                    "median_ms":samples[3],"p95_ms":samples[6],"paired_percent":paired[3]}));
            }
        }
    }

    #[test]
    #[ignore = "short GPU surface selection and hover glow parity check"]
    fn surface_glow_uniform_color_matches_images() {
        let rs=crate::render::test_gpu();let settings=Settings::default();
        let mut renderer=SceneRenderer::new(&rs,&settings.rendering);
        let mut scene=surface_glow_scene("resid 1:20");
        let subsets=surface_glow_subsets(&scene.molecules[0]);
        let mol=&mut scene.molecules[0];
        let rep=&mol.reps[0];
        let geom=geometry::build(&mol.data.bind_with_state(rep.sel.as_ref().unwrap(),mol.data.state()),
            mol.n_atoms,&mol.bonds,&rep.params,rep.color_spec(),rep.material,None,false);
        let lo=geom.mesh.vertices.iter().fold(glam::Vec3::splat(f32::INFINITY),|a,v|a.min(glam::Vec3::from_array(v.pos)));
        let hi=geom.mesh.vertices.iter().fold(glam::Vec3::splat(f32::NEG_INFINITY),|a,v|a.max(glam::Vec3::from_array(v.pos)));
        mol.reps[0].gpu=renderer.upload(&rs,&geom);
        let mut camera=crate::camera::Camera::frame_bbox(lo,hi,0.8);
        camera.ao.enabled=false;camera.shadow.enabled=false;
        let capture=|renderer:&mut SceneRenderer,scene:&Scene,camera:&crate::camera::Camera| {
            renderer.render_scene(&rs,[160,120],camera.view(),camera.proj(4.0/3.0),camera,1.0,scene);
            let cap=renderer.read_live_for_test(&rs,[160,120]);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();cap.read()
        };
        for (case,atoms) in subsets.iter().enumerate() {
            let before=glow_build::<false>(&scene.molecules[0],atoms);
            let after=glow_build::<true>(&scene.molecules[0],atoms);assert_glow_shape(&before,&after);
            for projection in [crate::camera::Projection::Orthographic,crate::camera::Projection::Perspective] {
                camera.projection=projection;
                let mut pictures=Vec::new();
                for geom in [&before,&after] {
                    let mol=&mut scene.molecules[0];
                    if case==0 {mol.hover_gpu=renderer.upload(&rs,geom);} else {mol.glow_gpu=renderer.upload(&rs,geom);}
                    pictures.push(capture(&mut renderer,&scene,&camera));
                }
                assert_eq!(pictures[0],pictures[1],"glow {case} {projection:?}");
                if case==2 {
                    scene.molecules[0].glow_gpu=Default::default();
                    assert_ne!(pictures[0],capture(&mut renderer,&scene,&camera),"the comparison must contain visible glow");
                }
                if let Ok(dir)=std::env::var("MOLAR_VIS_TEST_IMAGES") {
                    std::fs::create_dir_all(&dir).unwrap();
                    for (mode,picture) in pictures.iter().enumerate() {picture.save(format!("{dir}/glow-{case}-{projection:?}-{mode}.png")).unwrap();}
                }
            }
            scene.molecules[0].hover_gpu=Default::default();scene.molecules[0].glow_gpu=Default::default();
        }
    }

    #[test]
    #[ignore = "short GPU checks for cached surface material edits, undo, and ray-trace invalidation"]
    fn surface_material_edits_preserve_images_and_geometry() {
        use crate::{history::{History,EditState},material::Material,script::{Command,RepRef}};
        let rs=crate::render::test_gpu();
        let settings=Settings::default();
        let mut renderer=SceneRenderer::new(&rs,&settings.rendering);
        let raw=crate::data::load(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),"/../../tests/2lao.pdb"))).unwrap();
        let mut scene=Scene::default();scene.add(raw,&settings.reps);
        let mut rep=Representation::new(RepKind::Surface);
        rep.params=RepParams::Surface {probe:0.14,quality:0,smoothing:1};
        rep.sel_text="resid 1:3".into();
        scene.molecules[0].reps=vec![rep];
        rebuild_dirty(&mut scene,&renderer,&settings,true,&rs,None,false);
        let mesh=&scene.molecules[0].reps[0].mesh_cache.as_ref().unwrap().mesh;
        let lo=mesh.vertices.iter().fold(glam::Vec3::splat(f32::INFINITY),|a,v|a.min(glam::Vec3::from_array(v.pos)));
        let hi=mesh.vertices.iter().fold(glam::Vec3::splat(f32::NEG_INFINITY),|a,v|a.max(glam::Vec3::from_array(v.pos)));
        let mut camera=crate::camera::Camera::frame_bbox(lo,hi,0.8);
        camera.ao.enabled=false;camera.shadow.enabled=false;
        let mut history=History::new(EditState::capture(&scene));
        let mut old_revision=scene.molecules[0].reps[0].geometry_revision;
        for (step,name) in ["Glossy","Glass","Opaque",Material::MolecularNodes.label(),"undo"].into_iter().enumerate() {
            let vertex_ptr=scene.molecules[0].reps[0].mesh_cache.as_ref().unwrap().mesh.vertices.as_ptr();
            if name=="undo" {history.undo(&mut scene);} else {
                crate::script::apply_scene_command(&mut scene,&mut camera,&settings.reps,
                    Command::Material {mol:0,rep:RepRef::Index(0),name:name.into()}).unwrap();
                history.maybe_record(EditState::capture(&scene));
            }
            assert!(scene.molecules[0].reps[0].appearance_dirty);
            assert!(!scene.molecules[0].reps[0].geom_dirty);
            assert!(rebuild_dirty(&mut scene,&renderer,&settings,false,&rs,None,false));
            let mol=&scene.molecules[0];let rep=&mol.reps[0];
            let mesh=&rep.mesh_cache.as_ref().unwrap().mesh;
            assert_eq!(vertex_ptr,mesh.vertices.as_ptr(),"material edit must reuse the mesh allocation");
            assert_ne!(rep.geometry_revision,old_revision);old_revision=rep.geometry_revision;
            let fresh=geometry::build(&mol.data.bind_with_state(rep.sel.as_ref().unwrap(),mol.render_state()),
                mol.n_atoms,&mol.bonds,&rep.params,rep.color_spec(),rep.material,None,settings.behavior.dashed_pbc_bonds);
            assert_eq!(bytemuck::cast_slice::<_,u8>(&mesh.vertices),bytemuck::cast_slice::<_,u8>(&fresh.mesh.vertices));
            assert_eq!(mesh.indices,fresh.mesh.indices);assert_eq!(mesh.vert_atom,fresh.mesh.vert_atom);
            let capture=|renderer:&mut SceneRenderer,scene:&Scene| {
                let cap=renderer.capture_begin(&rs,160,120,camera.view(),camera.proj(4.0/3.0),&camera,scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();cap.read()
            };
            let cached=capture(&mut renderer,&scene);
            let fresh_gpu=renderer.upload(&rs,&fresh);
            let saved=std::mem::replace(&mut scene.molecules[0].reps[0].gpu,fresh_gpu);
            let reference=capture(&mut renderer,&scene);
            scene.molecules[0].reps[0].gpu=saved;
            assert_eq!(cached,reference,"raster {name}");
            // Compare cache-based RT preparation with an explicit fresh CPU build.
            assert!(scene.molecules[0].reps[0].cached_geometry(settings.behavior.dashed_pbc_bonds).is_some());
            renderer.prepare_raytrace(&rs,&scene,&camera,[96,72],settings.behavior.dashed_pbc_bonds);
            let cap=renderer.capture_begin_raytrace(&rs,96,72,&camera,2).unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();let rt_cached=cap.read();
            scene.molecules[0].reps[0].geom_dirty=true;
            assert!(scene.molecules[0].reps[0].cached_geometry(settings.behavior.dashed_pbc_bonds).is_none());
            renderer.prepare_raytrace(&rs,&scene,&camera,[96,72],settings.behavior.dashed_pbc_bonds);
            let cap=renderer.capture_begin_raytrace(&rs,96,72,&camera,2).unwrap();
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();let rt_reference=cap.read();
            scene.molecules[0].reps[0].geom_dirty=false;
            assert_eq!(rt_cached,rt_reference,"ray trace {name}");
            if let Ok(dir)=std::env::var("MOLAR_VIS_TEST_IMAGES") {
                std::fs::create_dir_all(&dir).unwrap();
                cached.save(format!("{dir}/material-{step}-cached.png")).unwrap();
                reference.save(format!("{dir}/material-{step}-fresh.png")).unwrap();
                rt_cached.save(format!("{dir}/trace-{step}-cached.png")).unwrap();
                rt_reference.save(format!("{dir}/trace-{step}-fresh.png")).unwrap();
            }
        }
        assert_eq!(scene.molecules[0].reps[0].material,Material::Opaque);
    }

    #[test]
    #[ignore = "requires native GPU; verifies synchronous surface uploads and image parity"]
    fn synchronous_surfaces_reuse_capacity_and_match_fresh_images() {
        let rs = crate::render::test_gpu();
        let settings = Settings::default();
        let mut renderer = SceneRenderer::new(&rs, &settings.rendering);
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
        let mut camera = crate::camera::Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.8);
        camera.ao.enabled = true;
        camera.shadow.enabled = true;
        let mut scene = Scene::default();
        scene.add(raw, &settings.reps);
        scene.molecules[0].reps = vec![Representation::new(RepKind::Surface)];
        let mut previous: Option<(wgpu::Buffer, wgpu::Buffer)> = None;
        for (step, quality) in [2, 0, 2, 3, 0].into_iter().enumerate() {
            let rep = &mut scene.molecules[0].reps[0];
            rep.params = RepParams::Surface { probe: 0.14, quality, smoothing: step as u32 % 2 };
            rep.geom_dirty = true;
            rebuild_dirty(&mut scene, &renderer, &settings, step == 0, &rs, None, false);
            let rep = &scene.molecules[0].reps[0];
            let mesh = rep.mesh_cache.as_ref().unwrap().mesh.clone();
            let buffers = rep.gpu.test_mesh_buffers().unwrap();
            if let Some((vertices, indices)) = &previous {
                let fits = vertices.size() >= std::mem::size_of_val(mesh.vertices.as_slice()) as u64
                    && indices.size() >= std::mem::size_of_val(mesh.indices.as_slice()) as u64;
                assert_eq!(buffers.0 == *vertices && buffers.1 == *indices, fits,
                    "surface installation must retain sufficient capacity");
            }
            previous = Some(buffers);
            let capture = |renderer: &mut SceneRenderer, scene: &Scene| {
                let cap = renderer.capture_begin(&rs, 320, 240, camera.view(), camera.proj(4.0/3.0),
                    &camera, scene);
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                cap.read()
            };
            let updated = capture(&mut renderer, &scene);
            let geom = geometry::GeometryData { mesh, ..Default::default() };
            let fresh_gpu = renderer.upload(&rs, &geom);
            let reused = std::mem::replace(&mut scene.molecules[0].reps[0].gpu, fresh_gpu);
            let fresh = capture(&mut renderer, &scene);
            scene.molecules[0].reps[0].gpu = reused;
            assert_eq!(updated, fresh);
            assert!(scene.molecules[0].pick_gpu.has_geometry());
            // Alternate order in one process; include completion of queued writes.
            let mut timings = [Vec::new(), Vec::new()];
            for iteration in 0..36 {
                for mode in if iteration % 2 == 0 { [0, 1] } else { [1, 0] } {
                    let start = std::time::Instant::now();
                    let allocated = if mode == 0 {
                        Some(renderer.upload(&rs, &geom))
                    } else {
                        renderer.update(&rs, &mut scene.molecules[0].reps[0].gpu, &geom);
                        None
                    };
                    rs.queue.submit([]);
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    if iteration >= 5 { timings[mode].push(start.elapsed().as_secs_f64() * 1000.0); }
                    drop(allocated);
                }
            }
            for (mode, samples) in timings.iter_mut().enumerate() {
                samples.sort_by(f64::total_cmp);
                eprintln!("UPLOAD {}", serde_json::json!({"step":step,"quality":quality,
                    "mode":if mode == 0 {"fresh"} else {"reuse"},
                    "median_ms":samples[15],"p95_ms":samples[29],"samples_ms":samples}));
            }
            if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                std::fs::create_dir_all(&dir).unwrap();
                updated.save(format!("{dir}/surface-upload-{step}-reused.png")).unwrap();
                fresh.save(format!("{dir}/surface-upload-{step}-fresh.png")).unwrap();
            }
        }
        let rep = &mut scene.molecules[0].reps[0];
        rep.sel_text = "name NONEXISTENT".into();
        rep.sel_dirty = true;
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, false);
        assert!(!scene.molecules[0].reps[0].gpu.has_geometry());
        assert!(!scene.molecules[0].pick_gpu.has_geometry());
        scene.molecules[0].reps[0] = Representation::new(RepKind::Vdw);
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, false);
        assert!(scene.molecules[0].reps[0].gpu.has_geometry());
        assert!(scene.molecules[0].reps[0].gpu.test_mesh_buffers().is_none());
    }

    #[test]
    #[ignore = "requires native GPU; verifies palette edits invalidate primitive, surface, and cartoon caches"]
    fn palette_changes_rebuild_all_geometry_and_cancel_old_background_colors() {
        let rs = crate::render::test_gpu();
        let mut settings = Settings::default();
        let renderer = SceneRenderer::new(&rs, &settings.rendering);
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"
        ))).unwrap();
        let mut scene = Scene::default();
        scene.add(raw, &settings.reps);
        scene.molecules[0].reps = [RepKind::Vdw, RepKind::Surface, RepKind::Cartoon, RepKind::Vdw]
            .into_iter().map(Representation::new).collect();
        scene.molecules[0].reps[2].color = ColorMethod::SecStruct;
        scene.molecules[0].reps[3].color = ColorMethod::ResId;
        rebuild_dirty(&mut scene, &renderer, &settings, true, &rs, None, false);
        let custom = [30, 210, 90, 255];
        for number in 0..=118 { settings.colors.elements.insert(number, custom); }
        settings.colors.secondary.fill(custom);
        settings.colors.categorical.fill(custom);
        // No manual dirty flags: the palette update itself must trigger rebuilding.
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, true);
        let replacement = [180, 40, 220, 255];
        for color in settings.colors.elements.values_mut() { *color = replacement; }
        settings.colors.secondary.fill(replacement);
        settings.colors.categorical.fill(replacement);
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, false);
        let packed = crate::color::pack_rgba8(replacement);
        for rep in &scene.molecules[0].reps {
            let geometry = rep.cached_geometry(settings.behavior.dashed_pbc_bonds).unwrap();
            assert!(!rep.geometry_pending());
            if rep.kind == RepKind::Vdw {
                assert!(!geometry.spheres.is_empty());
                assert!(geometry.spheres.iter().all(|v| v.color == packed));
            } else {
                assert!(!geometry.mesh.vertices.is_empty());
                assert!(geometry.mesh.vertices.iter().all(|v| v.color == packed), "{:?}", rep.kind);
            }
        }
        // A representation recreated by history must also acquire the current palette.
        scene.molecules[0].reps[0] = Representation::new(RepKind::Vdw);
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, false);
        let geometry = scene.molecules[0].reps[0].cached_geometry(settings.behavior.dashed_pbc_bonds).unwrap();
        assert!(geometry.spheres.iter().all(|v| v.color == packed));
    }

    #[test]
    #[ignore = "requires GPU uploads"]
    fn adaptive_cartoon_restores_full_detail_on_pause_and_capture() {
        let rs = crate::render::test_gpu();
        let settings = Settings::default();
        let renderer = SceneRenderer::new(&rs, &settings.rendering);
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"))).unwrap();
        let mut scene = Scene::default();
        scene.add(raw, &settings.reps);
        let mol = &mut scene.molecules[0];
        let state = mol.render_state().clone();
        mol.append_frames(vec![state.clone(), state]);
        let mut rep = Representation::new(RepKind::Cartoon);
        rep.params.set_named("adaptive_detail", &true.into()).unwrap();
        mol.reps = vec![rep];
        let mut rebuild = |playing, interactive| {
            scene.molecules[0].trajectory.playing = playing;
            rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, interactive);
            let rep = &scene.molecules[0].reps[0];
            assert_eq!(rep.cached_geometry(settings.behavior.dashed_pbc_bonds).is_none(),
                playing && interactive);
            let mesh = &rep.mesh_cache.as_ref().unwrap().mesh;
            assert_eq!(mesh.vertices.len(), mesh.vert_atom.len());
            mesh.indices.len()
        };
        let reduced = rebuild(true, true);
        let full = rebuild(false, true);
        assert!(reduced > 0 && reduced < full);
        assert_eq!(rebuild(true, true), reduced);
        assert_eq!(rebuild(true, false), full);
        assert_eq!(rebuild(true, true), reduced);
    }

    #[test]
    #[ignore = "requires native GPU; verifies asynchronous mesh invalidation and capture barriers"]
    fn background_meshes_follow_edits_and_never_replace_newer_geometry() {
        let rs = crate::render::test_gpu();
        let settings = Settings::default();
        let renderer = SceneRenderer::new(&rs, &settings.rendering);
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/2lao.pdb"
        ))).unwrap();
        let mut scene = Scene::default(); scene.add(raw, &settings.reps);
        scene.molecules[0].reps = vec![Representation::new(RepKind::Surface)];
        rebuild_dirty(&mut scene, &renderer, &settings, true, &rs, None, true);
        assert!(scene.molecules[0].reps[0].geometry_pending());
        assert!(scene.molecules[0].reps[0].cached_geometry(settings.behavior.dashed_pbc_bonds).is_none());
        {
            let rep = &mut scene.molecules[0].reps[0];
            rep.color = crate::color::ColorMethod::Solid([255, 0, 0, 255]);
            rep.geom_dirty = true;
        }
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, true);
        // The synchronous capture path must cancel old work and install the current edit.
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, false);
        let rep = &scene.molecules[0].reps[0];
        assert!(!rep.geometry_pending());
        let mesh = &rep.mesh_cache.as_ref().unwrap().mesh;
        assert!(!mesh.vertices.is_empty());
        assert!(mesh.vertices.iter().all(|v| v.color == 0xff0000ff));
        let expected = mesh.clone();
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, true);
        }
        let mesh = &scene.molecules[0].reps[0].mesh_cache.as_ref().unwrap().mesh;
        assert_eq!(bytemuck::cast_slice::<_,u8>(&mesh.vertices), bytemuck::cast_slice::<_,u8>(&expected.vertices));
        {
            let rep = &mut scene.molecules[0].reps[0];
            rep.geom_dirty = true;
        }
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, true);
        {
            let rep = &mut scene.molecules[0].reps[0];
            rep.sel_text = "name NONEXISTENT".into(); rep.sel_dirty = true;
        }
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, true);
        let rep = &scene.molecules[0].reps[0];
        assert!(!rep.geometry_pending() && rep.mesh_cache.is_none() && !rep.gpu.has_geometry());
        // Removal/replacement also drops the receiver/cancellation token.
        scene.molecules[0].reps = vec![Representation::new(RepKind::Surface)];
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, true);
        scene.molecules[0].reps = vec![Representation::new(RepKind::Vdw)];
        rebuild_dirty(&mut scene, &renderer, &settings, false, &rs, None, false);
        assert!(scene.molecules[0].reps[0].gpu.has_geometry());
        assert!(scene.molecules[0].reps[0].mesh_cache.is_none());
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod unobstructed_render_tests {
    use super::*;

    #[test]
    #[ignore = "requires GPU; audits ribbon occlusion and ring readability for ten JAK2 inhibitors"]
    fn jak2_unobstructed_views_clear_ribbons_and_show_ring_faces() {
        use crate::material::Material;
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let rs = crate::render::test_gpu();
        let mut cc = eframe::CreationContext::_new_kittest(egui::Context::default());
        cc.wgpu_render_state = Some(rs.clone());
        let mut app = App::new(&cc, AppLaunch {
            files: vec![vec![root.join("tests/jak2.pdb")], vec![root.join("tests/jak2_inhs.sd")]],
            ..Default::default()
        }).unwrap();
        app.finish_loading();
        app.last_size = [640, 360];
        app.set_rep_style(0, 0, "cartoon").unwrap();
        let protein = &mut app.scene.molecules[0].reps[0];
        protein.params = RepParams::Cartoon { subdivisions: 12, adaptive_detail: false, coil_radius: 0.03, ribbon_width: 0.15, ribbon_thickness: 0.03, bevel_height: 0.0, cutouts: false, cutout_membrane: false };
        protein.sel_text = "not apolh".into();
        protein.sel_dirty = true;
        protein.color = ColorMethod::Solid([140,140,140,255]);
        protein.material = Material::Opaque;
        let group = app.scene.groups[0].id.0;
        let owner = app.scene.mol_index(app.scene.groups[0].members[0]).unwrap();
        let ligand = &mut app.scene.molecules[owner].reps[0];
        ligand.sel_text = "not apolh".into();
        ligand.sel_dirty = true;
        ligand.color = ColorMethod::Solid([255,0,255,255]);
        ligand.material = Material::Opaque;
        app.add_group_interactions_with_id(group, scene::reserve_rep_id().0,
            app.scene.molecules[0].id.0, app.scene.molecules[0].reps[0].id.0).unwrap();
        app.camera.ao.enabled = false;
        app.camera.shadow.enabled = false;
        app.camera.depth_cue.enabled = false;
        app.camera.background = crate::camera::Background { kind: BgKind::Solid, color: [1.0;4], ..Default::default() };
        let dir = root.join("target/unobstructed-regression");
        std::fs::create_dir_all(&dir).unwrap();
        let capture = |app: &mut App| {
            app.camera.depth_bounds = app.scene.visible_depth_bounds();
            let c = &app.camera;
            let cap = app.renderer.capture_begin(&rs, 640, 360, c.view(), c.proj(640.0/360.0),
                c, &app.scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            cap.read()
        };
        let mut failures = Vec::new();
        for member in 0..10 {
            app.show_group_member(group, member).unwrap();
            let mi = app.scene.mol_index(app.scene.groups[0].members[member]).unwrap();
            rebuild_dirty(&mut app.scene, &app.renderer, &app.settings, true, &rs, None, false);
            app.unobstructed_view_multi_immediate(&[(mi,0)], 2.0, 256).unwrap();
            let direction = app.camera.orientation * glam::Vec3::Z;
            app.scene.molecules[mi].ensure_interaction_rings();
            let mol = &app.scene.molecules[mi];
            let face = mol.interaction_rings.as_deref().unwrap_or(&[]).iter().map(|ring| {
                let points = ring.iter().map(|&i| v3(&mol.render_state().coords[i])).collect::<Vec<_>>();
                crate::interactions::ring_normal(&points).dot(direction).abs()
            }).fold(1.0_f32, f32::min);
            // The pixel oracle excludes pocket/contact dashes to measure only the
            // ribbon, using identical geometry/pose in both reference captures.
            app.scene.molecules[mi].reps[1].visible = false;
            let all_receptor = capture(&mut app);
            app.scene.molecules[0].reps[1].visible = false;
            let visible = capture(&mut app);
            app.scene.molecules[0].visible = false;
            let isolated = capture(&mut app);
            app.scene.molecules[0].visible = true;
            app.scene.molecules[0].reps[1].visible = true;
            app.scene.molecules[mi].reps[1].visible = true;
            let magenta = |p: &image::Rgba<u8>| p[0] > p[1].saturating_add(60) && p[2] > p[1].saturating_add(60);
            let reference = isolated.pixels().filter(|p| magenta(p)).count();
            let shown = isolated.pixels().zip(visible.pixels()).filter(|(a,b)| magenta(a) && magenta(b)).count();
            let fraction = shown as f32 / reference.max(1) as f32;
            let all_shown = isolated.pixels().zip(all_receptor.pixels()).filter(|(a,b)| magenta(a) && magenta(b)).count();
            let all_fraction = all_shown as f32 / reference.max(1) as f32;
            visible.save(dir.join(format!("ligand-{:02}.png",member+1))).unwrap();
            eprintln!("ligand {}: ribbon clearance {:.2}%, all receptor {:.2}%, minimum ring face {:.3}", member+1, fraction*100.0, all_fraction*100.0, face);
            // Even the least face-on ring must retain at least one fifth of
            // its face area; an edge-on collapse previously scored below 0.01.
            if fraction < 0.995 || all_fraction < 0.98 || face < 0.2 {
                failures.push(format!("ligand {}: clearance {fraction:.3}, all receptor {all_fraction:.3}, ring face {face:.3}", member+1));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("; "));
    }
    use crate::camera::{Camera, Projection};
    use glam::Vec3;

    fn bounds(spheres: &[(Vec3, f32)]) -> (Vec3, Vec3) {
        spheres.iter().fold((Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(min, max), &(p, r)| (min.min(p - Vec3::splat(r)), max.max(p + Vec3::splat(r))))
    }

    #[test]
    #[ignore = "requires GPU; renders the actual unobstructed ligand fit at several viewport shapes"]
    fn unobstructed_ligand_fits_rendered_viewport() {
        let rs = crate::render::test_gpu();
        let settings = Settings::default();
        let mut renderer = SceneRenderer::new(&rs, &settings.rendering);
        let raw = crate::data::load_records(std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"),
            "/../../tests/ligands20.sdf")), &Default::default()).unwrap().remove(0);
        let mut scene = Scene::default();
        scene.add(raw, &crate::settings::RepDefaults::default());
        let capture = |renderer: &mut SceneRenderer, scene: &Scene, camera: &Camera, w, h| {
            let cap = renderer.capture_begin(&rs, w, h, camera.view(), camera.proj(w as f32 / h as f32),
                camera, scene);
            rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            cap.read()
        };
        for kind in [RepKind::Licorice, RepKind::Vdw, RepKind::BallAndStick] {
            let mut rep = Representation::new(kind);
            rep.sel_text = "all".into();
            scene.molecules[0].reps = vec![rep];
            rebuild_dirty(&mut scene, &renderer, &settings, true, &rs, None, false);
            let atoms = gather_unobstructed_atoms(&mut scene, &[(0, 0)]).unwrap();
            let dir = crate::unobstructed::best_unobstructed_direction(&atoms.target, &atoms.occluders, 256);
            let (min, max) = bounds(&atoms.visual_bounds);
            let mut camera = Camera::frame_bbox(min, max, 0.9);
            camera.orientation = crate::unobstructed::look_along_quat(dir);
            camera.depth_cue.enabled = false;
            camera.ao.enabled = false;
            camera.shadow.enabled = false;
            camera.background = crate::camera::Background::for_theme(false);
            for projection in [Projection::Orthographic, Projection::Perspective] {
                camera.projection = projection;
                for (w, h) in [(585, 687), (320, 320), (800, 400)] {
                    if kind == RepKind::Licorice && projection == Projection::Orthographic && w == 585 {
                        camera.focus_bbox(min, max);
                        let before = capture(&mut renderer, &scene, &camera, w, h);
                        if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                            std::fs::create_dir_all(&dir).unwrap();
                            before.save(std::path::Path::new(&dir).join("unobstructed_before.png")).unwrap();
                        }
                    }
                    camera.focus_visual_bounds(&atoms.visual_bounds, w as f32 / h as f32, 1.0);
                    let image = capture(&mut renderer, &scene, &camera, w, h);
                    let background = image.get_pixel(0, 0).0;
                    let is_background = |x, y| (0..3).all(|i| image.get_pixel(x, y)[i].abs_diff(background[i]) <= 1);
                    assert!((0..w).all(|x| is_background(x, 0) && is_background(x, h - 1))
                        && (0..h).all(|y| is_background(0, y) && is_background(w - 1, y)),
                        "clipped image: {kind:?}/{projection:?}/{w}x{h}");
                    let mut min_px = [w, h];
                    let mut max_px = [0, 0];
                    for (x, y, _) in image.enumerate_pixels() {
                        if !is_background(x, y) {
                            min_px[0] = min_px[0].min(x); min_px[1] = min_px[1].min(y);
                            max_px[0] = max_px[0].max(x); max_px[1] = max_px[1].max(y);
                        }
                    }
                    let fill = ((max_px[0] - min_px[0]) as f32 / w as f32)
                        .max((max_px[1] - min_px[1]) as f32 / h as f32);
                    assert!(fill > 0.7 && fill < 0.92, "not a tight visual fit: {kind:?}/{projection:?}/{w}x{h}: {fill}");
                    if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                        std::fs::create_dir_all(&dir).unwrap();
                        image.save(std::path::Path::new(&dir).join(format!("unobstructed_{kind:?}_{projection:?}_{w}x{h}.png"))).unwrap();
                    }
                }
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod aromatic_render_tests {
    use super::*;
    use crate::camera::Camera;
    use glam::Vec3;

    #[test]
    #[ignore = "requires GPU; checks aromatic tubes through the live rebuild and trace paths"]
    fn aromatic_tubes_fit_and_render_in_each_representation() {
        use crate::{geometry::{RepKind, RepParams}, scene::Representation};
        use molar::prelude::{Atom, BondOrder};
        let rs = crate::render::test_gpu();
        let settings = crate::settings::Settings::default();
        let mut renderer = SceneRenderer::new(&rs, &settings.rendering);
        let atom = Atom::new().with_name("C").guess();
        let at = |i: usize| {
            let a = std::f32::consts::TAU * i as f32 / 6.0;
            Vec3::new(0.14 * a.cos(), 0.14 * a.sin(), 0.0)
        };
        let mut scene = Scene::default();
        scene.add(crate::data::RawMolecule::single_atom("benzene", atom.clone(), at(0)).unwrap(),
            &settings.reps);
        let mol = &mut scene.molecules[0];
        for i in 1..6 { mol.add_atom(&atom, at(i)); }
        for i in 0..6 { mol.add_bond(i, (i + 1) % 6, BondOrder::Aromatic); }
        mol.perceive_aromaticity();
        assert_eq!(mol.aromatic_rings.len(), 1);
        let mut camera = Camera::frame_bbox(Vec3::splat(-0.19), Vec3::splat(0.19), 1.0);
        camera.depth_cue.enabled = false;
        camera.background = crate::camera::Background::for_theme(false);
        for kind in [RepKind::Licorice, RepKind::BallAndStick, RepKind::Lines] {
            scene.molecules[0].reps = vec![Representation::new(kind)];
            for thick in [false, true] {
                if thick {
                    let rep = &mut scene.molecules[0].reps[0];
                    match &mut rep.params {
                        RepParams::Licorice { bond_radius, .. } => *bond_radius = 0.05,
                        RepParams::BallAndStick { sphere_scale, bond_radius, bond_smoothing, .. } => {
                            *sphere_scale = 0.45;
                            *bond_radius = 0.03;
                            *bond_smoothing = 0.5;
                        }
                        RepParams::Lines { width, .. } => *width = 12.0,
                        _ => (),
                    }
                    rep.geom_dirty = true;
                }
                rebuild_dirty(&mut scene, &renderer, &settings, true, &rs, None, false);
                let geom = scene.molecules[0].reps[0].cached_geometry(true).unwrap();
                if kind == RepKind::Lines {
                    assert!(geom.cylinders.is_empty());
                    assert!(geom.lines.len() > 100);
                } else {
                    assert_eq!(geom.cylinders.len(), 6 + 64);
                    assert!(geom.lines.is_empty());
                }
                for tilt in [0.0, 0.65] {
                    camera.orientation = glam::Quat::from_rotation_x(tilt);
                    let cap = renderer.capture_begin(&rs, 320, 240, camera.view(), camera.proj(4.0 / 3.0),
                        &camera, &scene);
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    let raster = cap.read();
                    renderer.prepare_raytrace(&rs, &scene, &camera, [320, 240], true);
                    let cap = renderer.capture_begin_raytrace(&rs, 320, 240, &camera, 128).unwrap();
                    rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                    let trace = cap.read();
                    if kind == RepKind::Lines && thick && tilt == 0.0 {
                        // A full disc of the line's half-width must cover each atom.
                        // Flat-ended quads leave a white wedge outside the ring corner.
                        for i in 0..6 {
                            let clip = camera.proj(4.0 / 3.0) * camera.view() * at(i).extend(1.0);
                            let center = glam::Vec2::new(
                                (clip.x / clip.w + 1.0) * 160.0,
                                (1.0 - clip.y / clip.w) * 120.0,
                            );
                            for y in center.y as u32 - 5..=center.y as u32 + 5 {
                                for x in center.x as u32 - 5..=center.x as u32 + 5 {
                                    if center.distance(glam::vec2(x as f32 + 0.5, y as f32 + 0.5)) < 4.5 {
                                        for img in [&raster, &trace] {
                                            let pixel = img.get_pixel(x, y);
                                            assert!(pixel[0] < 230, "gap at ring atom {i}, pixel {x},{y}");
                                        }
                                    }
                                }
                            }
                        }
                    }
                    let error: f64 = raster.pixels().zip(trace.pixels()).map(|(r, t)|
                        (0..3).map(|i| r[i].abs_diff(t[i]) as f64).sum::<f64>()).sum();
                    assert!(error / (320.0 * 240.0 * 3.0) < 3.0,
                        "{kind:?} thick={thick} tilt={tilt}: raster/trace mismatch");
                    if let Ok(dir) = std::env::var("MOLAR_VIS_TEST_IMAGES") {
                        std::fs::create_dir_all(&dir).unwrap();
                        raster.save(format!("{dir}/aromatic_{kind:?}_{thick}_{tilt}_raster.png")).unwrap();
                        trace.save(format!("{dir}/aromatic_{kind:?}_{thick}_{tilt}_trace.png")).unwrap();
                    }
                }
            }
        }
    }
}
