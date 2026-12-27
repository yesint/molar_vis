fn is_glowing_path(material: u32) -> bool {
    return (material & 0xf0000000u) == MATERIAL_GLOWING_PATH;
}

fn glowing_path_axis(material: u32) -> vec3<f32> {
    let oct = vec2<f32>(f32(material & 1023u), f32((material >> 10u) & 1023u)) / 1023.0 * 2.0 - 1.0;
    var axis = vec3<f32>(oct, 1.0 - abs(oct.x) - abs(oct.y));
    let fold = max(-axis.z, 0.0);
    axis.x += select(fold, -fold, axis.x >= 0.0);
    axis.y += select(fold, -fold, axis.y >= 0.0);
    return normalize(axis);
}

// Recover the profile radius from one vertex on the enclosing capsule. Its
// quantized frame matches the CPU builder, including on the hemispherical ends.
fn glowing_path_radius_from_bound(vertex: vec3<f32>, center: vec3<f32>, axis: vec3<f32>, material: u32) -> f32 {
    let half_length = f32((material >> 20u) & 127u) / 127.0;
    let offset = vertex - center;
    let along = clamp(dot(offset, axis), -half_length, half_length);
    let bound_radius = length(offset - axis * along);
    let amplitude = min(0.009, half_length * 0.06);
    return max(0.0005, bound_radius - amplitude - 0.01);
}

// A world-space frame fixes the spiral phase as the camera rotates.
fn glowing_path_u(axis: vec3<f32>) -> vec3<f32> {
    let reference = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 1.0, 0.0), abs(axis.z) > 0.9);
    return normalize(cross(axis, reference));
}

// Twelve samples per turn keep the spiral smooth without per-pixel trig.
const GLOWING_PATH_CIRCLE = array<vec2<f32>, 12>(
    vec2<f32>(1.0, 0.0), vec2<f32>(0.8660254, 0.5), vec2<f32>(0.5, 0.8660254),
    vec2<f32>(0.0, 1.0), vec2<f32>(-0.5, 0.8660254), vec2<f32>(-0.8660254, 0.5),
    vec2<f32>(-1.0, 0.0), vec2<f32>(-0.8660254, -0.5), vec2<f32>(-0.5, -0.8660254),
    vec2<f32>(0.0, -1.0), vec2<f32>(0.5, -0.8660254), vec2<f32>(0.8660254, -0.5)
);

fn glowing_path_helix_point(t: f32, circle: vec2<f32>, half_length: f32, axis: vec3<f32>, u: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    let q = clamp(min(t, 1.0 - t) / 0.08, 0.0, 1.0);
    let envelope = q * q * (3.0 - 2.0 * q);
    let amplitude = min(0.009, half_length * 0.06);
    return axis * ((2.0 * t - 1.0) * half_length)
        + (u * circle.x + v * circle.y) * (amplitude * envelope);
}

struct GlowingPathSample {
    depth_point: vec3<f32>,
    radius2: f32,
    intensity: f32,
};

