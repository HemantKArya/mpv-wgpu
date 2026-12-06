struct OutputUniforms {
    gamut_col0: vec4<f32>,
    gamut_col1: vec4<f32>,
    gamut_col2: vec4<f32>,
    bg_rgba: vec4<f32>,
    src_uv_rect: vec4<f32>,   // u0, v0, u1, v1
    dst_px_rect: vec4<f32>,   // x0, y0, x1, y1
    target_size: vec2<f32>,
    rotate_steps: u32,        // 0, 1 (90CW), 2 (180), 3 (270CW)
    vflip: u32,
    tonemap_algo: u32,        // 0=Auto/BT2390, 1=BT2390, 2=Spline, 3=Reinhard, 4=Mobius, 5=Hable, 6=Clip
    is_hdr_src: u32,
    is_hdr_dst: u32,          // 0=SDR(sRGB/BT1886), 1=ExtendedLinear, 2=PQ
    src_peak: f32,            // in units of 203 nits (1.0 = 203 nits)
    dst_peak: f32,
    dither_depth: f32,        // 0 = disabled, 8.0, 10.0, 16.0
    has_icc_lut: u32,
    has_frame: u32,
};

struct PeakUniforms {
    detected_peak: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var<uniform> u: OutputUniforms;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var linear_tex: texture_2d<f32>;
@group(0) @binding(3) var icc_lut: texture_3d<f32>;
@group(0) @binding(4) var<uniform> peak_u: PeakUniforms;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) px: vec2<f32>,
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
    let uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    out.px = uv * u.target_size;
    return out;
}

fn oetf_pq_scalar(x: f32) -> f32 {
    let lin = clamp(x * (203.0 / 10000.0), 0.0, 1.0);
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let p = pow(lin, m1);
    return pow((c1 + c2 * p) / (1.0 + c3 * p), m2);
}

fn eotf_pq_scalar(x: f32) -> f32 {
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let m1_inv = 1.0 / 0.1593017578125;
    let m2_inv = 1.0 / 78.84375;
    let p = pow(clamp(x, 0.0, 1.0), m2_inv);
    let num = max(p - c1, 0.0);
    let den = max(c2 - c3 * p, 1e-6);
    return pow(num / den, m1_inv) * (10000.0 / 203.0);
}

fn bt2390_eetf(v: f32, src_peak: f32, dst_peak: f32) -> f32 {
    if src_peak <= dst_peak || v <= 0.0 {
        return max(v, 0.0);
    }
    let src_pq = max(oetf_pq_scalar(src_peak), 1e-5);
    let dst_pq = oetf_pq_scalar(dst_peak);
    let v_pq = oetf_pq_scalar(v);
    let e = clamp(v_pq / src_pq, 0.0, 1.0);
    let max_lum = clamp(dst_pq / src_pq, 0.0, 1.0);
    let ks = max(1.5 * max_lum - 0.5, 0.0);
    if e < ks {
        return v;
    }
    let t = (e - ks) / max(1.0 - ks, 1e-5);
    let t2 = t * t;
    let t3 = t2 * t;
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let p = h00 * ks + h10 * (1.0 - ks) + h01 * max_lum;
    return eotf_pq_scalar(p * src_pq);
}

fn hable_curve(x: f32) -> f32 {
    let a = 0.15;
    let b = 0.50;
    let c = 0.10;
    let d = 0.20;
    let e = 0.02;
    let f = 0.30;
    return ((x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f)) - e / f;
}

fn tonemap_luma(luma: f32, src_peak: f32, dst_peak: f32) -> f32 {
    if luma <= 0.0 || src_peak <= dst_peak {
        return max(luma, 0.0);
    }
    switch u.tonemap_algo {
        case 6u: { // Clip
            return min(luma, dst_peak);
        }
        case 3u: { // Reinhard
            let k = dst_peak / max(src_peak - dst_peak, 1e-4);
            return (luma * (1.0 + luma / (src_peak * src_peak))) / (1.0 + luma / dst_peak);
        }
        case 4u: { // Mobius
            let j = 0.3 * dst_peak;
            if luma <= j {
                return luma;
            }
            let a = -j * j * (src_peak - dst_peak) / max((j * j - 2.0 * j * src_peak + src_peak * dst_peak), 1e-5);
            let b = (j * j - 2.0 * j * dst_peak + src_peak * dst_peak) / max(src_peak - dst_peak, 1e-5);
            return (b * luma + a) / (luma + a);
        }
        case 5u: { // Hable
            let w = hable_curve(src_peak);
            return dst_peak * hable_curve(luma) / max(w, 1e-5);
        }
        default: { // BT.2390 / Spline
            return bt2390_eetf(luma, src_peak, dst_peak);
        }
    }
}

