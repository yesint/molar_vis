// One output texel stores 32 horizontal coverage samples from the depth-tested mask.
@group(0) @binding(0) var coverage: texture_2d<f32>;

@vertex
fn vs_main(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let vertices = array(vec2<f32>(-1, -1), vec2<f32>(3, -1), vec2<f32>(-1, 3));
    return vec4<f32>(vertices[vertex], 0, 1);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) u32 {
    let x = u32(pos.x) * 32u;
    let count = min(32u, textureDimensions(coverage).x - x);
    var word = 0u;
    for (var bit = 0u; bit < count; bit++) {
        let pixel = textureLoad(coverage, vec2<u32>(x + bit, u32(pos.y)), 0).r;
        word |= u32(pixel < 1.0) << bit;
    }
    return word;
}
