//! A common horizontal slider and a fixed-width, editable spin box.
use super::{dropdown_height, max_label_width};
use egui::{Align, Layout, Response, Ui, Widget, emath::Numeric};
use std::ops::RangeInclusive;

const GAP: f32 = 2.0;
const TRACK_GAP: f32 = 6.0;
const MIN_TRACK: f32 = 52.0;
const LABEL_GAP: f32 = 8.0;

pub(in crate::app) struct ValueSlider<'a, T> {
    value: &'a mut T,
    range: RangeInclusive<T>,
    step: f64,
    width: f32,
}

impl<'a, T: Numeric> ValueSlider<'a, T> {
    pub(in crate::app) fn new(value: &'a mut T, range: RangeInclusive<T>) -> Self {
        let span = range.end().to_f64() - range.start().to_f64();
        let step = if T::INTEGRAL || span >= 30.0 {
            1.0
        } else if span < 0.5 {
            0.001
        } else if span <= 5.0 {
            0.01
        } else {
            0.1
        };
        Self {
            value,
            range,
            step,
            width: 220.0,
        }
    }

    pub(in crate::app) fn step(mut self, step: f64) -> Self {
        self.step = step;
        self
    }

    pub(in crate::app) fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }
}

fn edit_widths(ui: &Ui) -> (f32, f32) {
    // All values up to five characters, including the decimal point and sign,
    // have the same box. Measure the actual number font at the current scale.
    let font = ui.style().drag_value_text_style.resolve(ui.style());
    let width = ui
        .painter()
        .layout_no_wrap("0.000".into(), font, ui.visuals().text_color())
        .size()
        .x;
    (
        (width + 10.0).ceil().max(48.0),
        (dropdown_height(ui) * 0.8).ceil().max(18.0),
    )
}

fn editor_width(ui: &Ui) -> f32 {
    let (value, button) = edit_widths(ui);
    value + 2.0 * (button + GAP)
}

fn step_button(ui: &mut Ui, width: f32, enabled: bool, increase: bool) -> bool {
    let size = egui::vec2(width, ui.spacing().interact_size.y);
    let response = ui.add_enabled(enabled, egui::Button::new("").min_size(size));
    super::control_info(&response, if increase { "Increase" } else { "Decrease" }, None, None);
    let ink = ui.style().interact(&response).text_color();
    let ink = if enabled {
        ink
    } else {
        ink.gamma_multiply(0.45)
    };
    let center = response.rect.center();
    let radius = width * 0.22;
    let stroke = egui::Stroke::new(1.5_f32, ink);
    ui.painter()
        .hline(center.x - radius..=center.x + radius, center.y, stroke);
    if increase {
        ui.painter()
            .vline(center.x, center.y - radius..=center.y + radius, stroke);
    }
    response
        .on_hover_text(if increase { "Increase" } else { "Decrease" })
        .clicked()
}

fn spin_editor<T: Numeric>(
    ui: &mut Ui,
    value: &mut T,
    range: RangeInclusive<T>,
    step: f64,
    decimals: Option<usize>,
) {
    let (field, button) = edit_widths(ui);
    let (min, max) = (*range.start(), *range.end());
    ui.spacing_mut().item_spacing.x = GAP;
    ui.spacing_mut().button_padding.x = 2.0;
    let advance = |value: &mut T, delta: f64| {
        let mut next = value.to_f64() + delta;
        if let Some(places) = decimals {
            next = egui::emath::round_to_decimals(next, places);
        }
        *value = T::from_f64(next.clamp(min.to_f64(), max.to_f64()));
    };
    if step_button(ui, button, *value > min, false) {
        advance(value, -step);
    }
    ui.allocate_ui_with_layout(
        egui::vec2(field, ui.spacing().interact_size.y),
        Layout::centered_and_justified(egui::Direction::LeftToRight),
        |ui| {
            ui.spacing_mut().interact_size.x = field;
            ui.set_clip_rect(ui.clip_rect().intersect(ui.max_rect()));
            let mut editor = egui::DragValue::new(value)
                .range(range)
                .clamp_existing_to_range(false)
                .speed(step);
            if let Some(places) = decimals {
                editor = editor.fixed_decimals(places);
            }
            ui.add(editor);
        },
    );
    if step_button(ui, button, *value < max, true) {
        advance(value, step);
    }
}

