//! Screen-space annotation snapshot attached to one image or movie-frame readback.
use super::label_masks::LabelMasks;
use crate::{
    labels::{Label, LabelPosition, selection_center},
    scene::{RepId, Scene},
};
use egui::{Pos2, Rect, Vec2};
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
pub(super) struct CaptureLabelPool(Arc<Mutex<Option<Resources>>>);

struct Resources {
    ctx: egui::Context,
    masks: LabelMasks,
}

struct Owner {
    id: RepId,
    label: Label,
    center_px: Option<Pos2>,
}

pub(super) struct CaptureLabels {
    owners: Vec<Owner>,
    pixels_per_point: f32,
    resources: Resources,
    pool: CaptureLabelPool,
}

impl CaptureLabels {
    pub(super) fn snapshot(
        pool: Option<&CaptureLabelPool>,
        scene: &Scene,
        vp: glam::Mat4,
        out: [u32; 2],
    ) -> Option<Self> {
        let size = Vec2::new(out[0] as f32, out[1] as f32);
        let mut owners = Vec::new();
        for mol in scene.molecules.iter().filter(|m| m.visible) {
            for rep in mol.reps.iter().filter(|r| r.visible) {
                let Some(label) = &rep.label else { continue };
                let center_px = match label.position {
                    LabelPosition::Manual { .. } => selection_center(mol, rep, vp, size),
                    LabelPosition::Automatic { .. } => None,
                };
                owners.push(Owner { id: rep.id, label: label.clone(), center_px });
            }
        }
        if owners.is_empty() {
            return None;
        }
        // Stable ordering reserves manual rectangles first, just as in the viewport.
        owners.sort_by_key(|owner| matches!(owner.label.position, LabelPosition::Automatic { .. }));
        let pool = pool.cloned().unwrap_or_default();
        let resources = pool.0.lock().unwrap().take().unwrap_or_else(|| {
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx, &Default::default());
            Resources { ctx, masks: Default::default() }
        });
        Some(Self { owners, pixels_per_point: 1.0, resources, pool })
    }

    pub(super) fn masks(&mut self) -> &mut LabelMasks {
        &mut self.resources.masks
    }
    pub(super) fn ready(&self) -> bool {
        self.resources.masks.maps_ready()
    }
    pub(super) fn set_scale(&mut self, scale: f32) {
        self.pixels_per_point = scale;
    }

    pub(super) fn paint(mut self, image: &mut image::RgbaImage) {
        self.resources.masks.collect_ready();
        let ppp = self.pixels_per_point;
        let size = Vec2::new(image.width() as f32, image.height() as f32) / ppp;
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
            Some(ppp);
        let mut placed = Vec::new();
        let _ = self.resources.ctx.run_ui(input, |ui| {
            placed.clear();
            let mut occupied = Vec::new();
            for owner in &self.owners {
                let (galley, _, bounds) = owner.label.layout(ui.painter());
                let Some(rect) = owner.label.position.place(
                    size,
                    bounds.size(),
                    &occupied,
                    self.resources.masks.get(&owner.id),
                    || owner.center_px.map(|p| p / ppp),
                ) else {
                    continue;
                };
                occupied.push(rect.expand(4.0));
                placed.push((rect.min - bounds.min, galley, owner.label.color));
            }
        });
        if !placed.is_empty() {
            let atlas = self.resources.ctx.fonts(|f| f.image());
            for (origin, galley, color) in placed {
                paint_galley(image, &atlas, &galley, (origin * ppp).round(), ppp, color);
            }
        }
        *self.pool.0.lock().unwrap() = Some(self.resources);
    }
}

/// Composite egui's pixel-aligned glyphs over the straight-alpha export image.
fn paint_galley(
    image: &mut image::RgbaImage,
    atlas: &egui::ColorImage,
    galley: &egui::Galley,
    origin_px: Vec2,
    ppp: f32,
    rgb: [u8; 3],
) {
    use image::Pixel;
    for row in &galley.rows {
        for glyph in &row.glyphs {
            let uv = glyph.uv_rect;
            if uv.is_nothing() {
                continue;
            }
            // egui snaps the glyph quad and galley origin to device pixels.
            let vertex = row.visuals.mesh.vertices[glyph.first_vertex as usize];
            let xy = origin_px + (row.pos.to_vec2() + vertex.pos.to_vec2()) * ppp;
            let [left, top] = [xy.x.round() as i32, xy.y.round() as i32];
            for (dy, v) in (uv.min[1]..uv.max[1]).enumerate() {
                let y = top + dy as i32;
                if !(0..image.height() as i32).contains(&y) {
                    continue;
                }
                for (dx, u) in (uv.min[0]..uv.max[0]).enumerate() {
                    let x = left + dx as i32;
                    if !(0..image.width() as i32).contains(&x) {
                        continue;
                    }
                    let alpha = atlas[(u as usize, v as usize)].a();
                    if alpha != 0 {
                        image
                            .get_pixel_mut(x as u32, y as u32)
                            .blend(&image::Rgba([rgb[0], rgb[1], rgb[2], alpha]));
                    }
                }
            }
        }
    }
}
