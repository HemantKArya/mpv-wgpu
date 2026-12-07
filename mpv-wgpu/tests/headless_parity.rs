use std::sync::Arc;

use mpv_wgpu::ffi::*;
use mpv_wgpu::*;

fn make_headless_renderer() -> MpvWgpuRenderer {
    let cfg = MpvWgpuConfig {
        allow_software: true,
        ..Default::default()
    };
    let surf = MpvWgpuSurfaceDesc::default();
    MpvWgpuRenderer::new_owned(&cfg, &surf).expect("headless wgpu renderer must initialize")
}

fn pq_encode_nits(nits: f32) -> f32 {
    let l = (nits / 10000.0).clamp(0.0, 1.0);
    let m1 = 0.1593017578125f32;
    let m2 = 78.84375f32;
    let c1 = 0.8359375f32;
    let c2 = 18.8515625f32;
    let c3 = 18.6875f32;
    let lm1 = l.powf(m1);
    ((c1 + c2 * lm1) / (1.0 + c3 * lm1)).powf(m2)
}

#[test]
fn test_yuv420p_bt709_color_accuracy() {
    let mut r = make_headless_renderer();
    let w = 64u32;
    let h = 32u32;

    // 4 vertical bars (width 16 each): BT.709 limited-range White, Red, Green, Blue
    // BT.709 limited:
    // White (255,255,255): Y=235, Cb=128, Cr=128
    // Red   (255,  0,  0): Y= 63, Cb=102, Cr=240
    // Green (  0,255,  0): Y=173, Cb= 42, Cr= 26
    // Blue  (  0,  0,255): Y= 32, Cb=240, Cr=118
    let mut y_plane = vec![0u8; (w * h) as usize];
    let mut u_plane = vec![0u8; ((w / 2) * (h / 2)) as usize];
    let mut v_plane = vec![0u8; ((w / 2) * (h / 2)) as usize];

    for y in 0..h {
        for x in 0..w {
            let bar = x / 16;
            let yv = match bar {
                0 => 235,
                1 => 63,
                2 => 173,
                _ => 32,
            };
            y_plane[(y * w + x) as usize] = yv;
        }
    }
    for y in 0..(h / 2) {
        for x in 0..(w / 2) {
            let bar = x / 8;
            let (uv, vv) = match bar {
                0 => (128, 128),
                1 => (102, 240),
                2 => (42, 26),
                _ => (240, 118),
            };
            let idx = (y * (w / 2) + x) as usize;
            u_plane[idx] = uv;
            v_plane[idx] = vv;
        }
    }

    let frame = MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Yuv420p,
        width: w,
        height: h,
        num_planes: 3,
        planes: [y_plane.as_ptr(), u_plane.as_ptr(), v_plane.as_ptr(), std::ptr::null()],
        strides: [w, w / 2, w / 2, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Bt709,
            levels: MpvWgpuColorLevels::Limited,
            primaries: MpvWgpuColorPrimaries::Bt709,
            transfer: MpvWgpuTransfer::Srgb,
            chroma_location: MpvWgpuChromaLoc::Center,
            bit_depth: 8,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    };
    r.upload_frame(&frame).unwrap();

    let params = MpvWgpuRenderParams {
        target_w: w,
        target_h: h,
        dither_depth: 0.0,
        has_frame: true,
        ..Default::default()
    };
    let rgba = r.screenshot_rgba(&params, w, h).unwrap();
    assert_eq!(rgba.len(), (w * h * 4) as usize);

    // Sample centers of each bar on row 16
    let sample = |x: u32| -> [u8; 4] {
        let i = ((16 * w + x) * 4) as usize;
        [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
    };

    let white = sample(8);
    let red = sample(24);
    let green = sample(40);
    let blue = sample(56);

    assert!(white[0] > 248 && white[1] > 248 && white[2] > 248, "white={white:?}");
    assert!(red[0] > 245 && red[1] < 10 && red[2] < 10, "red={red:?}");
    assert!(green[0] < 10 && green[1] > 245 && green[2] < 10, "green={green:?}");
    assert!(blue[0] < 10 && blue[1] < 10 && blue[2] > 245, "blue={blue:?}");
}

#[test]
fn test_nv12_unaligned_stride() {
    let mut r = make_headless_renderer();
    let w = 300u32;
    let h = 180u32;
    let stride_y = 320u32; // intentionally padded & non-256 aligned
    let stride_uv = 320u32;

    let y_plane = vec![126u8; (stride_y * h) as usize];
    let mut uv_plane = vec![128u8; (stride_uv * (h / 2)) as usize];
    for row in 0..(h / 2) {
        for col in 0..(w / 2) {
            let idx = (row * stride_uv + col * 2) as usize;
            uv_plane[idx] = 80;      // Cb
            uv_plane[idx + 1] = 200; // Cr -> warm reddish tint
        }
    }

    let frame = MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Nv12,
        width: w,
        height: h,
        num_planes: 2,
        planes: [y_plane.as_ptr(), uv_plane.as_ptr(), std::ptr::null(), std::ptr::null()],
        strides: [stride_y, stride_uv, 0, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Bt709,
            levels: MpvWgpuColorLevels::Limited,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    };
    r.upload_frame(&frame).unwrap();

    let params = MpvWgpuRenderParams {
        target_w: w,
        target_h: h,
        has_frame: true,
        ..Default::default()
    };
    let rgba = r.screenshot_rgba(&params, w, h).unwrap();
    let center = ((90 * w + 150) * 4) as usize;
    assert!(rgba[center] > rgba[center + 1] + 40, "Expected warm red tint in NV12: {:?}", &rgba[center..center + 4]);
}

#[test]
fn test_p010_and_yuv420p10_hdr_pq_tonemap() {
    let mut r = make_headless_renderer();
    let w = 64u32;
    let h = 32u32;

    // Left half: 100 nits white; Right half: 4000 nits white (PQ)
    let pq_100 = pq_encode_nits(100.0);
    let pq_4000 = pq_encode_nits(4000.0);
    let y_100 = ((16.0 + 219.0 * pq_100) * 4.0).round() as u16;
    let y_4000 = ((16.0 + 219.0 * pq_4000) * 4.0).round() as u16;

    // Test YUV420P10 (LSB-packed 10-bit)
    let mut y_p10 = vec![0u16; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            y_p10[(y * w + x) as usize] = if x < w / 2 { y_100 } else { y_4000 };
        }
    }
    let u_p10 = vec![512u16; ((w / 2) * (h / 2)) as usize];
    let v_p10 = vec![512u16; ((w / 2) * (h / 2)) as usize];

    let frame = MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Yuv420p10,
        width: w,
        height: h,
        num_planes: 3,
        planes: [
            y_p10.as_ptr() as *const u8,
            u_p10.as_ptr() as *const u8,
            v_p10.as_ptr() as *const u8,
            std::ptr::null(),
        ],
        strides: [w * 2, w, w, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Bt2020Ncl,
            levels: MpvWgpuColorLevels::Limited,
            primaries: MpvWgpuColorPrimaries::Bt2020,
            transfer: MpvWgpuTransfer::Pq,
            bit_depth: 10,
            max_luma: 4000.0,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    };
    r.upload_frame(&frame).unwrap();

    for algo in [
        MpvWgpuToneMap::Bt2390,
        MpvWgpuToneMap::Reinhard,
        MpvWgpuToneMap::Hable,
    ] {
        let params = MpvWgpuRenderParams {
            target_w: w,
            target_h: h,
            tone_map: algo,
            dither_depth: 0.0,
            has_frame: true,
            ..Default::default()
        };
        let rgba = r.screenshot_rgba(&params, w, h).unwrap();
        let left = rgba[((16 * w + 16) * 4) as usize];
        let right = rgba[((16 * w + 48) * 4) as usize];
        assert!(
            right > left && left > 80 && right >= 230,
            "algo={algo:?} left={left} right={right}"
        );
    }

    // Also test P010 (MSB-shifted 10-bit)
    let y_p010: Vec<u16> = y_p10.iter().map(|&v| v << 6).collect();
    let uv_p010 = vec![512u16 << 6; ((w / 2) * (h / 2) * 2) as usize];
    let p010_frame = MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::P010,
        width: w,
        height: h,
        num_planes: 2,
        planes: [
            y_p010.as_ptr() as *const u8,
            uv_p010.as_ptr() as *const u8,
            std::ptr::null(),
            std::ptr::null(),
        ],
        strides: [w * 2, w * 2, 0, 0],
        color: frame.color,
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    };
    r.upload_frame(&p010_frame).unwrap();
    let rgba_p010 = r
        .screenshot_rgba(
            &MpvWgpuRenderParams {
                target_w: w,
                target_h: h,
                tone_map: MpvWgpuToneMap::Bt2390,
                has_frame: true,
                ..Default::default()
            },
            w,
            h,
        )
        .unwrap();
    let right_p010 = rgba_p010[((16 * w + 48) * 4) as usize];
    assert!(right_p010 >= 230, "P010 right={right_p010}");
}