// Measure the ray against a continuous polyline approximation of the helix.
// Projecting the enclosing cylinder onto the ray plane bounds the contributing
// intervals. Near-axial views retain the full search for overlapping turns.
fn glowing_path_sample(hit: vec3<f32>, center: vec3<f32>, view: vec3<f32>, axis: vec3<f32>, u: vec3<f32>, material: u32, tube_radius: f32, animation: vec4<f32>) -> GlowingPathSample {
    let half_length = f32((material >> 20u) & 127u) / 127.0;
    let offset = center - hit;
    let v = cross(axis, u);
    let animated = (material & MATERIAL_PATH_ANIMATION_BIT) != 0u;
    let intervals = 72u;
    var first = 0u;
    var end = intervals;
    let projected_axis = axis - view * dot(axis, view);
    let projected_length2 = dot(projected_axis, projected_axis);
    if (projected_length2 > 1e-8) {
        let along = -dot(offset, projected_axis) / projected_length2;
        let projected_offset = offset - view * dot(offset, view);
        let sideways = projected_offset + projected_axis * along;
        // Every polyline point lies within this radius of the straight axis.
        // The small guard covers rounding of the decoded material frame.
        let radius = tube_radius + min(0.009, half_length * 0.06) + 1e-5;
        let remaining2 = radius * radius - dot(sideways, sideways);
        if (remaining2 < 0.0) { return GlowingPathSample(hit, 1e10, 0.0); }
        let reach = sqrt(remaining2 / projected_length2);
        let scale = f32(intervals) / (2.0 * half_length);
        let lo = (along - reach + half_length) * scale;
        let hi = (along + reach + half_length) * scale;
        if (hi < 0.0 || lo > f32(intervals)) { return GlowingPathSample(hit, 1e10, 0.0); }
        first = u32(clamp(floor(lo), 0.0, f32(intervals - 1u)));
        end = u32(clamp(floor(hi) + 1.0, 1.0, f32(intervals)));
    }
    var circle = GLOWING_PATH_CIRCLE[first % 12u];
    if (animated) {
        circle = vec2<f32>(circle.x * animation.x - circle.y * animation.y,
                           circle.x * animation.y + circle.y * animation.x);
    }
    var previous = glowing_path_helix_point(f32(first) / f32(intervals), circle, half_length, axis, u, v);
    var best_radius2 = 1e10;
    var best_intensity = 0.0;
    var best_emission = 0.0;
    var best_point = previous;
    for (var interval = first; interval < end; interval += 1u) {
        if (animated) {
            circle = vec2<f32>(circle.x * animation.z - circle.y * animation.w,
                               circle.x * animation.w + circle.y * animation.z);
        } else {
            circle = GLOWING_PATH_CIRCLE[(interval + 1u) % 12u];
        }
        let next = glowing_path_helix_point(f32(interval + 1u) / f32(intervals), circle, half_length, axis, u, v);
        let segment = next - previous;
        let transverse_segment = segment - view * dot(segment, view);
        let delta = offset + previous;
        let transverse_delta = delta - view * dot(delta, view);
        let fraction = clamp(-dot(transverse_delta, transverse_segment)
            / max(dot(transverse_segment, transverse_segment), 1e-10), 0.0, 1.0);
        let transverse = transverse_delta + transverse_segment * fraction;
        let t = (f32(interval) + fraction) / f32(intervals);
        let waist = 2.0 * t - 1.0;
        // The width setting scales the whole profile; axial brightness stays unchanged.
        let radius2 = dot(transverse, transverse) / (tube_radius * tube_radius);
        let axial = 0.2 + 0.8 * (1.0 - waist * waist);
        // A 1.5-power falloff strengthens the endpoint fade without dimming the middle.
        let intensity = axial * sqrt(axial);
        if (radius2 < 1.0) {
            let profile = glowing_path_profile(radius2);
            let emission = intensity * (profile.x + profile.y);
            // Overlapping turns show the strongest part of the continuous glow,
            // including in end-on views, without stacking transparent surfaces.
            if (emission > best_emission) {
                best_emission = emission;
                best_radius2 = radius2;
                best_intensity = intensity;
                best_point = previous + segment * fraction;
            }
        }
        previous = next;
    }
    let nearest = center + best_point;
    return GlowingPathSample(hit + view * dot(nearest - hit, view), best_radius2, best_intensity);
}

fn glowing_path_profile(r2: f32) -> vec2<f32> {
    let core = 0.68 * exp(-r2 * 32.0);
    let halo = 0.28 * exp(-r2 * 3.8) * (1.0 - smoothstep(0.65, 1.0, r2));
    return vec2<f32>(core, halo);
}

// Emission depends on distance to the path, with no surface lighting.
// Smooth Gaussian emission has no opaque plateau or reflective highlights.
fn glowing_path_color(base: vec3<f32>, r2: f32, opacity: f32, background: vec3<f32>) -> vec4<f32> {
    let profile = glowing_path_profile(r2);
    let luminance = dot(background, vec3<f32>(0.2126, 0.7152, 0.0722));
    let light_background = smoothstep(0.25, 0.75, luminance);
    // A luminous tinted center on dark backgrounds; saturated dark emission on
    // light backgrounds. This is emission across the profile, not a light response.
    let core_color = mix(mix(base, vec3<f32>(1.0), 0.32), base * 0.62, light_background);
    let halo_color = base * mix(1.0, 0.40, light_background);
    let core_alpha = profile.x;
    let halo_alpha = profile.y;
    let color = (core_color * core_alpha + halo_color * halo_alpha) / max(core_alpha + halo_alpha, 1e-6);
    return vec4<f32>(color, opacity * (core_alpha + halo_alpha));
}

