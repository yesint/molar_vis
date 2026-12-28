// Screen-space ambient occlusion. A fullscreen pass reads the scene depth and,
// for each pixel, estimates how occluded it is by nearby geometry. A view-space
// tangent plane from the smooth normal buffer rejects the pixel's own tilted surface;
// only neighbours above that plane occlude it. A fixed spiral
// kernel avoids noise. Enough samples are essential on concave ribbons: a sparse
// kernel imprints overlapping copies of the silhouette as polygon-shaped patches.

struct Ssao {
    proj: mat4x4<f32>,
    inv_proj: mat4x4<f32>,
    shadow_matrix: mat4x4<f32>, // view space -> light clip space
    params: vec4<f32>,          // radius, bias, ambient AO weight, perspective(1/0)
    misc: vec4<f32>,            // render_w, render_h, shadow filter radius in map UV, diffuse AO weight
    shadow_params: vec4<f32>,   // strength (0 = off), bias, _, softness
    cue: vec4<f32>,             // depth cue near, far, strength, mode
    fog: vec4<f32>,             // transparent-background fade (1/0), occlusion step in pixels
    lighting: LightingFrame,
    fog_color: vec4<f32>,
};

@group(0) @binding(0) var depth_tex: texture_depth_2d;
@group(0) @binding(1) var<uniform> u: Ssao;
@group(0) @binding(2) var shadow_map: texture_depth_2d;
@group(0) @binding(3) var shadow_samp: sampler_comparison;
@group(0) @binding(4) var normal_tex: texture_2d<u32>;
// Results of `fs_occlusion`: AO coverage and key visibility; AO < 0 marks no surface.
@group(1) @binding(0) var occlusion_tex: texture_2d<f32>;

const N: i32 = i32(AO_KERNEL_SIZE);

// Cast-shadow test: project the view-space point into the light's clip space and
// compare against the shadow map (disk PCF). Returns 1 (lit) … `1-strength`
// (fully shadowed). `textureSampleCompareLevel` (no derivatives) is used so it's
// valid in the per-pixel control flow below.
fn shadow_factor(p_view: vec3<f32>, normal_view: vec3<f32>) -> f32 {
    if (u.shadow_params.x <= 0.0) {
        return 1.0; // disabled
    }
    let lc = u.shadow_matrix * vec4<f32>(p_view, 1.0);
    let ndc = lc.xyz / lc.w;
    if (ndc.x < -1.0 || ndc.x > 1.0 || ndc.y < -1.0 || ndc.y > 1.0 || ndc.z < 0.0 || ndc.z > 1.0) {
        return 1.0; // outside the light frustum → treat as lit
    }
    let uv = vec2<f32>(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    // Increase bias only at grazing incidence. The light-depth row points along
    // the shadow camera's view axis; unlike screen derivatives this remains stable
    // under viewport zoom and directly tracks the receiver's slope to the light.
    let light_depth_dir = normalize(vec3<f32>(
        u.shadow_matrix[0].z,
        u.shadow_matrix[1].z,
        u.shadow_matrix[2].z,
    ));
    let incidence = abs(dot(normal_view, light_depth_dir));
    let receiver_bias = u.shadow_params.y * (1.25 - 0.25 * incidence);
    let z_ref = ndc.z - receiver_bias;
    // Each PCF tap lies at a different point on the receiving tangent plane.
    // Comparing every tap with the center depth falsely shadows sloped surfaces,
    // especially when a soft light uses a broad filter footprint.
    let row_x = vec3<f32>(u.shadow_matrix[0].x, u.shadow_matrix[1].x, u.shadow_matrix[2].x);
    let row_y = vec3<f32>(u.shadow_matrix[0].y, u.shadow_matrix[1].y, u.shadow_matrix[2].y);
    let row_z = vec3<f32>(u.shadow_matrix[0].z, u.shadow_matrix[1].z, u.shadow_matrix[2].z);
    let clip_normal = vec3<f32>(dot(normal_view, row_x) / dot(row_x, row_x),
        dot(normal_view, row_y) / dot(row_y, row_y),
        dot(normal_view, row_z) / dot(row_z, row_z));
    let nz = select(-1.0, 1.0, clip_normal.z >= 0.0) * max(abs(clip_normal.z), length(clip_normal) * 0.05);
    // The projected plane is singular at the terminator. Fade its correction to
    // zero there so changing the sign of nz cannot introduce a sharp shadow seam.
    let depth_slope = -2.0 * vec2<f32>(clip_normal.x, -clip_normal.y) / nz
        * smoothstep(0.0, 0.25, incidence);
    var lit = 0.0;
    let filter_width = u.misc.z;
    for (var i = 0; i < N; i = i + 1) {
        let o = ao_disk_offset(f32(i)) * filter_width;
        lit += textureSampleCompareLevel(shadow_map, shadow_samp, uv + o, z_ref + dot(depth_slope, o));
    }
    lit /= f32(N);
    // Smooth-normal terminator for closed molecular surfaces, matching the RT
    // hemisphere test. The depth map accounts for other occluders, not this side.
    let facing = dot(normal_view, -light_depth_dir);
    let angular_radius = max(shadow_angular_radius(u.shadow_params.w), 1e-4);
    lit *= smoothstep(-angular_radius, angular_radius, facing);
    return mix(1.0, lit, u.shadow_params.x);
}

struct VsOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vidx: u32) -> VsOut {
    var p = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VsOut;
    out.pos = vec4<f32>(p[vidx], 0.0, 1.0);
    return out;
}

