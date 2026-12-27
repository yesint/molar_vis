// Sphere impostor. Each instance is one atom. A camera-facing billboard quad is
// generated in view space from the vertex index; the fragment shader ray-casts
// the analytic sphere and writes true depth so impostors occlude each other (and
// later the cartoon mesh) correctly. All work is done in view (eye) space.

struct Camera {
    view: mat4x4<f32>,
    proj: mat4x4<f32>,
    params: vec4<f32>, // params.x: 1.0 = perspective, 0.0 = orthographic
    cue: vec4<f32>,    // depth cue: near, far, strength, mode
    fog_color: vec4<f32>,
    depth_range: vec4<f32>, // OIT: eye-space [front, back, _, _]
    // Selection-glow color (rgb), chosen on the CPU from the viewport background so the
    // glow and the cues egui draws over the scene are one decision. See `theme::glow_color`.
    glow_color: vec4<f32>,
    path_animation: vec4<f32>,
    lighting: LightingFrame,
};

@group(0) @binding(0) var<uniform> camera: Camera;

// ENVELOPE

// Depth cueing (VMD cuemode): fade toward the background as eye-space distance
// grows. cue = [near, far, strength, mode]; mode 0 = linear, 1 = exp, 2 = exp2.
// All curves are normalized to reach full fog at the far plane, scaled by strength.
fn apply_fog(color: vec3<f32>, eye_z: f32) -> vec3<f32> {
    return depth_cue(color, -eye_z, camera.cue, camera.fog_color);
}

fn fog_alpha(eye_z: f32) -> f32 {
    return depth_cue_alpha(-eye_z, camera.cue, camera.fog_color);
}

struct Instance {
    @location(0) center: vec3<f32>,
    @location(1) radius: f32,
    @location(2) color: u32,
    @location(3) mat: u32,
    @location(4) pick: vec2<u32>, // pick id (x = mol+1, y = rep<<21 | atom); 0 = unused
};

struct VsOut {
    @location(6) @interpolate(flat) instance: u32,
    @builtin(position) clip: vec4<f32>,
    @location(0) view_pos: vec3<f32>,    // this fragment's point on the billboard, view space
    @location(1) view_center: vec3<f32>, // sphere center, view space
    @location(2) radius: f32,
    @location(3) color: vec4<f32>, // rgb + opacity (alpha)
    @location(4) @interpolate(flat) mat: u32, // packed material lighting
    @location(5) @interpolate(flat) pick: vec2<u32>, // pick id (id-buffer pass only)
};

fn unpack_color(c: u32) -> vec4<f32> {
    let r = f32((c >> 0u) & 0xffu) / 255.0;
    let g = f32((c >> 8u) & 0xffu) / 255.0;
    let b = f32((c >> 16u) & 0xffu) / 255.0;
    let a = f32((c >> 24u) & 0xffu) / 255.0;
    return vec4<f32>(r, g, b, a);
}

// Unpack the per-element material lighting coefficients (ambient, diffuse,
// specular, shininess), each a u8 packed as ambient|diffuse<<8|specular<<16|
// shininess<<24.
fn unpack_mat(m: u32) -> vec4<f32> {
    return unpack_material(m);
}

// Weighted-blended OIT weight: bias the per-fragment contribution strongly toward
// the camera so the nearest transparent layers dominate the blend (otherwise a
// deep stack of equal-weight layers averages to a washed-out mush). Uses *linear*
// eye-space depth normalized across the molecule's own front→back extent, because
// the molecule occupies a razor-thin, non-linear slice of window depth. `eye_z` is
// the (negative) eye-space z; `a` the fragment opacity.
fn oit_weight(eye_z: f32, a: f32) -> f32 {
    return transparency_weight(-eye_z, a, camera.depth_range.xy);
}

