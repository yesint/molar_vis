//! Interactive orbit/arcball camera. A quaternion `orientation` rotates the view
//! around a `target` at a given `distance` (zoom). VMD-style mouse mapping:
//! left-drag = rotate, middle-drag = pan, right-drag / wheel = zoom.
//!
//! All distances are in nanometers (molar's native unit); near/far are derived
//! from the scene radius each frame, never hardcoded.

use glam::{Mat4, Quat, Vec2, Vec3};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Projection {
    Perspective,
    Orthographic,
}

/// Depth-cue (fog) falloff curve, matching VMD's `cuemode` (the OpenGL fog
/// equations). All are normalized so the fog reaches `strength` at the back of
/// the scene; the mode only changes the *shape* of the ramp from `start` to back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum CueMode {
    /// Fog grows linearly with eye-space distance (the previous behavior).
    #[default]
    Linear,
    /// `1 − e^(−k·t)` — fades in quickly up front, then eases off.
    Exp,
    /// `1 − e^(−(k·t)²)` — stays clear up front, then ramps hard toward the back.
    Exp2,
}

impl CueMode {
    pub const ALL: [CueMode; 3] = [CueMode::Linear, CueMode::Exp, CueMode::Exp2];
    pub fn label(self) -> &'static str {
        match self {
            CueMode::Linear => "Linear",
            CueMode::Exp => "Exp",
            CueMode::Exp2 => "Exp²",
        }
    }
}

/// Depth cueing (fog): geometry fades toward the background color as it recedes
/// from the camera, adding depth perception (VMD's "Depth Cueing"). `start`/
/// `strength` are unitless and scene-relative so they stay meaningful at any zoom;
/// the actual eye-space range is derived from the camera each frame. `mode`
/// selects the falloff curve (see [`CueMode`]).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DepthCue {
    pub enabled: bool,
    /// Where the fog begins, as a fraction of the molecule's front→back depth
    /// span (0 = front of the scene, 1 = back).
    pub start: f32,
    /// Fog opacity at the back of the scene (0 = none, 1 = fully background).
    pub strength: f32,
    /// Falloff curve. `#[serde(default)]` so sessions written before this field
    /// existed still load (defaulting to `Linear`).
    #[serde(default)]
    pub mode: CueMode,
}

impl Default for DepthCue {
    fn default() -> Self {
        Self { enabled: true, start: 0.3, strength: 0.55, mode: CueMode::Linear }
    }
}

/// Scene-wide ambient occlusion in the viewport and ray tracer.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Ao {
    pub enabled: bool,
    /// Values above 1 extend contact shading to diffuse key and fill light.
    pub strength: f32,
    /// World-space sampling radius (nm).
    pub radius: f32,
}

impl Ao {
    pub const MAX_STRENGTH: f32 = 5.0;
}

impl Default for Ao {
    fn default() -> Self {
        Self { enabled: false, strength: 0.5, radius: 0.4 }
    }
}

/// Real-time cast shadows (shadow mapping): the scene is rendered from a key light
/// into a depth map, then the shadow is applied deferred in the AO pass. Off by
/// default; `strength` scales how dark the shadowed areas get.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Shadow {
    pub enabled: bool,
    pub strength: f32,
    /// Edge softness, rendered in [`Shadow::MIN_SOFTNESS`]..=1.
    /// Raster uses a map filter; RT samples a finite light.
    #[serde(default = "default_shadow_softness")]
    pub softness: f32,
}

fn default_shadow_softness() -> f32 {
    0.4
}

impl Shadow {
    /// Unfiltered shadows expose mesh/shadow-map aliasing at grazing angles.
    pub const MIN_SOFTNESS: f32 = 0.1;

    pub fn effective_softness(&self) -> f32 {
        self.softness.clamp(Self::MIN_SOFTNESS, 1.0)
    }
}

impl Default for Shadow {
    fn default() -> Self {
        Self { enabled: false, strength: 0.25, softness: default_shadow_softness() }
    }
}

/// Viewport background: a flat color or a vertical (top→bottom) gradient. Drives
/// the clear color, the gradient pass, and the depth-cue fog target (geometry
/// fades toward the background as it recedes).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum BgKind {
    Solid,
    Gradient,
    /// No backdrop: empty pixels get alpha 0 (PNG exports keep it; the viewport shows a
    /// checkerboard). Depth-cue fog lowers alpha instead of tinting toward a color.
    Transparent,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Background {
    pub kind: BgKind,
    /// Solid color (the gradient is ignored when `kind == Solid`).
    pub color: [f32; 4],
    /// Gradient endpoints (screen top / bottom).
    pub top: [f32; 4],
    pub bottom: [f32; 4],
}