#[test]
fn test_scalers_and_transforms() {
    let mut r = make_headless_renderer();
    let w = 16u32;
    let h = 16u32;

    // Top-left quadrant white, rest black
    let mut rgba_in = vec![0u8; (w * h * 4) as usize];
    for y in 0..8 {
        for x in 0..8 {
            let i = ((y * w + x) * 4) as usize;
            rgba_in[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
        }
    }

    let frame = MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Rgba8,
        width: w,
        height: h,
        num_planes: 1,
        planes: [rgba_in.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
        strides: [w * 4, 0, 0, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Rgb,
            levels: MpvWgpuColorLevels::Full,
            transfer: MpvWgpuTransfer::Srgb,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    };
    r.upload_frame(&frame).unwrap();

    for algo in [
        MpvWgpuScaleAlgo::Bilinear,
        MpvWgpuScaleAlgo::Bicubic,
        MpvWgpuScaleAlgo::Mitchell,
        MpvWgpuScaleAlgo::Lanczos3,
    ] {
        // Test 90-degree rotation + upscaling to 64x64: top-left moves to top-right
        let params = MpvWgpuRenderParams {
            target_w: 64,
            target_h: 64,
            rotate_deg: 90,
            scale_algo: algo,
            deband: true,
            dither_depth: 0.0,
            has_frame: true,
            ..Default::default()
        };
        let out = r.screenshot_rgba(&params, 64, 64).unwrap();
        let top_left = out[((12 * 64 + 12) * 4) as usize];
        let top_right = out[((12 * 64 + 52) * 4) as usize];
        assert!(
            top_right > 200 && top_left < 30,
            "algo={algo:?} top_left={top_left} top_right={top_right}"
        );
    }
}

#[test]
fn test_osd_libass_and_bgra_compositing() {
    let mut r = make_headless_renderer();
    let w = 64u32;
    let h = 64u32;

    // Black video frame
    let black = vec![0u8; (w * h * 4) as usize];
    r.upload_frame(&MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Rgba8,
        width: w,
        height: h,
        num_planes: 1,
        planes: [black.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
        strides: [w * 4, 0, 0, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Rgb,
            levels: MpvWgpuColorLevels::Full,
            transfer: MpvWgpuTransfer::Srgb,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    })
    .unwrap();

    // Part 0: LIBASS A8 green glyph at (8,8)..(24,24)
    let atlas_a8 = vec![255u8; 16 * 16];
    let quad_a8 = MpvWgpuOsdQuad {
        dst_x: 8,
        dst_y: 8,
        dst_w: 16,
        dst_h: 16,
        src_x: 0,
        src_y: 0,
        src_w: 16,
        src_h: 16,
        color_rgba: 0x00FF00FF,
    };
    r.update_osd_part(
        0,
        &MpvWgpuOsdPart {
            format: MpvWgpuOsdFormat::LibassA8,
            change_id: 1,
            atlas_data: atlas_a8.as_ptr(),
            atlas_w: 16,
            atlas_h: 16,
            atlas_stride: 16,
            quads: &quad_a8,
            num_quads: 1,
        },
    )
    .unwrap();

    // Part 1: BGRA premultiplied red box at (32,32)..(48,48) (B=0, G=0, R=255, A=255)
    let mut atlas_bgra = vec![0u8; 16 * 16 * 4];
    for px in atlas_bgra.chunks_exact_mut(4) {
        px.copy_from_slice(&[0, 0, 255, 255]);
    }
    let quad_bgra = MpvWgpuOsdQuad {
        dst_x: 32,
        dst_y: 32,
        dst_w: 16,
        dst_h: 16,
        src_x: 0,
        src_y: 0,
        src_w: 16,
        src_h: 16,
        color_rgba: 0xFFFFFFFF,
    };
    r.update_osd_part(
        1,
        &MpvWgpuOsdPart {
            format: MpvWgpuOsdFormat::BgraPremul,
            change_id: 2,
            atlas_data: atlas_bgra.as_ptr(),
            atlas_w: 16,
            atlas_h: 16,
            atlas_stride: 16 * 4,
            quads: &quad_bgra,
            num_quads: 1,
        },
    )
    .unwrap();

    let out = r
        .screenshot_rgba(
            &MpvWgpuRenderParams {
                target_w: w,
                target_h: h,
                has_frame: true,
                ..Default::default()
            },
            w,
            h,
        )
        .unwrap();

    let g_idx = ((16 * w + 16) * 4) as usize;
    let r_idx = ((40 * w + 40) * 4) as usize;
    assert!(out[g_idx + 1] > 240 && out[g_idx] < 10, "libass={:?}", &out[g_idx..g_idx + 4]);
    assert!(out[r_idx] > 240 && out[r_idx + 1] < 10, "bgra={:?}", &out[r_idx..r_idx + 4]);
}

#[test]
fn test_embeddable_external_device() {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::None,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .or_else(|_| {
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            force_fallback_adapter: true,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))
    })
    .unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();

    let device = Arc::new(device);
    let queue = Arc::new(queue);

    let mut renderer = MpvWgpuRenderer::from_external(
        device.clone(),
        queue,
        wgpu::TextureFormat::Rgba8Unorm,
        64,
        64,
    );

    let ext_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("external-app-target"),
        size: wgpu::Extent3d {
            width: 64,
            height: 64,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let ext_view = ext_tex.create_view(&wgpu::TextureViewDescriptor::default());

    let params = MpvWgpuRenderParams {
        target_w: 64,
        target_h: 64,
        bg_rgba: [0.25, 0.5, 0.75, 1.0],
        has_frame: false,
        ..Default::default()
    };
    renderer
        .render_to_view(&ext_view, wgpu::TextureFormat::Rgba8Unorm, &params)
        .unwrap();
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
}

#[test]
fn test_c_ffi_lifecycle_and_edge_cases() {
    unsafe {
        let cfg = MpvWgpuConfig {
            width: 64,
            height: 64,
            allow_software: true,
            ..Default::default()
        };
        let surf = MpvWgpuSurfaceDesc::default();
        let ctx = mpv_wgpu_create(&cfg, &surf);
        assert!(!ctx.is_null(), "mpv_wgpu_create failed");
        assert!(mpv_wgpu_resize(ctx, 0, 0));
        assert!(mpv_wgpu_resize(ctx, 128, 128));

        let mut frame_data = vec![0u8; 64 * 64 * 4];
        for px in frame_data.chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 200, 30, 255]);
        }
        let frame = MpvWgpuFrameDesc {
            format: MpvWgpuPixelFormat::Rgba8,
            width: 64,
            height: 64,
            num_planes: 1,
            planes: [frame_data.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
            strides: [64 * 4, 0, 0, 0],
            color: MpvWgpuColorSpace {
                matrix: MpvWgpuColorMatrix::Rgb,
                levels: MpvWgpuColorLevels::Full,
                transfer: MpvWgpuTransfer::Srgb,
                ..Default::default()
            },
            zero_copy: MpvWgpuZeroCopyDesc::default(),
        };
        assert!(mpv_wgpu_upload_frame(ctx, &frame));

        let params = MpvWgpuRenderParams {
            target_w: 64,
            target_h: 64,
            has_frame: true,
            ..Default::default()
        };
        let mut out = vec![0u8; 64 * 64 * 4];
        assert!(mpv_wgpu_screenshot(ctx, &params, 64, 64, out.as_mut_ptr(), out.len()));
        assert!(out[1] > 180);

        let mut perf = MpvWgpuPerfData::default();
        mpv_wgpu_get_perf(ctx, &mut perf);
        assert!(perf.count >= 1);

        mpv_wgpu_destroy(ctx);
    }
}

