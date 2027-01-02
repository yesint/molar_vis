//! Draw real settings pages without a GPU. Each probe gets a fresh model so a
//! checkbox that changes the layout cannot hide the next widget under test.
use super::*;
use crate::app::{rep_panel::draw_rep_params, settings_dialog::*};

fn frame(
    ctx: &egui::Context,
    draw: &mut impl FnMut(&mut egui::Ui),
    event: Option<egui::Event>,
) -> Vec<Value> {
    let _ = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(740., 1800.),
            )),
            events: event.into_iter().collect(),
            ..Default::default()
        },
        draw,
    );
    let controls = ctx.plugin::<Controls>().lock().inspect(false).unwrap();
    serde_json::from_value(controls).unwrap()
}

fn probe<Model>(
    page: &str,
    setup: impl Fn() -> Model,
    draw: impl Fn(&mut egui::Ui, &mut Model),
) -> usize {
    let ctx = egui::Context::default();
    ctx.add_plugin(Controls::default());
    crate::theme::apply(&ctx, &Default::default());
    let mut initial = setup();
    let mut render = |ui: &mut egui::Ui| draw(ui, &mut initial);
    frame(&ctx, &mut render, None);
    let widgets = frame(&ctx, &mut render, None);
    let mut tested = 0;
    for widget in widgets {
        let id = widget["id"].as_str().unwrap();
        let role = widget["role"].as_str().unwrap();
        if !matches!(role, "Slider" | "SpinButton" | "CheckBox" | "Tab") {
            continue;
        }
        let before = &widget["value"];
        assert!(!before.is_null(), "{page}: no readback for {widget}");
        if widget["enabled"] != true || (role == "Tab" && before == true) {
            continue;
        }
        let (action, value) = if matches!(role, "CheckBox" | "Tab") {
            ("click", None)
        } else {
            let current = before.as_f64().unwrap();
            let min = widget["min"].as_f64().unwrap_or(current - 1.);
            let max = widget["max"].as_f64().unwrap_or(current + 1.);
            if min == max {
                continue;
            }
            let next = if current - min > max - current {
                min
            } else {
                max
            };
            ("set", Some(next))
        };
        let mut model = setup();
        let mut render = |ui: &mut egui::Ui| draw(ui, &mut model);
        frame(&ctx, &mut render, None);
        let event = ctx
            .plugin::<Controls>()
            .lock()
            .event(id, action, value)
            .unwrap_or_else(|e| panic!("{page}: {e}: {widget}"));
        frame(&ctx, &mut render, Some(event));
        let result = frame(&ctx, &mut render, None);
        let after = result
            .iter()
            .find(|c| c["id"] == id)
            .unwrap_or_else(|| panic!("{page}: lost {widget}"));
        if let Some(expected) = value {
            let actual = after["value"].as_f64().expect("missing numeric readback");
            assert!(
                (actual - expected).abs() <= 1e-6 * expected.abs().max(1.0),
                "{page}: requested {expected}, read {actual} for {widget}"
            );
        } else {
            assert_eq!(
                after["value"],
                !before.as_bool().unwrap(),
                "{page}: failed to toggle {widget}"
            );
        }
        tested += 1;
    }
    tested
}

#[test]
fn settings_and_representation_widgets_accept_input_and_report_changes() {
    let mut tested = 0;
    for kind in RepKind::ALL {
        for tab in [
            SettingsTab::Style,
            SettingsTab::Traj,
            SettingsTab::Periodic,
            SettingsTab::Visuals,
            SettingsTab::Color,
        ] {
            tested += probe(
                &format!("{kind:?} {tab:?}"),
                || {
                    let mut rep = Representation::new(kind);
                    rep.settings_tab = tab;
                    rep.color = ColorMethod::Charge;
                    rep
                },
                |ui, rep| {
                    draw_rep_params(ui, rep, true, None);
                },
            );
        }
    }
    for (page, draw) in [
        (
            "appearance",
            settings_page_appearance as fn(&mut egui::Ui, &mut Settings),
        ),
        ("rendering", settings_page_rendering),
        ("representations", settings_page_reps),
        ("behavior", settings_page_behavior),
        ("interactions", settings_page_interactions),
        ("colors", settings_page_colors),
    ] {
        tested += probe(page, Settings::default, draw);
    }
    for page in [ViewPage::Camera, ViewPage::Lighting, ViewPage::Scene] {
        tested += probe(
            &format!("{page:?}"),
            || (Settings::default(), page),
            |ui, (s, active)| {
                settings_page_view(
                    ui,
                    &mut s.view,
                    active,
                    true,
                    None,
                    s.colors.discrete_palette(),
                );
            },
        );
    }
    for kind in RepKind::ALL
        .into_iter()
        .filter(|k| *k != RepKind::Interactions)
    {
        tested += probe(
            &format!("style defaults {kind:?}"),
            Settings::default,
            |ui, s| {
                let mut active = kind;
                settings_page_styles(ui, s, &mut active, None);
            },
        );
    }
    for material in Material::ALL {
        tested += probe(material.label(), Settings::default, |ui, s| {
            let mut active = material;
            settings_page_materials(ui, s, &mut active, None);
        });
    }
    println!("{tested} widget round trips");
    assert!(tested > 0);
}