impl Default for Background {
    fn default() -> Self {
        // The previous hardcoded near-black `BG`, plus a subtle blue gradient preset.
        Self {
            kind: BgKind::Solid,
            color: [0.02, 0.02, 0.05, 1.0],
            top: [0.11, 0.13, 0.20, 1.0],
            bottom: [0.01, 0.01, 0.02, 1.0],
        }
    }
}

impl Background {
    /// The background that goes with a light or dark UI: near-black for a dark UI, **white**
    /// for a light one.
    ///
    /// A near-black viewport inside a light-grey panel reads as a hole in the window, and the
    /// molecule's own dark-on-black shading is what the light theme is trying to get away
    /// from. The gradient presets are kept in step so switching kind after a theme change
    /// doesn't jump back to the other theme's palette.
    pub fn for_theme(dark: bool) -> Self {
        if dark {
            Self::default()
        } else {
            Self {
                kind: BgKind::Solid,
                color: [1.0, 1.0, 1.0, 1.0],
                top: [0.90, 0.93, 1.0, 1.0],
                bottom: [1.0, 1.0, 1.0, 1.0],
            }
        }
    }

    /// Whether this is one of the two [`for_theme`](Self::for_theme) presets — i.e. the user
    /// has not chosen a background of their own, so it is ours to switch when the theme does.
    pub fn is_theme_default(&self) -> bool {
        *self == Self::for_theme(true) || *self == Self::for_theme(false)
    }

    /// Whether this backdrop is *light*, i.e. whether a highlight drawn over it has to be dark
    /// rather than bright — the input to `theme::glow_color`, which picks the selection-highlight
    /// color for both the GPU glow and the cues egui draws over the viewport. Rec. 601 luma of the
    /// fog color (the backdrop, or a gradient's midpoint).
    pub fn is_light(&self) -> bool {
        let c = self.fog_color();
        0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2] > 0.35
    }

    /// Color depth-cue fog fades geometry toward (the solid color, or the
    /// gradient's midpoint).
    ///
    /// The alpha is the shaders' fog-mode flag: 1 fades toward the RGB, 0 (Transparent)
    /// fades the fragment's alpha instead. The RGB of a transparent background is still
    /// `color`, so `is_light` and the glow color follow the user's backdrop tone.
    pub fn fog_color(&self) -> [f32; 4] {
        match self.kind {
            BgKind::Solid => self.color,
            BgKind::Transparent => [self.color[0], self.color[1], self.color[2], 0.0],
            BgKind::Gradient => [
                (self.top[0] + self.bottom[0]) * 0.5,
                (self.top[1] + self.bottom[1]) * 0.5,
                (self.top[2] + self.bottom[2]) * 0.5,
                1.0,
            ],
        }
    }

    /// Clear color for the color target (the gradient pass overwrites it when on).
    pub fn clear_color(&self) -> [f32; 4] {
        match self.kind {
            BgKind::Solid => self.color,
            BgKind::Gradient => self.bottom,
            BgKind::Transparent => [0.0; 4],
        }
    }

    pub fn is_gradient(&self) -> bool {
        matches!(self.kind, BgKind::Gradient)
    }

    pub fn is_transparent(&self) -> bool {
        matches!(self.kind, BgKind::Transparent)
    }
}

/// Camera-relative key and fill lights.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Lighting {
    /// Horizontal and vertical offsets of the key on the plane z = 1.
    pub key_x: f32,
    pub key_y: f32,
    pub intensity: f32,
    pub fill: f32,
}

impl Default for Lighting {
    fn default() -> Self {
        Self { key_x: 0.62, key_y: 0.82, intensity: 1.0, fill: 0.24 }
    }
}

impl Lighting {
    pub(crate) fn key_axis(self) -> Vec3 {
        Vec3::new(self.key_x, self.key_y, 1.0).normalize()
    }

