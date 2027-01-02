//! Style / color / material pickers and their icon + preview painters.
use super::*;
use super::widgets::*;

/// Split spare row width between the dropdowns, using all option labels so a
/// selection change does not move its neighbors.
pub(super) fn representation_picker_widths(ui: &egui::Ui) -> [f32; 3] {
    let labels = [
        max_label_width(ui, RepKind::ALL.iter().map(|kind| kind.label())),
        max_label_width(ui, ColorMethod::ALL.iter().map(|method| method.label())),
        max_label_width(ui, Material::ALL.iter().map(|material| material.label())),
    ];
    let ranges = labels.map(|label| picker_width_range(ui, label));
    let compact: f32 = ranges.iter().map(|range| range.0).sum();
    let growth: f32 = ranges.iter().map(|range| range.1 - range.0).sum();
    let available = ui.available_width() - 2.0 * ui.spacing().item_spacing.x;
    let fraction = if growth > 0.0 { ((available - compact) / growth).clamp(0.0, 1.0) } else { 0.0 };
    ranges.map(|(compact, full)| compact + (full - compact) * fraction)
}


/// Draw a small vector icon depicting a representation style into `rect`.
pub(super) fn paint_style_icon(painter: &egui::Painter, rect: egui::Rect, kind: RepKind, color: egui::Color32) {
    use egui::{Pos2, Stroke, Vec2};
    let c = rect.center();
    let r = rect.height() * 0.5;
    let hw = rect.width() * 0.5;
    match kind {
        RepKind::Vdw => {
            painter.circle_filled(c, r * 0.9, color);
        }
        RepKind::BallAndStick => {
            let off = Vec2::new(hw * 0.6, 0.0);
            painter.line_segment([c - off, c + off], Stroke::new(r * 0.5, color));
            painter.circle_filled(c - off, r * 0.45, color);
            painter.circle_filled(c + off, r * 0.45, color);
        }
        RepKind::Licorice => {
            let off = Vec2::new(hw * 0.55, 0.0);
            let rod = r * 0.55;
            painter.line_segment([c - off, c + off], Stroke::new(rod * 2.0, color));
            painter.circle_filled(c - off, rod, color);
            painter.circle_filled(c + off, rod, color);
        }
        RepKind::Lines => {
            // An irregular squiggle (uneven node spacing + heights), so it reads
            // as a hand-drawn line rather than a regular "M"/"W".
            let s = Stroke::new(1.5_f32, color);
            let nodes = [
                (-0.95_f32, 0.30_f32),
                (-0.55, -0.50),
                (-0.10, 0.10),
                (0.35, -0.30),
                (0.62, 0.45),
                (0.95, -0.15),
            ];
            let pts: Vec<Pos2> = nodes
                .iter()
                .map(|&(x, y)| Pos2::new(c.x + x * hw, c.y + y * r))
                .collect();
            for seg in pts.windows(2) {
                painter.line_segment([seg[0], seg[1]], s);
            }
        }
        RepKind::Cartoon => {
            // A flat β-arrow: rectangular body + triangular head.
            let bh = r * 0.42;
            let x0 = c.x - hw * 0.92;
            let xbody = c.x + hw * 0.15;
            painter.rect_filled(
                egui::Rect::from_min_max(Pos2::new(x0, c.y - bh), Pos2::new(xbody, c.y + bh)),
                0.0,
                color,
            );
            let head = vec![
                Pos2::new(xbody, c.y - bh * 2.0),
                Pos2::new(c.x + hw * 0.92, c.y),
                Pos2::new(xbody, c.y + bh * 2.0),
            ];
            painter.add(egui::Shape::convex_polygon(head, color, Stroke::NONE));
        }
        RepKind::Surface => {
            // A blob: three overlapping circles that fuse into one smooth outline.
            painter.circle_filled(c - Vec2::new(hw * 0.42, -r * 0.10), r * 0.62, color);
            painter.circle_filled(c + Vec2::new(hw * 0.40, r * 0.18), r * 0.58, color);
            painter.circle_filled(c + Vec2::new(hw * 0.02, -r * 0.30), r * 0.50, color);
        }
        RepKind::Interactions => {
            // Two atoms joined by a green dashed line (the H-bond dash color).
            let off = Vec2::new(hw * 0.62, 0.0);
            let a = c - off;
            let b = c + off;
            painter.circle_filled(a, r * 0.4, color);
            painter.circle_filled(b, r * 0.4, color);
            let dash = egui::Color32::from_rgb(70, 200, 90);
            let s = Stroke::new(1.6_f32, dash);
            // Three dashes along the segment between the atoms.
            for k in 0..3 {
                let t0 = 0.18 + k as f32 * 0.24;
                let t1 = t0 + 0.14;
                painter.line_segment([a.lerp(b, t0), a.lerp(b, t1)], s);
            }
        }
    }
}

