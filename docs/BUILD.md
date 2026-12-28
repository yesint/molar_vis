# molar_vis — Build, test & tech stack

> Reference doc for [molar_vis](../CLAUDE.md). Split out of the master `CLAUDE.md` for on-demand reading — see it for the project overview, build quick-start, and the full docs index.

## Build / run / test

```sh
cargo build
cargo run -p molar_vis -- tests/2lao.pdb            # one molecule
cargo run -p molar_vis -- a.pdb a.xtc               # VMD-style: a.pdb + a.xtc traj = ONE molecule
cargo run -p molar_vis -- -m a.pdb a.xtc -m b.pdb   # `-m` starts a new molecule → two molecules
cargo run -p molar_vis -- -r tests/jak2.pdb -l tests/jak2_inhs.sd   # docking result
cargo test -p molar_vis_core
cargo build -p molar_vis_core --target wasm32-unknown-unknown   # WASM-readiness check (now green)
cargo build -p molar_vis_py                                     # native Python module (compile check)
wasm-pack build crates/molar_vis_js --target web --out-dir web/pkg   # browser JS API (M27)

```


**Native Python module** (`crates/molar_vis_py`, M26): `import molar_vis` to drive the viewer
from Python/Jupyter (see that crate + the *Native Python module* notes below). Build/install with
maturin into an active venv (the extension uses PyO3 0.29):

```sh
python -m venv .venv && source .venv/bin/activate && pip install maturin numpy
cd crates/molar_vis_py && maturin develop --release   # builds + installs as `molar_vis`
python -c "import molar_vis as mv; s=mv.System('tests/2lao.pdb'); v=mv.spawn(); m=v.add_mol(s); m.add_rep(s('protein'), style='cartoon', color='ss'); import time; time.sleep(30)"
```

Python closes viewer windows and joins their threads at normal interpreter exit,
including viewers that are still initializing. The shutdown handler releases the
GIL while waiting so the viewer can finish work on shared Python molecular data.
It does not abandon live renderer threads after a timeout, because those threads
must stop before process exit unloads the graphics driver. Linux GPU subprocess
regressions can be run against the installed extension with
`MOLAR_VIS_TEST_GPU=1 python3 crates/molar_vis_py/tests/test_shutdown.py -v`.
These tests use hidden windows and cover immediate exit, cold shader startup,
repeated rendered scenes, and repeated shutdown calls.

Headless verification on this dev box used a scratch venv + `spectacle -b -n -a -o out.png` to
screenshot the window opened from Python. NB: `pkill -f molar_vis-ui` matches its own shell command
line — kill the python process by PID instead.

