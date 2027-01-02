//! molar_vis_core — all viewer logic, kept WASM-safe (no native-only deps live here).
//!
//! The crate exposes [`run`] (the eframe entry point) and [`AppLaunch`] (launch
//! parameters). Native-only concerns (argv parsing, file dialogs, logging setup)
//! live in the `molar_vis` binary so this crate can compile to `wasm32-unknown-unknown`.

mod analysis;
mod animation;
#[cfg(not(target_arch = "wasm32"))]
mod video;
mod app;
mod camera;
/// Espaloma partial-charge assignment (native only — see the module docs).
#[cfg(not(target_arch = "wasm32"))]
mod charges;
mod color;
mod color_presets;
mod data;
mod edit_journal;
mod errors;
/// Loading a docking result (receptor + ligand poses) — see the module docs. Native-only,
/// like the dialog that drives it (`app::docking_dialog`): reading several files from disk.
#[cfg(not(target_arch = "wasm32"))]
mod docking;
mod geometry;
#[cfg(not(target_arch = "wasm32"))]
mod geometry_jobs;
mod history;
mod hydrogens;
mod interactions;
mod hbond;
mod interaction_source;
mod labels;
mod launch;
mod material;
mod mesh;
mod minimize;
mod moldata;
mod pick;
mod performance;
mod render;
mod scene;
mod selection;
mod script;
mod secstruct;
mod session;
mod settings;
mod spatial;
mod suggest;
mod theme;
mod trajectory;
mod unobstructed;

pub use app::{App, AppJob, MoleculeEvent};
pub use errors::error_chain;
#[cfg(target_arch = "wasm32")]
pub use errors::js_error_chain;
pub use color::{ColorPreferences, Gradient};
pub use color_presets::ColorPreset;
pub use mesh::{MeshState, MeshStyle, import_ply, reserve_mesh_id};
pub use camera::Corner;
// View-setting enums the external hosts parse (projection / depth-cue mode / axes
// corner) when driving the camera + scene.
pub use camera::{CueMode, Projection};
// String→enum parsers shared by the external hosts that drive the camera with string
// arguments (the native Python module + the wasm JavaScript API).
pub use script::command::{parse_corner, parse_cue_mode, parse_projection};
// The per-molecule data backend + the shared-source seam, exposed so the native
// `molar_vis_py` crate (pymolar `System`) and the wasm `molar_vis_js` crate (`Rc<System>`)
// can render a molecule by reference (zero-copy). `EvalError` rides along because it's
// in `SharedSource::evaluate`'s signature; `evaluate` so a shared source can compile +
// run a selection against an owned `System`.
pub use moldata::{MolData, SharedSource};
pub use scene::{evaluate, EvalError};
pub use scene::{reserve_mol_id, reserve_rep_id};
pub use launch::{parse_file_args, parse_launch_args, AppLaunch, DockingLaunch};
#[cfg(not(target_arch = "wasm32"))]
pub use launch::{early_z_wgpu_options, headless_render_state, run, run_agent};
#[cfg(target_arch = "wasm32")]
pub use launch::run_web;

// Re-export eframe so downstream crates (the bin, a future web crate) can name
// its types without pinning the version themselves.
pub use eframe;

pub use animation::{AnimationHandle, Easing, Movie, TaskProgress, TaskState, TrajectoryTrack, ViewAction, ViewPose, ViewStep};
pub use app::PreparedMovie;
#[cfg(not(target_arch = "wasm32"))]
pub use video::VideoOptions;
