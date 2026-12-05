//! Representation label editor and viewport overlay.
use super::widgets::{color_dropdown, spin_value};
use super::*;
use crate::labels::{Label, LabelPosition, selection_center};
use crate::scene::RepId;

pub(super) struct LabelEditor {
    owner: (MolId, RepId),
    // Keep the chosen style available while the representation has no label.
    empty_label: Label,
}

impl LabelEditor {
    fn show(
        &mut self,
        ctx: &egui::Context,
        target: &mut Option<Label>,
        palette: &[[u8; 4]],
    ) -> bool {
        let mut label = target.take().unwrap_or_else(|| self.empty_label.clone());
        let mut open = true;
        let mut escape = false;
        egui::Window::new("Label")
            .id(egui::Id::new("representation_label"))
            .open(&mut open)
            .collapsible(false)
            .auto_sized()
            .show(ctx, |ui| {
                ui.push_id(self.owner, |ui| label_fields(ui, &mut label, palette));
                escape = !egui::Popup::is_any_open(ctx)
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
            });
        if label.text.is_empty() {
            self.empty_label = label;
        } else {
            *target = Some(label);
        }
        open && !escape
    }
}

impl App {
    pub(super) fn open_label_editor(&mut self, mi: usize, ri: usize) {
        let mol = &self.scene.molecules[mi];
        let mut empty_label = Label::new(String::new());
        if self.camera.background.is_light() {
            empty_label.color = [0; 3];
        }
        self.label_editor = Some(LabelEditor { owner: (mol.id, mol.reps[ri].id), empty_label });
    }

    pub(super) fn draw_label_editor(&mut self, ctx: &egui::Context) {
        let Some(mut editor) = self.label_editor.take() else { return };
        let (mol_id, rep_id) = editor.owner;
        let Ok((mi, ri)) = self.resolve_rep(mol_id.0, rep_id.0) else { return };
        let label = &mut self.scene.molecules[mi].reps[ri].label;
        let was_automatic = automatic(label.as_ref());
        if editor.show(ctx, label, self.settings.colors.discrete_palette()) {
            self.label_editor = Some(editor);
        }
        // Only a change in mask ownership requires another 3D render.
        self.view_dirty |= was_automatic != automatic(label.as_ref());
    }

    pub(super) fn paint_labels(&mut self, ui: &egui::Ui, viewport: egui::Rect, dirty: bool) {
        let painter = ui.painter_at(viewport);
        let layout = &mut self.viewport_labels;
        let size = viewport.size();
        let ppp = ui.ctx().pixels_per_point();
        if dirty || layout.size != size || layout.pixels_per_point != ppp {
            layout.placements.clear();
        }
        layout.size = size;
        layout.pixels_per_point = ppp;
        let mut index = 0;
        let vp = self.camera.proj(self.last_size[0] as f32 / self.last_size[1].max(1) as f32)
            * self.camera.view();
        let mut occupied = Vec::new();
        // Reserve manual positions first, regardless of representation tree order.
        for manual in [true, false] {
            for (mol, rep) in self
                .scene
                .molecules
                .iter()
                .filter(|m| m.visible)
                .flat_map(|m| m.reps.iter().filter(|r| r.visible).map(move |r| (m, r)))
            {
                let Some(label) = &rep.label else { continue };
                if matches!(label.position, LabelPosition::Manual { .. }) != manual {
                    continue;
                }
                let (galley, color, bounds) = label.layout(&painter);
                let key = PlacementKey { owner: rep.id, position: label.position, bounds };
                if layout.placements.get(index).is_none_or(|(old, _)| *old != key) {
                    layout.placements.truncate(index);
                    let rect = label.position.place(
                        size,
                        bounds.size(),
                        &occupied,
                        self.renderer.label_masks.get(&rep.id),
                        || selection_center(mol, rep, vp, size),
                    );
                    layout.placements.push((key, rect));
                }
                if let Some(rect) = layout.placements[index].1 {
                    occupied.push(rect.expand(4.0));
                    painter.galley(viewport.min + (rect.min - bounds.min), galley, color);
                }
                index += 1;
            }
        }
        layout.placements.truncate(index);
    }
}

