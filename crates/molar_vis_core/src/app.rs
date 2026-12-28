//! The eframe application: owns UI state, the camera, the scene (molecules and
//! their representations), and the 3D renderer. Lays out the VMD-style left
//! control panel (Scene → Molecules → Representations → Rep controls) plus the
//! central 3D viewport, and only re-renders the scene when something changed.

use std::path::PathBuf;

use eframe::egui;
use molar::prelude::{AtomLike, AtomProvider, ParticleIterProvider, SsAlgorithm, State};
#[cfg(not(target_arch = "wasm32"))]
use molar::prelude::FileHandler;

use crate::camera::{Ao, Background, BgKind, Camera, Corner, CueMode, DepthCue, Projection};
use crate::color::{ChargeKind, ColorMethod};
use crate::data;
use crate::geometry::{self, RepKind, RepParams};
use crate::history::{EditState, History};
use crate::launch::AppLaunch;
use crate::material::{Material, MaterialParams};
use crate::minimize::{Bond, BondOrderExt};
use crate::pick::{self, PickMode, SelectionMode};
use crate::render::SceneRenderer;
#[cfg(not(target_arch = "wasm32"))]
use crate::render::SphereInstance;
use crate::scene::{
    self, GroupId, MolId, MoleculeSource, Representation, Reveal, Scene, SettingsTab,
};
use crate::secstruct::SsMap;
#[cfg(not(target_arch = "wasm32"))]
use crate::session::{Session, ViewState};
use crate::settings::{RepDefaults, Settings, ThemeMode};
#[cfg(not(target_arch = "wasm32"))]
use crate::scene::{MolGroup, TrajLoad};
use crate::trajectory::{LoadMode, LoadMsg, LoadOptions, LoopMode, Trajectory};

use egui_phosphor::regular as icon;

// `pub(crate)`: the ray tracer gathers interaction dashes through `build::build_interactions`
// too, so the trace shows the same contact lines the raster does.
mod align_dialog;
mod ligand;
pub use ligand::MoleculeEvent;
mod animation;
pub use animation::PreparedMovie;
#[cfg(not(target_arch = "wasm32"))]
mod movie;
#[cfg(not(target_arch = "wasm32"))]
mod background_movie;
pub(crate) mod build;
mod commands;
mod groups;
mod dihedral;
#[cfg(not(target_arch = "wasm32"))]
mod docking_dialog;
mod draw;
mod draw_input;
mod draw_undo;
mod export;
mod init;
pub(crate) mod startup;
mod loaders;
mod loading;
mod meshes;
mod overlay;
mod panels;
mod pickers;
mod rep_panel;
mod labels;
mod session_io;
mod settings_dialog;
#[cfg(not(target_arch = "wasm32"))]
mod unobstructed_job;
mod viewport;
mod widgets;

use draw::DrawSession;
use loaders::{DeleteFramesDialog, LoadDialog};
// Only `ModalState` is named here (the five modal field types); the shell itself is
// imported by each module that draws a modal.
use widgets::ModalState;


/// Workaround for a winit/egui IME bug seen on recent Wayland compositors: while a
/// text field is focused the compositor streams `Ime(Disabled)` events and delivers
/// every typed character as `Ime(Commit(..))` *without* a preceding `Ime(Enabled)` or
/// `Ime(Preedit)`. egui's `TextEdit` only honors a commit when its (preedit-derived)
/// IME cursor matches the live cursor, and that IME cursor is only updated by
/// `Enabled`/`Preedit` — so it stays at the post-focus position and only the **first**
/// keystroke is accepted; every later one (and any edit of pre-existing text) is
/// silently dropped, though paste and backspace still work. Rewriting each
/// `Ime(Commit(s))` into a plain `Text(s)` event routes it through egui's ungated
/// insertion path, and dropping the stray `Ime` events stops them from confusing the
/// state machine. Selection/name fields are ASCII, so IME composition isn't needed.
///
/// Linux-only: X11 emits no `Commit` events (characters arrive as `Text`), so this is
/// a no-op there, and macOS/Windows IME (which works) is left untouched.
#[cfg(target_os = "linux")]
fn defuse_broken_ime(ctx: &egui::Context) {
    ctx.input_mut(|i| {
        if !i.events.iter().any(|e| matches!(e, egui::Event::Ime(_))) {
            return;
        }
        for ev in &mut i.events {
            if let egui::Event::Ime(egui::ImeEvent::Commit(s)) = ev {
                let s = std::mem::take(s);
                *ev = egui::Event::Text(s);
            }
        }
        i.events.retain(|e| !matches!(e, egui::Event::Ime(_)));
    });
}


pub struct App {
    renderer: SceneRenderer,
    camera: Camera,
    preview: Option<animation::Preview>,
    #[cfg(not(target_arch = "wasm32"))]
    movie_job: Option<movie::MovieJob>,
    #[cfg(not(target_arch = "wasm32"))]
    background_movie: Option<background_movie::BackgroundMovie>,
    #[cfg(not(target_arch = "wasm32"))]
    movie_dialog: Option<ModalState<movie::MovieDialog>>,
    scene: Scene,
    /// Persisted program settings (theme, render quality, new-document defaults,
    /// behavior). Loaded on launch from the platform config dir; edited via the
    /// settings dialog (see [`SettingsDialog`]).
    settings: Settings,
    /// Effective defaults for a new representation = `settings.reps`, with the kind
    /// overridden by the `MOLAR_VIS_DEBUG_REP` env hook. Recomputed when settings
    /// change. Used for the initial rep of each loaded molecule + the add-rep button.
    rep_defaults: RepDefaults,
    /// Open live settings editor and its opening snapshot, if any.
    settings_dialog: Option<SettingsDialog>,
    /// Hide the molecule controls while retaining a restore button in the view toolbar.
    side_panel_collapsed: bool,
    selection_toolbar_visible: bool,
    loading_context: egui::Context,
    #[cfg(not(target_arch = "wasm32"))]
    loading_jobs: std::collections::VecDeque<loading::Job>,
    async_load_progress: std::collections::HashMap<MolId, loading::AsyncProgress>,
    last_settings_page: SettingsPage,
    /// Camera at the last 3D render; `None` forces a render.
    last_render_camera: Option<Camera>,
    last_size: [u32; 2],
    label_editor: Option<labels::LabelEditor>,
    viewport_labels: labels::ViewportLabels,
    /// Set when visibility/structure changed in a way the camera/geometry flags
    /// don't capture (forces one re-render).
    view_dirty: bool,
    status: String,
    /// Interactive search snapshot; dropping it cancels the worker and discards its result.
    #[cfg(not(target_arch = "wasm32"))]
    unobstructed_job: Option<unobstructed_job::ViewJob>,
    history: History,
    /// Number of steps to undo/redo this frame (set by keyboard or the toolbar
    /// dropdowns), applied after the panel is drawn.
    pending_undo_n: Option<usize>,
    pending_redo_n: Option<usize>,
    /// Everything that produces an image outside the live rasterized viewport: the ray
    /// tracer's jobs, the image export, and the debug UI screenshot. See [`RtState`].
    rt: RtState,
    /// Open trajectory-load dialog, if any (one at a time).
    load_dialog: Option<ModalState<LoadDialog>>,
    /// Open "Load docking data…" dialog, if any (native: it reads several files from disk).
    #[cfg(not(target_arch = "wasm32"))]
    docking_dialog: Option<ModalState<docking_dialog::DockingDialog>>,
    /// Open **Analysis ▸ Align…** dialog, if any. A non-modal window (it is driven partly by
    /// clicks on the tree / the 3-D view), so it is not a [`ModalState`].
    align_dialog: Option<align_dialog::AlignDialog>,
    /// Open "delete trajectory frames" dialog, if any.
    delete_frames_dialog: Option<ModalState<DeleteFramesDialog>>,
    /// Open "rename molecule" dialog: the target molecule + the edit buffer.
    rename_dialog: Option<ModalState<RenameDialog>>,
    /// Picking mode (top view-toolbar dropdown). `Click` shows the hovered atom's
    /// identity + glow and selects it on click; `Lasso` drags a freehand selection
    /// polygon.
    pick_mode: PickMode,
    /// How a lasso expands its hit atoms (viewport-overlay dropdown): exact atoms,
    /// whole residues, or heavy atoms + their bonded hydrogens.
    selection_mode: SelectionMode,
    /// In-progress lasso polygon (viewport pixel coords), accumulated while
    /// dragging in `PickMode::Lasso`. Empty when not lassoing. Transient view state.
    lasso_path: Vec<egui::Pos2>,
    /// Active **"choose a representation"** mode, or `None` — and what the choice is for.
    /// While set, hovering a rep's geometry (viewport) or a rep row (panel) highlights the
    /// whole rep and clicking delivers it; Esc / empty-click cancels. Transient.
    rep_pick: Option<RepPick>,
    /// Active **"pick the rotation centre"** mode (VMD's `c`): the `C` key or the toolbar
    /// button turns it on; the next click on an atom makes that atom the centre of rotation
    /// (`Camera::set_center`). Esc / empty-click cancels. Transient.
    center_pick: bool,
    /// The UI theme the viewport background was last matched to, so a theme change can be
    /// detected (`System` mode also flips at runtime when the desktop does). See
    /// `follow_theme_background`.
    themed_bg: Option<egui::Theme>,
    /// Result of the last [Compute charges] press, as `(rep index, message)` for the
    /// molecule it ran on — shown in that rep's **Color** tab. A leading `!` marks an
    /// error (rendered red); anything else is an informational summary. Transient.
    charge_status: Option<(usize, String)>,
    /// Last cursor NDC the hover detail lens was rebuilt at, so it only rebuilds as
    /// the cursor actually moves (the fade follows the ray, so any move rebuilds).
    last_lens_ndc: Option<(f32, f32)>,
    /// Last completed GPU hover pick `(mol, rep, atom)` (native only). The async
    /// id-buffer readback lags a frame or two, so the hit is cached here and the
    /// `PickHit` is rebuilt from it each frame. `None` = nothing hovered.
    #[cfg(not(target_arch = "wasm32"))]
    hover_pick: Option<(usize, usize, usize)>,
    /// Pick-target pixel of the last requested GPU pick (native). A new pick is only
    /// requested when the cursor moves or the view changes, so a stationary hover
    /// stays idle (0 GPU) instead of re-picking every frame.
    #[cfg(not(target_arch = "wasm32"))]
    last_pick_px: Option<(u32, u32)>,
    /// Browser file-open channel: the async `<input type=file>` picker reads the
    /// chosen file and sends `(filename, bytes)` here; `ui()` drains it and loads
    /// the structure. Cloned per pick; the receiver is polled each frame. Wasm only.
    #[cfg(target_arch = "wasm32")]
    file_tx: std::sync::mpsc::Sender<(String, Vec<u8>)>,
    #[cfg(target_arch = "wasm32")]
    file_rx: std::sync::mpsc::Receiver<(String, Vec<u8>)>,
    /// Browser trajectory-load channel: the picker sends `(molecule, filename,
    /// bytes)` here; `ui()` drains it into an incremental [`data::traj_wasm::TrajStream`]
    /// per molecule (in `wasm_loaders`), whose frames are streamed into the
    /// trajectory a batch per frame. Wasm only.
    #[cfg(target_arch = "wasm32")]
    traj_tx: std::sync::mpsc::Sender<(MolId, String, Vec<u8>)>,
    #[cfg(target_arch = "wasm32")]
    traj_rx: std::sync::mpsc::Receiver<(MolId, String, Vec<u8>)>,
    #[cfg(target_arch = "wasm32")]
    mesh_tx: std::sync::mpsc::Sender<(MolId, String, Vec<u8>)>,
    #[cfg(target_arch = "wasm32")]
    mesh_rx: std::sync::mpsc::Receiver<(MolId, String, Vec<u8>)>,
    /// Active interactive-drawing session (Draw mode), or `None` when off. Mutually
    /// exclusive with the pick modes (`pick_mode`): turning Draw on forces `pick_mode
    /// = Off`, and choosing any pick mode clears `draw`. See the Draw-mode types at
    /// the bottom of this file.
    draw: Option<DrawSession>,
    /// The molecule open in the drawing editor as of the last geometry rebuild.
    /// When it changes (Draw toggled, scope re-pointed), every rep is re-marked dirty so the
    /// gray colors on other molecules are applied or removed. See [`App::draw_gray_active`].
    last_gray_active: Option<MolId>,
    /// External command channel for the native Python module (`molar_vis_py`) and the
    /// wasm JavaScript API (`molar_vis_js`): jobs queued from the host are drained + run
    /// with `&mut App` at the top of each `ui()`, so an external driver can control the
    /// running viewer. `None` for the standalone app (native + the trunk web demo);
    /// connected by `molar_vis_py::spawn` / `molar_vis_js::start`. See [`AppJob`].
    jobs_rx: Option<std::sync::mpsc::Receiver<AppJob>>,
    edit_subscriptions: Vec<ligand::EditSubscription>,
    /// A clone of eframe's wgpu render state (device/queue/adapter), captured at
    /// construction from `cc.wgpu_render_state`. It lets an external host (the native
    /// Python module) drive an **offscreen** render-to-file from an [`AppJob`], which
    /// only gets `&mut App` and so has no `eframe::Frame` to pull the render state from.
    /// `None` if eframe wasn't created with the wgpu backend. Native-only (the offscreen
    /// file-render path — [`App::render_to_file`] — is native).
    #[cfg(not(target_arch = "wasm32"))]
    render_state: Option<eframe::egui_wgpu::RenderState>,
}


