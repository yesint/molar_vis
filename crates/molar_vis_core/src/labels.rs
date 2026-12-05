//! Screen-space labels. The owner supplies a visible footprint and the font renderer
//! supplies the text extent, so placement does not depend on the kind of scene object.
use egui::{Pos2, Rect, Vec2, pos2};
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Label {
    pub text: String,
    /// All dimensions are in logical screen points.
    pub font_size: f32,
    pub color: [u8; 3],
    pub position: LabelPosition,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum LabelPosition {
    Automatic { gap: f32 },
    Manual { offset: [f32; 2] },
}

impl Default for LabelPosition {
    fn default() -> Self {
        Self::Automatic { gap: 6.0 }
    }
}

impl Label {
    pub fn new(text: String) -> Self {
        Self { text, font_size: 16.0, color: [255; 3], position: LabelPosition::default() }
    }

    pub(crate) fn layout(
        &self,
        painter: &egui::Painter,
    ) -> (std::sync::Arc<egui::Galley>, egui::Color32, Rect) {
        let [r, g, b] = self.color;
        let color = egui::Color32::from_rgb(r, g, b);
        let font = egui::FontId::proportional(self.font_size.clamp(1.0, 512.0));
        let galley = painter.layout_no_wrap(self.text.clone(), font, color);
        let bounds =
            galley.rect.union(galley.mesh_bounds).expand(0.5 / painter.ctx().pixels_per_point());
        (galley, color, bounds)
    }
}

impl LabelPosition {
    pub(crate) fn place(
        self,
        view: Vec2,
        text: Vec2,
        occupied: &[Rect],
        mask: Option<&Footprint>,
        center: impl FnOnce() -> Option<Pos2>,
    ) -> Option<Rect> {
        match self {
            Self::Automatic { gap } => mask?.place(view, text, gap, occupied),
            Self::Manual { offset } => {
                center().map(|p| Rect::from_center_size(p + Vec2::from(offset), text))
            }
        }
    }
}

/// Manual offsets follow the projected extent of the selected atom centers. An
/// intervening surface can hide some atoms without moving their annotation.
pub(crate) fn selection_center(
    mol: &crate::scene::Molecule,
    rep: &crate::scene::Representation,
    vp: glam::Mat4,
    size: egui::Vec2,
) -> Option<egui::Pos2> {
    use molar::prelude::IndexProvider;
    let sel = rep.sel.as_ref()?;
    let smoothed =
        (rep.smooth_window > 1).then(|| mol.trajectory.smoothed_state(rep.smooth_window)).flatten();
    let state = smoothed.as_ref().unwrap_or(mol.render_state());
    let offsets = mol
        .lattice_vectors()
        .map_or_else(|| vec![glam::Vec3::ZERO], |[a, b, c]| rep.periodic.offsets(a, b, c));
    let mut bounds = egui::Rect::NOTHING;
    for id in sel.iter_index() {
        let p = state.coords[id];
        let pos = glam::Vec3::new(p.x, p.y, p.z);
        for off in &offsets {
            let clip = vp * (pos + *off).extend(1.0);
            if clip.w > 0.0 && (0.0..=clip.w).contains(&clip.z) {
                bounds.extend_with(egui::pos2(
                    (0.5 + 0.5 * clip.x / clip.w) * size.x,
                    (0.5 - 0.5 * clip.y / clip.w) * size.y,
                ));
            }
        }
    }
    bounds.intersects(egui::Rect::from_min_size(egui::Pos2::ZERO, size)).then(|| bounds.center())
}

/// Horizontal runs of covered samples in the renderer's depth-tested mask.
/// The exclusive upper bounds include the full area of each covered pixel.
#[derive(Default)]
pub(crate) struct Footprint {
    size: [u32; 2],
    anchor: Pos2,
    runs: Vec<Range<u32>>,
    row_offsets: Vec<usize>,
}

impl Footprint {
    fn rows(&self) -> impl Iterator<Item = &[Range<u32>]> {
        self.row_offsets.windows(2).map(|w| &self.runs[w[0]..w[1]])
    }

    /// Each little-endian word covers 32 consecutive horizontal samples. The GPU
    /// clears unused bits in the last word; texture-copy padding follows each row.
    pub(crate) fn update_from_packed_mask(
        &mut self,
        size: [u32; 2],
        stride: usize,
        data: &[u8],
    ) -> bool {
        let _timing = crate::performance::span("label-mask-decode");
        let mut bounds = Rect::NOTHING;
        self.size = size;
        self.runs.clear();
        self.row_offsets.clear();
        self.row_offsets.push(0);
        for (y, row) in data.chunks_exact(stride).take(size[1] as usize).enumerate() {
            let words = &row[..size[0].div_ceil(32) as usize * 4];
            let row_start = self.runs.len();
            let mut start = None;
            for (i, &word) in words.as_chunks::<4>().0.iter().enumerate() {
                let covered = u32::from_le_bytes(word);
                let mut changes = covered ^ ((covered << 1) | u32::from(start.is_some()));
                while changes != 0 {
                    let edge = i as u32 * 32 + changes.trailing_zeros();
                    if let Some(left) = start.take() {
                        self.runs.push(left..edge);
                    } else {
                        start = Some(edge);
                    }
                    changes &= changes - 1;
                }
            }
            if let Some(left) = start {
                self.runs.push(left..size[0]);
            }
            let runs = &self.runs[row_start..];
            if let (Some(first), Some(last)) = (runs.first(), runs.last()) {
                bounds.extend_with(pos2(first.start as f32, y as f32));
                bounds.extend_with(pos2(last.end as f32, (y + 1) as f32));
            }
            self.row_offsets.push(self.runs.len());
        }
        if !bounds.is_positive() {
            return false;
        }
        // The middle of a disconnected selection can be far from either component.
        // Start the label search at the closest visible sample to that middle.
        let center = bounds.center();
        let mut distance = f32::INFINITY;
        let mut anchor = center;
        for (y, runs) in self.rows().enumerate() {
            let py = center.y.clamp(y as f32, (y + 1) as f32);
            if (py - center.y).powi(2) >= distance {
                continue;
            }
            // The nearest sample is in one of the two runs bracketing the center.
            let i = runs.partition_point(|r| (r.end as f32) < center.x);
            for run in &runs[i.saturating_sub(1)..(i + 1).min(runs.len())] {
                let p = pos2(center.x.clamp(run.start as f32, run.end as f32), py);
                let d = p.distance_sq(center);
                if d < distance {
                    distance = d;
                    anchor = p;
                }
            }
        }
        self.anchor = anchor;
        true
    }

    /// Find a clear text rectangle in viewport-local coordinates.
    pub(crate) fn place(
        &self,
        viewport: Vec2,
        text: Vec2,
        gap: f32,
        occupied: &[Rect],
    ) -> Option<Rect> {
        let _timing = crate::performance::span("label-placement");
        let scale = viewport / Vec2::new(self.size[0] as f32, self.size[1] as f32);
        let center = (self.anchor.to_vec2() * scale).to_pos2();
        let gap = gap.max(0.0);
        let limit = viewport - text;
        if limit.x < 0.0 || limit.y < 0.0 || gap > viewport.length() {
            return None;
        }
        let ideal = center - 0.5 * text;
        let start = ideal.clamp(Pos2::ZERO, limit.to_pos2());
        let mut best = None;
        let mut score = f32::INFINITY;
        let mut intervals = Vec::new();

        // A label cannot fit horizontally between two runs separated by less than
        // its width. Their forbidden origins overlap even before adding the gap.
        // Merge these runs once for all candidate heights, in viewport units.
        let mut spans: Vec<Range<f32>> = Vec::new();
        let mut row_offsets = Vec::with_capacity(self.row_offsets.len());
        row_offsets.push(0);
        for row in self.rows() {
            let mut runs = row.iter();
            if let Some(first) = runs.next() {
                let mut left = first.start as f32 * scale.x - text.x;
                let mut right = first.end as f32 * scale.x;
                for run in runs {
                    let next_left = run.start as f32 * scale.x - text.x;
                    if next_left >= right {
                        spans.push(left..right);
                        left = next_left;
                    }
                    right = run.end as f32 * scale.x;
                }
                spans.push(left..right);
            }
            row_offsets.push(spans.len());
        }

        // For each candidate top edge, a run of pixels excludes a
        // horizontal interval of label origins. Round the clearance at each corner
        // using Euclidean distance. Union these intervals with the other labels.
        let mut visit = |y: f32| {
            let dy2 = (ideal.y - y).powi(2);
            if dy2 >= score {
                return false;
            }
            intervals.clear();
            let first = ((y - gap) / scale.y).floor().max(0.0) as usize;
            let end = (((y + text.y + gap) / scale.y).ceil() as usize).min(self.size[1] as usize);
            for row in first..end {
                let top = row as f32 * scale.y;
                let dy = (y - (row + 1) as f32 * scale.y).max(top - (y + text.y)).max(0.0);
                let dx = ((gap - dy) * (gap + dy)).max(0.0).sqrt();
                for span in &spans[row_offsets[row]..row_offsets[row + 1]] {
                    exclude_interval(&mut intervals, span.start - dx, span.end + dx);
                }
            }
            for r in occupied {
                if r.top() < y + text.y && r.bottom() > y {
                    exclude_interval(&mut intervals, r.left() - text.x, r.right());
                }
            }
            if let Some(x) = nearest_free_x(&intervals, start.x, limit.x) {
                let distance = (x - ideal.x).powi(2) + dy2;
                if distance < score {
                    score = distance;
                    best = Some(Rect::from_min_size(pos2(x, y), text));
                }
            }
            true
        };
        visit(start.y);
        // Search outwards from the selection center, including both viewport
        // edges. Once the vertical distance alone exceeds the best score, stop.
        let mut step = 1.0;
        loop {
            let up = start.y - step;
            let down = start.y + step;
            let more_up = up > -1.0 && visit(up.max(0.0));
            let more_down = down < limit.y + 1.0 && visit(down.min(limit.y));
            if !more_up && !more_down {
                break;
            }
            step += 1.0;
        }
        best
    }
}

/// Keep the forbidden origins sorted and disjoint as they arrive. Adjacent
/// open intervals must stay separate: a label can fit exactly between them.
fn exclude_interval(intervals: &mut Vec<(f32, f32)>, left: f32, right: f32) {
    let i = intervals.partition_point(|&(_, end)| end <= left);
    if i == intervals.len() || intervals[i].0 >= right {
        intervals.insert(i, (left, right));
    } else {
        intervals[i].0 = intervals[i].0.min(left);
        if intervals[i].1 < right {
            let count = intervals[i + 1..].partition_point(|&(start, _)| start < right);
            intervals[i].1 = right.max(intervals[i + count].1);
            if count > 0 {
                intervals.drain(i + 1..=i + count);
            }
        }
    }
}

/// Find the closest legal origin in [0, limit]. The open intervals are the
/// forbidden origins. Touching a boundary gives exactly the requested clearance.
fn nearest_free_x(intervals: &[(f32, f32)], ideal: f32, limit: f32) -> Option<f32> {
    let index = intervals.partition_point(|&(_, end)| end <= ideal);
    let Some(&(left, right)) = intervals.get(index) else { return Some(ideal) };
    if ideal <= left {
        Some(ideal)
    } else if left >= 0.0 && (right > limit || ideal - left <= right - ideal) {
        Some(left)
    } else {
        (right <= limit).then_some(right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::vec2;

    fn from_mask(size: [u32; 2], stride: usize, data: &[u8]) -> Option<Footprint> {
        let pitch = size[0].div_ceil(32) as usize * 4;
        let mut packed = vec![0; pitch * size[1] as usize];
        for (src, dst) in data.chunks_exact(stride).zip(packed.chunks_exact_mut(pitch)) {
            for (x, &value) in src[..size[0] as usize].iter().enumerate() {
                if value < 255 {
                    dst[x / 8] |= 1 << (x % 8);
                }
            }
        }
        let mut mask = Footprint::default();
        mask.update_from_packed_mask(size, pitch, &packed).then_some(mask)
    }

    #[test]
    fn mask_runs_match_scalar_coverage_across_word_and_row_boundaries() {
        let stride = 256;
        let mut data = vec![255; stride * 3];
        for (i, v) in data.iter_mut().enumerate() {
            *v = match (i / 9) % 4 {
                0 => 255,
                1 => 0,
                2 => i as u8,
                _ if i % 2 == 0 => 254,
                _ => 255,
            };
        }
        for width in 16..=255 {
            let mask = from_mask([width, 3], stride, &data).unwrap();
            for (runs, row) in mask.rows().zip(data.chunks_exact(stride)) {
                let expected = (0..width).filter(|&x| row[x as usize] < 255);
                assert!(runs.iter().cloned().flatten().eq(expected));
            }
        }
    }

    #[test]
    fn merged_intervals_preserve_exact_fits_and_nearest_origins() {
        let input = [(10., 12.), (3., 6.), (0., 2.), (5., 8.), (2., 3.), (6., 10.)];
        for start in 0..input.len() {
            let mut merged = Vec::new();
            for &(left, right) in input.iter().cycle().skip(start).take(input.len()) {
                exclude_interval(&mut merged, left, right);
            }
            assert_eq!(merged, [(0., 2.), (2., 3.), (3., 10.), (10., 12.)]);
            assert_eq!(nearest_free_x(&merged, 2., 12.), Some(2.));
            assert_eq!(nearest_free_x(&merged, 7., 12.), Some(10.));
            assert_eq!(nearest_free_x(&merged, 7., 9.), Some(3.));
        }
    }

    #[test]
    fn auto_labels_fit_a_hole_and_respect_fixed_and_automatic_neighbors() {
        let mut data = vec![255; 128 * 80];
        for y in 10..70 {
            for x in 10..90 {
                if !(14..86).contains(&x) || !(14..66).contains(&y) {
                    data[y * 128 + x] = 0;
                }
            }
        }
        // The viewport has a different scale from the padded render texture.
        let mask = from_mask([100, 80], 128, &data).unwrap();
        let view = vec2(50.0, 40.0);
        let text = vec2(10.0, 4.0);
        let fixed = mask.place(view, text, 2.0, &[]).unwrap();
        let second = mask.place(view, text, 2.0, &[fixed]).unwrap();
        let third = mask.place(view, text, 2.0, &[fixed, second]).unwrap();
        let hole = Rect::from_min_max(pos2(9.0, 9.0), pos2(41.0, 31.0));
        assert!(
            hole.contains_rect(fixed) && hole.contains_rect(second) && hole.contains_rect(third)
        );
        assert!(!second.intersect(fixed).is_positive());
        assert!(!third.intersect(second).is_positive());
        assert!(!third.intersect(fixed).is_positive());
    }

    #[test]
    fn auto_label_respects_nearest_pixel_and_viewport_edges() {
        let view = vec2(32.0, 24.0);
        let mut data = vec![255; 32 * 24];
        for row in data.chunks_exact_mut(32).take(16) {
            row[..20].fill(200); // Translucent pixels are still visible.
        }
        let mask = from_mask([32, 24], 32, &data).unwrap();
        let object = Rect::from_min_max(Pos2::ZERO, pos2(20.0, 16.0));
        let rect = mask.place(view, vec2(9.0, 4.0), 3.0, &[]).unwrap();
        let dx = (rect.left() - object.right()).max(0.0);
        let dy = (rect.top() - object.bottom()).max(0.0);
        assert!(dx.hypot(dy) >= 3.0);
        assert!(Rect::from_min_size(Pos2::ZERO, view).contains_rect(rect));
        assert!(mask.place(view, vec2(20.0, 9.0), 3.0, &[]).is_none());
        assert!(from_mask([32, 24], 32, &vec![255; 32 * 24]).is_none());
    }
}