/// A clickable icon+label row inside the style dropdown. Returns true if clicked.
pub(super) fn style_option(ui: &mut egui::Ui, kind: RepKind, selected: bool) -> bool {
    let width = max_label_width(ui, RepKind::ALL.iter().map(|kind| kind.label())) + 46.0;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, dropdown_height(ui)), egui::Sense::click());
    if selected || resp.hovered() {
        ui.painter()
            .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let color = ui.visuals().text_color();
    let icon_rect =
        egui::Rect::from_center_size(egui::pos2(rect.left() + 17.0, rect.center().y), egui::vec2(26.0, 18.0));
    paint_style_icon(ui.painter(), icon_rect, kind, color);
    ui.painter().text(
        egui::pos2(icon_rect.right() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        kind.label(),
        egui::TextStyle::Button.resolve(ui.style()),
        color,
    );
    resp.clicked()
}

/// A drawn style-icon + label button that opens a dropdown of style options. When the
/// rep is switched **to** Interactions from another style, returns a clone of the rep in
/// its *old* style (still visible) so the caller can keep the molecule's current look —
/// an Interactions rep only draws contact lines, so switching in place would hide it.
pub(super) fn style_picker(ui: &mut egui::Ui, rep: &mut Representation, defaults: &RepDefaults) -> Option<Representation> {
    let color = ui.visuals().text_color();
    let kind = rep.kind;
    let label_width = max_label_width(ui, RepKind::ALL.iter().map(|kind| kind.label()));
    let resp = picker_button(ui, kind.label(), label_width, |p, r| paint_style_icon(p, r, kind, color));
    control_info(&resp, "Style", Some(kind.label()), Some("style"));
    if std::env::var("MOLAR_VIS_DEBUG_MENU").as_deref() == Ok("style") {
        egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&resp));
    }

    let mut cloned_old = None;
    egui::Popup::menu(&resp).show(|ui| {
        for kind in RepKind::ALL {
            if style_option(ui, kind, kind == rep.kind) {
                if kind == RepKind::Interactions && rep.kind != RepKind::Interactions {
                    cloned_old = Some(rep.duplicate());
                    // The label stays with the copy that still draws the original selection.
                    rep.label = None;
                }
                rep.set_style(defaults.style_params(kind));
                // Interactions needs its Partner picker + Settings button visible, so
                // auto-expand the rep's params panel when it's chosen.
                if kind == RepKind::Interactions {
                    rep.params_open = true;
                }
                ui.close();
            }
        }
    });
    cloned_old
}

