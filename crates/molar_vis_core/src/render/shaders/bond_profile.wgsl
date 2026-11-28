// A flare is the envelope of spheres between a strand waist and an atom.
// v=0 is the waist, v=1 is the atom. In waist coordinates the sphere's
// power at p is C + 2 B v + A v². The exposed surface satisfies A*C=B²
// with v=-B/A in [0,1]. A is constant for central bonds and linear for
// offset strands, giving respectively a quadratic or cubic ray equation.
fn bond_profile_enabled(profile: vec4<f32>) -> bool {
    return profile.y > 0.0 && profile.w > 0.0 && profile.z > profile.x;
}
fn bond_profile_atom_radii(len: f32, profile: vec4<f32>) -> vec2<f32> {
    return vec2<f32>(length(profile.xy), length(vec2<f32>(len - profile.z, profile.w)));
}

struct BondEnd {
    axis: vec3<f32>,        // From the atom towards the waist.
    waist: f32,             // Axial distance from the atom to the waist.
    shift: vec3<f32>,       // Lateral displacement of the parallel strand.
    neck: f32,
    power: f32,             // Constant part of A at the waist center.
}
fn bond_end(axis: vec3<f32>, half_length: f32, radius: f32, neck: f32,
            smoothing: f32, shift: vec3<f32>) -> BondEnd {
    let near_side = max(0.0, neck - length(shift));
    let tip = sqrt(max(0.0, radius * radius - near_side * near_side));
    let waist = mix(min(tip, half_length), half_length, smoothing);
    return BondEnd(axis, waist, shift, neck,
        waist * waist + dot(shift, shift) + (neck - radius) * (neck + radius));
}

// Use a relative implicit residual for containment and its surface normal for shading.
// The tangent plane at v=1 closes the flare inside the separately rendered atom.
fn bond_end_surface(p: vec3<f32>, end: BondEnd) -> vec4<f32> {
    let z = dot(p, end.axis);
    let radial = p - z * end.axis;
    if (z >= 0.0) {
        return vec4<f32>(dot(radial, radial) - end.neck * end.neck, radial);
    }
    let a = end.power + 2.0 * dot(p, end.shift);
    let b = end.waist * z;
    let v = clamp(-b / max(a, 1e-20), 0.0, 1.0);
    let direction = p + v * (end.waist * end.axis + v * end.shift);
    let surface = dot(p, p) - end.neck * end.neck + v * (2.0 * b + a * v);
    let cut = -(a + b);
    if (cut > surface) {
        return vec4<f32>(cut, -end.waist * end.axis - 2.0 * end.shift);
    }
    return vec4<f32>(surface, direction);
}
fn bond_surface(p: vec3<f32>, base: vec3<f32>, axis: vec3<f32>, len: f32,
                neck: f32, profile: vec4<f32>, smoothing: f32, shift: vec3<f32>) -> vec4<f32> {
    let radii = bond_profile_atom_radii(len, profile);
    let left = dot(p - base, axis) <= 0.5 * len;
    let inward = select(-axis, axis, left);
    let atom = select(base + len * axis, base, left);
    let end = bond_end(inward, 0.5 * len, select(radii.y, radii.x, left), neck, smoothing, shift);
    return bond_end_surface(p - atom - shift - end.waist * inward, end);
}
fn bond_profile_normal(p: vec3<f32>, base: vec3<f32>, axis: vec3<f32>, len: f32,
    neck: f32, profile: vec4<f32>, smoothing: f32, shift: vec3<f32>) -> vec3<f32> {
    return normalize(bond_surface(p, base, axis, len, neck, profile, smoothing, shift).yzw);
}
fn bond_profile_containment(p: vec3<f32>, base: vec3<f32>, axis: vec3<f32>, len: f32,
    neck: f32, profile: vec4<f32>, smoothing: f32, shift: vec3<f32>) -> f32 {
    return bond_surface(p, base, axis, len, neck, profile, smoothing, shift).x / (neck * neck);
}