@vertex
fn vs_main(@builtin(vertex_index) vidx: u32, @builtin(instance_index) instance: u32, inst: Instance) -> VsOut {
    // Triangle-strip quad corners in [-1,1]^2.
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>( 1.0, -1.0),
        vec2<f32>(-1.0,  1.0),
        vec2<f32>( 1.0,  1.0),
    );
    let corner = corners[vidx];
    let radius = inst.radius;

    let view_center = (camera.view * vec4<f32>(inst.center, 1.0)).xyz;
    // Oversize slightly so the perspective silhouette is fully covered; extra
    // fragments are discarded by the ray test. Billboard sits on the sphere's center
    // plane — the *original* placement, so screen coverage and near-plane clipping are
    // byte-for-byte unchanged (moving it toward the camera altered both at the frame
    // edge in perspective close-ups).
    let r = radius * 1.25;
    let view_pos = view_center + vec3<f32>(corner * r, 0.0);

    var out: VsOut;
    out.instance = instance;
    out.clip = camera.proj * vec4<f32>(view_pos, 1.0);
    // Conservative near-depth for `@early_depth_test(greater_equal)`: override the
    // *interpolated* depth to the sphere's near pole (one radius toward the camera) so
    // it is a lower bound on the analytic hit depth, WITHOUT moving the geometry. The
    // sphere's minimum depth is exactly at the near pole and depth depends only on
    // view-z, so this per-instance constant makes the interpolated z_ndc equal it
    // across the whole quad (clip.z = z_ndc·w; w cancels in the divide). The fragment
    // shader still writes the true analytic depth, so the depth buffer stays exact —
    // only the GPU's early reject sees the (tight, correct) lower bound. Inert without
    // the attribute except for the degenerate camera-inside-the-sphere case.
    let near_c = camera.proj * vec4<f32>(view_center.x, view_center.y, view_center.z + inst.radius, 1.0);
    // Guard the near-plane / behind-eye case: when the near pole crosses the camera
    // plane (extreme close-up), near_c.w ≤ 0 and the divide yields garbage.
    var z_ndc_near = 0.0;
    if (near_c.w > 1e-6) {
        z_ndc_near = near_c.z / near_c.w;
    }
    // CRITICAL: clip.z drives primitive **clipping** (0 ≤ z ≤ w) too, not just the
    // depth test. When the near pole is in front of the near plane (atom at the near
    // plane on a close-up), an unclamped z < 0 near-clips the billboard quad → holes
    // in the sphere. Clamp z into [0,1] so clip.z ∈ [0, w] never causes extra clipping;
    // a clamped-to-0 lower bound is still ≤ the true depth, so early-Z stays sound.
    out.clip.z = clamp(z_ndc_near, 0.0, 1.0) * out.clip.w;
    out.view_pos = view_pos;
    out.view_center = view_center;
    out.radius = radius;
    out.color = unpack_color(inst.color);
    out.mat = inst.mat;
    out.pick = inst.pick;
    return out;
}

struct FsOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

struct OpaqueOut {
    @location(0) color: vec4<f32>,
    @location(1) normal: vec4<u32>,
    @builtin(frag_depth) depth: f32,
};

// Result of ray-casting the impostor sphere: shaded (fogged) color, opacity and
// the analytic [0,1] window depth. Misses `discard`. `normal`/`view_dir` (view
// space) are also returned for the selection glow's Fresnel rim.
struct Hit {
    position: vec3<f32>,
    color: vec3<f32>,
    alpha: f32,
    depth: f32,
    eye_z: f32,
    normal: vec3<f32>,
    view_dir: vec3<f32>,
};

fn compute_hit(in: VsOut, shade_hit: bool) -> Hit {
    // Perspective: ray from the eye (origin) through this fragment.
    // Orthographic: parallel rays along view -Z through this fragment's xy.
    var ro: vec3<f32>;
    var rd: vec3<f32>;
    if (camera.params.x > 0.5) {
        ro = vec3<f32>(0.0, 0.0, 0.0);
        rd = normalize(in.view_pos);
    } else {
        // Parallel ray; origin on the camera plane (z=0) so the whole scene
        // (which lies at z<0) is in front and the near intersection has t>0.
        ro = vec3<f32>(in.view_pos.x, in.view_pos.y, 0.0);
        rd = vec3<f32>(0.0, 0.0, -1.0);
    }

    // Ray-sphere intersection: |ro + t*rd - center|^2 = radius^2.
    let oc = ro - in.view_center;
    let b = dot(oc, rd);
    let c = dot(oc, oc) - in.radius * in.radius;
    let disc = b * b - c;
    if (disc < 0.0) {
        discard;
    }
    let t = -b - sqrt(disc);
    if (t < 0.0) {
        discard;
    }

    let hit = ro + t * rd;
    let normal = normalize(hit - in.view_center);

    // Analytic depth: project the view-space hit and take NDC z (wgpu: [0,1]).
    let clip = camera.proj * vec4<f32>(hit, 1.0);

    // Per-material Blinn-Phong (view dir to eye: origin for perspective, +z ortho).
    let view_dir = select(vec3<f32>(0.0, 0.0, 1.0), normalize(-hit), camera.params.x > 0.5);
    var lit = vec3<f32>(0.0);
    if (shade_hit) {
        lit = forward_shading(in.color.rgb, normal, view_dir, in.mat, camera.lighting, hit);
    }
    lit = apply_outline(lit, normal, view_dir, in.mat);

    let unfogged = material_kind(in.mat) == MATERIAL_FLAT_OUTLINE;
    return Hit(hit, select(apply_fog(lit, hit.z), lit, unfogged), in.color.a, clip.z / clip.w, hit.z, normal, view_dir);
}

