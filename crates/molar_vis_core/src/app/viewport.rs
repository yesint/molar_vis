//! Central 3D viewport: mouse nav, render, hover/lasso picking, pending selection.
use super::*;
use super::overlay::*;
use super::draw::DrawTool;
use super::widgets::px_to_ndc;

/// Tile-submits to issue per frame while pumping a trace. Keeps each frame's GPU work bounded
/// (so the UI stays responsive) while the trace refines progressively over several frames.
const RT_STEP_SUBMITS: u32 = 4;

impl App {
    /// The selection-glow intensity multiplier for this frame, plus whether it is *animating*.
    ///
    /// One formula, read by the 3-D glow pass **and** by the pending-selection stub in the left
    /// panel — the stub is the tree-side face of the very geometry that is glowing, so the two
    /// have to breathe in phase; computed twice they would drift into reading as two unrelated
    /// cues. The panel is laid out before the viewport, but both sample the same frame time, so
    /// the value is identical within a frame.
    ///
    /// `0.0` while a viewport **still** is warming/tracing/held: the glow isn't part of the trace,
    /// so animating it would only keep the still from ever settling (see [`Self::draw_viewport`]).
    /// A steady `1.0` when nothing is highlighted, so a non-animating caller still gets full
    /// intensity.
    pub(super) fn glow_pulse(&self, ctx: &egui::Context) -> (f32, bool) {
        let tracing = matches!(self.rt.warm, Some(RtKind::Still))
            || matches!(self.rt.job, Some(RtJob::Still))
            || self.rt.still;
        if tracing {
            return (0.0, false);
        }
        let has_glow = self
            .scene
            .molecules
            .iter()
            .any(|m| m.visible && m.pending.is_some());
        if !has_glow {
            return (1.0, false);
        }
        let t = ctx.input(|i| i.time) as f32;
        (0.70 + 0.30 * (t * 3.2).sin(), true)
    }