    /// Broad opposing light, shared with the shader's fill_axis.
    pub(crate) fn fill_axis() -> Vec3 {
        Vec3::new(-0.65, -0.40, 0.26).normalize()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Camera {
    /// Point the camera looks at (pannable).
    pub target: Vec3,
    /// Camera orientation: rotates the eye offset and up vector around `target`.
    pub orientation: Quat,
    /// Eye distance from `target` (zoom).
    pub distance: f32,
    /// Scene radius, used to derive near/far and clamp zoom.
    pub scene_radius: f32,
    pub fov_y: f32,
    pub projection: Projection,
    pub depth_cue: DepthCue,
    /// Ambient occlusion for shaded surfaces.
    pub ao: Ao,
    /// Real-time cast shadows (shadow mapping).
    #[serde(default)]
    pub shadow: Shadow,
    #[serde(default)]
    pub lighting: Lighting,
    /// Viewport background (solid color or gradient).
    #[serde(default)]
    pub background: Background,
    /// Fraction of the viewport the framed object fills along its longest
    /// dimension (was the `FILL` constant). Seeded from the program settings;
    /// `#[serde(default)]` so older sessions still load.
    #[serde(default = "default_fill")]
    pub fill: f32,
    /// Fraction of indirect light estimated by tracing diffuse rays, in [0, 1].
    #[serde(default)]
    pub gi: f32,
    /// Whether the VMD-style orientation-axes gizmo is shown, and which viewport corner it
    /// is anchored to.
    ///
    /// View state like `background`, edited in the same view-settings tab, driven by the same
    /// host API — so it belongs with the camera rather than with the menu widget that edits
    /// it, and a toggle re-renders through `Camera`'s `PartialEq` with no extra dirty flag.
    /// **Not serialized here**: [`ViewState`](crate::session::ViewState) is the single
    /// persistence surface for these two (it carried them before they moved), so leaving them
    /// out keeps session files unchanged and lets one written before the move still load.
    #[serde(skip)]
    pub axes_on: bool,
    #[serde(skip)]
    pub axes_corner: Corner,
    /// World-space centre of rotation picked by the user (VMD's `c`), or `None` to rotate
    /// about `target` (the screen centre). Set by [`set_center`](Self::set_center); a
    /// rotation then swings the whole rig (target and eye) about this point, so the picked
    /// atom stays where it is on screen. Cleared by any re-framing. `#[serde(default)]` so
    /// older sessions still load.
    #[serde(default)]
    pub pivot: Option<Vec3>,
    /// World-space offset from `target` to the point the near/far clip planes, the depth
    /// cue and the OIT depth range are centred on. A rotation about [`pivot`](Self::pivot)
    /// moves `target` but not the scene, so this is shifted the other way to keep the clip
    /// slab on the scene. It moves with `target` on pan / Shift+RMB (so slabbing still
    /// works). Zero after any re-framing. `#[serde(default)]` so older sessions still load.
    #[serde(default)]
    pub clip_offset: Vec3,
    /// World bounds of the visible scene. The automatic far plane covers these
    /// bounds even when a small selection is framed or the rig is moved in Z.
    #[serde(default)]
    pub depth_bounds: Option<[Vec3; 2]>,
}

/// A viewport corner, for anchoring the axes gizmo.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    #[default]
    BottomRight,
}

fn default_fill() -> f32 {
    0.9
}


impl Default for Camera {
    fn default() -> Self {
        Self::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), default_fill())
    }
}

/// Eye distance that makes a box of half-extents `half` fill ~`FILL` of the vertical
/// field of view along its **longest** dimension (so the object is large in frame,
/// not lost inside its bounding-sphere diagonal). Works for both perspective and
/// orthographic (same small-angle relation). `scene_radius` (the bounding-sphere
/// radius) handles near/far separately, so this can be tight without clipping.
fn fit_distance(half: Vec3, fov_y: f32, fill: f32) -> f32 {
    let fit_r = half.max_element().max(1e-3);
    fit_r / (fill.clamp(0.1, 1.0) * (fov_y * 0.5).tan())
}

impl Camera {
    /// Position the camera to frame a bounding box, filling `fill` of the viewport
    /// along the box's longest dimension.
    pub fn frame_bbox(min: Vec3, max: Vec3, fill: f32) -> Self {
        let fov_y = 45_f32.to_radians();
        let half = (max - min) * 0.5;
        Self {
            target: (min + max) * 0.5,
            orientation: Quat::IDENTITY,
            distance: fit_distance(half, fov_y, fill),
            scene_radius: half.length().max(1e-3),
            fov_y,
            projection: Projection::Orthographic,
            depth_cue: DepthCue::default(),
            ao: Ao::default(),
            shadow: Shadow::default(),
            lighting: Lighting::default(),
            background: Background::default(),
            fill,
            gi: 0.0,
            axes_on: false,
            axes_corner: Corner::default(),
            pivot: None,
            clip_offset: Vec3::ZERO,
            depth_bounds: Some([min, max]),
        }
    }

    /// Reframe to bring the bounding box `[min, max]` optimally into view —
    /// recenter on it and set the zoom to fit its bounding sphere — while
    /// **keeping** the current orientation, projection, and depth cue (a "zoom to
    /// selection / focus" action, unlike [`frame_bbox`](Self::frame_bbox) which
    /// resets the orientation).
    pub fn focus_bbox(&mut self, min: Vec3, max: Vec3) {
        let half = (max - min) * 0.5;
        self.recenter((min + max) * 0.5);
        self.scene_radius = half.length().max(1e-3);
        self.distance = fit_distance(half, self.fov_y, self.fill);
    }

