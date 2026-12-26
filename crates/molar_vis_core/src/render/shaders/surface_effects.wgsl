// The same visible-surface mask is generated from raster fragments or center rays.
// Owner zero denotes background. Only a different, nearer owner can draw ink here.
@group(0) @binding(0) var visible: texture_2d<u32>;
@group(0) @binding(1) var<uniform> settings: vec4<u32>; // max radius, SSAA, transparent background or depth ink style, sRGB target
@group(0) @binding(2) var blur_input: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;
@group(0) @binding(5) var<storage, read> outlines: array<u32>; // RGB8, width

fn ink(style: u32) -> vec4<f32> {
    let rgb = unpack4x8unorm(style).rgb;
    if (settings.w == 0u) { return vec4<f32>(rgb, 1.0); }
    let linear = select(pow((rgb + 0.055) / 1.055, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
    return vec4<f32>(linear, 1.0);
}

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let v = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(v * 2.0 - 1.0, 0.0, 1.0);
}

fn sample_mask(p: vec2<i32>) -> vec2<u32> {
    let limit = vec2<i32>(textureDimensions(visible)) - 1;
    return textureLoad(visible, clamp(p, vec2<i32>(0), limit), 0).xy;
}

fn offset(i: u32, radius: i32) -> vec2<i32> {
    let dirs = array<vec2<i32>, 8>(
        vec2<i32>(1,0), vec2<i32>(-1,0), vec2<i32>(0,1), vec2<i32>(0,-1),
        vec2<i32>(1,1), vec2<i32>(1,-1), vec2<i32>(-1,1), vec2<i32>(-1,-1));
    return dirs[i] * select(radius, i32(round(f32(radius) * 0.707107)), i >= 4u);
}

// A single opaque representation already has a complete coverage mask.
@group(0) @binding(3) var depth: texture_depth_2d;
@fragment
fn fs_depth_ink(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(pos.xy);
    if (textureLoad(depth, p, 0) < 1.0) { discard; }
    let limit = vec2<i32>(textureDimensions(depth)) - 1;
    for (var r = i32(settings.x); r > 0; r -= i32(settings.y)) {
        for (var i = 0u; i < 8u; i++) {
            let q = clamp(p + offset(i, r), vec2<i32>(0), limit);
            if (textureLoad(depth, q, 0) < 1.0) { return ink(settings.z); }
        }
    }
    discard;
}

fn stroke(p: vec2<i32>, center: u32) -> u32 {
    let owner = center >> 16u;
    var best_depth = select(center & 65535u, 65536u, owner == 0u);
    var style = 0u;
    // At intersecting strokes the frontmost eligible representation wins.
    for (var radius = i32(settings.x); radius > 0; radius -= i32(settings.y)) {
        for (var i = 0u; i < 8u; i++) {
            let neighbor = sample_mask(p + offset(i, radius)).x;
            let other = neighbor >> 16u;
            let z = neighbor & 65535u;
            if (other != 0u && other != owner && z < best_depth) {
                let candidate = outlines[other - 1u];
                if ((candidate >> 24u) * settings.y >= u32(radius)) {
                    best_depth = z;
                    style = candidate;
                }
            }
        }
    }
    return style;
}

@fragment
fn fs_ink(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(pos.xy);
    let center = sample_mask(p);
    let style = stroke(p, center.x);
    if (style != 0u) { return ink(style); }
    // With glow disabled there are only reflected contributions in the mask.
    if (center.y == 0u) { discard; }
    return vec4<f32>(unpack4x8unorm(center.y).rgb, 0.0);
}

// A separable Gaussian spreads the light from visible glowing surfaces. RGB stores
// tint times intensity and alpha stores intensity, independent of luminance.
fn radiance(p: vec2<i32>) -> vec4<f32> {
    let source = unpack4x8unorm(sample_mask(p).y);
    return vec4<f32>(source.rgb, 1.0) * (8.0 * source.a);
}

// Average every covered sample into two-output-pixel blocks before blurring.
// Thin lines contribute even when they fall between the low-resolution centers.
@fragment
fn fs_reduce(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let n = 2 * i32(settings.y);
    let p = vec2<i32>(pos.xy) * n;
    var sum = vec4<f32>(0.0);
    for (var y = 0; y < n; y++) {
        for (var x = 0; x < n; x++) {
            sum += radiance(p + vec2<i32>(x, y));
        }
    }
    return sum / f32(n * n);
}

fn blur(p: vec2<i32>, axis: vec2<i32>) -> vec4<f32> {
    let high = vec2<i32>(textureDimensions(blur_input)) - 1;
    var sum = textureLoad(blur_input, p, 0);
    var weight = 1.0;
    for (var i = 1; i <= 6; i++) {
        let w = exp(-0.08 * f32(i * i));
        sum += w * (textureLoad(blur_input, max(p - axis * i, vec2<i32>(0)), 0)
                  + textureLoad(blur_input, min(p + axis * i, high), 0));
        weight += 2.0 * w;
    }
    return sum / weight;
}

@fragment
fn fs_horizontal(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return blur(vec2<i32>(pos.xy), vec2<i32>(1, 0));
}

@fragment
fn fs_vertical(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return blur(vec2<i32>(pos.xy), vec2<i32>(0, 1));
}

@fragment
fn fs_light(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(pos.xy);
    let center = sample_mask(p);
    let style = stroke(p, center.x);
    if (style != 0u) { return ink(style); }
    let extent = textureDimensions(blur_input) * (2u * settings.y);
    let glow = textureSampleLevel(blur_input, linear_sampler, pos.xy / vec2<f32>(extent), 0.0);
    let stored = unpack4x8unorm(center.y);
    let reflected = select(vec3<f32>(0.0), stored.rgb, stored.a == 0.0);
    let core = 8.0 * stored.a;
    if (glow.a + core < 0.001) { return vec4<f32>(reflected, 0.0); }
    let tint = (glow.rgb + stored.rgb * core) / (glow.a + core);
    let hue = tint / max(0.25, max(tint.r, max(tint.g, tint.b)));
    let hot = mix(hue, vec3<f32>(1.0), 0.40 * (1.0 - exp(-core)));
    let opacity = 1.0 - exp(-0.50 * core);
    let halo = 1.0 - exp(-0.60 * glow.a);
    // Tint only the source itself. With premultiplied blending, zero alpha
    // adds the halo without dimming a bright surface or its reflected light.
    // Empty pixels in a transparent export need coverage for the halo.
    let coverage = select(opacity, halo, settings.z != 0u && center.x == 0u);
    let rgb = reflected + hot * opacity + hue * halo * (1.0 - opacity);
    return vec4<f32>(rgb, coverage);
}
