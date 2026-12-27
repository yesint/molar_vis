//! Persistent **program settings** — the application-level preferences and
//! new-document defaults that used to be hardcoded at launch (SSAA, the dark
//! theme + fonts, the default representation / color / material, the default
//! camera/view, bond-guessing thresholds, trajectory playback, mouse
//! sensitivity, default pick/selection modes).
//!
//! Design (mirrors [`crate::session`]): this module is **pure data + serde**,
//! WASM-safe. Every field is `#[serde(default)]` and each section has a `Default`
//! impl reproducing the *exact* previous hardcoded values — so a fresh config
//! reproduces the old behavior, and older/newer files still load (missing fields
//! default, unknown fields are ignored). The native file IO (`load_or_create` /
//! `save`, using the platform config dir) is the only `#[cfg(not(wasm))]` part;
//! the browser build stores saved settings in localStorage.
//!
//! The settings editor applies all changes to the running app immediately. Save
//! explicitly writes startup defaults; Revert restores the opening snapshot.
//! The full settings window and compact viewer popup share the same view controls.

use serde::{Deserialize, Serialize};

use crate::camera::{Ao, Background, Camera, Corner, DepthCue, Projection, Shadow};
use crate::color::ColorMethod;
use crate::data::BondParams;
use crate::geometry::RepKind;
use crate::material::Material;
use crate::pick::{PickMode, SelectionMode};
use crate::trajectory::LoopMode;

/// Tag identifying a settings file, so a stray JSON isn't mistaken for one.
pub const SETTINGS_FORMAT: &str = "molar_vis_settings";
/// Bumped only on a breaking schema change; reads stay tolerant via `serde(default)`.
pub const SETTINGS_VERSION: u32 = 1;

fn default_format() -> String {
    SETTINGS_FORMAT.to_string()
}
fn default_version() -> u32 {
    SETTINGS_VERSION
}

/// UI theme selection.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum ThemeMode {
    /// The custom high-contrast dark palette (the previous, only behavior).
    #[default]
    Dark,
    /// egui's built-in light visuals (plus the accent + font scale).
    Light,
    /// Follow the host/browser color-scheme preference.
    System,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System];
    pub fn label(self) -> &'static str {
        match self {
            ThemeMode::Dark => "Dark",
            ThemeMode::Light => "Light",
            ThemeMode::System => "System",
        }
    }
}

/// Application UI look (theme.rs).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceSettings {
    pub theme: ThemeMode,
    /// Multiplier on the base font sizes (1.0 = the previous sizes).
    pub font_scale: f32,
    /// Selection / accent color, linear RGBA (matches `Background` color encoding;
    /// default = the previous `selection.bg_fill` sRGB(54,96,168) in linear space).
    pub accent: [f32; 4],
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme: ThemeMode::Dark,
            font_scale: 1.0,
            accent: [0.037, 0.117, 0.392, 1.0],
        }
    }
}

/// Render quality and programmed camera navigation.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderingSettings {
    /// Supersampling factor (1 = off, 2 = the previous default, up to 4).
    pub ssaa: u32,
    /// Cast-shadow depth-map resolution (square), e.g. 1024 / 2048 / 4096.
    pub shadow_res: u32,
    /// Default duration for programmed camera navigation; zero applies immediately.
    pub camera_transition_ms: u32,
}

impl Default for RenderingSettings {
    fn default() -> Self {
        Self { ssaa: 2, shadow_res: 2048, camera_transition_ms: 0 }
    }
}

impl RenderingSettings {
    /// Clamp to sane bounds (the dialog offers presets, but a hand-edited file
    /// shouldn't be able to request a 64× target or a 0-pixel shadow map).
    pub fn sanitized(&self) -> Self {
        Self {
            ssaa: self.ssaa.clamp(1, 4),
            shadow_res: self.shadow_res.clamp(256, 8192),
            camera_transition_ms: self.camera_transition_ms,
        }
    }
}

/// Defaults applied to the camera/scene of a **newly created** document
/// (initial load, Open into an empty scene, New session). Loading a saved session
/// overrides these with the session's own view state.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewDefaults {
    pub projection: Projection,
    /// Fraction of the viewport the framed object fills along its longest
    /// dimension (the previous `FILL` constant).
    pub fill: f32,
    pub depth_cue: DepthCue,
    pub ao: Ao,
    pub shadow: Shadow,
    pub lighting: crate::camera::Lighting,
    pub background: Background,
    pub gi: f32,
    pub axes_on: bool,
    pub axes_corner: Corner,
}

