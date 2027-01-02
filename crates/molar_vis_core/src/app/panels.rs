//! Left panel, menu bar, molecule list, top view toolbar, view-settings window.
use super::*;
use super::widgets::*;
use super::rep_panel::*;
#[cfg(target_arch = "wasm32")]
use super::loaders::pick_file;

/// The one thing a group entry asked for this frame.
///
/// One `Option<GroupAction>` in place of the eight `bool`s and three `Option`s this used to
/// be — the same reasoning as [`RepAction`](super::rep_panel::RepAction): several of these
/// mutate lists by index, and only one can happen per pointer per frame, so a single slot says
/// that rather than leaving it as an unenforced convention.
pub(super) enum GroupAction {
    /// Fold/unfold the group (shared reps + the "Molecules" sub-expander).
    ToggleExpand,
    /// Edit the currently shown molecule.
    Edit,
    /// Fold/unfold the nested member list.
    ToggleMembers,
    /// Show/hide the whole group.
    ToggleEye,
    /// Append a shared rep to the shown member's shared prefix.
    AddSharedRep,
    /// Frame the shown member, using the magnifier's unobstructed-view setting.
    Focus,
    /// Write every member to one multi-record file. Native only (see
    /// [`RepAction::SaveSelection`](super::rep_panel::RepAction::SaveSelection)).
    #[cfg(not(target_arch = "wasm32"))]
    Save,
    /// Show member `n`, optionally re-centering the camera (cycle bar or member name).
    ShowMember(usize),
    /// Append an own rep to member `mid`.
    AddMemberRep(MolId),
    LoadMesh(MolId),
    /// Delete the whole group — escalated (see [`GroupOutcome::escalate`]).
    DeleteGroup(GroupId),
    /// Delete one member — escalated.
    DeleteMember(MolId),
}

/// What drawing one group entry produced: an additive flag plus an exclusive action, the
/// convention shared with [`RepParamsOutcome`](super::rep_panel::RepParamsOutcome).
pub(super) struct GroupOutcome {
    /// The view needs re-rendering. Additive — many widgets in one frame can set it.
    pub(super) view_dirty: bool,
    /// A deletion the entry **cannot** apply itself, because removing a molecule shifts the
    /// entry indices its caller is iterating over. Everything else the entry applies in place,
    /// so this is `None` for all of it. Replaces the codebase's only `&mut Option<T>`
    /// out-param pair, which hid exactly this constraint.
    pub(super) escalate: Option<GroupEscalation>,
}

/// A deletion deferred to `draw_molecule_list`, which owns the entry ordering.
pub(super) enum GroupEscalation {
    Group(GroupId),
    Member(MolId),
}