    /// Central panel: rebuild dirty geometry, route VMD-style mouse navigation,
    /// re-render the 3D scene only when needed, and blit it as an egui image.
    pub(super) fn draw_viewport(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show_inside(ui, |ui| {
            let render_state = frame
                .wgpu_render_state()
                .expect("wgpu render state must exist");

            // Grey-out bookkeeping: the rep open in the editor stays in colour, every other
            // rep is greyed out. When that rep changes (Draw toggled, scope re-pointed), re-mark
            // every rep dirty so the next rebuild applies or removes the grey-out.
            self.sync_draw_target();
            let gray_active = self.draw_gray_active();
            if gray_active != self.last_gray_active {
                for mol in &mut self.scene.molecules {
                    for rep in &mut mol.reps {
                        rep.geom_dirty = true;
                    }
                }
                self.last_gray_active = gray_active;
            }
            let geom_changed = build::rebuild_dirty(
                &mut self.scene,
                &self.renderer,
                &self.settings,
                self.view_dirty,
                render_state,
                gray_active,
                // Prepare the full cartoon mesh before a native image save,
                // preserving the same SS assignment and label anchors.
                !(self.rt.warm_shown && matches!(self.rt.warm, Some(RtKind::Save { .. }))),
            );
            self.camera.depth_bounds = self.scene.visible_depth_bounds();

            let geometry_pending = self.scene.molecules.iter().filter(|m| m.visible)
                .any(|m| m.reps.iter().any(|r| r.geometry_pending()));
            if geometry_pending { ui.ctx().request_repaint_after(std::time::Duration::from_millis(33)); }

            // Claim the whole central area as a draggable, scrollable surface.
            let available = ui.available_size();
            let (rect, response) =
                ui.allocate_exact_size(available, egui::Sense::click_and_drag());

            ui.ctx().accesskit_node_builder(response.id, |node| {
                node.set_role(egui::accesskit::Role::Image);
                node.set_label("Molecular viewport");
                node.set_author_id("input");
            });

            // VMD-style navigation:
            //   LMB = free 3D rotate · Shift+LMB = roll (screen-plane rotate)
            //   RMB = pan           · Shift+RMB = move scene along view Z (fixed front clip)
            //   middle = pan        · wheel = scale (zoom)
            // In Lasso pick mode an LMB drag draws the selection polygon (the held
            // modifier picks the set op on release: plain = replace, Shift = add,
            // Ctrl = subtract) — except **Alt+LMB**, which orbits so the view can be
            // rotated without leaving Lasso mode.
            let lasso_mode = self.pick_mode == PickMode::Lasso;
            if !lasso_mode {
                self.lasso_path.clear();
            }
            // Draw mode: plain LMB is the active drawing tool (handled in `draw_input`);
            // Alt+LMB orbits, so the view can be rotated without leaving Draw. RMB/MMB/
            // wheel navigate as usual. A Draw session with a pick mode active is **suspended**
            // (not dropped): picking takes over the pointer so the user can re-select the draw
            // scope, so the drawing tool is inert until the pick mode returns to Off.
            let draw_mode = self.draw.is_some() && self.pick_mode == PickMode::Off;
            // The DihedralRotate tool differs from Draw/Erase: a plain LMB drag orbits
            // the camera *unless* it grabbed a handle (then it rotates the fragment). So
            // the "suppress orbit" gate applies to the whole plain-LMB gesture for
            // Draw/Erase, but only while a handle drag is active for DihedralRotate. The
            // grab is set at drag-start in `dihedral_input` (which runs after this), so on
            // the very first drag frame `dihedral_dragging` is still false and orbit runs
            // with ~0 delta — imperceptible.
            let dihedral_tool =
                matches!(self.draw.as_ref().map(|d| d.tool), Some(DrawTool::DihedralRotate));
            let dihedral_dragging =
                self.draw.as_ref().is_some_and(|d| d.dihedral.drag.is_some());
            if response.dragged() || (response.hovered() && ui.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO)) {
                self.cancel_animation();
            }
            let delta = response.drag_delta();
            let mods = ui.input(|i| i.modifiers);
            let (shift, alt) = (mods.shift, mods.alt);
            // Alt+drag in Lasso/Draw mode orbits; otherwise an LMB lasso draws the
            // polygon (lasso), or the drawing tool acts (draw — handled separately).
            let lasso_draw = lasso_mode && !alt;
            // A plain LMB in Draw/Erase does not orbit (the tool handles it); the
            // DihedralRotate tool does orbit (unless dragging a handle — see below).
            let draw_tool_drag = draw_mode && !alt && !dihedral_tool;
            if response.dragged_by(egui::PointerButton::Primary) {
                if lasso_draw {
                    if let Some(pos) = response.interact_pointer_pos() {
                        // Drop near-duplicate points (drag jitter) for a clean polygon.
                        if self.lasso_path.last().is_none_or(|&p| (p - pos).length() > 1.5) {
                            self.lasso_path.push(pos);
                        }
                    }
                } else if draw_tool_drag {
                    // Drawing tool drag (e.g. Bond rubber-band) — see `draw_input`; no
                    // camera motion here.
                } else if dihedral_dragging {
                    // Rotating a fragment about the selected bond — see `dihedral_input`;
                    // no camera motion here.
                } else if shift && !lasso_mode && !draw_mode {
                    self.camera.roll(delta.x, self.settings.behavior.roll_sensitivity);
                } else {
                    // Non-lasso/non-draw LMB, or Alt+LMB in lasso/draw mode → free orbit.
                    self.camera
                        .orbit(delta.x, delta.y, self.settings.behavior.orbit_sensitivity);
                }
            } else if response.dragged_by(egui::PointerButton::Secondary) {
                if shift {
                    // Move the scene along the view axis with a fixed front clip plane (slabbing),
                    // not a zoom — so the molecule can be pushed through the near plane.
                    self.camera.translate_z(delta.y);
                } else {
                    self.camera.pan(delta.x, delta.y, rect.height());
                }
            } else if response.dragged_by(egui::PointerButton::Middle) {
                self.camera.pan(delta.x, delta.y, rect.height());
            }
            if response.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll != 0.0 {
                    // Zoom toward the cursor: pass its NDC position (y up) + aspect.
                    let ndc = response
                        .hover_pos()
                        .map(|p| px_to_ndc(p, rect))
                        .unwrap_or(glam::Vec2::ZERO);
                    let aspect = rect.width() / rect.height().max(1.0);
                    self.camera.zoom_scroll(scroll, ndc, aspect);
                }
            }

            let ppp = ui.ctx().pixels_per_point();
            let size_px = [
                ((rect.width() * ppp).round() as u32).max(1),
                ((rect.height() * ppp).round() as u32).max(1),
            ];

            // The pulse (and whether it animates) comes from `glow_pulse`, shared with the
            // panel's pending-selection stub. It reports no animation while a viewport **still**
            // is warming/tracing/held: the glow isn't part of the trace (the gather ignores it),
            // so animating/forcing-a-redraw for it would only stop the still from ever settling.
            // The realtime raster drawn *behind* the trace is rendered with the glow hidden
            // (`glow_pulse = 0`) so it doesn't flash. Only a viewport still (R key) replaces the
            // live view; a Save renders offscreen, leaving the live view (and its glow) interactive.
            let (glow_pulse, pulsing) = self.glow_pulse(ui.ctx());
            if pulsing {
                ui.ctx().request_repaint();
            }
            // The glow's *color* comes from the theme's `[extras]` and the viewport background —
            // one decision, shared by the shaders and the cues egui draws over the scene below.
            self.renderer
                .set_glow_color(crate::theme::glow_color(ui.ctx(), &self.camera.background));
            // The edited rep draws first so it stays visible over the grayed context reps.

            let has_animated_paths = self.scene.molecules.iter().any(|mol| mol.visible && mol.reps.iter().any(|rep|
                rep.visible && rep.params.has_animated_glowing_path() && rep.gpu.has_geometry()));
            let paths_animating = has_animated_paths && !matches!(self.rt.warm, Some(RtKind::Still))
                && !matches!(self.rt.job, Some(RtJob::Still)) && !self.rt.still;
            if paths_animating {
                let timeline_owns_time = self.preview.is_some();
                #[cfg(not(target_arch = "wasm32"))]
                let timeline_owns_time = timeline_owns_time || self.movie_job.is_some();
                if !timeline_owns_time {
                    self.renderer.set_interaction_animation_time(ui.input(|i| i.time));
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
            }

            let cam_changed = self.last_render_camera != Some(self.camera);
            let size_changed = size_px != self.last_size;
            let scene_dirty = geom_changed || cam_changed || size_changed || self.view_dirty;
            let raster_dirty = scene_dirty || pulsing || paths_animating;

            // Re-gather the tracer's scene before the next trace. The camera counts, not just the
            // geometry: multi-order bond strands are offset along the screen perpendicular, so a
            // rotation changes the primitives themselves (a trace is only started on demand, so
            // this costs one gather per trace at worst — negligible beside the trace).
            if scene_dirty {
                self.rt.scene_dirty = true;
            }

            // Ray-traced still (PyMOL-`ray` style): pressing **R** ray-traces the current view
            // and holds it until the camera/scene/size changes. No automatic tracing on idle.
            // Allowed even with a pending/hover selection (the glow just isn't traced/shown);
            // ignored while a text field has focus (so typing "r" in a selection doesn't fire).
            let rt_ok = self.renderer.raytrace_supported()
                && !self.scene.molecules.is_empty()
                && self.draw.is_none()
                && !geometry_pending;
            if ui.is_enabled()
                && rt_ok
                && self.rt.warm.is_none()
                && self.rt.job.is_none()
                && !ui.ctx().egui_wants_keyboard_input()
                && ui.input(|i| i.key_pressed(egui::Key::R))
            {
                self.rt.warm = Some(RtKind::Still); // start deferred (overlay shows first)
                self.rt.warm_shown = false;
                self.rt.still = false;
            }
            // Any camera/scene/size change drops a showing still and aborts an in-progress /
            // pending **Still** back to the realtime view. (A Save renders offscreen at its own
            // captured view, so it keeps going.)
            if scene_dirty || pulsing {
                self.rt.still = false;
                if has_animated_paths { ui.ctx().request_repaint_after(std::time::Duration::from_millis(16)); }
                if matches!(self.rt.warm, Some(RtKind::Still)) {
                    self.rt.warm = None;
                }
                if matches!(self.rt.job, Some(RtJob::Still)) {
                    self.renderer.rt_trace_cancel();
                    self.rt.job = None;
                }
            }

            // Deferred trace start: show the "Ray tracing…/Saving…" overlay for one frame, THEN
            // do the (possibly blocking) scene gather + trace begin — so the overlay appears
            // immediately instead of only after the gather finishes. `force_raster` re-renders
            // the behind-view this frame so its glow is hidden (`glow_pulse = 0`, set above).
            let mut force_raster = false;
            if self.rt.warm.is_some() && !geometry_pending {
                if self.rt.warm_shown {
                    if self.rt.scene_dirty {
                        let dashed = self.settings.behavior.dashed_pbc_bonds;
                        self.renderer.prepare_raytrace(
                            render_state,
                            &self.scene,
                            &self.camera,
                            size_px,
                            dashed,
                        );
                        self.rt.scene_dirty = false;
                    }
                    let samples = self.camera.rt_sample_target();
                    match self.rt.warm.take().unwrap() {
                        RtKind::Still => {
                            self.renderer.rt_still_begin(render_state, &self.camera, size_px, samples);
                            self.rt.job = Some(RtJob::Still);
                        }
                        RtKind::Save { scale, path } => {
                            let [vw, vh] = self.last_size;
                            let out = [vw.max(1) * scale.max(1), vh.max(1) * scale.max(1)];
                            if self.renderer.save_begin(render_state, &self.camera, out[0], out[1], samples, &self.scene) {
                                self.rt.job = Some(RtJob::Save {
                                    out, path, reading: None,
                                    label_scale: ui.ctx().pixels_per_point() * scale as f32,
                                });
                            }
                        }
                    }
                } else {
                    self.rt.warm_shown = true;
                    force_raster = true;
                    ui.ctx().request_repaint();
                }
            }

            // Whether to paint the ray-traced still (vs the rasterized target) this frame.
            let mut paint_rt = false;
            let labels_dirty = self.renderer.label_masks.prepare(
                &self.scene, scene_dirty || paths_animating,
            );
            if raster_dirty || force_raster || labels_dirty {
                // Camera / scene / size changed (or animating, or warming a trace): realtime
                // raster. `glow_pulse` is 0 while tracing, so no glow shows behind the trace.
                let aspect = size_px[0] as f32 / size_px[1] as f32;
                let view = self.camera.view();
                let proj = self.camera.proj(aspect);
                self.renderer.render_scene(
                    render_state,
                    size_px,
                    view,
                    proj,
                    &self.camera,
                    glow_pulse,
                    &self.scene,
                );
                self.last_render_camera = Some(self.camera);
                self.last_size = size_px;
            }
            if matches!(self.rt.job, Some(RtJob::Still)) {
                // Pump the still trace a few tiles per frame (responsive + progressive). Paint
                // it once the first sample-chunk has landed; keep repainting until converged,
                // then hold the finished still.
                let done = self.renderer.rt_still_step(render_state, RT_STEP_SUBMITS);
                paint_rt = self.renderer.raytrace_samples() > 0;
                if done {
                    self.rt.job = None;
                    self.rt.still = true;
                } else {
                    ui.ctx().request_repaint();
                }
            } else if self.rt.still {
                // Holding the finished still (view unchanged): keep painting it, no re-trace.
                paint_rt = true;
            }
            self.view_dirty = false;

            // Paint the ray-traced output while it's showing, else the rasterized scene.
            let texture_id = match (paint_rt, self.renderer.rt_texture_id()) {
                (true, Some(id)) => id,
                _ => self.renderer.texture_id(),
            };
            if self.camera.background.is_transparent() {
                paint_checkerboard(ui.painter(), rect);
            }
            // The scene target holds premultiplied color, as egui expects, so it composites
            // correctly over the checkerboard.
            egui::Image::new(egui::load::SizedTexture::new(texture_id, rect.size()))
                .paint_at(ui, rect);
            let masks_pending = self.renderer.label_masks.pending();
            if self.renderer.label_masks.collect(&render_state.device) {
                ui.ctx().request_repaint();
            }
            self.paint_labels(ui, rect, scene_dirty || labels_dirty || masks_pending);

            // Draw mode: handle the active tool (atom/bond/erase) for this frame's
            // pointer events, draw the bond rubber-band, and drive the debounced
            // minimizer. Plain LMB acts as the tool; Alt+LMB orbits (handled above).
            // Edit (Draw) mode handles its active tool for this frame's pointer events:
            // Draw/Erase build/erase atoms & bonds; DihedralRotate picks a bond and
            // twists a fragment (dispatched inside `draw_input`). The camera orbit is
            // suppressed above per tool (Draw/Erase always; DihedralRotate only while a
            // handle drag is active).
            // Suspended while a pick mode is active (picking re-selects the draw scope in
            // place; see the `draw_mode` note above), so the tool doesn't fight the picker.
            if ui.is_enabled() && self.draw.is_some() && self.pick_mode == PickMode::Off && !self.center_pick {
                self.draw_input(ui, &response, rect, size_px);
            }

            // Hover-info picking. On native the hit comes from the **async GPU
            // id-buffer** (collect a finished readback, request the next); on wasm it's
            // the CPU ray-cast. **Atoms** mode → ring + info box on the hit atom;
            // **Residues** mode → the whole residue staged as a steady glow
            // (`Molecule::hover`) + a residue box. Skipped while dragging the camera.
            //
            // Drain a finished async pick first — every frame, even when not hovering —
            // so the readback frees up (else `request_pick` would stay blocked). When
            // a result lands it updates the cached `hover_pick` ids.
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(ids) = self.renderer.poll_pick(render_state) {
                if std::env::var("MOLAR_VIS_DEBUG_PICK").is_ok() {
                    // DEBUG forces a center pick; compare to the CPU ray-cast there.
                    let aspect = size_px[0] as f32 / size_px[1] as f32;
                    let (view, proj) = (self.camera.view(), self.camera.proj(aspect));
                    let c = pick::pick(&self.scene, view, proj, 0.0, 0.0).map(|h| (h.mol, h.id));
                    let g = ids.map(|(m, _, a)| (m, a));
                    if g == c {
                        log::info!("pick ok: gpu == cpu == {g:?}");
                    } else {
                        log::warn!("pick mismatch: gpu {g:?} != cpu {c:?}");
                    }
                }
                self.hover_pick = ids;
            }

            // Partner-pick mode (choosing an Interactions rep's partner): Esc cancels;
            // the finger cursor + whole-rep highlight + click-assign are handled in the
            // hover branch below. Takes precedence over the normal pick modes and works
            // regardless of the current pick mode.
            if self.rep_pick.is_some() && ui.input_mut(|i| i.key_pressed(egui::Key::Escape)) {
                self.rep_pick = None;
                self.scene.clear_hover();
                ui.ctx().request_repaint();
            }
            let picking_partner = self.rep_pick.is_some();
            if picking_partner {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            // Centre-of-rotation pick (VMD's `c`): the **C** key toggles it — not while a text
            // field has focus, and not in Draw mode, where C picks the carbon element. Esc
            // cancels. The click itself is handled in the hover branch below. Partner pick
            // takes precedence.
            if ui.is_enabled()
                && !picking_partner
                && self.draw.is_none()
                && !self.scene.molecules.is_empty()
                && !ui.ctx().egui_wants_keyboard_input()
                && ui.input(|i| i.key_pressed(egui::Key::C) && i.modifiers.is_none())
            {
                self.center_pick = !self.center_pick;
                ui.ctx().request_repaint();
            }
            if self.center_pick && ui.input_mut(|i| i.key_pressed(egui::Key::Escape)) {
                self.center_pick = false;
                ui.ctx().request_repaint();
            }
            let picking_center = self.center_pick && !picking_partner;
            if picking_center {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
            }
            let hovering = (self.pick_mode.shows_hover_info() || picking_partner || picking_center)
                && !response.dragged();
            let mut residue_hit = false;
            let mut lens_shown = false;
            if hovering {
                // Normally the cursor; the debug hook forces the viewport center so
                // the overlay can be screenshot without simulating a mouse.
                let ndc = if std::env::var("MOLAR_VIS_DEBUG_PICK").is_ok() {
                    Some((0.0, 0.0))
                } else {
                    response.hover_pos().map(|p| {
                        let n = px_to_ndc(p, rect);
                        (n.x, n.y)
                    })
                };
                if let Some((ndc_x, ndc_y)) = ndc {
                    let aspect = size_px[0] as f32 / size_px[1] as f32;
                    // GPU id-buffer pick on native (async O(1) readback, scales to huge
                    // systems); the CPU ray-cast stays the path on wasm (WebGL2 can't
                    // render/read back the integer id target).
                    #[cfg(not(target_arch = "wasm32"))]
                    let hit = {
                        // Cursor → pick-target pixel (the pick buffer is 1× = size_px).
                        let px = (((ndc_x * 0.5 + 0.5) * size_px[0] as f32) as i32)
                            .clamp(0, size_px[0] as i32 - 1) as u32;
                        let py = (((1.0 - (ndc_y * 0.5 + 0.5)) * size_px[1] as f32) as i32)
                            .clamp(0, size_px[1] as i32 - 1) as u32;
                        // Re-pick only when the cursor moved or the view changed (else a
                        // stationary hover would spin the GPU every frame).
                        let view_moved = geom_changed || cam_changed || size_changed;
                        if view_moved || self.last_pick_px != Some((px, py)) {
                            self.renderer.request_pick(render_state, &self.scene, px, py, size_px);
                            self.last_pick_px = Some((px, py));
                        }
                        if self.renderer.pick_in_flight() {
                            ui.ctx().request_repaint(); // keep polling until it lands
                        }
                        // Rebuild the PickHit from the cached ids each frame (keeps the
                        // displayed position current as coords change). Lags 1–2 frames.
                        self.hover_pick
                            .and_then(|(m, r, a)| pick::hit_for_atom(&self.scene, m, r, a))
                    };
                    #[cfg(target_arch = "wasm32")]
                    let hit = {
                        let view = self.camera.view();
                        let proj = self.camera.proj(aspect);
                        pick::pick(&self.scene, view, proj, ndc_x, ndc_y)
                    };
                    let interaction_hit = if !picking_partner && !picking_center {
                        pick::pick_interaction(
                            &self.scene, self.camera.view(), self.camera.proj(aspect),
                            glam::vec2(ndc_x, ndc_y),
                            glam::vec2(size_px[0] as f32, size_px[1] as f32),
                            hit.as_ref(),
                        )
                    } else { None };
                    if picking_partner {
                        // Choosing an Interactions rep's partner: highlight the whole
                        // rep under the cursor (its atoms glow), and assign it on click.
                        match &hit {
                            Some(h) => {
                                let atoms = rep_atom_ids(&self.scene.molecules[h.mol], h.rep);
                                residue_hit = true; // don't let the glow be cleared below
                                if self.scene.set_hover(h.mol, atoms) {
                                    ui.ctx().request_repaint();
                                }
                                if response.clicked() {
                                    self.choose_rep(h.mol, h.rep);
                                    ui.ctx().request_repaint();
                                }
                            }
                            None => {
                                // Click on empty space cancels the pick.
                                if response.clicked() {
                                    self.rep_pick = None;
                                    ui.ctx().request_repaint();
                                }
                            }
                        }
                    } else if picking_center {
                        // Ring + info box on the atom under the cursor; a click makes it
                        // the centre of rotation, a click on empty space cancels.
                        if let Some(hit) = &hit {
                            draw_pick_overlay(ui, rect, &self.camera, aspect, &self.scene, hit);
                        }
                        if response.clicked() {
                            if let Some(hit) = &hit {
                                self.set_rotation_center(hit.display);
                            }
                            self.center_pick = false;
                            ui.ctx().request_repaint();
                        }
                    } else if let Some(hit) = interaction_hit {
                        draw_interaction_overlay(ui, rect, &self.camera, aspect, &self.scene, &hit);
                    } else if let Some(hit) = hit {
                        // Click selects the hovered atom/residue: merge it into the
                        // active (pending) selection (Shift = add, Ctrl/⌘ = subtract,
                        // plain = replace), expanded per the scope mode. A plain LMB
                        // *drag* still orbits (handled above), so only a real click here.
                        if self.pick_mode == PickMode::Click && response.clicked() {
                            let m = ui.input(|i| i.modifiers);
                            let op = if m.shift {
                                LassoOp::Add
                            } else if m.command {
                                LassoOp::Subtract
                            } else {
                                LassoOp::Replace
                            };
                            if op == LassoOp::Replace {
                                for mol in &mut self.scene.molecules {
                                    if mol.pending.take().is_some() {
                                        mol.glow_dirty = true;
                                    }
                                }
                            }
                            let mode = self.effective_selection_mode();
                            let hits = {
                                let mol = &self.scene.molecules[hit.mol];
                                pick::expand_selection(&mol.data, &mol.bonds, &[hit.id], mode)
                            };
                            self.scene.merge_into_pending(hit.mol, hits, op);
                            self.view_dirty = true;
                            ui.ctx().request_repaint();
                        }
                        if self.effective_selection_mode() == SelectionMode::Residues {
                            // Expand the hit to its whole residue → steady glow.
                            let atoms = {
                                let mol = &self.scene.molecules[hit.mol];
                                pick::expand_selection(
                                    &mol.data,
                                    &mol.bonds,
                                    &[hit.id],
                                    SelectionMode::Residues,
                                )
                            };
                            draw_residue_info_overlay(ui, rect, &self.scene, &hit, atoms.len());
                            if self.scene.set_hover(hit.mol, atoms) {
                                ui.ctx().request_repaint();
                            }
                            residue_hit = true;
                        } else {
                            // Atoms mode: egui ring + atom info box.
                            draw_pick_overlay(ui, rect, &self.camera, aspect, &self.scene, &hit);
                        }
                    }
                    // Hover detail lens: **independent of any atom hit** — wherever the
                    // cursor view-line passes near a Cartoon/Surface molecule's atoms
                    // (including *between* atoms / in ribbon gaps, which is the whole
                    // point: hint where the atoms are), reveal a faded ball-and-stick of
                    // those atoms. Rebuilt as the cursor moves (grid query is cheap).
                    // Off by default (`hover_detail_lens` behavior setting); when off,
                    // `lens_shown` stays false and any stale lens is cleared below.
                    if !picking_partner && !picking_center && self.settings.behavior.hover_detail_lens {
                        let moved = self.last_lens_ndc.is_none_or(|(lx, ly)| {
                            (lx - ndc_x).abs() > 0.004 || (ly - ndc_y).abs() > 0.004
                        });
                        if moved {
                            const R: f32 = 0.35; // lens radius (nm)
                            let view = self.camera.view();
                            let proj = self.camera.proj(aspect);
                            let (o, d) = pick::cursor_ray(view, proj, ndc_x, ndc_y);
                            let t_max = 2.0 * (self.camera.distance + self.camera.scene_radius);
                            // The Cartoon/Surface molecule with the most atoms in the
                            // view-line tube (one lens at a time).
                            let mut best: Option<(usize, Vec<usize>)> = None;
                            for mi in 0..self.scene.molecules.len() {
                                let mol = &mut self.scene.molecules[mi];
                                let wants = mol.visible
                                    && mol.reps.iter().any(|r| {
                                        r.visible
                                            && matches!(r.kind, RepKind::Cartoon | RepKind::Surface)
                                    });
                                if !wants {
                                    continue;
                                }
                                if mol.hover_grid.is_none() {
                                    // The grid holds the lens **seed** atoms — which
                                    // residues the view line passes near: the atoms the
                                    // visible Cartoon / Surface meshes are drawn from
                                    // (`MeshCache::atoms` — the ribbon's trace atoms, the
                                    // surface's nearest atoms), so never deep-buried ones.
                                    // The query then keeps the near, camera-facing seeds
                                    // and expands them to whole residues.
                                    let grid = {
                                        let st = mol.render_state();
                                        let mut seeds: Vec<u32> = mol
                                            .reps
                                            .iter()
                                            .filter(|r| r.visible && r.kind.draws_mesh())
                                            .filter_map(|r| r.mesh_cache.as_ref())
                                            .flat_map(|c| c.atoms.iter().copied())
                                            .collect();
                                        seeds.sort_unstable();
                                        seeds.dedup();
                                        let pts = seeds.into_iter().filter_map(|a| {
                                            let p = st.coords.get(a as usize)?;
                                            Some((a, glam::Vec3::new(p.x, p.y, p.z)))
                                        });
                                        crate::spatial::AtomGrid::build(
                                            pts,
                                            mol.bbox_min,
                                            mol.bbox_max,
                                            R,
                                        )
                                    };
                                    mol.hover_grid = Some(grid);
                                }
                                // Show the **front-facing residues** under the view line
                                // (both Cartoon and Surface). The grid seeds mark which
                                // residues the line passes near — the mesh source atoms; keep only
                                // the seeds on the near (camera-facing) half along the ray
                                // (so the far side no longer bleeds through the
                                // cleared-depth overlay), then expand each to its whole
                                // residue so complete residues poke through.
                                let grid = mol.hover_grid.as_ref().unwrap();
                                let cand = grid.atoms_near_ray_t(o, d, R, 0.0, t_max);
                                let atoms: Vec<usize> = if cand.is_empty() {
                                    Vec::new()
                                } else {
                                    let (mut t_near, mut t_far) = (f32::INFINITY, f32::NEG_INFINITY);
                                    for &(_, t) in &cand {
                                        t_near = t_near.min(t);
                                        t_far = t_far.max(t);
                                    }
                                    let mid = 0.5 * (t_near + t_far);
                                    let seeds: Vec<usize> = cand
                                        .iter()
                                        .filter(|&&(_, t)| t <= mid)
                                        .map(|&(id, _)| id as usize)
                                        .collect();
                                    pick::expand_selection(
                                        &mol.data,
                                        &mol.bonds,
                                        &seeds,
                                        SelectionMode::Residues,
                                    )
                                };
                                if !atoms.is_empty()
                                    && best.as_ref().is_none_or(|(_, a)| atoms.len() > a.len())
                                {
                                    best = Some((mi, atoms));
                                }
                            }
                            if let Some((mi, atoms)) = best {
                                // The lens now shows whole residues (≈0.8 nm) for both
                                // Cartoon and Surface, so widen the perpendicular fade past
                                // the R-tube selection radius or residue side chains would
                                // fade out.
                                self.scene.set_hover_detail(mi, atoms, o, d, R * 1.8);
                                lens_shown = true;
                            }
                            self.last_lens_ndc = Some((ndc_x, ndc_y));
                            ui.ctx().request_repaint();
                        } else {
                            // Cursor barely moved: keep the current lens (if any).
                            lens_shown =
                                self.scene.molecules.iter().any(|m| m.hover_detail.is_some());
                        }
                    }
                } else {
                    // Cursor left the viewport → drop the cached GPU hit.
                    #[cfg(not(target_arch = "wasm32"))]
                    {
                        self.hover_pick = None;
                        self.last_pick_px = None;
                    }
                }
            } else {
                // Not in hover mode (or dragging) → drop the cached GPU hit.
                #[cfg(not(target_arch = "wasm32"))]
                {
                    self.hover_pick = None;
                    self.last_pick_px = None;
                }
            }
            // Drop any stale hover highlight (left a residue, no hit, or not hovering).
            if !residue_hit && self.scene.clear_hover() {
                ui.ctx().request_repaint();
            }
            // Drop the detail lens when the view-line isn't near a Cartoon/Surface
            // molecule's atoms (or not hovering).
            if !lens_shown && self.clear_hover_detail() {
                ui.ctx().request_repaint();
            }

            // The active (pending) selection is highlighted by a GPU glow pass
            // (`render_scene` pass 4), so there's nothing to draw here.

            // Lasso selection: draw the in-progress polygon, and on release stage
            // the enclosed (style-eligible) atoms as the active selection.
            if lasso_mode && self.lasso_path.len() >= 2 {
                let painter = ui.painter_at(rect);
                let col = crate::theme::glow_color(ui.ctx(), &self.camera.background);
                painter.add(egui::Shape::line(
                    self.lasso_path.clone(),
                    egui::Stroke::new(1.5_f32, col),
                ));
                // Faint segment closing the loop back to the start.
                if let (Some(&first), Some(&last)) =
                    (self.lasso_path.first(), self.lasso_path.last())
                {
                    painter.line_segment(
                        [last, first],
                        egui::Stroke::new(
                            1.0_f32,
                            crate::theme::glow_color_alpha(ui.ctx(), &self.camera.background, 110),
                        ),
                    );
                }
            }
            if lasso_mode
                && !self.lasso_path.is_empty()
                && response.drag_stopped_by(egui::PointerButton::Primary)
            {
                // The modifier held at release picks the set operation: Shift adds to
                // the active selection, Ctrl (⌘ on mac) subtracts, plain replaces.
                let m = ui.input(|i| i.modifiers);
                let op = if m.shift {
                    LassoOp::Add
                } else if m.command {
                    LassoOp::Subtract
                } else {
                    LassoOp::Replace
                };
                self.finish_lasso(rect, size_px, op);
            }

            // VMD-style orientation axes gizmo in the chosen corner (a gizmo painted
            // onto the 3D image; its on/off + corner live in the top view toolbar).
            if self.camera.axes_on {
                draw_axes_overlay(ui, rect, &self.camera, self.camera.axes_corner);
            }

            // Selection-modifier hint, floating over the 3D image (top-center) while a
            // modifier is held in Click/Lasso mode — an overlay, not a toolbar row, so
            // it never resizes the viewport. Matches `finish_lasso`'s `LassoOp` + the
            // click-to-select path.
            if matches!(self.pick_mode, PickMode::Click | PickMode::Lasso) {
                let m = ui.input(|i| i.modifiers);
                let hint = if m.alt && self.pick_mode == PickMode::Lasso {
                    Some((icon::ARROWS_CLOCKWISE, "rotate view", egui::Color32::from_rgb(150, 190, 230)))
                } else if m.shift {
                    Some((icon::PLUS_CIRCLE, "add to selection", egui::Color32::from_rgb(120, 220, 120)))
                } else if m.command {
                    Some((icon::MINUS_CIRCLE, "subtract from selection", egui::Color32::from_rgb(230, 140, 140)))
                } else {
                    None
                };
                if let Some((glyph, text, color)) = hint {
                    draw_modifier_hint_overlay(ui, rect, glyph, text, color);
                }
            }

            // Progress hint while a trace is requested (warming) or running (the R-key still or
            // a Save image), so the user sees it's working — shown from the very first frame.
            let rt_hint = match (&self.rt.warm, &self.rt.job) {
                (Some(RtKind::Still), _) | (_, Some(RtJob::Still)) => Some("Ray tracing…"),
                (Some(RtKind::Save { .. }), _) | (_, Some(RtJob::Save { .. })) => Some("Saving…"),
                _ => None,
            };
            if let Some(text) = rt_hint {
                draw_modifier_hint_overlay(
                    ui,
                    rect,
                    icon::CUBE_TRANSPARENT,
                    text,
                    egui::Color32::from_rgb(150, 190, 230),
                );
            }
        });
    }

