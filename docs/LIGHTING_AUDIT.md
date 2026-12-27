# Lighting and shadow audit

## Implementation and review

All views use one lighting model. The two 2LAO
reviews established the default main light direction (0.62, 0.82, 1), intensity 1
and fill intensity 0.24. They also confirmed the appearance of orange Glow
and Emission on a selection of eight residues. **Settings → View → Lighting**
controls the main light, fill, shadows and indirect light. See the [renderer
architecture](ARCHITECTURE.md) for the current paths. The original audit and
plan below describe the starting point.

### What changed

- A single camera-relative main light drives direct diffuse light, highlights,
  shadow projection and bounced diffuse light. Fill stays visible behind a
  blocker. AO attenuates ambient light and, above strength 1, diffuse light
  at contacts. The RT slider now refines the indirect
  term while preserving the direct light and backdrop.
- Emitting owners retain separate source lists even when they occupy the same
  position. Glow, Emission and Silhouette have independent color overrides.
  Glow and Silhouette remain display effects. An emission-only scene
  no longer draws a second geometry mask. Glowing, emitting and translucent
  receivers can receive light. An owner excludes its own direct contribution.
- The shadow map allocates on first use and includes displayed periodic copies.
  Changing fill or fog preserves a valid map. Python and JavaScript expose
  the key, intensity, fill and indirect fraction through `lighting`.

### Contact shading and labels

In the 400 × 300 software raster tests on 2LAO, AO at strength 0.5
and radius 0.4 nm darkened thin ribbons by at most 2 levels per 8-bit channel.
The revised screen-space response raises that maximum to 7. The 99th percentile
rose from 2 to 5 on Cartoon and from 4 to 9 on opaque VDW spheres.
One checkbox controls AO across the scene, including Molecular Nodes.
The `scene_ao_controls_contact_shading_across_materials` test fixes geometry
and shadows for each comparison. It also checks that disabling AO and setting
its strength to zero produce identical images.

The strength slider now reaches 5. Above 1, the renderer also reduces diffuse
light from the main and fill lights using the same occlusion samples. For
each fully opaque pixel, the comparison measures the largest drop among the
three 8-bit color channels relative to AO off. At the 95th percentile, raising
strength from 1 to 5 increased the drop from 7 to 35 levels on Cartoon, from
15 to 69 on opaque VDW spheres and from 51 to 87 on Molecular Nodes spheres.
The measurements used a 0.4 nm radius, shadow strength 1 and softness 0.1.
The ratio depends on the balance of ambient and diffuse light.

The automatic label mask now reads mesh opacity directly. The regular mesh
shader can defer writing color until the lighting pass. The mask previously
interpreted that unwritten alpha as empty space, which hid the label when
shadows or AO were active. The `whole_cartoon_label_survives_deferred_lighting`
test covers the viewport mask and exported label with each effect.

### Evidence and limits

The comparisons use the same poses and representations. The first rendering
trial used the classic near-front key. It made lower pockets too bright. The
approved, more oblique key restored their contrast while retaining detail on
the shadowed face. The final raster set includes seven molecular views and
five close-ups that separate emission from the halo. A 512² ribbon close-up
showed 29,903 pixels with a red-channel increase above 8 outside the isolated
halo on software Vulkan. The hardware result was 29,906.

| Check | Observation |
|---|---|
| Blocked key, diffuse carbon, raster | The centre red value was 26 with ambient alone, 46 with fill, 46 with the blocked key, 141 without the blocker and 135 with the key moved to the opposite side. |
| Red source, shadows disabled, 128² hardware test | The average centre red increase was 43.4 in raster and 43.3 in RT. A glowing receiver gained 42.1 and 42.0. An emitting receiver gained 43.4 and 43.3. Velvet at full GI gained 28.3 in both. |
| Isolated full-GI AO optimization | All 420 reference PNGs were byte-identical across this change alone. The 128 × 96, four-sample AO-on median fell from 4.18 to 2.50 ms. This comparison predates the new lighting model. |

The full hardware transparency run was stopped when it saturated the desktop
GPU. Software Vulkan passed the final raster comparisons, key isolation and map
cache tests. The final software RT rerun did not complete. The hardware receiver
measurements above precede the final change to exclude schematic geometry
from secondary hits. There is no measured end-to-end speedup for the new model.