#[test]
fn test_fused_direct_pass_matches_multipass_and_caches_bindgroups() {
    let mut r = make_headless_renderer();
    let w = 64u32;
    let h = 64u32;

    // 1. SDR BT.709 NV12 frame
    let y_plane = vec![128u8; (w * h) as usize];
    let mut uv_plane = vec![0u8; (w * h / 2) as usize];
    for c in uv_plane.chunks_exact_mut(2) {
        c[0] = 96;
        c[1] = 170;
    }
    r.upload_frame(&MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Nv12,
        width: w,
        height: h,
        num_planes: 2,
        planes: [
            y_plane.as_ptr(),
            uv_plane.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
        ],
        strides: [w, w, 0, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Bt709,
            levels: MpvWgpuColorLevels::Limited,
            primaries: MpvWgpuColorPrimaries::Bt709,
            transfer: MpvWgpuTransfer::Bt1886,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    })
    .unwrap();

    // Direct 1:1 fused path
    let direct_params = MpvWgpuRenderParams {
        target_w: w,
        target_h: h,
        scale_algo: MpvWgpuScaleAlgo::Lanczos3,
        tone_map: MpvWgpuToneMap::Bt2390,
        dither_depth: 0.0,
        has_frame: true,
        ..Default::default()
    };
    let out_direct = r.screenshot_rgba(&direct_params, w, h).unwrap();
    assert_eq!(r.perf.count, 1);

    // Force multi-pass by attaching an identity user shader
    let id_wgsl = r#"
@group(0) @binding(0) var samp: sampler;
@group(0) @binding(1) var src_tex: texture_2d<f32>;
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2(-1.0, -1.0), vec2(3.0, -1.0), vec2(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(src_tex));
    return textureSampleLevel(src_tex, samp, pos.xy / dims, 0.0);
}
"#;
    r.set_user_shader(Some(id_wgsl)).unwrap();
    let out_multi = r.screenshot_rgba(&direct_params, w, h).unwrap();
    assert!(r.perf.count >= 2);
    r.set_user_shader(None).unwrap();

    let mut max_diff = 0i32;
    for (a, b) in out_direct.iter().zip(out_multi.iter()) {
        max_diff = max_diff.max((*a as i32 - *b as i32).abs());
    }
    assert!(
        max_diff <= 2,
        "Fused direct pass diverged from multi-pass by {max_diff} LSB"
    );

    // Consecutive uploads at same resolution must reuse plane texture generation + BindGroup cache
    let gen0 = r.video_pool.generation;
    for _ in 0..5 {
        r.upload_frame(&MpvWgpuFrameDesc {
            format: MpvWgpuPixelFormat::Nv12,
            width: w,
            height: h,
            num_planes: 2,
            planes: [
                y_plane.as_ptr(),
                uv_plane.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
            ],
            strides: [w, w, 0, 0],
            color: MpvWgpuColorSpace::default(),
            zero_copy: MpvWgpuZeroCopyDesc::default(),
        })
        .unwrap();
        let _ = r.screenshot_rgba(&direct_params, w, h).unwrap();
    }
    assert_eq!(r.video_pool.generation, gen0);
}

