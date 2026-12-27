//! Render the actual egui controls offscreen with their theme, fonts and preview.
use super::*;
use crate::app::rep_panel::{draw_group_bar, draw_rep_params, draw_traj_bar};
use crate::settings::{AppearanceSettings, ThemeMode};
use eframe::egui_wgpu;

#[test]
#[ignore = "renders the settings review panels into MOLAR_VIS_AUDIT_OUTPUT"]
fn control_review_panels() {
    let dir = std::path::PathBuf::from(std::env::var("MOLAR_VIS_AUDIT_OUTPUT").unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let rs = crate::render::test_gpu();
    let mut preview = SettingsPreview::new(rs.clone());
    let mut material_preview = SettingsPreview::new(rs.clone());
    for (name, width, height, scale, theme) in [
        ("rep", 384, 652, 1.0, ThemeMode::Dark),
        ("narrow", 316, 910, 1.15, ThemeMode::Light),
        ("large", 490, 870, 1.5, ThemeMode::Dark),
        ("lighting", 340, 650, 1.0, ThemeMode::Dark),
        ("lighting-large", 420, 890, 1.3, ThemeMode::Light),
        ("settings", 660, 760, 1.0, ThemeMode::Dark),
        ("interactions", 660, 930, 1.0, ThemeMode::Light),
        ("behavior", 660, 700, 1.0, ThemeMode::Dark),
        ("color", 400, 400, 1.0, ThemeMode::Dark),
        ("camera", 360, 590, 1.0, ThemeMode::Light),
        ("styles", 388, 660, 1.0, ThemeMode::Dark),
    ] {
        let ctx = egui::Context::default();
        crate::theme::apply(
            &ctx,
            &AppearanceSettings {
                theme,
                font_scale: scale,
                ..Default::default()
            },
        );
        let mut settings = Settings::default();
        settings.view.ao.enabled = true;
        settings.view.shadow.enabled = true;
        if name == "lighting" {
            settings.view.ao.strength = Ao::MAX_STRENGTH;
            settings.view.shadow.strength = 1.0;
            settings.view.shadow.softness = 0.1;
        }
        let mut rep = Representation::new(RepKind::Cartoon);
        let mut opts = rep.material.options();
        opts.silhouette.width = 1;
        opts.light.glow = 1.25;
        opts.light.emission = 0.4;
        opts.light.glow_color = [60, 170, 240];
        rep.material = rep.material.with_options(opts);
        let mut traj = Trajectory::default();
        traj.frames = (0..100).map(|_| molar::prelude::State::default()).collect();
        let size = egui::vec2(width as f32, height as f32);
        let mut output = egui::FullOutput::default();
        for _ in 0..5 {
            output.append(ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                },
                |ui| {
                    ui.painter()
                        .rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
                    egui::Frame::NONE.inner_margin(10.0).show(ui, |ui| {
                        ui.set_width(size.x - 20.0);
                        match name {
                            "lighting" | "lighting-large" => {
                                settings_page_view(
                                    ui,
                                    &mut settings.view,
                                    &mut ViewPage::Lighting,
                                    true,
                                    None,
                                    &[],
                                );
                                ui.separator();
                                ui.horizontal(|ui| {
                                    for text in ["Default", "Revert", "Save"] {
                                        let _ = ui.button(text);
                                    }
                                });
                            }
                            "camera" => {
                                settings_page_view(
                                    ui,
                                    &mut settings.view,
                                    &mut ViewPage::Camera,
                                    true,
                                    None,
                                    &[],
                                );
                                ui.separator();
                                settings_page_appearance(ui, &mut settings);
                                ui.separator();
                                settings_page_reps(ui, &mut settings);
                            }
                            "styles" => {
                                for kind in [
                                    RepKind::Vdw,
                                    RepKind::Licorice,
                                    RepKind::BallAndStick,
                                    RepKind::Lines,
                                    RepKind::Surface,
                                ] {
                                    ui.label(bold_name(ui, kind.label()));
                                    crate::app::rep_panel::draw_style_options(
                                        ui,
                                        &mut RepParams::for_kind(kind),
                                    );
                                    ui.separator();
                                }
                            }
                            "settings" => {
                                settings_page_styles(
                                    ui,
                                    &mut settings,
                                    &mut RepKind::Cartoon,
                                    Some(&mut preview),
                                );
                                ui.separator();
                                settings_page_materials(
                                    ui,
                                    &mut settings,
                                    &mut Material::Velvet,
                                    Some(&mut material_preview),
                                );
                            }
                            "behavior" => settings_page_behavior(ui, &mut settings),
                            "interactions" => settings_page_interactions(ui, &mut settings),
                            "color" => {
                                color_picker_contents(
                                    ui,
                                    &mut egui::Color32::from_rgb(44, 175, 60),
                                    None,
                                );
                            }
                            _ => {
                                for (i, tab) in [SettingsTab::Style, SettingsTab::Visuals]
                                    .into_iter()
                                    .enumerate()
                                {
                                    ui.push_id(i, |ui| {
                                        rep.settings_tab = tab;
                                        draw_rep_params(ui, &mut rep, true, None);
                                    });
                                    ui.separator();
                                }
                                draw_group_bar(ui, &vec!["member".to_owned(); 400], 39);
                                ui.separator();
                                if name == "rep" {
                                    draw_traj_bar(ui, &mut traj);
                                }
                            }
                        }
                    });
                },
            ));
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [width, height],
            pixels_per_point: output.pixels_per_point,
        };
        let jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
        let texture = rs.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("review-controls"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: rs.target_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let mut encoder = rs.device.create_command_encoder(&Default::default());
        let mut renderer = rs.renderer.write();
        for (id, delta) in &output.textures_delta.set {
            renderer.update_texture(&rs.device, &rs.queue, *id, delta);
        }
        let commands = renderer.update_buffers(&rs.device, &rs.queue, &mut encoder, &jobs, &screen);
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("review-controls"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            renderer.render(&mut pass.forget_lifetime(), &jobs, &screen);
        }
        drop(renderer);
        rs.queue
            .submit(commands.into_iter().chain([encoder.finish()]));
        let capture =
            preview
                .renderer
                .begin_readback(&rs, &texture, [width, height], [width, height]);
        rs.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        capture
            .read()
            .save(dir.join(format!("{name}.png")))
            .unwrap();
    }
}