    /// The selection mode in effect for the current pick mode. `Bound H` is
    /// meaningless for single-atom hover picking, so it falls back to `Atoms` there
    /// (and the toolbar hides it); it stays available for the lasso.
    pub(super) fn effective_selection_mode(&self) -> SelectionMode {
        if self.pick_mode.shows_hover_info() && self.selection_mode == SelectionMode::BoundH {
            SelectionMode::Atoms
        } else {
            self.selection_mode
        }
    }

    /// Deliver the rep `(mi, rep)` the user just clicked to whatever asked for it — the
    /// Interactions partner, or a side of the alignment dialog (see [`RepPick`]).
    ///
    /// The one entry point for both click paths (the 3-D view here, a rep row in
    /// `draw_reps_for`), so neither has to know what the pick is for.
    pub(super) fn choose_rep(&mut self, mi: usize, rep: usize) {
        match self.rep_pick {
            Some(RepPick::Partner(..)) => self.assign_partner(mi, rep),
            Some(RepPick::Align(side)) => self.align_take_rep(side, mi, rep),
            None => {}
        }
    }

    /// Assign the rep `(chosen_mi, chosen_rep)` as the partner of the Interactions rep
    /// being configured (held in `self.rep_pick`), then leave pick mode and record one undo
    /// checkpoint. A pick resolving to the Interactions rep itself is ignored (pick mode
    /// stays active so the user can choose a different rep).
    fn assign_partner(&mut self, chosen_mi: usize, chosen_rep: usize) {
        let Some(RepPick::Partner(target_id, target_rep)) = self.rep_pick else {
            return;
        };
        let Some(target_mi) = self.scene.mol_index(target_id) else {
            self.rep_pick = None; // the Interactions rep's molecule is gone
            return;
        };
        if target_mi == chosen_mi && target_rep == chosen_rep {
            return; // a rep can't be its own partner
        }
        let chosen_src = self.scene.molecules[chosen_mi].source.clone();
        if let Some(rep) = self.scene.molecules[target_mi].reps.get_mut(target_rep) {
            rep.partner = Some((chosen_src, chosen_rep));
            rep.geom_dirty = true;
            self.scene.show_interaction_pocket(target_mi, target_rep, chosen_mi, &self.rep_defaults);
        }
        self.rep_pick = None;
        self.scene.clear_hover();
        self.record_doc_checkpoint();
        self.view_dirty = true;
    }