// Reconstruct view-space position from a UV (0..1, y-down) and the stored [0,1]
// depth, using the inverse projection.
fn view_pos(uv: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec3<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth);
    let c = u.inv_proj * vec4<f32>(ndc, 1.0);
    return c.xyz / c.w;
}

// Screen-space preview. Only count a hit near the sampled segment.
// Hidden and off-screen depth is unknown, so it cannot block the light.
fn local_preview(p: vec3<f32>, n: vec3<f32>, record: vec4<u32>, base: vec3<f32>) -> vec3<f32> {
    if (u.lighting.params.w < 0.5) { return vec3<f32>(0.0); }
    let field = local_field(p, n, record.y >> 16u, -1.0);
    var flux = field.total;
    if (u.shadow_params.x > 0.0 && field.weight > 0.0) {
        let length_nm = length(field.delta);
        let reach = max(0.0, length_nm - field.radius - 0.01);
        for (var i = 1u; i <= 12u && reach > 0.0; i++) {
            let q = p + n * 0.01 + field.delta * (f32(i) * reach / (13.0 * length_nm));
            let clip = u.proj * vec4<f32>(q, 1.0);
            let uv = clip.xy / clip.w * vec2<f32>(0.5, -0.5) + 0.5;
            if (clip.w <= 0.0 || any(uv < vec2<f32>(0.0)) || any(uv >= vec2<f32>(1.0))) { break; }
            let xy = vec2<i32>(uv * u.misc.xy);
            let depth = textureLoad(depth_tex, xy, 0);
            if (depth >= 1.0) { continue; }
            let blocker = textureLoad(normal_tex, xy, 0);
            if ((blocker.w >> 24u) != 2u) { continue; }
            let gap = view_pos((vec2<f32>(xy) + 0.5) / u.misc.xy, depth).z - q.z;
            if (gap > 0.012 && gap < 0.12) {
                flux -= field.selected * u.shadow_params.x;
                break;
            }
        }
    }
    return local_response(base, unpack_material(record.z).y, flux);
}