impl Default for ViewDefaults {
    fn default() -> Self {
        Self {
            projection: Projection::Orthographic,
            fill: 0.9,
            depth_cue: DepthCue::default(),
            ao: Ao::default(),
            shadow: Shadow::default(),
            lighting: Default::default(),
            background: Background::default(),
            gi: 0.0,
            axes_on: false,
            axes_corner: Corner::default(),
        }
    }
}

impl ViewDefaults {
    /// Capture view style only; camera pose and zoom are never defaults.
    pub fn from_camera(cam: &Camera) -> Self {
        Self {
            projection: cam.projection, fill: cam.fill,
            depth_cue: cam.depth_cue, ao: cam.ao, shadow: cam.shadow, lighting: cam.lighting,
            background: cam.background, gi: cam.gi,
            axes_on: cam.axes_on, axes_corner: cam.axes_corner,
        }
    }

    /// Stamp these view defaults onto `cam` (used when seeding a fresh scene's
    /// camera and by the dialog's "Apply to current view"). Leaves the framing
    /// (target/distance/orientation) alone — only the view-style knobs change.
    pub fn seed_camera(&self, cam: &mut Camera) {
        cam.projection = self.projection;
        cam.depth_cue = self.depth_cue;
        cam.ao = self.ao;
        cam.shadow = self.shadow;
        cam.lighting = self.lighting;
        cam.background = self.background;
        cam.fill = self.fill;
        cam.gi = self.gi;
        cam.axes_on = self.axes_on;
        cam.axes_corner = self.axes_corner;
    }
}

/// Defaults for a **newly created** representation (the initial rep of a loaded
/// molecule and the "add representation" button).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RepDefaults {
    /// Runtime palette for newly created representations; persisted globally instead.
    #[serde(skip)]
    pub(crate) colors: std::sync::Arc<crate::color::ColorPreferences>,
    pub kind: RepKind,
    /// None follows the style. An explicit choice also allows Element on cartoons.
    pub color: Option<ColorMethod>,
    pub material: Material,
    pub selection: String,
    /// Default Surface grid-quality level (applied when `kind == Surface`).
    pub surface_quality: u32,
    /// Geometry defaults for individually edited styles; omitted styles use factory values.
    pub styles: Vec<crate::geometry::RepParams>,
    /// Shader defaults for individually edited material presets.
    pub materials: Vec<Material>,
    #[serde(with = "crate::history::SsAlgorithmDef")]
    pub ss_algo: molar::prelude::SsAlgorithm,
}

impl Default for RepDefaults {
    fn default() -> Self {
        Self {
            colors: Default::default(),
            kind: RepKind::Lines,
            color: None,
            material: Material::Opaque,
            selection: "all".to_string(),
            surface_quality: 2,
            styles: Vec::new(),
            materials: Vec::new(),
            ss_algo: molar::prelude::SsAlgorithm::default(),
        }
    }
}

impl RepDefaults {
    pub fn style_params(&self, kind: RepKind) -> crate::geometry::RepParams {
        self.styles.iter().find(|p| p.kind() == kind).copied().unwrap_or_else(|| {
            let mut params = crate::geometry::RepParams::for_kind(kind);
            if let crate::geometry::RepParams::Surface { quality, .. } = &mut params {
                *quality = self.surface_quality;
            }
            params
        })
    }
    pub fn material_for(&self, preset: Material) -> Material {
        self.materials.iter().find(|m| m.preset() == preset.preset()).copied().unwrap_or(preset)
    }
}

/// Interaction + loading behavior (mouse, picking defaults, trajectory playback,
/// bond guessing).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct BehaviorSettings {
    /// Multipliers on the built-in orbit/roll rates (1.0 = the previous feel).
    pub orbit_sensitivity: f32,
    pub roll_sensitivity: f32,
    /// Pick mode a fresh session starts in.
    pub pick_mode: PickMode,
    /// Selection-expansion mode a fresh session starts in.
    pub selection_mode: SelectionMode,
    /// Default trajectory playback rate (frames per second).
    pub traj_fps: f32,
    /// Default trajectory loop behavior.
    pub loop_mode: LoopMode,
    /// Bond-guessing thresholds (affect the next structure loaded).
    pub bond_factor: f32,
    pub bond_search_cutoff: f32,
    pub bond_min_dist: f32,
    /// **Periodic bond search**: find covalent bonds crossing a box face in a
    /// wrapped structure (minimum-image search). Off by default — the periodic
    /// search is much slower on large structures. Affects the next structure loaded.
    pub bond_search_periodic: bool,
    /// Draw bonds that wrap across a box face as **dashed minimum-image half-bonds**
    /// (and split cartoon ribbons at the boundary). Off → such bonds draw as plain
    /// solid half-bonds (a long line across the box). A render setting (applies live).
    pub dashed_pbc_bonds: bool,
    /// In pick/hover mode, show a faded ball-and-stick "lens" of the atoms under the
    /// cursor view-line over a Cartoon/Surface rep (hints where the atoms are). **Off
    /// by default** — it's a niche aid and adds a per-hover grid query + rebuild. A
    /// behavior setting (applies live).
    pub hover_detail_lens: bool,
    /// Rep and group magnifier buttons rotate **and** scale the camera to show the target
    /// with the least obstruction by other reps (the unobstructed view) instead of only
    /// zooming to fit its selection at the current orientation. **On by default.** A
    /// behavior setting (applies live — read when the button is clicked).
    pub rep_zoom_unobstructed: bool,
    /// Re-center the camera when switching molecules in a group. Off by default;
    /// applies live to the cycle controls, member names, and docking pose sync.
    pub group_switch_zoom: bool,
}