fn apply_tonemap(rgb: vec3<f32>) -> vec3<f32> {
    let eff_src_peak = select(u.src_peak, max(peak_u.detected_peak, 1.0), peak_u.detected_peak > 0.5);
    if u.is_hdr_src == 0u || eff_src_peak <= u.dst_peak {
        return rgb;
    }
    let luma = max(dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722)), 1e-6);
    let new_luma = tonemap_luma(luma, eff_src_peak, u.dst_peak);
    var mapped = rgb * (new_luma / luma);
    // Soft roll-off if individual channel exceeds dst_peak
    let max_c = max(max(mapped.r, mapped.g), mapped.b);
    if max_c > u.dst_peak {
        let compressed = tonemap_luma(max_c, eff_src_peak, u.dst_peak);
        mapped = mix(mapped, vec3<f32>(new_luma), clamp((max_c - u.dst_peak) / max_c, 0.0, 0.5));
        mapped = min(mapped, vec3<f32>(max(compressed, u.dst_peak)));
    }
    return max(mapped, vec3<f32>(0.0));
}

fn oetf_srgb(x: vec3<f32>) -> vec3<f32> {
    let lo = x * 12.92;
    let hi = 1.055 * pow(max(x, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, x <= vec3<f32>(0.0031308));
}

fn oetf_pq(x: vec3<f32>) -> vec3<f32> {
    let lin = clamp(x * (203.0 / 10000.0), vec3<f32>(0.0), vec3<f32>(1.0));
    let m1 = 0.1593017578125;
    let m2 = 78.84375;
    let c1 = 0.8359375;
    let c2 = 18.8515625;
    let c3 = 18.6875;
    let p = pow(lin, vec3<f32>(m1));
    return pow((c1 + c2 * p) / (1.0 + c3 * p), vec3<f32>(m2));
}

fn triangular_dither(px: vec2<f32>) -> f32 {
    // Low-discrepancy Roberts R2 quasirandom blue-noise-like triangular dither
    let r1 = fract(dot(px, vec2<f32>(0.754877666, 0.569840291)));
    let r2 = fract(dot(px + vec2<f32>(17.0, 31.0), vec2<f32>(0.324717957, 0.682327804)));
    return (r1 + r2) - 1.0;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if u.has_frame == 0u {
        return u.bg_rgba;
    }

    if in.px.x < u.dst_px_rect.x || in.px.y < u.dst_px_rect.y ||
       in.px.x >= u.dst_px_rect.z || in.px.y >= u.dst_px_rect.w {
        return u.bg_rgba;
    }

    let dst_span = max(u.dst_px_rect.zw - u.dst_px_rect.xy, vec2<f32>(1.0));
    var norm = (in.px - u.dst_px_rect.xy) / dst_span;

    if u.vflip != 0u {
        norm.y = 1.0 - norm.y;
    }

    switch u.rotate_steps {
        case 1u: { norm = vec2<f32>(norm.y, 1.0 - norm.x); }
        case 2u: { norm = vec2<f32>(1.0 - norm.x, 1.0 - norm.y); }
        case 3u: { norm = vec2<f32>(1.0 - norm.y, norm.x); }
        default: {}
    }

    let uv = mix(u.src_uv_rect.xy, u.src_uv_rect.zw, norm);
    var rgb = textureSampleLevel(linear_tex, samp, uv, 0.0).rgb;

    let gamut_mat = mat3x3<f32>(u.gamut_col0.xyz, u.gamut_col1.xyz, u.gamut_col2.xyz);
    rgb = max(gamut_mat * rgb, vec3<f32>(0.0));
    rgb = apply_tonemap(rgb);

    if u.has_icc_lut != 0u {
        let lut_coord = clamp(oetf_srgb(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0))), vec3<f32>(0.0), vec3<f32>(1.0));
        let mapped = textureSampleLevel(icc_lut, samp, lut_coord, 0.0).rgb;
        rgb = mapped;
    }

    var encoded: vec3<f32>;
    if u.is_hdr_dst == 1u {
        encoded = rgb; // Extended linear swapchain (1.0 = SDR white)
    } else if u.is_hdr_dst == 2u {
        encoded = oetf_pq(rgb);
    } else {
        encoded = oetf_srgb(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)));
    }

    if u.dither_depth > 0.5 && u.is_hdr_dst != 1u {
        let levels = pow(2.0, u.dither_depth) - 1.0;
        let noise = triangular_dither(in.px) / levels;
        encoded = clamp(encoded + vec3<f32>(noise), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    return vec4<f32>(encoded, 1.0);
}