#[test]
fn test_temporal_interpolation_and_hdr_compute_peak_and_osd_dirty_rect() {
    let mut r = make_headless_renderer();
    let w = 64u32;
    let h = 64u32;

    // Frame 1: dark blue (R=0, G=0, B=0)
    let f1 = vec![0u8; (w * h * 4) as usize];
    // Frame 2: bright white
    let mut f2 = vec![0u8; (w * h * 4) as usize];
    for px in f2.chunks_exact_mut(4) {
        px.copy_from_slice(&[255, 255, 255, 255]);
    }
    let cs_srgb = MpvWgpuColorSpace {
        matrix: MpvWgpuColorMatrix::Rgb,
        levels: MpvWgpuColorLevels::Full,
        transfer: MpvWgpuTransfer::Srgb,
        ..Default::default()
    };

    r.upload_frame(&MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Rgba8,
        width: w,
        height: h,
        num_planes: 1,
        planes: [f1.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
        strides: [w * 4, 0, 0, 0],
        color: cs_srgb,
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    })
    .unwrap();
    let p_init = MpvWgpuRenderParams {
        target_w: w,
        target_h: h,
        interpolation: true,
        interp_factor: 1.0,
        dither_depth: 8.0,
        has_frame: true,
        ..Default::default()
    };
    let _ = r.screenshot_rgba(&p_init, w, h).unwrap();

    // Upload Frame 2 and render midpoint (interp_factor = 0.5 in linear light -> sRGB ~ 188)
    r.upload_frame(&MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Rgba8,
        width: w,
        height: h,
        num_planes: 1,
        planes: [f2.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
        strides: [w * 4, 0, 0, 0],
        color: cs_srgb,
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    })
    .unwrap();
    let p_mid = MpvWgpuRenderParams {
        interp_factor: 0.5,
        ..p_init
    };
    let out_mid = r.screenshot_rgba(&p_mid, w, h).unwrap();
    assert!(
        out_mid[0] > 140 && out_mid[0] < 220,
        "Expected midpoint blended pixel in (140..220), got {}",
        out_mid[0]
    );

    // Exercise HDR compute peak path with PQ transfer
    let mut hdr_r = MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Rgba8,
        width: w,
        height: h,
        num_planes: 1,
        planes: [f2.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
        strides: [w * 4, 0, 0, 0],
        color: MpvWgpuColorSpace {
            matrix: MpvWgpuColorMatrix::Rgb,
            levels: MpvWgpuColorLevels::Full,
            primaries: MpvWgpuColorPrimaries::Bt2020,
            transfer: MpvWgpuTransfer::Pq,
            ..Default::default()
        },
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    };
    r.upload_frame(&hdr_r).unwrap();
    let p_hdr = MpvWgpuRenderParams {
        target_w: w,
        target_h: h,
        hdr_compute_peak: true,
        dither_depth: 8.0,
        has_frame: true,
        ..Default::default()
    };
    let out_hdr = r.screenshot_rgba(&p_hdr, w, h).unwrap();
    assert!(out_hdr[0] > 180);

    // Dirty-rect OSD upload (reuses atlas with sub-region update)
    hdr_r.color = cs_srgb;
    r.upload_frame(&hdr_r).unwrap();
    let atlas = vec![255u8; 64 * 64];
    let q = MpvWgpuOsdQuad {
        dst_x: 4,
        dst_y: 4,
        dst_w: 16,
        dst_h: 16,
        src_x: 0,
        src_y: 0,
        src_w: 16,
        src_h: 16,
        color_rgba: 0xFF0000FF,
    };
    let mut osd_part = MpvWgpuOsdPart {
        format: MpvWgpuOsdFormat::LibassA8,
        change_id: 1,
        atlas_data: atlas.as_ptr(),
        atlas_w: 64,
        atlas_h: 64,
        atlas_stride: 64,
        quads: &q,
        num_quads: 1,
    };
    r.update_osd_part(0, &osd_part).unwrap();
    osd_part.change_id = 2;
    r.update_osd_part(0, &osd_part).unwrap();
    let out_osd = r.screenshot_rgba(&p_init, w, h).unwrap();
    let off = (8 * 64 + 8) * 4;
    assert_eq!(out_osd[off], 255);
}

