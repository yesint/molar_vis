# molar_vis — UI layout

> Reference doc for [molar_vis](../CLAUDE.md). Split out of the master `CLAUDE.md` for on-demand reading — see it for the project overview, build quick-start, and the full docs index.

## UI layout

**Left panel** = a **menu bar** + the molecule list directly (no `Scene`/`Molecules`
collapsing headers; global scene controls live in the top view toolbar, below).
A button at the right end of the menu bar collapses the side panel so the view
uses the full window width. A restore button appears at the left of the view
toolbar. Restoring the panel keeps its previous width and molecule folds.
Embedding hosts can hide the sidebar and selection toolbar independently through
`App::set_ui_visibility`; these flags are not persisted as user preferences.
**Menu bar** (`draw_menu_bar`, an `egui::MenuBar` — the old inline toolbar of buttons is gone,
every global action now lives in a menu): three drop-downs — with **hover-switching** (once one
menu is open, moving the pointer onto a sibling top-level button opens that one). egui 0.34's
`MenuBar` only opens a top-level menu on **click** (the `bar` flag merely picks `MenuButton` vs
`SubMenuButton`), so the hover-switch is added by hand: each menu button's `Response` is collected,
and when any bar popup `is_id_open`, a hover over a *different* button calls `Popup::open_id` (which
closes the others — at most one popup is open per viewport) + a `request_repaint` (it takes effect
next frame). The menus —
- **Molecule** — **Draw** (toggle the interactive sketch mode, `toggle_draw`; a checkable
  `selectable_label`) · **Load docking data…** (native; the receptor + ligand-pose loader — see
  the `docking.rs` bullet) · **Load…** (`App::open_structure` — native `rfd` picker / wasm file picker
  filtered to topology+coords formats pdb/ent/gro/xyz/tpr; loads via `data::load`, `scene.add`s a new
  molecule, frames the camera on the first one, undoable via the normal checkpoint).
- **Session** — **New** (`App::new_session` — drop all molecules + reset camera/history to an empty
  document; **pure in-memory, so available on wasm too**) · **Save…** (`App::save_session`) ·
  **Load…** (`App::load_session`) — saving/loading the whole visualization state as a JSON session
  (see `session.rs`). **Save/Load are native-only** (they reload molecules from disk source paths);
  only **New** shows on wasm.
- **Render** — **Image…** opens a small **save dialog** (`App::image_dialog` / `draw_image_dialog` in
  `app/export.rs`): pick the **output size** (`Viewport (1×)` / `2×` / `4×`, each labelled with the
  resulting px) + **format** (PNG only for now), then **Save** → `App::export_request` → `export_image`, which on **native pops the `rfd` save dialog
  *first* (before rendering) and renders to the chosen path**; **wasm triggers a browser download** (Blob → object URL →
  `<a download>`). **On a compute-capable device (WebGPU/native) this is a full GPU ray trace**
  (ray-traced AO + shadows + Blinn-Phong, all rep types — see the `render/raytrace.rs` bullet),
  **frame-pumped with a "Saving…" overlay so the UI stays responsive** (no freeze); **WebGL2 falls
  back to a high-res capture of the rasterized view**. The **Indirect light**
  slider blends ambient light with light reflected by nearby surfaces. Press **R**
  in the viewport to trace the current view. The ray-traced still remains visible
  until the camera or scene changes.
- **Render → Movie…** (native, `FILM_STRIP`) offers explicit **Trajectory** and **Fly around**
  modes. Trajectory selects a visible molecule, inclusive frame range and playback rate;
  Fly around selects camera rotation, duration and zoom. During export, actual completed
  frames appear in the viewport with a compact progress/Cancel overlay. **Background render**
  keeps the viewer editable and shows estimated additional RAM directly below the checkbox. See [ANIMATION.md](ANIMATION.md).