const BOND_NO_ROOT: f32 = 1e20;
fn bond_quadratic(a: f32, b: f32, c: f32) -> vec2<f32> {
    if (abs(a) <= 1e-7 * max(abs(b), abs(c))) {
        if (abs(b) > 1e-20) { return vec2<f32>(-c / b, BOND_NO_ROOT); }
        return vec2<f32>(BOND_NO_ROOT);
    }
    if (a == 0.0) { return vec2<f32>(BOND_NO_ROOT); }
    let disc = b * b - 4.0 * a * c;
    if (disc < 0.0) { return vec2<f32>(BOND_NO_ROOT); }
    let q = -0.5 * (b + select(-sqrt(disc), sqrt(disc), b >= 0.0));
    if (q == 0.0) { return vec2<f32>(0.0, BOND_NO_ROOT); }
    return vec2<f32>(q / a, c / q);
}
fn bond_roots(coeff: vec4<f32>) -> vec3<f32> {
    let scale = max(max(abs(coeff.x), abs(coeff.y)), max(abs(coeff.z), abs(coeff.w)));
    let k = coeff / max(scale, 1e-30);
    if (abs(k.x) <= 1e-7) { return vec3<f32>(bond_quadratic(k.y, k.z, k.w), BOND_NO_ROOT); }

    // Solve in y=a*t, so a nearly quadratic polynomial cannot overflow Cardano's
    // discriminant. Deflate using the root furthest from zero to retain small roots.
    let center = -k.y / 3.0;
    let p = k.x * k.z / 3.0 - center * center;
    let q = center * center * center - 0.5 * k.x * (center * k.z + k.x * k.w);
    // q is minus half the constant term after y = center + x.
    let disc = q * q + p * p * p;
    var root: f32;
    if (disc >= 0.0) {
        let term = abs(q) + sqrt(disc);
        let u = select(-1.0, 1.0, q >= 0.0) * pow(term, 1.0 / 3.0);
        root = center + u;
        if (u != 0.0) { root -= p / u; }
    } else {
        let r = sqrt(-p);
        let angle = acos(clamp(q / (r * r * r), -1.0, 1.0)) / 3.0;
        let hi = center + 2.0 * r * cos(angle);
        let lo = center + 2.0 * r * cos(angle + 2.09439510239);
        root = select(lo, hi, abs(hi) >= abs(lo));
    }
    root /= k.x;
    if (root == 0.0) { return vec3<f32>(0.0, bond_quadratic(k.x, k.y, k.z)); }
    let product = -k.w / root;
    return vec3<f32>(root, bond_quadratic(k.x, (product - k.z) / root, product));
}