#[test]
fn test_persistent_readback_strided_and_resize() {
    let mut r = make_headless_renderer();
    let w = 37u32;
    let h = 21u32;
    let mut src_rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 4) as usize;
            src_rgba[off] = ((x * 7) % 255) as u8;
            src_rgba[off + 1] = ((y * 11) % 255) as u8;
            src_rgba[off + 2] = 180;
            src_rgba[off + 3] = 255;
        }
    }
    let cs_srgb = MpvWgpuColorSpace {
        matrix: MpvWgpuColorMatrix::Rgb,
        levels: MpvWgpuColorLevels::Full,
        transfer: MpvWgpuTransfer::Srgb,
        ..Default::default()
    };
    r.upload_frame(&MpvWgpuFrameDesc {
        format: MpvWgpuPixelFormat::Rgba8,
        width: w,
        height: h,
        num_planes: 1,
        planes: [src_rgba.as_ptr(), std::ptr::null(), std::ptr::null(), std::ptr::null()],
        strides: [w * 4, 0, 0, 0],
        color: cs_srgb,
        zero_copy: MpvWgpuZeroCopyDesc::default(),
    })
    .unwrap();

    let params = MpvWgpuRenderParams {
        target_w: w,
        target_h: h,
        has_frame: true,
        ..Default::default()
    };
    let tight = r.screenshot_rgba(&params, w, h).unwrap();

    // Custom stride with sentinel bytes in padding must match pixel data & preserve sentinels
    let row_bytes = (w as usize) * 4;
    let custom_stride = row_bytes + 24;
    let mut strided = vec![0x5Au8; custom_stride * (h as usize)];
    r.screenshot_rgba_into(&params, w, h, &mut strided, custom_stride)
        .unwrap();
    for row in 0..(h as usize) {
        let src_row = &tight[row * row_bytes..(row + 1) * row_bytes];
        let dst_row = &strided[row * custom_stride..row * custom_stride + row_bytes];
        assert_eq!(dst_row, src_row);
        assert!(strided[row * custom_stride + row_bytes..(row + 1) * custom_stride]
            .iter()
            .all(|&b| b == 0x5A));
    }

    // Repeated call at same dimensions + subsequent resize
    r.screenshot_rgba_into(&params, w, h, &mut strided, custom_stride)
        .unwrap();
    let resized = r.screenshot_rgba(&params, 64, 48).unwrap();
    assert_eq!(resized.len(), 64 * 48 * 4);
}