    /// Fit rendered extents in the current camera basis and actual viewport aspect.
    /// Each sphere bounds an atom's visual geometry, including caps and strand offsets.
    pub(crate) fn focus_visual_bounds(&mut self, spheres: &[(Vec3, f32)], aspect: f32, zoom_out: f32) {
        if spheres.is_empty() { return; }
        let rotation = self.orientation.conjugate();
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &(position, radius) in spheres {
            let p = rotation * position;
            min = min.min(p - Vec3::splat(radius));
            max = max.max(p + Vec3::splat(radius));
        }
        let center = (min + max) * 0.5;
        self.recenter(self.orientation * center);
        let padding = zoom_out.max(1e-3);
        let tan_y = (self.fov_y * 0.5).tan() * self.fill.clamp(0.1, 1.0);
        let tan_x = tan_y * aspect.max(1e-3);
        let mut distance = 1e-3_f32;
        let mut scene_radius = 1e-3_f32;
        let mut front = 0.0_f32;
        for &(position, radius) in spheres {
            let p = (rotation * position - center) * padding;
            let r = radius * padding;
            scene_radius = scene_radius.max(p.length() + r);
            front = front.max(p.z + r);
            let required = match self.projection {
                Projection::Orthographic => ((p.x.abs() + r) / tan_x).max((p.y.abs() + r) / tan_y),
                // A sphere fits behind a frustum plane when its perpendicular
                // distance to that plane is at least its radius. This includes
                // perspective enlargement toward the eye, including rounded caps.
                Projection::Perspective => p.z +
                    ((p.x.abs() + r * (1.0 + tan_x * tan_x).sqrt()) / tan_x)
                    .max((p.y.abs() + r * (1.0 + tan_y * tan_y).sqrt()) / tan_y),
            };
            distance = distance.max(required);
        }
        self.scene_radius = scene_radius;
        // Keep the entire target behind the near plane, even for end-on views.
        self.distance = distance.max(front + scene_radius * 0.02);
    }

    /// Make `p` the centre of rotation (VMD's `c` pick). The view does not move; later
    /// rotations turn about `p` (see [`pivot`](Self::pivot)).
    pub fn set_center(&mut self, p: Vec3) {
        self.pivot = Some(p);
    }

    /// Re-centre on `p` as a new scene centre: it becomes the look-at point and the
    /// centre of the clip planes, and a picked rotation centre is dropped.
    pub fn recenter(&mut self, p: Vec3) {
        self.target = p;
        self.pivot = None;
        self.clip_offset = Vec3::ZERO;
    }

    /// Apply the world-space rotation `q` to the view: about [`pivot`](Self::pivot) when
    /// one is set (the rig swings around it, the clip centre stays on the scene), else
    /// about `target`.
    fn rotate_by(&mut self, q: Quat) {
        self.orientation = (q * self.orientation).normalize();
        if let Some(p) = self.pivot {
            let t = p + q * (self.target - p);
            self.clip_offset -= t - self.target;
            self.target = t;
        }
    }

    /// Eye-space distance to the clip centre (`target + clip_offset`): what near/far, the
    /// depth cue and the OIT range bracket with `scene_radius`. Equals `distance` while
    /// `clip_offset` is zero.
    fn clip_depth(&self) -> f32 {
        self.distance - self.clip_offset.dot(self.orientation * Vec3::Z)
    }

    pub fn is_perspective(&self) -> bool {
        matches!(self.projection, Projection::Perspective)
    }

    /// Depth-cue parameters for the GPU camera uniform: `[near, far, strength,
    /// mode]` in eye-space distance (positive, away from the camera). The fog ramps
    /// from `near` (no fog) to `far` (full `strength`) along the curve `mode`
    /// (0 = linear, 1 = exp, 2 = exp²; see [`CueMode`]). When disabled, `strength`
    /// is 0 so the shaders apply no fog.
    pub fn cue_uniform(&self) -> [f32; 4] {
        let d = self.clip_depth();
        let near = (d - self.scene_radius) + self.depth_cue.start * 2.0 * self.scene_radius;
        let far = (d + self.scene_radius).max(near + 1e-3);
        let strength = if self.depth_cue.enabled { self.depth_cue.strength } else { 0.0 };
        let mode = match self.depth_cue.mode {
            CueMode::Linear => 0.0,
            CueMode::Exp => 1.0,
            CueMode::Exp2 => 2.0,
        };
        [near, far, strength, mode]
    }

    /// Both renderers use [radius (nm), bias (nm), ambient weight, diffuse weight].
    /// The ray tracer also uses the bias to offset secondary rays when AO is off.
    pub fn ao_uniform(&self) -> [f32; 4] {
        let strength = if self.ao.enabled { self.ao.strength.clamp(0.0, Ao::MAX_STRENGTH) } else { 0.0 };
        let diffuse = (strength - 1.0).max(0.0) / (Ao::MAX_STRENGTH - 1.0);
        [self.ao.radius.max(1e-3), 0.015, strength.min(1.0), diffuse]
    }

    /// Shadow parameters for the renderer: `[strength, bias, _, softness]`.
    /// The strength is 0 when shadows are off, so it is the only switch to test.
    /// Bias is normalized light depth for the map; RT uses its own numerical offset.
    /// `softness` controls the map filter or traced light angular radius.
    pub fn shadow_uniform(&self) -> [f32; 4] {
        let strength = if self.shadow.enabled { self.shadow.strength.clamp(0.0, 1.0) } else { 0.0 };
        [strength, 0.0025, 0.0, self.shadow.effective_softness()]
    }