// AO coverage (0 = open) of a visible surface point.
fn ao_coverage(p: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>) -> f32 {
    if (u.params.z <= 0.0) { return 0.0; }
    let dim = u.misc.xy;
    let radius = u.params.x;
    let bias = u.params.y;
    let persp = u.params.w > 0.5;
    // World radius → uv radius (per axis) via the projection scale. Orthographic
    // doesn't shrink with distance; perspective divides by eye-space depth.
    let w_denom = select(1.0, -p.z, persp);
    let r_uv = radius * vec2<f32>(u.proj[0][0], u.proj[1][1]) * 0.5 / max(w_denom, 1e-4);

    let imax = vec2<i32>(dim) - vec2<i32>(1, 1);
    var occ = 0.0;
    for (var i = 0; i < N; i = i + 1) {
        let off = ao_disk_offset(f32(i));
        let suv = uv + off * r_uv;
        let scoord = clamp(vec2<i32>(suv * dim), vec2<i32>(0, 0), imax);
        let sd = textureLoad(depth_tex, scoord, 0);
        if (sd >= 1.0) {
            continue;
        }
        let q = view_pos((vec2<f32>(scoord) + 0.5) / dim, sd);
        let height = dot(q - p, normal); // > 0: neighbour is above the tangent plane
        let dist = length(q - p);
        // Ignore neighbours beyond the radius (no haloing from distant geometry).
        let range = ao_range(dist, radius);
        // A soft world-space threshold avoids 1/N contour steps when a blocker
        // crosses the numerical bias, especially on high-contrast dark materials.
        let above = smoothstep(bias, bias + max(0.1 * radius, 1e-4), height);
        // A shallow neighbour hides little of the cosine-weighted sky. Without this
        // weight, every gentle hollow of a molecular surface counts as a deep contact.
        let elevation = max(height, 0.0) / max(dist, 1e-6);
        occ += range * above * elevation * elevation * elevation;
    }
    // The disk spreads its samples over the whole radius, so few of them reach a
    // steep blocker. The power restores the coverage that the tracer measures. It
    // was fitted to traced images of five styles at radii from 0.2 to 0.8 nm.
    let open = 1.0 - occ / f32(N);
    let open4 = open * open * open * open;
    return 1.0 - open4 * open4 * open4 * open4;
}

fn occlusion(p: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(ao_coverage(p, normal, uv), shadow_factor(p, normal));
}

fn record_normal(record: vec4<u32>) -> vec3<f32> {
    return vec3<f32>(unpack2x16float(record.x), unpack2x16float(record.y).x);
}

fn toward_camera(p: vec3<f32>) -> vec3<f32> {
    return select(vec3<f32>(0.0, 0.0, 1.0), normalize(-p), u.params.w > 0.5);
}

// Position in the target of the pixel that one occlusion sample represents.
fn sample_pixel(cell: vec2<i32>) -> vec2<i32> {
    let stride = i32(u.fog.y);
    return cell * stride + (stride - 1) / 2;
}

// AO and shadow change slowly along a surface, and the final image averages the
// supersampled pixels. One value for each window pixel is therefore sufficient.
@fragment
fn fs_occlusion(in: VsOut) -> @location(0) vec4<f32> {
    let coord = sample_pixel(vec2<i32>(in.pos.xy));
    let none = vec4<f32>(-1.0, 1.0, 0.0, 0.0);
    if (any(coord >= vec2<i32>(u.misc.xy))) { return none; }
    let depth = textureLoad(depth_tex, coord, 0);
    if (depth >= 1.0) { return none; }
    let record = textureLoad(normal_tex, coord, 0);
    let stored = record_normal(record);
    if ((record.w >> 24u) < 2u || normal_tag(record.z) < 0.5 || length(stored) <= 0.5) { return none; }
    let uv = (vec2<f32>(coord) + 0.5) / u.misc.xy;
    let p = view_pos(uv, depth);
    var normal = normalize(stored);
    if (dot(normal, toward_camera(p)) < 0.0) { normal = -normal; }
    return vec4<f32>(occlusion(p, normal, uv), 0.0, 0.0);
}