fn automatic(label: Option<&Label>) -> bool {
    label.is_some_and(|l| matches!(l.position, LabelPosition::Automatic { .. }))
}

fn label_fields(ui: &mut egui::Ui, label: &mut Label, palette: &[[u8; 4]]) {
    egui::Grid::new("label_fields").show(ui, |ui| {
        ui.label("Text");
        ui.horizontal_top(|ui| {
            let field = ui.vertical(|ui| label_text_edit(ui, &mut label.text)).inner.inner;
            if ui
                .add_enabled(!label.text.is_empty(), egui::Button::new("×"))
                .on_hover_text("Clear label text")
                .clicked()
            {
                label.text.clear();
                field.request_focus();
            }
        });
        ui.end_row();
        ui.label("Font size (pt)");
        spin_value(ui, &mut label.font_size, 1.0..=512.0);
        ui.end_row();
        ui.label("Font color");
        let [r, g, b] = label.color;
        let mut color = egui::Color32::from_rgb(r, g, b);
        if color_dropdown(ui, &mut color, palette) {
            label.color = [color.r(), color.g(), color.b()];
        }
        ui.end_row();
        ui.label("Position");
        let mut auto = automatic(Some(label));
        ui.horizontal(|ui| {
            if ui.selectable_value(&mut auto, true, "Automatic").changed() {
                label.position = LabelPosition::default();
            }
            if ui.selectable_value(&mut auto, false, "Manual").changed() {
                label.position = LabelPosition::Manual { offset: [0.0; 2] };
            }
        });
        ui.end_row();
        match &mut label.position {
            LabelPosition::Automatic { gap } => {
                ui.label("Minimum gap");
                ui.add(egui::DragValue::new(gap).range(0.0..=f32::MAX).suffix(" pt"));
                ui.end_row();
            }
            LabelPosition::Manual { offset } => {
                for (label, value) in
                    ["X offset (right)", "Y offset (down)"].into_iter().zip(offset)
                {
                    ui.label(label);
                    ui.add(egui::DragValue::new(value).suffix(" pt"));
                    ui.end_row();
                }
            }
        }
    });
}

fn label_text_edit(
    ui: &mut egui::Ui,
    text: &mut String,
) -> egui::scroll_area::ScrollAreaOutput<egui::Response> {
    let width = 180.0;
    ui.set_width(width);
    let margin = egui::Margin::symmetric(4, 2);
    let height = 3.0 * ui.text_style_height(&egui::TextStyle::Body) + margin.sum().y + 2.0;
    egui::ScrollArea::vertical()
        .id_salt("label_text_scroll")
        .max_width(width)
        .max_height(height)
        .min_scrolled_height(height)
        .show(ui, |ui| {
            let field = ui
                .add(
                    egui::TextEdit::multiline(text)
                        .font(egui::TextStyle::Body)
                        .return_key(egui::KeyboardShortcut::new(
                            egui::Modifiers::SHIFT,
                            egui::Key::Enter,
                        ))
                        .desired_rows(1)
                        .desired_width(width)
                        .margin(margin),
                )
                .on_hover_text("Enter saves the text. Shift+Enter adds a line.");
            if field.has_focus()
                && ui.input(|i| {
                    i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::Key {
                                key: egui::Key::Enter,
                                pressed: true,
                                modifiers: egui::Modifiers::NONE,
                                ..
                            }
                        )
                    })
                })
            {
                field.surrender_focus();
            }
            field
        })
}

#[derive(Default)]
pub(super) struct ViewportLabels {
    size: egui::Vec2,
    pixels_per_point: f32,
    placements: Vec<(PlacementKey, Option<egui::Rect>)>,
}