- **Help → Selection language** — opens the [colored selection reference](https://yesint.github.io/molar_vis/selection-language.html) in the browser. The static page has copyable examples, syntax colors, light/dark themes, and a responsive layout. It is also accessible from the web build.
- **Edit** — **Undo** / **Redo** (single step, each labelled with the next action's
  `describe_change` and a `shortcut_text`) · **Undo history** / **Redo history** submenus (up to 20
  labelled steps; an entry undoes or redoes every step down to and including itself). Ctrl+Z /
  Ctrl+Shift+Z / Ctrl+Y do the same, except while a text field has focus (there they are the
  field's own text undo). The status bar names the undone or redone step. **In Draw mode** these
  items read "Undo (editor)" / "Redo (editor)" and walk the drawing editor's local steps; the
  global timeline gets the whole accepted edit at Finish (see `app/draw_undo.rs`) · **Settings…** (`GEAR_SIX`) opening the program-settings window
  (`App::draw_settings_dialog`; see `settings.rs` / M21).
- **Analysis** — measurements on the loaded structures; pure computation on the scene, so it is in
  the browser build too. **Align…** (`ARROWS_IN`) opens the alignment window
  (`app/align_dialog.rs`, [`analysis.rs`]): **Source** and **Target** rows, each `[molecule ▾]
  [selection text] [⌖ pick a rep] [frame ⇕]`, then the checkboxes *All frames* · *Same as source* ·
  *Common subset* · *Move whole molecule* (**all off by default**), an **RMSD:** readout that
  appears once something has been computed, and `[Align] [RMSD] [Close]`. The decisions behind it:
  - **There is no "Selection" vs "Existing rep" distinction** (the first sketch had one): a rep *is*
    a molecule plus a selection, so the **⌖ picker** just writes those into the row — click a rep in
    the tree or in the 3-D view — and the text stays editable. It reuses the Interactions partner
    picker's whole gesture through **`RepPick`** (`Partner` | `Align(side)`) — one pick mechanism
    with a destination attached, dispatched by `App::choose_rep`, rather than one flag per feature.
  - **The molecule dropdown is group-aware and scrolls** (`mol_entries`/`chosen`/`group_entry`): a
    [`MolGroup`] is **one** expandable row (`⧉ ligands20.sdf — diazepam ▸`) whose submenu lists the
    members with the shown one marked as the panel marks it; clicking the row itself takes the
    **shown** member, so the common case is one click. Listing members flat is what broke this
    control — a 20-pose SDF buried every other molecule — and it also misrepresented a group, which
    the rest of the UI treats as one thing showing one member at a time. Both levels are wrapped in
    a `ScrollArea` (`LIST_MAX_H`), since a menu taller than the screen can't be used at all. A
    chosen member reads qualified by its group (`ligands20.sdf: aspirin`), and a freshly opened
    dialog defaults to the group's **shown** member (`default_mol`), never to a hidden sibling.
  - **The selection field has a fixed width and the window grows around it** (`SEL_FIELD_W`,
    `set_min_width(MIN_WIDTH)` rather than `set_width`): it used to take whatever the molecule
    dropdown left over, so choosing a group member — whose label carries the group's name — squeezed
    the longest thing typed in this dialog down to a few characters. Both dropdowns share one
    reserved width (the wider of the two current labels, `max_label_width`), which also keeps the
    two rows' columns lined up with each other.
  - **`Common subset` is off by default**: atom for atom is the honest comparison and it *reports*
    a count mismatch, whereas name-pairing guesses — something to switch on deliberately.
  - **`All frames` sits on the Source row**, because it belongs to what *moves*: it fits every frame
    of the source molecule onto whatever the target is (a whole trajectory onto a reference
    structure, or onto one of its own frames). Enabled only when that molecule has >1 frame.
  - **`Same as source`** makes the target the source's own molecule + selection at the frame in the
    **source's** frame box (that box is then the *reference*), which with `All frames` is the usual
    trajectory fit. With it off, the frame that moves is the molecule's **displayed** one — the
    source's box is spoken for, and comparing a frame with itself would do nothing.
  - **`Move whole molecule`** applies the fit to every atom of the source molecule; **off (the
    default)** moves only the atoms its selection matched. The transform comes from the selection
    either way. Off means a partial selection is moved *out of* its molecule — which is the user's
    explicit choice of default.
  - **RMSD** is reported after the fit for [Align] (so it is the residual, measured from the stored
    coordinates) and without moving anything for [RMSD]; over several frames it reads
    `mean of N frames (min …, max …)`, since one number for a fitted trajectory can't say whether
    it is uniformly close or has outlier frames.

Then one **molecule row** each:
expand-caret + **name** (**bold** via `widgets::bold_name` — the embedded Ubuntu Bold; see
`theme.rs`; a group's *shown* member is additionally underlined) (the atom/frame counts are no
longer shown inline — they're a **hover tooltip** on the name: `N atoms / M frames`) + **Load-trajectory** (`FOLDER_OPEN`, left of the
name), right-justified **add-rep** · **zoom-to-molecule** (`MAGNIFYING_GLASS_PLUS` →
`Camera::focus_bbox`) · eye · a **per-molecule menu** (`LIST` hamburger, replacing the old
standalone trash/box buttons): **Edit (draw mode)** (all visible selections), **Save molecule…** (`FLOPPY_DISK` → `save_molecule`, native),
**Load mesh…** (attach a PLY file to this molecule),
**Rename…** (`PENCIL_SIMPLE` → `rename_mol` + the `draw_rename_dialog` modal; edits `mol.name`,
persisted in sessions via `MolSession.name`), **Show periodic box** checkbox (`mol.show_box`),
**Delete frames…** (`SCISSORS` → the delete-frames modal; enabled only with a loaded
trajectory), **Delete molecule** (`TRASH`). A **two-row trajectory bar** appears below when
>1 frame (row 1: play · frame/total · fps · loop · **slider-zoom** toggle (±25-frame window,
enabled >50 frames) · **step** = playback skip per tick; row 2: first · back · full-width scrub
slider · forward · last); reps listed (indented) when the molecule caret is open. A molecular group has first, previous, slider, next and last controls followed by
an editable member number. Enter 1 to select the first member. The
**Load-trajectory** modal's *Last frame* is a **text field** (empty = read to EOF), not a checkbox.

Native file reads and parsing run on workers. Synchronous loads keep the interface
blocked until the result is installed. After one second, a centered **Loading...**
message and spinner appear over a dimmed interface. Slow loads of files supplied
on the command line also print the message once in the terminal; GUI loads stay
silent. This covers command-line startup, structures, synchronous trajectories,
sessions and their source files, docking data, and meshes. Fast loads show no modal.
Asynchronous trajectory loads keep the interface usable and show **Loading...** in
a lower-right progress panel matching movie rendering, with the number of frames
loaded and a total when the selected range provides one. The panel disappears
on completion or failure and stacks above movie progress if both are active.
Async trajectory failures reopen the load dialog with the reason, including the
actual and expected atom counts for a mismatch, while preserving the file and range.

**Custom mesh rows** (`app/meshes.rs`) appear below the owning molecule's selections.
Each row has a mesh icon, name, visibility toggle, and a menu with **Save…** and
**Delete**. The style selector offers **Points**, **Wireframe**, and **Surface**,
with the same material picker as a representation. Points has a **Point size** slider
(1–10 pixels); Wireframe has a **Line width** slider (1–10 pixels); Surface has a
**Smoothing** slider (0–5). These controls are undoable. A hidden molecule also hides
its meshes. Save writes the original PLY data with vertex colors and normals; it does
not bake in smoothing or the display material. Browser Save downloads the file.

**Top view toolbar** (`draw_view_toolbar`, an `egui::Panel::top("view_toolbar")` *above*
the viewport — a real panel, **not** a floating `Area` over the 3D image; spans the central
area right of the left panel, added in `ui()` between the left panel and `draw_viewport`).
Left-aligned **selection controls**, then a right-aligned (`Layout::right_to_left`) **hamburger**
opening the compact view-settings popup:
**selection** — a **`Selection mode`-labelled pick-mode dropdown** (`Off` default / `Info` / `Click` / `Lasso` —
see `pick.rs` / M11; **`Info`** highlights hovered atoms/residues without selecting them.
Hover info includes the sidebar molecule/rep address (such as `m0:r1`). **`Click`** hovers to show the atom's identity/glow and **on click
selects** the hovered atom/residue — merging it into the molecule's **active (pending) selection**
via the same op as the lasso (plain = replace, **Shift** = add, **Ctrl/⌘** = subtract;
`merge_into_pending`), expanded per the `Atoms`/`Residues` scope; in `Lasso` an LMB drag accumulates
`App::lasso_path` and **Alt+LMB orbits** (rotate the view without leaving Lasso mode), the polygon is
drawn as a cyan polyline, and on release `finish_lasso` stages the enclosed atoms — both paths feed
the same `Molecule::pending` (*not* a rep yet) glowing highlight + minimal accept/discard UI;
**two-step**, so accepting is the only undoable part) and — **only when the selection mode isn't
`Off`** — a **`Scope` dropdown** (`Atoms`/`Residues`/`Bound H` — how a hit expands;
`App::selection_mode`, see `pick::expand_selection`; `Bound H` is lasso-only, hidden in `Info`/`Click`). In
`Click`/`Lasso` mode, while a modifier is held a **modifier hint** (add/subtract, + rotate for
Lasso-Alt) is drawn as a **floating overlay on the 3D viewport** (a top-center pill,
`draw_modifier_hint_overlay` in `draw_viewport`) — *not* a toolbar row, so it never resizes the view.
In `Info`/`Click`, interaction dashes also highlight on hover and report their type, distance
(nm), and applicable angles (degrees) or lateral ring offsets. Hydrogen bonds detected by the
heavy-atom fallback report that no H angle is available. Hovering or clicking a dash does not
change the atom selection.
**centre of rotation** (`GPS_FIX` button, or the **C** key outside Draw mode / text fields) — VMD's
`c` pick: arms the one-shot `App::center_pick`; the cursor becomes a crosshair, the hovered atom gets
the pick ring, and a click makes it the rotation centre (`Camera::set_center` → `Camera::pivot`). The
view does not move; every rotation (`Camera::rotate_by`: orbit, roll, the API's rotate/roll) swings
the rig about the pivot, so the atom keeps its screen position. Esc or an empty click cancels; any
re-framing (Reset view, `recenter`, `focus_bbox`) drops the pivot. `Camera::clip_offset` keeps near/far,
the depth cue and the OIT range on the scene while the pivot rotation moves `target`, so the far side
is not clipped; it moves with `target` on pan / Shift+RMB (slabbing unchanged).
Cartoon / Surface reps are picked on the mesh they draw (see `pick.rs` in MODULES.md), so the
centre pick and Click selection work on a ribbon / surface of any structure (all-atom or CG).
**View-settings hamburger** (`LIST`, right-aligned) opens a compact popup anchored
under the button, with Camera / Lighting / Scene tabs. It contains only the **View**
page. **Edit → Settings** opens the full movable settings window and reopens its
last-used section. Its sections are Appearance, Render, View, Reps, Styles,
Materials, Colors, and Behavior. Render includes the dashed wrap-around bond option;
Behavior contains periodic bond-search controls. The Colors page has one preset dropdown for Default, VMD,
PyMOL, Discovery Studio, MOE and Mol*. It changes element, secondary-structure and
continuous colors together while preserving the discrete palette. Individual edits
show Custom; sessions and saved startup settings retain the chosen colors.
Styles edits geometry defaults for every style (including
interaction detection), while Materials uses the same preview-asset picker as the
representation row. Relevant shader sliders sit beside a live glycine VdW preview colored by element.
Velvet uses a single surface with matte lighting and a broad, tinted sheen.
Edge softness (0–1, stored as `hairiness`) reduces shading contrast near grazing
angles. Sheen controls its strength; Roughness controls its width. It adds no
layers or transparency and skips hard-surface AO/shadows to keep edges muted.
Styles also shows a live preview using the viewport renderer: glycine (C, N, O, H) for atom/bond
styles and the small crambin protein (PDB 1CRN) for Cartoon and Surface. Drag either preview
to rotate at fixed zoom; its camera fits a rotation-invariant envelope of the
rendered spheres, bonds and mesh.
Choosing a style/material in these editors does not switch the scene's representation
styles/materials; changing its options updates matching representations.
Both presentations use the same `settings_page_view` controls.
The popup closes on an outside click, except when a child dropdown/color picker
owns that click; the full window closes with its X button or Escape.

All settings apply to the running session immediately, without saving startup defaults.
The shared footer contains exactly **Default / Revert / Save** on every tab:
- **Default** restores factory values on the active tab only. The View popup and
  full editor reset Camera, Lighting and Scene separately. The Styles and Materials
  pages reset only the selected style or material preset.
- **Revert** restores the settings captured when the dialog opened, including distinct
  per-representation and playback values and previously detected bonds. Save does not
  move this baseline. Camera position, orientation, and zoom are not reset.
- **Save** persists all current settings as defaults for future sessions (native config file or browser localStorage), while keeping
  the editor open. Closing keeps live changes and does not save them as defaults.

View controls include projection, frame fill (used on the next framing action), fog,
background (Solid, Gradient and Transparent appear on separate rows with swatches beside the selected mode), AO radius in nm, shadow softness, GI, and axes. Representation preferences
update loaded representations and also govern new ones. Picking and playback changes
apply live. Bond-detection settings re-evaluate loaded connectivity and govern new loads;
recorded chemical orders and source bonds are preserved. Save failures appear in the editor.
Saved native defaults persist across restarts; saved browser defaults use localStorage.

Under **Scene lights**, **Main light X** controls the horizontal direction
of the light that casts shadows. **Main light Y** controls its vertical
direction. Positive values light the scene from the right and above.
**Main intensity** adjusts its brightness. **Fill intensity** adjusts the
light from the opposite side to reveal detail in shadowed areas.

**Ambient occlusion** darkens creases and contacts. It is off by
default. Select the checkbox to set the strength and radius for the whole scene.
Strengths from 0 to 1 reduce ambient light. From 1 to 5, occlusion also reduces
diffuse light from the main and fill lights. Highlights and emission retain their
intensity. Clearing the checkbox preserves both values and turns off AO for
all materials.
Lines, flat outlines and Velvet do not receive AO. The live view
uses screen-space samples. Ray tracing can also see hidden occluders. At full
**Indirect light** the tracer replaces ambient light and AO with diffuse bounces.

**By style** assigns Structure to Cartoon and Element to the other styles.
A representation keeps a different color scheme when switching styles.
The slider rows align their tracks and editable fields. Use **−** on the left
to decrease the value and **+** on the right to increase it. Drag the track or
number to adjust it, or click the number to type a value.
Narrow panels place labels above the sliders.

**Colors** edits the shared `ColorPreferences`. Common element tiles open a color
picker; **Other elements…** opens a periodic table with all 118 elements. The next
section has nine secondary-structure colors: α, 3₁₀ and π helices, β sheet and bridge,
turn, bend, polyproline, and coil. The **Continuous palette** has editable endpoint
and middle colors and a movable midpoint. It controls Index, B-factor, and Charge.
B-factor and Charge endpoint readouts use the selected representation's atom selection;
Charge also uses its Partial/Formal setting. The **Discrete palette** starts with 18
colors, supports **Add color** and a **Remove colors...** toggle that shows clickable
**×** symbols on the swatches, and keeps at least one
entry. Chain, ResID, ResName, and color-picker presets use this palette. **Default**
resets only this page's colors. Sessions store the active palette independently of saved
startup defaults; older sessions without colors keep the active startup preferences.
All color pickers show the active discrete palette as clickable swatches on the
right, including element, secondary-structure, gradient, Solid, background,
silhouette, glow, emission and accent colors. Selecting a swatch applies its color and keeps the picker open.

Toolbar buttons use the **`overlay_button` helper** (a fixed-height framed button, glyph **centered
by ink bounds** `Galley::mesh_bounds`, not the font line-box); the **`toolbar_label`** helper draws
the `Selection mode`/`Scope` labels with the **same ink-centering** so they line up with the buttons next
to them. Dropdowns hang off `egui::Popup::menu(&resp)`.

Each rep is a **two-row block** (`ui.vertical`; the whole block is the reorder drop target
via `dnd_hover_payload`/`dnd_release_payload`):
- **Row 1**: **drag handle** (`DOTS_SIX_VERTICAL` in `dnd_drag_source(payload=index)`) ·
  **selection field** (fills the row's remaining width, bounded by `Sides::shrink_left`
  against the compact action group) · right-justified compact actions
  (`Layout::right_to_left` + `compact_actions`): **zoom-to-selection** (`MAGNIFYING_GLASS_PLUS`
  → `Camera::focus_bbox` on the rep's `sel` bbox) · eye · a **per-rep menu** (`LIST` hamburger)
  holding the less-frequent actions: **Label…**, **Duplicate** (`COPY`), **Save selection…**
  (`FLOPPY_DISK` → `save_rep_selection`, native), and **Delete** (`TRASH`). Editing
  is on the molecule menu; the group menu edits its currently shown member. The rep's
  **selection error** (if any) is shown in red on the next line, aligned under the field — and
  the **erroring span of the text is painted red in-place** (a `sel_text_edit` layouter colors
  from the molar caret offset to the end; see `suggest.rs`). Editing the field (`resp.changed()`)
  immediately **clears the stale message / red highlight / empty flag** (`clear_sel_feedback`),
  recomputed on commit. While the field is focused, a faint **suggestion hint** for the keyword
  being typed (e.g. `chains: A B C R`, `resid: 2..120`) appears under it (`active_hint`, from the
  cached `SelHints`), **truncated with `…`** (`Label::truncate`) so a long value list stays on one line.
- **Label…** opens a movable editor for the representation’s on-screen label. The text field
  grows to three visible lines, including wrapped lines, then scrolls vertically. Press
  **Shift+Enter** to insert a line break and **Enter** to finish editing the text. Use **−** and
  **+** to change the font size by one point, or enter a size directly. The font color dropdown
  shows the indexed palette and a custom color picker. Edits appear immediately. Clearing the
  text with the adjacent **×** or the keyboard deletes the label. The title-bar **×** closes
  the editor. **Automatic** keeps the specified gap from visible pixels of the representation
  and avoids other labels. The text can fit inside a hole in the selection.
  If no clear position fits in the viewport, the automatic label is hidden. **Manual** offsets
  the center of the text from the center of the projected selection. Positive X moves the label
  right and positive Y moves it down. Font size, gap and offsets use screen points and stay
  constant as you zoom. Image and movie exports include these labels. The 2× and 4× image
  sizes scale the text, gaps and offsets with the image.
- **Row 2** (a **settings caret** — `CARET_RIGHT`/`CARET_DOWN`, where the drag handle is in
  row 1 — toggles `params_open`; then) **style** dropdown · **color** dropdown · **material**
  dropdown (`material_picker`: button = a small shaded-sphere icon faded by opacity; the popup is a
  **grid of material previews** — each `material_cell` renders a **two-sphere-and-bond fragment**
  shaded with that material as an `egui::Mesh` (per-vertex Blinn-Phong via `preview_shade`, matching
  the lit shaders: `base·(amb+dif·N·L)+spec·(N·H)^exp` + outline + opacity-as-alpha;
  `push_preview_sphere`/`push_preview_bond`), so Glossy/Metal/Diffuse/Glass/Ghost/AO… read
  distinctly). A representation uses the configured defaults the first time
  you select a style. Each later visit restores that style's last settings.
  **Defaults** resets only the active style. Duplicates inherit the saved
  settings and can be edited independently. The expanded settings
  panel (`draw_rep_params`) is **tabbed** — **[Style]** (per-style geometry params: VDW
  *Sphere scale*, Lines *Line width (px)*, Licorice/Ball-and-Stick radii, Cartoon ribbon
  dims, Surface probe/quality/smoothing + SS-algorithm + Defaults; Lines, Licorice, and
  Ball-and-Stick also have *Bond color blend* (0 = sharp midpoint split, 1 = gradient
  along the full bond, intermediate values widen the transition about the midpoint).
  The blend is saved with each rep and defaults to 0 for older sessions. Every style has at
  least one tunable so Defaults is always shown), **[Traj]** (`draw_traj_tab`: *Update every
  frame* = `rep.dynamic`; *Recompute SS every frame* = `ss_per_frame` for Cartoon/SecStruct;
  *Smooth window* = `rep.smooth_window` — odd (1=off, 3,5,7…; a half-width `DragValue` shown as the
  window via `custom_formatter`, flanked by −/+ buttons stepping by two frames within
  1..=31), trajectory smoothing; sets `coords_dirty`), **[Periodic]** (`draw_periodic_tab`, **only shown when the
  molecule has a box** — gated by `mol.system.state().pbox.is_some()`: *Self* / *Box* checkboxes
  + six `spin_u32` spinboxes −x/+x/−y/+y/−z/+z (a `DragValue` flanked by `−`/`+` step buttons,
  range 0..=8) giving the image counts along ±a,±b,±c; these
  are render-only so the tab returns a `view_dirty` bool instead of setting `geom_dirty`),
  **[Visuals]** (Silhouette width, Glow and Emission strengths). Each row has its
  own custom color checkbox and swatch. Clear the checkbox to use black for
  Silhouette or the representation colors for Glow and Emission. The swatch
  retains the last custom color. Set a slider to zero to disable an effect.
  Sessions preserve the values, colors and checkbox states. The final optional tab is
  **[Color]** (`draw_color_tab`, **only shown for a color scheme that has options** — gated the same
  way [Periodic] is gated on a box, so today only `Charge`): *partial* / *formal* **radio buttons**
  (`rep.charge_kind`) with an **icon-only ⚡ button right after *Partial*** (tip *"Compute Espaloma
  charges on selection"*, native-only — it sits with that option because partial is the charge it
  assigns; formal charges are read from the structure, never computed). **Only failures are shown**,
  wrapped and red — a success shows in the colors, and `App::ui` drops the message on the next
  click/keypress/scroll so a stale error can't sit there reading as if it were still true. Because
  the panel only sees the rep, the button is reported back via **`RepParamsOutcome`** (the same
  deferred-action pattern as the Interactions partner/settings buttons) and
  `App::compute_rep_charges` runs it once the `&mut Molecule` borrow ends. For a **shared rep of a
  [`MolGroup`]** it charges **every member**, not just the shown one (a group is meant to be treated
  as one set, and only one member is visible at a time), recording all of them as a **single**
  `StructEdit::Charges` step via `History::record_structs` so one Ctrl+Z takes it all back. Tab in
  `rep.settings_tab: SettingsTab`. The tab bar uses the shared **`tab_bar(ui, &mut current, &[(T,
  label)…])`** helper — the **app-default tab style** (underline tabs: selected = bold + accent
  underline, others weak/clickable), reused by every tabbed UI (rep settings, the delete-frames
  dialog, …) so they stay consistent. Style and color are **icon+text** buttons built by the shared
  `picker_button(label, draw_icon)` helper (drawn glyph + label + caret, painted as a **button at
  rest** — fill/stroke/ink from the widget state, so a dropdown reads as clickable against a
  same-coloured panel and matches the buttons beside it → `egui::Popup::menu`
  of icon+label rows). `paint_style_icon` draws each `RepKind`; `paint_color_icon` (which takes the panel's
  `ink` colour, since the **molecular** colours it depicts are fixed but a pale one — carbon grey,
  the charge ramp's white centre — dissolves into a light panel without the ink-derived hairline it
  outlines every swatch with) draws each
  `ColorMethod` (Element = CPK dots, Chain = interlocking colored links, ResID =
  backbone-with-residues diagram, ResName = "ALA" on rainbow, Index = "123" colored digits,
  Beta = "B" on rainbow, **Solid = a filled swatch of the chosen color**). The `Solid` row is a
  **submenu** (`egui::containers::menu::SubMenu`, ⏵): hovering opens a panel with a preset
  swatch grid (the active discrete palette, `swatch_button`) + a full `color_picker_color32` (the submenu uses
  `CloseOnClickOutside` so dragging the picker doesn't dismiss it).

History labels via `describe_change` ("edit selection", "change coloring",
"reorder representations", …). FPS in the footer.


Shift+RMB moves the scene through the front clipping plane. The far clipping plane
automatically covers the visible scene, including when a small selection is framed.
**Render → Reset clipping** fits the visible scene and clears the clipping offset
while preserving the viewing orientation.

The drawing palette has **Undo** and **Redo** buttons for the editor's local steps
(the same as Ctrl+Z / Ctrl+Shift+Z in Draw mode); each tooltip names the step. One
click with its automatic relax is one step; Clean up and a bond twist are their own
steps. **Finish** accepts the edit: global undo then reverts it as one step.

The drawing palette has separate **H+** and **H−** buttons. H− caches removed
hydrogens; H+ restores cached sites and then fills missing valences using local
molecular geometry. These actions preserve existing coordinates. They operate on
the union of visible selections of the edited molecule and do not run on shared
or trajectory molecules. The tooltip explains a disabled action. A chemistry
assignment failure appears in the status message.

**Clean up** uses GAFF2 with Espaloma charges and an L-BFGS optimizer. It moves the
union of visible selections of the active molecule. Hidden atoms exert forces but
stay fixed. Missing hydrogens are completed in a temporary model; cleanup does not
add atoms to the visible structure or change the hydrogen cache. Status reports
energy, force, convergence/step-limit/line-search outcome, or a preparation error.
Successful coordinate changes remain undoable. Cleanup requires an owned,
single-frame molecule with at most 300 original atoms. The current nonbonded model
uses a 1.0–1.2 nm LJ switch and shifted-force Coulomb with a 1.2 nm cutoff, without PME.