impl App {
    pub(super) fn draw_left_panel(&mut self, ui: &mut egui::Ui) -> bool {
        if self.side_panel_collapsed {
            return false;
        }
        let mut view_dirty = false;
        let panel = egui::Panel::left("controls_panel")
            .resizable(true)
            .default_size(300.0)
            .size_range(egui::Rangef::new(220.0, 640.0))
            .show_inside(ui, |ui| {
                ui.add_space(8.0);

                self.draw_menu_bar(ui);
                ui.add_space(6.0);

                // FPS pinned to the panel bottom; the molecule/group list scrolls in
                // the space above it.
                egui::Panel::bottom("controls_fps").show_separator_line(false).show_inside(ui, |ui| {
                    ui.add_space(4.0);
                    let dt = ui.ctx().input(|i| i.stable_dt);
                    let fps = if dt > 0.0 { 1.0 / dt } else { 0.0 };
                    ui.weak(format!("{fps:.0} fps  ({:.1} ms/frame)", dt * 1000.0));
                });

                // The WHOLE list (molecules + groups + their reps) scrolls when it's
                // taller than the panel. Reserve the scrollbar (non-floating) so it
                // sits at the panel edge and never overlaps the right-aligned row
                // buttons/menus. Molecules are listed directly (no section headers).
                ui.style_mut().spacing.scroll.floating = false;
                // A row asked to be scrolled into view (see [`Reveal`]) gets exactly this one
                // pass to be drawn — the row itself calls `scroll_to_rect`. Anything still
                // standing afterwards named a row that no longer exists (its rep or molecule
                // was deleted meanwhile), so it is dropped rather than left to fire later;
                // a request raised *during* the pass (accepting a selection) differs from this
                // snapshot and so survives to be honoured on the next one.
                let offered = self.scene.reveal;
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        view_dirty |= self.draw_molecule_list(ui);
                    });
                if self.scene.reveal == offered {
                    self.scene.reveal = None;
                }
            });
        // egui gives the panel's drag handle its own accessibility node.
        let resize = egui::Id::new("controls_panel").with("__resize");
        ui.ctx().accesskit_node_builder(resize, |node| {
            node.set_role(egui::accesskit::Role::Splitter);
            node.set_label("Side panel width");
            node.set_numeric_value(panel.response.rect.width().into());
            node.set_author_id("input");
        });
        view_dirty
    }

    /// Suspend a drawing gesture while picking, then apply the picked scope on return.
    pub(super) fn on_pick_mode_changed(&mut self) {
        if self.pick_mode == PickMode::Off {
            self.confirm_draw_reselect();
        } else if let Some(d) = self.draw.as_mut() {
            d.drag = draw::DrawDrag::Idle;
            d.dihedral.drag = None;
        }
    }

    pub(super) fn set_view_popup(&mut self, open: bool) {
        if open {
            self.open_settings(SettingsPage::View);
            if let Some(d) = &mut self.settings_dialog { d.popup = true; }
        } else if self.settings_dialog.as_ref().is_some_and(|d| d.popup) {
            self.settings_dialog = None;
        }
    }

    /// Top toolbar over the viewport (a real panel *above* the 3D image, not a
    /// floating overlay on it): **view** controls (projection · depth-cue popup ·
    /// orientation-axes dropdown) and **selection** controls (pick mode · selection
    /// mode), grouped by a separator. The lasso/click modifier hint (add / subtract /
    /// rotate) appears on its own line **below** the controls while a modifier is held.
    /// All buttons are the shared `overlay_button` (uniform height, framed,
    /// ink-centered glyph); dropdowns/popups hang off `egui::Popup::menu`.
    pub(super) fn draw_view_toolbar(&mut self, ui: &mut egui::Ui) {
        if !self.selection_toolbar_visible { return; }
        egui::Panel::top("view_toolbar")
            .show_separator_line(false)
            .frame(
                egui::Frame::default()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(egui::Margin::symmetric(6, 4)),
            )
            .show_inside(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);

                    if self.side_panel_collapsed {
                        let panel = overlay_button(ui, icon::CARET_DOUBLE_RIGHT, false).on_hover_text("Restore side panel");
                        control_info(&panel, "Restore side panel", Some("hidden"), Some("panel"));
                        if panel.clicked() {
                            self.side_panel_collapsed = false;
                            ui.ctx().request_repaint();
                        }
                    }

                    // — Selection controls (left) —
                    // Pick/selection-mode dropdown (label + caret). Off by default.
                    toolbar_label(ui, "Selection mode");
                    let pick_label = format!("{}  {}", self.pick_mode.label(), icon::CARET_DOWN);
                    let resp =
                        overlay_button(ui, &pick_label, false).on_hover_text("Selection mode");
                    control_info(&resp, "Selection mode", Some(self.pick_mode.label()), Some("pick"));
                    let mut pick_changed = false;
                    egui::Popup::menu(&resp).show(|ui| {
                        for m in [PickMode::Off, PickMode::Info, PickMode::Click, PickMode::Lasso] {
                            if ui.selectable_value(&mut self.pick_mode, m, m.label()).clicked() {
                                pick_changed = true;
                            }
                        }
                    });
                    if pick_changed { self.on_pick_mode_changed(); }
                    // Scope dropdown (how a hit expands: Atoms / Residues / Bound H).
                    // Only relevant when picking is on, so hidden while pick mode is Off.
                    // `Bound H` is meaningless for single-atom click picking, so hidden in
                    // Info/Click modes (and a stale value snaps back to Atoms).
                    if self.pick_mode != PickMode::Off {
                        let single = self.pick_mode.shows_hover_info();
                        if single && self.selection_mode == SelectionMode::BoundH {
                            self.selection_mode = SelectionMode::Atoms;
                        }
                        let modes: &[SelectionMode] = if single {
                            &[SelectionMode::Atoms, SelectionMode::Residues]
                        } else {
                            &[SelectionMode::Atoms, SelectionMode::Residues, SelectionMode::BoundH]
                        };
                        toolbar_label(ui, "Scope");
                        let sel_label =
                            format!("{}  {}", self.selection_mode.label(), icon::CARET_DOWN);
                        let resp = overlay_button(ui, &sel_label, false).on_hover_text(
                            "Scope — how a hit expands:\n\
                             Atoms (exact) · Residues (whole) · Bound H (heavy + bonded H, lasso only)",
                        );
                        control_info(&resp, "Scope", Some(self.selection_mode.label()), Some("pick"));
                        egui::Popup::menu(&resp).show(|ui| {
                            for &m in modes {
                                ui.selectable_value(&mut self.selection_mode, m, m.label());
                            }
                        });
                    }

                    // — Centre of rotation (VMD's `c`) — arms a one-shot pick: the next
                    // click on an atom makes it the rotation centre. Also the **C** key.
                    ui.separator();
                    let resp = overlay_button(ui, icon::GPS_FIX, self.center_pick)
                        .on_hover_text(
                            "Pick the rotation centre (C): click an atom to rotate about it.\n\
                             Esc or a click on empty space cancels. Reset view restores the default.",
                        );
                    control_info(&resp, "Pick rotation centre", Some(if self.center_pick { "on" } else { "off" }), Some("center_pick"));
                    if resp.clicked() {
                        self.center_pick = !self.center_pick;
                    }

                    // (Draw-mode toggle — which now hosts the Draw/Erase/DihedralRotate
                    // tools — lives in the left-panel Molecule menu.)
                    // (The selection modifier hint (add / subtract / rotate) is drawn
                    // as a floating overlay *on the 3D viewport* — `modifier_hint` /
                    // `draw_modifier_hint_overlay` in `draw_viewport` — so it never
                    // resizes the view.)

                    // Keep the popup button's identity when the scope dropdown appears.
                    let layout = egui::UiBuilder::new().id(egui::Id::new("view_settings_button"))
                        .layout(egui::Layout::right_to_left(egui::Align::Center));
                    ui.scope_builder(layout, |ui| {
                        let active = self.settings_dialog.as_ref().is_some_and(|d| d.popup);
                        let button = overlay_button(ui, icon::LIST, active)
                            .on_hover_text("View settings (camera, lighting, scene)");
                        control_info(&button, "View settings", Some(if active { "open" } else { "closed" }), Some("view_popup"));
                        if button.clicked() { self.set_view_popup(!active); }
                        if let Some(d) = &mut self.settings_dialog {
                            if d.popup { d.anchor = button.rect; }
                        }
                    });
                });
            });
    }

    /// The left-panel **menu bar** — three drop-down menus that hold every global
    /// action (the old inline toolbar of buttons is gone):
    /// - **Molecule**: *Draw* (toggle the interactive sketch mode) · *Load…* (open a
    ///   structure file as a new molecule).
    /// - **Session** (native only — wasm has no filesystem to reload sources from):
    ///   *New* / *Save…* / *Load…* the whole visualization state.
    /// - **Edit**: *Undo* / *Redo* (single step, labelled with the next action; the
    ///   `▼`-dropdown cumulative undo is gone — Ctrl+Z/Ctrl+Shift+Z still repeat) ·
    ///   *Settings…*.
    pub(super) fn draw_menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            // Each top-level menu's button response is collected so we can switch the
            // open menu on **hover** (desktop menu-bar behavior): egui only opens a
            // bar menu on click, so once one is open we forward a hover over a sibling
            // button to `Popup::open_id` (which closes the others — at most one popup
            // is open per viewport). See the hover-switch block at the end.
            let mut menu_buttons: Vec<egui::Response> = Vec::new();

            // — Molecule —
            menu_buttons.push(ui.menu_button("Molecule", |ui| {
                let drawing = self.draw.is_some();
                if ui
                    .selectable_label(drawing, format!("{}  Draw", icon::PENCIL_SIMPLE))
                    .on_hover_text("Draw mode — sketch atoms and bonds by hand")
                    .clicked()
                {
                    self.toggle_draw();
                    ui.close();
                }
                if ui
                    .button(format!("{}  Load…", icon::FOLDER_OPEN))
                    .on_hover_text("Open a structure file as a new molecule")
                    .clicked()
                {
                    self.open_structure(ui.ctx());
                    ui.close();
                }
                // Docking results read several files from disk, so native-only.
                #[cfg(not(target_arch = "wasm32"))]
                if ui
                    .button(format!("{}  Load docking data…", icon::FOLDER_OPEN))
                    .on_hover_text(
                        "Open a receptor + the ligand poses docked into it, linked by an \
                         Interactions representation",
                    )
                    .clicked()
                {
                    self.docking_dialog =
                        Some(ModalState::new(super::docking_dialog::DockingDialog::new()));
                    ui.close();
                }
            }).response);

            // — Session — New starts an empty scene (pure in-memory, so available
            // everywhere); Save/Load persist the whole visualization state but reload
            // molecules from disk, so they're native-only.
            menu_buttons.push(ui.menu_button("Session", |ui| {
                if ui
                    .button(format!("{}  New", icon::FILE))
                    .on_hover_text("Clear all molecules and start an empty scene")
                    .clicked()
                {
                    self.new_session();
                    ui.close();
                }
                #[cfg(not(target_arch = "wasm32"))]
                {
                    if ui
                        .button(format!("{}  Save…", icon::FLOPPY_DISK))
                        .on_hover_text("Save the visualization state (molecules, representations, camera)")
                        .clicked()
                    {
                        self.save_session();
                        ui.close();
                    }
                    if ui
                        .button(format!("{}  Load…", icon::ARCHIVE_BOX))
                        .on_hover_text("Load a saved visualization state, replacing the current scene")
                        .clicked()
                    {
                        self.load_session();
                        ui.close();
                    }
                }
            }).response);

            // — Render — output the current view to an image file (native: save dialog;
            // wasm: a browser download). **Image…** opens a dialog to pick the output size +
            // format, then saves (ray-traced on a compute device — see `render/raytrace.rs`).
            menu_buttons.push(ui.menu_button("Render", |ui| {
                if ui.button("Reset clipping").on_hover_text("Fit the visible scene without changing its orientation").clicked() {
                    self.reset_clipping();
                    ui.close();
                }

                if ui.button(format!("{}  Image…", icon::IMAGE)).clicked() {
                    self.rt.image_dialog = Some(ModalState::new(ImageDialog { scale: 1 }));
                    ui.close();
                }
                #[cfg(not(target_arch = "wasm32"))]
                if ui.button(format!("{}  Movie…", icon::FILM_STRIP)).clicked() {
                    self.movie_dialog = Some(ModalState::new(super::movie::MovieDialog::new(&self.scene)));
                    ui.close();
                }
            }).response);

            // — Edit —
            menu_buttons.push(ui.menu_button("Edit", |ui| {
                // In Draw mode the editor's local steps are what Ctrl+Z walks, so the
                // menu shows those; the global timeline gets the accepted edit at Finish.
                let drawing = self.draw.is_some();
                let labels = |redo: bool| -> Vec<String> {
                    if drawing {
                        self.local_labels(redo)
                    } else if redo {
                        (0..self.history.redo_len()).map(|d| self.history.redo_label(d).to_owned()).collect()
                    } else {
                        (0..self.history.undo_len()).map(|d| self.history.undo_label(d).to_owned()).collect()
                    }
                };
                let (undo_labels, redo_labels) = (labels(false), labels(true));
                let (undo_name, redo_name) = if drawing { ("Undo (editor)", "Redo (editor)") } else { ("Undo", "Redo") };
                if history_menu_item(ui, !undo_labels.is_empty(), icon::ARROW_COUNTER_CLOCKWISE, undo_name, "Ctrl+Z",
                    undo_labels.first().map(String::as_str)).clicked() {
                    self.pending_undo_n = Some(1);
                    ui.close();
                }
                if history_menu_item(ui, !redo_labels.is_empty(), icon::ARROW_CLOCKWISE, redo_name, "Ctrl+Shift+Z",
                    redo_labels.first().map(String::as_str)).clicked() {
                    self.pending_redo_n = Some(1);
                    ui.close();
                }

                // Jump several steps at once: each entry undoes (redoes) every step down
                // to and including itself.
                const SHOWN: usize = 20;
                for (redo, list) in [(false, &undo_labels), (true, &redo_labels)] {
                    let title = if redo { "Redo history" } else { "Undo history" };
                    ui.add_enabled_ui(!list.is_empty(), |ui| {
                        ui.menu_button(title, |ui| {
                            for (d, label) in list.iter().take(SHOWN).enumerate() {
                                if ui.button(format!("{}. {label}", d + 1)).clicked() {
                                    if redo { self.pending_redo_n = Some(d + 1) } else { self.pending_undo_n = Some(d + 1) }
                                    ui.close();
                                }
                            }
                            if list.len() > SHOWN {
                                ui.weak(format!("… {} more steps", list.len() - SHOWN));
                            }
                        });
                    });
                }

                ui.separator();

                if ui
                    .button(format!("{}  Settings…", icon::GEAR_SIX))
                    .on_hover_text("Application preferences and session view")
                    .clicked()
                {
                    self.open_settings(self.last_settings_page);
                    ui.close();
                }
            }).response);

            // — Analysis — measurements on the loaded structures. Pure computation on the
            // scene (no filesystem), so it is available in the browser too.
            menu_buttons.push(ui.menu_button("Analysis", |ui| {
                if ui
                    .button(format!("{}  Align…", icon::ARROWS_IN))
                    .on_hover_text(
                        "Superpose one selection onto another and report their RMSD",
                    )
                    .clicked()
                {
                    self.align_dialog =
                        Some(super::align_dialog::AlignDialog::new(&self.scene));
                    ui.close();
                }
            }).response);

            menu_buttons.push(ui.menu_button("Help", |ui| {
                if ui.button("Selection language...").clicked() {
                    ui.ctx().open_url(egui::OpenUrl::new_tab(
                        "https://yesint.github.io/molar_vis/selection-language.html",
                    ));
                    ui.close();
                }
            }).response);

            // Reserve the button's full width before right-aligning it. Otherwise a
            // narrow panel makes the right-to-left layout grow back over Help.
            let collapse_height = dropdown_height(ui);
            let collapse_width = (max_label_width(ui, [icon::CARET_DOUBLE_LEFT].into_iter())
                + 2.0 * ui.spacing().button_padding.x).max(collapse_height);
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width().max(collapse_width), collapse_height),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    let panel = overlay_button(ui, icon::CARET_DOUBLE_LEFT, false).on_hover_text("Collapse side panel");
                    control_info(&panel, "Collapse side panel", Some("visible"), Some("panel"));
                    if panel.clicked() {
                        self.side_panel_collapsed = true;
                        ui.ctx().request_repaint();
                    }
                },
            );

            // Hover-switch: once any bar menu is open, moving the pointer onto a
            // different top-level button opens that menu (and closes the rest, since
            // only one popup is open at a time). Takes effect next frame, so request a
            // repaint to show it even if the pointer then holds still. We test the raw
            // pointer against each button rect (not `Response::hovered`, which egui can
            // gate by layer while another Area is open) — the open popup hangs *below*
            // the bar, so it never covers a sibling button.
            let ctx = ui.ctx();
            let popup_id = |r: &egui::Response| egui::Popup::default_response_id(r);
            if std::env::var("MOLAR_VIS_DEBUG_MENU").as_deref() == Ok("edit") {
                egui::Popup::open_id(ctx, popup_id(&menu_buttons[3]));
            }
            for button in &menu_buttons { menu_info(button, None); }
            let any_open = menu_buttons
                .iter()
                .any(|r| egui::Popup::is_id_open(ctx, popup_id(r)));
            if any_open {
                if let Some(pos) = ctx.pointer_hover_pos() {
                    for r in &menu_buttons {
                        let id = popup_id(r);
                        if r.rect.contains(pos) && !egui::Popup::is_id_open(ctx, id) {
                            egui::Popup::open_id(ctx, id);
                            ctx.request_repaint();
                        }
                    }
                }
            }
        });
    }

    /// Loaded molecules. Each is a foldable block: a header row (visibility badge,
    /// fold caret, name, then a right-justified action group), with
    /// the molecule's representations nested below when expanded.
    pub(super) fn draw_molecule_list(&mut self, ui: &mut egui::Ui) -> bool {
        if self.scene.molecules.is_empty() {
            ui.weak(&self.status);
            return false;
        }
        let rep_defaults = self.rep_defaults.clone();
        let mut view_dirty = false;
        let mut delete: Option<usize> = None;
        let mut open_load: Option<MolId> = None;
        let mut load_mesh = None;
        // Deferred actions from the per-molecule menu, applied after the loop so
        // they don't conflict with the `&mut` molecule borrow.
        #[cfg_attr(target_arch = "wasm32", allow(unused_mut))]
        let mut save_mol: Option<usize> = None;
        let mut edit_mol: Option<MolId> = None;
        let mut open_del_frames: Option<MolId> = None;
        let mut rename: Option<RenameDialog> = None;
        // A camera "zoom to fit" request (whole-molecule bbox), applied after the
        // loop so it doesn't conflict with the `&mut` molecule borrow.
        let mut focus: Option<(glam::Vec3, glam::Vec3)> = None;
        // A group delete / single-member delete chosen from the panel — deferred to
        // after the loop because removing molecules shifts the entry indices it iterates.
        let mut delete_group: Option<GroupId> = None;
        let mut delete_member: Option<MolId> = None;

        // Top-level entries in panel order: a standalone molecule, or a group shown at
        // the position of its first member (later members are folded into the group).
        use crate::selection::SourceEntry as Entry;
        let entries = self.scene.source_entries();

        for (source_index, entry) in entries.into_iter().enumerate() {
            let i = match entry {
                Entry::Mol(i) => i,
                Entry::Group(gi) => {
                    let out = self.draw_group_entry(ui, gi, source_index);
                    view_dirty |= out.view_dirty;
                    // Applied after the loop: a deletion shifts the entry indices.
                    match out.escalate {
                        Some(GroupEscalation::Group(id)) => delete_group = Some(id),
                        Some(GroupEscalation::Member(id)) => delete_member = Some(id),
                        None => {}
                    }
                    continue;
                }
            };
            let open;
            {
                let mol = &mut self.scene.molecules[i];
                ui.horizontal(|ui| {
                    if index_badge(ui, "m", source_index, mol.visible).clicked() {
                        mol.visible = !mol.visible;
                        view_dirty = true;
                    }
                    let expand = molecule_expander(ui, mol.reps_open).on_hover_text("Representations");
                    control_info(&expand, "Representations", None, Some("expand"));
                    if expand.clicked() {
                        mol.reps_open = !mol.reps_open;
                    }
                    // Right-justified action group: load · add-rep · zoom · menu —
                    // placed first, so the name (after it, in the space left) can never push it.
                    let spacing = ui.spacing().clone();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        compact_actions(ui);
                        // Per-molecule menu (replaces the lone delete button): save,
                        // periodic-box toggle, delete frames, delete molecule.
                        let menu = ui.menu_button(icon::LIST, |ui| {
                            if ui.add_enabled(!mol.data.is_shared(), egui::Button::new(
                                format!("{}  Edit (draw mode)", icon::PENCIL_SIMPLE),
                            )).on_hover_text("Edit atoms in all visible representations").clicked() {
                                edit_mol = Some(mol.id);
                                ui.close();
                            }
                            if ui.button(format!("{}  Load mesh…", icon::CUBE_TRANSPARENT)).clicked() {
                                load_mesh = Some(mol.id);
                                ui.close();
                            }
                            #[cfg(not(target_arch = "wasm32"))]
                            if ui
                                .button(format!("{}  Save molecule…", icon::FLOPPY_DISK))
                                .clicked()
                            {
                                save_mol = Some(i);
                                ui.close();
                            }
                            if ui.button(format!("{}  Rename…", icon::PENCIL_SIMPLE)).clicked() {
                                rename = Some(RenameDialog {
                                    mol: mol.id,
                                    name: mol.name.clone(),
                                });
                                ui.close();
                            }
                            if ui
                                .checkbox(&mut mol.show_box, "Show periodic box")
                                .changed()
                            {
                                mol.box_dirty = true;
                                view_dirty = true;
                            }
                            ui.separator();
                            if ui
                                .add_enabled(
                                    mol.trajectory.has_playback(),
                                    egui::Button::new(format!("{}  Delete frames…", icon::SCISSORS)),
                                )
                                .clicked()
                            {
                                open_del_frames = Some(mol.id);
                                ui.close();
                            }
                            if ui
                                .button(format!("{}  Delete molecule", icon::TRASH))
                                .clicked()
                            {
                                delete = Some(i);
                                ui.close();
                            }
                        })
                        .response
                        .on_hover_text("Molecule menu");
                        menu_info(&menu, Some("Molecule menu"));
                        let zoom = icon_button(ui, icon::MAGNIFYING_GLASS_PLUS, "Zoom to molecule");
                        control_info(&zoom, "Zoom to molecule", None, Some("view"));
                        if zoom.clicked() {
                            focus = Some(mol.current_bbox());
                        }
                        let add = ui.button(format!("{} rep", icon::PLUS)).on_hover_text("Add representation");
                        control_info(&add, "Add representation", None, Some("add_rep"));
                        if add.clicked() {
                            mol.reps.push(Representation::from_defaults(&rep_defaults));
                            mol.selected_rep = Some(mol.reps.len() - 1);
                            mol.reps_open = true;
                            view_dirty = true;
                        }
                        // Load a trajectory into this molecule.
                        let load = icon_button(ui, icon::FOLDER_OPEN, "Load trajectory");
                        control_info(&load, "Load trajectory", None, Some("trajectory"));
                        if load.clicked() {
                            open_load = Some(mol.id);
                        }
                        row_rest(ui, &spacing, |ui| {
                            // Name only; the atom/frame counts move to a hover tooltip.
                            // Bold: the molecule is a node of the tree, its reps are not.
                            // Truncated with "…" in the space the actions leave.
                            let frames = mol.trajectory.n_frames().max(1);
                            let name = egui::Label::new(bold_name(ui, mol.name.as_str()));
                            truncated(ui, name, 0.0).on_hover_text(format!(
                                "{}\n{} atoms / {} frame{}",
                                mol.name,
                                mol.n_atoms,
                                frames,
                                if frames == 1 { "" } else { "s" }
                            ));
                        });
                    });
                });
                if mol.visible {
                    if mol.trajectory.has_playback() {
                        ui.indent(egui::Id::new(("traj", i)), |ui| {
                            if draw_traj_bar(ui, &mut mol.trajectory) {
                                mol.apply_current_frame();
                                view_dirty = true;
                            }
                        });
                    } else if self.scene.loaders.contains_key(&mol.id) {
                        ui.indent(egui::Id::new(("traj", i)), |ui| {
                            ui.weak(format!("loading… {} frames", mol.trajectory.n_frames()));
                        });
                    }
                }
                open = mol.reps_open;
            }
            // `draw_reps_for` also draws any pending selection, so "has content" is either —
            // and an empty indent would leave a dangling guide line (see `draw_group_entry`).
            let has_rows =
                !self.scene.molecules[i].reps.is_empty() || self.scene.molecules[i].pending.is_some()
                    || !self.scene.molecules[i].meshes.is_empty();
            if open && has_rows {
                let len = self.scene.molecules[i].reps.len();
                ui.indent(egui::Id::new(("reps", i)), |ui| {
                    view_dirty |= self.draw_reps_for(ui, i, 0, len, false);
                    view_dirty |= self.draw_meshes_for(ui, i);
                });
            }
            ui.add_space(4.0);
        }

        if let Some(id) = load_mesh { self.load_mesh(id, ui.ctx()); }

        // Delete a whole group: move every member to the trash and the group to the
        // group trash (so undo can restore it), then drop the group.
        if let Some(gid) = delete_group {
            if let Some(gi) = self.scene.group_index(gid) {
                let g = self.scene.groups.remove(gi);
                for mid in &g.members {
                    if let Some(mmi) = self.scene.mol_index(*mid) {
                        self.scene.trash_molecule(mmi);
                    }
                }
                self.scene.group_trash.insert(g.id, g);
                view_dirty = true;
            }
        }

        // Delete a single group member: remove it (shared reps preserved on the new
        // shown member, see `Scene::remove_grouped_molecule`) and park it in the trash.
        if let Some(mid) = delete_member {
            self.scene.trash_grouped_molecule(mid);
            view_dirty = true;
        }

        if let Some(i) = delete {
            // Park the molecule in the trash so the delete can be undone (and drop its
            // in-flight loader with it) — see `Scene::trash_molecule`.
            self.scene.trash_molecule(i);
            view_dirty = true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(i) = save_mol {
            self.save_molecule(i);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = save_mol;
        if let Some(mi) = edit_mol.and_then(|id| self.scene.mol_index(id)) {
            self.open_molecule_in_editor(mi);
            view_dirty = true;
        }
        if let Some(id) = open_del_frames {
            self.delete_frames_dialog = Some(ModalState::new(DeleteFramesDialog::new(id)));
        }
        if rename.is_some() {
            self.rename_dialog = rename.map(ModalState::new);
        }
        if let Some(id) = open_load {
            // Native: the load dialog (file picker + range/stride/sync-async).
            #[cfg(not(target_arch = "wasm32"))]
            {
                self.load_dialog = Some(ModalState::new(LoadDialog::new(id)));
            }
            // Browser: pick a trajectory file and stream all its frames in (no
            // dialog; range/stride aren't offered on the web yet).
            #[cfg(target_arch = "wasm32")]
            {
                let tx = self.traj_tx.clone();
                pick_file(
                    ".xtc,.trr,.dcd,.pdb,.gro,.xyz",
                    ui.ctx().clone(),
                    move |name, bytes| {
                        let _ = tx.send((id, name, bytes));
                    },
                );
            }
        }
        if let Some((min, max)) = focus {
            self.focus_camera_bounds(min, max);
            view_dirty = true;
        }
        view_dirty
    }

    /// Draw one molecular group: a header (group glyph · name · eye · zoom · add-shared
    /// · menu), a member cycle bar, the shared reps (the shown member's prefix), and —
    /// when expanded — each member with its own reps. Applies its own actions (member
    /// switch with optional camera re-centering, eye, expand, add shared/own rep); a "Delete group"
    /// is deferred to the caller via `delete_group` (it removes molecules, which would
    /// shift the outer loop's indices). Returns whether the view needs re-rendering.
    pub(super) fn draw_group_entry(&mut self, ui: &mut egui::Ui, gi: usize, source_index: usize) -> GroupOutcome {
        let mut view_dirty = false;
        // Snapshot display data so the UI closures don't hold a scene borrow.
        let gid = self.scene.groups[gi].id;
        let gname = self.scene.groups[gi].name.clone();
        let members = self.scene.groups[gi].members.clone();
        let current = self.scene.groups[gi].current;
        let gvisible = self.scene.groups[gi].visible;
        let expanded = self.scene.groups[gi].expanded;
        let members_expanded = self.scene.groups[gi].members_expanded;
        let n_members = members.len();
        let member_names: Vec<String> = members
            .iter()
            .map(|&id| {
                self.scene
                    .mol_index(id)
                    .map(|mi| self.scene.molecules[mi].name.clone())
                    .unwrap_or_default()
            })
            .collect();
        let cur_mi = members.get(current).and_then(|&id| self.scene.mol_index(id));
        let cur_bbox = cur_mi.map(|mi| self.scene.molecules[mi].current_bbox());
        let zoom_unobstructed = self.settings.behavior.rep_zoom_unobstructed;

        // The single thing this entry asked for — see [`GroupAction`]. Set inside the UI
        // closures (which must stay borrow-free), applied once they have all ended.
        let mut action: Option<GroupAction> = None;

        // Header source label uses the same numbering as the resolver.
        ui.horizontal(|ui| {
            if index_badge(ui, "m", source_index, gvisible).clicked() {
                action = Some(GroupAction::ToggleEye);
            }
            if molecule_expander(ui, expanded).on_hover_text("Shared representations + Molecules").clicked() {
                action = Some(GroupAction::ToggleExpand);
            }
            let spacing = ui.spacing().clone();
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                compact_actions(ui);
                ui.menu_button(icon::LIST, |ui| {
                    if ui.add_enabled(cur_mi.is_some_and(|mi| !self.scene.molecules[mi].data.is_shared()),
                        egui::Button::new(format!("{}  Edit shown molecule", icon::PENCIL_SIMPLE)),
                    ).on_hover_text("Edit atoms in all visible representations of the shown molecule").clicked() {
                        action = Some(GroupAction::Edit);
                        ui.close();
                    }
                    #[cfg(not(target_arch = "wasm32"))]
                    if ui
                        .button(format!("{}  Save group…", icon::FLOPPY_DISK))
                        .on_hover_text("Save all members to a multi-molecule file")
                        .clicked()
                    {
                        action = Some(GroupAction::Save);
                        ui.close();
                    }
                    if ui.button(format!("{}  Delete group", icon::TRASH)).clicked() {
                        action = Some(GroupAction::DeleteGroup(gid));
                        ui.close();
                    }
                })
                .response
                .on_hover_text("Group menu");
                if icon_button(
                    ui,
                    icon::MAGNIFYING_GLASS_PLUS,
                    if zoom_unobstructed {
                        "Unobstructed view of shown molecule"
                    } else {
                        "Zoom to shown molecule"
                    },
                ).clicked() {
                    action = Some(GroupAction::Focus);
                }
                if ui
                    .button(format!("{} rep", icon::PLUS))
                    .on_hover_text("Add a shared representation (applies to every member)")
                    .clicked()
                {
                    action = Some(GroupAction::AddSharedRep);
                }
                // Icon + name in the space left by the actions; a long name ends in "…".
                row_rest(ui, &spacing, |ui| {
                    ui.add(egui::Label::new(icon::STACK).selectable(false))
                        .on_hover_text("Molecular group");
                    truncated(ui, egui::Label::new(bold_name(ui, &gname)), 0.0)
                        .on_hover_text(format!("{gname}\ngroup · {n_members} molecules"));
                });
            });
        });

        // One indent owns the entire group body so its tree guide remains
        // continuous between the cycle bar, shared reps and member list.
        ui.indent(egui::Id::new(("groupbody", gid)), |ui| {
            // Member cycle bar (which molecule is shown). Tooltip shows "N/M <name>".
            ui.push_id(("groupbar", gid), |ui| {
                if let Some(nc) = draw_group_bar(ui, &member_names, current) {
                    action = Some(GroupAction::ShowMember(nc));
                }
            });

            // (A pending selection on the shown member is drawn with that **member's own rows**,
            // down in the member list — it captured that member's atoms, not the group's. Getting
            // there means unfolding this entry, the "Molecules" list and the member's own fold,
            // which `Scene::reveal_pending` does when the selection is made.)

            // Top-level expanded: the group's shared reps, then a nested "Molecules"
            // sub-expander (each opens/closes independently).
            if expanded {
                // Shared reps: the shown member's prefix, drawn under the group header.
                // Again only when non-empty (a group whose shared reps were all deleted) — see above.
                if let Some(mi) = cur_mi.filter(|&mi| self.scene.molecules[mi].n_shared > 0) {
                    let n_shared = self.scene.molecules[mi].n_shared;
                    ui.push_id(("shared", gid), |ui| {
                        view_dirty |= self.draw_reps_for(ui, mi, 0, n_shared, true);
                    });
                }

                // Nested "Molecules" sub-expander — its own fold, listing the members below.
                ui.push_id(("molhdr", gid), |ui| {
                    ui.horizontal(|ui| {
                        let mcaret = if members_expanded {
                            icon::CARET_DOWN
                        } else {
                            icon::CARET_RIGHT
                        };
                        if ui
                            .selectable_label(false, format!("{mcaret}  Molecules"))
                            .on_hover_text("Member molecules")
                            .clicked()
                        {
                            action = Some(GroupAction::ToggleMembers);
                        }
                        ui.weak(format!("({n_members})"));
                    });
                });

                // Member list (the whole panel list scrolls — see draw_left_panel), each
                // foldable to its own (non-shared) reps. Member name is clickable → jump.
                if members_expanded {
                  ui.push_id(("members", gid), |ui| {
                            for (pos, &mid) in members.iter().enumerate() {
                                let Some(mmi) = self.scene.mol_index(mid) else { continue };
                                let mopen;
                                {
                                    let shown = pos == current;
                                    // Reserve a shape slot *before* the row so the shown
                                    // member's highlight can be painted behind its content.
                                    let hl = ui.painter().add(egui::Shape::Noop);
                                    let m = &mut self.scene.molecules[mmi];
                                    let row = ui.horizontal(|ui| {
                                        if index_badge_label(ui, &format!("m{source_index}[{pos}]"), m.visible).clicked() {
                                            m.visible = !m.visible;
                                            view_dirty = true;
                                        }
                                        if molecule_expander(ui, m.reps_open)
                                            .on_hover_text("Own representations")
                                            .clicked()
                                        {
                                            m.reps_open = !m.reps_open;
                                        }
                                        let spacing = ui.spacing().clone();
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                compact_actions(ui);
                                                ui.menu_button(icon::LIST, |ui| {
                                                    if ui.button(format!("{}  Load mesh…", icon::CUBE_TRANSPARENT)).clicked() {
                                                        action = Some(GroupAction::LoadMesh(mid));
                                                        ui.close();
                                                    }
                                                    if ui
                                                        .button(format!(
                                                            "{}  Delete molecule",
                                                            icon::TRASH
                                                        ))
                                                        .clicked()
                                                    {
                                                        action = Some(GroupAction::DeleteMember(mid));
                                                        ui.close();
                                                    }
                                                })
                                                .response
                                                .on_hover_text("Molecule menu");
                                                if ui
                                                    .button(format!("{} rep", icon::PLUS))
                                                    .on_hover_text(
                                                        "Add a representation to this molecule only",
                                                    )
                                                    .clicked()
                                                {
                                                    action = Some(GroupAction::AddMemberRep(mid));
                                                }
                                                row_rest(ui, &spacing, |ui| {
                                                    // Clickable name: underlines on hover, click shows it.
                                                    // Bold like every molecule name; the *shown* member is
                                                    // marked by its accent bar + underline instead.
                                                    let text = bold_name(ui, m.name.as_str());
                                                    let text = if shown { text.underline() } else { text };
                                                    // Truncated with "…" (full name in the tooltip).
                                                    let label =
                                                        egui::Label::new(text).sense(egui::Sense::click());
                                                    let resp = truncated(ui, label, 0.0)
                                                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                                                        .on_hover_text(format!(
                                                            "{}\n{} atoms — click to show{}",
                                                            m.name,
                                                            m.n_atoms,
                                                            if shown { " (shown)" } else { "" }
                                                        ));
                                                    if resp.hovered() {
                                                        let r = resp.rect;
                                                        ui.painter().hline(
                                                            r.x_range(),
                                                            r.bottom(),
                                                            egui::Stroke::new(1.0_f32, ui.visuals().text_color()),
                                                        );
                                                    }
                                                    if resp.clicked() {
                                                        // Camera re-centering follows the group-switch setting.
                                                        action = Some(GroupAction::ShowMember(pos));
                                                    }
                                                });
                                            },
                                        );
                                    });
                                    // Highlight the currently-shown member's row (a subtle
                                    // accent bar behind its content).
                                    if shown {
                                        let c = ui.visuals().selection.bg_fill;
                                        let bar = egui::Color32::from_rgba_unmultiplied(
                                            c.r(),
                                            c.g(),
                                            c.b(),
                                            60,
                                        );
                                        ui.painter().set(
                                            hl,
                                            egui::Shape::rect_filled(
                                                row.response.rect.expand2(egui::vec2(4.0, 1.0)),
                                                3.0,
                                                bar,
                                            ),
                                        );
                                    }
                                    mopen = m.reps_open;
                                }
                                if mopen {
                                    // The own-reps pass also draws this member's pending-selection
                                    // stub, so it runs for a member with *no* own reps too — a
                                    // freshly loaded SDF member has none, and a lasso on it would
                                    // otherwise glow with no way to accept it.
                                    let (start, end, pending) = {
                                        let m = &self.scene.molecules[mmi];
                                        (m.n_shared, m.reps.len(), m.pending.is_some())
                                    };
                                    ui.indent(egui::Id::new(("ownreps", mid)), |ui| {
                                        if start < end || pending {
                                            view_dirty |= self.draw_reps_for(ui, mmi, start, end, false);
                                        } else if self.scene.molecules[mmi].meshes.is_empty() {
                                            ui.weak("(no own representations)");
                                        }
                                        view_dirty |= self.draw_meshes_for(ui, mmi);
                                    });
                                }
                            }
                  });
                }
            }
        });
        ui.add_space(4.0);

        // --- Apply the one action this entry asked for. ----------------------------------
        //
        // One exhaustive `match`; none of these arms adds or removes a molecule, so indices
        // into `scene.molecules` stay valid throughout. The two deletions that *would* shift
        // them are escalated to the caller instead.
        let mut escalate = None;
        match action {
            None => {}
            Some(GroupAction::ToggleExpand) => {
                let g = &mut self.scene.groups[gi];
                g.expanded = !g.expanded;
            }
            Some(GroupAction::ToggleMembers) => {
                let g = &mut self.scene.groups[gi];
                g.members_expanded = !g.members_expanded;
            }
            #[cfg(not(target_arch = "wasm32"))]
            Some(GroupAction::Save) => self.save_group(gi),
            Some(GroupAction::Edit) => {
                if let Some(mi) = cur_mi { self.open_molecule_in_editor(mi); }
                view_dirty = true;
            }
            Some(GroupAction::ToggleEye) => {
                self.scene.groups[gi].visible = !self.scene.groups[gi].visible;
                self.scene.apply_group_visibility(gi);
                view_dirty = true;
            }
            Some(GroupAction::Focus) => {
                let targets: Vec<_> = cur_mi.into_iter().flat_map(|mi| {
                    self.scene.molecules[mi].reps.iter().enumerate()
                        .filter(|(_, rep)| rep.visible && rep.kind != RepKind::Interactions)
                        .map(move |(ri, _)| (mi, ri))
                }).collect();
                if zoom_unobstructed && !targets.is_empty() {
                    #[cfg(not(target_arch = "wasm32"))]
                    let result = self.start_unobstructed_view_multi(&targets, ui.ctx());
                    #[cfg(target_arch = "wasm32")]
                    let result = self.unobstructed_view_multi(&targets, 1.0, 256);
                    if let Err(e) = result {
                        log::warn!("unobstructed view: {e}");
                    }
                    view_dirty = true;
                } else if let Some((min, max)) = cur_bbox {
                    self.focus_camera_bounds(min, max);
                    view_dirty = true;
                }
            }
            Some(GroupAction::ShowMember(nc)) => {
                // Optional partial focus for both the cycle bar and member names.
                // When enabled, clicking the already-shown member also re-centers it.
                self.show_group_member_from_ui(gi, nc);
                view_dirty = true;
            }
            Some(GroupAction::AddSharedRep) => {
                // Append a shared rep at the end of the shown member's shared prefix.
                let cur = self.scene.groups[gi].current;
                if let Some(&cur_id) = self.scene.groups[gi].members.get(cur) {
                    if let Some(mmi) = self.scene.mol_index(cur_id) {
                        let rep = Representation::from_defaults(&self.rep_defaults);
                        let m = &mut self.scene.molecules[mmi];
                        let ns = m.n_shared.min(m.reps.len());
                        m.reps.insert(ns, rep);
                        m.n_shared = ns + 1;
                        m.selected_rep = Some(ns);
                        view_dirty = true;
                    }
                }
            }
            Some(GroupAction::AddMemberRep(mid)) => {
                if let Some(mmi) = self.scene.mol_index(mid) {
                    let rep = Representation::from_defaults(&self.rep_defaults);
                    let m = &mut self.scene.molecules[mmi];
                    m.reps.push(rep);
                    m.selected_rep = Some(m.reps.len() - 1);
                    m.reps_open = true;
                    view_dirty = true;
                }
            }
            Some(GroupAction::LoadMesh(mid)) => self.load_mesh(mid, ui.ctx()),
            Some(GroupAction::DeleteGroup(id)) => escalate = Some(GroupEscalation::Group(id)),
            Some(GroupAction::DeleteMember(id)) => escalate = Some(GroupEscalation::Member(id)),
        }
        GroupOutcome { view_dirty, escalate }
    }
}