/// A unit of work run on the viewer (UI) thread with mutable [`App`] access. The
/// native Python module (and the wasm JavaScript API) send these over a channel (e.g.
/// "add this shared molecule", "set this rep's style"); they're drained at the top of
/// each [`App::ui`].
///
/// Native: the closure is `Send` so it can cross the Python→UI thread boundary (it may
/// capture pyo3 `Py<_>` handles, which are `Send`). Wasm is single-threaded — the
/// channel never crosses a thread — so the `Send` bound is dropped there, which lets a
/// closure capture non-`Send` data like the `Rc<System>` the JS `Visualizer` shares.
#[cfg(not(target_arch = "wasm32"))]
pub type AppJob = Box<dyn FnOnce(&mut App) + Send>;
#[cfg(target_arch = "wasm32")]
pub type AppJob = Box<dyn FnOnce(&mut App)>;


/// What a picked representation is for — the destination of the one "choose a rep" gesture
/// (finger cursor, whole-rep glow, click in the tree *or* in the 3-D view, Escape to cancel).
///
/// The gesture is the same wherever the answer goes, so it stays one mechanism with a
/// destination attached rather than one flag per feature that wants it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum RepPick {
    /// Assign it as the partner of this Interactions rep, given as `(molecule, rep)`.
    Partner(MolId, usize),
    /// Fill this side of the alignment dialog from it.
    Align(align_dialog::AlignSide),
}

/// Tabs in the program-settings dialog (the cogwheel modal).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum SettingsPage {
    #[default]
    Appearance,
    Rendering,
    View,
    Representations,
    Styles,
    Materials,
    Interactions,
    Colors,
    Behavior,
}


/// Offscreen rendering and capture: the ray tracer's jobs plus the two things they feed,
/// the image export and the debug UI screenshot.
///
/// These nine fields are the one genuinely cohesive cluster in `App` — they are read and
/// written together, several at a time, by `draw_viewport`'s trace controller and by
/// `export.rs` (`viewport.rs:122-124` reads three, `:179-188` writes three, `export.rs`
/// writes five in six lines). Nothing outside those two modules touches any of them.
#[derive(Default)]
struct RtState {
    /// Scene geometry changed since the tracer last uploaded it (re-gather before the next
    /// trace). Also set on a camera change, since a multi-order bond's strands and a line's
    /// world radius are baked at gather time from the traced camera.
    scene_dirty: bool,
    /// A trace was just requested but has not started: its "Ray tracing…/Saving…" overlay is
    /// shown for `warm_shown`'s frame first, then the (possibly blocking) scene gather + trace
    /// begin run — so the overlay appears immediately rather than after the gather.
    warm: Option<RtKind>,
    warm_shown: bool,
    /// A trace in progress, pumped a few tile-submits per frame so the UI stays responsive.
    job: Option<RtJob>,
    /// A finished R-key still is showing, held until any camera/scene/size change drops back
    /// to the realtime view.
    still: bool,
    /// Pending "Save image" request: the supersampling scale (× the viewport). Set by the
    /// dialog, serviced after `draw_viewport` (where the wgpu render state is available).
    export_request: Option<u32>,
    /// Wasm only: an in-flight image readback + its download filename, polled each frame until
    /// the GPU→CPU map resolves (native exports synchronously, so it needs no slot).
    #[cfg(target_arch = "wasm32")]
    pending_capture: Option<(crate::render::CaptureReadback, String)>,
    /// Open "Render ▸ Image…" save dialog (the chosen output scale), if any.
    image_dialog: Option<ModalState<ImageDialog>>,
    /// Frames elapsed for the `MOLAR_VIS_DEBUG_SAVE_UI` verification hook (it needs a few to
    /// let the panels settle — and egui's `Area` fade-in run out — before requesting egui's
    /// screenshot). Native-only.
    #[cfg(not(target_arch = "wasm32"))]
    debug_ui_frames: u32,
}

/// A just-requested ray trace, held one frame so its overlay paints before the (blocking)
/// scene gather, then turned into the matching [`RtJob`].
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum RtKind {
    /// The R-key viewport still.
    Still,
    /// A "Save image" file render at `scale ×` the viewport to `path` (the destination is
    /// chosen up front, before the render).
    Save { scale: u32, path: std::path::PathBuf },
}

/// An in-progress ray trace, pumped a few tile-submits per frame so the UI stays responsive.
/// At most one runs at a time (they share the tracer's accumulator + cursor).
// The ray tracer needs compute (WebGPU/native); on the WebGL2 wasm build it never runs, so
// this is dead there.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum RtJob {
    /// The R-key viewport still: traces into the 1× display texture; on completion the result
    /// is held (`rt_still`) until the camera moves.
    Still,
    /// A "Save image" file render at `out` resolution to `path` (native): trace, then read
    /// back + write the PNG to the pre-chosen `path`. `reading` holds the GPU→CPU readback once
    /// the trace has converged.
    Save {
        out: [u32; 2],
        path: std::path::PathBuf,
        reading: Option<crate::render::CaptureReadback>,
        label_scale: f32,
    },
}

/// The Render ▸ Image… save dialog: the chosen output size (a multiple of the viewport).
/// Format is PNG-only for now (a disabled dropdown, room to grow).
struct ImageDialog {
    /// Output size as a multiple of the viewport (1× / 2× / 4×).
    scale: u32,
}

/// Shared live settings editor and opening snapshot for Revert.
struct SettingsDialog {
    original: Settings,
    original_reps: Vec<(MolId, Vec<crate::history::RepState>, f32, LoopMode)>,
    original_bonds: Vec<(MolId, Vec<Bond>, Vec<Bond>)>,
    bonds_changed: bool,
    reps_changed: bool,
    playback_changed: bool,
    tab: SettingsPage,
    view_page: ViewPage,
    style_page: RepKind,
    material_page: Material,
    preview: Option<settings_dialog::SettingsPreview>,
    popup: bool,
    anchor: egui::Rect,
    last_rect: Option<egui::Rect>,
    child_popup_open: bool,
    save_error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ViewPage {
    #[default]
    Camera,
    Lighting,
    Scene,
}

/// The "rename molecule" dialog: the target molecule and the edit buffer.
struct RenameDialog {
    mol: MolId,
    name: String,
}

/// How a lasso gesture combines with the molecule's existing active selection.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LassoOp {
    /// Plain drag: the lasso becomes the new active selection.
    Replace,
    /// Shift+drag: union the lassoed atoms into the active selection.
    Add,
    /// Ctrl/⌘+drag: remove the lassoed atoms from the active selection.
    Subtract,
}