The visible-surface record costs 16 bytes per supersample, up from 8. The
additional cost at 1920 × 1080 with 2× supersampling on each axis is 63.3 MiB.
Rasterization tests the strongest local source against screen depth. It can miss
hidden blockers, and forward transparent receivers have no direct shadow test.
RT estimates local visibility with one power-weighted ray per hit. Different
source colours can require more samples. The uniform allows 256 emitting
owners. Larger scenes use the strongest 256 and log a warning. A larger table,
tile culling, adaptive shadow filtering, lower-resolution AO and separate
light-only RT uploads remain follow-up work.

## Original audit

26 December 2026 · Working tree based on `e50d614` · Design proposal

**Pressing R should improve the estimate of the light in the viewport.** Today the
two renderers already share much of their material code. The inconsistencies come
from which lights they evaluate, which terms they darken and when they add light
from representations. Increasing global illumination (GI) can even remove light
from a surface.

I recommend **one scene lighting model, with rasterization and ray tracing (RT)
providing different estimates of visibility**. Keep the existing analytic geometry,
depth map, acceleration tree and progressive tracer. Give each light a direction or
position, power and visibility. Evaluate the same material response at each hit.
Keep Glow and Silhouette as image effects. Use GI to refine indirect light while
preserving direct lighting.

| Priority | Finding | First change to test |
|---|---|---|
| Correct light transfer | Enabling Glow on the receiver eliminated its response to a neighbouring source. | Give sources an owner and shade each receiving surface before transparency compositing. |
| Consistent shadows | The classic shading direction and shadow axis differ by 37.2°. | Use one key direction and attenuate only that light's contribution. |
| Faster tracing | At full GI, AO raised the median from 2.43 to 4.18 ms with zero changed pixels in a small test. | Skip the discarded AO calculation at that endpoint. |