fn bond_candidate(best: vec4<f32>, t: f32, normal: vec3<f32>, rd: vec3<f32>,
                  lower: f32, exit_inside: bool) -> vec4<f32> {
    if (t <= lower || t >= best.x || abs(t) > 1.00001) { return best; }
    if (!exit_inside && dot(normal, rd) > 1e-7) { return best; }
    return vec4<f32>(t, normal);
}
fn bond_hit_end(previous: vec4<f32>, p: vec3<f32>, rd: vec3<f32>, end: BondEnd,
                lower: f32, exit_inside: bool) -> vec4<f32> {
    var best = previous;
    let a = end.power + 2.0 * dot(p, end.shift);
    let da = 2.0 * dot(rd, end.shift);
    let b = end.waist * dot(p, end.axis);
    let db = end.waist * dot(rd, end.axis);
    let c = dot(p, p) - end.neck * end.neck;
    let dc = 2.0 * dot(p, rd);

    // Clip to the two tangent planes before evaluating the polynomial. This
    // also skips the opposite flare for rays perpendicular to the bond.
    var lo = max(lower, -1.0);
    var hi = min(best.x, 1.0);
    if (db > 0.0) { hi = min(hi, -b / db); }
    else if (db < 0.0) { lo = max(lo, -b / db); }
    else if (b > 0.0) { return best; }
    let j = a + b;
    let dj = da + db;
    if (dj != 0.0) {
        let t = -j / dj;
        let cap = p + t * rd + end.waist * end.axis + end.shift;
        let radius2 = end.waist * end.waist + dot(end.shift, end.shift) + end.neck * end.neck - end.power;
        if (t >= lo && t <= hi && dot(cap, cap) <= radius2) {
            best = bond_candidate(best, t, -end.waist * end.axis - 2.0 * end.shift, rd, lower, exit_inside);
        }
        if (dj > 0.0) { lo = max(lo, t); } else { hi = min(hi, t); }
    } else if (j < 0.0) { return best; }
    if (lo > hi) { return best; }

    let roots = bond_roots(vec4<f32>(da, a + da * dc - db * db,
        a * dc + da * c - 2.0 * b * db, a * c - b * b));
    for (var i = 0u; i < 3u; i++) {
        let t = roots[i];
        if (t < lo - 2e-6 || t > hi + 2e-6 || t >= best.x) { continue; }
        let v = clamp(-(b + t * db) / max(a + t * da, 1e-20), 0.0, 1.0);
        best = bond_candidate(best, t, p + t * rd + v * (end.waist * end.axis + v * end.shift), rd, lower, exit_inside);
    }
    return best;
}
fn bond_profile_ray(base: vec3<f32>, axis: vec3<f32>, len: f32, neck: f32,
    profile: vec4<f32>, smoothing: f32, shift: vec3<f32>, ro: vec3<f32>, rd: vec3<f32>, exit_inside: bool) -> vec4<f32> {
    let radii = bond_profile_atom_radii(len, profile);
    let extent = 0.5 * len + max(radii.x, radii.y) + length(shift);
    let from_mid = (ro - base) - 0.5 * len * axis;
    let anchor = -dot(from_mid, rd);
    let p = (from_mid + anchor * rd) / extent;
    if (dot(p, p) > 1.0 || anchor + extent <= 1e-5) { return vec4<f32>(-1.0, 0.0, 0.0, 0.0); }
    let lower = (1e-5 - anchor) / extent;
    if (!exit_inside && lower >= -1.0 && bond_profile_containment(ro, base, axis, len, neck, profile, smoothing, shift) < -1e-5) {
        return vec4<f32>(-1.0, 0.0, 0.0, 0.0);
    }
    let half = 0.5 * len / extent;
    let lane = shift / extent;
    let radius = neck / extent;
    let left = bond_end(axis, half, radii.x / extent, radius, smoothing, lane);
    let right = bond_end(-axis, half, radii.y / extent, radius, smoothing, lane);
    let z = dot(p, axis);
    let dz = dot(rd, axis);
    let radial = p - lane - z * axis;
    let dr = rd - dz * axis;
    var best = vec4<f32>(BOND_NO_ROOT, 0.0, 0.0, 0.0);
    let wall = bond_quadratic(dot(dr, dr), 2.0 * dot(radial, dr), dot(radial, radial) - radius * radius);
    for (var i = 0u; i < 2u; i++) {
        let t = wall[i];
        let h = z + t * dz;
        if (h >= left.waist - half && h <= half - right.waist) {
            best = bond_candidate(best, t, radial + t * dr, rd, lower, exit_inside);
        }
    }
    best = bond_hit_end(best, p - lane + (half - left.waist) * axis, rd, left, lower, exit_inside);
    best = bond_hit_end(best, p - lane - (half - right.waist) * axis, rd, right, lower, exit_inside);
    if (best.x == BOND_NO_ROOT) { return vec4<f32>(-1.0, 0.0, 0.0, 0.0); }
    return vec4<f32>(anchor + best.x * extent, normalize(best.yzw));
}
