struct ConvertUniforms {
    ycbcr_col0: vec4<f32>,
    ycbcr_col1: vec4<f32>,
    ycbcr_col2: vec4<f32>,
    ycbcr_off: vec4<f32>,
    video_size: vec2<f32>,
    chroma_size: vec2<f32>,
    chroma_offset: vec2<f32>,
    comp_scale: f32,
    num_planes: u32,
    is_rgb: u32,
    is_nv21: u32,
    is_gray: u32,
    is_uint: u32,
    trc_mode: u32,      // 0=BT1886, 1=sRGB, 2=Linear, 3=PQ, 4=HLG, 5=Gamma22, 6=Gamma28
    eq_gamma: f32,
    src_max_nits: f32,
    deband_enabled: u32,
    deband_threshold: f32,
    deband_range: f32,
    deband_iterations: u32,
    _pad0: u32,
};

@group(0) @binding(0) var<uniform> u: ConvertUniforms;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var plane0_f: texture_2d<f32>;
@group(0) @binding(3) var plane1_f: texture_2d<f32>;
@group(0) @binding(4) var plane2_f: texture_2d<f32>;
@group(0) @binding(5) var plane0_u: texture_2d<u32>;
@group(0) @binding(6) var plane1_u: texture_2d<u32>;
@group(0) @binding(7) var plane2_u: texture_2d<u32>;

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

fn sample_uint_bilinear(tex: texture_2d<u32>, uv: vec2<f32>, dims: vec2<f32>) -> vec2<f32> {
    let coord = clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)) * dims - 0.5;
    let base = floor(coord);
    let frac = coord - base;
    let max_i = vec2<i32>(dims) - vec2<i32>(1, 1);
    let i00 = clamp(vec2<i32>(base), vec2<i32>(0, 0), max_i);
    let i10 = clamp(i00 + vec2<i32>(1, 0), vec2<i32>(0, 0), max_i);
    let i01 = clamp(i00 + vec2<i32>(0, 1), vec2<i32>(0, 0), max_i);
    let i11 = clamp(i00 + vec2<i32>(1, 1), vec2<i32>(0, 0), max_i);

    let v00 = vec2<f32>(textureLoad(tex, i00, 0).xy) / 65535.0;
    let v10 = vec2<f32>(textureLoad(tex, i10, 0).xy) / 65535.0;
    let v01 = vec2<f32>(textureLoad(tex, i01, 0).xy) / 65535.0;
    let v11 = vec2<f32>(textureLoad(tex, i11, 0).xy) / 65535.0;

    let top = mix(v00, v10, frac.x);
    let bot = mix(v01, v11, frac.x);
    return mix(top, bot, frac.y);
}

fn fetch_yuv(uv: vec2<f32>) -> vec3<f32> {
    let cuv = uv + u.chroma_offset / max(u.chroma_size, vec2<f32>(1.0));
    if u.is_uint != 0u {
        let p0 = sample_uint_bilinear(plane0_u, uv, u.video_size).x * u.comp_scale;
        if u.is_gray != 0u {
            return vec3<f32>(p0, 0.5, 0.5);
        }
        if u.num_planes == 2u {
            let p1 = sample_uint_bilinear(plane1_u, cuv, u.chroma_size) * u.comp_scale;
            if u.is_nv21 != 0u {
                return vec3<f32>(p0, p1.y, p1.x);
            }
            return vec3<f32>(p0, p1.x, p1.y);
        }
        let u_val = sample_uint_bilinear(plane1_u, cuv, u.chroma_size).x * u.comp_scale;
        let v_val = sample_uint_bilinear(plane2_u, cuv, u.chroma_size).x * u.comp_scale;
        return vec3<f32>(p0, u_val, v_val);
    }

    if u.is_rgb != 0u {
        return textureSampleLevel(plane0_f, samp, uv, 0.0).rgb * u.comp_scale;
    }
    let y = textureSampleLevel(plane0_f, samp, uv, 0.0).r * u.comp_scale;
    if u.is_gray != 0u || u.num_planes == 1u {
        return vec3<f32>(y, 0.5, 0.5);
    }
    if u.num_planes == 2u {
        let c = textureSampleLevel(plane1_f, samp, cuv, 0.0).rg * u.comp_scale;
        if u.is_nv21 != 0u {
            return vec3<f32>(y, c.y, c.x);
        }
        return vec3<f32>(y, c.x, c.y);
    }
    let cb = textureSampleLevel(plane1_f, samp, cuv, 0.0).r * u.comp_scale;
    let cr = textureSampleLevel(plane2_f, samp, cuv, 0.0).r * u.comp_scale;
    return vec3<f32>(y, cb, cr);
}

