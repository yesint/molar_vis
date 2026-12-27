// Cylinder impostor. Each instance is one half-bond (p0..p1). A camera-facing
// billboard is generated in view space; the fragment shader ray-casts a finite,
// capless cylinder and writes analytic depth. Joints are covered by sphere caps.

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
    @location(7) profile: vec4<f32>,
    @location(8) smoothing: f32,
    @location(9) color_blend: f32,
    @location(0) p0: vec3<f32>,
    @location(1) radius: f32,
    @location(2) p1: vec3<f32>,
    @location(3) color: u32,   // p0 half
    @location(6) color1: u32,  // p1 half
    @location(4) mat: u32,
    // Multi-order strand offset: x = signed slot (−1,0,+1…), y = gap (nm). The
    // strand is shifted by slot*gap along the bond's screen-plane perpendicular so
    // the parallel tubes of a double/triple/aromatic bond stay side-by-side and
    // legible from any angle. [0,0] for a single bond → a no-op.
    @location(5) offset: vec2<f32>,
};

struct VsOut {
    @location(9) @interpolate(flat) profile: vec4<f32>,
    @location(10) @interpolate(flat) shift: vec3<f32>,
    @location(11) @interpolate(flat) smoothing: f32,
    @location(12) @interpolate(flat) color_blend: f32,
    @location(8) @interpolate(flat) instance: u32,
    @builtin(position) clip: vec4<f32>,
    @location(0) view_pos: vec3<f32>,
    @location(1) @interpolate(flat) base: vec3<f32>,   // p0 in view space
    @location(2) @interpolate(flat) axis: vec3<f32>,   // unit axis, view space
    @location(3) @interpolate(flat) radius: f32,
    @location(4) @interpolate(flat) seg_len: f32,
    @location(5) @interpolate(flat) color: vec4<f32>,  // p0 half: rgb + opacity
    @location(6) @interpolate(flat) mat: u32,          // packed material lighting
    @location(7) @interpolate(flat) color1: vec4<f32>, // p1 half: rgb + opacity
};

fn unpack_color(c: u32) -> vec4<f32> {
    let r = f32((c >> 0u) & 0xffu) / 255.0;
    let g = f32((c >> 8u) & 0xffu) / 255.0;
    let b = f32((c >> 16u) & 0xffu) / 255.0;
    let a = f32((c >> 24u) & 0xffu) / 255.0;
    return vec4<f32>(r, g, b, a);
}

// Unpack the per-element material lighting coefficients (ambient, diffuse,
// specular, shininess).
fn unpack_mat(m: u32) -> vec4<f32> {
    return unpack_material(m);
}

// Weighted-blended OIT weight, biased strongly toward the camera using linear
// eye-space depth across the molecule's extent (see sphere.wgsl for rationale).
fn oit_weight(eye_z: f32, a: f32) -> f32 {
    return transparency_weight(-eye_z, a, camera.depth_range.xy);
}