impl Scene {
    /// For each shared (pymolar-backed) molecule whose external coordinates changed
    /// since we last rendered, mark its geometry coords-dirty so the render loop
    /// re-reads them. That's how a Python-side `sel.translate(...)` (which mutates the
    /// shared `State` in place) shows up live. Change is detected by polling the
    /// source's coordinate version counter (lock-free, no GIL) and comparing it to the
    /// last-rendered value — so a *static* shared molecule costs nothing and the
    /// viewer's "idle = 0 GPU" still holds. Cheap rebuild (reuses the cached secondary
    /// structure, no DSSP). Only runs while the external (Python) channel is connected.
    fn mark_shared_dirty(&mut self) {
        for mol in &mut self.molecules {
            if !mol.data.is_shared() {
                continue;
            }
            let version = mol.data.coords_version();
            if version == mol.shared_coords_version {
                continue; // coordinates unchanged since the last render
            }
            mol.shared_coords_version = version;
            // Shared-source polling doesn't drive the GPU pick buffer → pick = false.
            mol.mark_coords_dirty(false);
        }
    }
}

fn apply_color_preferences(
    scene: &mut Scene,
    settings: &mut Settings,
    defaults: &mut RepDefaults,
    colors: crate::color::ColorPreferences,
) -> Result<(), String> {
    if !colors.continuous.midpoint.is_finite()
        || !(0.01..=0.99).contains(&colors.continuous.midpoint)
        || colors.categorical.is_empty()
        || colors.elements.keys().any(|&n| n > 118)
    {
        return Err("invalid color preferences: midpoint must be 0.01..=0.99, palette must be nonempty, elements must be 0..=118".into());
    }
    settings.colors = colors.clone();
    let preferences = std::sync::Arc::new(colors);
    defaults.colors = preferences.clone();
    for mol in &mut scene.molecules {
        mol.hover_detail_dirty = true;
        for rep in &mut mol.reps {
            rep.color_preferences = preferences.clone();
            rep.geom_dirty = true;
        }
    }
    Ok(())
}

#[cfg(test)]
mod external_color_api_tests {
    use super::*;

    #[test]
    fn palette_edits_reach_existing_and_future_representations() {
        let raw = crate::data::load(std::path::Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"), "/../../tests/export_4677470_10902_4.sdf"
        ))).unwrap();
        let mut scene = Scene::default();
        let mut settings = Settings::default();
        let mut defaults = App::effective_rep_defaults(&settings);
        scene.add(raw, &defaults);
        for count in [1, 19] {
            let mut colors = settings.colors.clone();
            colors.categorical = vec![[count as u8, 42, 93, 255]; count];
            colors.continuous.midpoint = 0.34;
            apply_color_preferences(&mut scene, &mut settings, &mut defaults, colors.clone()).unwrap();
            assert_eq!(settings.colors, colors);
            assert_eq!(scene.molecules[0].reps[0].color_spec().preferences.categorical.len(), count);
            assert!(scene.molecules[0].reps[0].geom_dirty);
            let new_rep = crate::scene::Representation::from_defaults(&defaults);
            assert_eq!(new_rep.color_spec().preferences.categorical.len(), count);
        }
        let previous = settings.colors.clone();
        let mut invalid = previous.clone();
        invalid.categorical.clear();
        assert!(apply_color_preferences(&mut scene, &mut settings, &mut defaults, invalid).is_err());
        assert_eq!(settings.colors, previous);
        for preset in crate::ColorPreset::ALL {
            let mut colors = settings.colors.clone();
            preset.apply(&mut colors);
            apply_color_preferences(&mut scene, &mut settings, &mut defaults, colors.clone()).unwrap();
            assert_eq!(scene.molecules[0].reps[0].color_spec().preferences.preset(), Some(preset));
            assert_eq!(*crate::scene::Representation::from_defaults(&defaults).color_spec().preferences, colors);
            assert!(scene.molecules[0].reps[0].geom_dirty);
        }
    }
}

impl App {
    /// Control the selection sidebar and viewport toolbar independently.
    /// These host-specific settings are not saved as user preferences.
    pub fn set_ui_visibility(&mut self, selection_panel: bool, selection_toolbar: bool) {
        self.side_panel_collapsed = !selection_panel;
        self.selection_toolbar_visible = selection_toolbar;
        self.view_dirty = true;
    }

    pub fn ui_visibility(&self) -> (bool, bool) {
        (!self.side_panel_collapsed, self.selection_toolbar_visible)
    }

    /// Clear the document while preserving the viewer's background and UI visibility.
    pub fn clear(&mut self) {
        let background = self.camera.background;
        self.new_session();
        self.camera.background = background;
    }

    pub fn molecule_ids(&self) -> Vec<u64> {
        self.scene.molecules.iter().map(|m| m.id.0).collect()
    }

    pub fn rep_ids(&self, mol_id: u64) -> Result<Vec<u64>, String> {
        let index = self.resolve_molecule(mol_id)?;
        Ok(self.scene.molecules[index].reps.iter().map(|r| r.id.0).collect())
    }

    pub fn resolve_molecule(&self, id: u64) -> Result<usize, String> {
        self.scene.mol_index(crate::scene::MolId(id))
            .ok_or_else(|| format!("stale molecule handle {id}"))
    }

    pub fn resolve_rep(&self, mol_id: u64, rep_id: u64) -> Result<(usize, usize), String> {
        let mi = self.resolve_molecule(mol_id)?;
        if let Some(ri) = self.scene.molecules[mi].reps.iter().position(|r| r.id.0 == rep_id) {
            return Ok((mi, ri));
        }
        // A shared representation moves to the group's shown member. Existing
        // handles must continue addressing that same representation after a switch.
        if let Some(gi) = self.scene.molecules[mi].group.and_then(|g| self.scene.group_index(g)) {
            let group = &self.scene.groups[gi];
            if let Some(shown) = group.members.get(group.current).and_then(|id| self.scene.mol_index(*id)) {
                if let Some(ri) = self.scene.molecules[shown].reps.iter().position(|r| r.id.0 == rep_id) {
                    return Ok((shown, ri));
                }
            }
        }
        Err(format!("stale representation handle {rep_id} on molecule {mol_id}"))
    }

    pub fn add_shared_molecule_with_id(
        &mut self,
        id: u64,
        source: Box<dyn crate::moldata::SharedSource>,
        name: String,
    ) -> Result<(), String> {
        let was_empty = self.scene.molecules.is_empty();
        let bond_params = self.settings.behavior.bond_params();
        self.scene.add_shared_with_id(crate::scene::MolId(id), name, source, &bond_params, &self.rep_defaults)?;
        let index = self.resolve_molecule(id)?;
        self.scene.selected_mol = Some(index);
        let mol = &mut self.scene.molecules[index];
        mol.trajectory.speed_fps = self.settings.behavior.traj_fps;
        mol.trajectory.loop_mode = self.settings.behavior.loop_mode;
        if was_empty {
            if let Some((min, max)) = self.scene.bbox() { self.reframe_camera(min, max); }
        }
        self.view_dirty = true;
        Ok(())
    }

    /// Remove a representation without replacing it or changing the camera.
    pub fn remove_rep_by_id(&mut self, mol_id: u64, rep_id: u64) -> Result<(), String> {
        let (mi, ri) = self.resolve_rep(mol_id, rep_id)?;
        let mol = &mut self.scene.molecules[mi];
        mol.delete_rep(ri, ri < mol.n_shared);
        self.view_dirty = true;
        Ok(())
    }

    pub fn add_rep_default_with_id(&mut self, mol_id: u64, rep_id: u64) -> Result<(), String> {
        let mi = self.resolve_molecule(mol_id)?;
        let ri = self.add_rep_default(mi)?;
        self.scene.molecules[mi].reps[ri].id = crate::scene::RepId(rep_id);
        Ok(())
    }

    pub fn add_interactions_rep_with_id(&mut self, mol_id: u64, rep_id: u64, partner_mol_id: u64, partner_rep_id: u64) -> Result<(), String> {
        let mi = self.resolve_molecule(mol_id)?;
        let (pm, pr) = self.resolve_rep(partner_mol_id, partner_rep_id)?;
        let ri = self.add_interactions_rep(mi, pm, pr)?;
        self.scene.molecules[mi].reps[ri].id = crate::scene::RepId(rep_id);
        Ok(())
    }
    /// Set the orbit pivot in viewer nanometers.
    pub fn set_rotation_center_xyz(&mut self, point: [f32; 3]) {
        self.set_rotation_center(glam::Vec3::from_array(point));
    }
    /// Install the external job channel (native Python module). Jobs sent on the
    /// paired `Sender` are run on the UI thread each frame; while connected, the
    /// viewport polls for them so commands from Python apply within a frame or two.
    pub fn set_jobs(&mut self, rx: std::sync::mpsc::Receiver<AppJob>) {
        self.jobs_rx = Some(rx);
    }

    /// Apply a browser host edit between frames, notify observers and schedule its paint.
    #[cfg(target_arch = "wasm32")]
    pub fn update_from_host<T>(&mut self, edit: impl FnOnce(&mut Self) -> T) -> T {
        let result = edit(self);
        self.publish_molecule_edits();
        self.loading_context.request_repaint();
        result
    }

    /// Current shared color preferences, including any persisted edits.
    pub fn color_preferences(&self) -> crate::color::ColorPreferences {
        self.settings.colors.clone()
    }

    pub fn color_preferences_json(&self) -> Result<String, String> {
        serde_json::to_string(&self.settings.colors).map_err(|e| crate::errors::error_chain(&e))
    }

    /// Apply a viewer color preset while retaining the discrete palette.
    pub fn set_color_preset(&mut self, preset: crate::ColorPreset) -> Result<(), String> {
        let mut colors = self.color_preferences();
        preset.apply(&mut colors);
        self.set_color_preferences(colors)
    }