    /// Sample-paths/pixel a ray trace runs before it stops — tuned to where the image stops
    /// *visibly* changing (a few refinement passes), not to numerical convergence: with no
    /// stochastic effects only sub-pixel AA varies (a handful of samples is plenty); AO + soft
    /// shadows need a bit more; GI is path-traced so wants the most. Past these the picture
    /// doesn't change perceptibly, so more samples just burn time/iterations. Used for both the
    /// R-key still and the "Save image" render.
    pub fn rt_sample_target(&self) -> u32 {
        let ao_active = self.ao_uniform()[2] > 0.0;
        let shadow_active = self.shadow_uniform()[0] > 0.0;
        if self.gi > 0.001 {
            48
        } else if ao_active && shadow_active {
            64
        } else if ao_active || shadow_active {
            32
        } else {
            12
        }
    }

    /// Eye-space distance range `[front, back]` (positive, away from the camera)
    /// bracketing the molecule's bounding sphere. Used by the weighted-blended OIT
    /// shaders to normalize per-fragment depth across the molecule's own extent —
    /// the molecule occupies a razor-thin, non-linear slice of NDC depth, so the
    /// raw window depth can't discriminate transparent layers; linear eye-space
    /// depth across `[front, back]` can, letting near layers dominate the blend.
    pub fn eye_depth_range(&self) -> [f32; 2] {
        let d = self.clip_depth();
        let front = (d - self.scene_radius).max(1e-3);
        let back = (d + self.scene_radius).max(front + 1e-3);
        [front, back]
    }

    pub fn right(&self) -> Vec3 {
        self.orientation * Vec3::X
    }
    pub fn up(&self) -> Vec3 {
        self.orientation * Vec3::Y
    }
    /// Eye position: behind the target along the camera's local +Z.
    pub fn eye(&self) -> Vec3 {
        self.target + self.orientation * (Vec3::Z * self.distance)
    }

    pub fn view(&self) -> Mat4 {
        Mat4::look_at_rh(self.eye(), self.target, self.up())
    }

    /// Projection matrix, [0,1] NDC depth (wgpu). Near/far track the zoom distance
    /// and scene radius so we neither clip the molecule nor z-fight. Orthographic
    /// extents are chosen so the focal plane matches the perspective framing,
    /// making the perspective↔ortho switch visually continuous.
    pub fn proj(&self, aspect: f32) -> Mat4 {
        let aspect = aspect.max(1e-3);
        let d = self.clip_depth();
        // Atoms in front of the near plane all get depth 0, so their draw order would
        // decide which one is visible. Linear orthographic depth needs no such gap;
        // perspective needs it for precision.
        let gap = if self.is_perspective() { self.scene_radius * 0.02 } else { 0.0 };
        let znear = (d - self.scene_radius).max(gap).max(1e-4);
        let mut zfar = (d + self.scene_radius * 3.0).max(znear) + 1e-3;
        if let Some([min, max]) = self.depth_bounds {
            let axis = self.orientation * Vec3::Z;
            let eye = self.eye();
            let back = Vec3::new(
                if axis.x >= 0.0 { min.x } else { max.x },
                if axis.y >= 0.0 { min.y } else { max.y },
                if axis.z >= 0.0 { min.z } else { max.z },
            );
            zfar = zfar.max((eye - back).dot(axis) + self.scene_radius * 0.02 + 1e-3);
        }
        match self.projection {
            Projection::Perspective => Mat4::perspective_rh(self.fov_y, aspect, znear, zfar),
            Projection::Orthographic => {
                let half_h = self.distance * (self.fov_y * 0.5).tan();
                let half_w = half_h * aspect;
                Mat4::orthographic_rh(-half_w, half_w, -half_h, half_h, znear, zfar)
            }
        }
    }

    /// Orbit (left-drag). `dx`/`dy` are pointer deltas in points. Builds the
    /// rotation from the *current* camera axes, giving free trackball rotation
    /// with no gimbal lock.
    pub fn orbit(&mut self, dx: f32, dy: f32, sensitivity: f32) {
        const K: f32 = 0.006;
        let k = K * sensitivity;
        let q = Quat::from_axis_angle(self.up(), -dx * k)
            * Quat::from_axis_angle(self.right(), -dy * k);
        self.rotate_by(q);
    }

    /// Roll (shift+left-drag): rotate within the screen plane, about the view
    /// axis. Horizontal drag drives the angle. `sensitivity` scales the rate.
    pub fn roll(&mut self, dx: f32, sensitivity: f32) {
        const K: f32 = 0.01;
        // View axis (screen normal, toward the eye) = orientation·Z.
        let axis = self.orientation * Vec3::Z;
        let q = Quat::from_axis_angle(axis, dx * K * sensitivity);
        self.rotate_by(q);
    }