/// Draw a small icon depicting a color scheme into `rect`.
///
/// The **molecular** colours a scheme depicts (CPK elements, the rainbow and charge ramps) are
/// fixed — they're what the 3D view paints, so the icon must show them verbatim. What adapts to
/// the theme is everything *around* them: `ink` is the panel's text colour, from which the
/// icons' structural strokes (the ResId backbone) and the hairline that outlines each filled
/// swatch are derived. That hairline is what keeps a pale colour (carbon grey, the charge ramp's
/// white centre) from dissolving into a light panel, and a dark one from dissolving into a dark
/// panel, without repainting the chemistry.
pub(super) fn paint_color_icon(painter: &egui::Painter, rect: egui::Rect, method: ColorMethod, ink: egui::Color32) {
    use crate::color;
    use egui::{pos2, Color32, Stroke};
    let rgb4 = |c: [u8; 4]| Color32::from_rgb(c[0], c[1], c[2]);
    // A hairline in the panel's own ink, faint enough to read as an edge and not as a drawn
    // outline. `gamma_multiply` fades toward transparent, so it blends with whatever is behind.
    let hair = Stroke::new(1.0_f32, ink.gamma_multiply(0.5));
    let outline_circle = |c: egui::Pos2, r: f32| painter.circle_stroke(c, r, hair);
    let outline_rect =
        |r: egui::Rect, rounding: f32| painter.rect_stroke(r, rounding, hair, egui::StrokeKind::Inside);
    // Fill `rect` with a rainbow gradient (background for text-on-rainbow icons).
    let rainbow_bg = || {
        let n = 14usize;
        let w = rect.width() / n as f32;
        for i in 0..n {
            let c = color::rainbow(i as f32 / (n - 1) as f32);
            let x0 = rect.left() + i as f32 * w;
            painter.rect_filled(
                egui::Rect::from_min_max(pos2(x0, rect.top()), pos2(x0 + w + 1.0, rect.bottom())),
                0.0,
                Color32::from_rgb(c[0], c[1], c[2]),
            );
        }
        painter.rect_stroke(rect, 0.0, hair, egui::StrokeKind::Inside);
    };

    match method {
        ColorMethod::Element => {
            // CPK dots: carbon (grey), oxygen (red), nitrogen (blue).
            let r = rect.height() * 0.22;
            let y = rect.center().y;
            let w = rect.width();
            for (k, an) in [0.22_f32, 0.5, 0.78].iter().zip([6u8, 8, 7]) {
                let c = pos2(rect.left() + k * w, y);
                painter.circle_filled(c, r, rgb4(color::element_color(an)));
                outline_circle(c, r);
            }
        }
        ColorMethod::Chain => {
            // Interlocking colored chain links.
            let r = rect.height() * 0.34;
            let y = rect.center().y;
            let cols = [color::PALETTE[0], color::PALETTE[6], color::PALETTE[2]];
            let step = (rect.width() - r * 2.0) / (cols.len() as f32 - 1.0).max(1.0);
            for (i, c) in cols.iter().enumerate() {
                let x = rect.left() + r + step * i as f32;
                painter.circle_stroke(pos2(x, y), r, Stroke::new(2.0_f32, rgb4(*c)));
            }
        }
        ColorMethod::ResId => {
            // A backbone (horizontal line) with two residues hanging off it: one
            // up-left, one down-right, each a different color (color-by-residue).
            let line = Stroke::new(1.5_f32, ink.gamma_multiply(0.85));
            let mid = rect.center().y;
            painter.line_segment(
                [pos2(rect.left() + 2.0, mid), pos2(rect.right() - 2.0, mid)],
                line,
            );
            let x1 = rect.left() + rect.width() * 0.33;
            let top = rect.top() + 2.5;
            painter.line_segment([pos2(x1, mid), pos2(x1, top)], line);
            painter.circle_filled(pos2(x1, top), 2.6, rgb4(color::PALETTE[0]));
            outline_circle(pos2(x1, top), 2.6);
            let x2 = rect.left() + rect.width() * 0.67;
            let bot = rect.bottom() - 2.5;
            painter.line_segment([pos2(x2, mid), pos2(x2, bot)], line);
            painter.circle_filled(pos2(x2, bot), 2.6, rgb4(color::PALETTE[3]));
            outline_circle(pos2(x2, bot), 2.6);
        }
        ColorMethod::ResName => {
            // "ALA" on a rainbow background.
            rainbow_bg();
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "ALA",
                egui::FontId::proportional(9.0),
                Color32::BLACK,
            );
        }
        ColorMethod::Index => {
            // "123" with each digit a different (rainbow) color.
            let digits = ["1", "2", "3"];
            let ts = [0.0_f32, 0.45, 0.85];
            let w = rect.width() / 3.0;
            for i in 0..3 {
                painter.text(
                    pos2(rect.left() + w * (i as f32 + 0.5), rect.center().y),
                    egui::Align2::CENTER_CENTER,
                    digits[i],
                    egui::FontId::proportional(12.0),
                    rgb4(color::Gradient::default().sample(ts[i])),
                );
            }
        }
        ColorMethod::Beta => {
            let gradient = color::Gradient::default();
            for i in 0..14 {
                let x = rect.left() + rect.width() * i as f32 / 14.0;
                painter.rect_filled(egui::Rect::from_min_max(pos2(x, rect.top()), pos2(x + rect.width() / 14.0 + 1.0, rect.bottom())), 0.0, rgb4(gradient.sample(i as f32 / 13.0)));
            }
            outline_rect(rect, 0.0);
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "B",
                egui::FontId::proportional(12.0),
                Color32::BLACK,
            );
        }
        ColorMethod::SecStruct => {
            // A ribbon: magenta helix body + yellow sheet arrowhead.
            let mid = rect.center().y;
            let h = rect.height() * 0.26;
            let x0 = rect.left() + 1.0;
            let xbody = rect.left() + rect.width() * 0.58;
            painter.rect_filled(
                egui::Rect::from_min_max(pos2(x0, mid - h), pos2(xbody, mid + h)),
                0.0,
                Color32::from_rgb(233, 43, 142),
            );
            let head = vec![
                pos2(xbody, mid - h * 2.0),
                pos2(rect.right() - 1.0, mid),
                pos2(xbody, mid + h * 2.0),
            ];
            painter.add(egui::Shape::convex_polygon(
                head,
                Color32::from_rgb(255, 200, 40),
                hair,
            ));
        }
        ColorMethod::Charge => {
            // The diverging blue-white-red charge ramp, with its signs at the poles.
            let bar = rect.shrink2(egui::vec2(1.0, rect.height() * 0.22));
            let n = 24;
            for i in 0..n {
                // Sample across [-1, 1] so both poles and the white centre show.
                let t = (i as f32 / (n - 1) as f32) * 2.0 - 1.0;
                let x0 = bar.left() + bar.width() * (i as f32 / n as f32);
                let x1 = bar.left() + bar.width() * ((i + 1) as f32 / n as f32);
                painter.rect_filled(
                    egui::Rect::from_min_max(pos2(x0, bar.top()), pos2(x1, bar.bottom())),
                    0.0,
                    rgb4(color::charge_ramp(t)),
                );
            }
            outline_rect(bar, 0.0);
            let font = egui::FontId::proportional(10.0);
            painter.text(
                pos2(bar.left() + 3.0, bar.center().y),
                egui::Align2::LEFT_CENTER,
                "−",
                font.clone(),
                Color32::BLACK,
            );
            painter.text(
                pos2(bar.right() - 3.0, bar.center().y),
                egui::Align2::RIGHT_CENTER,
                "+",
                font,
                Color32::BLACK,
            );
        }
        ColorMethod::Solid(c) => {
            // A filled swatch of the chosen color, with a subtle border.
            let sw = rect.shrink(2.0);
            painter.rect_filled(sw, 2.0, rgb4(c));
            outline_rect(sw, 2.0);
        }
    }
}