/// Regression test for the view-settings window dismissing itself when a dropdown item is
/// chosen from *below* its bottom edge.
///
/// The window closes on a click outside its rect. Its child dropdowns are separate `Area`s that
/// can extend past that rect, and `ui.close()` closes a popup in the same frame the item is
/// clicked — so at close-test time there is no open popup to detect and the click reads as
/// "outside". The depth-cue **Type** dropdown is the case that bit: four items anchored near the
/// top of the Camera tab's content, of which the last (`Exp²`) lands below the window.
///
/// Rather than reach into `App` (which needs a live wgpu device), this rebuilds the same shape —
/// a right-pivoted `Window`, a button with a downward `Popup::menu` of four items, two slider
/// rows under it — and drives the real predicate. It first *asserts the geometry*, so if a
/// future layout change means the item no longer overhangs, the test says so instead of passing
/// vacuously.
#[cfg(test)]
mod view_menu_dismiss_tests {
    use super::*;

    const SCREEN: egui::Vec2 = egui::Vec2::new(1200.0, 750.0);

    /// The hamburger's rect, as `draw_view_toolbar` hands it to `view_settings_window`.
    fn anchor() -> egui::Rect {
        egui::Rect::from_min_size(egui::pos2(1150.0, 8.0), egui::vec2(30.0, 26.0))
    }