pub(in crate::app) fn spin_value<T: Numeric>(
    ui: &mut Ui,
    value: &mut T,
    range: RangeInclusive<T>,
) -> bool {
    let before = *value;
    ui.allocate_ui_with_layout(
        egui::vec2(editor_width(ui), dropdown_height(ui)),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.spacing_mut().interact_size.y = dropdown_height(ui);
            spin_editor(ui, value, range, 1.0, None);
        },
    );
    *value != before
}

impl<T: Numeric> Widget for ValueSlider<'_, T> {
    fn ui(self, ui: &mut Ui) -> Response {
        let before = *self.value;
        let width = self.width;
        let track = (width - editor_width(ui) - TRACK_GAP).max(28.0);
        let height = dropdown_height(ui);
        let decimals = (-self.step.log10()).ceil().max(0.0) as usize;
        let mut response = ui
            .allocate_ui_with_layout(
                egui::vec2(width, height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().interact_size.y = height;
                    ui.spacing_mut().slider_width = track;
                    ui.spacing_mut().item_spacing.x = TRACK_GAP;
                    let rail = ui.add(
                        egui::Slider::new(self.value, self.range.clone())
                            .show_value(false)
                            .step_by(self.step)
                            .fixed_decimals(decimals)
                            .clamping(egui::SliderClamping::Edits),
                    );
                    spin_editor(ui, self.value, self.range, self.step, Some(decimals));
                    rail
                },
            )
            .inner;
        if *self.value != before {
            response.mark_changed();
        }
        response
    }
}

/// A shared label column and slider width for a set of related controls.
/// If a panel becomes too narrow, put all labels above their controls together.
#[derive(Clone, Copy)]
pub(in crate::app) struct SliderRows {
    label: f32,
    width: f32,
    stacked: bool,
}

impl SliderRows {
    pub(in crate::app) fn new(ui: &Ui, widest: &str) -> Self {
        Self::with_width(ui, widest, ui.available_width())
    }

    pub(in crate::app) fn with_width(ui: &Ui, widest: &str, width: f32) -> Self {
        let label = max_label_width(ui, std::iter::once(widest)).ceil();
        let width = width.max(editor_width(ui) + TRACK_GAP + 28.0);
        let available = width - label - LABEL_GAP;
        let stacked = available < MIN_TRACK + TRACK_GAP + editor_width(ui);
        let width = if stacked { width } else { available };
        Self {
            label,
            width: width.min(310.0),
            stacked,
        }
    }