/// A clickable icon+label row inside the color dropdown. Returns its `Response`.
/// When `arrow` is set it draws a right-pointing submenu indicator (used for the
/// `Solid` row, which opens the color submenu).
pub(super) fn color_option(ui: &mut egui::Ui, method: ColorMethod, selected: bool, arrow: bool) -> egui::Response {
    let width = max_label_width(ui, ColorMethod::ALL.iter().map(|method| method.label()))
        + 46.0 + ui.spacing().icon_width;
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(width, dropdown_height(ui)), egui::Sense::click());
    if selected || resp.hovered() {
        ui.painter()
            .rect_filled(rect, 3.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    let icon_rect =
        egui::Rect::from_center_size(egui::pos2(rect.left() + 17.0, rect.center().y), egui::vec2(26.0, 18.0));
    paint_color_icon(ui.painter(), icon_rect, method, ui.visuals().text_color());
    ui.painter().text(
        egui::pos2(icon_rect.right() + 8.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        method.label(),
        egui::TextStyle::Button.resolve(ui.style()),
        ui.visuals().text_color(),
    );
    if arrow {
        ui.painter().text(
            egui::pos2(rect.right() - 8.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "⏵",
            egui::FontId::proportional(13.0),
            ui.visuals().weak_text_color(),
        );
    }
    resp
}

/// The current solid color, or the default if the rep isn't colored by Solid.
pub(super) fn current_solid(method: ColorMethod) -> [u8; 4] {
    match method {
        ColorMethod::Solid(c) => c,
        _ => crate::color::DEFAULT_SOLID,
    }
}

/// A drawn color-scheme icon + label button that opens a dropdown of options.
/// The built-in schemes pick-and-close; **`Solid` opens a submenu** with a grid of
/// preset swatches and a full color picker (changes are undoable like any other
/// coloring change).
pub(super) fn color_picker(ui: &mut egui::Ui, rep: &mut Representation) {
    use egui::containers::menu::{MenuConfig, SubMenu};
    let method = rep.color;
    let ink = ui.visuals().text_color();
    let label_width = max_label_width(ui, ColorMethod::ALL.iter().map(|method| method.label()));
    let resp = picker_button(ui, method.label(), label_width, |p, r| paint_color_icon(p, r, method, ink));
    control_info(&resp, "Color", Some(method.label()), Some("color"));

    egui::Popup::menu(&resp).show(|ui| {
        // The built-in per-atom schemes: pick one and close.
        for m in ColorMethod::ALL {
            if matches!(m, ColorMethod::Solid(_)) {
                continue;
            }
            if color_option(ui, m, m == rep.color, false).clicked() {
                rep.color = m;
                rep.geom_dirty = true;
                ui.close();
            }
        }
        // Solid: a submenu with a preset-swatch grid + a full color picker.
        let active = matches!(rep.color, ColorMethod::Solid(_));
        let header = color_option(ui, ColorMethod::Solid(current_solid(rep.color)), active, true);
        SubMenu::new()
            // Keep the picker usable: clicking inside (e.g. the SV square) must
            // not close the menu — only clicking outside dismisses it.
            .config(MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
            .show(ui, &header, |ui| {
                let mut cur = current_solid(rep.color);
                let mut col = egui::Color32::from_rgb(cur[0], cur[1], cur[2]);
                if super::widgets::color_picker_with_palette(
                    ui,
                    &mut col,
                    rep.color_preferences.discrete_palette(),
                ) {
                    cur = [col.r(), col.g(), col.b(), 255];
                    rep.color = ColorMethod::Solid(cur);
                    rep.geom_dirty = true;
                }
            });
    });
}

/// Draw a small icon depicting a material: a shaded sphere whose opacity mirrors
/// the material's, with a specular highlight whose size tracks shininess.
/// Blinn-Phong shade of a surface point (screen-space unit normal `n`, +y down) for
/// a material preview — mirrors the lit shaders' model: `base·(amb + dif·N·L) +
/// spec·(N·H)^exp`, white highlight, plus the silhouette `outline` (grazing-rim
/// darkening) and the material `opacity` as alpha.
pub(super) fn preview_shade(
    n: glam::Vec3,
    base: glam::Vec3,
    p: &MaterialParams,
    light: glam::Vec3,
    half: glam::Vec3,
    exp: f32,
    alpha: f32,
) -> egui::Color32 {
    // The painter uses screen-space normals. The default preview rig, like
    // the renderer, uses eye space with positive y pointing up.
    let n = glam::vec3(n.x, -n.y, n.z);
    let col = match p.shading {
        crate::material::Shading::FlatOutline => {
            let width = p.outline_width.max(0.001);
            let t = ((n.z.abs() - width * 0.7) / (width * 0.3)).clamp(0.0, 1.0);
            let ink = 1.0 - t * t * (3.0 - 2.0 * t);
            base.lerp(glam::Vec3::splat(0.045), ink * p.outline)
        }
        crate::material::Shading::MolecularNodes =>
            crate::material::shade_molecular_nodes(base, n, glam::Vec3::Z, p),
        crate::material::Shading::Velvet =>
            crate::material::shade_velvet(base, n, glam::Vec3::Z, p),
        crate::material::Shading::Classic => {
            let ndl = n.dot(light).max(0.0);
            let ndh = n.dot(half).max(0.0);
            let rig = crate::camera::Lighting::default();
            let fill = n.dot(crate::camera::Lighting::fill_axis()).max(0.0) * rig.fill;
            let diff = p.ambient + p.diffuse * (ndl * rig.intensity + fill);
            let t = (ndl / 0.12).clamp(0.0, 1.0);
            let spec = rig.intensity * p.specular.powi(2) / 0.3 * ndh.powf(exp) * t * t * (3.0 - 2.0 * t);
            let rim = (1.0 - n.z.max(0.0)).powi(2);
            (base * diff + glam::Vec3::splat(spec)) * (1.0 - p.outline * 0.9 * rim)
        }
    };
    let col = col.clamp(glam::Vec3::ZERO, glam::Vec3::ONE);
    egui::Color32::from_rgba_unmultiplied(
        (col.x * 255.0) as u8,
        (col.y * 255.0) as u8,
        (col.z * 255.0) as u8,
        (alpha * 255.0) as u8,
    )
}

/// Append a shaded sphere (an `egui::Mesh` of a polar grid, each vertex shaded by
/// its surface normal) to `mesh`, for the material preview.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_preview_sphere(
    mesh: &mut egui::Mesh,
    center: egui::Pos2,
    radius: f32,
    base: glam::Vec3,
    p: &MaterialParams,
    light: glam::Vec3,
    half: glam::Vec3,
    exp: f32,
    alpha: f32,
) {
    const RINGS: usize = 6;
    const SEG: usize = 24;
    let start = mesh.vertices.len() as u32;
    mesh.colored_vertex(
        center,
        preview_shade(glam::Vec3::Z, base, p, light, half, exp, alpha),
    );
    for i in 1..=RINGS {
        let rr = i as f32 / RINGS as f32;
        for s in 0..SEG {
            let a = s as f32 / SEG as f32 * std::f32::consts::TAU;
            let (nx, ny) = (rr * a.cos(), rr * a.sin());
            let nz = (1.0 - rr * rr).max(0.0).sqrt();
            mesh.colored_vertex(
                center + egui::vec2(nx * radius, ny * radius),
                preview_shade(glam::Vec3::new(nx, ny, nz), base, p, light, half, exp, alpha),
            );
        }
    }
    let ring = |i: usize| start + 1 + ((i - 1) * SEG) as u32;
    for s in 0..SEG {
        mesh.add_triangle(start, ring(1) + s as u32, ring(1) + ((s + 1) % SEG) as u32);
    }
    for i in 1..RINGS {
        for s in 0..SEG {
            let (s1, n) = (s as u32, ((s + 1) % SEG) as u32);
            let (a0, a1) = (ring(i) + s1, ring(i) + n);
            let (b0, b1) = (ring(i + 1) + s1, ring(i + 1) + n);
            mesh.add_triangle(a0, b0, b1);
            mesh.add_triangle(a0, b1, a1);
        }
    }
}

/// Append the visible front of a sphere with its bond-facing cap removed.
/// The cut plane is the sphere/cylinder intersection, so adjacent patches meet
/// exactly and transparent previews blend each covered pixel only once.
#[allow(clippy::too_many_arguments)]
fn push_preview_sphere_cap(
    mesh: &mut egui::Mesh,
    center: egui::Pos2,
    radius: f32,
    bond_radius: f32,
    left: bool,
    base: glam::Vec3,
    p: &MaterialParams,
    light: glam::Vec3,
    half: glam::Vec3,
    exp: f32,
    alpha: f32,
) {
    const SLICES: usize = 18;
    const CROSS: usize = 16;
    let join = (radius * radius - bond_radius * bond_radius).sqrt();
    let cut_angle = (join / radius).acos();
    let (begin, end) = if left {
        (std::f32::consts::PI, cut_angle)
    } else {
        (std::f32::consts::PI - cut_angle, 0.0)
    };
    let start = mesh.vertices.len() as u32;
    for i in 0..=SLICES {
        let theta = begin + (end - begin) * i as f32 / SLICES as f32;
        let (mut x, mut width) = (radius * theta.cos(), radius * theta.sin());
        // Use identical positions on both sides of the joint, including the
        // silhouette. Also collapse the sphere's outer pole exactly.
        if (left && i == SLICES) || (!left && i == 0) {
            x = if left { join } else { -join };
            width = bond_radius;
        } else if (left && i == 0) || (!left && i == SLICES) {
            x = if left { -radius } else { radius };
            width = 0.0;
        }
        for j in 0..=CROSS {
            let phi = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * j as f32 / CROSS as f32;
            let y = width * phi.sin();
            let z = width * phi.cos().max(0.0);
            let n = glam::Vec3::new(x, y, z) / radius;
            mesh.colored_vertex(center + egui::vec2(x, y), preview_shade(n, base, p, light, half, exp, alpha));
        }
    }
    for i in 0..SLICES {
        for j in 0..CROSS {
            let a = start + (i * (CROSS + 1) + j) as u32;
            let b = a + (CROSS + 1) as u32;
            if !(left && i == 0) { mesh.add_triangle(a, b + 1, a + 1); }
            if !(!left && i == SLICES - 1) { mesh.add_triangle(a, b, b + 1); }
        }
    }
}

/// Append only the exposed bond wall, between the two sphere intersection planes.
#[allow(clippy::too_many_arguments)]
pub(super) fn push_preview_bond(
    mesh: &mut egui::Mesh,
    a: egui::Pos2,
    b: egui::Pos2,
    half_w: f32,
    base: glam::Vec3,
    p: &MaterialParams,
    light: glam::Vec3,
    half: glam::Vec3,
    exp: f32,
    alpha: f32,
) {
    const CROSS: usize = 16;
    let dir = (b - a).normalized();
    let perp = egui::vec2(-dir.y, dir.x);
    let start = mesh.vertices.len() as u32;
    for end in [a, b] {
        for j in 0..=CROSS {
            let phi = -std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * j as f32 / CROSS as f32;
            let t = phi.sin();
            let n = glam::Vec3::new(perp.x * t, perp.y * t, phi.cos().max(0.0));
            mesh.colored_vertex(end + perp * (t * half_w), preview_shade(n, base, p, light, half, exp, alpha));
        }
    }
    for j in 0..CROSS as u32 {
        let a = start + j;
        let b = a + (CROSS + 1) as u32;
        mesh.add_triangle(a, b, b + 1);
        mesh.add_triangle(a, b + 1, a + 1);
    }
}

/// Paint a material preview — two spheres joined by a bond, shaded with `material`'s
/// lighting (so Glossy/Metal/Diffuse/Glass/AO… read distinctly) — into `rect`.
pub(super) fn paint_material_preview(painter: &egui::Painter, rect: egui::Rect, material: Material) {
    let p = material.params();
    let base = glam::Vec3::new(0.60, 0.62, 0.68);
    let light = crate::camera::Lighting::default().key_axis();
    let half = (light + glam::Vec3::Z).normalize();
    let exp = 2.0 + p.shininess * 128.0;
    let alpha = (p.opacity * 0.85 + 0.15).clamp(0.0, 1.0); // floor so faint mats show
    let r = (rect.height() * 0.34).min(rect.width() * 0.22);
    let cy = rect.center().y;
    let a = egui::pos2(rect.center().x - r * 1.45, cy);
    let b = egui::pos2(rect.center().x + r * 1.45, cy);
    let mut mesh = egui::Mesh::default();
    // The exterior envelope consists of two trimmed sphere patches and the
    // exposed tube wall. These meet without any overlapping projected triangles.
    let bond_radius = r * 0.5;
    let join = (r * r - bond_radius * bond_radius).sqrt();
    push_preview_bond(&mut mesh, a + egui::vec2(join, 0.0), b - egui::vec2(join, 0.0), bond_radius, base, &p, light, half, exp, alpha);
    push_preview_sphere_cap(&mut mesh, a, r, bond_radius, true, base, &p, light, half, exp, alpha);
    push_preview_sphere_cap(&mut mesh, b, r, bond_radius, false, base, &p, light, half, exp, alpha);
    painter.add(egui::Shape::mesh(mesh));
}

pub(super) fn paint_material_icon(painter: &egui::Painter, rect: egui::Rect, material: Material) {
    let p = material.params();
    let base = glam::Vec3::new(0.60, 0.62, 0.68);
    let light = crate::camera::Lighting::default().key_axis();
    let half = (light + glam::Vec3::Z).normalize();
    let exp = 2.0 + p.shininess * 128.0;
    let alpha = (p.opacity * 0.85 + 0.15).clamp(0.0, 1.0);
    let mut mesh = egui::Mesh::default();
    // Bake the highlight into the surface shading rather than layering a second
    // opaque circle over a transparent material.
    push_preview_sphere(&mut mesh, rect.center(), rect.height() * 0.42, base, &p, light, half, exp, alpha);
    painter.add(egui::Shape::mesh(mesh));
}

/// A grid cell in the material picker: a two-sphere-and-bond **preview** rendered
/// with the material's lighting, plus its label. Returns true if clicked.
pub(super) fn material_cell(ui: &mut egui::Ui, material: Material, selected: bool) -> bool {
    let cell_width = max_label_width(ui, Material::ALL.iter().map(|material| material.label()))
        .max(74.0) + 2.0 * ui.spacing().button_padding.x;
    let label_height = dropdown_height(ui);
    let (rect, resp) = ui.allocate_exact_size(egui::vec2(cell_width, 52.0 + label_height), egui::Sense::click());
    if selected || resp.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, ui.visuals().widgets.hovered.weak_bg_fill);
    }
    if selected {
        ui.painter().rect_stroke(
            rect,
            4.0,
            egui::Stroke::new(1.5_f32, ui.visuals().selection.bg_fill),
            egui::StrokeKind::Inside,
        );
    }
    let preview = egui::Rect::from_min_size(
        rect.left_top() + egui::vec2(4.0, 4.0),
        egui::vec2(rect.width() - 8.0, 44.0),
    );
    paint_material_preview(ui.painter(), preview, material);
    ui.painter().text(
        egui::pos2(rect.center().x, rect.bottom() - label_height * 0.5),
        egui::Align2::CENTER_CENTER,
        material.label(),
        egui::TextStyle::Button.resolve(ui.style()),
        ui.visuals().text_color(),
    );
    resp.clicked()
}

/// A drawn material icon + label button that opens a **grid** of material previews
/// (each a two-sphere-and-bond fragment shaded with that material). A material
/// change updates cached surface appearance or rebuilds other geometry.
pub(super) fn material_picker(ui: &mut egui::Ui, rep: &mut Representation, defaults: &RepDefaults) {
    let mut selected = rep.material;
    if material_selector_with_binding(ui, &mut selected, defaults, Some("material")) {
        rep.set_material(defaults.material_for(selected).with_effects_from(rep.material));
    }
}

pub(super) fn material_selector(ui: &mut egui::Ui, selected: &mut Material, defaults: &RepDefaults) -> bool {
    material_selector_with_binding(ui, selected, defaults, None)
}

fn material_selector_with_binding(ui: &mut egui::Ui, selected: &mut Material, defaults: &RepDefaults, binding: Option<&str>) -> bool {
    let material = if matches!(*selected, Material::Custom { .. }) { *selected } else { defaults.material_for(*selected) };
    let mut changed = false;
    let label_width = max_label_width(ui, Material::ALL.iter().map(|material| material.label()));
    let resp = picker_button(ui, material.label(), label_width, |p, r| paint_material_icon(p, r, material));
    control_info(&resp, "Material", Some(material.label()), binding);

    egui::Popup::menu(&resp).show(|ui| {
        egui::Grid::new("material_grid")
            .spacing(egui::vec2(4.0, 4.0))
            .show(ui, |ui| {
                for (i, material) in Material::ALL.into_iter().enumerate() {
                    if material_cell(ui, defaults.material_for(material), material == selected.preset()) {
                        *selected = material;
                        changed = true;
                        ui.close();
                    }
                    if (i + 1) % 3 == 0 {
                        ui.end_row();
                    }
                }
            });
    });
    changed
}

#[cfg(test)]
mod discrete_preset_tests {
    use super::*;

    #[test]
    fn wider_rows_expand_dropdowns_and_show_full_labels() {
        for theme in [crate::settings::ThemeMode::Dark, crate::settings::ThemeMode::Light] {
            let ctx = egui::Context::default();
            crate::theme::apply(&ctx, &crate::settings::AppearanceSettings { theme, ..Default::default() });
            let labels: [Vec<&str>; 3] = [
                RepKind::ALL.iter().map(|kind| kind.label()).collect(),
                ColorMethod::ALL.iter().map(|method| method.label()).collect(),
                Material::ALL.iter().map(|material| material.label()).collect(),
            ];
            let mut measured = Vec::new();
            for width in [380.0, 620.0] {
                let mut widths = [0.0; 3];
                let output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 1000.0))),
                    ..Default::default()
                }, |ui| {
                    widths = representation_picker_widths(ui);
                    for (index, labels) in labels.iter().enumerate() {
                        let label_width = max_label_width(ui, labels.iter().copied());
                        ui.spacing_mut().combo_width = widths[index];
                        let mut first = None;
                        for label in labels {
                            let rect = picker_button(ui, label, label_width, |_, _| {}).rect;
                            assert!((rect.width() - *first.get_or_insert(rect.width())).abs() < 0.1);
                        }
                    }
                });
                if width > 600.0 {
                    assert!(output.shapes.iter().all(|shape| match &shape.shape {
                        egui::Shape::Text(text) => !text.galley.elided,
                        _ => true,
                    }), "wide rows must display complete dropdown labels");
                }
                measured.push(widths);
            }
            for index in 0..3 {
                assert!(measured[1][index] > measured[0][index]);
            }
        }
    }

    #[test]
    fn shared_picker_shows_active_palette_on_right_and_selects_edited_color() {
        let ctx = egui::Context::default();
        let mut preferences = crate::color::ColorPreferences::default();
        let mut current = egui::Color32::from_rgb(100, 100, 100);
        let input = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(680.0, 500.0),
            )),
            events,
            ..Default::default()
        };
        let swatches = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if (rect.rect.width() - COLOR_SWATCH_SIZE).abs() < 0.1
                            && (rect.rect.height() - COLOR_SWATCH_SIZE).abs() < 0.1
                            && rect.fill.a() > 0 =>
                    {
                        Some((rect.rect.center(), rect.fill.to_array()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for _ in 0..3 {
            let output = ctx.run_ui(input(vec![]), |ui| {
                super::super::widgets::color_picker_with_palette(ui, &mut current, preferences.discrete_palette());
            });
            assert_eq!(
                swatches(&output)
                    .iter()
                    .map(|(_, color)| *color)
                    .collect::<Vec<_>>(),
                preferences.categorical
            );
        }
        let edited = [12, 145, 92, 255];
        preferences.categorical[0] = edited;
        preferences.categorical.remove(1);
        preferences.categorical.push([42, 70, 190, 255]);
        let output = ctx.run_ui(input(vec![]), |ui| {
            super::super::widgets::color_picker_with_palette(ui, &mut current, preferences.discrete_palette());
        });
        let drawn = swatches(&output);
        assert_eq!(
            drawn.iter().map(|(_, color)| *color).collect::<Vec<_>>(),
            preferences.categorical
        );
        assert!(drawn.iter().all(|(pos, _)| pos.x > COLOR_PICKER_WIDTH));
        assert!((drawn[1].0.x - drawn[0].0.x - 23.0).abs() < 0.1);
        assert!((drawn[4].0.x - drawn[0].0.x).abs() < 0.1);
        assert!((drawn[4].0.y - drawn[0].0.y - 23.0).abs() < 0.1);
        assert!(!output.shapes.iter().any(|shape|
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == "Discrete palette")));
        assert!(drawn.iter().all(|(pos, _)| pos.x < COLOR_PICKER_WIDTH + 110.0));
        let position = drawn[0].0;
        let mut changed = false;
        for pressed in [true, false] {
            let _ = ctx.run_ui(
                input(vec![
                    egui::Event::PointerMoved(position),
                    egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]),
                |ui| {
                    changed |= super::super::widgets::color_picker_with_palette(ui, &mut current, preferences.discrete_palette());
                },
            );
        }
        assert!(changed);
        assert_eq!(current.to_array(), edited);
    }
}
