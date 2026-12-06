struct PeakResult {
    detected_peak: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(0) @binding(0) var lin_tex: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> peak_out: PeakResult;

var<workgroup> wg_max: array<f32, 256>;

@compute @workgroup_size(16, 16, 1)
fn cs_main(
    @builtin(local_invocation_id) lid: vec3<u32>,
    @builtin(local_invocation_index) lidx: u32,
) {
    let dims = textureDimensions(lin_tex);
    var local_peak = 0.0;

    // Strided 16x16 grid across the linear-light frame computes scene peak cheaply
    var y = lid.y;
    while y < dims.y {
        var x = lid.x;
        while x < dims.x {
            let rgb = textureLoad(lin_tex, vec2<i32>(i32(x), i32(y)), 0).rgb;
            let max_c = max(max(rgb.r, rgb.g), rgb.b);
            local_peak = max(local_peak, max_c);
            x += 16u * max(dims.x / 128u, 1u);
        }
        y += 16u * max(dims.y / 128u, 1u);
    }

    wg_max[lidx] = local_peak;
    workgroupBarrier();

    var stride = 128u;
    while stride > 0u {
        if lidx < stride {
            wg_max[lidx] = max(wg_max[lidx], wg_max[lidx + stride]);
        }
        workgroupBarrier();
        stride >>= 1u;
    }

    if lidx == 0u {
        let frame_peak = clamp(wg_max[0], 1.0, 49.26); // 1.0 = 203 nits, 49.26 ~= 10000 nits
        let prev = peak_out.detected_peak;
        if prev <= 0.5 {
            peak_out.detected_peak = frame_peak;
        } else {
            // Smooth exponential adaptation avoids frame-to-frame brightness flicker
            peak_out.detected_peak = mix(prev, frame_peak, 0.15);
        }
    }
}