    // --- Programmatic nav in intuitive units (for the Python/scripting API) ---

    /// Orbit by absolute angles (degrees): `yaw` about the view-up axis, `pitch`
    /// about the view-right axis. Same trackball convention as [`orbit`](Self::orbit).
    pub fn rotate_deg(&mut self, yaw: f32, pitch: f32) {
        let q = Quat::from_axis_angle(self.up(), -yaw.to_radians())
            * Quat::from_axis_angle(self.right(), -pitch.to_radians());
        self.rotate_by(q);
    }

    /// Roll about the view axis by an absolute angle (degrees).
    pub fn roll_deg(&mut self, deg: f32) {
        let axis = self.orientation * Vec3::Z;
        let q = Quat::from_axis_angle(axis, deg.to_radians());
        self.rotate_by(q);
    }

    /// Pan by a fraction of the viewport height (`1.0` = one screen-height), so it
    /// needs no pixel/viewport context. `+dx` moves the view right, `+dy` up.
    pub fn pan_fraction(&mut self, dx: f32, dy: f32) {
        let h = self.distance * 2.0 * (self.fov_y * 0.5).tan();
        self.target += -self.right() * dx * h + self.up() * dy * h;
    }

    /// Zoom by a multiplicative factor: `>1` moves closer (zoom in), `<1` farther.
    /// Clamped to the same range as the interactive zoom.
    pub fn zoom_by(&mut self, factor: f32) {
        self.distance = (self.distance / factor.max(1e-3))
            .clamp(self.scene_radius * 0.05, self.scene_radius * 20.0);
    }

    /// Pan (middle-drag): slide `target` in the camera plane so the molecule
    /// tracks the cursor. `viewport_h` is the viewport height in points.
    pub fn pan(&mut self, dx: f32, dy: f32, viewport_h: f32) {
        let scale = self.distance * 2.0 * (self.fov_y * 0.5).tan() / viewport_h.max(1.0);
        self.target += -self.right() * dx * scale + self.up() * dy * scale;
    }

    /// Zoom by mouse wheel **toward the cursor** (`scroll` in points; positive =
    /// wheel up = zoom in). `ndc` is the cursor position in `[-1, 1]` (y up) and
    /// `aspect = width/height`; the target is panned so the world point under the
    /// cursor stays fixed on screen as the zoom changes (map-style zoom-to-cursor).
    pub fn zoom_scroll(&mut self, scroll: f32, ndc: Vec2, aspect: f32) {
        let d0 = self.distance;
        self.apply_zoom(-scroll * 0.0015);
        // At the target plane the view half-height is `distance·tan(fov/2)` for both
        // projections, so the cursor's world offset from the target scales with the
        // distance. Shift the target by the change in that offset to keep the point
        // under the cursor put (so zooming in homes in on the cursor).
        let k = (d0 - self.distance) * (self.fov_y * 0.5).tan();
        self.target += self.right() * (ndc.x * aspect * k) + self.up() * (ndc.y * k);
    }

    /// Move the whole camera rig along the view axis (Shift+RMB): translates the scene
    /// in depth **without** changing `distance`, so the front clip plane stays put and
    /// the molecule moves *through* it (front clipping / slabbing) — unlike a zoom,
    /// whose clip planes track the molecule. `dy` in points; drag down pushes the scene
    /// away from the camera, drag up pulls it toward (and into) the near plane. Scaled by
    /// the scene size so it feels consistent at any zoom.
    pub fn translate_z(&mut self, dy: f32) {
        // `orientation·Z` points from the target toward the eye, so `+` recedes.
        self.target += self.orientation * Vec3::Z * (dy * 0.004 * self.scene_radius);
    }