// Additive cyan "rim glow" used to highlight the active (pending) selection: the
// selected geometry, in its own style, glows brightest at its grazing silhouette
// (Fresnel) with a faint constant body tint. Drawn in a depth-tested (≤), no-write,
// additive pass over the scene — see `render.rs`.

// `camera.params.w` is the animated pulse multiplier (see render.rs); the rim term
// is bright at grazing angles over a strong constant body, so the whole selection
// glows intensely and breathes.
fn glow_alpha(normal: vec3<f32>, view_dir: vec3<f32>) -> f32 {
    let ndotv = max(dot(normal, view_dir), 0.0);
    let rim = pow(1.0 - ndotv, 1.5);
    return clamp((0.45 + 1.15 * rim) * camera.params.w, 0.0, 1.0);
}

@fragment
fn fs_glow(in: VsOut) -> FsOut {
    let h = compute_hit(in, false);
    var out: FsOut;
    out.depth = h.depth;
    out.color = vec4<f32>(camera.glow_color.rgb, glow_alpha(h.normal, h.view_dir));
    return out;
}

@fragment
fn fs_main(in: VsOut) -> OpaqueOut {
    let h = compute_hit(in, camera.lighting.params.y < 0.5 || normal_tag(in.mat) < 0.0);
    if (envelope_hidden(h.position, in.instance, false)) { discard; }
    var out: OpaqueOut;
    out.depth = h.depth;
    out.color = vec4<f32>(h.color, h.alpha);
    out.normal = surface_record(h.normal, in.color.rgb, in.mat, camera.lighting.params.z, 2u);
    return out;
}

// Pick id-buffer: ray-cast for the analytic silhouette + depth (front-most wins),
// output this atom's pick id. Drawn into an Rg32Uint target; read back on the CPU.
struct PickOut {
    @location(0) id: vec2<u32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_pick(in: VsOut) -> PickOut {
    let h = compute_hit(in, false); // does the ray test (discards misses) + analytic depth
    var out: PickOut;
    out.depth = h.depth;
    out.id = in.pick;
    return out;
}

// Weighted-blended OIT: accumulate weighted premultiplied color and revealage.
// Still writes analytic depth so the OIT pass depth-tests against opaque geometry.
struct OitOut {
    @location(0) accum: vec4<f32>,
    @location(1) reveal: f32,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_oit(in: VsOut) -> OitOut {
    let h = compute_hit(in, true);
    if (envelope_hidden(h.position, in.instance, false)) { discard; }
    let a = h.alpha * select(fog_alpha(h.eye_z), 1.0, material_kind(in.mat) == MATERIAL_FLAT_OUTLINE);
    let w = oit_weight(h.eye_z, a);
    var out: OitOut;
    out.depth = h.depth;
    out.accum = vec4<f32>(h.color * a, a) * w;
    out.reveal = a;
    return out;
}

// Depth-only shadow caster. Unused hit color and lighting are eliminated by the
// shader compiler; the intersection and analytic depth match the opaque pass.
@fragment
fn fs_shadow(in: VsOut) -> @builtin(frag_depth) f32 {
    return compute_hit(in, false).depth;
}

struct MaskOut {
    @location(0) mask: vec2<u32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_mask(in: VsOut) -> MaskOut {
    let hit = compute_hit(in, false);
    if (envelope_hidden(hit.position, in.instance, false)) { discard; }
    let base = in.color;
    let depth = hit.depth;
    if (base.a <= 0.0) { discard; }
    return MaskOut(surface_mask(u32(camera.depth_range.z), depth, base, u32(camera.depth_range.w)), depth);
}