    pub fn color_preset_name(&self) -> &'static str {
        self.settings.colors.preset().map_or("Custom", crate::ColorPreset::name)
    }

    /// Apply editable colors to all representations and new-representation defaults.
    pub fn set_color_preferences(
        &mut self,
        colors: crate::color::ColorPreferences,
    ) -> Result<(), String> {
        apply_color_preferences(&mut self.scene, &mut self.settings, &mut self.rep_defaults, colors)?;
        self.view_dirty = true;
        Ok(())
    }

    pub fn save_settings(&self) -> Result<(), String> {
        self.settings
            .save()
            .map_err(|e| format!("could not save settings: {e}", e = crate::errors::error_chain(&e)))
    }

    /// Run queued host jobs, releasing the receiver borrow before each callback.
    /// Returns whether a sender may still submit work after the queue is drained.
    fn run_external_jobs(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;

        // Stop draining as soon as a movie starts. Commands behind it remain queued
        // until export has restored the scene, including commands sent in the same batch.
        for _ in 0..1024 {
            #[cfg(not(target_arch = "wasm32"))]
            if self.movie_job.is_some() {
                break;
            }
            let Some(rx) = &self.jobs_rx else {
                return false;
            };
            let job = match rx.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return false,
            };
            job(self);
            self.publish_molecule_edits();
        }
        true
    }

    /// Advance the windowless host. Keep polling while a client can submit jobs or
    /// an accepted load, movie export, or camera animation still needs the host.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn pump_headless(&mut self, ctx: &egui::Context) -> bool {
        self.service_loading(ctx);
        let connected = self.run_external_jobs();
        // No `ui()` frame runs here to poll shared molecules for host-side edits.
        self.scene.mark_shared_dirty();
        let exporting = self.service_movie_with(ctx, None);
        self.service_animation(ctx);
        connected
            || !self.loading_jobs.is_empty()
            || exporting
            || self.preview.is_some()
            || self
                .background_movie
                .as_ref()
                .is_some_and(|job| !job.handle.is_done())
    }

    // --- External (native Python module) API, run via `AppJob`s on the UI thread. ---

    /// Add a molecule backed by a shared external source (pymolar), rendered
    /// zero-copy. Frames the camera if it's the first molecule. Returns its index.
    pub fn add_shared_molecule(
        &mut self,
        source: Box<dyn crate::moldata::SharedSource>,
        name: String,
    ) -> Result<usize, String> {
        let was_empty = self.scene.molecules.is_empty();
        let bond_params = self.settings.behavior.bond_params();
        self.scene
            .add_shared(name, source, &bond_params, &self.rep_defaults)?;
        let idx = self.scene.molecules.len() - 1;
        self.scene.selected_mol = Some(idx);
        if let Some(mol) = self.scene.molecules.last_mut() {
            mol.trajectory.speed_fps = self.settings.behavior.traj_fps;
            mol.trajectory.loop_mode = self.settings.behavior.loop_mode;
        }
        if was_empty {
            if let Some((min, max)) = self.scene.bbox() {
                self.reframe_camera(min, max);
            }
        }
        self.view_dirty = true;
        Ok(idx)
    }

    /// Whether molecule `mol` is currently shown.
    pub fn molecule_visible(&self, mol: usize) -> Result<bool, String> {
        self.scene.molecules.get(mol).map(|m| m.visible)
            .ok_or_else(|| format!("no molecule {mol}"))
    }

    /// Show or hide molecule `mol` through the shared scene-command path.
    pub fn set_molecule_visible(&mut self, mol: usize, visible: bool) -> Result<(), String> {
        self.execute_command(crate::script::Command::ShowMol { mol, visible })
    }

    /// Create a styled representation, removing it again if the selection or appearance is invalid.
    pub fn add_styled_rep(&mut self, mol: u64, selection: &str, style: &str, color: &str) -> Result<u64, String> {
        let rep = crate::reserve_rep_id().0;
        self.add_rep_default_with_id(mol, rep)?;
        let result = (|| {
            let (mi, ri) = self.resolve_rep(mol, rep)?;
            self.set_rep_selection_text(mi, ri, selection)?;
            self.set_rep_style(mi, ri, style)?;
            self.set_rep_color(mi, ri, color)?;
            if style == "ballstick" {
                self.set_ballstick_bonds(mi, ri, 0.15, 0.5)?;
            }
            Ok(rep)
        })();
        if result.is_err() {
            self.remove_rep_by_id(mol, rep)?;
        }
        result
    }

    /// Toggle a representation without rebuilding its geometry.
    pub fn set_rep_visible(&mut self, mol_id: u64, rep_id: u64, visible: bool) -> Result<(), String> {
        let (mi, ri) = self.resolve_rep(mol_id, rep_id)?;
        self.scene.molecules[mi].reps[ri].visible = visible;
        self.view_dirty = true;
        Ok(())
    }

    /// Show or hide the molecule's native periodic-box wireframe.
    pub fn set_molecule_box_visible(&mut self, mol: usize, visible: bool) -> Result<(), String> {
        let molecule = self.scene.molecules.get_mut(mol).ok_or_else(|| format!("no molecule {mol}"))?;
        molecule.show_box = visible;
        molecule.box_dirty = true;
        self.view_dirty = true;
        Ok(())
    }

    /// Append a default representation to molecule `mol`; returns the new rep index.
    pub fn add_rep_default(&mut self, mol: usize) -> Result<usize, String> {
        self.execute_command(crate::script::Command::AddRep { mol })?;
        let n = self
            .scene
            .molecules
            .get(mol)
            .map(|m| m.reps.len())
            .ok_or_else(|| format!("no molecule {mol}"))?;
        Ok(n.saturating_sub(1))
    }

    /// Set representation `(mol, rep)`'s draw style (e.g. "vdw", "cartoon").
    pub fn set_rep_style(&mut self, mol: usize, rep: usize, kind: &str) -> Result<(), String> {
        self.execute_command(crate::script::Command::Style {
            mol,
            rep: crate::script::RepRef::Index(rep),
            kind: kind.to_string(),
        })
    }

    /// Set representation `(mol, rep)`'s color scheme (e.g. "chain", "ss").
    pub fn set_rep_color(&mut self, mol: usize, rep: usize, method: &str) -> Result<(), String> {
        self.execute_command(crate::script::Command::Color {
            mol,
            rep: crate::script::RepRef::Index(rep),
            method: method.to_string(),
        })
    }

    /// Set representation `(mol, rep)`'s material (e.g. "Transparent").
    pub fn set_rep_material(&mut self, mol: usize, rep: usize, name: &str) -> Result<(), String> {
        self.execute_command(crate::script::Command::Material {
            mol,
            rep: crate::script::RepRef::Index(rep),
            name: name.to_string(),
        })
    }

    /// Set a representation's selection without replacing its expression with atom indices.
    pub fn set_rep_selection_text(&mut self, mol: usize, rep: usize, text: &str) -> Result<(), String> {
        self.execute_command(crate::script::Command::Select {
            mol,
            rep: crate::script::RepRef::Index(rep),
            text: text.to_string(),
        })
    }

    /// Set representation `(mol, rep)`'s selection to exactly `indices` (e.g. a
    /// pymolar `Sel`'s atoms), via a compact `index lo:hi …` selection string.
    pub fn set_rep_selection(&mut self, mol: usize, rep: usize, indices: &[usize]) -> Result<(), String> {
        let text = crate::pick::index_selection_string(indices)
            .ok_or("selection is empty")?;
        self.execute_command(crate::script::Command::Select {
            mol,
            rep: crate::script::RepRef::Index(rep),
            text,
        })
    }

    /// Append an **Interactions** representation to molecule `mol`, detecting non-covalent
    /// contacts against the partner representation `(partner_mol, partner_rep)`. Wires the
    /// same [`Representation::partner`] the interactive partner-picker sets (keyed by the
    /// partner molecule's [`MoleculeSource`]), so the build path is exactly the one
    /// `MOLAR_VIS_DEBUG_INTERACTIONS` and the docking loader use. Also shows dynamic
    /// receptor pocket lines within 0.6 nm of the ligand source rep. Returns the new rep index.
    pub fn add_interactions_rep(
        &mut self,
        mol: usize,
        partner_mol: usize,
        partner_rep: usize,
    ) -> Result<usize, String> {
        let n = self.scene.molecules.len();
        if mol >= n {
            return Err(format!("no molecule {mol} (have {n})"));
        }
        if partner_mol >= n {
            return Err(format!("no partner molecule {partner_mol} (have {n})"));
        }
        let partner_src = {
            let pm = &self.scene.molecules[partner_mol];
            if partner_rep >= pm.reps.len() {
                return Err(format!(
                    "partner molecule {partner_mol} has no rep {partner_rep} (has {})",
                    pm.reps.len()
                ));
            }
            pm.source.clone()
        };
        let mut rep = Representation::from_defaults(&RepDefaults {
            kind: RepKind::Interactions, ..self.rep_defaults.clone()
        });
        rep.partner = Some((partner_src, partner_rep));
        rep.sel_dirty = true;
        rep.geom_dirty = true;
        let m = &mut self.scene.molecules[mol];
        m.reps.push(rep);
        let ri = m.reps.len() - 1;
        self.scene.show_interaction_pocket(mol, ri, partner_mol, &self.rep_defaults);
        self.view_dirty = true;
        Ok(ri)
    }

    /// Set the two ball-and-stick bond controls without changing atom/bond radii.
    pub fn set_ballstick_bonds(&mut self, mol: usize, rep: usize, fluid_bonds: f32, color_blend: f32) -> Result<(), String> {
        if ![fluid_bonds, color_blend].iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)) {
            return Err("bond controls must be finite values between 0 and 1".into());
        }
        let molecule = self.scene.molecules.get_mut(mol).ok_or("no such molecule")?;
        let representation = molecule.reps.get_mut(rep).ok_or("no such representation")?;
        let RepParams::BallAndStick { bond_smoothing, bond_color_blend, .. } = &mut representation.params else {
            return Err("bond controls require a ball-and-stick representation".into());
        };
        *bond_smoothing = fluid_bonds;
        *bond_color_blend = color_blend;
        representation.geom_dirty = true;
        molecule.hover_detail_dirty = true;
        self.view_dirty = true;
        Ok(())
    }

    pub fn ballstick_bonds(&self, mol: usize, rep: usize) -> Result<[f32; 2], String> {
        let molecule = self.scene.molecules.get(mol).ok_or("no such molecule")?;
        let representation = molecule.reps.get(rep).ok_or("no such representation")?;
        match representation.params {
            RepParams::BallAndStick { bond_smoothing, bond_color_blend, .. } => Ok([bond_smoothing, bond_color_blend]),
            _ => Err("bond controls require a ball-and-stick representation".into()),
        }
    }

    /// Change this viewer's UI theme without writing saved preferences.
    pub fn set_theme(&mut self, name: &str) -> Result<(), String> {
        self.settings.appearance.theme = match name {
            "light" => ThemeMode::Light,
            "dark" => ThemeMode::Dark,
            "system" => ThemeMode::System,
            _ => return Err("theme must be light, dark, or system".into()),
        };
        crate::theme::apply(&self.loading_context, &self.settings.appearance);
        self.loading_context.request_repaint();
        Ok(())
    }

    pub fn theme_name(&self) -> &'static str {
        match self.settings.appearance.theme {
            ThemeMode::Light => "light",
            ThemeMode::Dark => "dark",
            ThemeMode::System => "system",
        }
    }

    /// Validate all supplied geometry parameters before changing the representation.
    pub fn set_rep_params(
        &mut self, mol: usize, rep: usize, updates: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), String> {
        let molecule = self.scene.molecules.get_mut(mol).ok_or("no such molecule")?;
        let representation = molecule.reps.get_mut(rep).ok_or("no such representation")?;
        let mut params = representation.params;
        for (name, value) in updates {
            params.set_named(name, value)?;
        }
        if params != representation.params {
            representation.params = params;
            representation.geom_dirty = true;
            molecule.hover_detail_dirty = true;
            self.view_dirty = true;
        }
        Ok(())
    }

    /// Set representation `(mol, rep)`'s line width in pixels. Supported by the **Lines**
    /// style (`RepParams::Lines { width, bond_color_blend }`) and the **Interactions** style (dashed-line
    /// width, `InteractionSettings::line_width`); every other style has no line width and
    /// returns an error. Line width is screen-space (constant at any zoom, VMD-style).
    pub fn set_rep_width(&mut self, mol: usize, rep: usize, width: f32) -> Result<(), String> {
        let m = self
            .scene
            .molecules
            .get_mut(mol)
            .ok_or_else(|| format!("no molecule {mol}"))?;
        let r = m
            .reps
            .get_mut(rep)
            .ok_or_else(|| format!("no rep {rep} on molecule {mol}"))?;
        match &mut r.params {
            RepParams::Lines { width: w, .. } => *w = width.max(1.0),
            RepParams::Interactions { settings } => settings.line_width = width.max(1.0),
            _ => return Err("this representation style has no line width".to_string()),
        }
        r.geom_dirty = true;
        self.view_dirty = true;
        Ok(())
    }

    /// Zoom the camera to fit exactly `indices` (a pymolar `Sel`'s atoms) of molecule
    /// `mol` — the same zoom-to-selection the focus API and the
    /// `MOLAR_VIS_DEBUG_FOCUS` hook drive (`Camera::focus_bbox`).
    pub fn focus_selection(&mut self, mol: usize, indices: &[usize]) -> Result<(), String> {
        let text = crate::pick::index_selection_string(indices).ok_or("selection is empty")?;
        let id = self.scene.molecules.get(mol).ok_or("no such molecule")?.id.0;
        self.program_view(crate::animation::ViewAction::Focus { mol: id, selection: text }, None, crate::animation::Easing::Smooth).map(|_| ())
    }

    /// Save the current scene + view as a JSON session file (public wrapper over the
    /// module-private `save_session_to`, for the Python API). Same path the
    /// `MOLAR_VIS_DEBUG_SAVE_SESSION` hook and the GUI "Save session" use.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn save_session_file(&mut self, path: &std::path::Path) {
        self.save_session_to(path);
    }

    /// Record `mol`'s session source as a structure file on disk, so a saved session
    /// reloads its atoms standalone. Used by the Python `add_mol(source_path=…)`: a
    /// shared (zero-copy) molecule otherwise serializes as in-memory bytes.
    pub fn set_molecule_source_file(&mut self, mol: usize, path: &str) -> Result<(), String> {
        let m = self.scene.molecules.get_mut(mol).ok_or_else(|| format!("no molecule {mol}"))?;
        m.source = crate::scene::MoleculeSource::File(std::path::PathBuf::from(path));
        Ok(())
    }

    /// Render the current scene **offscreen** to a PNG at `path`, at a window-independent
    /// `width × height`. Reuses the exact offscreen-render → GPU readback → PNG-encode path
    /// the `MOLAR_VIS_DEBUG_SAVE_IMAGE` (rasterizer) and `MOLAR_VIS_DEBUG_RAYTRACE`
    /// (`raytrace = true`) hooks use, blocking on the readback so the file is on disk when
    /// this returns. Runs on the UI thread (drive it via an [`AppJob`]); geometry is built
    /// first (`build::rebuild_dirty`) so cartoons/surfaces/interactions are present.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_to_file(
        &mut self,
        path: &std::path::Path,
        width: u32,
        height: u32,
        raytrace: bool,
        samples: u32,
    ) -> Result<(), String> {
        let rs = self
            .render_state
            .clone()
            .ok_or("wgpu render state unavailable (eframe must use the wgpu backend)")?;
        let (w, h) = (width.max(1), height.max(1));

        // A render runs as a host job, ahead of the loop's own poll of shared molecules,
        // so pick up host coordinate edits made just before it here.
        self.scene.mark_shared_dirty();

        // Build + upload any dirty geometry (cartoons, surfaces, interaction dashes),
        // exactly as the first `ui()` frame would — offscreen capture reads the built
        // buffers, so nothing is drawn until this runs.
        let gray_active = self.draw_gray_active();
        build::rebuild_dirty(
            &mut self.scene,
            &self.renderer,
            &self.settings,
            self.view_dirty,
            &rs,
            gray_active,
            false,
        );

        if raytrace {
            if !self.renderer.raytrace_supported() {
                return Err("ray tracing needs a compute-capable device".to_string());
            }
            self.renderer.prepare_raytrace(
                &rs,
                &self.scene,
                &self.camera,
                [w, h],
                self.settings.behavior.dashed_pbc_bonds,
            );
            match self.renderer.capture_traced_image(&rs, [w, h], &self.camera, samples, &self.scene) {
                Some(cap) => {
                    if let Err(error) = rs.device.poll(wgpu::PollType::wait_indefinitely()) {
                        log::error!("GPU polling failed: {}", crate::errors::error_chain(&error));
                    }
                    cap.read()
                        .save(path)
                        .map_err(|e| format!("save image failed: {e}", e = crate::errors::error_chain(&e)))
                }
                None => Err("ray tracing unavailable, or the scene is empty".to_string()),
            }
        } else {
            let aspect = w as f32 / h as f32;
            let view = self.camera.view();
            let proj = self.camera.proj(aspect);
            let cap = self.renderer.capture_begin(
                &rs,
                w,
                h,
                view,
                proj,
                &self.camera,
                &self.scene,
            );
            if let Err(error) = rs.device.poll(wgpu::PollType::wait_indefinitely()) {
                log::error!("GPU polling failed: {}", crate::errors::error_chain(&error));
            }
            cap.read()
                .save(path)
                .map_err(|e| format!("save image failed: {e}", e = crate::errors::error_chain(&e)))
        }
    }

    // --- View controls (mirror the view-settings UI), for the Python API. Camera
    // mutations re-render automatically (Camera `PartialEq` vs `last_render_camera`);
    // `view_dirty` also covers the non-camera `axes_on`. ---

    /// Orbit the camera by absolute angles in degrees (yaw about up, pitch about right).
    pub fn rotate_view(&mut self, yaw_deg: f32, pitch_deg: f32) {
        self.navigate_view(crate::animation::ViewAction::rotation(yaw_deg, pitch_deg));
        self.view_dirty = true;
    }

    /// Roll the camera about the view axis by an absolute angle (degrees).
    pub fn roll_view(&mut self, deg: f32) {
        self.navigate_view(crate::animation::ViewAction::Move { yaw: 0.0, pitch: 0.0, roll: deg, zoom: 1.0, pan: [0.0; 2] });
        self.view_dirty = true;
    }

    /// Pan by a fraction of the viewport height (`+x` right, `+y` up).
    pub fn pan_view(&mut self, dx: f32, dy: f32) {
        self.navigate_view(crate::animation::ViewAction::Move { yaw: 0.0, pitch: 0.0, roll: 0.0, zoom: 1.0, pan: [dx, dy] });
        self.view_dirty = true;
    }

    /// Zoom by a factor (`>1` closer, `<1` farther).
    pub fn zoom_view(&mut self, factor: f32) {
        self.navigate_view(crate::animation::ViewAction::zoom(factor));
        self.view_dirty = true;
    }

    /// Make the world point `p` (nm) the centre of rotation, like VMD's `c` pick. The view
    /// does not move; later rotations turn about `p`.
    pub fn set_rotation_center(&mut self, p: glam::Vec3) {
        self.cancel_animation();
        self.camera.set_center(p);
        self.view_dirty = true;
    }

    /// Replace the camera with one framing `[min, max]` and seed the user's default view
    /// (projection / depth cue / lighting), retaining the current background.
    ///
    /// `Camera::frame_bbox` builds a *whole* camera, so it also resets the view settings —
    /// which is why `ViewDefaults::seed_camera` follows it. But the defaults have no entry
    /// for the axes gizmo, so its state has to be carried across by hand or a user's toggle
    /// would silently switch off the first time a molecule lands in an empty scene.
    fn reframe_camera(&mut self, min: glam::Vec3, max: glam::Vec3) {
        let axes = (self.camera.axes_on, self.camera.axes_corner);
        let background = self.camera.background;
        self.camera = Camera::frame_bbox(min, max, self.settings.view.fill);
        self.settings.view.seed_camera(&mut self.camera);
        (self.camera.axes_on, self.camera.axes_corner) = axes;
        self.camera.background = background;
    }

    /// Re-frame all molecules (zoom-to-fit + default orientation), keeping the current
    /// projection / background / lighting settings.
    pub fn reset_view(&mut self) {
        self.navigate_view(crate::animation::ViewAction::Reset);
    }

    fn reset_view_immediate(&mut self) {
        if let Some((min, max)) = self.scene.bbox() {
            let framed = Camera::frame_bbox(min, max, self.settings.view.fill);
            self.camera.recenter(framed.target);
            self.camera.distance = framed.distance;
            self.camera.scene_radius = framed.scene_radius;
            self.camera.orientation = framed.orientation;
        }
        self.view_dirty = true;
    }

    /// Restore the full visible scene while keeping orientation and rendering settings.
    pub fn reset_clipping(&mut self) {
        if let Some([min, max]) = self.scene.visible_depth_bounds() {
            self.camera.depth_bounds = Some([min, max]);
            self.focus_camera_bounds(min, max);
        }
        self.view_dirty = true;
    }

    /// Rotate and scale the camera to show representation `rep` of molecule `mol` with
    /// the least obstruction — the view direction that keeps the **most of the rep's
    /// atoms directly on screen** (front-most, hidden by neither another rep nor another
    /// atom of the same rep), then frame that rep.
    ///
    /// `zoom_out` widens the framing about the rep's centre while keeping the chosen
    /// orientation: `1.0` frames the rep tightly (the default), `2.0` shows twice its
    /// extent so more of the surroundings are in view. Both the lateral fit and the depth
    /// clip slab grow with it, so context in front of / behind the rep is not clipped.
    ///
    /// Convenience wrapper over [`Self::unobstructed_view_multi`] for a single rep.
    pub fn unobstructed_view(
        &mut self,
        mol: usize,
        rep: usize,
        zoom_out: f32,
        resolution: usize,
    ) -> Result<(), String> {
        self.unobstructed_view_multi(&[(mol, rep)], zoom_out, resolution)
    }

    /// Like [`Self::unobstructed_view`], but for several reps treated as **one** target:
    /// the camera is oriented and scaled so the most of the *combined* atom set is
    /// directly on screen. `targets` are `(mol, rep)` pairs and may span different
    /// molecules. A target atom counts as hidden when any nearer atom covers it —
    /// including a nearer atom of another target rep — so the group is handled as if it
    /// were a single rep. `zoom_out` behaves as in [`Self::unobstructed_view`].
    ///
    /// Targets use vdW spheres (see [`crate::unobstructed`]); visible background reps
    /// supply spheres at their rendered radii or actual mesh triangles. Interactions
    /// reps (including glowing helices) are skipped as both obstacles and members
    /// of a combined target. Selections are refreshed first
    /// so a freshly built scene (e.g. from the Python API) has evaluated selections.
    ///
    /// `resolution` is the coarse direction-search sample count (see
    /// [`crate::unobstructed::best_unobstructed_direction`]).
    pub fn unobstructed_view_multi(
        &mut self, targets: &[(usize, usize)], zoom_out: f32, resolution: usize,
    ) -> Result<(), String> {
        let targets = targets.iter().map(|&(mi, ri)| {
            let mol = self.scene.molecules.get(mi).ok_or("no such molecule")?;
            let rep = mol.reps.get(ri).ok_or("no such representation")?;
            Ok((mol.id.0, rep.id.0))
        }).collect::<Result<Vec<_>, String>>()?;
        self.program_view(crate::animation::ViewAction::Unobstructed { targets, zoom_out, resolution }, None, crate::animation::Easing::Smooth).map(|_| ())
    }

    fn unobstructed_view_multi_immediate(
        &mut self, targets: &[(usize, usize)], zoom_out: f32, resolution: usize,
    ) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        // Refresh selections without rebuilding meshes or uploading GPU geometry.
        // The viewport consumes the remaining geometry dirty flags after this action.
        self.view_dirty = true;
        let build::UnobstructedAtoms {
            target,
            occluders,
            visual_bounds,
            triangles,
            pixels,
        } = build::gather_unobstructed_atoms(&mut self.scene, targets)?;

        // Best direction, then fit visual extents in that camera basis.
        #[cfg(not(target_arch = "wasm32"))]
        let gpu_dir = self.render_state.as_ref().filter(|_| triangles.is_empty() && pixels.is_none()).and_then(|rs| {
            self.renderer.try_unobstructed_direction(rs, &target, &occluders, resolution)
        });
        #[cfg(target_arch = "wasm32")]
        let gpu_dir = None;
        let dir = if let Some(pixels) = pixels {
            pixels.best_direction(resolution, Some(&crate::unobstructed::PixelView {
                camera: &self.camera, bounds: &visual_bounds, size: self.last_size, zoom_out,
            }), &|| false)?
        } else { gpu_dir.unwrap_or_else(|| {
            if triangles.is_empty() {
                crate::unobstructed::best_unobstructed_direction(&target, &occluders, resolution)
            } else {
                crate::unobstructed::best_direction_with_triangles_cancellable(&target, &occluders, &triangles, resolution, &|| false).expect("uncancelled search")
            }
        }) };
        #[cfg(not(target_arch = "wasm32"))]
        log::info!(
            "unobstructed view: {}, {} target atoms, {} occluders, {:.1} ms",
            if gpu_dir.is_some() { "GPU" } else { "CPU" },
            target.len(),
            occluders.len(),
            started.elapsed().as_secs_f64() * 1000.0,
        );
        self.camera.orientation = crate::unobstructed::look_along_quat(dir);
        let [width, height] = self.last_size;
        self.camera.focus_visual_bounds(&visual_bounds,
            width.max(1) as f32 / height.max(1) as f32, zoom_out);
        self.view_dirty = true;
        Ok(())
    }

    /// Perspective or orthographic projection.
    pub fn set_projection(&mut self, projection: Projection) {
        self.camera.projection = projection;
        self.view_dirty = true;
    }

    pub fn background_json(&self) -> Result<String, String> {
        serde_json::to_string(&self.camera.background).map_err(|e| crate::errors::error_chain(&e))
    }

    /// Flat background color (RGB, 0–1).
    pub fn set_background_solid(&mut self, rgb: [f32; 3]) {
        self.camera.background.kind = BgKind::Solid;
        self.camera.background.color = [rgb[0], rgb[1], rgb[2], 1.0];
        self.view_dirty = true;
    }

    /// No backdrop: exported PNGs get alpha 0 where there is no geometry.
    pub fn set_background_transparent(&mut self) {
        self.camera.background.kind = BgKind::Transparent;
        self.view_dirty = true;
    }

    /// Vertical gradient background (top/bottom RGB, 0–1).
    pub fn set_background_gradient(&mut self, top: [f32; 3], bottom: [f32; 3]) {
        self.camera.background = Background {
            kind: BgKind::Gradient,
            top: [top[0], top[1], top[2], 1.0],
            bottom: [bottom[0], bottom[1], bottom[2], 1.0],
            ..self.camera.background
        };
        self.view_dirty = true;
    }

    /// Show/hide the orientation-axes gizmo.
    pub fn show_axes(&mut self, on: bool) {
        self.camera.axes_on = on;
        self.view_dirty = true;
    }

    /// Which viewport corner the axes gizmo sits in.
    pub fn set_axes_corner(&mut self, corner: Corner) {
        self.camera.axes_corner = corner;
        self.view_dirty = true;
    }

    /// Depth cueing (fog): falloff `mode`, plus `strength` (back-of-scene opacity) and
    /// `start` (where it begins, as a fraction of scene depth). `enabled = false` off.
    pub fn set_depth_cue(&mut self, enabled: bool, mode: CueMode, strength: f32, start: f32) {
        self.camera.depth_cue = DepthCue { enabled, start, strength, mode };
        self.view_dirty = true;
    }

    /// Set the camera-relative key, fill and indirect fraction for the current view.
    pub fn set_lighting(&mut self, key_x: f32, key_y: f32, intensity: f32, fill: f32, indirect: f32) {
        if ![key_x, key_y, intensity, fill, indirect].into_iter().all(f32::is_finite) {
            return;
        }
        self.camera.lighting = crate::camera::Lighting {
            key_x: key_x.clamp(-2.0, 2.0),
            key_y: key_y.clamp(-2.0, 2.0),
            intensity: intensity.clamp(0.0, 2.0),
            fill: fill.clamp(0.0, 1.0),
        };
        self.camera.gi = indirect.clamp(0.0, 1.0);
        self.view_dirty = true;
    }

    /// AO strength ranges from 0 to 5. The radius is in nm.
    pub fn set_ambient_occlusion(&mut self, enabled: bool, strength: f32, radius: f32) {
        if !strength.is_finite() || !radius.is_finite() {
            return;
        }
        self.camera.ao = Ao { enabled, strength: strength.clamp(0.0, Ao::MAX_STRENGTH), radius };
        self.view_dirty = true;
    }

    /// Draw a colored exterior silhouette on one representation.
    pub fn set_rep_silhouette(&mut self, mol: usize, rep: usize, width: u32, color: [u8; 3]) -> Result<(), String> {
        let r = self.scene.molecules.get_mut(mol).and_then(|m| m.reps.get_mut(rep))
            .ok_or_else(|| "representation does not exist".to_string())?;
        let mut options = r.material.options();
        options.silhouette = crate::material::Silhouette { custom_color: true, width: width.min(4), color };
        r.material = r.material.with_options(options);
        self.view_dirty = true;
        Ok(())
    }

    /// Real-time cast shadows: `strength` scales how dark shadowed areas get.
    pub fn set_shadows(&mut self, enabled: bool, strength: f32) {
        if !strength.is_finite() {
            return;
        }
        self.camera.shadow.enabled = enabled;
        self.camera.shadow.strength = strength.clamp(0.0, 1.0);
        self.view_dirty = true;
    }

}


