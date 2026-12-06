struct InterpUniforms {
    factor: f32, // 0.0 = prev frame, 1.0 = curr frame
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var<uniform> u: InterpUniforms;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var prev_tex: texture_2d<f32>;
@group(0) @binding(3) var curr_tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> VsOut {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    var out: VsOut;
    let p = pos[vid];
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let a = textureSampleLevel(prev_tex, samp, in.uv, 0.0);
    let b = textureSampleLevel(curr_tex, samp, in.uv, 0.0);
    let t = clamp(u.factor, 0.0, 1.0);
    return mix(a, b, t);
}