// The mask stores the glow tint. Light cast on other surfaces uses the emitter samples.
fn glow_tint(base: vec3<f32>, word: u32) -> vec3<f32> {
    if ((word & 32768u) == 0u) { return base; }
    return vec3<f32>(f32(word & 31u), f32((word >> 5u) & 31u), f32((word >> 10u) & 31u)) / 31.0;
}

// Store owner and depth separately from the light. Equal owners never
// outline one another, even when two parts of a ribbon overlap.
fn surface_mask(owner: u32, depth: f32, base: vec4<f32>, light: u32) -> vec2<u32> {
    let z = u32(round(clamp(depth, 0.0, 1.0) * 65535.0));
    var source = 0u;
    let glow = f32((light >> 16u) & 255u) * 0.05;
    if (glow > 0.0) {
        let rgb = glow_tint(base.rgb, light);
        source = pack4x8unorm(vec4<f32>(rgb, max(1.0 / 255.0, base.a * glow / 8.0)));
    }
    return vec2<u32>((owner << 16u) | z, source);
}

// Each sample represents an area of the emitting geometry. Positions are in
// eye space for rasterization and world space for ray tracing, both in nm.
struct Emitter {
    center_radius: vec4<f32>,
    power: vec4<f32>,
};
struct Sources {
    count: vec4<f32>,
    lights: array<Emitter, 256>,
};
@group(0) @binding(11) var<uniform> sources: Sources;

fn incident(light: Emitter, delta: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    let r = light.center_radius.w;
    let d2 = max(dot(delta, delta), 1e-8);
    // Soften the terminator over the angular extent of the source. Clamp
    // distance within a source and taper its distant tail smoothly.
    let cosine = clamp((dot(normal, delta) + 0.25 * r) * inverseSqrt(d2), 0.0, 1.0);
    let range = max(1.4, 6.0 * r);
    let fade = max(0.0, 1.0 - d2 / (range * range));
    return light.power.rgb * (cosine * fade * fade / max(d2, r * r));
}

// Edited presets use a four-bit shader tag and 28 coefficient bits.
// Velvet uses 5/5/6/6/6 bits for ambient/diffuse/sheen/roughness/fuzz.
// Factory words retain their original encoding and exact appearance.
fn material_kind(m: u32) -> u32 {
    if (m == MATERIAL_FLAT_OUTLINE || m == MATERIAL_MOLECULAR_NODES || m == MATERIAL_VELVET) { return m; }
    if ((m >> 28u) == 0xau) { return MATERIAL_FLAT_OUTLINE; }
    if ((m >> 28u) == 0xeu) { return MATERIAL_VELVET; }
    if ((m >> 28u) == 0xbu) { return MATERIAL_MOLECULAR_NODES; }
    return m;
}
fn custom_coefficients(m: u32) -> vec4<f32> {
    return vec4<f32>(f32(m & 127u), f32((m >> 7u) & 127u),
        f32((m >> 14u) & 127u), f32((m >> 21u) & 127u)) / 127.0;
}
// Reserved words select specialized shading without changing classic materials.
fn unpack_material(m: u32) -> vec4<f32> {
    if (m == MATERIAL_FLAT_OUTLINE) { return vec4<f32>(1.0, 0.0, 0.0, 0.0); }
    if (m == MATERIAL_VELVET) { return vec4<f32>(0.16, 0.55, 0.85, 0.65); }
    if (m == MATERIAL_MOLECULAR_NODES) { return vec4<f32>(0.34, 0.62, 0.3, 0.4); }
    if ((m >> 28u) == 0xeu) {
        return vec4<f32>(f32(m & 31u) / 31.0, f32((m >> 5u) & 31u) / 31.0,
            f32((m >> 10u) & 63u) / 63.0, f32((m >> 16u) & 63u) / 63.0);
    }
    if ((m >> 28u) >= 0xau) { return custom_coefficients(m); }
    return vec4<f32>(f32(m & 0xffu) / 255.0, f32((m >> 8u) & 0xffu) / 255.0,
        f32((m >> 16u) & 0xffu) / 255.0, f32((m >> 24u) & 0x7fu) / 127.0);
}