    /// One frame of the mock window. `open_popup` forces the dropdown open (as clicking the
    /// header would); `events` are fed as raw input. Returns
    /// `(window rect, popup item rects, popup open at end of frame)`.
    fn frame(
        ctx: &egui::Context,
        open_popup: bool,
        events: Vec<egui::Event>,
    ) -> (egui::Rect, Vec<egui::Rect>, bool) {
        let mut items: Vec<egui::Rect> = Vec::new();
        let mut win = egui::Rect::NOTHING;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, SCREEN)),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            let ctx = ui.ctx().clone();
            let inner = egui::Window::new("view_settings")
                .title_bar(false)
                .resizable(false)
                .movable(false)
                .pivot(egui::Align2::RIGHT_TOP)
                .fixed_pos(anchor().right_bottom() + egui::vec2(0.0, 4.0))
                .show(&ctx, |ui| {
                    ui.set_min_width(248.0);
                    ui.label("tabs");
                    ui.add_space(6.0);
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.label("Depth cue");
                        egui::Grid::new("cue_grid").num_columns(2).show(ui, |ui| {
                            ui.label("Type");
                            let header = ui.button("Linear  v");
                            if open_popup {
                                egui::Popup::open_id(&ctx, header.id.with("popup"));
                            }
                            egui::Popup::menu(&header).show(|ui| {
                                for label in ["None", "Linear", "Exp", "Exp2"] {
                                    let r = ui.selectable_label(false, label);
                                    items.push(r.rect);
                                    // What the real dropdown does on a pick.
                                    if r.clicked() {
                                        ui.close();
                                    }
                                }
                            });
                            ui.end_row();
                            ui.label("Strength");
                            ui.add(ValueSlider::new(&mut 0.5f32, 0.0..=1.0));
                            ui.end_row();
                            ui.label("Start");
                            ui.add(ValueSlider::new(&mut 0.3f32, 0.0..=1.0));
                            ui.end_row();
                        });
                    });
                });
            if let Some(i) = inner {
                win = i.response.rect;
            }
        });
        (win, items, egui::Popup::is_any_open(ctx))
    }

    fn click_at(p: egui::Pos2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(p),
            egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
            egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            },
        ]
    }

    /// The predicate `view_settings_window` applies, in the same order.
    fn dismisses(
        ctx: &egui::Context,
        hit_rect: egui::Rect,
        popup_open: bool,
        popup_was_open: bool,
    ) -> bool {
        let clicked = ctx.input(|i| i.pointer.any_click());
        if !clicked || popup_open || popup_was_open {
            return false;
        }
        ctx.input(|i| i.pointer.interact_pos())
            .is_some_and(|p| !hit_rect.contains(p) && !anchor().contains(p))
    }

    #[test]
    fn choosing_a_dropdown_item_below_the_window_does_not_dismiss_it() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, &crate::settings::AppearanceSettings::default());

        // Settle, then open the dropdown and let it lay out.
        frame(&ctx, false, vec![]);
        frame(&ctx, true, vec![]);
        let (win, items, popup_open) = frame(&ctx, false, vec![]);
        assert!(popup_open, "the dropdown should be open after `open_id`");
        assert_eq!(items.len(), 4, "four items: None / Linear / Exp / Exp²");

        // The geometry this bug is made of — asserted so the test can't pass vacuously if a
        // layout change ever brings the last item back inside the window.
        let last = items[3].center();
        assert!(
            !win.contains(last),
            "the last dropdown item's centre {last:?} is expected to fall OUTSIDE the window              {win:?} — that is the whole premise; if the layout changed so it no longer does,              re-derive this test rather than deleting it"
        );
        for (i, r) in items.iter().take(3).enumerate() {
            assert!(win.contains(r.center()), "item {i} was expected inside the window");
        }

        // Click that last item. The popup closes in this very frame…
        let hit_rect = win; // the previous frame's rect, as the real code uses
        let (_, _, popup_open_after) = frame(&ctx, false, click_at(last));
        assert!(!popup_open_after, "picking an item closes the popup in the same frame");

        // …so without knowing a popup *was* open, the click reads as outside → the bug.
        assert!(
            dismisses(&ctx, hit_rect, popup_open_after, false),
            "precondition: this is the click that used to dismiss the window"
        );
        // With the fix, the window sits the frame out.
        assert!(
            !dismisses(&ctx, hit_rect, popup_open_after, true),
            "choosing a dropdown item must not dismiss the view-settings window"
        );
    }

    /// The fix must not stop a genuine click-outside from dismissing the window.
    #[test]
    fn a_click_outside_still_dismisses_the_window() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, &crate::settings::AppearanceSettings::default());
        frame(&ctx, false, vec![]);
        let (win, _, _) = frame(&ctx, false, vec![]);

        // Bottom-left of the screen: outside both the window and the hamburger.
        let far = egui::pos2(40.0, 700.0);
        assert!(!win.contains(far) && !anchor().contains(far));
        let (_, _, popup_open) = frame(&ctx, false, click_at(far));
        assert!(
            dismisses(&ctx, win, popup_open, false),
            "a click outside, with no popup involved, must still dismiss the window"
        );

        // A click inside the window must never dismiss it.
        let (_, _, popup_open) = frame(&ctx, false, click_at(win.center()));
        assert!(!dismisses(&ctx, win, popup_open, false));
    }
}