fn rand_hash(p: vec2<f32>) -> f32 {
    let h = dot(p, vec2<f32>(12.9898, 78.233));
    return fract(sin(h) * 43758.5453);
}

fn apply_deband(uv: vec2<f32>, center: vec3<f32>) -> vec3<f32> {
    var col = center;
    let thresh = u.deband_threshold / 16384.0;
    let px = 1.0 / max(u.video_size, vec2<f32>(1.0));
    var h = rand_hash(uv * u.video_size);
    for (var i: u32 = 1u; i <= u.deband_iterations; i = i + 1u) {
        let r = u.deband_range * f32(i) * h;
        let angle = h * 6.2831853;
        let d = vec2<f32>(cos(angle), sin(angle)) * r * px;
        let s0 = fetch_yuv(uv + d);
        let s1 = fetch_yuv(uv - d);
        let s2 = fetch_yuv(uv + vec2<f32>(-d.y, d.x));
        let s3 = fetch_yuv(uv + vec2<f32>(d.y, -d.x));
        let avg = (s0 + s1 + s2 + s3) * 0.25;
        let diff = abs(col - avg);
        let w = step(diff, vec3<f32>(thresh));
        col = mix(col, avg, w);
        h = fract(h * 1.6180339 + 0.37);
    }
    return col;
}

fn eotf_srgb(x: vec3<f32>) -> vec3<f32> {
    let lo = x / 12.92;
    let hi = pow(max((x + 0.055) / 1.055, vec3<f32>(0.0)), vec3<f32>(2.4));
    return select(hi, lo, x <= vec3<f32>(0.04045));
}

fn eotf_pq(x: vec3<f32>) -> vec3<f32> {
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let m1_inv = 1.0 / 0.1593017578125;
    let m2_inv = 1.0 / 78.84375;
    let p = pow(clamp(x, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(m2_inv));
    let num = max(p - c1, vec3<f32>(0.0));
    let den = max(c2 - c3 * p, vec3<f32>(1e-6));
    let lin = pow(num / den, vec3<f32>(m1_inv));
    // Normalized to SDR reference white = 203 nits (1.0 = 203 nits, 10000 nits = 49.261)
    return lin * (10000.0 / 203.0);
}

fn eotf_hlg(rgb: vec3<f32>) -> vec3<f32> {
    let a = 0.17883277;
    let b = 0.28466892;
    let c = 0.55991073;
    let e = clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = (e * e) / 3.0;
    let hi = (exp((e - c) / a) + b) / 12.0;
    let scene = select(hi, lo, e <= vec3<f32>(0.5));
    let ys = max(dot(scene, vec3<f32>(0.2627, 0.6780, 0.0593)), 1e-6);
    // HLG OOTF (1000 nits system gamma 1.2, scaled to 203 nits SDR white)
    let ootf = pow(ys, 0.2) * (1000.0 / 203.0);
    return scene * ootf;
}

fn to_linear(rgb: vec3<f32>) -> vec3<f32> {
    let clamped = max(rgb, vec3<f32>(0.0));
    switch u.trc_mode {
        case 1u: { return eotf_srgb(clamped); }
        case 2u: { return clamped; }
        case 3u: { return eotf_pq(clamped); }
        case 4u: { return eotf_hlg(clamped); }
        case 5u: { return pow(clamped, vec3<f32>(2.2)); }
        case 6u: { return pow(clamped, vec3<f32>(2.8)); }
        default: { return pow(clamped, vec3<f32>(2.4)); } // BT.1886
    }
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var raw = fetch_yuv(in.uv);
    if u.deband_enabled != 0u && u.is_rgb == 0u {
        raw = apply_deband(in.uv, raw);
    }

    let mat = mat3x3<f32>(u.ycbcr_col0.xyz, u.ycbcr_col1.xyz, u.ycbcr_col2.xyz);
    let rgb_encoded = mat * raw + u.ycbcr_off.xyz;
    var linear = to_linear(rgb_encoded);
    if abs(u.eq_gamma - 1.0) > 0.001 {
        linear = pow(max(linear, vec3<f32>(0.0)), vec3<f32>(1.0 / max(u.eq_gamma, 0.05)));
    }
    return vec4<f32>(linear, 1.0);
}
