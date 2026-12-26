# VMD 2.1.0 alpha rendering audit for molar_vis

26 December 2026 · Working tree based on `3ac9b66` · wgpu 29.0.4

## Implemented features

The following images show 2LAO in the native renderer. Each view uses the same
geometry, camera and material with one effect enabled at a time.

| Representation | Silhouette | Glow |
|---|---|---|
| Cartoon | ![Cartoon with an exterior outline](vmd-2.1/cartoon-silhouette.png) | ![Cartoon with a warm glow](vmd-2.1/cartoon-glow.png) |
| VDW with ambient occlusion | ![Atoms with an exterior outline](vmd-2.1/vdw-silhouette.png) | ![Atoms with a warm glow](vmd-2.1/vdw-glow.png) |

**Visuals → Silhouette** adds a colored outline 1–4 output pixels wide
outside the selected representation. Each representation has its own width
and color. The depth change within a ribbon cannot create a line.
Where two representations overlap, the nearer one's outline covers pixels on
the farther one. In transparent exports, the outline extends the alpha coverage.

**Visuals → Glow** brightens the representation and adds a soft halo.
**Visuals → Emission** lights nearby surfaces even when global illumination
is off. A slider value of zero disables the corresponding effect. The following views show
the same eight ball-and-stick residues in 2LAO at strength 2.

| Both off | Glow only |
|---|---|
| ![Gray ribbon and unlit residues](vmd-2.1/ribbon-off.png) | ![Glowing residues](vmd-2.1/ribbon-glow.png) |
| **Emission only** | **Both on** |
| ![Red light on neighboring ribbons](vmd-2.1/ribbon-emission.png) | ![Glowing atoms lighting nearby ribbons](vmd-2.1/ribbon-on.png) |

Glow and Emission share a tint from the standard color picker. Clear **Custom
color** to use the [individual atom colors](vmd-2.1/ribbon-element.png).
Sessions preserve the strengths, custom swatch and silhouette settings.

The rasterizer and ray tracer group the geometry into at most 64 light sources.
Each source contributes according to its area, color, opacity, distance and
the receiving surface's normal and diffuse reflectance. The interactive view
approximates direct illumination without shadows from these sources. The tracer
also tests for intervening opaque surfaces. With global illumination enabled,
diffuse rays collect emitted light at secondary hits.

With one opaque representation and Glow off, the rasterizer reads outline
coverage from the depth buffer. A lone emitter has no neighboring representation
to illuminate. Other scenes with active effects use
a separate pass to find the nearest visible representation at each pixel.
The tracer makes one tiled sweep of center rays per image and reuses the result
across samples. The shared mask needs 8 bytes per render pixel. Only Glow uses
a separable Gaussian blur at half the output width and height. The outline and
the source surface retain full resolution.

**Cartoon → Style** offers 4–24 spline subdivisions per residue. Existing
sessions use 12. **Adaptive detail** halves the count during trajectory
playback, rounds up and keeps at least four subdivisions. The full mesh returns
on pause and for capture. Changing sampling preserves cached secondary structure.
Tests compare mesh indices, positions, colors and picking IDs against a fresh
build, including ribbons with filled cutouts.

### Integrated raster timings

The [silhouette_molecular_frames test](../crates/molar_vis_core/src/render/appearance_tests.rs)
used 2LAO at 480 × 360 with 2× supersampling per axis, orthographic projection and
early depth testing on an integrated Radeon GPU. The test rendered each mode
separately, discarded four warmup frames and measured 21 frames, waiting for GPU
completion after each frame. The table gives the median of three process medians
in milliseconds per frame. The outline width was one pixel and Glow strength
was 2.

| Representation | Both off | Silhouette only | Glow only |
|---|---:|---:|---:|
| Cartoon, AO off | 0.619 | 0.728 | 1.172 |
| VDW, AO off | 1.058 | 1.378 | 2.116 |
| VDW, AO on | 4.065 | 5.454 | 5.487 |

The [emission_lights_cartoon_beyond_the_halo test](../crates/molar_vis_core/src/render/appearance_tests.rs)
used the same measurement procedure on the 512 × 512 close-up above with
element colors and strength 2. The table shows the median times across three
runs. These timings depend on GPU load and apply to this scene.

| Both off | Glow only | Emission only | Both on |
|---:|---:|---:|---:|
| 1.327 ms | 1.928 ms | 1.912 ms | 2.415 ms |