The [measurements](#measured-costs) cover the current renderer. The
[lighting model](#proposed-lighting-model) and [implementation sequence](#implementation-order-and-acceptance)
are proposals. The renderer's behaviour has not changed.

## What changes in an image today?

### A receiver can lose all light from a neighbouring representation

The [receiver test][audit] measures the change in mean red channel value on the
central 8 × 8 pixels of a carbon sphere when a second representation's red
Emission goes from 0 to 8. The images are 128 × 128, with an orthographic camera,
a transparent background, one raster sample per pixel and 128 RT samples per
pixel. Depth cueing, ambient occlusion (AO) and Cast shadows are off. Each row
holds the receiver settings fixed while the source changes.

| Receiver and light path | Raster change, 0–255 | RT change, 0–255 |
|---|---:|---:|
| Diffuse, clear path | +43.31 | +43.31 |
| Diffuse, opaque atom between source and receiver | +43.31 | 0.00 |
| Diffuse, clear path, receiver Glow 0.05 | 0.00 | 0.00 |
| Diffuse, clear path, receiver emits blue light at 1 | 0.00 | 0.00 |
| Velvet, clear path, GI 0 | +28.34 | +28.34 |
| Velvet, clear path, GI 1 | +28.34 | 0.00 |

The blocker shows a documented difference in visibility. Raster ignores it for
local lights. RT checks it even with Cast shadows off. The next two rows expose a
separate defect. The surface mask uses the same word for a glow source and
reflected light. Both renderers exclude **every** glowing or emitting receiver
from this direct estimate to prevent self-illumination. The source clusters
carry no ID that identifies the emitting representation.
On Velvet the tracer reduces the direct estimate by
`1 − GI` but never invokes the GI replacement. See [lit_mask][lit],
[draws][fx], [cs_surface_mask and shade_surface][rt] and [trace_begin][tracer].

This is independent of whether the source is visible to the camera. In the
[existing hidden-source test][tests], light reached 5,704 raster pixels and
5,558 traced pixels on adjacent atoms while the foreground atom hid the source.
Preserve that behaviour.

### The highlight, shadow and indirect light can imply different directions

There is no general list of user-positioned external lights. The directions
below are hard-coded, normalized in the shaders or on upload and relative to
the camera. Angles compare each primary lighting direction with the shadow axis.

| Where | Direction toward the light | Other illumination |
|---|---|---|
| Classic material | (0.30, 0.40, 1), **37.2°** from shadow axis | Spheres and cylinders use fill (−0.2, −0.3, 0.6) at 0.35. Meshes use (−0.5, −0.3, 0.6) at 0.6 with a squared falloff. |
| Molecular Nodes | (−0.45, 0.65, 1), **54.0°** from shadow axis | A second GGX light uses (0.7, −0.2, 0.9). Contact AO defaults to 0.16 nm and strength 0.35 when global AO is off. |
| Velvet | (0.30, 0.40, 1) | Wrapped fill uses (−0.6, 0.2, 0.7). The shader adds a view-dependent sheen and skips deferred AO and shadows. |
| Raster shadow map, RT key shadows and GI diffuse key | (0.45, 0.78, 0.45) | GI uses a uniform grey sky of 0.38, independent of the visible background. |

The separation of the headlight and shadow direction was deliberate. It made
shadows easier to see. However, the current shadow pass modulates contributions
from lights that the blocker does not obstruct. The [classic shader][lit] also
applies the specular coefficient twice, giving a peak of `specular² / 0.3`.
The [picker][picker] applies it once, uses a separate preview direction and
omits the classic fill. [Material presets][material] have CPU copies of the
Velvet and Molecular Nodes equations.

## Where the paths diverge

### Direct lighting, occlusion and compositing

1. **Opaque shading.** [Sphere][sphere], [cylinder][cylinder] and [mesh][mesh]
   fragments and RT's `shade_tier1` use the [same WGSL][lit] for the material,
   internal outline and depth cue. Classic diffuse, specular, fill and ambient
   become one RGB value. The renderer fogs and clamps opaque RGB before applying
   visibility. A key shadow can therefore darken ambient, fill and the fog
   colour. AO also suppresses direct highlights.
2. **Raster visibility.** The [renderer][render] draws an orthographic depth map
   when a nonzero shadow needs a refresh. The [deferred shader][ssao] uses
   smooth normals, up to 128 depth reads for screen-space AO and 128 filtered
   shadow comparisons per eligible render pixel. Its [multiply blend][blend]
   applies both factors to the opaque target. A transparent background uses a
   separate coverage fade. The UI clamps softness to at least 0.1, so ordinary
   enabled shadows always use the long filter. At 2× supersampling per axis,
   both effects together can issue 1,024 sample operations per covered output
   pixel before downsampling.
3. **Traced visibility.** [RT][rt] uses four cosine-weighted rays for AO and up
   to four shadow rays per eligible primary sample. AO uses the same radius in
   nm but a binary distance cutoff. Raster fades the outer 30% of its radius.
   Off-screen blockers darkened the [AO test][tests] by 41.17 channel levels in
   RT and 0.00 in raster. This is a useful quality difference.
4. **Softness.** Raster uses a fixed footprint of `50 × softness` map texels
   with a receiver-plane correction. At the default 0.4 this is 20 texels.
   Doubling map resolution halves its world-space width at fixed bounds. RT
   samples a direction disk with slope radius `0.45 × softness`, so its penumbra
   grows with blocker distance. RT normalizes its basis vectors but still clips
   receivers and limits ray length using the shadow camera. Raster bias is
   0.0025 of light depth. RT uses 0.0002 nm with a precision guard and larger
   mesh clearance. Local rays have separate 0.001/0.002 nm offsets.
5. **Transparency and local light.** Weighted order-independent transparency
   (OIT) composites shaded layers over the opaque result. [Raster][fx] then
   redraws the scene into a nearest-surface mask. RT traces one unjittered
   centre ray per pixel once and [composites the mask][overlay] after each new
   resolve. Only the nearest eligible surface can receive this direct addition.
   A translucent foreground can hide the contribution to an opaque object
   behind it. More RT samples cannot refine a centre-ray edge or a local shadow.
6. **Emission.** [Area-weighted samples][emit] represent spheres, bond halves,
   triangles and fixed-scale lines and points. The CPU coarsens a grid to at
   most 64 cells per geometry and again across the scene, including displayed
   periodic copies. The shared incident-light estimate uses softened inverse
   square attenuation and a smooth cutoff at `max(1.4 nm, 6 × radius)`.
   Raster evaluates both sides of cartoon vertices and interpolates the result.
   Other lit receivers generally loop over sources per fragment. RT drops weak
   contributions below 0.0005 per channel and tests a segment ending short of
   each proxy centre. The diffuse response uses an exponential brightening
   curve and an 8-bit RGB mask. The source's ordinary shading stays intact.
   A merged cell can move light through a wall or increase its effective
   radius even when total power is conserved.
7. **Global illumination.** Above 0.001, [shade_gi][rt] traces up to three
   diffuse bounces, includes another primary key evaluation, collects emission
   from actual secondary hits and applies ACES per sample. It uses base colour
   alone for bounce throughput. On participating materials the slider mixes
   two complete fogged images. At full GI the normal highlights, fill, contact
   AO and classic edge darkening disappear. GI can also hit translucent surfaces
   through `closest_hit`, while AO and shadow rays test opacity ≥ 0.999.
   The bounce path can scatter from a layer even at zero opacity.
   Secondary normals in perspective are oriented toward the camera even on
   bounce paths. These differences affect colour, noise and the shape of shadows.

### Geometry and state

| Issue | Current consequence |
|---|---|
| Periodic images | [Raster casters][render] use central geometry even when `self_img` is false. [RT geometry][tracer] and emitters use the displayed offsets. A hidden copy can cast a raster shadow and a visible replica can fail to cast one. |
| Closed and open surfaces | Both paths distinguish closed meshes from open imported surfaces. Raster uses exit faces for closed meshes. RT skips the originating triangle and uses smooth normals for exit classification. The RT `closed` flag is set from triangles only. Analytic primitives rely on intersection tests for self-occlusion. |
| Lines, points and boxes | [Lines][line] and [points][point] output flat colour and a synthetic normal. They can receive deferred darkening but do not enter the raster shadow map. Traced capsules and spheres can block rays. Even a box can affect lighting. |
| Unlit styles | Flat Outline skips normal lighting. Its edited contour strength occupies the coefficient used as diffuse by the emission mask. A custom outline can therefore receive local light. Glowing interaction paths, selection highlights and representation Glow each have separate display code. |
| Settings and outputs | [Camera][cam] stores AO, shadows and GI. [View defaults][settings] and [sessions][session] persist them. [Visuals][visuals] stores Glow, Emission and tint in the material. Direct light uses the source swatch while secondary hits decode RGB555. Normalized palette bytes enter the lighting arithmetic directly. Output conversion depends on target format. |
| Capabilities | Native [image export][export] uses RT when available. Browser image export uses raster. The [viewport][viewport] can trace on devices with compute and the required storage support. [Movies][movie] and [scripted capture][script] can select either path. WebGL2 lacks the deferred, mask, OIT and RT paths. It uses ordinary alpha blending. |

## Measured costs

I ran small offscreen tests on AMD Radeon Graphics (RADV REMBRANDT, Vulkan,
Mesa 26.2.8) using the locked Cargo test profile and early depth testing.
The tables give the median of three process medians and the median of their
95th percentiles. Each process discarded four warmup iterations and timed 20
completed frames per case, including submission and the wait for GPU completion.
The tests used [2LAO][pdb], opaque VDW, orthographic projection and no fog.
These are current costs on one adapter. They do not predict the speed of a
replacement renderer.

### Raster, 320 × 240, 2× supersampling per axis, 2048² map

The [test][audit] rotates the camera, varies the order of the four lighting
configurations and forces a fresh map followed by an identical view. It checks
the actual number of shadow draws.

| Effects | Median, ms | p95, ms |
|---|---:|---:|
| Off | 0.987 | 1.730 |
| AO | 2.138 | 2.937 |
| Shadows, fresh map | 3.744 | 5.098 |
| Shadows, reused map | 2.176 | 2.700 |
| AO and shadows, fresh map | 4.327 | 5.019 |
| AO and shadows, reused map | 3.079 | 4.130 |

Keep the cache. With both effects active, reuse reduced the median by about
1.25 ms. The repeated frame still took about three times the plain frame.
Filtering and its associated buffers deserve a separate benchmark.

The [cartoon and ball-and-stick close-up][examples] uses 512 × 512 pixels,
2× supersampling per axis, no AO or shadows and 21 measured frames per mode.
Across three runs the medians were 1.185 ms plain, 1.931 ms with Glow,
1.959 ms with Emission and 2.083 ms with both. Emission lit 30,721 cartoon
pixels beyond the halo. Glow and Emission share the mask pass, so their costs
are not additive.

### RT, 128 × 96, four samples per pixel, shadows off

The [paired test][audit] keeps AO enabled and alternates strength 0 and 0.5.
This holds the tile budget fixed. Timing includes tracing and resolve, with
geometry preparation and pixel comparison outside the interval.

| GI | AO 0, median / p95 in ms | AO 0.5, median / p95 in ms | Changed RGBA pixels out of 12,288 |
|---|---:|---:|---:|
| 0 | 0.845 / 1.059 | 2.538 / 3.550 | 2,970 |
| 0.5 | 2.328 / 3.622 | 4.040 / 4.679 | 2,966 |
| 1 | 2.434 / 3.015 | 4.180 / 4.936 | **0** |

**The first experiment should skip AO at exactly full GI.** The extra 1.746 ms
produced identical output in all three runs. Start by setting the effective
RT AO strength to zero and the shader's enabled flag to true at GI 1, after
planning the tiles. This also suppresses the Molecular Nodes fallback. Preserve
the user's settings, the bias used for secondary rays, the shadow settings and
the random sequence. Check all materials and mixed GI before
changing scheduling. A previous [full-GI shader shortcut][prior] showed possible
regressions in mixed GI. This narrower experiment can use the existing zero-strength
guard without a new shader branch.

### Other costs visible in the code

- [ShadowKey][render] compares the entire light camera, including unrelated
  cue, viewport and selection-colour fields. The renderer allocates the map
  even with shadows off. A 2048² depth map occupies 16 MiB, and 4096² uses 64 MiB.
- The [raster mask][fx] adds 8 bytes of mask and 4 bytes of depth per render
  pixel, about 95 MiB at 1920 × 1080 with 2× supersampling per axis. The
  separate draw can repeat expensive sphere and bond intersections. The RT
  mask needs 8 bytes per output pixel. Emission alone still schedules it at GI 1
  even though the direct fraction is zero.
- [RT preparation][tracer] includes packed effect and outline words in the
  geometry key. A tint edit can trigger collection, tree refitting and upload.
  Conversely, edits to 8-bit tints that quantize to the same RGB555 word can
  reuse stale full-precision direct light. Raster caches per-geometry samples
  but merges and uploads them again on active frames.
- The [sample target][cam] is 12 samples per pixel with both AO and shadows off,
  32 with either on, 64 with both on and 48 with any positive GI. Tiny positive
  GI selects 48 even below the shader threshold.
  The [tile planner][tracer] estimates work from the switches. It misses
  intrinsic AO and the separate local-light sweep, and can overcount the
  work at each GI bounce. A 256² mask tile with 64 contributing sources has
  an upper bound of 4.26 million primary and visibility queries against a
  nominal two-million traversal budget. Actual work depends on coverage,
  attenuation and early exits.

## Proposed lighting model

### One definition of a light and a material

Build a `LightingFrame` once from the view, displayed scene instances and
device capabilities. Store world positions and distances in nm. Transform the
camera-relative rig once per view. Give raster and RT matching data, with an
eye-space copy for raster if useful. Keep three kinds of illumination.

| Source | Definition and controls | Visibility |
|---|---|---|
| Key | One directional light. Start with the classic direction (0.30, 0.40, 1) to retain the dominant highlight. Use the same axis for diffuse, specular, shadow projection and bounce lighting. | A map or rays estimate visibility to this light. Softness defines its angular size. |
| Fill and environment | One broad camera-relative fill and an ambient sky independent of the backdrop. Give the rig one fill level. Use the material's ambient coefficient for its response to the sky. | Fill is deliberately unshadowed for readability. AO estimates ambient visibility. GI can replace that estimate. |
| Representation sources | Reuse area-weighted patches with position, radius, range, RGB power and an owner ID. Emission controls outgoing power. Glow controls the visible core and halo independently. | Test the receiver-to-source segment. Exclude only the emitting owner from its own direct contribution. Other emitters and glowing surfaces can receive light. |

Define an owner as one representation, shared by its displayed copies, to
preserve its own shading. Keep instance IDs separate for intersections and
caster placement. Cluster within an owner, allocate one proxy per active owner
before distributing the remainder by power and extent, and preserve summed
power. Use 64 as the fast-path capacity. For more owners use additional batches
or a storage table on capable devices. Never merge unrelated owners just to fit
a uniform. Track spatial spread separately from emitting area. For visibility,
retain a representative point on the source surface and stop the segment just
short of it. Subtracting the radius of a merged cluster can skip nearby blockers.

The shared shader takes a surface, view direction and a light sample. It
returns the diffuse and specular response for that direction. Retain the
classic, GGX and Velvet responses. Let presets select roughness, wrap, sheen
and contact contrast. Move light directions out of material code. Calibrate
classic highlights against the existing presets before making the specular
control linear. Use the same rig and response curves in picker previews.

### Composition at each surface

For a lit surface, let `g` be the effective GI fraction, `S` the global shadow
strength, `V` the visible fraction of a light and `R` the material response
including incident power. Set `g = 0` in raster previews and `S = 0` when
Cast shadows is off. Set `AO_visibility = 1` when AO is off.

```text
visibility(V) = 1 − S × (1 − V)
direct        = R(key) × visibility(Vkey) + R(fill)
              + sum over other owners [R(local) × visibility(Vlocal)]
ambient       = material_ambient × sky × base_colour
indirect      = (1 − g) × ambient × AO_visibility
              + g × (ambient × traced_sky_visibility + bounced_diffuse)
surface       = direct + indirect
```

- **Every shadow belongs to its source.** A blocked key removes only its own
  diffuse and specular terms. Fill, other emitters and the background survive.
  The proposed master switch controls both key and local direct shadows.
  This changes the present RT behaviour when shadows are off. Indirect rays
  still intersect the scene.
- **GI changes only the indirect term.** With cosine-weighted rays, carry the
  diffuse reflectance including the diffuse coefficient. Orient secondary
  surfaces against the incoming ray. At a secondary surface evaluate diffuse
  light from the same rig and local proxies, then continue or terminate.
  A first miss contributes sky visibility, and later misses contribute bounced
  sky light. At mixed GI, reuse the first diffuse ray for AO by testing its
  hit distance against the AO radius. Check noise at equal render time.
  Count each light path once. With explicit proxy sampling, do not
  add a second emission term when a bounce happens to hit the source geometry.
  A later exact area-light mode would need matched sampling probabilities.
- **Materials have explicit participation rules.** Keep Velvet's soft direct
  response at every GI level. Give flat contours, schematic lines, points,
  box edges and glowing paths an unlit display policy. Exclude schematic
  geometry from blocker and bounce queries. Let a line or point representation
  explicitly emit as today. Keep opaque molecular shapes, including illustrative
  ones, eligible to cast. Let transparent layers receive direct light before
  OIT weighting, without casting opaque shadows or blocking ambient or bounce
  rays. Use the same opacity test and closed/open classification on both paths.
- **Output processing follows lighting.** Work in a defined linear colour
  space with explicit palette and tint decoding. Accumulate unclipped radiance
  and coverage. Apply material contours and depth cue consistently, preserve
  the existing transparent-background fade, and composite premultiplied layers.
  Apply one output transform to resolved foreground colour, keeping backdrop
  colours and alpha independent. Start with the current direct-view transfer,
  with a common optional highlight roll-off. Apply Glow, Silhouette, selection
  and labels as display operations. Test sRGB and linear targets separately.

### How to implement it within the existing renderers

Use `render/lighting.rs` for the CPU lighting frame, visibility settings and
sampling budget. Split [lighting.wgsl][lit] into common material and light
functions, visibility helpers for each backend, and display effects. Reuse
the existing shader assembly. Keep per-frame light state separate from camera
depth ranges, material bit fields and overlay masks.

**Rasterization**

1. Keep the current forward path when only the rig is required. When deferred
   effects are active, prototype an opaque geometry pass that writes depth,
   smooth normal and material policy, plus packed base colour and a draw ID
   in `Rg32Uint`. The draw ID indexes material and owner data. Reconstruct the
   position from depth and shade the visible surface once in the existing
   fullscreen pass. This replaces the multiply blend. Reuse these data to
   generate opaque glow and silhouette masks. Keep a forward OIT pass for
   translucent layers and a nearest-visible overlay mask where necessary.
   An emission-only scene should need no second geometry pass.
2. Measure the bandwidth trade-off. An extra 8-byte attachment costs 63.3 MiB
   at 1080p with 2× supersampling per axis. Avoid it for simple scenes.
   Benchmark direct forward evaluation for a few emitters, especially the
   current interpolated cartoon path. Keep both paths on the same light
   equation. Allocate shadow textures only on demand.
3. Fit the key map to the bounds of displayed caster and receiver instances.
   Use the same periodic offsets for drawing, illumination and shadows.
   Key the cache by the light transform, resolution, caster geometry, opacity
   classification and instance transforms. Keep the safe redraw on unknown
   revisions. Preserve the smooth-normal exit rule and receiver-plane bias.
   Estimate penumbra width in nm from blocker separation times the tangent of
   the source half-angle, then convert to texels. Compare a short blocker
   search and adaptive filter against the existing 128-tap reference.
4. Cull local sources conservatively by their finite influence spheres.
   Start with two 32-bit masks per 16 × 16 screen tile for 64 sources.
   Retain a simple loop for small lists. For local shadows, test short
   screen-space segments to the strongest contributors within a measured
   budget. Treat missing depth as unknown and fall back to unoccluded light.
   This preview can leak light through hidden surfaces. Use the existing RT
   acceleration tree for reliable visibility in final images.
5. Test lower-resolution AO with depth- and normal-aware reconstruction
   independently of shadow changes. Start at output resolution when SSAA is
   on. Keep full resolution at thin edges and a full-quality reference.
   A sparse fixed disk alone can imprint ribbon silhouettes.

**Ray tracing**

- Use the existing BVH (bounding volume hierarchy) for visibility. Trace a
  distant key ray to the scene bounds and a local ray to a sampled source
  position. Remove dependence on the raster frustum. Centralize ray offsets
  and primitive exclusion while retaining the smooth-mesh safeguards.
- Evaluate local light inside the actual shaded hit, including transparent
  layers. Remove light transfer from the centre-ray mask. For one or two
  important sources, evaluate them directly. For many, sample the remaining
  contributions in proportion to estimated power at the hit and divide by
  selection probability. Use the pixel and global sample index for repeatable
  sampling across tiles. Compare against exhaustive summation and the current
  once-per-image estimate. Tracing every proxy at every sample could cost
  much more than today's mask.
- Separate geometry, source data, overlay data and accumulation invalidation.
  A tint change updates light data and resets radiance accumulation. An
  outline-only edit should only refresh the overlay. Changes in coordinates,
  displayed images or view-dependent line widths still invalidate geometry.
  Keep a separate job for masks when needed. Budget that job and primary,
  visibility and bounce rays explicitly. Measure both the worst dispatch and
  time to a clean image. Previous [scheduling tests][prior] improved one at
  the expense of the other.

**Controls and portability**

Keep one [Lighting panel][panel] with key direction and intensity, fill level,
ambient occlusion, Cast shadows and softness. Rename the RT slider
**Indirect light**. Use one AO checkbox with a shared strength and radius
in nm. Keep Emission and Glow on each
representation, with their current shared palette picker. Treat shadow
resolution and sample counts as quality settings. Use
the same settings for interactive views, movie frames and captures, including
the [Python][py] and [JavaScript][js] entry points.

Select features from actual device capabilities. On WebGL2 keep forward rig
shading and plain transparency. Use a short uniform light list only if the
adapter supports it. Clearly identify unavailable shadows, AO, GI and overlays.
Store the rig parameters in the camera and apply the same lighting model to every view.

## Implementation order and acceptance

| Step | Change | Evidence required before adopting it |
|---|---|---|
| 1 | Isolate the full-GI AO guard. Add timings for the separate raster mask, blur, RT mask and main trace. | Preserve reference RGBA for all materials, both projections and GI 0, 0.5, 0.99999 and 1. Check median and p95 on mixed GI controls. |
| 2 | Introduce the shared frame, ownership, common direct evaluator and independent cache keys. | Rotate the key around a sphere and blocker. Highlight and shadow must track the same light. A blocked key must leave a fill-only patch and fully fogged colour unchanged. |
| 3 | Move local lighting into surface shading and switch GI to indirect-only refinement. | Repeat the receiver test. Glowing and emitting receivers must respond to another source, Velvet must keep direct light, and a lone emitter must preserve its own shading. Test two translucent layers, periodic-only images, zero opacity, boxes and bright edge pixels. |
| 4 | Benchmark the optional buffer, tile culling, filtered shadows, AO resolution and RT sampling separately. | Compare with full-resolution and exhaustive references at matched time and matched noise. Check ribbon edges, pocket contacts, small bright sources, transparent PNGs, motion and camera cuts. Keep the lowest-cost variant meeting the quality checks. |

For a performance-only change, require repeatable improvement in its target
case, no repeatable regression in plain views, and pixel parity. For intentional
appearance changes compare the individual lighting terms and approved reference
images. Include a large surface, cartoon, VDW, bonds, imported mesh and a scene
with many periodic copies. Measure early and late depth testing, native and
browser backends, peak GPU memory, first usable RT image and convergence.
Keep the existing [regression tests][tests] and the prior audit's rejected
experiments as controls.

## Reproducing the measurements

Run these commands from the workspace root on a physical GPU supporting early
depth testing. Run each ignored test in a separate process with idle time
between runs. Omit the environment variable to check the late-depth path.

```bash
cargo test --locked --offline -p molar_vis_core --lib
export MOLAR_VIS_TEST_EARLY_Z=1
cargo test --locked --offline -p molar_vis_core --lib lighting_audit::receiver_response -- --ignored --nocapture
cargo test --locked --offline -p molar_vis_core --lib lighting_audit::raster_frame_costs -- --ignored --nocapture
cargo test --locked --offline -p molar_vis_core --lib lighting_audit::traced_ao_costs -- --ignored --nocapture
cargo test --locked --offline -p molar_vis_core --lib emission_lights_cartoon_beyond_the_halo -- --ignored --nocapture
```

The [diagnostic tests][audit] report the observed differences without requiring
future implementations to retain the defects. The timing comparisons concern
one integrated GPU and small scenes. Browser performance, high-resolution export
and trajectory playback remain unmeasured in this audit.

[audit]: ../crates/molar_vis_core/src/render/appearance_tests/lighting_audit.rs
[lit]: ../crates/molar_vis_core/src/render/shaders/lighting.wgsl
[fx]: ../crates/molar_vis_core/src/render/surface_effects.rs
[rt]: ../crates/molar_vis_core/src/render/shaders/raytrace.wgsl
[tracer]: ../crates/molar_vis_core/src/render/raytrace.rs
[tests]: ../crates/molar_vis_core/src/render/appearance_tests.rs
[picker]: ../crates/molar_vis_core/src/app/pickers.rs
[material]: ../crates/molar_vis_core/src/material.rs
[render]: ../crates/molar_vis_core/src/render.rs
[sphere]: ../crates/molar_vis_core/src/render/shaders/sphere.wgsl
[cylinder]: ../crates/molar_vis_core/src/render/shaders/cylinder.wgsl
[mesh]: ../crates/molar_vis_core/src/render/shaders/mesh.wgsl
[ssao]: ../crates/molar_vis_core/src/render/shaders/ssao.wgsl
[blend]: ../crates/molar_vis_core/src/render/ssao.rs
[overlay]: ../crates/molar_vis_core/src/render/shaders/surface_effects.wgsl
[emit]: ../crates/molar_vis_core/src/render/emitters.rs
[point]: ../crates/molar_vis_core/src/render/shaders/point.wgsl
[line]: ../crates/molar_vis_core/src/render/shaders/line.wgsl
[cam]: ../crates/molar_vis_core/src/camera.rs
[settings]: ../crates/molar_vis_core/src/settings.rs
[session]: ../crates/molar_vis_core/src/session.rs
[visuals]: ../crates/molar_vis_core/src/app/rep_panel.rs
[export]: ../crates/molar_vis_core/src/app/export.rs
[viewport]: ../crates/molar_vis_core/src/app/viewport.rs
[panel]: ../crates/molar_vis_core/src/app/settings_dialog.rs
[movie]: ../crates/molar_vis_core/src/app/movie.rs
[script]: ../crates/molar_vis_core/src/app.rs
[py]: ../crates/molar_vis_py/src/lib.rs
[js]: ../crates/molar_vis_js/src/lib.rs
[pdb]: ../tests/2lao.pdb
[prior]: RENDERING_AUDIT_RESULTS.md
[examples]: VMD_2_1_RENDERING_AUDIT.md