impl eframe::App for App {
    #[cfg(target_arch = "wasm32")]
    fn as_any_mut(&mut self) -> Option<&mut dyn std::any::Any> {
        Some(self)
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        // No continuous repaint: egui repaints on input (incl. active drags), and
        // we re-render the 3D scene only when it actually changed (see viewport).
        let ctx = ui.ctx().clone();
        // Panels may leave layout gutters uncovered. Paint the root surface too,
        // so these gaps use the theme instead of the backend's near-black clear color.
        ui.painter().rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);

        #[cfg(not(target_arch = "wasm32"))]
        if self.service_loading(&ctx) {
            let opacity = ui.painter().opacity();
            ui.disable();
            ui.set_opacity(opacity);
            self.draw_left_panel(ui);
            self.draw_view_toolbar(ui);
            self.draw_viewport(ui, frame);
            self.draw_loading_progress(&ctx);
            if self.loading_feedback_visible() && std::env::var_os("MOLAR_VIS_DEBUG_CAPTURE_LOADING").is_some() {
                self.rt.service_debug_ui_capture(&ctx);
            }
            return;
        }

        #[cfg(not(target_arch = "wasm32"))]
        if self.service_movie(ui) { return; }

        #[cfg(not(target_arch = "wasm32"))]
        if self.service_unobstructed_job(&ctx) {
            // Block input without fading the scene. The delayed progress modal
            // supplies the backdrop only after the 0.5-second threshold.
            let opacity = ui.painter().opacity();
            ui.disable();
            ui.set_opacity(opacity);
            self.draw_left_panel(ui);
            self.draw_view_toolbar(ui);
            self.draw_viewport(ui, frame);
            self.draw_unobstructed_progress(&ctx);
            // Verification screenshots must show the completed view, not the search.
            return;
        }