The renderer computes the light incident on both sides of each cartoon vertex
and interpolates it across triangles. With a custom red tint, the source
increased the red channel by more than eight levels on 30,721 opaque pixels
outside its halo. The test identified the halo by rendering the glowing
representation alone on a transparent background. At maximum strength, the
halo adds light to bright surfaces and preserves white backgrounds.

GPU tests check that a representation's own overlapping parts retain their
shading and that a foreground outline uses the correct color on the rear surface.
In a second scene an opaque atom hides a red emitter. The emitter still lights
nearby atoms without changing background coverage. A separate test checks
indirect illumination beyond the halo with global illumination enabled.

## Original feasibility study

The [VMD release notes](https://www.ks.uiuc.edu/Research/vmd/vmd-2.1.0/index.html)
describe changes since 2.0.1 in the 23 December alpha. All measurements and images
below come from experimental builds of molar_vis. They do not compare the speed of
the two programs.

## What can use the current rendering paths?

| VMD feature | Recommendation for molar_vis | Cost and limits |
|---|---|---|
| Carbons only | Add an option to [ColorSpec and Colorizer](../crates/molar_vis_core/src/color.rs). Apply the selected method to atomic number 6 and use the active element palette for other atoms. Keep the whole selection so bonds stay intact. | [PrimitiveCache](../crates/molar_vis_core/src/geometry/primitive_cache.rs) already stores a packed color per atom. Static coloring adds no shader, draw call or upload bytes. Dynamic selections repeat the CPU work. Changing a surface color still rebuilds the surface. |
| Width By | Start with B-factor and occupancy for VDW and Balls+Sticks spheres. MolAR exposes both fields. Cache the scaled radii and use the same calculation in the full builder, [picking](../crates/molar_vis_core/src/pick.rs), highlights, bond smoothing and framing. | The sphere stays 32 bytes. Larger radii cover more pixels and can increase ray traversal work. Doubling a projected radius quadruples its disk area. This is a display scale and should leave physical radii used for contacts and surfaces unchanged. |
| Widths on ribbons and tubes | Cache a scale per Cα or Martini BB bead and interpolate it along the [cartoon spline](../crates/molar_vis_core/src/geometry/cartoon.rs). Preserve the arrow taper and scale both axes of a coil. | A fixed subdivision count keeps ordinary mesh counts stable. Validate cutouts separately. User arrays need atom mapping and cache invalidation when the data change. A different array each frame has an ongoing cost. |
| NewRender, independent image sizes and alpha | Extend the [image dialog](../crates/molar_vis_core/src/app/export.rs) beyond 1×, 2× and 4× viewport size with physical dimensions, DPI and pixel presets. [Python](../crates/molar_vis_py/src/lib.rs) and [the offscreen API](../crates/molar_vis_core/src/app.rs) already accept width and height. Raster and traced PNGs already preserve transparency. | Presets add no interactive work. Use the requested aspect ratio and a consistent scale for labels, lines and bond offsets. Check texture, supersampling and readback limits before rendering. The tracer processes tiles but holds two full-size RGBA32F images, about 253 MiB at 3840 × 2160 before output and readback. |
| GLB, animated GLB, 3MF and binary STL | Export on demand. Start with static GLB from displayed meshes and shared sphere and cylinder geometry. [PLY export](../crates/molar_vis_core/src/mesh.rs) currently saves the imported source mesh. | Keep export tessellation out of playback. Animation needs stable atom identities and a policy for changing topology. Printing needs explicit scale and closed, printable geometry. A collection of overlapping spheres may need a solid union. |
| Pictures and rotating panoramas | Cache one texture per background. Extend the [gradient draw](../crates/molar_vis_core/src/render/background.rs) and composite the image behind premultiplied traced coverage at resolve. Rotate a panorama with the view orientation. | Texture sampling costs time when enabled. Avoid a lookup per ray sample. Keep the existing clear for solid backgrounds and leave transparent exports clear. Define fog and orthographic panorama behavior explicitly. |

For scalar colors and widths, keep a fixed range across trajectory frames to avoid
flicker. Use a neutral multiplier for missing, constant or invalid width data. Test
both fresh geometry and cached updates, including shared Python inputs.

## Silhouettes and line art

VMD enables silhouettes by default and offers adjustable width and a line-art mode.
The [existing Outline material](../crates/molar_vis_core/src/render/shaders/lighting.wgsl)
uses the angle between the surface normal and the view direction. Its width therefore
changes in pixels with zoom and curvature. It cannot reliably mark where one
front-facing surface hides another.

| Current VDW rendering | Four-neighbor depth contours |
|---|---|
| ![2LAO colored by residue](vmd-2.1/control.png) | ![The same 2LAO view with dark contours along depth changes](vmd-2.1/ink.png) |

The prototype compared opaque depth with four neighbors one output pixel away and
darkened the nearer side of a depth jump. With ambient occlusion (AO) off, a separate
pass needed no normal texture. With AO on, the same test ran inside the
[deferred shader](../crates/molar_vis_core/src/render/shaders/ssao.wgsl).

| Workload at 480 × 360 with 2× supersampling per axis | Median paired change in completed frame time | GPU time for the added pass |
|---|---:|---:|
| VDW, AO off | +0.079 ms | 0.062 ms |
| Cartoon, AO off | +0.096 ms | 0.039 ms |
| VDW, AO on | +0.083 ms | No separate pass |

The standalone pass increased the median paired frame time in all four runs for
both styles. The combined AO result ranged from −0.051 to +0.197 ms. That test cannot resolve a
small difference reliably. Costs at larger viewports need separate measurements.

**Implementation choice.** Use a separate pass that reads only depth when no other effect
runs. Otherwise select a contour variant of the existing pass. Preserve the normal
allocation rules in [effect_targets](../crates/molar_vis_core/src/render.rs).
Use linear view depth and a threshold scaled to the projected pixel footprint
before supporting perspective and arbitrary zoom. The experiment used fixed
thresholds in orthographic depth. It can mark steep slopes and miss shallow edges.

Line art also needs a fill rule because multiplying the current color cannot turn
it white. The [transparent composite](../crates/molar_vis_core/src/render/shaders/oit_composite.wgsl)
has no unique surface depth. The [ray tracer](../crates/molar_vis_core/src/render/shaders/raytrace.wgsl)
uses the fourth accumulation channel for coverage. For traced outlines, test
a separate first-hit depth image once per view and apply contours at resolve.
Keep labels and selection overlays above the lines. Transparent contours, line art,
WebGL2 and traced outlines were outside the prototype.

## Emission and reflected light

VMD adds Glow and Neon and lets a material emit its own color or a chosen color.
The existing selection glow and luminous interaction paths provide visual cues.
They do not illuminate neighboring atoms. A flat, unlit preview is already possible
with the Outline material at zero contour strength.

| GI without emission | GI with one orange emitter |
|---|---|
| ![Nine gray spheres under the existing lighting](vmd-2.1/gi0.png) | ![The central sphere emits orange light onto adjacent spheres](vmd-2.1/gi1.png) |

The prototype added emitted radiance weighted by the current path throughput at
each hit in `shade_gi`. It reused all existing rays and used one fixed material tag
and emission color. At 48 samples per pixel the light reached adjacent spheres,
but the visible grain around the emitter matters for publication images.

On 2LAO, with every nineteenth sphere emissive, the median paired change was
−0.6% across four runs, ranging from −2.0% to +2.1%. The nine-sphere test ranged
from −0.8% to +11.8%. These results show that the extra arithmetic can be cheap
at a fixed sample count. They do not establish equal time to reach a given noise
level. Enabling GI solely for glow would add bounce rays and change the
[default sample target](../crates/molar_vis_core/src/camera.rs) from 12 to 48
when AO and shadows are off.

**Implementation choice.** Render a bright source in raster and direct ray tracing.
Add light transfer in GI, with independent control of emission strength. Preserve
the normal material path for scenes without emitters. For arbitrary emission colors,
test an indexed material table in the emission variant. The current
[packed material word](../crates/molar_vis_core/src/material.rs) already encodes
shading coefficients and special tags. Avoid adding RGB to every vertex. Reset
progressive accumulation on edits. Measure small, bright emitters at equal image
noise before adding explicit light sampling. Raster illumination of neighbors and
a blurred halo would require separate work.

### Is a direct shader port useful?

The [official download listing](https://www.ks.uiuc.edu/Development/Download/download.cgi?PackageName=VMD)
lists platform packages for this alpha without a separate source archive.
The installed VMD files predate the alpha. I could not verify the exact shader
implementations. The [main VMD license, clause 2](https://www.ks.uiuc.edu/Research/vmd/current/LICENSE.html)
includes a limited redistribution exception with size and attribution conditions.
Check the actual files and their terms before reusing code. Both prototypes use
original WGSL. The existing depth and GI paths make a direct port unnecessary
for these two effects.

## Large systems and platform changes

VMD reduces ribbon detail on very large systems. In molar_vis, halving spline
subdivisions from 12 to 6 while retaining 12 vertices around each ring gave the
following CPU times for rebuilding cached cartoon geometry.

| Input | 12 steps | 6 steps | Triangles at 12 and 6 steps |
|---|---:|---:|---:|
| 2LAO, all atom | 2.72 ms | 1.34 ms | 68,280 → 34,152 |
| 2LAO, Martini | 2.92 ms | 1.51 ms | 68,280 → 34,152 |
| Eight copies, 1,904 residues | 28.93 ms | 7.53 ms | 546,240 → 273,216 |

Use the reduced mesh for playback or distant views only. A camera orbit normally
reuses the existing mesh, so switching detail on every drag can add work. Restore
full detail when playback stops and before exports or tracing. Check arrowheads,
periodic dashes, cutouts, selection ownership and close-up curvature before shipping.
The large synthetic case uses parallel chain construction and has high timing variance.

- **Backends.** VMD adds a Metal display and Metal ray tracing, a Direct3D display
  and DXR, and extends OptiX. [wgpu](https://github.com/gfx-rs/wgpu) already supplies
  Metal and DX12 display backends. The viewer traverses its own bounding volume
  hierarchy in compute shaders. The pinned `wgpu-types` 29.0.4 declares
  `EXPERIMENTAL_RAY_QUERY` for native Vulkan only. Keep the portable tracer and
  address the [whole-scene upload on cache misses](RENDERING_AUDIT_RESULTS.md) first.
- **Surfaces and memory.** VMD reduces CPU QuickSurf memory and accelerates
  QuickSurf and several analyses on macOS. [QuickSurf](https://www.ks.uiuc.edu/Research/vmd/vmd-1.9.4/ug/node73.html)
  extracts a Gaussian density isosurface. The [current surface](../crates/molar_vis_core/src/geometry/surface.rs)
  approximates the solvent-excluded surface with a rolling probe. A Gaussian surface
  would be a distinct representation. MolAR already stores atom and bond columns
  without a persistent angle table, so VMD's angle-skipping switch has no direct equivalent.
- **Playback and previews.** VMD adds DCD streaming, a side view and timeline,
  and representation previews. The [current loader](../crates/molar_vis_core/src/data/traj_loader.rs)
  reads asynchronously while [playback](../crates/molar_vis_core/src/trajectory.rs)
  retains frames. A bounded cache could reduce memory but needs separate seek,
  smoothing and throughput tests. Reuse movie and capture code for on-demand
  previews. Avoid a second continuously rendered viewport.

## Measurement limits and acceptance tests

The isolated release builds used a Ryzen 7 PRO 6850U, four Rayon threads and the
integrated Radeon GPU with Vulkan, RADV and Mesa 26.2.8. The raster tests used
early depth testing, opaque geometry, orthographic projection and no shadows.
Each of four short processes timed eight blocks per comparison after warmup.
Each block used the same view in ABBA or BAAB order and waited for GPU completion.
The table gives the median of the four within-run median paired differences.
Separate GPU timestamps isolate the added pass. Timings exclude loading, uploads,
readback and PNG encoding. Identical VDW controls gave within-run median
differences from −1.21 to +0.09 ms. The GPU timestamps confirm the separate pass
has a cost, but these short runs cannot establish small whole-frame differences.
The carbon and radius tests establish feasibility only. In the B-factor test a
linear scale from 0.75 to 1.25 reduced the sum of squared radii by 18%, making
a speed comparison misleading.

The GI tests timed complete 48-sample traces at 160 × 120 for nine spheres and
96 × 72 for 2LAO, with eight and four measured blocks per process respectively.
The CPU tests used three runs of 31 alternating pairs per input, excluding
secondary structure assignment and GPU upload. The tests checked index bounds,
finite vertex positions and normals, and trace-atom counts. No test establishes
image equivalence to VMD.

Before enabling any change by default, compare the unmodified build and the
disabled feature for identical pixels, idle redraws, allocations and upload bytes.
Compare median and p95 completed frame times during camera movement and trajectory
playback, including large systems. Test both projections, transparency, native and
browser rendering, and full-resolution export. For optional effects, report the
enabled cost separately and measure time to equivalent image quality.