    pub(in crate::app) fn control<R>(
        self,
        ui: &mut Ui,
        label: &str,
        add: impl FnOnce(&mut Ui, f32) -> R,
    ) -> R {
        let height = dropdown_height(ui);
        if self.stacked {
            ui.label(label);
            return add(ui, self.width);
        }
        let row = egui::vec2(self.label + LABEL_GAP + self.width, height);
        ui.allocate_ui_with_layout(row, Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().interact_size.y = height;
            ui.spacing_mut().item_spacing.x = LABEL_GAP;
            ui.allocate_ui_with_layout(
                egui::vec2(self.label, height),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_size(egui::vec2(self.label, height));
                    ui.label(label);
                },
            );
            add(ui, self.width)
        })
        .inner
    }

    pub(in crate::app) fn row<T: Numeric>(
        self,
        ui: &mut Ui,
        label: &str,
        slider: ValueSlider<'_, T>,
    ) -> Response {
        let response = self.control(ui, label, |ui, width| ui.add(slider.width(width)));
        super::control_info(&response, label, None, None);
        response
    }

    /// Show help on both the label and the track. The step buttons keep their own tips.
    pub(in crate::app) fn row_with_tooltip<T: Numeric>(
        self,
        ui: &mut Ui,
        label: &str,
        slider: ValueSlider<'_, T>,
        help: &str,
    ) -> Response {
        let row = ui.scope(|ui| {
            ui.style_mut().interaction.selectable_labels = false;
            self.row(ui, label, slider)
        });
        (row.response | row.inner).on_hover_text(help)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{AppearanceSettings, ThemeMode};

    #[test]
    fn spin_buttons_step_and_clamp_and_disabled_rows_do_not_edit() {
        let ctx = egui::Context::default();
        crate::theme::apply(&ctx, &Default::default());
        let frame = |value: &mut f32, enabled, events| {
            let mut changed = false;
            let output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    changed = ui
                        .add_enabled(enabled, ValueSlider::new(value, 0.02..=0.08))
                        .changed();
                },
            );
            (output, changed)
        };
        let mut value = 0.079;
        let out = frame(&mut value, true, vec![]).0;
        let field = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "0.079" => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            })
            .unwrap();
        let click = |value: &mut f32, enabled, x| {
            let pos = field + egui::vec2(x, 0.0);
            // Hit testing uses the previous frame's enabled state.
            let _ = frame(value, enabled, vec![egui::Event::PointerMoved(pos)]);
            let mut changed = false;
            for pressed in [true, false] {
                changed |= frame(
                    value,
                    enabled,
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                )
                .1;
            }
            changed
        };
        let (left, right) = (-38.0, 38.0);
        assert!(click(&mut value, true, right));
        assert_eq!(value, 0.080);
        assert!(!click(&mut value, true, right));
        assert!(!click(&mut value, false, left));
        assert!(click(&mut value, true, left));
        assert_eq!(value, 0.079);
        value = 0.020;
        assert!(!click(&mut value, true, left));
        assert!(click(&mut value, true, right));
        assert_eq!(value, 0.021);
    }

    #[test]
    fn slider_columns_align_at_different_scales_and_panel_widths() {
        for theme in [ThemeMode::Dark, ThemeMode::Light] {
            for (width, font_scale) in [(400.0, 1.0), (300.0, 1.15), (460.0, 1.5)] {
                let ctx = egui::Context::default();
                crate::theme::apply(
                    &ctx,
                    &AppearanceSettings {
                        theme,
                        font_scale,
                        ..Default::default()
                    },
                );
                let mut rails = Vec::new();
                let (mut value, mut count) = (0.03f32, 12u32);
                let out = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, 320.0),
                        )),
                        ..Default::default()
                    },
                    |ui| {
                        let rows = SliderRows::new(ui, "Ribbon thickness (nm)");
                        rails.clear();
                        rails.push(
                            rows.row(
                                ui,
                                "Ribbon thickness (nm)",
                                ValueSlider::new(&mut value, 0.02..=0.10),
                            )
                            .rect,
                        );
                        rails.push(
                            rows.row(ui, "Subdivisions", ValueSlider::new(&mut count, 4..=24))
                                .rect,
                        );
                        assert!(
                            ui.min_rect().right() <= width + 0.5,
                            "overhang at {width} {font_scale}"
                        );
                    },
                );
                assert_eq!(rails[0].x_range(), rails[1].x_range());
                let fields: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) if matches!(t.galley.text(), "0.030" | "12") => {
                            Some(t.pos + t.galley.size() * 0.5)
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(fields.len(), 2);
                assert!((fields[0].x - fields[1].x).abs() <= 1.0);
                for (field, rail) in fields.iter().zip(rails) {
                    assert!((field.y - rail.center().y).abs() <= 1.0);
                }
            }
        }
    }
}