        // A charge-computation failure is transient: drop it on the next interaction, so a
        // stale error can't sit under the Color tab reading as if it were still true. Tested
        // *before* the panels draw, and `clicked()` fires on release, so the press that ran
        // the computation is already past and the message survives to be seen.
        if self.charge_status.is_some()
            && ctx.input(|i| {
                i.pointer.any_pressed()
                    || i.smooth_scroll_delta != egui::Vec2::ZERO
                    || i.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. }))
            })
        {
            self.charge_status = None;
        }

        // Native Python module: apply any jobs queued by the Python thread, and —
        // while that channel is connected — keep polling for more (egui only calls
        // `ui` on input/repaint, so without this a job sent while the window is idle
        // wouldn't be picked up). The poll only repaints egui; the 3D scene still
        // re-renders only on an actual change (render-skip), so idle stays cheap.
        if self.jobs_rx.is_some() {
            self.run_external_jobs();
            self.scene.mark_shared_dirty();
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }

        #[cfg(not(target_arch = "wasm32"))]
        if self.service_movie(ui) { return; }
        self.service_animation(&ctx);

        // Work around a winit/egui Wayland IME bug that otherwise breaks all text
        // entry (only the first char of a field is accepted). See `defuse_broken_ime`.
        #[cfg(target_os = "linux")]
        defuse_broken_ime(&ctx);

        // Camera telemetry (debug): while MOLAR_VIS_DEBUG_CAMERA_LOG=<path> is set,
        // write the live camera as JSON to <path> each frame, so a bug view positioned
        // interactively can be reproduced headlessly with MOLAR_VIS_DEBUG_CAMERA=<path>.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = std::env::var_os("MOLAR_VIS_DEBUG_CAMERA_LOG") {
            if let Ok(json) = serde_json::to_string(&self.camera) {
                let _ = std::fs::write(&path, json);
            }
        }

        #[cfg(target_arch = "wasm32")]
        while let Ok((id, name, bytes)) = self.mesh_rx.try_recv() {
            self.add_mesh_bytes(id, name, &bytes);
        }

        // Browser file picker results: load each (filename, bytes) the async picker
        // delivered (see `pick_file`) as a new molecule.
        #[cfg(target_arch = "wasm32")]
        while let Ok((name, bytes)) = self.file_rx.try_recv() {
            let bonds = self.settings.behavior.bond_params();
            let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
            if matches!(ext.as_str(), "sdf" | "sd" | "mol") {
                // A multi-molecule SDF/MOL becomes a group; one record = one molecule.
                match data::load_records_from_bytes(&name, bytes, &bonds) {
                    Ok(records) if records.len() >= 2 => {
                        self.add_group(records, MoleculeSource::Bytes { name: name.clone() }, name);
                    }
                    Ok(mut records) => self.add_loaded(records.pop().unwrap()),
                    Err(e) => {
                        log::error!("{e}");
                        self.status = e;
                    }
                }
            } else {
                match data::load_from_bytes(&name, bytes, &bonds) {
                    Ok(raw) => self.add_loaded(raw),
                    Err(e) => {
                        log::error!("{e}");
                        self.status = e;
                    }
                }
            }
        }

        // Browser trajectory picker results: open an incremental stream over the
        // bytes (seeding frame 0 with the structure first), to be drained below.
        #[cfg(target_arch = "wasm32")]
        while let Ok((mol_id, name, bytes)) = self.traj_rx.try_recv() {
            let Some(mol) = self.scene.molecules.iter_mut().find(|m| m.id == mol_id) else {
                continue;
            };
            mol.seed_frame0();
            let expected = mol.n_atoms;
            match data::traj_wasm::TrajStream::new(
                &name,
                bytes,
                LoadOptions::default(),
                expected,
            ) {
                Ok(stream) => {
                    self.scene.wasm_loaders.insert(mol_id, stream);
                    self.async_load_progress.insert(mol_id, loading::AsyncProgress::new(&LoadOptions::default()));
                    self.status = format!("Loading {name}…");
                }
                Err(e) => {
                    log::error!("{e}");
                    self.status = e;
                }
            }
        }

        // Keyboard: Ctrl/Cmd+Z undo, Ctrl/Cmd+Shift+Z or Ctrl/Cmd+Y redo. Not while a
        // text field has focus: there Ctrl+Z belongs to the field's own text undo.
        let text_focused = ctx.egui_wants_keyboard_input();
        ctx.input(|i| {
            if text_focused {
                return;
            }
            if i.modifiers.command && i.key_pressed(egui::Key::Z) {
                if i.modifiers.shift {
                    self.pending_redo_n = Some(1);
                } else {
                    self.pending_undo_n = Some(1);
                }
            }
            if i.modifiers.command && i.key_pressed(egui::Key::Y) {
                self.pending_redo_n = Some(1);
            }
        });

        // Drain background trajectory loaders so the slider reflects arrived frames.
        self.poll_loaders();
        #[cfg(target_arch = "wasm32")]
        self.poll_wasm_loaders(&ctx);

        self.sync_draw_target();
        let panel_dirty = self.draw_left_panel(ui);
        self.view_dirty |= panel_dirty;

        // The "Load trajectory" / "Delete frames" modals float above everything.
        #[cfg(not(target_arch = "wasm32"))]
        self.draw_docking_dialog(&ctx);
        self.draw_load_dialog(&ctx);
        self.draw_delete_frames_dialog(&ctx);
        self.draw_rename_dialog(&ctx);
        self.draw_label_editor(&ctx);
        self.draw_image_dialog(&ctx);
        #[cfg(not(target_arch = "wasm32"))]
        self.draw_movie_dialog(&ctx);
        self.draw_settings_dialog(&ctx, frame);
        self.draw_align_dialog(&ctx);

        // Let input fields handle their keys before cycling the sole loaded group.
        self.handle_group_navigation(&ctx);

        // Apply undo/redo after the panel so list indices stay stable during draw. Each
        // step is replayed individually (a structural delta must be inverted in order —
        // no jump-to-snapshot shortcut); undo/redo apply to the scene in place.
        // In Draw mode, undo/redo walk the editor's local steps; the global timeline
        // sees the accepted edit only (see `app/draw_undo.rs`).
        if self.draw.is_some() {
            self.apply_pending_local();
        } else if self.pending_undo_n.is_some() || self.pending_redo_n.is_some() {
            // Commit any change not yet recorded (e.g. a selection text typed just before
            // the menu click) as its own step first. Else a structural undo would leave it
            // in the scene, and its late record at settle would clear the redo stack.
            self.record_doc_checkpoint();
            self.apply_pending_history();
        }

        // Advance playback for any playing molecule (time-based, so the fps knob
        // is honored regardless of the render rate). `tick` is a no-op unless
        // playing, and stops itself at the ends in play-once mode.
        let dt = ctx.input(|i| i.stable_dt).min(0.1) as f64;
        let mut animating = false;
        let mut frame_advanced = false;
        for mol in &mut self.scene.molecules {
            if mol.trajectory.tick(dt) {
                mol.apply_current_frame();
                frame_advanced = true;
            }
            animating |= mol.trajectory.playing;
        }
        if frame_advanced {
            self.view_dirty = true;
        }
        // Keep repainting while animating or loading; otherwise idle = 0 GPU.
        if animating || !self.scene.loaders.is_empty() {
            ctx.request_repaint();
        }

        // View/selection controls live in a top toolbar above the viewport (right of
        // the left panel); the central panel then fills the rest with the 3D image.
        self.draw_view_toolbar(ui);
        // Vertical drawing-tools palette on the right (only while Draw mode is on);
        // a panel, so it reserves its strip before the viewport fills the rest.
        self.draw_tools_panel(ui);
        self.draw_viewport(ui, frame);

        // Keep the viewport background in step with the UI theme (see the method).
        self.follow_theme_background(&ctx);

        // Flexible-docking pairs: propagate whichever of {shown pose, receptor frame} moved
        // this frame to the other. After the panels *and* the viewport, so it sees the pose
        // cycle bar, the trajectory bar and the playback tick alike.
        #[cfg(not(target_arch = "wasm32"))]
        self.sync_docking_frames();

        // MOLAR_VIS_DEBUG_SAVE_UI=<path>: capture the whole egui surface (panels included)
        // and quit — the offscreen alternative to screenshotting a real window.
        #[cfg(not(target_arch = "wasm32"))]
        if self.unobstructed_job.is_none() && self.preview.is_none() {
            self.rt.service_debug_ui_capture(&ctx);
        }

        // Service a pending "Save image" request here: `frame` (the wgpu render state) is
        // available, and `draw_viewport` has just refreshed `last_size`. Native saves
        // synchronously; wasm stashes the readback for `poll_export` to finish + download.
        if let Some(scale) = self.rt.export_request.take() {
            self.export_image(frame, scale);
        }
        // Drive an in-progress frame-pumped "Save image" ray trace (native), and keep
        // repainting while any trace job runs so it advances each frame.
        #[cfg(not(target_arch = "wasm32"))]
        self.service_rt_save(frame);
        if self.rt.job.is_some() || self.preview.is_some() {
            ctx.request_repaint();
        }
        #[cfg(target_arch = "wasm32")]
        self.poll_export(&ctx);

        #[cfg(not(target_arch = "wasm32"))]
        self.service_background_movie(&ctx);
        self.draw_async_loading_progress(&ctx);

        // Record a checkpoint once the gesture has settled (coalesces drags/typing).
        let settled = !ctx.egui_is_using_pointer() && !ctx.egui_wants_keyboard_input();
        if settled {
            self.record_doc_checkpoint();
        }
        // Free trashed molecules that no undo/redo step can bring back.
        self.history.collect_garbage(&mut self.scene);
        self.publish_molecule_edits();
    }
}