**Browser JavaScript API** (`crates/molar_vis_js`, M27): the wasm-bindgen face of the viewer — the
web half of the dual-host plan, mirroring `molar_vis_py` so the same script reads almost identically
in Python and JS. A surrounding web page does `import init, { start, System } from "./pkg/molar_vis.js"`,
`await init()`, `const vis = start("canvas_id")`, then the same `add_mol`/`add_rep`/setters/view-controls
as Python. Built with **wasm-pack** (not trunk — a bin can't export an importable ES module). Headless
verification on this dev box used **chromium**: serve a host page + the `pkg/` over `python -m http.server`
(ES modules + wasm need HTTP, not `file://`), run `chromium-browser --headless --no-sandbox --disable-gpu
--virtual-time-budget=25000 --dump-dom <url>`, and read a result the page writes into the DOM (the API
surface — init/start/parse/select/add_mol/add_rep/setters — runs synchronously, independent of the async
WebGL render, so it's verifiable headlessly even without a GPU; only the pixels need a human glance).

- Test assets in `tests/`: `2lao.pdb` (1911 atoms), `2lao_cg.pdb` (238-residue martinized 2lao,
  mixed α/β — the committed **CG cartoon** fixture; regenerate per `tests/README.md` with
  `martinize2`), `large_375k.gro` (375,548 atoms, generated — **not in git**; regenerate per
  `tests/README.md` with `gmx genconf`). `cg.pdb` (a Martini membrane bundle, all-helix; ~4 MB) is a
  committed CG check fixture.
- Dev machine is **Wayland**. Prefer `MOLAR_VIS_DEBUG_SAVE_UI` + `_HIDDEN=1` (above) over any
  external screenshot: `spectacle -b -n -a -o out.png` grabs the **active** window, which is often
  *not* the app (it has captured the user's browser instead), and `-f` full-screen captures blank on
  this compositor. If a real window is ever unavoidable, capture it *immediately* — a fresh window
  only holds focus for a moment.
- Native rep-magnifier searches run in a background worker. After 0.5 seconds they show
  `Computing... Press Esc to cancel` and a busy cursor. Esc discards the result immediately;
  `MOLAR_VIS_DEBUG_UNOBSTRUCTED=1` starts this action on rep 0 for hidden UI capture.
  CPU work stops at its next cancellation check and GPU work stops after the current small
  batch. The camera changes only on successful completion. Python/headless calls remain
  synchronous, and browser builds retain their existing synchronous CPU path.
- Native startup normally reads files on a worker so the window can display loading
  feedback. Existing `MOLAR_VIS_DEBUG_*` startup hooks keep synchronous preparation
  for reproducible captures. Set `MOLAR_VIS_DEBUG_DEFER_LOAD=1` to exercise normal
  startup loading with debug hooks; add `MOLAR_VIS_DEBUG_CAPTURE_LOADING=1` and
  `MOLAR_VIS_DEBUG_SAVE_UI=<path>` to capture the delayed loading modal itself.
- The native command-line viewer builds shader pipelines on a worker. If this stage
  lasts more than 0.5 seconds, the window shows a spinner and `Compiling shaders...`,
  and the terminal prints the message once. The message disappears when the renderer
  is ready. This timer measures initialization; wgpu does not report driver cache hits.
  Set `MOLAR_VIS_DEBUG_CAPTURE_SHADERS=1` with `MOLAR_VIS_DEBUG_SAVE_UI=<path>` to capture
  this startup message. A separate `MESA_SHADER_CACHE_DIR` can exercise a cold Mesa
  driver cache without clearing the normal cache. `MOLAR_VIS_DEBUG_EXIT=1` retains
  synchronous initialization for existing offscreen render checks.
- Unobstructed-view GPU verification (native compute adapter required):
  `cargo test -p molar_vis_core render::unobstructed::tests -- --ignored --nocapture`.
  Appearance verification (native GPU, no window):
  `cargo test -p molar_vis_core render::appearance_tests -- --include-ignored --nocapture`.
  It compares actual pixels for six styles, both projections, AO, shadows, gradients,
  outlines, transparent materials, linear/sRGB targets and camera clipping. Shadow-specific
  tests check clean light-facing surfaces, bias stability across scene bounds, soft
  penumbrae and capsule exit intersections. Set `MOLAR_VIS_TEST_IMAGES=/tmp/appearance`
  on the appearance test command to save comparison images without a window, including
  surface close-ups and convex-surface AO/shadow checks.
  Shader validation and sphere-tree tests also run in the normal suite without a GPU.
  `MOLAR_VIS_DEBUG_UNOBSTRUCTED_CPU=1` forces the CPU path for timing comparisons;
  `RUST_LOG=molar_vis_core=info` reports the selected backend, atom counts and search time.
- Headless verification env hooks (native only): `MOLAR_VIS_DEBUG_REP=vdw|licorice|ballstick|lines|cartoon|surface`
  (+ `MOLAR_VIS_DEBUG_SURF=1` logs surface grid stats),
  `MOLAR_VIS_DEBUG_SEL="<selection>"`,
  `MOLAR_VIS_DEBUG_COLOR=element|chain|resid|resname|index|beta|secstruct|charge`,
  `MOLAR_VIS_DEBUG_ALLCOLORS=1` (one rep per color scheme, cycling styles — shows every icon),
  `MOLAR_VIS_DEBUG_ORBIT=<deg>`, `MOLAR_VIS_DEBUG_ORTHO=1`,
  `MOLAR_VIS_DEBUG_CUEMODE=linear|exp|exp2` (set the depth-cue falloff curve + bump strength so it
  shows in a screenshot),
  `MOLAR_VIS_DEBUG_AO[=strength]` (enable screen-space ambient occlusion),
  `MOLAR_VIS_DEBUG_SHADOW[=strength]` (enable real-time cast shadows) +
  `MOLAR_VIS_DEBUG_SHADOW_SOFT=<0..1>` (set shadow softness in both renderers),
  `MOLAR_VIS_FULL_OCCLUSION=1` (calculate viewport AO/shadows for every supersampled pixel, as exports do),
  `MOLAR_VIS_DEBUG_BG=gradient|white|transparent` (set a gradient / white / transparent viewport background),
  `MOLAR_VIS_DEBUG_PERSP=1` (force perspective projection) +
  `MOLAR_VIS_DEBUG_ZOOM=<factor>` (dolly out by `factor`),
  `MOLAR_VIS_DEBUG_VIEWMENU=1` (open the compact viewer-settings popup at startup),
  `MOLAR_VIS_DEBUG_TRAJ=<path>` (load a trajectory into mol 0, bypassing the dialog) +
  `MOLAR_VIS_DEBUG_TRAJ_ASYNC=1` (use the actual async dialog path and its loading OSD) +
  `MOLAR_VIS_DEBUG_FRAME=<n>` (display frame n) + `MOLAR_VIS_DEBUG_TRAJ_FROM/TO/STRIDE=<n>`
  (load range/stride) + `MOLAR_VIS_DEBUG_TRAJ_PLAY=1` (auto-play, exercises the incremental
  update path) + `MOLAR_VIS_DEBUG_BOX=1` (show mol 0's periodic box) +
  `MOLAR_VIS_DEBUG_PBC="px,py,pz"` (set mol 0 first rep's +a/+b/+c periodic image counts + box;
  exercises periodic-image rendering — 2lao has a CRYST1 box) +
  `MOLAR_VIS_DEBUG_SMOOTH=<window>` (set mol 0 first rep's trajectory smoothing window; pair with
  `MOLAR_VIS_DEBUG_TRAJ`) +
  `MOLAR_VIS_DEBUG_PICK=1` (force Click pick mode + pick at the viewport center each frame, so
  the glow/info overlay can be screenshot headlessly; also logs a GPU-vs-CPU pick comparison —
  `pick ok: gpu == cpu == …` — at `RUST_LOG=molar_vis_core=info`) +
  `MOLAR_VIS_DEBUG_SELMODE=residues|boundh` (set the lasso selection-expansion mode; default Atoms) +
  `MOLAR_VIS_DEBUG_PENDING=<selection>` (stage that selection on every **visible** molecule as an
  active/pending selection — exercises the lasso glow highlight + per-molecule accept/discard UI,
  incl. the multi-molecule case, without a mouse drag. Staged through `merge_into_pending`, the
  path the lasso and click-select take, so it also exercises the tree unfolding + scroll-to a real
  capture triggers; *visible* because that is what a lasso can hit — in a group only the shown
  member) + `MOLAR_VIS_DEBUG_ACCEPT_PENDING=1` (then press each stub's ✓, so the committed rep's
  row being unfolded to and scrolled into view is checkable in a `_SAVE_UI` shot) +
  `MOLAR_VIS_DEBUG_AXES=1` (show the VMD-style orientation-axes gizmo) +
  `MOLAR_VIS_DEBUG_MATERIAL=<name>` (set mol 0's first rep material, e.g. Transparent) +
  `MOLAR_VIS_DEBUG_FOCUS=<selection>` (zoom the camera to fit that selection — exercises
  zoom-to-selection) +
  `MOLAR_VIS_DEBUG_SAVE_SESSION=<path>` / `MOLAR_VIS_DEBUG_LOAD_SESSION=<path>` (save the
  startup scene to / replace it from a JSON session file during `App::new` — drives the
  save/load-state round-trip headlessly, since the rfd dialogs can't be; a save→load→save
  round-trip is byte-identical) +
  `MOLAR_VIS_DEBUG_DRAW_REP=<mol>[:<rep>]` (open that molecule in **Draw mode**;
  all visible selections are editable, and other molecules are gray. The optional
  rep suffix is ignored; the name remains for compatibility) +
  `MOLAR_VIS_DEBUG_SAVE_MOL=<path>` (write mol 0 to a structure file at startup — exercises the
  molar `FileHandler` write + displayed-frame swap path headlessly) +
  `MOLAR_VIS_DEBUG_SAVE_GROUP=<path>` (write group 0's members to one multi-record file — exercises
  the group-save write loop; pair with `MOLAR_VIS_DEBUG_SDF`) +
  `MOLAR_VIS_DEBUG_SAVE_IMAGE=<path>` (+ optional `_W`/`_H`, default 800×600) — render the startup
  scene to a PNG at startup (builds geometry via `rebuild_dirty`, then offscreen render → GPU
  readback → encode), so the "Save image" path is verifiable headlessly without a window +
  `MOLAR_VIS_DEBUG_RAYTRACE=<path>` (+ optional `_W`/`_H`/`_SAMPLES`, default 800×600/128) — same but
  through the **GPU ray tracer** (pair with `MOLAR_VIS_DEBUG_AO=1`/`_SHADOW=1` to see the ray-traced
  AO/shadows, or `MOLAR_VIS_DEBUG_GI=1` for the path-traced global-illumination tier) +
  `MOLAR_VIS_DEBUG_DELFRAMES=1` (open the delete-frames dialog for mol 0 — pair with
  `MOLAR_VIS_DEBUG_TRAJ`) +
  `MOLAR_VIS_DEBUG_SETTINGS=[appearance|rendering|view|view-lighting|view-scene|reps|styles|materials|colors|behavior]` (open the program-settings
  modal at that tab — `=1`/empty = Appearance — so each tab can be screenshot; the dialog can't be
  mouse-driven headlessly) +
  `MOLAR_VIS_DEBUG_DEFAULTS=1` (use built-in `Settings::default()` and skip the config-file
  read/write, so headless runs are reproducible and never touch the dev's saved config) +
  `MOLAR_VIS_DEBUG_HIDDEN=1` (create the window **invisible** — `ViewportBuilder::with_visible(false)`
  — so an offscreen render never pops a window onto the desktop) +
  `MOLAR_VIS_DEBUG_EXIT=1` (quit at the end of `App::new`, after the file-producing hooks below have
  run but before eframe's event loop presents a frame). **Pair the two** for fully non-interfering
  headless verification: `MOLAR_VIS_DEBUG_HIDDEN=1 MOLAR_VIS_DEBUG_EXIT=1 MOLAR_VIS_DEBUG_SAVE_IMAGE=…`
  writes the PNG offscreen and self-exits in <1 s — no window, no `timeout` needed. (This is the
  **preferred** way to run the SAVE_IMAGE/RAYTRACE/SAVE_SESSION/SAVE_MOL hooks on a live desktop.) +
  `MOLAR_VIS_DEBUG_SAVE_UI=<path>` — write the **whole egui surface** (panels, dialogs, overlays *and*
  the 3D image) to a PNG via `egui::ViewportCommand::Screenshot`, then quit. **Pair with
  `MOLAR_VIS_DEBUG_HIDDEN=1` and egui-panel verification needs no visible window either** — which
  matters because `spectacle -a` grabs whatever window is *active* and has captured the wrong one.
  Unlike the `App::new` hooks it needs real frames (the backend answers the request a frame later,
  and the capture waits out egui's `Area` **fade-in**, which is a function of wall time — too few
  frames and every dialog is caught half transparent, which reads as a theme bug), so it can't be
  combined with `MOLAR_VIS_DEBUG_EXIT=1`; it self-closes when done, so just
  run it under a short `timeout` as a backstop. Implemented in `app/export.rs`
  (`service_debug_ui_capture`, driven at the end of `App::ui`). +
  `MOLAR_VIS_DEBUG_INTERACTIONS=1` (add an `Interactions` rep on mol 0 with a partner rep — mol 1's
  first rep if a second molecule is loaded, else a disjoint-half second rep on mol 0 — and expand its
  panel; exercises the cross-molecule contact detection + dashed-line build; pair with
  `MOLAR_VIS_DEBUG_SAVE_IMAGE`) +
  `MOLAR_VIS_DEBUG_GLOWING_PATH=1` (enable the single-surface glowing interaction paths on
  existing interaction reps, including CLI docking scenes; pair with `_SAVE_IMAGE`) +
  `MOLAR_VIS_DEBUG_INTERACTIONS_DIALOG=[hbond|hydrophobic|salt|pistacking|pication|halogen]` (open the
  tabbed interaction-settings dialog at that type tab — pair with `MOLAR_VIS_DEBUG_INTERACTIONS=1`) +
  `MOLAR_VIS_DEBUG_THEME=light|dark|system` (pin the theme without touching the saved config, so
  either palette — and the viewport background that follows it — can be screenshot) +
  `MOLAR_VIS_DEBUG_ALIGN_DIALOG=[1|pick]` (open the **Analysis ▸ Align** window; `pick` also enters
  "choose a representation" mode for the source, so the prompt + lit picker button show) +
  `MOLAR_VIS_DEBUG_ALIGN="<src mol>,<sel>,<frame>;<tgt mol>,<sel>,<frame>;<flags>"` (fill that
  dialog and press **Align**, logging the RMSD — flags from `common`/`all`/`whole`/`same`/`rmsd`,
  the last measuring without moving; the target half may be empty with `same`. Runs through the same
  request-building + undo-recording path the buttons do and leaves the dialog open, so a `_SAVE_UI`
  shot shows the readout and a `_SAVE_IMAGE` one shows the moved molecule) +
  `MOLAR_VIS_DEBUG_DOCKING="<protein files>;<ligand files>"` (load a docking result the way the
  dialog's [Load] does — paths comma-separated within each half, e.g.
  `"tests/jak2.pdb,tests/jak2_traj.pdb;tests/jak2_inhs.sd"` — bypassing the file picker) +
  `MOLAR_VIS_DEBUG_DOCKING_POSE=<n>` / `_DOCKING_FRAME=<n>` (then move that side and reconcile,
  logging `pose=… receptor_frame=…`, so the flexible-docking coupling is checkable in each
  direction) + `MOLAR_VIS_DEBUG_DOCKING_DIALOG=1` (open the empty dialog for a `_SAVE_UI` shot) +
  `MOLAR_VIS_DEBUG_CHARGE_KIND=partial|formal` (which charge the `charge` scheme paints — its
  *Color*-tab option; default partial) +
  `MOLAR_VIS_DEBUG_CHARGES=1` (press **[Compute charges]** on every molecule's first rep, as the
  Color tab's button does, and log the outcome — exercises the espaloma path headlessly; pair with
  `MOLAR_VIS_DEBUG_COLOR=charge` + `_SAVE_IMAGE` to see it painted. Needs an SDF/MOL input: espaloma
  requires Kekulé bond orders, so on a PDB it logs the "load an SDF/MOL" advice instead) +
  `MOLAR_VIS_DEBUG_EXPAND_COLOR=1` (expand mol 0's first rep params at the **[Color]** tab, so that
  tab can be screenshot from a window) +
  `MOLAR_VIS_DEBUG_DIHEDRAL[=<mol>]` (enter edit mode with the **DihedralRotate** tool and select the
  first rotatable bond of molecule `<mol>` — default 0 — so the axis + handles overlay can be
  screenshot from a window) +
  `MOLAR_VIS_DEBUG_DIHEDRAL_ROTATE=<deg>` (also twist that bond's J-side by `<deg>`° up front, so a
  `MOLAR_VIS_DEBUG_SAVE_IMAGE` render shows the rotated geometry headlessly) +
  Generate a
  quick test trajectory with the Python snippet that wrote `tests/2lao_traj.pdb` (multi-MODEL, **not
  in git**).

## Embed the viewer in a Rust web application

A Rust application such as a Leptos frontend can link `molar_vis_web` into its
own WebAssembly module and call the viewer directly. The application owns the
canvas and decides when to save edits or replace a structure.

### Configure the host project

Install the browser target with `rustup target add wasm32-unknown-unknown`.
Add the following dependencies to the host project's `Cargo.toml`. This example
uses the revision that introduced the embedding API.

```toml
[target.'cfg(target_arch = "wasm32")'.dependencies]
molar_vis_web = { git = "https://github.com/yesint/molar_vis", rev = "4d549f1506edc4471861d2694262869468a93f82" }
web-sys = { version = "0.3", features = ["HtmlCanvasElement"] }
```

Add the following target setting to the host workspace's `.cargo/config.toml`
so that `getrandom` uses its browser backend.

```toml
[target.wasm32-unknown-unknown]
rustflags = ['--cfg', 'getrandom_backend="wasm_js"']
```

### Mount the canvas and open a molecule

Give the canvas a nonzero width and height. Once it is in the DOM, pass its
`HtmlCanvasElement` to `ViewerHandle::start`. Keep that handle in a component
that stays mounted while the user moves between steps. This example opens an
SDF ligand in the drawing editor and returns both handles to the host.

```rust
use molar_vis_web::{MoleculeHandle, ViewerHandle};
use web_sys::HtmlCanvasElement;

async fn open_ligand(
    canvas: HtmlCanvasElement,
    sdf: Vec<u8>,
) -> Result<(ViewerHandle, MoleculeHandle), String> {
    let viewer = ViewerHandle::start(canvas).await?;
    let ligand = viewer.add_editable("ligand.sdf".into(), sdf).await?;
    ligand.set_editing(true).await?;
    Ok((viewer, ligand))
}
```

For a read-only preview, pass a parsed `Rc<molar::prelude::System>` to
`viewer.add_system` to share the structure by reference. Use
`molecule.representations().await?` to access its existing representations or
`molecule.add_rep` to create a styled selection. For example, calling
`highlight.set_visible(false).await?` hides a binding-site highlight while
preserving the camera position. Calling `set_visible(true)` shows it again.
Use `viewer.with_app` to call other public `molar_vis_core::App` methods,
including camera controls.

A Rust input handler can use `viewer.update_now` to apply several changes in
one call. For example, a checkbox can change the visibility of all its ligand
representations and schedule one repaint. The closure can borrow the host's
selection list. It returns after the scene changes and the browser draws the
result on the next frame.

```rust
viewer.update_now(|app| {
    for &rep in &ligand_reps {
        app.set_rep_visible(molecule.id(), rep, checked)?;
    }
    Ok(())
})?;
```

Call `update_now` from the host between viewer frames. It returns an error if
the viewer is busy or closed. Await any queued operation whose result the
update needs.

### Handle edits and reuse the viewer

Subscribe with `ligand.events().await?`. To read the stream asynchronously, add
`futures-util = "0.3"` to the host dependencies, import `futures_util::StreamExt`,
and call `events.next().await`. Each event identifies the molecule by its ID.
The viewer groups changes made during one host command or one UI frame.

| Event | What the host receives |
| --- | --- |
| `MoleculeEvent::Editing { molecule, enabled }` | The first event reports the current editor mode. Later events report when the user enters or leaves the editor. |
| `MoleculeEvent::Changed { molecule }` | The structure changed, including through undo or redo. The host can mark calculations based on the previous structure as stale. |
| `MoleculeEvent::Removed { molecule }` | The molecule left the scene. Its event stream then closes. |

When the user leaves an edited ligand, await `ligand.export_cif()` and save the
returned mmCIF before clearing the scene. The export includes coordinates, formal
charges and bond orders. If export fails, keep the current scene available for
correction. After a successful save, call `viewer.clear().await?` and load the
next structure on the same canvas. Obtain fresh handles for its molecules and
representations. Drop the viewer handle when the host closes the viewer.

## Tech stack (working versions)

eframe / egui / egui-wgpu **0.34.3**, wgpu **29.0.3**, egui-phosphor **0.12** (icon font),
glam **0.32** (GPU/camera math), nalgebra **0.34** (molar boundary), bytemuck **1.25**,
molar **2.5.1** (crates.io version pinned in `Cargo.toml`, `default-features=false` →
`Float=f32`; **edition 2024, MSRV 1.85** — see [molar integration](MOLAR.md)),
molar_ff **2.5.0** (provides GAFF/GAFF2 typing and a fixed Espaloma
charge kernel without `tract` or a general ONNX runtime; the cleanup backend runs on native and WebAssembly),
**egui-stylesheet 0.1** (the theme sheets — our own published crate, developed in the sibling repo
`../egui-stylesheet` outside this workspace; it pulls `toml` and turns on egui's `serde` feature).
**`molar_vis_py` only** (native Python module, M26):
PyO3 **0.29** (`extension-module`) + `molar_python` (rlib, the pymolar bindings) + winit **0.30**,
built as a wheel with **maturin**. GROMACS 2026.1 available as `gmx`.

The workspace pins `molar` to `2.5.1` for nonperiodic XTC trajectories.
The Python bindings (`molar_python` 2.5.2) and the force field (`molar_ff`
2.5.0) use the same `molar` core as the viewer. PyO3 0.29 supports Python 3.15.
`Cargo.lock` pins the full dependency graph. To install this version from
the workspace root, run `cargo install --path crates/molar_vis --locked`.
For local development, use temporary `[patch.crates-io]` entries pointing to
`../molar/molar`, `../molar/molar_ff`, `../molar/molar_python`, or
`../egui-stylesheet`; do not commit those overrides. Publish dependency changes
first, then update the workspace's registry version requirements and lockfile.


- Selection reference: `crates/molar_vis_js/web/selection-language.html` is included in the
  existing GitHub Pages artifact. Help → Selection language opens its public URL. The normal
  selection-assistance tests parse all copyable examples. Publishing uses the existing
  `pages.yml` tag trigger or a manual workflow dispatch on the desired branch.


## Selection resolver development dependency

Molar 2.4.1 includes the external PEG hooks used by the selection resolver.
For local development, use temporary `[patch.crates-io]` entries for the adjacent
Molar checkout. Check that the Python and force-field packages use the same
`molar` core as the viewer. Publish Molar changes before updating the viewer's
registry dependencies and keep local path overrides out of commits.

Run the resolver tests with
`cargo test --manifest-path ../molar/Cargo.toml -p molar --no-default-features --test selection_resolver`.

`MOLAR_VIS_DEBUG_PATH_TIME=<seconds>` sets the glowing-path animation phase for
headless raster/trace captures. Enable `animate_glowing_path` in the loaded
session, then vary this time to compare rotation with a fixed camera.

## Developing the Amber cleanup backend

The `molar_ff` 2.5.0 crate provides the `molar_ff::amber` nonbonded/minimizer API.
The workspace uses this registry release directly, so normal Cargo commands
need no local checkout or command-line override:

```sh
cargo run -p molar_vis -- tests/2lao.pdb
cargo test -p molar_vis_core
```