    /// Clear every molecule's hover detail lens. Returns whether anything changed.
    pub(super) fn clear_hover_detail(&mut self) -> bool {
        let mut changed = false;
        for mol in &mut self.scene.molecules {
            if mol.hover_detail.take().is_some() {
                mol.hover_detail_dirty = true;
                changed = true;
            }
        }
        self.last_lens_ndc = None;
        changed
    }

    /// Finish a lasso gesture: convert the screen-space path to a clip-space
    /// polygon, collect the enclosed atoms (per `pick::lasso_select`, honoring the
    /// per-rep style logic), and combine them with each molecule's **active (pending)
    /// selection** per `op` — a glowing highlight with a minimal accept/discard UI,
    /// not yet a real representation. Staging is not undoable; accepting it (→ a
    /// Ball-and-Stick rep) is.
    pub(super) fn finish_lasso(&mut self, rect: egui::Rect, size_px: [u32; 2], op: LassoOp) {
        let path = std::mem::take(&mut self.lasso_path);
        if path.len() < 3 {
            return;
        }
        // Screen px → clip-space NDC (y up), matching `pick`'s convention.
        let polygon: Vec<glam::Vec2> = path
            .iter()
            .map(|&p| px_to_ndc(p, rect))
            .collect();
        let aspect = size_px[0] as f32 / size_px[1] as f32;
        let view = self.camera.view();
        let proj = self.camera.proj(aspect);
        let results = pick::lasso_select(&self.scene, view, proj, &polygon);

        // Replace clears the previous active selection everywhere first; Add/Subtract
        // merge into the existing per-molecule pending set.
        if op == LassoOp::Replace {
            for mol in &mut self.scene.molecules {
                if mol.pending.take().is_some() {
                    mol.glow_dirty = true;
                }
            }
        }
        let mode = self.selection_mode;
        for res in results {
            // Expand this gesture's raw hits per the selection mode (exact atoms /
            // whole residues / heavy + bonded H), then merge into the pending set.
            let hits = {
                let mol = &self.scene.molecules[res.mol];
                pick::expand_selection(&mol.data, &mol.bonds, &res.atoms, mode)
            };
            self.scene.merge_into_pending(res.mol, hits, op);
        }
        self.view_dirty = true;
    }

}