impl Default for BehaviorSettings {
    fn default() -> Self {
        let b = BondParams::default();
        Self {
            orbit_sensitivity: 1.0,
            roll_sensitivity: 1.0,
            pick_mode: PickMode::Off,
            selection_mode: SelectionMode::Atoms,
            traj_fps: 15.0,
            loop_mode: LoopMode::Loop,
            bond_factor: b.factor,
            bond_search_cutoff: b.search_cutoff,
            bond_min_dist: b.min_dist,
            bond_search_periodic: b.periodic,
            dashed_pbc_bonds: true,
            hover_detail_lens: false,
            rep_zoom_unobstructed: true,
            group_switch_zoom: false,
        }
    }
}

impl BehaviorSettings {
    /// Assemble the bond-guessing thresholds for `data::load_with`.
    pub fn bond_params(&self) -> BondParams {
        BondParams {
            factor: self.bond_factor,
            search_cutoff: self.bond_search_cutoff,
            min_dist: self.bond_min_dist,
            periodic: self.bond_search_periodic,
        }
    }
}

/// The whole persisted settings document.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub colors: crate::color::ColorPreferences,
    #[serde(default = "default_format")]
    pub format: String,
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub appearance: AppearanceSettings,
    #[serde(default)]
    pub rendering: RenderingSettings,
    #[serde(default)]
    pub view: ViewDefaults,
    #[serde(default)]
    pub reps: RepDefaults,
    #[serde(default)]
    pub behavior: BehaviorSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            format: default_format(),
            version: default_version(),
            colors: Default::default(),
            appearance: AppearanceSettings::default(),
            rendering: RenderingSettings::default(),
            view: ViewDefaults::default(),
            reps: RepDefaults::default(),
            behavior: BehaviorSettings::default(),
        }
    }
}

// --- Native file IO (the platform config dir); browser localStorage is below. ---

#[cfg(not(target_arch = "wasm32"))]
impl Settings {
    /// Path to the settings file in the platform config dir, e.g.
    /// `~/.config/molar_vis/settings.json` on Linux. `None` if the OS doesn't
    /// expose a config dir (then settings stay in-memory at defaults).
    pub fn config_path() -> Option<std::path::PathBuf> {
        directories::ProjectDirs::from("", "", "molar_vis")
            .map(|d| d.config_dir().join("settings.json"))
    }