@vertex
fn vs_main(@builtin(vertex_index) vidx: u32, @builtin(instance_index) instance: u32, inst: Instance) -> VsOut {
    let radius = inst.radius;
    let profile = inst.profile;
    var a0 = (camera.view * vec4<f32>(inst.p0, 1.0)).xyz;
    var a1 = (camera.view * vec4<f32>(inst.p1, 1.0)).xyz;

    // Multi-order strand offset (screen-plane, per-frame). The screen plane in view
    // space is XY (camera looks down -Z), so the bond's screen-perpendicular is
    // cross(axis, +Z): perpendicular to the bond AND lying in the screen plane, so
    // the strands stay side-by-side from any angle. If the bond points at the camera
    // (axis ∥ Z) the cross degenerates → fall back to a fixed X. The shift is applied
    // in view space (so the impostor math below is unchanged); [0,0] → no-op.
    var lane_shift = vec3<f32>(0.0);
    if (inst.offset.y != 0.0) {
        let ax = a1 - a0;
        let axl = length(ax);
        let dir = select(vec3<f32>(1.0, 0.0, 0.0), ax / axl, axl > 1e-8);
        var sp = cross(dir, vec3<f32>(0.0, 0.0, 1.0));
        let spl = length(sp);
        sp = select(vec3<f32>(1.0, 0.0, 0.0), sp / spl, spl > 1e-4);
        let shift = sp * (inst.offset.x * inst.offset.y);
        lane_shift = shift;
        if (!bond_profile_enabled(profile)) {
            a0 = a0 + shift;
            a1 = a1 + shift;
        }
    }

    let axis_v = a1 - a0;
    let seg_len = length(axis_v);
    let d = select(vec3<f32>(0.0, 0.0, 1.0), axis_v / seg_len, seg_len > 1e-8);

    // Screen-perpendicular extent: perpendicular to both the axis and the view
    // direction, so the billboard covers the silhouette width. The view
    // direction is the eye ray (perspective) or constant -Z (orthographic).
    var proxy0 = a0;
    var proxy1 = a1;
    var bound_radius = radius;
    if (bond_profile_enabled(profile)) {
        if (dot(lane_shift, lane_shift) == 0.0) {
            // The centered flare ends at the atom tangent circles. The spheres
            // are drawn separately, so their full radii need no bond fragments.
            proxy0 = a0 + d * profile.x;
            proxy1 = a0 + d * profile.z;
            bound_radius = max(radius, max(profile.y, profile.w));
        } else {
            let radii = bond_profile_atom_radii(seg_len, profile);
            bound_radius = max(radius, max(radii.x, radii.y)) + length(lane_shift);
        }
    }
    let mid = (proxy0 + proxy1) * 0.5;
    let view_dir = select(vec3<f32>(0.0, 0.0, 1.0), normalize(mid), camera.params.x > 0.5);

    // Build the billboard in the **screen plane** (⊥ view_dir) so it robustly covers
    // the whole capsule — including the round caps — at ANY angle, crucially when the
    // bond points at the camera (end-on). The old billboard used
    // `perp = cross(axis, view_dir)`, which degenerates to a thin strip end-on (the
    // separate atom spheres used to cover the cap there — now that a bond is one capped
    // capsule, the billboard itself must cover it). `u` = the tube axis projected into
    // the screen plane; `w` = the screen perpendicular. Both fall back cleanly when the
    // tube is exactly end-on (projected axis ≈ 0).
    var u = d - view_dir * dot(d, view_dir);
    let ul = length(u);
    u = select(vec3<f32>(1.0, 0.0, 0.0), u / ul, ul > 1e-4);
    var w = cross(u, view_dir);
    let wl = length(w);
    w = select(vec3<f32>(0.0, 1.0, 0.0), w / wl, wl > 1e-4);

    // Oversize by 1.4× so the curved silhouette is fully covered (extra fragments miss
    // the ray test and `discard`); the sphere impostor does the same (1.25×). Extent
    // along the tube = projected half-length + cap; across = the radius.
    let bb = bound_radius * 1.4;
    let half_axis = 0.5 * abs(dot(proxy1 - proxy0, u)); // projected half-length of the tube
    let su = half_axis + bb;
    let sw = bb;

    // vidx -> quad corner in (u, w).
    var us = array<f32, 4>(-1.0, -1.0, 1.0, 1.0);
    var ws = array<f32, 4>(-1.0, 1.0, -1.0, 1.0);
    let pos = mid + u * (us[vidx] * su) + w * (ws[vidx] * sw);

    var out: VsOut;
    out.instance = instance;
    out.profile = profile;
    out.smoothing = inst.smoothing;
    out.color_blend = inst.color_blend;
    out.shift = lane_shift;
    out.clip = camera.proj * vec4<f32>(pos, 1.0);
    // Conservative near-depth for `@early_depth_test(greater_equal)`. Keep clip.xy /
    // clip.w — hence the screen coverage, near-plane clipping, AND the interpolated
    // `view_pos` the fragment uses for the ray — identical to the plain billboard, so
    // the rendered image is unchanged. Override only clip.z to a lower bound on the
    // hit depth. This MUST be a **per-instance constant** (identical at all 4
    // vertices), NOT a per-vertex value: the rasterizer screen-linearly interpolates
    // NDC depth, and a straight line between two pulled endpoint depths rises *above*
    // the hyperbolic true-surface depth in the middle of a foreshortened billboard
    // (close-up grazing) → the "lower bound" breaks and early-Z wrongly culls
    // fragments (the black-wedge bug). A constant plane can't overshoot. Use the NDC
    // depth of the cylinder's **nearest point to the camera**. NDC depth is a function
    // of **eye-z only** (for BOTH perspective and orthographic — the projection's
    // z-row ignores x,y), so the minimum NDC depth is at the maximum eye-z. Over the
    // cylinder that is the larger endpoint z plus at most `radius` of perpendicular
    // bulge toward the camera: `max(a0.z, a1.z) + radius`. (An earlier version pulled
    // the nearest-by-*distance* axis point along the eye ray, which is wrong for
    // perspective — distance ≠ eye-z — and left early-Z unsound at grazing close-ups.)
    // Since only z matters, x,y are arbitrary.
    let near_z = max(proxy0.z, proxy1.z) + bound_radius;
    let near_c = camera.proj * vec4<f32>(0.0, 0.0, near_z, 1.0);
    // Guard the near-plane / behind-eye case (w → 0): fall back to depth 0 (the
    // nearest representable depth — a valid lower bound, just no early-Z benefit).
    var z_ndc_near = 0.0;
    if (near_c.w > 1e-6) {
        z_ndc_near = near_c.z / near_c.w;
    }
    // CRITICAL: clip.z is also used for primitive **clipping** (0 ≤ z ≤ w), not just
    // the depth test. If the conservative z goes below 0 (near pole in front of the
    // near plane — the atom sits at the near plane on a close-up) the billboard quad
    // gets near-clipped and the impostor develops holes/gaps. Clamp z into [0,1] so
    // clip.z ∈ [0, w] never causes extra clipping; a clamped-to-0 lower bound is still
    // ≤ the true depth, so early-Z stays sound.
    out.clip.z = clamp(z_ndc_near, 0.0, 1.0) * out.clip.w;
    out.view_pos = pos;
    out.base = a0;
    out.axis = d;
    out.radius = radius;
    out.seg_len = seg_len;
    out.color = unpack_color(inst.color);
    out.color1 = unpack_color(inst.color1);
    out.mat = inst.mat;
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

// Result of ray-casting the impostor cylinder: shaded (fogged) color, opacity
// and the analytic [0,1] window depth. Misses `discard`. `normal`/`view_dir`
// (view space) are also returned for the selection glow's Fresnel rim.
struct Hit {
    base: vec4<f32>,
    position: vec3<f32>,
    color: vec3<f32>,
    alpha: f32,
    depth: f32,
    eye_z: f32,
    normal: vec3<f32>,
    view_dir: vec3<f32>,
};

fn compute_hit(in: VsOut, shade_hit: bool) -> Hit {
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
    let ua = in.axis;

    // Ray-cast a **capsule**: the finite cylinder wall over h ∈ [0, seg_len] PLUS a
    // hemispherical cap at the **base** (`in.base`, the atom end). The mid end
    // (h = seg_len) stays flat so a bond's two half-strands meet seamlessly. Rounding
    // the atom end makes a bond read as one smooth capped tube — even end-on — instead
    // of a capless cylinder wall abutting a separate atom sphere, whose hard occlusion
    // seam showed as a dark "crescent". Take the nearest valid hit of {wall, cap}.
    var best_t = 1e30;
    var normal = vec3<f32>(0.0, 0.0, 1.0);

    if (bond_profile_enabled(in.profile)) {
        let profile_hit = bond_profile_ray(in.base, ua, in.seg_len, in.radius, in.profile, in.smoothing, in.shift, ro, rd, false);
        if (profile_hit.x > 0.0) { best_t = profile_hit.x; normal = profile_hit.yzw; }
    } else {
    // Cylinder wall (infinite cylinder, then clip h to the segment).
    let oc = ro - in.base;
    let rd_p = rd - ua * dot(rd, ua);
    let oc_p = oc - ua * dot(oc, ua);
    let a = dot(rd_p, rd_p);
    let b = 2.0 * dot(rd_p, oc_p);
    let c = dot(oc_p, oc_p) - in.radius * in.radius;
    let disc = b * b - 4.0 * a * c;
    if (disc >= 0.0 && a >= 1e-12) {
        let tw = (-b - sqrt(disc)) / (2.0 * a);
        let hw = dot((ro + tw * rd) - in.base, ua);
        if (tw > 0.0 && hw >= 0.0 && hw <= in.seg_len) {
            best_t = tw;
            normal = normalize((ro + tw * rd) - (in.base + ua * hw));
        }
    }

    // Hemispherical cap at the base (p0 atom) — only the outward (h ≤ 0) hemisphere;
    // the h > 0 half sits inside the cylinder and is covered by the wall. `rd` is unit
    // length (perspective: normalize; ortho: (0,0,-1)), so this ray-sphere is monic.
    let bs = dot(rd, oc);
    let cs = dot(oc, oc) - in.radius * in.radius;
    let discs = bs * bs - cs;
    if (discs >= 0.0) {
        let ts = -bs - sqrt(discs);
        if (ts > 0.0 && ts < best_t && dot((ro + ts * rd) - in.base, ua) <= 0.0) {
            best_t = ts;
            normal = normalize((ro + ts * rd) - in.base);
        }
    }

    // Hemispherical cap at the far end (p1 atom) — only the outward (h ≥ seg_len)
    // hemisphere. Capping BOTH ends makes each bond a full capsule, so an on-axis ray
    // always hits a cap (no end-on hole) and the surface is continuous (no seam).
    let far = in.base + ua * in.seg_len;
    let ocf = ro - far;
    let bf = dot(rd, ocf);
    let cf = dot(ocf, ocf) - in.radius * in.radius;
    let discf = bf * bf - cf;
    if (discf >= 0.0) {
        let tf = -bf - sqrt(discf);
        if (tf > 0.0 && tf < best_t && dot((ro + tf * rd) - far, ua) >= 0.0) {
            best_t = tf;
            normal = normalize((ro + tf * rd) - far);
        }
    }

    }

    if (best_t > 1e29) {
        discard; // ray missed the capsule
    }
    let hit = ro + best_t * rd;
    // Two-tone (VMD half-bond) color: the p0 half up to the midpoint, then p1.
    let h_final = dot(hit - in.base, ua);
    var t = select(0.0, 1.0, h_final >= in.seg_len * 0.5);
    if (in.color_blend > 0.0) {
        t = clamp((h_final / max(in.seg_len, 1e-9) - 0.5) / in.color_blend + 0.5, 0.0, 1.0);
    }
    let base_color = mix(in.color, in.color1, t);
    let clip = camera.proj * vec4<f32>(hit, 1.0);

    // Per-material Blinn-Phong (view dir to eye: origin for perspective, +z ortho).
    let view_dir = select(vec3<f32>(0.0, 0.0, 1.0), normalize(-hit), camera.params.x > 0.5);
    var lit = vec3<f32>(0.0);
    if (shade_hit) {
        lit = forward_shading(base_color.rgb, normal, view_dir, in.mat, camera.lighting, hit);
    }
    lit = apply_outline(lit, normal, view_dir, in.mat);

    let unfogged = material_kind(in.mat) == MATERIAL_FLAT_OUTLINE;
    return Hit(base_color, hit, select(apply_fog(lit, hit.z), lit, unfogged), base_color.a, clip.z / clip.w, hit.z, normal, view_dir);
}

// Additive cyan "rim glow" for the active (pending) selection (see sphere.wgsl).

// `camera.params.w` is the animated pulse multiplier (see render.rs).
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
    let hit = compute_hit(in, camera.lighting.params.y < 0.5 || normal_tag(in.mat) < 0.0);
    if (envelope_hidden(hit.position, in.instance, true)) { discard; }
    var out: OpaqueOut;
    out.depth = hit.depth;
    out.color = vec4<f32>(hit.color, hit.alpha);
    out.normal = surface_record(hit.normal, hit.base.rgb, in.mat, camera.lighting.params.z, 2u);
    return out;
}

struct OitOut {
    @location(0) accum: vec4<f32>,
    @location(1) reveal: f32,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_oit(in: VsOut) -> OitOut {
    let hit = compute_hit(in, true);
    if (envelope_hidden(hit.position, in.instance, true)) { discard; }
    let a = hit.alpha * select(fog_alpha(hit.eye_z), 1.0, material_kind(in.mat) == MATERIAL_FLAT_OUTLINE);
    let w = oit_weight(hit.eye_z, a);
    var out: OitOut;
    out.depth = hit.depth;
    out.accum = vec4<f32>(hit.color * a, a) * w;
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
    if (envelope_hidden(hit.position, in.instance, true)) { discard; }
    let base = hit.base;
    let depth = hit.depth;
    if (base.a <= 0.0) { discard; }
    return MaskOut(surface_mask(u32(camera.depth_range.z), depth, base, u32(camera.depth_range.w)), depth);
}