/// Hover + active-selection state. These read and write nothing but the scene, so they
/// live on [`Scene`] rather than `App` — which is what lets `draw_viewport` call them
/// without holding `&mut self` across a scene borrow.
impl Scene {
    /// Set molecule `mi`'s steady hover highlight to `atoms`, clearing every other
    /// molecule's. Returns whether anything changed (so the caller can request a
    /// repaint to rebuild the glow).
    pub(super) fn set_hover(&mut self, mi: usize, atoms: Vec<usize>) -> bool {
        let mut changed = false;
        for (i, mol) in self.molecules.iter_mut().enumerate() {
            if i != mi && mol.hover.take().is_some() {
                mol.hover_dirty = true;
                changed = true;
            }
        }
        if let Some(mol) = self.molecules.get_mut(mi) {
            if mol.hover.as_deref() != Some(atoms.as_slice()) {
                mol.hover = Some(atoms);
                mol.hover_dirty = true;
                changed = true;
            }
        }
        changed
    }

    /// Clear every molecule's hover highlight. Returns whether anything changed.
    pub(super) fn clear_hover(&mut self) -> bool {
        let mut changed = false;
        for mol in &mut self.molecules {
            if mol.hover.take().is_some() {
                mol.hover_dirty = true;
                changed = true;
            }
        }
        changed
    }