impl App {
    /// Replay the queued undo/redo as drawing-editor local steps.
    fn apply_pending_local(&mut self) {
        let (n, forward) = match (self.pending_undo_n.take(), self.pending_redo_n.take()) {
            (Some(n), _) => (n, false),
            (None, Some(n)) => (n, true),
            (None, None) => return,
        };
        let done = self.replay_local(n, forward);
        let verb = if forward { "Redo" } else { "Undo" };
        self.status = match done.as_slice() {
            [] => format!("{verb}: nothing to {} in the editor (Finish accepts the edit)", verb.to_lowercase()),
            [one] => format!("{verb} (editor): {one}"),
            many => format!("{verb} (editor): {} steps (last: {})", many.len(), many[many.len() - 1]),
        };
    }

    /// Replay the queued undo/redo steps on the scene and report them in the status bar.
    fn apply_pending_history(&mut self) {
        let loading_before: Vec<MolId> = self.loading_ids();
        let mut done: Vec<String> = Vec::new();
        let mut verb = "Undo";
        if let Some(n) = self.pending_undo_n.take() {
            for _ in 0..n {
                let Some(label) = self.history.undo(&mut self.scene) else { break };
                done.push(label);
            }
        }
        if let Some(n) = self.pending_redo_n.take() {
            verb = "Redo";
            for _ in 0..n {
                let Some(label) = self.history.redo(&mut self.scene) else { break };
                done.push(label);
            }
        }
        if done.is_empty() {
            return;
        }
        self.view_dirty = true;
        self.status = match done.as_slice() {
            [one] => format!("{verb}: {one}"),
            many => format!("{verb}: {} steps (last: {})", many.len(), many[many.len() - 1]),
        };
        // A molecule removed by the undo stops loading its trajectory (see
        // `EditState::apply`); say so, since a redo brings it back with fewer frames.
        let live = self.loading_ids();
        let stopped: Vec<MolId> = loading_before.into_iter().filter(|id| !live.contains(id)).collect();
        if !stopped.is_empty() {
            for id in &stopped {
                self.async_load_progress.remove(id);
            }
            self.status.push_str("; trajectory loading stopped for the removed molecule");
        }
    }