#[derive(PartialEq)]
struct PlacementKey {
    owner: RepId,
    position: LabelPosition,
    bounds: egui::Rect,
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn live_editor_clears_and_recreates_a_label_with_the_selected_style() {
        let ctx = egui::Context::default();
        let mut editor =
            LabelEditor { owner: (MolId(1), RepId(2)), empty_label: Label::new(String::new()) };
        let mut label = Some(Label { color: [22, 33, 44], ..Label::new("atom".into()) });
        let palette = [[112, 33, 210, 255]];
        let mut frame = |label: &mut Option<Label>, events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(850.0, 650.0),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| {
                    assert!(editor.show(ui.ctx(), label, &palette));
                },
            )
        };
        let mut click =
            |label: &mut Option<Label>, find: &dyn Fn(&egui::Shape) -> Option<egui::Pos2>| {
                // The window and the dropdown fade in over several frames.
                let pos = (0..24)
                    .find_map(|_| {
                        let output = frame(label, vec![]);
                        output.shapes.iter().find_map(|s| find(&s.shape))
                    })
                    .expect("visible control");
                for pressed in [true, false] {
                    frame(
                        label,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    );
                }
            };
        let swatch = |rgb| {
            move |shape: &egui::Shape| match shape {
                egui::Shape::Rect(r) if r.fill == rgb => Some(r.rect.center()),
                _ => None,
            }
        };
        click(&mut label, &swatch(egui::Color32::from_rgb(22, 33, 44)));
        click(&mut label, &swatch(egui::Color32::from_rgb(112, 33, 210)));
        assert_eq!(label.as_ref().unwrap().color, [112, 33, 210]);
        egui::Popup::close_all(&ctx);
        click(&mut label, &|shape| match shape {
            egui::Shape::Text(t) if t.galley.text() == "×" => {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        });
        assert!(label.is_none());
        frame(&mut label, vec![egui::Event::Text("residue".into())]);
        assert_eq!(label.as_ref().unwrap().text, "residue");
        assert_eq!(label.as_ref().unwrap().color, [112, 33, 210]);
        let enter = |modifiers| egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        frame(&mut label, vec![enter(egui::Modifiers::SHIFT)]);
        frame(&mut label, vec![egui::Event::Text("42".into())]);
        frame(&mut label, vec![enter(egui::Modifiers::NONE)]);
        assert_eq!(label.as_ref().unwrap().text, "residue\n42");
        assert!(ctx.memory(|m| m.focused().is_none()));
        // An external undo while the editor is open must also update the field.
        label = None;
        frame(&mut label, vec![]);
        assert!(label.is_none());
    }

    #[test]
    fn text_field_grows_to_three_rows_and_scrolls_wrapped_or_multiline_text() {
        let ctx = egui::Context::default();
        let measure = |text: &str| {
            let mut size = (0.0, 0.0);
            let mut text = text.to_owned();
            let _ = ctx.run_ui(Default::default(), |ui| {
                egui::Window::new("Label").auto_sized().show(ui.ctx(), |ui| {
                    egui::Grid::new("label_fields").show(ui, |ui| {
                        ui.label("Text");
                        let area = ui.vertical(|ui| label_text_edit(ui, &mut text));
                        size = (area.response.rect.height(), area.inner.content_size.y);
                        ui.end_row();
                    });
                });
            });
            size
        };
        let one = measure("one");
        let two = measure("one\ntwo");
        let three = measure("one\ntwo\nthree");
        let four = measure("one\ntwo\nthree\nfour");
        assert!(one.0 < two.0 && two.0 < three.0, "{one:?} {two:?} {three:?}");
        assert!(three.1 <= three.0 + 1.0, "three rows should fit: {three:?}");
        assert!((three.0 - four.0).abs() <= 2.0 && four.1 > four.0);
        let wrapped = measure(&"wrapped text ".repeat(20));
        assert_eq!(wrapped.0, four.0);
        assert!(wrapped.1 > wrapped.0);
    }

    fn wireframe_scene() -> (App, egui::Context, eframe::egui_wgpu::RenderState) {
        let rs = crate::render::test_gpu();
        let ctx = egui::Context::default();
        let mut app = App::new_headless(&ctx, &rs, Default::default()).unwrap();
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/2lao.pdb"
        )))
        .unwrap();
        let camera = Camera::frame_bbox(raw.bbox_min, raw.bbox_max, 0.9);
        app.scene = Scene::default();
        app.scene.add(raw, &Default::default());
        let mut rep = Representation::new(RepKind::Lines);
        rep.label = Some(Label::new("all".to_owned()));
        app.scene.molecules[0].reps = vec![rep];
        app.scene.molecules[0].show_box = false;
        app.camera = camera;
        build::rebuild_dirty(&mut app.scene, &app.renderer, &app.settings, true, &rs, None, false);
        (app, ctx, rs)
    }

    fn render_wireframe(app: &mut App, rs: &eframe::egui_wgpu::RenderState) {
        let camera = app.camera;
        let [w, h] = app.last_size;
        app.renderer.render_scene(
            rs,
            [w, h],
            camera.view(),
            camera.proj(w as f32 / h as f32),
            camera.is_perspective(),
            camera.cue_uniform(),
            camera.ao_uniform(),
            camera.shadow_uniform(),
            camera.background,
            camera.eye_depth_range(),
            0.0,
            &app.scene,
        );
    }

    #[test]
    #[ignore = "rotating wireframe GPU benchmark"]
    fn profile_label_orbit() {
        use std::time::Instant;

        let (mut app, ctx, rs) = wireframe_scene();
        app.last_size = [1280, 900];
        let viewport = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1024.0, 720.0));
        for (text, count) in
            [("", 1), ("all", 1), ("protein wireframe", 1), ("", 3), ("protein wireframe", 3)]
        {
            let reps = &mut app.scene.molecules[0].reps;
            if reps.len() != count {
                reps.resize_with(count, || Representation::new(RepKind::Lines));
                build::rebuild_dirty(
                    &mut app.scene,
                    &app.renderer,
                    &app.settings,
                    true,
                    &rs,
                    None,
                    false,
                );
            }
            for rep in &mut app.scene.molecules[0].reps {
                rep.label = (!text.is_empty()).then(|| Label::new(text.to_owned()));
            }
            let mut timings = Vec::new();
            for frame in 0..24 {
                app.camera.orientation = glam::Quat::from_rotation_y(frame as f32 * 0.023);
                let start = Instant::now();
                app.renderer.label_masks.prepare(&app.scene, true);
                render_wireframe(&mut app, &rs);
                let submitted = Instant::now();
                // Wait in both cases so the unlabeled baseline includes completed GPU work.
                rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                let rendered = Instant::now();
                app.renderer.label_masks.collect(&rs.device);
                let decoded = Instant::now();
                let _ = ctx.run_ui(Default::default(), |ui| app.paint_labels(ui, viewport, true));
                let placed = Instant::now();
                let _ = ctx.run_ui(Default::default(), |ui| app.paint_labels(ui, viewport, false));
                if frame >= 4 {
                    timings.push([
                        submitted - start,
                        rendered - submitted,
                        decoded - rendered,
                        placed - decoded,
                        placed - start,
                        placed.elapsed(),
                    ]);
                }
            }
            let median_ms = |column: usize| {
                let mut samples: Vec<_> = timings.iter().map(|row| row[column]).collect();
                samples.sort_unstable();
                samples[samples.len() / 2].as_secs_f64() * 1000.0
            };
            let medians = (0..6).map(median_ms).collect::<Vec<_>>();
            eprintln!(
                "{count} representations, label {text:?}, median ms [submit, GPU wait, mask decode, placement, total, cached overlay] {medians:.2?}"
            );
        }
    }

    #[test]
    #[ignore = "requires a wgpu adapter"]
    fn resized_automatic_label_keeps_its_gap_to_rendered_bonds() {
        let (mut app, ctx, rs) = wireframe_scene();
        let camera = app.camera;
        let size = [512, 512];
        app.last_size = size;
        assert!(app.renderer.label_masks.prepare(&app.scene, true));
        render_wireframe(&mut app, &rs);
        assert!(!app.renderer.label_masks.collect(&rs.device));
        // Measure the viewport label against the exported geometry alone.
        let label = app.scene.molecules[0].reps[0].label.take();
        let capture = app.renderer.capture_begin(
            &rs,
            size[0],
            size[1],
            camera.view(),
            camera.proj(1.0),
            camera.is_perspective(),
            camera.cue_uniform(),
            camera.ao_uniform(),
            camera.shadow_uniform(),
            camera.background,
            camera.eye_depth_range(),
            &app.scene,
        );
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let pixels = capture.read();
        app.scene.molecules[0].reps[0].label = label;
        let background = pixels.get_pixel(0, 0);
        let viewport = egui::Rect::from_min_size(egui::pos2(47.0, 36.0), egui::Vec2::splat(512.0));
        for font_size in [12.0, 40.0, 16.0] {
            app.scene.molecules[0].reps[0].label.as_mut().unwrap().font_size = font_size;
            let frame = ctx.run_ui(Default::default(), |ui| app.paint_labels(ui, viewport, false));
            let ink = frame
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == "all" => {
                        Some(t.visual_bounding_rect())
                    }
                    _ => None,
                })
                .expect("visible label")
                .translate(-viewport.min.to_vec2());
            let distance = pixels
                .enumerate_pixels()
                .filter(|(_, _, rgba)| *rgba != background)
                .map(|(x, y, _)| ink.distance_to_pos(egui::pos2(x as f32 + 0.5, y as f32 + 0.5)))
                .reduce(f32::min)
                .expect("visible bonds");
            assert!(distance >= 6.0, "{font_size} pt label has {distance} pt of clearance");
        }
    }

    #[test]
    #[ignore = "requires a wgpu adapter"]
    fn exported_stills_include_automatic_labels_on_transparent_backgrounds() {
        let (mut app, _, _) = wireframe_scene();
        let color = [83, 227, 151];
        let label = app.scene.molecules[0].reps[0].label.as_mut().unwrap();
        label.text = "Ala\n1".into();
        label.font_size = 24.0;
        label.color = color;
        app.camera.background.kind = crate::camera::BgKind::Transparent;
        for raytrace in [false, true] {
            let path = std::env::temp_dir()
                .join(format!("molar-vis-label-test-{}-{raytrace}.png", std::process::id()));
            app.render_to_file(&path, 384, 256, raytrace, 2).unwrap();
            let image = image::open(&path).unwrap().to_rgba8();
            std::fs::remove_file(path).unwrap();
            assert_eq!(image.get_pixel(0, 0).0, [0; 4]);
            let ink = image.pixels().filter(|p| p.0[..3] == color);
            assert!(ink.clone().any(|p| p[3] == 255), "missing opaque label ink");
            assert!(ink.into_iter().any(|p| (1..255).contains(&p[3])), "missing antialiased edge");
        }
    }

    #[test]
    fn manual_anchor_tracks_projected_atom_residue_and_periodic_image() {
        let path =
            std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/pbc_pair.pdb"));
        let mut scene = Scene::default();
        scene.add(crate::data::load(path).unwrap(), &Default::default());
        let mol = &scene.molecules[0];
        let size = egui::vec2(200.0, 100.0);
        let mut rep = Representation::new(RepKind::Vdw);
        rep.sel = Some(mol.data.evaluate("index 0").unwrap().1);
        let center =
            |rep: &Representation, matrix| selection_center(mol, rep, matrix, size).unwrap();
        let identity = glam::Mat4::IDENTITY;
        assert!(center(&rep, identity).distance(egui::pos2(105.0, 30.0)) < 0.001);
        assert!(
            center(&rep, glam::Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2))
                .distance(egui::pos2(60.0, 47.5))
                < 0.001
        );
        rep.periodic.self_img = false;
        rep.periodic.pos = [1, 0, 0];
        assert!(center(&rep, identity).distance(egui::pos2(185.0, 30.0)) < 0.001);
        rep.periodic = Default::default();
        rep.sel = Some(mol.data.evaluate("resid 1").unwrap().1);
        assert!(center(&rep, identity).distance(egui::pos2(140.5, 30.0)) < 0.001);
    }
}