// A negative tag skips deferred lighting and fog. Velvet receives fog and
// direct light. Other shaded surfaces also receive AO and cast shadows.
fn normal_tag(m: u32) -> f32 {
    if (material_kind(m) == MATERIAL_FLAT_OUTLINE || is_glowing_path(m)) { return -1.0; }
    if (material_kind(m) == MATERIAL_VELVET) { return 0.0; }
    return 1.0;
}

// Dielectric GGX highlight with broad studio fill. Roughness 0.4 and F0 0.04
// approximate a neutral plastic Principled BSDF; no metallic tint or hard rim.
fn molecular_studio_light(base: vec3<f32>, n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, mat: vec4<f32>) -> vec3<f32> {
    let nl = max(dot(n, l), 0.0);
    let nv = max(dot(n, v), 0.001);
    let h = normalize(v + l);
    let nh = max(dot(n, h), 0.0);
    let vh = max(dot(v, h), 0.0);
    let roughness = clamp(mat.w, 0.05, 1.0);
    let alpha2 = pow(roughness, 4.0);
    let d = alpha2 / (3.14159265 * pow(nh * nh * (alpha2 - 1.0) + 1.0, 2.0));
    let k = pow(roughness + 1.0, 2.0) / 8.0;
    let g = nv / (nv * (1.0 - k) + k) * nl / (nl * (1.0 - k) + k);
    let f = 0.04 + 0.96 * pow(1.0 - vh, 5.0);
    let spec = d * g * f / max(4.0 * nv, 0.001);
    return base * (1.0 - f) * nl + vec3<f32>(spec * mat.z / 0.3);
}

// Saved hairiness now controls shading softness, without additional geometry.
fn material_fuzz(m: u32) -> f32 {
    if (m == MATERIAL_VELVET) { return 0.65; }
    return f32((m >> 22u) & 63u) / 63.0;
}
fn velvet_response(base: vec3<f32>, normal: vec3<f32>, v: vec3<f32>, mat: vec4<f32>,
                   fuzz: f32, key: f32, fill: f32) -> vec3<f32> {
    let nv = clamp(dot(normal, v), 0.0, 1.0);
    let rim = pow(1.0 - nv, mix(3.5, 1.2, clamp(mat.w, 0.0, 1.0)));
    let body = base * (mat.x + mat.y * (0.35 + 0.65 * key + fill));
    let tint = mix(base, sqrt(max(base, vec3<f32>(0.0))), 0.3);
    let soft_edge = tint * (mat.x + mat.y * 0.85);
    let sheen = tint * (0.3 * mat.z * rim * (0.6 + 0.4 * key));
    return mix(body, soft_edge, fuzz * rim * 0.65) + sheen;

}

fn apply_outline(color: vec3<f32>, normal: vec3<f32>, view_dir: vec3<f32>, m: u32) -> vec3<f32> {
    if (material_kind(m) == MATERIAL_FLAT_OUTLINE) {
        var width = 0.5;
        var strength = 1.0;
        if (m != MATERIAL_FLAT_OUTLINE) {
            let coeff = custom_coefficients(m); width = coeff.x; strength = coeff.y;
        }
        let facing = abs(dot(normal, view_dir));
        let ink = 1.0 - smoothstep(width * 0.7, max(width, 0.001), facing);
        return mix(color, vec3<f32>(0.045), ink * strength);
    }
    if (material_kind(m) == MATERIAL_MOLECULAR_NODES || material_kind(m) == MATERIAL_VELVET) { return color; }
    var on = f32((m >> 31u) & 1u);
    if ((m >> 28u) >= 0xau) { on = select(0.0, 1.0, (m >> 28u) == 0xdu); }
    let edge = pow(1.0 - abs(dot(normal, view_dir)), 2.0);
    return color * (1.0 - on * 0.9 * edge);
}