    /// Read the settings file, creating it with defaults on first launch.
    /// A parse error is non-fatal: the bad file is renamed to `*.bak`, a fresh
    /// default file is written, and defaults are returned.
    pub fn load_or_create() -> Self {
        let Some(path) = Self::config_path() else {
            log::warn!("no platform config dir; using default settings (not persisted)");
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<Settings>(&text) {
                Ok(s) => {
                    log::info!("loaded settings from {}", path.display());
                    s
                }
                Err(e) => {
                    let e = crate::errors::error_chain(&e);
                    let bak = path.with_extension("json.bak");
                    log::warn!(
                        "settings file {} is invalid ({e}); backing up to {} and resetting",
                        path.display(),
                        bak.display()
                    );
                    if let Err(e) = std::fs::rename(&path, &bak) {
                        log::warn!("could not back up settings: {}", crate::errors::error_chain(&e));
                    }
                    let s = Self::default();
                    if let Err(e) = s.save() {
                        log::warn!("could not save default settings: {}", crate::errors::error_chain(&e));
                    }
                    s
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let s = Self::default();
                match s.save() {
                    Ok(()) => log::info!("created default settings at {}", path.display()),
                    Err(e) => log::warn!("couldn't write default settings: {}", crate::errors::error_chain(&e)),
                }
                s
            }
            Err(e) => {
                log::warn!("couldn't read settings ({}); using defaults", crate::errors::error_chain(&e));
                Self::default()
            }
        }
    }

    /// Write the settings as pretty JSON, creating the config dir if needed.
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::config_path().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::NotFound, "no platform config dir")
        })?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_round_trips() {
        let s = Settings::default();
        let json = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(s, back);
    }

    #[test]
    fn defaults_match_previous_constants() {
        let s = Settings::default();
        // Rendering
        assert_eq!(s.rendering.ssaa, 2);
        assert_eq!(s.rendering.shadow_res, 2048);
        assert_eq!(s.rendering.camera_transition_ms, 0);
        // Representation defaults
        assert_eq!(s.reps.kind, RepKind::Lines);
        assert_eq!(s.reps.color, None);
        assert_eq!(s.reps.material, Material::Opaque);
        assert_eq!(s.reps.selection, "all");
        // View defaults
        assert_eq!(s.view.projection, Projection::Orthographic);
        assert_eq!(s.view.fill, 0.9);
        assert_eq!(s.view.depth_cue, DepthCue::default());
        assert_eq!(s.view.ao, Ao::default());
        assert_eq!(s.view.shadow, Shadow::default());
        // Behavior + bond guessing
        assert_eq!(s.behavior.traj_fps, 15.0);
        assert_eq!(s.behavior.loop_mode, LoopMode::Loop);
        assert_eq!(s.behavior.pick_mode, PickMode::Off);
        assert_eq!(s.behavior.selection_mode, SelectionMode::Atoms);
        assert_eq!(s.behavior.bond_params(), BondParams::default());
    }

    #[test]
    fn view_defaults_capture_style_without_changing_camera_pose() {
        use glam::{Quat, Vec3};
        let mut source = Camera::frame_bbox(Vec3::ZERO, Vec3::splat(2.0), 0.8);
        source.projection = Projection::Perspective;
        source.axes_on = true;
        source.axes_corner = Corner::BottomLeft;
        source.gi = 0.7;
        source.shadow.softness = 0.6;
        source.ao.radius = 1.2;
        let defaults = ViewDefaults::from_camera(&source);
        let json = serde_json::to_string(&defaults).unwrap();
        let restored: ViewDefaults = serde_json::from_str(&json).unwrap();
        assert_eq!(defaults, restored);
        let mut target = Camera::frame_bbox(Vec3::splat(10.0), Vec3::splat(20.0), 0.9);
        target.orientation = Quat::from_rotation_y(0.5);
        let pose = (target.target, target.orientation, target.distance);
        restored.seed_camera(&mut target);
        assert_eq!(ViewDefaults::from_camera(&target), defaults);
        assert_eq!((target.target, target.orientation, target.distance), pose);
    }

    #[test]
    fn older_view_defaults_fill_new_fields() {
        let defaults: ViewDefaults = serde_json::from_str(r#"{"fill":0.75}"#).unwrap();
        assert_eq!(defaults.fill, 0.75);
        assert_eq!(defaults.gi, 0.0);
        assert!(!defaults.axes_on);
        assert_eq!(defaults.axes_corner, Corner::default());
    }

    #[test]
    fn camera_transition_duration_defaults_and_persists() {
        let old: Settings = serde_json::from_str(r#"{"rendering":{"ssaa":4,"shadow_res":1024}}"#).unwrap();
        assert_eq!(old.rendering.camera_transition_ms, 0);
        let mut settings = Settings::default();
        settings.rendering.camera_transition_ms = 375;
        let restored: Settings = serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored.rendering.camera_transition_ms, 375);
        assert_eq!(restored.rendering.sanitized().camera_transition_ms, 375);
    }

    #[test]
    fn missing_sections_default() {
        // An almost-empty file (forward/back compat): every absent field defaults.
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn unknown_fields_ignored_and_partial_applied() {
        // Unknown keys ignored; a partial section keeps its other fields at default.
        let json = r#"{
            "format": "molar_vis_settings",
            "rendering": { "ssaa": 4 },
            "behavior": { "traj_fps": 30.0 },
            "totally_unknown": 123
        }"#;
        let s: Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.rendering.ssaa, 4);
        assert_eq!(s.rendering.shadow_res, 2048); // untouched → default
        assert_eq!(s.behavior.traj_fps, 30.0);
        assert_eq!(s.behavior.bond_factor, BondParams::default().factor); // default
    }
}