    /// Stage molecule `mi`'s hover detail lens (always rebuilt — the fade tracks the
    /// ray, so any cursor move changes it). Clears the lens on other molecules.
    pub(super) fn set_hover_detail(
        &mut self,
        mi: usize,
        atoms: Vec<usize>,
        ray_o: glam::Vec3,
        ray_d: glam::Vec3,
        radius: f32,
    ) {
        for (i, mol) in self.molecules.iter_mut().enumerate() {
            if i != mi && mol.hover_detail.take().is_some() {
                mol.hover_detail_dirty = true;
            }
        }
        if let Some(mol) = self.molecules.get_mut(mi) {
            mol.hover_detail = Some(crate::scene::HoverDetail { atoms, ray_o, ray_d, radius });
            mol.hover_detail_dirty = true;
        }
    }

    /// Combine `hits` into molecule `mi`'s **active (pending) selection** per `op`
    /// (Replace/Add union the atoms in, Subtract removes them) and flag its glow.
    /// Shared by the lasso and click-to-select paths; clearing *other* molecules'
    /// pending sets for a `Replace` is the caller's job.
    pub(super) fn merge_into_pending(&mut self, mi: usize, hits: Vec<usize>, op: LassoOp) {
        let mol = &mut self.molecules[mi];
        // A *new* capture unfolds the tree to its stub and scrolls it into view; merging into
        // one that already exists (Shift-clicking more atoms) doesn't, or the panel would snap
        // back every click — and if the user has since folded that branch away, that was their
        // call. See [`Scene::reveal_pending`].
        let is_new = mol.pending.is_none();
        let mut set: std::collections::BTreeSet<usize> = mol
            .pending
            .as_ref()
            .map(|p| p.atoms.iter().copied().collect())
            .unwrap_or_default();
        match op {
            LassoOp::Replace | LassoOp::Add => set.extend(hits),
            LassoOp::Subtract => {
                for a in &hits {
                    set.remove(a);
                }
            }
        }
        let atoms: Vec<usize> = set.into_iter().collect();
        let created = match pick::index_selection_string(&atoms) {
            Some(sel_text) => {
                mol.pending = Some(scene::PendingSelection { sel_text, atoms });
                is_new
            }
            // Empty result (e.g. subtracted everything) → no active selection.
            None => {
                mol.pending = None;
                false
            }
        };
        mol.glow_dirty = true;
        if created {
            self.reveal_pending(mi);
        }
    }
}

