struct ScaleUniforms {
    src_size: vec2<f32>,
    dst_size: vec2<f32>,
    axis: vec2<f32>,   // (1, 0) for horizontal, (0, 1) for vertical
    algo: u32,         // 1=Bicubic(Catmull-Rom), 2=Mitchell, 3=Lanczos3
    _pad: u32,
};

@group(0) @binding(0) var<uniform> u: ScaleUniforms;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var src_tex: texture_2d<f32>;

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

fn cubic_weight(x_in: f32, b: f32, c: f32) -> f32 {
    let x = abs(x_in);
    let x2 = x * x;
    let x3 = x2 * x;
    if x < 1.0 {
        return ((12.0 - 9.0 * b - 6.0 * c) * x3 + (-18.0 + 12.0 * b + 6.0 * c) * x2 + (6.0 - 2.0 * b)) / 6.0;
    } else if x < 2.0 {
        return ((-b - 6.0 * c) * x3 + (6.0 * b + 30.0 * c) * x2 + (-12.0 * b - 48.0 * c) * x + (8.0 * b + 24.0 * c)) / 6.0;
    }
    return 0.0;
}

fn sinc(x: f32) -> f32 {
    if abs(x) < 1e-5 {
        return 1.0;
    }
    let px = 3.14159265359 * x;
    return sin(px) / px;
}

fn lanczos3_weight(x_in: f32) -> f32 {
    let x = abs(x_in);
    if x >= 3.0 {
        return 0.0;
    }
    return sinc(x) * sinc(x / 3.0);
}

fn eval_kernel(x: f32) -> f32 {
    switch u.algo {
        case 2u: { return cubic_weight(x, 1.0 / 3.0, 1.0 / 3.0); } // Mitchell
        case 3u: { return lanczos3_weight(x); }
        default: { return cubic_weight(x, 0.0, 0.5); } // Catmull-Rom
    }
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let src_dim = dot(u.src_size, u.axis);
    let dst_dim = dot(u.dst_size, u.axis);
    let support = select(2.0, 3.0, u.algo == 3u);
    let inv_scale = min(dst_dim / max(src_dim, 1.0), 1.0);
    let radius = support / inv_scale;

    let texel_pos = dot(in.uv * u.src_size, u.axis) - 0.5;
    let center = floor(texel_pos);
    let min_tap = i32(ceil(texel_pos - radius));
    let max_tap = i32(floor(texel_pos + radius));

    var sum = vec4<f32>(0.0);
    var wsum = 0.0;

    let base_uv = in.uv * (vec2<f32>(1.0) - u.axis);
    let inv_src_dim = 1.0 / max(src_dim, 1.0);

    for (var t: i32 = min_tap; t <= max_tap; t = t + 1) {
        let w = eval_kernel((f32(t) - texel_pos) * inv_scale);
        let coord = clamp((f32(t) + 0.5) * inv_src_dim, 0.0, 1.0);
        let sample_uv = base_uv + u.axis * coord;
        sum += textureSampleLevel(src_tex, samp, sample_uv, 0.0) * w;
        wsum += w;
    }

    if abs(wsum) > 1e-5 {
        return max(sum / wsum, vec4<f32>(0.0));
    }
    return textureSampleLevel(src_tex, samp, in.uv, 0.0);
}