#[cfg(target_arch = "wasm32")]
impl Settings {
    pub fn load_or_create() -> Self {
        let loaded = (|| {
            let storage = web_sys::window()?.local_storage()
                .inspect_err(|e| log::warn!("could not open browser storage: {}", crate::errors::js_error_chain(e))).ok()??;
            let text = storage.get_item("molar_vis.settings")
                .inspect_err(|e| log::warn!("could not read browser settings: {}", crate::errors::js_error_chain(e))).ok()??;
            serde_json::from_str(&text)
                .inspect_err(|e| log::warn!("invalid browser settings: {}", crate::errors::error_chain(e))).ok()
        })();
        loaded.unwrap_or_default()
    }
    pub fn save(&self) -> std::io::Result<()> {
        let error = |message: String| std::io::Error::other(message);
        let storage = web_sys::window().ok_or_else(|| error("Browser window unavailable".into()))?
            .local_storage().map_err(|e| error(crate::errors::js_error_chain(&e)))?
            .ok_or_else(|| error("Browser storage unavailable".into()))?;
        let text = serde_json::to_string_pretty(self).map_err(|e| error(crate::errors::error_chain(&e)))?;
        storage.set_item("molar_vis.settings", &text).map_err(|e| error(crate::errors::js_error_chain(&e)))
    }
}

#[cfg(test)]
mod shader_style_persistence_tests {
    use super::*;
    use crate::{geometry::RepParams, history::RepState, scene::Representation};

    #[test]
    fn edited_defaults_survive_settings_and_session_round_trips() {
        let mut settings = Settings::default();
        settings.reps.styles = RepKind::ALL.iter().map(|&kind| RepParams::for_kind(kind)).collect();
        settings.reps.styles.retain(|p| p.kind() != RepKind::Licorice);
        settings.reps.styles.push(RepParams::Licorice { bond_radius: 0.08, bond_color_blend: 0.65 });
        settings.reps.styles.retain(|params| params.kind() != RepKind::Interactions);
        settings.reps.styles.push(RepParams::Interactions {
            settings: crate::interactions::InteractionSettings {
                colors: [[31, 72, 110, 255], [55, 122, 210, 255], [11, 44, 88, 255],
                    [220, 42, 11, 255], [91, 222, 12, 255], [144, 71, 33, 255]],
                hbonds: false, hbond_dist: 0.45, hbond_dist_h: 0.48, hbond_angle: 125.0,
                hydrophobic: false, hydrophobic_dist: 0.50,
                salt_bridges: false, salt_bridge_dist: 0.65,
                pi_stacking: false, pi_stacking_dist: 0.70, pi_stacking_angle: 40.0,
                pi_stacking_offset: 0.30, pi_cation: false, pi_cation_dist: 0.72,
                pi_cation_offset: 0.35, halogen: false, halogen_dist: 0.48,
                halogen_angle: 165.0, line_width: 5.0, glowing_path: true, animate_glowing_path: true,
            },
        });
        settings.reps.ss_algo = molar::prelude::SsAlgorithm::Dss;
        for material in Material::ALL {
            let mut options = material.options();
            options.opacity = 0.42;
            options.specular = 0.72;
            options.shininess = 0.82;
            options.outline_width = 0.75;
            settings.reps.materials.push(material.with_options(options));
        }
        let restored: Settings = serde_json::from_str(&serde_json::to_string_pretty(&settings).unwrap()).unwrap();
        assert_eq!(settings, restored);
        for kind in RepKind::ALL {
            for material in Material::ALL {
                let defaults = RepDefaults { kind, material, ..restored.reps.clone() };
                let rep = Representation::from_defaults(&defaults);
                assert_eq!(rep.params, restored.reps.style_params(kind));
                assert_eq!(rep.material.options().opacity, 0.42);
                assert_eq!(rep.material.options().specular, 0.72);
                assert_eq!(rep.ss_algo, molar::prelude::SsAlgorithm::Dss);
                let snapshot = RepState::capture(&rep);
                let saved: RepState = serde_json::from_str(&serde_json::to_string(&snapshot).unwrap()).unwrap();
                let loaded = saved.to_representation();
                assert_eq!(loaded.params, rep.params);
                assert_eq!(loaded.material, rep.material);
            }
        }
    }

    #[test]
    fn legacy_surface_quality_remains_a_default_until_style_is_edited() {
        let restored: Settings = serde_json::from_str(r#"{"reps":{"surface_quality":4}}"#).unwrap();
        assert!(matches!(restored.reps.style_params(RepKind::Surface), RepParams::Surface { quality: 4, .. }));
    }
}