    /// Molecules with a trajectory loader still running.
    fn loading_ids(&self) -> Vec<MolId> {
        #[allow(unused_mut)]
        let mut ids: Vec<MolId> = self.scene.loaders.keys().copied().collect();
        #[cfg(target_arch = "wasm32")]
        ids.extend(self.scene.wasm_loaders.keys().copied());
        ids
    }
}


// Regression test for the Wayland IME workaround (`defuse_broken_ime`). Reproduces the
// broken event stream a recent Wayland/winit combo emits — a flood of `Ime(Disabled)`
// plus one `Ime(Commit)` per keystroke, with no `Enabled`/`Preedit` — which egui's
// `TextEdit` otherwise drops after the first character. Linux-only (the workaround and
// the bug are Linux/Wayland-specific); CI runs on Linux.
#[cfg(all(test, target_os = "linux"))]
mod ime_workaround_tests {
    use super::*;

    fn raw(events: Vec<egui::Event>) -> egui::RawInput {
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(400.0, 400.0),
            )),
            events,
            ..Default::default()
        }
    }

    fn run(ctx: &egui::Context, text: &mut String, id: egui::Id, events: Vec<egui::Event>) {
        let _ = ctx.run_ui(raw(events), |ui| {
            defuse_broken_ime(ui.ctx());
            ui.add(egui::TextEdit::singleline(text).id(id));
        });
    }

    /// Typing `a`,`b`,`c` arrives as `Ime(Commit)` amid `Ime(Disabled)` noise; with the
    /// workaround every character is inserted (without it, egui keeps only the first).
    #[test]
    fn ime_commit_stream_accumulates_into_empty_field() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("f");
        let mut text = String::new();
        ctx.memory_mut(|m| m.request_focus(id));
        run(&ctx, &mut text, id, vec![egui::Event::Ime(egui::ImeEvent::Disabled)]);
        for ch in ["a", "b", "c"] {
            run(
                &ctx,
                &mut text,
                id,
                vec![
                    egui::Event::Ime(egui::ImeEvent::Disabled),
                    egui::Event::Ime(egui::ImeEvent::Commit(ch.into())),
                    egui::Event::Ime(egui::ImeEvent::Disabled),
                ],
            );
        }
        assert_eq!(text, "abc");
    }

    /// The same stream must also append to *pre-existing* text (the cursor starts > 0,
    /// which is the case egui's commit gate rejects outright).
    #[test]
    fn ime_commit_stream_appends_to_existing_text() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("f");
        let mut text = String::from("all");
        ctx.memory_mut(|m| m.request_focus(id));
        // One frame to place the cursor at the end of the existing text.
        run(&ctx, &mut text, id, vec![]);
        for ch in ["X", "Y"] {
            run(
                &ctx,
                &mut text,
                id,
                vec![egui::Event::Ime(egui::ImeEvent::Commit(ch.into()))],
            );
        }
        assert_eq!(text, "allXY");
    }
}

/// A headless host has no `ui()` frame, so nothing else polls shared (pymolar) molecules
/// for coordinate edits: the headless pump and `render_to_file` must do it themselves.
#[cfg(all(test, not(target_arch = "wasm32")))]
mod headless_shared_tests {
    use super::*;
    use molar::prelude::{PosMutProvider, Sel, SelectionExpr, State, System, Topology};
    use std::cell::{Cell, UnsafeCell};
    use std::rc::Rc;

    /// Stand-in for a pymolar `System`, edited behind the viewer's back.
    struct Host {
        sys: UnsafeCell<System>,
        version: Cell<u64>,
    }

    impl Host {
        /// A coordinate write through a pymolar mutator, which bumps the version.
        fn shift(&self, dx: f32) {
            unsafe { &mut *self.sys.get() }.iter_pos_mut().next().unwrap().x += dx;
            self.version.set(self.version.get() + 1);
        }
    }

    struct Source(Rc<Host>);

    impl crate::moldata::SharedSource for Source {
        fn topology(&self) -> &Topology {
            unsafe { (*self.0.sys.get()).topology() }
        }
        fn state(&self) -> &State {
            unsafe { (*self.0.sys.get()).state() }
        }
        fn evaluate(&self, text: &str) -> Result<(SelectionExpr, Sel), crate::scene::EvalError> {
            crate::scene::evaluate(unsafe { &*self.0.sys.get() }, text)
        }
        fn coords_version(&self) -> u64 {
            self.0.version.get()
        }
    }

    fn headless_app_with_shared_molecule() -> (App, egui::Context, Rc<Host>) {
        let path = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/pbc_pair.pdb"));
        let host = Rc::new(Host { sys: UnsafeCell::new(System::from_file(path).unwrap()), version: Cell::new(0) });
        let ctx = egui::Context::default();
        let rs = crate::launch::headless_render_state().expect("a headless wgpu device");
        let mut app = App::new_headless(&ctx, &rs, crate::AppLaunch::default()).unwrap();
        app.add_shared_molecule(Box::new(Source(host.clone())), "shared".into()).unwrap();
        (app, ctx, host)
    }

    fn settle(app: &mut App) {
        app.scene.mark_shared_dirty();
        for rep in &mut app.scene.molecules[0].reps {
            rep.coords_dirty = false;
        }
    }

    #[test]
    #[ignore = "requires a native GPU"]
    fn headless_pump_picks_up_shared_coordinate_edits() {
        let (mut app, ctx, host) = headless_app_with_shared_molecule();
        settle(&mut app);
        host.shift(0.1);
        app.pump_headless(&ctx);
        assert_eq!(app.scene.molecules[0].shared_coords_version, 1);
        assert!(app.scene.molecules[0].reps[0].coords_dirty, "the edit must reach the geometry");
    }

    /// `render_to_file` runs as a host job, so an edit made just before it is queued
    /// ahead of any loop poll: the render itself must pick it up.
    #[test]
    #[ignore = "requires a native GPU"]
    fn render_to_file_picks_up_shared_edits_made_just_before_it() {
        let (mut app, _ctx, host) = headless_app_with_shared_molecule();
        settle(&mut app);
        host.shift(0.1);
        let out = std::env::temp_dir().join(format!("molar_vis-headless-shared-{}.png", std::process::id()));
        app.render_to_file(&out, 64, 64, false, 1).unwrap();
        let _ = std::fs::remove_file(&out);
        assert_eq!(app.scene.molecules[0].shared_coords_version, 1, "rendered stale coordinates");
    }
}