/// All atom indices of a rep's evaluated selection (at the displayed frame) — used to
/// glow the *whole* rep while choosing it as an interaction partner. Empty if the rep
/// or its selection is missing.
pub(super) fn rep_atom_ids(mol: &scene::Molecule, rep_idx: usize) -> Vec<usize> {
    let Some(sel) = mol.reps.get(rep_idx).and_then(|r| r.sel.as_ref()) else {
        return Vec::new();
    };
    let bound = mol.data.bind_with_state(sel, mol.render_state());
    bound.iter_particle().map(|p| p.id).collect()
}

impl App {
    /// Switch the viewport background when the UI theme changes: **white** under a light
    /// theme, near-black under a dark one.
    ///
    /// A near-black viewport inside light-grey panels reads as a hole in the window, so the
    /// two should agree. Runs every frame because `ThemeMode::System` can flip underneath us
    /// when the desktop does, not only when the settings dialog is used.
    ///
    /// Only ever replaces one of the two presets ([`Background::is_theme_default`]): once a
    /// background has been picked in the view settings — or restored from a session — it is
    /// the user's, and a theme change must not overwrite it.
    pub(super) fn follow_theme_background(&mut self, ctx: &egui::Context) {
        let theme = ctx.theme();
        if self.themed_bg == Some(theme) {
            return;
        }
        let dark = theme == egui::Theme::Dark;
        if self.camera.background.is_theme_default() {
            // `Camera` derives `PartialEq`, so this re-renders through the normal
            // camera-changed path with no extra dirty flag.
            self.camera.background = crate::camera::Background::for_theme(dark);
        }
        self.themed_bg = Some(theme);
    }
}

/// The backdrop for a transparent background: a grey checkerboard (the usual image-editor
/// cue for "no pixels here"), painted under the scene texture. Mid greys read on both themes.
fn paint_checkerboard(painter: &egui::Painter, rect: egui::Rect) {
    const CELL: f32 = 12.0;
    let painter = painter.with_clip_rect(rect);
    painter.rect_filled(rect, 0.0, egui::Color32::from_gray(150));
    let dark = egui::Color32::from_gray(110);
    let (cols, rows) = ((rect.width() / CELL).ceil() as i32, (rect.height() / CELL).ceil() as i32);
    for j in 0..rows {
        for i in (j & 1..cols).step_by(2) {
            let min = rect.min + egui::vec2(i as f32 * CELL, j as f32 * CELL);
            painter.rect_filled(egui::Rect::from_min_size(min, egui::Vec2::splat(CELL)), 0.0, dark);
        }
    }
}
