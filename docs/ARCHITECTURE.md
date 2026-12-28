# molar_vis — Key architecture

> Reference doc for [molar_vis](../CLAUDE.md). Split out of the master `CLAUDE.md` for on-demand reading — see it for the project overview, build quick-start, and the full docs index.

## Key architecture

- **Strategy A rendering** — the 3D scene is drawn into our *own* offscreen color +
  depth textures, then composited into egui as an `Image`. egui's render pass has no
  depth attachment; this gives full depth control for impostors.
- **Anti-aliasing = SSAA** (`SSAA` in `render.rs`, default 2×) — the offscreen targets are
  allocated at `SSAA×` the viewport (clamped to `max_texture_dimension_2d`); egui's existing
  `FilterMode::Linear` downsamples into the 1× image rect (a 2×2 box average). This smooths
  **everything**, crucially the **impostor silhouettes** (decided per-pixel by `discard`, so MSAA
  can't touch them) as well as the cartoon mesh and lines — no MSAA targets / depth-resolve / OIT
  rework. The camera viewport param (`params.yz`) stays at the **logical** size so fat-line pixel
  widths come out correct after the downsample (a 2× target with logical viewport → line is `w`
  final px). Cost: `SSAA²`× fragments per re-render; idle still 0 GPU (render-skip unchanged).
  Periodic line dashes use one quad per bond stub and discard gaps in the fragment
  shader. A negative internal line width marks dashed segments; its absolute value
  is the visible pixel width. Dash length and spacing share the CPU constants used
  when ray tracing expands those segments. This keeps trajectory vertex buffers
  independent of the number of dashes on long periodic links.
  Periodic line and cylinder stubs are limited to half the bond's reference
  minimum-image length from the structure (trajectory frame 0). The current frame
  determines their direction, so increasing the box or separating atoms cannot
  lengthen the stubs. Reference lengths are cached with the primitive topology.
  With periodic handling enabled, links stretched beyond twice their reference
  length also become dashed stubs. If the nearest image is unchanged, their
  stubs point away from the interior connecting segment instead of crossing the box.
- **Impostors** — spheres & cylinders are GPU ray-cast in fragment shaders that write
  analytic `frag_depth`, so they occlude correctly against each other (and, later, the
  cartoon mesh). The camera uniform carries a perspective flag: perspective uses an
  eye-ray from the origin; **orthographic uses a parallel ray with origin on the camera
  plane (z=0)** so the near hit has t>0 (a past bug black-screened ortho). Lines are
  **screen-space fat-line quads** — WebGPU only rasterizes 1px `LineList`, so each segment
  (a pair of `LineVertex`, which now carries a per-vertex `width` px) is reinterpreted as
  **instanced** data (stride = 2 verts) and drawn as a `TriangleStrip` quad expanded
  perpendicular to the segment by `width` px in `line.wgsl` (uses the viewport size carried
  in the camera uniform's `params.yz`); width stays constant in pixels at any zoom, like VMD.
  **Cylinders are two-tone capsules** (`cylinder.wgsl` `compute_hit`): **one instance per bond**
  (not per half-bond) ray-casts a finite wall over `h∈[0,seg_len]` **plus a hemispherical cap at
  each end** (the two atoms), and colors the `p0` half `color` / the `p1` half `color1` at the
  midpoint (VMD half-bond coloring, `CylinderInstance` carries both). So a bond is one **continuous
  smooth capped tube** — no separate atom sphere abutting a capless wall (whose hard occlusion seam
  showed as a dark "crescent"/gap at end-on views). Licorice therefore draws an atom **ball only for
  bondless atoms** (`geometry::spheres_where`/`bonded_mask`); bonded atoms are rounded by the capsule
  caps. The **billboard is built in the screen plane** (axis projected to screen `u` + screen-perp
  `w`, extents `½·projected-len+r` × `r`, ×1.4 oversize) so it robustly covers the whole capsule
  **including the caps at any angle** — crucially end-on, where the old `cross(axis,view)` perp
  degenerated to a thin strip (the atom spheres used to cover the cap there). The shared fill
  light illuminates the undersides of joints independently of shadows from the main light.
  **Early-Z (conservative depth) for the impostor opaque pass** — writing analytic
  `frag_depth` normally disables early depth-test, so on a screen-filling close-up every
  overlapping sphere/cylinder is shaded (deep overdraw, the reported close-up slowdown).
  When the device advertises the **`SHADER_EARLY_DEPTH_TEST`** feature (native, Vulkan/GLES
  3.1+; requested in `launch::early_z_wgpu_options`, the shared eframe device descriptor used
  by both the native bin and `molar_vis_py`, **only when the adapter supports it**), the
  renderer injects `@early_depth_test(greater_equal)` onto the opaque `fs_main` of
  `sphere.wgsl`/`cylinder.wgsl` (`render::inject_early_z`; OIT/glow/pick entries untouched),
  letting the GPU reject occluded impostor fragments **before** the ray-cast + shading. The
  attribute requires the rasterized depth to be a *lower bound* on the true hit depth, so each
  shader overrides only `clip.z` to a **per-instance constant** conservative depth (a constant
  can't overshoot the true hyperbolic surface depth the way an *interpolated* per-vertex value does
  across a foreshortened billboard — that overshoot wrongly-culled fragments as black wedges at
  grazing close-ups). NDC depth is a function of **eye-z only** (both projections), so the minimum
  NDC depth is at the maximum eye-z: **sphere** = `center.z + radius`; **cylinder** =
  `max(a0.z, a1.z) + radius`. Two guards make it safe: **(1)** if the near pole crosses the camera
  plane (`near_c.w ≤ 0` on extreme close-ups) fall back to depth 0; **(2)** `clamp(z_ndc, 0, 1)` so
  the overridden `clip.z ∈ [0, w]` never triggers extra **near-plane clipping** of the billboard
  (an unclamped `z<0` near-clipped the quad → holes/gaps — this was a real regression). The fragment
  still writes the true analytic depth, so the depth buffer is exact and early-Z ON==OFF (verified
  numerically across fit / perspective + ortho grazing close-ups). WebGL2/wasm and
  adapters without the feature never get the attribute (the injection is a no-op) and fall back
  to plain late-Z, unchanged. **Surfaces/cartoon** are plain meshes (no `frag_depth`) so the GPU
  already early-Zs them — no change needed. Set `MOLAR_VIS_NO_EARLY_Z=1` to force the feature
  off (the A/B verification + escape hatch).
  **Spatial groups** (`render/chunks.rs`): `RepGpu` stores 8192 or more opaque spheres or
  cylinders cell by cell on a regular grid (about 512 instances in a cell, linear-time sort on
  each upload). Each pass skips the cells outside the sides of its view volume and draws the
  near cells first, so early-Z rejects most hidden fragments. The shadow pass uses the light
  view in the same way; casters outside the camera view stay in the map. Periodic copies are
  drawn nearest first. Transparent reps keep the original order, because their envelope refers
  to instances by index. The image does not depend on the groups. For this reason the
  orthographic near plane has no gap: atoms in front of the near plane all get depth 0, and
  their draw order would then select the visible one. Perspective keeps a gap of 2 % of the
  scene radius. Without early-Z (browsers) only the skipped cells save time.
  Native device creation also requests the adapter's supported `max_buffer_size`,
  rather than wgpu's default 256 MiB cap, so large molecular geometry can use
  buffers above that default when the hardware supports them.
- **Depth cueing (fog)** — fog fades all geometry toward the background (`BG` in
  `render.rs`, also the clear color) by eye-space distance, with three VMD-style falloff
  **`CueMode`s** (matching the OpenGL fog equations): **Linear**, **Exp** (`1−e^(−k·t)`), **Exp²**
  (`1−e^(−(k·t)²)`), all normalized to reach full fog at the far plane so switching modes keeps the
  far-fog at `strength` and only changes the ramp shape. The camera uniform carries
  `cue = [near, far, strength, mode]` (eye-space, derived per frame by `Camera::cue_uniform`
  from `distance`/`scene_radius` + the scene-relative `DepthCue { enabled, start, strength, mode }`
  on `Camera`) + `fog_color`. Every fragment shader applies the shared `apply_fog(color, eye_z)`
  (computes normalized depth `t∈[0,1]`, selects the curve by `cue.w`); line/mesh pass eye-space `z`
  as a varying, the impostors use their ray hit. Lives in `Camera` so its `PartialEq` re-renders on
  change; the top-view-toolbar depth-cue popup has the **mode tabs** (`tab_bar`) + Strength/Start
  sliders and stays open until you click outside/the button (`CloseOnClickOutside`).
  `MOLAR_VIS_DEBUG_CUEMODE=linear|exp|exp2` sets it headlessly.
- **Lighting**. All views use one camera-relative main light, a broad fill and ambient
  light. The main light points toward (0.62, 0.82, 1) in eye space and its intensity
  defaults to 1. The fill intensity defaults to 0.24. Settings → View → Lighting
  controls the rig. The camera and view defaults persist these values.
- **Opaque lighting**. Simple views shade surfaces directly. When deferred effects
  are active, the opaque pass stores a half-float normal, source owner, material
  word, base RGB and surface type in an `Rgba32Uint` target. The fullscreen pass
  reconstructs the position from depth and shades the visible surface. It applies
  contours and fog after lighting.
  Transparent layers use forward shading before weighted compositing. WebGL2
  uses the forward path and skips the deferred pass.
- **Ambient occlusion**. The raster pass counts neighbours above the smooth
  tangent plane within a radius in nm using a 128-point disk. The tracer uses
  cosine-weighted rays and can detect hidden geometry. Both renderers use the
  camera's radius and strength for all eligible surfaces. For strength `s`
  from 0 to 5 the camera sets the ambient weight to `min(s, 1)` and the diffuse
  weight to `max(s − 1, 0) / 4`. Both weights use the same occlusion samples.
  The diffuse weight affects the main and fill lights. Highlights, local emitters
  and diffuse bounces remain independent. Disabling AO sets both weights to zero, so
  neither renderer needs to scan the scene for materials that request AO.
  The raster shader weights each blocked sample by the cube of its elevation
  `height / distance` above the tangent plane. It maps the mean `f` of these
  weights to `1 − (1 − f)¹⁶` before applying the strength. Both exponents were fitted
  to traced images of five styles. The tracer measures hemisphere visibility directly.
  With SSAA above 1, the viewport calculates AO and shadow visibility once for each window
  pixel (`fs_occlusion`, `ssao::Occlusion`). The lighting pass interpolates between the
  samples that lie on the surface of the shaded pixel, by plane distance and normal. A pixel
  without such a sample (thin parts, some silhouettes) gets its own calculation. Exported
  images and movies calculate every supersampled pixel. `MOLAR_VIS_FULL_OCCLUSION=1` does the
  same in the viewport, for comparison.
- **Cast shadows**. The first shadowed frame allocates the orthographic
  `Depth32Float` map (default 2048²). `render/shadow.rs` fits the light volume to
  the displayed casters, including periodic instances. The volume does not follow
  the camera, so zooming and panning reuse the map. The filter radius is set in nm
  and is at least 5 texels wide. The map resolution changes the detail of the edges
  but not their softness. Closed meshes cast from their exit faces and open meshes
  cast on both sides. A 128-point filter estimates visibility for the main light.
  The tracer samples the same axis over a finite angle and tests the scene
  independently of the raster frustum. Shadows preserve fill and ambient light.
- **Representation lighting**. `render/emitters.rs` clusters emitting geometry by
  representation. The standard budget is 64 sources. Above 64 emitting owners,
  one source represents each of the 256 strongest owners at most. Copies share
  their owner's ID, which suppresses direct self-light. Opaque raster receivers
  test the strongest local source against screen depth when shadows are enabled.
  Missing depth remains unoccluded. The tracer samples one visibility ray in
  proportion to incident power. Transparent layers receive unshadowed local light
  in rasterization. Glow and Silhouette remain independent display effects.
  See the [lighting audit](LIGHTING_AUDIT.md) for the original measurements.
- **Background** — `Camera::background` (`Background { kind: Solid|Gradient, color, top, bottom }`,
  serialized, drives re-render via `PartialEq`). The opaque pass clears to `background.clear_color()`;
  for a gradient, a fullscreen pass (`render/background.rs` + `shaders/background.wgsl`) is drawn
  **first inside the opaque pass** (color only, `depth_compare = Always`, no depth-write, so it sits
  behind the geometry without perturbing the depth the SSAO/shadow passes read). Depth-cue fog fades
  geometry toward `background.fog_color()` (the solid color, or the gradient midpoint) — passed to
  `CameraUniform` in place of the old `BG` const. `MOLAR_VIS_DEBUG_BG=gradient`.
  **Transparent** (`BgKind::Transparent`) clears to (0,0,0,0) and sets `fog_color.a = 0`, the
  shaders' fog-mode flag: `depth_cue` mixes RGB by `fog.a`, so fog makes far geometry
  see-through instead of tinted. The opaque pass must not fade alpha itself: it blends "over"
  with depth writes, so a faded far atom drawn first would show through a nearer one, but not
  when drawn second. Instead the SSAO pass (`fog_fade` makes it run) scales the opaque RGBA by
  `1 - fog(depth)` after the depth test, so only the nearest surface fades, as in the ray
  tracer. The deferred pass uses the material word and surface type to skip
  the fade for flat outlines and glowing paths. OIT layers fold
  `depth_cue_alpha` into their own alpha. WebGL2 has no SSAO pass, so there the opaque
  geometry does not fade. Every
  blend is "over" on alpha, so the color target then holds **premultiplied** color: egui
  composites it directly over the viewport checkerboard (`paint_checkerboard`), and
  `CaptureReadback::read` un-premultiplies after the SSAA resize (a no-op at alpha 255), so every
  PNG export path gets straight alpha. For sRGB targets with transparency, readback decodes RGB
  to linear light before filtering and dividing by alpha, then encodes RGB for export.
  The ray tracer keeps premultiplied radiance plus
  coverage in the accumulator's `.w` (misses add the zero backdrop with coverage
  `fog_color.a`; `fog_coverage` scales opaque hits and transparent-layer opacity) and the
  resolve writes that coverage as alpha. The MP4 sink composites onto black
  (`video::composite_on_black`); PNG sequences keep alpha.
- **Scene graph** — N molecules × M reps. Each rep has a molar **selection string**
  compiled to atom indices (`compile_selection` → `system.select`). Geometry is built
  only for selected atoms (and bonds whose endpoints are both selected).
- **Dirty flags & render-skip** — `rep.sel_dirty` (recompile selection), `rep.geom_dirty`
  (rebuild + reupload geometry). `app.rebuild_dirty()` processes them each frame.
  `render_scene` runs **only** when geometry changed, the camera moved (`Camera`
  `PartialEq` vs `last_render_camera`), the viewport resized, or `view_dirty`
  (visibility/structure). No continuous repaint → **idle = 0 GPU**; egui repaints on input.


- **Ray-traced appearance**. Both renderers use `render/shaders/lighting.wgsl`.
  The indirect-light slider interpolates between ambient light
  with AO and sampled diffuse transport. Increasing the indirect fraction
  also fades the extra contact shading from the main and fill lights.
  A first miss returns the material
  ambient term. A secondary hit reflects light from the same rig and emitters.
  The tracer skips separate AO rays at full GI and excludes transparent and
  schematic geometry from indirect visibility. Both renderers use weighted OIT
  for transparent layers.
  Ray-traced lines remain thin cylinders approximating screen-space quads. Analytic
  intersections and sample patterns therefore give small pixel differences, particularly
  at thin edges. Transparent ray walks are bounded at 256 layers; smaller trace tiles keep
  their GPU submissions within the traversal budget.

- **SES surface reconstruction** — the rolling-probe surface uses a voxel distance field
  and Surface Nets. The distance-to-solvent seeds include a half-cell boundary correction;
  a baseline field filter removes occupancy noise even with the smoothing control at zero.
  Additional smoothing adds filter passes. Two bounded mesh-relaxation passes project back
  onto the field, followed by adaptive shared-edge refinement projected onto the same level set.
  Edges split when their normal angle or midpoint field error exceeds the quality tolerance;
  flat regions stay unchanged. Shared decisions and conforming transition triangles preserve
  connectivity without blanket fourfold subdivision. Higher quality tightens the tolerances;
  refinement makes one bounded pass, producing at most four children per original triangle. The field uses continuous cubic reconstruction; normals are its analytic
  gradients at the final vertex positions, then normalized. Colors
  blend along mesh edges. RT keeps primary depth on the triangles but corrects secondary-ray
  origins toward the smooth vertex tangent planes. Closed SES triangles have consistent outward
  winding; outgoing secondary rays ignore exit faces of the faceted surface, while entry faces
  of blockers still occlude. Inward shadow rays on a closed surface are classified before
  the numerical offset, preventing bias-dependent shadow-edge patches. The tracer marks
  cartoons and SES meshes as closed. Imported meshes use their own closure flag.

- **Surface CPU execution** — the distance transform reuses line scratch buffers.
  On native builds, grids of at least 262,144 voxels use Rayon to process independent
  XY planes in parallel; each plane runs X then Y, and the Z pass follows after all
  planes finish. Native Z transforms and field filtering use a shared transposed grid for
  1,048,576–67,108,864 voxels (at least 64 XY entries and 16 Z layers). The extra scratch is
  4 bytes per voxel, at most 256 MiB; no worker holds a full-grid copy. Small grids and
  browser builds use serial Z/filter paths. The transform
  preserves the arithmetic order within each line. The distance buffer is converted
  into the surface field in place, and occupancy scratch is released before extraction.
- **Rendering work reuse** — steady hover highlights do not request pulse animation.
  GPU picking restricts rasterization to the requested pixel with a scissor rectangle.
  Smoothed trajectory states are reused per window within each geometry/pick build,
  with no cache retained across frames. Ray tracing caches both ping-pong bind groups
  and invalidates them on scene-buffer or accumulator replacement. Same-size mesh
  updates write both vertices and indices because equal counts do not imply unchanged
  connectivity. Instance, mesh and pick buffers retain capacity when geometry shrinks,
  update active draw counts, and release storage when geometry becomes empty. Box,
  aromatic-ring and highlight updates use the same buffer reuse path. Surface color
  smoothing computes its fixed neighbor weights once for all filter passes.

- **CPU geometry caches** — VDW, Licorice, Balls+Sticks and Lines retain selected
  atom IDs, colors, radii and compact bond connectivity between coordinate-only
  updates. Structural rebuilds replace these inputs; dynamic selections and
  per-frame secondary structure still take the full rebuild path. Each frame
  recalculates periodic dashes, bond smoothing and positions from the displayed
  (possibly smoothed) state. Cartoon caches ordered residue trace/orientation IDs, colors
  and classification; current coordinates determine run boundaries and frames. Native cartoons
  with at least 1,024 residues and multiple runs build runs in parallel and merge in original
  order. Cartoon and Surface still rebuild mesh positions when coordinates change.
  Ray tracing borrows clean raster geometry. Preparation keys include visible geometry revisions,
  periodic images and boxes; camera inputs are included for lines, offset strands and boxes.
  Unchanged independent scenes skip conversion, BVH preparation and upload. Changed coordinates
  permit refits when type counts match, with full rebuilds after eight refits or a 1.5× SAH-cost
  increase. BVH split evaluation uses prefix/suffix bin bounds; depth is capped at 31 for shader
  stacks. Closest-hit traversal visits nearer children first with stable equal-hit rules.
  Meshes share the existing pick/glow
  cache; primitive styles retain one CPU instance copy. Dirty selections, geometry
  or coordinates, a different dashed-PBC setting, and gray draw-mode geometry reject
  reuse. Uncached and headless scenes retain the full-build fallback.

- **Opt-in performance measurements** — `MOLAR_VIS_PROFILE=1` emits JSONL CPU timings,
  scene/adapter metadata and GPU timestamp durations for render and compute passes. Native
  device creation requests the timestamp feature only when profiling and supported. Query
  results map asynchronously; at most four readbacks may be outstanding. Unsupported devices
  retain CPU measurements without GPU queries; the browser path leaves profiling disabled.
  `scripts/summarize_render_profile.py` reports median, p95 and ranges after warmup.

- **Background geometry** — native static viewport rebuilds can run Surface (at least 256
  atoms) and Cartoon (at least 1,024 residues) as owned numeric jobs in the existing Rayon
  pool. At most two jobs are active; further work retries the current input instead of queuing
  snapshots. Job ownership is tied to the representation. Dirty edits, replacement and removal
  cancel/drop its old receiver before any result can be installed. Upload and scene mutation
  stay on the UI thread. Previous complete meshes remain displayed until replacement is ready;
  picking uses those mesh caches and progressive tracing waits. Captures, drawing, trajectory
  playback and browsers keep synchronous geometry. Worker failure disables jobs for that rep.

- **Exact shader and shadow reuse** — AO and soft-shadow disk offsets share a generated
  constant table while retaining 128 samples. The smooth bond flare is the envelope of spheres between an atom and the strand waist.
  Its power function is quadratic in the sphere parameter. Eliminating that parameter gives
  a quadratic ray equation for centered strands and a cubic for offset strands. Rasterization,
  shadow maps, ray tracing and transparency use the same surface and tangent planes. Shadow-map reuse requires identical
  light matrices, instance transforms and ordered opaque caster revisions. Unknown/dirty/pending
  geometry falls back to redraw, and map replacement clears the key. Camera-relative lighting
  is included in the key. The deferred shadow application still runs for the current view.

## Custom meshes and color preferences

Custom PLY meshes belong to a molecule, outside its atom representations. They use
world coordinates in nm and stay static when trajectory frames change. Molecule
visibility gates mesh visibility. `mesh::Mesh` retains immutable source data plus
display state, topology caches, and GPU buffers. Surface style uses triangle geometry;
Points uses screen-space point quads and Wireframe uses screen-space lines. The
ray tracer gathers the corresponding visible geometry with the selected material.
Point diameter and line width are specified in pixels, independent of zoom.

Smoothing creates cached display geometry from the source. Paired Taubin passes
limit shrinkage, preserve vertex colors, and keep open boundaries fixed. PLY export
uses the source data, so neither smoothing nor material changes alter saved vertices
or colors. Undo snapshots and sessions include the mesh state and source data; sessions
therefore do not need the original PLY file to restore a mesh.

`ColorPreferences` supplies one palette to all atom representations through their
`ColorSpec`. Changes invalidate the affected geometry so viewport and ray-traced
colors agree. Element overrides and nine secondary-structure colors are independent
of the shared continuous gradient and discrete palette. Index, B-factor, and Charge
normalize their values before sampling the same three-stop gradient; its middle stop
can move. Chain, ResID, and ResName cycle through the discrete palette, which also
supplies color-picker presets. Imported mesh colors remain in the mesh source.

Settings Save persists preferences in the native configuration file or browser
localStorage. A session stores its active colors in `ViewState.colors`; an older
session without that field retains the active startup preferences. Color changes are
program settings, while mesh display changes participate in scene undo/redo.
