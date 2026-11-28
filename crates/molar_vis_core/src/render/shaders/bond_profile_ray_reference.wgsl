// Test oracle in molecular coordinates. Evaluate the swept sphere at the
// minimizing parameter, then bracket crossings along the ray by sampling.
// This path shares neither the ray polynomial nor its roots with the renderer.
fn reference_field(point: vec3<f32>, length_axis: f32, r: vec2<f32>, neck: f32,
                   smoothing: f32, shift: vec3<f32>) -> f32 {
    let left = point.x <= length_axis * 0.5;
    let radius = select(r.y, r.x, left);
    let z = select(length_axis - point.x, point.x, left);
    let tip = sqrt(radius * radius - pow(max(neck - length(shift), 0.0), 2.0));
    let w = mix(min(tip, length_axis * 0.5), length_axis * 0.5, smoothing);
    let y = vec3<f32>(0.0, point.yz);
    if (z >= w) { return length(y - shift) - neck; }
    let h = w * w + dot(shift, shift) + neck * neck - radius * radius + 2.0 * dot(y - shift, shift);
    let b = w * (z - w);
    let v = clamp(-b / max(h, 1e-20), 0.0, 1.0);
    let center = vec3<f32>(w * (1.0 - v), 0.0, 0.0) + (1.0 - v * v) * shift;
    let radius2 = mix(neck * neck, radius * radius, v * v) - dot(shift, shift) * v * v * (1.0 - v * v);
    let side = length(vec3<f32>(z, point.yz) - center) - sqrt(max(0.0, radius2));
    let cap = -(h + b) / length(vec3<f32>(w, 2.0 * shift.yz));
    return max(cap, side);
}
fn reference_ray(ro: vec3<f32>, rd: vec3<f32>, neck: f32, shift: vec3<f32>,
                 smoothing: f32, exit_inside: bool) -> f32 {
    let radii = vec2<f32>(0.0425, 0.038);
    let inside = reference_field(ro, 0.15, radii, neck, smoothing, shift) < 0.0;
    if (inside && !exit_inside) { return -1.0; }
    for (var i = 1u; i<=512u; i++) {
        var hi = f32(i) * 0.0005;
        if ((reference_field(ro + hi * rd, 0.15, radii, neck, smoothing, shift)<0.0) == inside) { continue; }
        var lo = hi - 0.0005;
        for (var j = 0u; j<15u; j++) {
            let mid = 0.5 * (lo + hi);
            if ((reference_field(ro + mid * rd, 0.15, radii, neck, smoothing, shift)<0.0) == inside) { lo = mid; }
            else { hi = mid; }
        }
        return (lo + hi) * 0.5;
    }
    return -1.0;
}