    fn apply_zoom(&mut self, log_factor: f32) {
        self.distance = (self.distance * log_factor.exp())
            .clamp(self.scene_radius * 0.05, self.scene_radius * 20.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec4Swizzles;

    #[test]
    fn transparent_background_clears_to_zero_and_flags_fog() {
        let bg = Background { kind: BgKind::Transparent, ..Background::default() };
        assert!(bg.is_transparent() && !bg.is_gradient());
        assert_eq!(bg.clear_color(), [0.0; 4]);
        assert_eq!(bg.fog_color()[3], 0.0);
        assert_eq!(&bg.fog_color()[..3], &bg.color[..3]);
        assert_eq!(Background::default().fog_color()[3], 1.0);
        let json = serde_json::to_string(&bg).unwrap();
        assert_eq!(serde_json::from_str::<Background>(&json).unwrap(), bg);
        // A background saved before the Transparent kind existed still loads.
        let old = r#"{"kind":"Solid","color":[1,1,1,1],"top":[0,0,0,1],"bottom":[0,0,0,1]}"#;
        assert_eq!(serde_json::from_str::<Background>(old).unwrap().kind, BgKind::Solid);
    }

    #[test]
    fn visual_fit_contains_sphere_surfaces_after_rotation_at_every_aspect() {
        let spheres = [
            (Vec3::new(-0.5, 0.0, 1.0), 0.12),
            (Vec3::new(0.9, 0.4, -0.6), 0.25),
            (Vec3::new(-0.2, -0.5, -1.5), 0.06),
        ];
        for orientation in [Quat::IDENTITY, Quat::from_rotation_y(0.8) * Quat::from_rotation_z(0.7)] {
            for projection in [Projection::Orthographic, Projection::Perspective] {
                for aspect in [0.4, 0.85, 1.0, 2.0] {
                    for zoom_out in [1.0, 2.5] {
                        let mut camera = Camera::default();
                        camera.orientation = orientation;
                        camera.projection = projection;
                        camera.focus_visual_bounds(&spheres, aspect, zoom_out);
                        let matrix = camera.proj(aspect) * camera.view();
                        for &(p, r) in &spheres {
                            for i in 0..512 {
                                let z = 1.0 - 2.0 * (i as f32 + 0.5) / 512.0;
                                let angle = i as f32 * 2.399963;
                                let xy = (1.0 - z * z).sqrt();
                                let sample = p + r * Vec3::new(xy * angle.cos(), xy * angle.sin(), z);
                                let clip = matrix * sample.extend(1.0);
                                let ndc = clip.truncate() / clip.w;
                                assert!(ndc.x.abs().max(ndc.y.abs()) <= camera.fill + 1e-4
                                    && ndc.z >= 0.0 && ndc.z <= 1.0,
                                    "sphere clipped: {projection:?}, aspect {aspect}, zoom {zoom_out}: {ndc:?}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn shadow_softness_is_clamped_to_the_filter_range() {
        let mut cam = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
        cam.shadow = serde_json::from_str(
            r#"{"enabled":true,"strength":0.6,"softness":0.0}"#,
        ).unwrap();
        assert_eq!(cam.shadow_uniform()[3], Shadow::MIN_SOFTNESS);
        for (input, expected) in [(-1.0, Shadow::MIN_SOFTNESS), (0.4, 0.4), (2.0, 1.0)] {
            cam.shadow.softness = input;
            assert_eq!(cam.shadow_uniform()[3], expected);
        }
    }

    #[test]
    fn frame_bbox_centers_and_fits() {
        let cam = Camera::frame_bbox(Vec3::new(-2.0, 0.0, 1.0), Vec3::new(4.0, 6.0, 3.0), 0.9);
        assert!((cam.target - Vec3::new(1.0, 3.0, 2.0)).length() < 1e-5);
        // Eye sits `distance` away from the target.
        assert!(((cam.eye() - cam.target).length() - cam.distance).abs() < 1e-4);
        assert!(cam.distance > cam.scene_radius); // far enough to see the whole box
    }

    #[test]
    fn orbit_preserves_distance_and_moves_eye() {
        let mut cam = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
        let eye0 = cam.eye();
        let d0 = cam.distance;
        cam.orbit(60.0, 25.0, 1.0);
        assert!((cam.distance - d0).abs() < 1e-6, "orbit must not change zoom");
        assert!((cam.eye() - cam.target).length() > 0.0);
        assert!((cam.eye() - eye0).length() > 1e-3, "eye should move when orbiting");
    }

    #[test]
    fn scroll_zooms_in_and_clamps() {
        let mut cam = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
        let d0 = cam.distance;
        cam.zoom_scroll(100.0, Vec2::ZERO, 1.0); // wheel up = zoom in = smaller distance
        assert!(cam.distance < d0);
        for _ in 0..1000 {
            cam.zoom_scroll(1000.0, Vec2::ZERO, 1.0);
        }
        assert!(cam.distance >= cam.scene_radius * 0.05 - 1e-6, "zoom-in is clamped");
    }

    #[test]
    fn translate_z_moves_scene_without_changing_zoom() {
        let mut cam = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
        let d0 = cam.distance;
        let t0 = cam.target;
        cam.translate_z(50.0);
        // Zoom (distance) is unchanged — clip planes derive from it, so they stay put.
        assert!((cam.distance - d0).abs() < 1e-6, "translate_z must not change zoom");
        // The rig moved along the view axis (target shifted by a multiple of it).
        let shift = cam.target - t0;
        assert!(shift.length() > 1e-4, "target should move");
        let axis = cam.orientation * Vec3::Z;
        assert!(shift.normalize().dot(axis).abs() > 0.999, "moves along the view axis");
    }

    /// `set_center` does not move the view, and later rotations turn about the picked
    /// point: it keeps its screen position and depth. The clip slab stays on the scene, so
    /// rotating about a point at the edge does not clip the far side.
    #[test]
    fn set_center_pivots_without_clipping_the_scene() {
        let mut cam = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
        let center = cam.target;
        let p = Vec3::new(1.0, 1.0, -1.0);
        let clip = |c: &Camera, x: Vec3| {
            let v = c.proj(1.0) * c.view() * x.extend(1.0);
            v.xyz() / v.w
        };
        let before = cam;
        cam.set_center(p);
        assert_eq!(cam.view(), before.view(), "picking the centre must not move the view");
        // Eye-space position of the pivot (screen position + depth) must not change.
        let eye_p = |c: &Camera| (c.view() * p.extend(1.0)).xyz();
        let p0 = eye_p(&cam);
        cam.rotate_deg(180.0, 30.0);
        cam.orbit(40.0, -25.0, 1.0);
        cam.roll_deg(70.0);
        assert!((eye_p(&cam) - p0).length() < 1e-4, "pivot moved in the view");
        // Another point does move (so we really rotated).
        assert!((clip(&cam, center) - clip(&before, center)).length() > 1e-2);
        // Front and back of the scene's bounding sphere stay inside [0, 1] NDC depth.
        let z = cam.orientation * Vec3::Z;
        for x in [center + z * cam.scene_radius, center - z * cam.scene_radius] {
            let d = clip(&cam, x).z;
            assert!((0.0..=1.0).contains(&d), "depth {d} clipped");
        }
        // Re-centring drops the pivot and the clip offset.
        cam.recenter(center);
        assert_eq!((cam.pivot, cam.clip_offset), (None, Vec3::ZERO));
    }

    #[test]
    fn pan_moves_target() {
        let mut cam = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
        let t0 = cam.target;
        cam.pan(50.0, -30.0, 800.0);
        assert!((cam.target - t0).length() > 1e-4);
    }

    #[test]
    fn combined_rt_effects_get_enough_shadow_samples() {
        let mut cam = Camera::default();
        assert_eq!(cam.rt_sample_target(), 12);
        cam.ao.enabled = true;
        assert_eq!(cam.rt_sample_target(), 32);
        cam.shadow.enabled = true;
        assert_eq!(cam.rt_sample_target(), 64);
    }

    /// Wheel-zoom is cursor-centered: the world point under the cursor before the
    /// zoom must still project to the same screen position after it, for both
    /// projections.
    #[test]
    fn zoom_is_centered_on_cursor() {
        let aspect = 1.6_f32;
        let ndc = Vec2::new(0.7, -0.4);
        for proj in [Projection::Perspective, Projection::Orthographic] {
            let mut cam = Camera::frame_bbox(Vec3::splat(-2.0), Vec3::splat(2.0), 0.9);
            cam.orientation = Quat::from_rotation_y(0.6) * Quat::from_rotation_x(0.3);
            cam.projection = proj;
            // World point on the focal (target) plane under the cursor, pre-zoom.
            let half_h = cam.distance * (cam.fov_y * 0.5).tan();
            let p = cam.target + cam.right() * (ndc.x * half_h * aspect) + cam.up() * (ndc.y * half_h);
            cam.zoom_scroll(120.0, ndc, aspect);
            // After zooming in, that point must still land under the cursor.
            let clip = cam.proj(aspect) * cam.view() * p.extend(1.0);
            let got = Vec2::new(clip.x / clip.w, clip.y / clip.w);
            assert!((got - ndc).length() < 1e-3, "{proj:?}: {got:?} vs {ndc:?}");
        }
    }
}

#[cfg(test)]
mod far_clipping_tests {
    use super::*;
    #[test]
    fn z_drag_does_not_introduce_a_back_clip_plane() {
        for projection in [Projection::Orthographic, Projection::Perspective] {
            let mut camera = Camera::frame_bbox(Vec3::splat(-1.0), Vec3::splat(1.0), 0.9);
            camera.projection = projection;
            camera.translate_z(-200.0);
            let front = camera
                .proj(1.0)
                .project_point3(camera.view().transform_point3(Vec3::Z));
            assert!(front.z < 0.0, "front slabbing remains active");
            camera.translate_z(2000.0);
            let back = camera
                .proj(1.0)
                .project_point3(camera.view().transform_point3(-Vec3::Z));
            assert!(
                (0.0..=1.0).contains(&back.z),
                "{projection:?}: back was clipped at {}",
                back.z
            );
        }
    }
    #[test]
    fn focusing_a_ligand_keeps_background_in_the_depth_range() {
        let mut camera = Camera::frame_bbox(Vec3::splat(-20.0), Vec3::splat(20.0), 0.9);
        camera.focus_bbox(Vec3::splat(-0.3), Vec3::splat(0.3));
        camera.translate_z(1500.0);
        let back = camera
            .proj(1.0)
            .project_point3(camera.view().transform_point3(Vec3::new(0.0, 0.0, -20.0)));
        assert!(back.z <= 1.0);
    }
}