// Fog amount in [0, 1] at `distance` (0 = no fog).
fn depth_cue_amount(distance: f32, cue: vec4<f32>) -> f32 {
    let t = clamp((distance - cue.x) / max(cue.y - cue.x, 1e-6), 0.0, 1.0);
    let k = 3.0;
    var b = t;
    if (cue.w > 1.5) {
        b = (1.0 - exp(-k * k * t * t)) / (1.0 - exp(-k * k));
    } else if (cue.w > 0.5) {
        b = (1.0 - exp(-k * t)) / (1.0 - exp(-k));
    }
    return b * cue.z;
}

// `fog.a` is the fog mode: 1 fades the color toward `fog.rgb`; 0 (transparent background)
// leaves the color and fades alpha instead (see `depth_cue_alpha`).
fn depth_cue(color: vec3<f32>, distance: f32, cue: vec4<f32>, fog: vec4<f32>) -> vec3<f32> {
    return mix(color, fog.rgb, depth_cue_amount(distance, cue) * fog.a);
}

// Alpha multiplier for fog over a transparent background (1 for a solid/gradient one).
fn depth_cue_alpha(distance: f32, cue: vec4<f32>, fog: vec4<f32>) -> f32 {
    return 1.0 - depth_cue_amount(distance, cue) * (1.0 - fog.a);
}

const AO_KERNEL_SIZE: f32 = 128.0;
fn ao_disk_offset(index: f32) -> vec2<f32> {
    // Fixed kernel: no per-pixel transcendental operations or extra GPU binding.
    return AO_DISK[u32(index)];
}
fn ao_range(distance: f32, radius: f32) -> f32 {
    return 1.0 - smoothstep(radius * 0.7, radius, distance);
}
fn shadow_filter_width(softness: f32) -> f32 {
    // A disk footprint keeps soft cast-shadow edges smooth at close zoom.
    return clamp(softness, 0.0, 1.0) * 50.0;
}

fn shadow_angular_radius(softness: f32) -> f32 {
    return clamp(softness, 0.0, 1.0) * 0.45;
}

fn transparency_weight(distance: f32, alpha: f32, depth_range: vec2<f32>) -> f32 {
    let t = clamp((distance - depth_range.x) / max(depth_range.y - depth_range.x, 1e-6), 0.0, 1.0);
    let bias = pow(1.0 - t, 3.0);
    return clamp(alpha * (1.0e-2 + bias * 1.0e3), 1.0e-3, 1.0e3);
}

// Camera-relative rig shared by forward shading, opaque resolve and tracing.
struct LightingFrame {
    key: vec4<f32>,
    params: vec4<f32>, // fill, deferred, owner, local lights enabled
};

fn fill_axis() -> vec3<f32> {
    return normalize(vec3<f32>(-0.65, -0.40, 0.26));
}

fn diffuse_fill(n: vec3<f32>, rig: LightingFrame) -> f32 {
    return rig.params.x * max(0.0, dot(n, fill_axis()));
}

// One visibility estimate controls both terms. The diffuse weight stays zero
// up to strength 1. Apply it only to the base color used by direct_light,
// keeping highlights, local light sources and traced bounces independent.
struct ContactVisibility {
    ambient: f32,
    diffuse: f32,
};

fn contact_visibility(blocked: f32, weights: vec2<f32>) -> ContactVisibility {
    let visibility = vec2<f32>(1.0) - weights * clamp(blocked, 0.0, 1.0);
    return ContactVisibility(visibility.x, visibility.y);
}

// Key visibility never attenuates the broad fill or the sky. Ambient and
// bounced light enter separately, so a change of GI cannot move a highlight.
fn direct_light(base: vec3<f32>, n: vec3<f32>, v: vec3<f32>, m: u32,
                rig: LightingFrame, visibility: f32) -> vec3<f32> {
    let kind = material_kind(m);
    let mat = unpack_material(m);
    let key = rig.key.xyz;
    let power = rig.key.w * visibility;
    if (kind == MATERIAL_MOLECULAR_NODES) {
        return mat.y * (power * molecular_studio_light(base, n, v, key, mat)
            + rig.params.x * molecular_studio_light(base, n, v, fill_axis(), mat));
    }
    let nl = max(0.0, dot(n, key));
    let diffuse = base * mat.y * (nl * power + diffuse_fill(n, rig));
    let nh = max(0.0, dot(n, normalize(key + v)));
    // Keep the calibrated peak of classic presets, with a continuous fade
    // near the terminator so backlit surfaces do not acquire a white rim.
    let spec = mat.z * mat.z / 0.3 * pow(nh, 2.0 + mat.w * 128.0);
    return diffuse + vec3<f32>(power * spec * smoothstep(0.0, 0.12, nl));
}