// Interpolate the samples that lie on the surface of this pixel. A pixel without such
// a sample (a thin part, a silhouette) gets its own calculation.
fn scene_occlusion(coord: vec2<i32>, p: vec3<f32>, normal: vec3<f32>, uv: vec2<f32>, smooth_normal: bool) -> vec2<f32> {
    let stride = u.fog.y;
    if (stride > 1.0 && smooth_normal) {
        let at = vec2<f32>(coord - sample_pixel(vec2<i32>(0))) / stride;
        let base = floor(at);
        let f = at - base;
        let size = vec2<i32>(textureDimensions(occlusion_tex));
        // Size of a sample step at this depth. A curved surface leaves the tangent
        // plane by a part of it; another surface is normally much farther away.
        let reach = stride * 2.0 / (u.misc.y * u.proj[1][1]) * select(1.0, -p.z, u.params.w > 0.5);
        var sum = vec2<f32>(0.0);
        var total = 0.0;
        for (var i = 0; i < 4; i = i + 1) {
            let offset = vec2<i32>(i & 1, i >> 1u);
            let cell = vec2<i32>(base) + offset;
            if (any(cell < vec2<i32>(0)) || any(cell >= size)) { continue; }
            let value = textureLoad(occlusion_tex, cell, 0).xy;
            if (value.x < 0.0) { continue; }
            let xy = sample_pixel(cell);
            let q = view_pos((vec2<f32>(xy) + 0.5) / u.misc.xy, textureLoad(depth_tex, xy, 0));
            let other = normalize(record_normal(textureLoad(normal_tex, xy, 0)));
            if (abs(dot(q - p, normal)) > reach || abs(dot(other, normal)) < 0.8) { continue; }
            let w = mix(1.0 - f, f, vec2<f32>(offset));
            // Keep a small weight so that a lone sample at the far corner still counts.
            let weight = w.x * w.y + 1e-3;
            sum += value * weight;
            total += weight;
        }
        if (total > 0.0) { return sum / total; }
    }
    return occlusion(p, normal, uv);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let dim = u.misc.xy;
    let coord = vec2<i32>(i32(in.pos.x), i32(in.pos.y));
    let depth = textureLoad(depth_tex, coord, 0);
    let uv = vec2<f32>(in.pos.xy) / dim;
    let p = view_pos(uv, depth);
    // Derivatives need every fragment in the quad, including background pixels.
    let depth_normal = cross(dpdx(p), dpdy(p));
    if (depth >= 1.0) {
        discard; // preserve the backdrop
    }

    // Screen-space depth alone cannot compare `q.z > p.z`: half of every tilted
    // plane is closer to the camera and would falsely occlude itself. Use the same
    // smooth normals as lighting; depth derivatives are only a fallback.
    let record = textureLoad(normal_tex, coord, 0);
    let kind = record.w >> 24u;
    let tag = normal_tag(record.z);
    if (kind == 1u || tag < 0.0) { discard; } // unfogged paths and contours
    // Fade premultiplied coverage after the depth test, once per visible surface.
    let fade = 1.0 - depth_cue_amount(-p.z, u.cue) * u.fog.x;
    let base = unpack4x8unorm(record.w).rgb;
    if (kind == 0u) { return vec4<f32>(base * fade, fade); }
    let stored_normal = record_normal(record);
    var normal = stored_normal;
    let stored_len = length(stored_normal);
    if (stored_len <= 0.5) {
        normal = depth_normal;
    }
    let normal_len = length(normal);
    normal = select(vec3<f32>(0.0, 0.0, 1.0), normal / max(normal_len, 1e-12), normal_len > 1e-8);
    let view_dir = toward_camera(p);
    if (dot(normal, view_dir) < 0.0) { normal = -normal; }
    if (tag < 0.5) {
        let color = rig_shading(base, normal, view_dir, record.z, u.lighting, 1.0, vec3<f32>(0.0))
            + local_preview(p, normal, record, base);
        return vec4<f32>(depth_cue(color, -p.z, u.cue, u.fog_color) * fade, fade);
    }
    let seen = scene_occlusion(coord, p, normal, uv, stored_len > 0.5);
    let ao = contact_visibility(seen.x, vec2<f32>(u.params.z, u.misc.w));
    let ambient = base * unpack_material(record.z).x * ao.ambient;
    let color = rig_shading(base * ao.diffuse, normal, view_dir, record.z, u.lighting, seen.y, ambient)
        + local_preview(p, normal, record, base);
    let outlined = apply_outline(color, normal, view_dir, record.z);
    return vec4<f32>(depth_cue(outlined, -p.z, u.cue, u.fog_color) * fade, fade);
}