fn rig_shading(base: vec3<f32>, n: vec3<f32>, v: vec3<f32>, m: u32,
               rig: LightingFrame, shadow: f32, indirect: vec3<f32>) -> vec3<f32> {
    let kind = material_kind(m);
    if (is_glowing_path(m) || kind == MATERIAL_FLAT_OUTLINE) { return base; }
    if (kind == MATERIAL_VELVET) {
        let key = rig.key.w * clamp((dot(n, rig.key.xyz) + 0.5) / 1.5, 0.0, 1.0);
        let fill = rig.params.x * clamp((dot(n, fill_axis()) + 0.5) / 1.5, 0.0, 1.0);
        return velvet_response(base, n, v, unpack_material(m), material_fuzz(m), key, fill);
    }
    return direct_light(base, n, v, m, rig, shadow) + indirect;
}

fn forward_shading(base: vec3<f32>, n: vec3<f32>, v: vec3<f32>, m: u32,
                   rig: LightingFrame, p: vec3<f32>) -> vec3<f32> {
    let mat = unpack_material(m);
    var lit = rig_shading(base, n, v, m, rig, 1.0, base * mat.x);
    if (rig.params.w > 0.5 && material_kind(m) != MATERIAL_FLAT_OUTLINE) {
        let field = local_field(p, n, u32(rig.params.z), -1.0);
        lit += local_response(base, mat.y, field.total);
    }
    return lit;
}

// Preserve all 32 material bits. The half-float normal has the same precision
// as the original RGBA16F target. The remaining half word identifies the
// emitting owner. kind 0 = schematic, 1 = glowing path, 2 = molecular surface.
fn surface_record(n: vec3<f32>, base: vec3<f32>, m: u32, owner: f32, kind: u32) -> vec4<u32> {
    return vec4<u32>(pack2x16float(n.xy), pack2x16float(vec2<f32>(n.z, 0.0)) | (u32(owner) << 16u),
                     m, pack4x8unorm(vec4<f32>(base, 0.0)) | (kind << 24u));
}

// Sum a finite list of area proxies. For preview visibility, keep the
// strongest contributor. For RT, select one segment by incident power using
// weighted reservoir sampling. The no-shadow case always uses the exact sum.
struct LocalField {
    total: vec3<f32>,
    selected: vec3<f32>,
    delta: vec3<f32>,
    radius: f32,
    weight: f32,
    sum: f32,
};

fn local_field(p: vec3<f32>, n: vec3<f32>, owner: u32, random: f32) -> LocalField {
    var field: LocalField;
    var u = random;
    for (var i = 0u; i < u32(sources.count.x); i++) {
        let light = sources.lights[i];
        if (u32(light.power.w) == owner) { continue; }
        let delta = light.center_radius.xyz - p;
        let c = incident(light, delta, n);
        let weight = max(c.r, max(c.g, c.b));
        if (weight <= 0.0) { continue; }
        field.total += c;
        field.sum += weight;
        var choose = weight > field.weight;
        if (random >= 0.0) {
            // Condition the same uniform variate on either interval.
            let prob = weight / field.sum;
            choose = u < prob;
            u = select((u - prob) / max(1.0 - prob, 1e-8), u / prob, choose);
        }
        if (choose) {
            field.delta = delta;
            field.radius = light.center_radius.w;
            field.selected = c;
            field.weight = weight;
        }
    }
    return field;
}

fn local_response(base: vec3<f32>, diffuse: f32, flux: vec3<f32>) -> vec3<f32> {
    return base * (1.0 - exp(-3.0 * diffuse * flux));
}
