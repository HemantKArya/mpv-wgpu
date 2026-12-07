use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use wgpu::{
    BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor,
    BindGroupLayoutEntry, BindingResource, BindingType, BlendState, Buffer, BufferBindingType,
    BufferDescriptor, BufferUsages, Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor,
    Extent3d, FilterMode, FragmentState, LoadOp, MapMode, Operations, Origin3d,
    PipelineLayoutDescriptor, PollType, PrimitiveState, RenderPassColorAttachment,
    RenderPassDescriptor, RenderPipeline, RenderPipelineDescriptor, Sampler, SamplerBindingType,
    SamplerDescriptor, ShaderModuleDescriptor, ShaderSource, ShaderStages, StoreOp,
    CurrentSurfaceTexture, SurfaceTexture, TexelCopyBufferInfo, TexelCopyBufferLayout,
    TexelCopyTextureInfo, Texture,
    TextureAspect, TextureDescriptor, TextureDimension, TextureFormat, TextureSampleType,
    TextureUsages, TextureView, TextureViewDescriptor, TextureViewDimension, VertexAttribute,
    VertexBufferLayout, VertexFormat, VertexState, VertexStepMode, COPY_BYTES_PER_ROW_ALIGNMENT,
};

use crate::color::{
    build_color_matrix_and_offset, gamut_conversion_matrix, infer_primaries, infer_transfer,
};
use crate::device::WgpuDeviceState;
use crate::osd::{OsdManager, OsdVertex};
use crate::types::*;
use crate::upload::VideoTexturePool;

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct ConvertUniforms {
    ycbcr_col0: [f32; 4],
    ycbcr_col1: [f32; 4],
    ycbcr_col2: [f32; 4],
    ycbcr_off: [f32; 4],
    video_size: [f32; 2],
    chroma_size: [f32; 2],
    chroma_offset: [f32; 2],
    comp_scale: f32,
    num_planes: u32,
    is_rgb: u32,
    is_nv21: u32,
    is_gray: u32,
    is_uint: u32,
    trc_mode: u32,
    eq_gamma: f32,
    src_max_nits: f32,
    deband_enabled: u32,
    deband_threshold: f32,
    deband_range: f32,
    deband_iterations: u32,
    _pad0: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct ScaleUniforms {
    src_size: [f32; 2],
    dst_size: [f32; 2],
    axis: [f32; 2],
    algo: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct OutputUniforms {
    gamut_col0: [f32; 4],
    gamut_col1: [f32; 4],
    gamut_col2: [f32; 4],
    bg_rgba: [f32; 4],
    src_uv_rect: [f32; 4],
    dst_px_rect: [f32; 4],
    target_size: [f32; 2],
    rotate_steps: u32,
    vflip: u32,
    tonemap_algo: u32,
    is_hdr_src: u32,
    is_hdr_dst: u32,
    src_peak: f32,
    dst_peak: f32,
    dither_depth: f32,
    has_icc_lut: u32,
    has_frame: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct DirectUniforms {
    ycbcr_col0: [f32; 4],
    ycbcr_col1: [f32; 4],
    ycbcr_col2: [f32; 4],
    ycbcr_off: [f32; 4],
    gamut_col0: [f32; 4],
    gamut_col1: [f32; 4],
    gamut_col2: [f32; 4],
    bg_rgba: [f32; 4],
    src_uv_rect: [f32; 4],
    dst_px_rect: [f32; 4],
    video_size: [f32; 2],
    chroma_size: [f32; 2],
    chroma_offset: [f32; 2],
    target_size: [f32; 2],
    comp_scale: f32,
    num_planes: u32,
    is_rgb: u32,
    is_nv21: u32,
    is_gray: u32,
    is_uint: u32,
    trc_mode: u32,
    eq_gamma: f32,
    src_max_nits: f32,
    deband_enabled: u32,
    deband_threshold: f32,
    deband_range: f32,
    deband_iterations: u32,
    rotate_steps: u32,
    vflip: u32,
    tonemap_algo: u32,
    is_hdr_src: u32,
    is_hdr_dst: u32,
    src_peak: f32,
    dst_peak: f32,
    dither_depth: f32,
    has_icc_lut: u32,
    has_frame: u32,
    _pad0: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct OsdUniforms {
    is_libass: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct InterpUniforms {
    factor: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
struct PeakUniforms {
    detected_peak: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

struct IntermediateTex {
    w: u32,
    h: u32,
    gen: u64,
    _tex: Texture,
    view: TextureView,
}

struct ReadbackTarget {
    w: u32,
    h: u32,
    padded_bpr: u32,
    tex: Texture,
    view: TextureView,
    buf: Buffer,
}

struct TargetPipes {
    tonemap_pipe: RenderPipeline,
    direct_pipe: RenderPipeline,
    osd_pipe: RenderPipeline,
}

pub struct MpvWgpuRenderer {
    pub dev: WgpuDeviceState,
    pub allow_zero_copy: bool,
    pub video_pool: VideoTexturePool,
    pub osd: OsdManager,
    pub last_color: MpvWgpuColorSpace,
    pub perf: MpvWgpuPerfData,

    linear_sampler: Sampler,
    nearest_sampler: Sampler,

    // Convert pass
    convert_bgl: BindGroupLayout,
    convert_pipe: RenderPipeline,
    convert_ubuf: Buffer,
    _dummy_uint_tex: Texture,
    dummy_uint_view: TextureView,

    // Separable scaler pass
    scale_bgl: BindGroupLayout,
    scale_pipe: RenderPipeline,
    scale_h_ubuf: Buffer,
    scale_v_ubuf: Buffer,

    // Temporal interpolation pass
    interp_bgl: BindGroupLayout,
    interp_pipe: RenderPipeline,
    interp_ubuf: Buffer,
    interp_bg_cache: Option<(u64, u64, BindGroup)>,

    // HDR compute peak pass (gracefully optional if device lacks compute/storage)
    hdr_peak_bgl: Option<BindGroupLayout>,
    hdr_peak_pipe: Option<wgpu::ComputePipeline>,
    hdr_peak_storage: Buffer,
    hdr_peak_ubuf: Buffer,
    hdr_peak_bg_cache: Option<(u64, BindGroup)>,

    // Output / tonemap + fused direct + OSD
    tonemap_bgl: BindGroupLayout,
    tonemap_ubuf: Buffer,
    tonemap_shader: wgpu::ShaderModule,
    direct_bgl: BindGroupLayout,
    direct_ubuf: Buffer,
    direct_shader: wgpu::ShaderModule,
    osd_tex_bgl: BindGroupLayout,
    osd_uni_bgl: BindGroupLayout,
    osd_shader: wgpu::ShaderModule,
    osd_libass_bg: BindGroup,
    osd_bgra_bg: BindGroup,
    target_pipes: HashMap<TextureFormat, TargetPipes>,

    // Optional 3D ICC LUT
    icc_lut_tex: Texture,
    icc_lut_view: TextureView,
    has_icc_lut: bool,
    icc_generation: u64,

    // Cached BindGroups keyed by texture generations
    convert_bg_cache: Option<(u64, BindGroup)>,
    direct_bg_cache: Option<(u64, u64, BindGroup)>,
    scale_h_bg_cache: Option<(u64, BindGroup)>,
    scale_v_bg_cache: Option<(u64, BindGroup)>,
    tonemap_bg_cache: Option<(u64, u64, BindGroup)>,
    user_bg_cache: Option<(u64, BindGroup)>,

    // Optional user post-process shader (full-screen WGSL)
    user_shader_bgl: BindGroupLayout,
    user_shader_pipes: HashMap<TextureFormat, RenderPipeline>,
    user_shader_module: Option<wgpu::ShaderModule>,

    // Intermediate linear Rgba16Float textures
    lin_src: Option<IntermediateTex>,
    prev_lin_src: Option<IntermediateTex>,
    lin_interp: Option<IntermediateTex>,
    lin_scale_h: Option<IntermediateTex>,
    lin_scale_v: Option<IntermediateTex>,
    user_src: Option<IntermediateTex>,
    headless_target: Option<IntermediateTex>,
    has_prev_lin: bool,
    frame_uploaded: bool,

    // Pending surface frame for render -> present split
    pending_frame: Option<SurfaceTexture>,

    // Persistent headless readback target (avoids per-frame GPU texture & staging buffer alloc)
    readback: Option<ReadbackTarget>,
}

impl MpvWgpuRenderer {
    pub fn new_owned(cfg: &MpvWgpuConfig, surf_desc: &MpvWgpuSurfaceDesc) -> Result<Self, String> {
        let dev = WgpuDeviceState::new_owned(cfg, surf_desc)?;
        Ok(Self::init_with_device(dev, cfg.zero_copy))
    }

    pub fn from_external(
        device: std::sync::Arc<wgpu::Device>,
        queue: std::sync::Arc<wgpu::Queue>,
        target_format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let dev = WgpuDeviceState::from_external(device, queue, target_format, width, height);
        Self::init_with_device(dev, true)
    }

    fn init_with_device(dev: WgpuDeviceState, allow_zero_copy: bool) -> Self {
        let device = &dev.device;
        let queue = &dev.queue;

        let linear_sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("mpv-wgpu-linear"),
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            ..Default::default()
        });
        let nearest_sampler = device.create_sampler(&SamplerDescriptor {
            label: Some("mpv-wgpu-nearest"),
            mag_filter: FilterMode::Nearest,
            min_filter: FilterMode::Nearest,
            ..Default::default()
        });

        let video_pool = VideoTexturePool::new(device, queue);
        let osd = OsdManager::new();

        let dummy_uint_tex = device.create_texture(&TextureDescriptor {
            label: Some("mpv-wgpu-dummy-uint"),
            size: Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R16Uint,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let dummy_uint_view = dummy_uint_tex.create_view(&TextureViewDescriptor::default());

        let icc_lut_tex = device.create_texture(&TextureDescriptor {
            label: Some("mpv-wgpu-dummy-icc3d"),
            size: Extent3d {
                width: 2,
                height: 2,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D3,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let icc_lut_view = icc_lut_tex.create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::D3),
            ..Default::default()
        });

        // 1. Convert pipeline
        let convert_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-convert-bgl"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                tex2d_float_entry(2),
                tex2d_float_entry(3),
                tex2d_float_entry(4),
                tex2d_uint_entry(5),
                tex2d_uint_entry(6),
                tex2d_uint_entry(7),
            ],
        });
        let convert_shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-convert-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/video_convert.wgsl"))),
        });
        let convert_pipe = create_fullscreen_pipeline(
            device,
            "mpv-wgpu-convert-pipe",
            &convert_bgl,
            &convert_shader,
            TextureFormat::Rgba16Float,
            None,
        );
        let convert_ubuf = create_uniform_buffer(device, "mpv-wgpu-convert-ubuf", std::mem::size_of::<ConvertUniforms>());

        // 2. Scale pipeline
        let scale_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-scale-bgl"),
            entries: &[uniform_entry(0), sampler_entry(1), tex2d_float_entry(2)],
        });
        let scale_shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-scale-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/scale.wgsl"))),
        });
        let scale_pipe = create_fullscreen_pipeline(
            device,
            "mpv-wgpu-scale-pipe",
            &scale_bgl,
            &scale_shader,
            TextureFormat::Rgba16Float,
            None,
        );
        let scale_h_ubuf = create_uniform_buffer(device, "mpv-wgpu-scale-h-ubuf", std::mem::size_of::<ScaleUniforms>());
        let scale_v_ubuf = create_uniform_buffer(device, "mpv-wgpu-scale-v-ubuf", std::mem::size_of::<ScaleUniforms>());

        // 2b. Temporal frame interpolation pipeline
        let interp_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-interp-bgl"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                tex2d_float_entry(2),
                tex2d_float_entry(3),
            ],
        });
        let interp_shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-interp-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/interpolate.wgsl"))),
        });
        let interp_pipe = create_fullscreen_pipeline(
            device,
            "mpv-wgpu-interp-pipe",
            &interp_bgl,
            &interp_shader,
            TextureFormat::Rgba16Float,
            None,
        );
        let interp_ubuf = create_uniform_buffer(device, "mpv-wgpu-interp-ubuf", std::mem::size_of::<InterpUniforms>());

        // 2c. HDR compute peak detector
        let hdr_peak_storage = device.create_buffer(&BufferDescriptor {
            label: Some("mpv-wgpu-hdr-peak-storage"),
            size: std::mem::size_of::<PeakUniforms>() as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let hdr_peak_ubuf = create_uniform_buffer(device, "mpv-wgpu-hdr-peak-ubuf", std::mem::size_of::<PeakUniforms>());
        queue.write_buffer(&hdr_peak_ubuf, 0, bytemuck::bytes_of(&PeakUniforms::zeroed()));
        queue.write_buffer(&hdr_peak_storage, 0, bytemuck::bytes_of(&PeakUniforms::zeroed()));

        let supports_compute = device.limits().max_compute_workgroups_per_dimension >= 1
            && device.limits().max_storage_buffers_per_shader_stage >= 1;
        let (hdr_peak_bgl, hdr_peak_pipe) = if supports_compute {
            let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some("mpv-wgpu-hdr-peak-bgl"),
                entries: &[
                    BindGroupLayoutEntry {
                        binding: 0,
                        visibility: ShaderStages::COMPUTE,
                        ty: BindingType::Texture {
                            sample_type: TextureSampleType::Float { filterable: false },
                            view_dimension: TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    BindGroupLayoutEntry {
                        binding: 1,
                        visibility: ShaderStages::COMPUTE,
                        ty: BindingType::Buffer {
                            ty: BufferBindingType::Storage { read_only: false },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
            });
            let shader = device.create_shader_module(ShaderModuleDescriptor {
                label: Some("mpv-wgpu-hdr-peak-wgsl"),
                source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/hdr_peak.wgsl"))),
            });
            let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
                label: Some("mpv-wgpu-hdr-peak-pl"),
                bind_group_layouts: &[Some(&bgl)],
                immediate_size: 0,
            });
            let cpipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("mpv-wgpu-hdr-peak-pipe"),
                layout: Some(&layout),
                module: &shader,
                entry_point: Some("cs_main"),
                compilation_options: Default::default(),
                cache: None,
            });
            (Some(bgl), Some(cpipe))
        } else {
            (None, None)
        };

        // 3. Tonemap + output
        let tonemap_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-tonemap-bgl"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                tex2d_float_entry(2),
                BindGroupLayoutEntry {
                    binding: 3,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
                uniform_entry(4),
            ],
        });
        let tonemap_shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-tonemap-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/tonemap_out.wgsl"))),
        });
        let tonemap_ubuf = create_uniform_buffer(device, "mpv-wgpu-tonemap-ubuf", std::mem::size_of::<OutputUniforms>());

        // 3b. Fused single-pass direct output (convert + tonemap + dither)
        let direct_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-direct-bgl"),
            entries: &[
                uniform_entry(0),
                sampler_entry(1),
                tex2d_float_entry(2),
                tex2d_float_entry(3),
                tex2d_float_entry(4),
                tex2d_uint_entry(5),
                tex2d_uint_entry(6),
                tex2d_uint_entry(7),
                BindGroupLayoutEntry {
                    binding: 8,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D3,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let direct_shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-direct-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/direct_out.wgsl"))),
        });
        let direct_ubuf = create_uniform_buffer(device, "mpv-wgpu-direct-ubuf", std::mem::size_of::<DirectUniforms>());

        // 4. OSD
        let osd_tex_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-osd-tex-bgl"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                sampler_entry(1),
            ],
        });
        let osd_uni_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-osd-uni-bgl"),
            entries: &[uniform_entry(0)],
        });
        let osd_shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-osd-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(include_str!("shaders/osd.wgsl"))),
        });
        let libass_ubuf = create_uniform_buffer(device, "mpv-wgpu-osd-libass", std::mem::size_of::<OsdUniforms>());
        let bgra_ubuf = create_uniform_buffer(device, "mpv-wgpu-osd-bgra", std::mem::size_of::<OsdUniforms>());
        queue.write_buffer(
            &libass_ubuf,
            0,
            bytemuck::bytes_of(&OsdUniforms {
                is_libass: 1,
                _pad0: 0,
                _pad1: 0,
                _pad2: 0,
            }),
        );
        queue.write_buffer(
            &bgra_ubuf,
            0,
            bytemuck::bytes_of(&OsdUniforms {
                is_libass: 0,
                _pad0: 0,
                _pad1: 0,
                _pad2: 0,
            }),
        );
        let osd_libass_bg = device.create_bind_group(&BindGroupDescriptor {
            label: Some("mpv-wgpu-osd-libass-bg"),
            layout: &osd_uni_bgl,
            entries: &[BindGroupEntry {
                binding: 0,
                resource: libass_ubuf.as_entire_binding(),
            }],
        });
        let osd_bgra_bg = device.create_bind_group(&BindGroupDescriptor {
            label: Some("mpv-wgpu-osd-bgra-bg"),
            layout: &osd_uni_bgl,
            entries: &[BindGroupEntry {
                binding: 0,
                resource: bgra_ubuf.as_entire_binding(),
            }],
        });

        let user_shader_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("mpv-wgpu-user-shader-bgl"),
            entries: &[sampler_entry(0), tex2d_float_entry(1)],
        });

        let mut renderer = Self {
            dev,
            allow_zero_copy,
            video_pool,
            osd,
            last_color: MpvWgpuColorSpace::default(),
            perf: MpvWgpuPerfData::default(),
            linear_sampler,
            nearest_sampler,
            convert_bgl,
            convert_pipe,
            convert_ubuf,
            _dummy_uint_tex: dummy_uint_tex,
            dummy_uint_view,
            scale_bgl,
            scale_pipe,
            scale_h_ubuf,
            scale_v_ubuf,
            interp_bgl,
            interp_pipe,
            interp_ubuf,
            interp_bg_cache: None,
            hdr_peak_bgl,
            hdr_peak_pipe,
            hdr_peak_storage,
            hdr_peak_ubuf,
            hdr_peak_bg_cache: None,
            tonemap_bgl,
            tonemap_ubuf,
            tonemap_shader,
            direct_bgl,
            direct_ubuf,
            direct_shader,
            osd_tex_bgl,
            osd_uni_bgl,
            osd_shader,
            osd_libass_bg,
            osd_bgra_bg,
            target_pipes: HashMap::new(),
            icc_lut_tex,
            icc_lut_view,
            has_icc_lut: false,
            icc_generation: 0,
            convert_bg_cache: None,
            direct_bg_cache: None,
            scale_h_bg_cache: None,
            scale_v_bg_cache: None,
            tonemap_bg_cache: None,
            user_bg_cache: None,
            user_shader_bgl,
            user_shader_pipes: HashMap::new(),
            user_shader_module: None,
            lin_src: None,
            prev_lin_src: None,
            lin_interp: None,
            lin_scale_h: None,
            lin_scale_v: None,
            user_src: None,
            headless_target: None,
            has_prev_lin: false,
            frame_uploaded: false,
            pending_frame: None,
            readback: None,
        };

        let fmt = renderer.dev.target_format;
        renderer.ensure_target_pipes(fmt);
        renderer
    }

    fn ensure_target_pipes(&mut self, format: TextureFormat) {
        if self.target_pipes.contains_key(&format) {
            return;
        }
        let tonemap_pipe = create_fullscreen_pipeline(
            &self.dev.device,
            "mpv-wgpu-tonemap-pipe",
            &self.tonemap_bgl,
            &self.tonemap_shader,
            format,
            None,
        );
        let direct_pipe = create_fullscreen_pipeline(
            &self.dev.device,
            "mpv-wgpu-direct-pipe",
            &self.direct_bgl,
            &self.direct_shader,
            format,
            None,
        );

        let osd_layout = self
            .dev
            .device
            .create_pipeline_layout(&PipelineLayoutDescriptor {
                label: Some("mpv-wgpu-osd-pl"),
                bind_group_layouts: &[Some(&self.osd_tex_bgl), Some(&self.osd_uni_bgl)],
                immediate_size: 0,
            });
        let osd_pipe = self
            .dev
            .device
            .create_render_pipeline(&RenderPipelineDescriptor {
                label: Some("mpv-wgpu-osd-pipe"),
                layout: Some(&osd_layout),
                vertex: VertexState {
                    module: &self.osd_shader,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[Some(VertexBufferLayout {
                        array_stride: std::mem::size_of::<OsdVertex>() as u64,
                        step_mode: VertexStepMode::Vertex,
                        attributes: &[
                            VertexAttribute {
                                format: VertexFormat::Float32x2,
                                offset: 0,
                                shader_location: 0,
                            },
                            VertexAttribute {
                                format: VertexFormat::Float32x2,
                                offset: 8,
                                shader_location: 1,
                            },
                            VertexAttribute {
                                format: VertexFormat::Float32x4,
                                offset: 16,
                                shader_location: 2,
                            },
                        ],
                    })],
                },
                fragment: Some(FragmentState {
                    module: &self.osd_shader,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(ColorTargetState {
                        format,
                        blend: Some(BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: ColorWrites::ALL,
                    })],
                }),
                primitive: PrimitiveState::default(),
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            });

        self.target_pipes.insert(
            format,
            TargetPipes {
                tonemap_pipe,
                direct_pipe,
                osd_pipe,
            },
        );
    }

    pub fn set_user_shader(&mut self, wgsl: Option<&str>) -> Result<(), String> {
        self.user_shader_pipes.clear();
        let Some(src) = wgsl else {
            self.user_shader_module = None;
            return Ok(());
        };
        if src.trim().is_empty() {
            self.user_shader_module = None;
            return Ok(());
        }
        let module = self.dev.device.create_shader_module(ShaderModuleDescriptor {
            label: Some("mpv-wgpu-user-wgsl"),
            source: ShaderSource::Wgsl(Cow::Borrowed(src)),
        });
        self.user_shader_module = Some(module);
        Ok(())
    }

    pub fn set_icc_lut_3d(&mut self, rgba_lut: &[f32], size: u32) -> Result<(), String> {
        if size < 2 || rgba_lut.len() < (size as usize).pow(3) * 4 {
            self.has_icc_lut = false;
            return Err("Invalid 3D LUT size or data".to_string());
        }
        let mut bytes = Vec::with_capacity((size as usize).pow(3) * 4);
        for &v in &rgba_lut[..(size as usize).pow(3) * 4] {
            bytes.push((v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8);
        }
        self.icc_lut_tex = self.dev.device.create_texture(&TextureDescriptor {
            label: Some("mpv-wgpu-icc-3d"),
            size: Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: size,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D3,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        self.icc_lut_view = self.icc_lut_tex.create_view(&TextureViewDescriptor {
            dimension: Some(TextureViewDimension::D3),
            ..Default::default()
        });
        self.dev.queue.write_texture(
            TexelCopyTextureInfo {
                texture: &self.icc_lut_tex,
                mip_level: 0,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            &bytes,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size * 4),
                rows_per_image: Some(size),
            },
            Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: size,
            },
        );
        self.has_icc_lut = true;
        self.icc_generation = self.icc_generation.wrapping_add(1);
        Ok(())
    }

    pub fn upload_frame(&mut self, frame: &MpvWgpuFrameDesc) -> Result<(), String> {
        let prev_dims = (self.video_pool.width, self.video_pool.height);
        self.video_pool.upload_frame(
            &self.dev.device,
            &self.dev.queue,
            self.dev.supports_16bit_norm,
            self.allow_zero_copy,
            frame,
        )?;
        self.last_color = frame.color;
        if prev_dims != (frame.width, frame.height) {
            self.has_prev_lin = false;
            self.dev.queue.write_buffer(&self.hdr_peak_storage, 0, bytemuck::bytes_of(&PeakUniforms::zeroed()));
        }
        self.frame_uploaded = true;
        Ok(())
    }

    pub fn update_osd_part(&mut self, part_idx: usize, part: &MpvWgpuOsdPart) -> Result<(), String> {
        self.osd.update_part(
            &self.dev.device,
            &self.dev.queue,
            &self.osd_tex_bgl,
            &self.linear_sampler,
            part_idx,
            part,
        )
    }

    pub fn render_to_surface(&mut self, params: &MpvWgpuRenderParams) -> Result<(), String> {
        // Drop any stale un-presented frame before acquiring the next
        self.pending_frame = None;
        if self.dev.width == 0 || self.dev.height == 0 {
            return Ok(());
        }
        if self.dev.surface.is_none() {
            let tw = if params.target_w > 0 {
                params.target_w
            } else {
                self.dev.width
            };
            let th = if params.target_h > 0 {
                params.target_h
            } else {
                self.dev.height
            };
            let fmt = TextureFormat::Rgba8Unorm;
            ensure_intermediate_fmt(
                &self.dev.device,
                &mut self.headless_target,
                tw,
                th,
                fmt,
                "mpv-wgpu-headless-target",
            );
            let view = self
                .headless_target
                .as_ref()
                .unwrap()
                .view
                .clone();
            let mut p = *params;
            p.target_w = tw;
            p.target_h = th;
            return self.render_to_view(&view, fmt, &p);
        }

        let current = self.dev.surface.as_ref().unwrap().get_current_texture();
        let frame = match current {
            CurrentSurfaceTexture::Success(f) | CurrentSurfaceTexture::Suboptimal(f) => f,
            CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Lost => {
                self.dev.configure_surface(self.dev.width, self.dev.height)?;
                match self.dev.surface.as_ref().unwrap().get_current_texture() {
                    CurrentSurfaceTexture::Success(f) | CurrentSurfaceTexture::Suboptimal(f) => f,
                    other => return Err(format!("Surface acquire failed after reconfigure: {other:?}")),
                }
            }
            CurrentSurfaceTexture::Timeout | CurrentSurfaceTexture::Occluded => {
                return Ok(());
            }
            other => return Err(format!("Surface acquire error: {other:?}")),
        };

        let view = frame
            .texture
            .create_view(&TextureViewDescriptor::default());
        let fmt = self.dev.target_format;
        let mut p = *params;
        if p.target_w == 0 || p.target_h == 0 {
            p.target_w = self.dev.width;
            p.target_h = self.dev.height;
        }
        self.render_to_view(&view, fmt, &p)?;
        self.pending_frame = Some(frame);
        Ok(())
    }

    pub fn present(&mut self) -> Result<(), String> {
        if let Some(frame) = self.pending_frame.take() {
            self.dev.queue.present(frame);
        }
        Ok(())
    }

    pub fn render_to_view(
        &mut self,
        target_view: &TextureView,
        target_format: TextureFormat,
        params: &MpvWgpuRenderParams,
    ) -> Result<(), String> {
        let tw = params.target_w.max(1);
        let th = params.target_h.max(1);
        self.ensure_target_pipes(target_format);

        self.perf.count = 0;
        let mut encoder = self
            .dev
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("mpv-wgpu-frame-encoder"),
            });

        let has_video = params.has_frame
            && self.video_pool.format != MpvWgpuPixelFormat::Unknown
            && self.video_pool.width > 0
            && self.video_pool.height > 0;

        let use_user_shader = self.user_shader_module.is_some();
        let vw = self.video_pool.width.max(1);
        let vh = self.video_pool.height.max(1);
        let (dst_w, dst_h) = effective_dst_size(params, tw, th);
        let rot90 = ((params.rotate_deg % 180) + 180) % 180 == 90;
        let (scale_tw, scale_th) = if rot90 { (dst_h, dst_w) } else { (dst_w, dst_h) };

        let src_prim = infer_primaries(&self.last_color, vw, vh);
        let dst_prim = match self.dev.target_color_space {
            wgpu::SurfaceColorSpace::DisplayP3 => MpvWgpuColorPrimaries::DisplayP3,
            wgpu::SurfaceColorSpace::Bt2100Pq => MpvWgpuColorPrimaries::Bt2020,
            _ => MpvWgpuColorPrimaries::Bt709,
        };
        let gamut_cols = gamut_conversion_matrix(src_prim, dst_prim).to_wgsl_cols_vec4();
        let src_trc = infer_transfer(&self.last_color);
        let is_hdr_src = matches!(src_trc, MpvWgpuTransfer::Pq | MpvWgpuTransfer::Hlg);
        let is_hdr_dst = match self.dev.target_color_space {
            wgpu::SurfaceColorSpace::ExtendedSrgbLinear => 1u32,
            wgpu::SurfaceColorSpace::Bt2100Pq => 2u32,
            _ => 0u32,
        };
        let src_peak_nits = if self.last_color.max_luma > 1.0 {
            self.last_color.max_luma
        } else if self.last_color.max_cll > 1.0 {
            self.last_color.max_cll
        } else if is_hdr_src {
            1000.0
        } else {
            203.0
        };
        let dst_peak_nits = if params.target_peak_nits > 1.0 {
            params.target_peak_nits
        } else if is_hdr_dst != 0 {
            1000.0
        } else {
            203.0
        };
        let (src_uv, dst_px) = compute_rects(params, vw, vh, tw, th);
        let rot_steps = (((params.rotate_deg % 360) + 360) % 360) as u32 / 90;
        let dither_depth = if params.dither_depth > 0.0 {
            params.dither_depth
        } else if matches!(target_format, TextureFormat::Rgb10a2Unorm) {
            10.0
        } else if matches!(target_format, TextureFormat::Rgba16Float) {
            0.0
        } else {
            8.0
        };

        let trc_mode = match src_trc {
            MpvWgpuTransfer::Srgb => 1,
            MpvWgpuTransfer::Linear => 2,
            MpvWgpuTransfer::Pq => 3,
            MpvWgpuTransfer::Hlg => 4,
            MpvWgpuTransfer::Gamma22 => 5,
            MpvWgpuTransfer::Gamma28 => 6,
            MpvWgpuTransfer::Auto | MpvWgpuTransfer::Bt1886 => 0,
        };

        let use_direct_fast_path = has_video
            && !use_user_shader
            && !params.interpolation
            && !(is_hdr_src && params.hdr_compute_peak && self.hdr_peak_pipe.is_some())
            && (params.scale_algo == MpvWgpuScaleAlgo::Bilinear
                || (scale_tw == vw && scale_th == vh));

        if use_direct_fast_path {
            let t_dir = Instant::now();
            let (mat, off, comp_scale) = build_color_matrix_and_offset(
                self.video_pool.format,
                &self.last_color,
                &params.equalizer,
                vw,
                vh,
            );
            let ycols = mat.to_wgsl_cols_vec4();
            let (cw, ch) = chroma_dims(self.video_pool.format, vw, vh);
            let (cx_off, cy_off) = match self.last_color.chroma_location {
                MpvWgpuChromaLoc::Center => (0.0f32, 0.0f32),
                MpvWgpuChromaLoc::TopLeft => (0.25, 0.25),
                MpvWgpuChromaLoc::Left => (0.25, 0.0),
            };
            let direct_u = DirectUniforms {
                ycbcr_col0: ycols[0],
                ycbcr_col1: ycols[1],
                ycbcr_col2: ycols[2],
                ycbcr_off: [off[0], off[1], off[2], 0.0],
                gamut_col0: gamut_cols[0],
                gamut_col1: gamut_cols[1],
                gamut_col2: gamut_cols[2],
                bg_rgba: params.bg_rgba,
                src_uv_rect: src_uv,
                dst_px_rect: dst_px,
                video_size: [vw as f32, vh as f32],
                chroma_size: [cw as f32, ch as f32],
                chroma_offset: [cx_off, cy_off],
                target_size: [tw as f32, th as f32],
                comp_scale,
                num_planes: self.video_pool.num_planes as u32,
                is_rgb: u32::from(self.video_pool.format.is_rgb()),
                is_nv21: u32::from(self.video_pool.format == MpvWgpuPixelFormat::Nv21),
                is_gray: u32::from(matches!(
                    self.video_pool.format,
                    MpvWgpuPixelFormat::Gray8 | MpvWgpuPixelFormat::Gray16
                )),
                is_uint: u32::from(self.video_pool.is_uint_fallback),
                trc_mode,
                eq_gamma: params.equalizer.gamma.max(0.05),
                src_max_nits: if self.last_color.max_luma > 1.0 {
                    self.last_color.max_luma
                } else {
                    1000.0
                },
                deband_enabled: u32::from(params.deband),
                deband_threshold: params.deband_threshold,
                deband_range: params.deband_range,
                deband_iterations: params.deband_iterations.clamp(1, 4) as u32,
                rotate_steps: rot_steps,
                vflip: u32::from(params.vflip),
                tonemap_algo: params.tone_map as u32,
                is_hdr_src: u32::from(is_hdr_src),
                is_hdr_dst,
                src_peak: src_peak_nits / 203.0,
                dst_peak: dst_peak_nits / 203.0,
                dither_depth,
                has_icc_lut: u32::from(self.has_icc_lut),
                has_frame: 1,
                _pad0: 0,
            };
            self.dev
                .queue
                .write_buffer(&self.direct_ubuf, 0, bytemuck::bytes_of(&direct_u));

            let key = (self.video_pool.generation, self.icc_generation);
            let need_rebuild = match &self.direct_bg_cache {
                Some((vg, ig, _)) => *vg != key.0 || *ig != key.1,
                None => true,
            };
            if need_rebuild {
                let (f0, f1, f2, u0, u1, u2) = if self.video_pool.is_uint_fallback {
                    (
                        &self.video_pool.dummy_view,
                        &self.video_pool.dummy_view,
                        &self.video_pool.dummy_view,
                        self.video_pool.view(0),
                        self.video_pool.view(1),
                        self.video_pool.view(2),
                    )
                } else {
                    (
                        self.video_pool.view(0),
                        self.video_pool.view(1),
                        self.video_pool.view(2),
                        &self.dummy_uint_view,
                        &self.dummy_uint_view,
                        &self.dummy_uint_view,
                    )
                };
                let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                    label: Some("mpv-wgpu-direct-bg"),
                    layout: &self.direct_bgl,
                    entries: &[
                        BindGroupEntry {
                            binding: 0,
                            resource: self.direct_ubuf.as_entire_binding(),
                        },
                        BindGroupEntry {
                            binding: 1,
                            resource: BindingResource::Sampler(&self.linear_sampler),
                        },
                        BindGroupEntry {
                            binding: 2,
                            resource: BindingResource::TextureView(f0),
                        },
                        BindGroupEntry {
                            binding: 3,
                            resource: BindingResource::TextureView(f1),
                        },
                        BindGroupEntry {
                            binding: 4,
                            resource: BindingResource::TextureView(f2),
                        },
                        BindGroupEntry {
                            binding: 5,
                            resource: BindingResource::TextureView(u0),
                        },
                        BindGroupEntry {
                            binding: 6,
                            resource: BindingResource::TextureView(u1),
                        },
                        BindGroupEntry {
                            binding: 7,
                            resource: BindingResource::TextureView(u2),
                        },
                        BindGroupEntry {
                            binding: 8,
                            resource: BindingResource::TextureView(&self.icc_lut_view),
                        },
                    ],
                });
                self.direct_bg_cache = Some((key.0, key.1, bg));
            }
            let direct_bg = &self.direct_bg_cache.as_ref().unwrap().2;
            let pipes = self.target_pipes.get(&target_format).unwrap();
            {
                let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                    label: Some("mpv-wgpu-direct-pass"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: target_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: LoadOp::Clear(Color {
                                r: params.bg_rgba[0] as f64,
                                g: params.bg_rgba[1] as f64,
                                b: params.bg_rgba[2] as f64,
                                a: params.bg_rgba[3] as f64,
                            }),
                            store: StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rpass.set_pipeline(&pipes.direct_pipe);
                rpass.set_bind_group(0, direct_bg, &[]);
                rpass.draw(0..3, 0..1);
            }
            self.record_pass_time("direct_output", t_dir.elapsed().as_nanos() as u64);
        } else {
        #[derive(Copy, Clone)]
        enum TonemapSrc {
            None,
            LinSrc,
            LinInterp,
            LinScaleV,
        }
        let mut source_for_tonemap = TonemapSrc::None;
        let mut lin_src_w = tw;
        let mut lin_src_h = th;

        if has_video {
            // Snapshot prior linear frame before overwriting lin_src when temporal interpolation is active
            if self.frame_uploaded && params.interpolation {
                if let Some(existing_src) = self.lin_src.as_ref() {
                    if existing_src.w == vw && existing_src.h == vh {
                        ensure_intermediate(&self.dev.device, &mut self.prev_lin_src, vw, vh, "mpv-wgpu-prev-lin");
                        encoder.copy_texture_to_texture(
                            existing_src._tex.as_image_copy(),
                            self.prev_lin_src.as_ref().unwrap()._tex.as_image_copy(),
                            Extent3d {
                                width: vw,
                                height: vh,
                                depth_or_array_layers: 1,
                            },
                        );
                        self.has_prev_lin = true;
                    }
                }
            }
            self.frame_uploaded = false;

            // Pass 1: Video Convert -> Rgba16Float at video resolution
            let t0 = Instant::now();
            ensure_intermediate(&self.dev.device, &mut self.lin_src, vw, vh, "mpv-wgpu-lin-src");
            let (mat, off, comp_scale) = build_color_matrix_and_offset(
                self.video_pool.format,
                &self.last_color,
                &params.equalizer,
                vw,
                vh,
            );
            let cols = mat.to_wgsl_cols_vec4();

            let (cw, ch) = chroma_dims(self.video_pool.format, vw, vh);
            let (cx_off, cy_off) = match self.last_color.chroma_location {
                MpvWgpuChromaLoc::Center => (0.0f32, 0.0f32),
                MpvWgpuChromaLoc::TopLeft => (0.25, 0.25),
                MpvWgpuChromaLoc::Left => (0.25, 0.0),
            };

            let conv_u = ConvertUniforms {
                ycbcr_col0: cols[0],
                ycbcr_col1: cols[1],
                ycbcr_col2: cols[2],
                ycbcr_off: [off[0], off[1], off[2], 0.0],
                video_size: [vw as f32, vh as f32],
                chroma_size: [cw as f32, ch as f32],
                chroma_offset: [cx_off, cy_off],
                comp_scale,
                num_planes: self.video_pool.num_planes as u32,
                is_rgb: u32::from(self.video_pool.format.is_rgb()),
                is_nv21: u32::from(self.video_pool.format == MpvWgpuPixelFormat::Nv21),
                is_gray: u32::from(matches!(
                    self.video_pool.format,
                    MpvWgpuPixelFormat::Gray8 | MpvWgpuPixelFormat::Gray16
                )),
                is_uint: u32::from(self.video_pool.is_uint_fallback),
                trc_mode,
                eq_gamma: params.equalizer.gamma.max(0.05),
                src_max_nits: if self.last_color.max_luma > 1.0 {
                    self.last_color.max_luma
                } else {
                    1000.0
                },
                deband_enabled: u32::from(params.deband),
                deband_threshold: params.deband_threshold,
                deband_range: params.deband_range,
                deband_iterations: params.deband_iterations.clamp(1, 4) as u32,
                _pad0: 0,
            };
            self.dev
                .queue
                .write_buffer(&self.convert_ubuf, 0, bytemuck::bytes_of(&conv_u));

            let need_conv_bg = match &self.convert_bg_cache {
                Some((vg, _)) => *vg != self.video_pool.generation,
                None => true,
            };
            if need_conv_bg {
                let (f0, f1, f2, u0, u1, u2) = if self.video_pool.is_uint_fallback {
                    (
                        &self.video_pool.dummy_view,
                        &self.video_pool.dummy_view,
                        &self.video_pool.dummy_view,
                        self.video_pool.view(0),
                        self.video_pool.view(1),
                        self.video_pool.view(2),
                    )
                } else {
                    (
                        self.video_pool.view(0),
                        self.video_pool.view(1),
                        self.video_pool.view(2),
                        &self.dummy_uint_view,
                        &self.dummy_uint_view,
                        &self.dummy_uint_view,
                    )
                };
                let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                    label: Some("mpv-wgpu-convert-bg"),
                    layout: &self.convert_bgl,
                    entries: &[
                        BindGroupEntry {
                            binding: 0,
                            resource: self.convert_ubuf.as_entire_binding(),
                        },
                        BindGroupEntry {
                            binding: 1,
                            resource: BindingResource::Sampler(&self.linear_sampler),
                        },
                        BindGroupEntry {
                            binding: 2,
                            resource: BindingResource::TextureView(f0),
                        },
                        BindGroupEntry {
                            binding: 3,
                            resource: BindingResource::TextureView(f1),
                        },
                        BindGroupEntry {
                            binding: 4,
                            resource: BindingResource::TextureView(f2),
                        },
                        BindGroupEntry {
                            binding: 5,
                            resource: BindingResource::TextureView(u0),
                        },
                        BindGroupEntry {
                            binding: 6,
                            resource: BindingResource::TextureView(u1),
                        },
                        BindGroupEntry {
                            binding: 7,
                            resource: BindingResource::TextureView(u2),
                        },
                    ],
                });
                self.convert_bg_cache = Some((self.video_pool.generation, bg));
            }
            let convert_bg = &self.convert_bg_cache.as_ref().unwrap().1;

            {
                let dst_view = &self.lin_src.as_ref().unwrap().view;
                let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                    label: Some("mpv-wgpu-convert-pass"),
                    color_attachments: &[Some(RenderPassColorAttachment {
                        view: dst_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations {
                            load: LoadOp::Clear(Color::BLACK),
                            store: StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                rpass.set_pipeline(&self.convert_pipe);
                rpass.set_bind_group(0, convert_bg, &[]);
                rpass.draw(0..3, 0..1);
            }
            self.record_pass_time("video_convert", t0.elapsed().as_nanos() as u64);

            // Optional Pass 1b: Temporal frame interpolation between prev_lin_src and lin_src
            let mut active_lin_is_interp = false;
            if params.interpolation && self.has_prev_lin && params.interp_factor < 0.999 {
                if let Some(prev_ref) = self.prev_lin_src.as_ref() {
                    if prev_ref.w == vw && prev_ref.h == vh {
                        let t_int = Instant::now();
                        ensure_intermediate(&self.dev.device, &mut self.lin_interp, vw, vh, "mpv-wgpu-lin-interp");
                        let iu = InterpUniforms {
                            factor: params.interp_factor.clamp(0.0, 1.0),
                            _pad0: 0.0,
                            _pad1: 0.0,
                            _pad2: 0.0,
                        };
                        self.dev.queue.write_buffer(&self.interp_ubuf, 0, bytemuck::bytes_of(&iu));

                        let cur_ref = self.lin_src.as_ref().unwrap();
                        let prev_ref = self.prev_lin_src.as_ref().unwrap();
                        let need_ibg = match &self.interp_bg_cache {
                            Some((pg, cg, _)) => *pg != prev_ref.gen || *cg != cur_ref.gen,
                            None => true,
                        };
                        if need_ibg {
                            let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                                label: Some("mpv-wgpu-interp-bg"),
                                layout: &self.interp_bgl,
                                entries: &[
                                    BindGroupEntry {
                                        binding: 0,
                                        resource: self.interp_ubuf.as_entire_binding(),
                                    },
                                    BindGroupEntry {
                                        binding: 1,
                                        resource: BindingResource::Sampler(&self.nearest_sampler),
                                    },
                                    BindGroupEntry {
                                        binding: 2,
                                        resource: BindingResource::TextureView(&prev_ref.view),
                                    },
                                    BindGroupEntry {
                                        binding: 3,
                                        resource: BindingResource::TextureView(&cur_ref.view),
                                    },
                                ],
                            });
                            self.interp_bg_cache = Some((prev_ref.gen, cur_ref.gen, bg));
                        }
                        let interp_bg = &self.interp_bg_cache.as_ref().unwrap().2;
                        {
                            let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                                label: Some("mpv-wgpu-interp-pass"),
                                color_attachments: &[Some(RenderPassColorAttachment {
                                    view: &self.lin_interp.as_ref().unwrap().view,
                                    depth_slice: None,
                                    resolve_target: None,
                                    ops: Operations {
                                        load: LoadOp::Clear(Color::BLACK),
                                        store: StoreOp::Store,
                                    },
                                })],
                                depth_stencil_attachment: None,
                                timestamp_writes: None,
                                occlusion_query_set: None,
                                multiview_mask: None,
                            });
                            rpass.set_pipeline(&self.interp_pipe);
                            rpass.set_bind_group(0, interp_bg, &[]);
                            rpass.draw(0..3, 0..1);
                        }
                        active_lin_is_interp = true;
                        self.record_pass_time("temporal_interp", t_int.elapsed().as_nanos() as u64);
                    }
                }
            }

            // Optional Pass 1c: GPU compute HDR peak luminance reduction
            let pre_scale_ref = if active_lin_is_interp {
                self.lin_interp.as_ref().unwrap()
            } else {
                self.lin_src.as_ref().unwrap()
            };
            if is_hdr_src && params.hdr_compute_peak {
                if let (Some(hp_bgl), Some(hp_pipe)) = (self.hdr_peak_bgl.as_ref(), self.hdr_peak_pipe.as_ref()) {
                    let t_hp = Instant::now();
                    let need_hp = match &self.hdr_peak_bg_cache {
                        Some((g, _)) => *g != pre_scale_ref.gen,
                        None => true,
                    };
                    if need_hp {
                        let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                            label: Some("mpv-wgpu-hdr-peak-bg"),
                            layout: hp_bgl,
                            entries: &[
                                BindGroupEntry {
                                    binding: 0,
                                    resource: BindingResource::TextureView(&pre_scale_ref.view),
                                },
                                BindGroupEntry {
                                    binding: 1,
                                    resource: self.hdr_peak_storage.as_entire_binding(),
                                },
                            ],
                        });
                        self.hdr_peak_bg_cache = Some((pre_scale_ref.gen, bg));
                    }
                    let hp_bg = &self.hdr_peak_bg_cache.as_ref().unwrap().1;
                    {
                        let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                            label: Some("mpv-wgpu-hdr-peak-pass"),
                            timestamp_writes: None,
                        });
                        cpass.set_pipeline(hp_pipe);
                        cpass.set_bind_group(0, hp_bg, &[]);
                        cpass.dispatch_workgroups(1, 1, 1);
                    }
                    encoder.copy_buffer_to_buffer(
                        &self.hdr_peak_storage,
                        0,
                        &self.hdr_peak_ubuf,
                        0,
                        std::mem::size_of::<PeakUniforms>() as u64,
                    );
                    self.record_pass_time("hdr_compute_peak", t_hp.elapsed().as_nanos() as u64);
                }
            } else {
                self.dev.queue.write_buffer(&self.hdr_peak_ubuf, 0, bytemuck::bytes_of(&PeakUniforms::zeroed()));
            }

            if params.scale_algo != MpvWgpuScaleAlgo::Bilinear && (scale_tw != vw || scale_th != vh) {
                let t1 = Instant::now();
                ensure_intermediate(
                    &self.dev.device,
                    &mut self.lin_scale_h,
                    scale_tw,
                    vh,
                    "mpv-wgpu-scale-h",
                );
                ensure_intermediate(
                    &self.dev.device,
                    &mut self.lin_scale_v,
                    scale_tw,
                    scale_th,
                    "mpv-wgpu-scale-v",
                );

                let algo_id = match params.scale_algo {
                    MpvWgpuScaleAlgo::Bilinear => 0,
                    MpvWgpuScaleAlgo::Bicubic => 1,
                    MpvWgpuScaleAlgo::Mitchell => 2,
                    MpvWgpuScaleAlgo::Lanczos3 => 3,
                };

                let su_h = ScaleUniforms {
                    src_size: [vw as f32, vh as f32],
                    dst_size: [scale_tw as f32, vh as f32],
                    axis: [1.0, 0.0],
                    algo: algo_id,
                    _pad: 0,
                };
                self.dev
                    .queue
                    .write_buffer(&self.scale_h_ubuf, 0, bytemuck::bytes_of(&su_h));

                let lin_src_ref = if active_lin_is_interp {
                    self.lin_interp.as_ref().unwrap()
                } else {
                    self.lin_src.as_ref().unwrap()
                };
                let need_sh = match &self.scale_h_bg_cache {
                    Some((g, _)) => *g != lin_src_ref.gen,
                    None => true,
                };
                if need_sh {
                    let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                        label: Some("mpv-wgpu-scale-h-bg"),
                        layout: &self.scale_bgl,
                        entries: &[
                            BindGroupEntry {
                                binding: 0,
                                resource: self.scale_h_ubuf.as_entire_binding(),
                            },
                            BindGroupEntry {
                                binding: 1,
                                resource: BindingResource::Sampler(&self.nearest_sampler),
                            },
                            BindGroupEntry {
                                binding: 2,
                                resource: BindingResource::TextureView(&lin_src_ref.view),
                            },
                        ],
                    });
                    self.scale_h_bg_cache = Some((lin_src_ref.gen, bg));
                }
                let scale_h_bg = &self.scale_h_bg_cache.as_ref().unwrap().1;

                {
                    let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                        label: Some("mpv-wgpu-scale-h-pass"),
                        color_attachments: &[Some(RenderPassColorAttachment {
                            view: &self.lin_scale_h.as_ref().unwrap().view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: Operations {
                                load: LoadOp::Clear(Color::BLACK),
                                store: StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rpass.set_pipeline(&self.scale_pipe);
                    rpass.set_bind_group(0, scale_h_bg, &[]);
                    rpass.draw(0..3, 0..1);
                }

                let su_v = ScaleUniforms {
                    src_size: [scale_tw as f32, vh as f32],
                    dst_size: [scale_tw as f32, scale_th as f32],
                    axis: [0.0, 1.0],
                    algo: algo_id,
                    _pad: 0,
                };
                self.dev
                    .queue
                    .write_buffer(&self.scale_v_ubuf, 0, bytemuck::bytes_of(&su_v));

                let scale_h_ref = self.lin_scale_h.as_ref().unwrap();
                let need_sv = match &self.scale_v_bg_cache {
                    Some((g, _)) => *g != scale_h_ref.gen,
                    None => true,
                };
                if need_sv {
                    let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                        label: Some("mpv-wgpu-scale-v-bg"),
                        layout: &self.scale_bgl,
                        entries: &[
                            BindGroupEntry {
                                binding: 0,
                                resource: self.scale_v_ubuf.as_entire_binding(),
                            },
                            BindGroupEntry {
                                binding: 1,
                                resource: BindingResource::Sampler(&self.nearest_sampler),
                            },
                            BindGroupEntry {
                                binding: 2,
                                resource: BindingResource::TextureView(&scale_h_ref.view),
                            },
                        ],
                    });
                    self.scale_v_bg_cache = Some((scale_h_ref.gen, bg));
                }
                let scale_v_bg = &self.scale_v_bg_cache.as_ref().unwrap().1;

                {
                    let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                        label: Some("mpv-wgpu-scale-v-pass"),
                        color_attachments: &[Some(RenderPassColorAttachment {
                            view: &self.lin_scale_v.as_ref().unwrap().view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: Operations {
                                load: LoadOp::Clear(Color::BLACK),
                                store: StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rpass.set_pipeline(&self.scale_pipe);
                    rpass.set_bind_group(0, scale_v_bg, &[]);
                    rpass.draw(0..3, 0..1);
                }

                lin_src_w = scale_tw;
                lin_src_h = scale_th;
                source_for_tonemap = TonemapSrc::LinScaleV;
                self.record_pass_time("scale_2pass", t1.elapsed().as_nanos() as u64);
            } else {
                lin_src_w = vw;
                lin_src_h = vh;
                source_for_tonemap = if active_lin_is_interp {
                    TonemapSrc::LinInterp
                } else {
                    TonemapSrc::LinSrc
                };
            }
        } else {
            self.dev.queue.write_buffer(&self.hdr_peak_ubuf, 0, bytemuck::bytes_of(&PeakUniforms::zeroed()));
        }

        // Pass 3: Gamut, Tonemap, Dither & Output (into target_view or user_src if user shader active)
        let t2 = Instant::now();
        let out_u = OutputUniforms {
            gamut_col0: gamut_cols[0],
            gamut_col1: gamut_cols[1],
            gamut_col2: gamut_cols[2],
            bg_rgba: params.bg_rgba,
            src_uv_rect: src_uv,
            dst_px_rect: dst_px,
            target_size: [tw as f32, th as f32],
            rotate_steps: rot_steps,
            vflip: u32::from(params.vflip),
            tonemap_algo: params.tone_map as u32,
            is_hdr_src: u32::from(is_hdr_src),
            is_hdr_dst,
            src_peak: src_peak_nits / 203.0,
            dst_peak: dst_peak_nits / 203.0,
            dither_depth,
            has_icc_lut: u32::from(self.has_icc_lut),
            has_frame: u32::from(has_video),
        };
        self.dev
            .queue
            .write_buffer(&self.tonemap_ubuf, 0, bytemuck::bytes_of(&out_u));

        let fallback_view = &self.video_pool.dummy_view;
        let _ = (lin_src_w, lin_src_h);
        let (tonemap_src_view, tm_src_gen) = match source_for_tonemap {
            TonemapSrc::None => (fallback_view, 0u64),
            TonemapSrc::LinSrc => {
                let r = self.lin_src.as_ref().unwrap();
                (&r.view, r.gen)
            }
            TonemapSrc::LinInterp => {
                let r = self.lin_interp.as_ref().unwrap();
                (&r.view, r.gen)
            }
            TonemapSrc::LinScaleV => {
                let r = self.lin_scale_v.as_ref().unwrap();
                (&r.view, r.gen)
            }
        };
        let need_tm_bg = match &self.tonemap_bg_cache {
            Some((sg, ig, _)) => *sg != tm_src_gen || *ig != self.icc_generation,
            None => true,
        };
        if need_tm_bg {
            let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                label: Some("mpv-wgpu-tonemap-bg"),
                layout: &self.tonemap_bgl,
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: self.tonemap_ubuf.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(&self.linear_sampler),
                    },
                    BindGroupEntry {
                        binding: 2,
                        resource: BindingResource::TextureView(tonemap_src_view),
                    },
                    BindGroupEntry {
                        binding: 3,
                        resource: BindingResource::TextureView(&self.icc_lut_view),
                    },
                    BindGroupEntry {
                        binding: 4,
                        resource: self.hdr_peak_ubuf.as_entire_binding(),
                    },
                ],
            });
            self.tonemap_bg_cache = Some((tm_src_gen, self.icc_generation, bg));
        }
        let tonemap_bg = &self.tonemap_bg_cache.as_ref().unwrap().2;

        if use_user_shader {
            ensure_intermediate_fmt(
                &self.dev.device,
                &mut self.user_src,
                tw,
                th,
                target_format,
                "mpv-wgpu-user-src",
            );
            if !self.user_shader_pipes.contains_key(&target_format) {
                let mod_ref = self.user_shader_module.as_ref().unwrap();
                let pipe = create_fullscreen_pipeline(
                    &self.dev.device,
                    "mpv-wgpu-user-pipe",
                    &self.user_shader_bgl,
                    mod_ref,
                    target_format,
                    None,
                );
                self.user_shader_pipes.insert(target_format, pipe);
            }
        }

        let tonemap_dst_view = if use_user_shader {
            &self.user_src.as_ref().unwrap().view
        } else {
            target_view
        };

        {
            let pipes = self.target_pipes.get(&target_format).unwrap();
            let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("mpv-wgpu-tonemap-pass"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: tonemap_dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color {
                            r: params.bg_rgba[0] as f64,
                            g: params.bg_rgba[1] as f64,
                            b: params.bg_rgba[2] as f64,
                            a: params.bg_rgba[3] as f64,
                        }),
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(&pipes.tonemap_pipe);
            rpass.set_bind_group(0, tonemap_bg, &[]);
            rpass.draw(0..3, 0..1);
        }
        self.record_pass_time("tonemap_output", t2.elapsed().as_nanos() as u64);

        if use_user_shader {
            let t_usr = Instant::now();
            let usr_ref = self.user_src.as_ref().unwrap();
            let need_usr = match &self.user_bg_cache {
                Some((ug, _)) => *ug != usr_ref.gen,
                None => true,
            };
            if need_usr {
                let bg = self.dev.device.create_bind_group(&BindGroupDescriptor {
                    label: Some("mpv-wgpu-user-bg"),
                    layout: &self.user_shader_bgl,
                    entries: &[
                        BindGroupEntry {
                            binding: 0,
                            resource: BindingResource::Sampler(&self.linear_sampler),
                        },
                        BindGroupEntry {
                            binding: 1,
                            resource: BindingResource::TextureView(&usr_ref.view),
                        },
                    ],
                });
                self.user_bg_cache = Some((usr_ref.gen, bg));
            }
            let user_bg = &self.user_bg_cache.as_ref().unwrap().1;
            let pipe = self.user_shader_pipes.get(&target_format).unwrap();
            let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("mpv-wgpu-user-pass"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(pipe);
            rpass.set_bind_group(0, user_bg, &[]);
            rpass.draw(0..3, 0..1);
            self.record_pass_time("user_shader", t_usr.elapsed().as_nanos() as u64);
        }
        }

        // Pass 4: OSD / Subtitles
        self.osd.prepare_vertices(&self.dev.device, &self.dev.queue, tw, th);
        let has_osd = self.osd.slots.iter().any(|s| s.num_vertices > 0);
        if has_osd {
            let t3 = Instant::now();
            let pipes = self.target_pipes.get(&target_format).unwrap();
            let mut rpass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: Some("mpv-wgpu-osd-pass"),
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: target_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(&pipes.osd_pipe);
            for slot in &self.osd.slots {
                if slot.num_vertices == 0 {
                    continue;
                }
                let (Some(bg), Some(vb)) = (slot.bind_group.as_ref(), slot.vertex_buf.as_ref()) else {
                    continue;
                };
                let uni_bg = match slot.format {
                    MpvWgpuOsdFormat::LibassA8 => &self.osd_libass_bg,
                    MpvWgpuOsdFormat::BgraPremul => &self.osd_bgra_bg,
                    MpvWgpuOsdFormat::Empty => continue,
                };
                rpass.set_bind_group(0, bg, &[]);
                rpass.set_bind_group(1, uni_bg, &[]);
                rpass.set_vertex_buffer(0, vb.slice(..));
                rpass.draw(0..slot.num_vertices, 0..1);
            }
            self.record_pass_time("osd_composite", t3.elapsed().as_nanos() as u64);
        }

        self.dev.queue.submit(Some(encoder.finish()));
        Ok(())
    }

    pub fn screenshot_rgba_into(
        &mut self,
        params: &MpvWgpuRenderParams,
        width: u32,
        height: u32,
        dst: &mut [u8],
        dst_stride: usize,
    ) -> Result<(), String> {
        let w = width.max(1);
        let h = height.max(1);
        let unpadded_bpr = (w as usize) * 4;
        if dst_stride < unpadded_bpr {
            return Err(format!(
                "Destination stride ({dst_stride}) smaller than row width ({unpadded_bpr})"
            ));
        }
        let needed = dst_stride
            .checked_mul(h as usize)
            .ok_or_else(|| "Readback buffer size overflow".to_string())?;
        if dst.len() < needed {
            return Err(format!(
                "Destination buffer too small ({} < {needed})",
                dst.len()
            ));
        }

        let reuse = matches!(self.readback.as_ref(), Some(rb) if rb.w == w && rb.h == h);
        if !reuse {
            let tex = self.dev.device.create_texture(&TextureDescriptor {
                label: Some("mpv-wgpu-screenshot"),
                size: Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = tex.create_view(&TextureViewDescriptor::default());
            let align = COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded_bpr = (w * 4).div_ceil(align) * align;
            let buf_size = (padded_bpr as u64) * (h as u64);
            let buf = self.dev.device.create_buffer(&BufferDescriptor {
                label: Some("mpv-wgpu-readback"),
                size: buf_size,
                usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.readback = Some(ReadbackTarget {
                w,
                h,
                padded_bpr,
                tex,
                view,
                buf,
            });
        }

        let (view, padded_bpr) = {
            let rb = self.readback.as_ref().unwrap();
            (rb.view.clone(), rb.padded_bpr)
        };

        let mut p = *params;
        p.target_w = w;
        p.target_h = h;
        self.render_to_view(&view, TextureFormat::Rgba8Unorm, &p)?;

        let rb = self.readback.as_ref().unwrap();
        let mut encoder = self
            .dev
            .device
            .create_command_encoder(&CommandEncoderDescriptor {
                label: Some("mpv-wgpu-readback-enc"),
            });
        encoder.copy_texture_to_buffer(
            TexelCopyTextureInfo {
                texture: &rb.tex,
                mip_level: 0,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            TexelCopyBufferInfo {
                buffer: &rb.buf,
                layout: TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(h),
                },
            },
            Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.dev.queue.submit(Some(encoder.finish()));

        let slice = rb.buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.dev.device.poll(PollType::wait_indefinitely());
        rx.recv()
            .map_err(|_| "Readback channel closed".to_string())?
            .map_err(|e| format!("Map failed: {e:?}"))?;

        {
            let mapped = slice
                .get_mapped_range()
                .map_err(|e| format!("get_mapped_range failed: {e:?}"))?;
            if dst_stride == unpadded_bpr && padded_bpr as usize == unpadded_bpr {
                dst[..needed].copy_from_slice(&mapped[..needed]);
            } else {
                for row in 0..(h as usize) {
                    let src_off = row * (padded_bpr as usize);
                    let dst_off = row * dst_stride;
                    dst[dst_off..dst_off + unpadded_bpr]
                        .copy_from_slice(&mapped[src_off..src_off + unpadded_bpr]);
                }
            }
        }
        rb.buf.unmap();
        Ok(())
    }

    pub fn screenshot_rgba(
        &mut self,
        params: &MpvWgpuRenderParams,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, String> {
        let w = width.max(1);
        let h = height.max(1);
        let stride = (w as usize) * 4;
        let mut out = vec![0u8; stride * (h as usize)];
        self.screenshot_rgba_into(params, w, h, &mut out, stride)?;
        Ok(out)
    }

    fn record_pass_time(&mut self, name: &str, ns: u64) {
        let idx = self.perf.count as usize;
        if idx >= self.perf.passes.len() {
            return;
        }
        let mut entry = MpvWgpuPassTiming::default();
        entry.duration_ns = ns;
        let bytes = name.as_bytes();
        let len = bytes.len().min(entry.name.len() - 1);
        entry.name[..len].copy_from_slice(&bytes[..len]);
        self.perf.passes[idx] = entry;
        self.perf.count += 1;
    }
}

fn chroma_dims(fmt: MpvWgpuPixelFormat, w: u32, h: u32) -> (u32, u32) {
    match fmt {
        MpvWgpuPixelFormat::Nv12
        | MpvWgpuPixelFormat::Nv21
        | MpvWgpuPixelFormat::P010
        | MpvWgpuPixelFormat::P016
        | MpvWgpuPixelFormat::Yuv420p
        | MpvWgpuPixelFormat::Yuv420p10
        | MpvWgpuPixelFormat::Yuv420p12
        | MpvWgpuPixelFormat::Yuv420p16 => (w.div_ceil(2), h.div_ceil(2)),
        MpvWgpuPixelFormat::Yuv422p | MpvWgpuPixelFormat::Yuv422p10 => (w.div_ceil(2), h),
        _ => (w, h),
    }
}

fn effective_dst_size(params: &MpvWgpuRenderParams, tw: u32, th: u32) -> (u32, u32) {
    let w = (params.dst_rect.x1 - params.dst_rect.x0).max(0) as u32;
    let h = (params.dst_rect.y1 - params.dst_rect.y0).max(0) as u32;
    if w > 0 && h > 0 {
        (w, h)
    } else {
        (tw, th)
    }
}

fn compute_rects(
    params: &MpvWgpuRenderParams,
    vw: u32,
    vh: u32,
    tw: u32,
    th: u32,
) -> ([f32; 4], [f32; 4]) {
    let src_uv = if params.src_rect.x1 > params.src_rect.x0 && params.src_rect.y1 > params.src_rect.y0 {
        [
            params.src_rect.x0 as f32 / vw as f32,
            params.src_rect.y0 as f32 / vh as f32,
            params.src_rect.x1 as f32 / vw as f32,
            params.src_rect.y1 as f32 / vh as f32,
        ]
    } else {
        [0.0, 0.0, 1.0, 1.0]
    };

    let dst_px = if params.dst_rect.x1 > params.dst_rect.x0 && params.dst_rect.y1 > params.dst_rect.y0 {
        [
            params.dst_rect.x0 as f32,
            params.dst_rect.y0 as f32,
            params.dst_rect.x1 as f32,
            params.dst_rect.y1 as f32,
        ]
    } else {
        [0.0, 0.0, tw as f32, th as f32]
    };

    (src_uv, dst_px)
}

fn ensure_intermediate(
    device: &wgpu::Device,
    slot: &mut Option<IntermediateTex>,
    w: u32,
    h: u32,
    label: &str,
) {
    ensure_intermediate_fmt(device, slot, w, h, TextureFormat::Rgba16Float, label);
}

fn ensure_intermediate_fmt(
    device: &wgpu::Device,
    slot: &mut Option<IntermediateTex>,
    w: u32,
    h: u32,
    format: TextureFormat,
    label: &str,
) {
    let w = w.max(1);
    let h = h.max(1);
    if let Some(existing) = slot.as_ref() {
        if existing.w == w && existing.h == h && existing._tex.format() == format {
            return;
        }
    }
    let tex = device.create_texture(&TextureDescriptor {
        label: Some(label),
        size: Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: TextureUsages::RENDER_ATTACHMENT
            | TextureUsages::TEXTURE_BINDING
            | TextureUsages::COPY_SRC
            | TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = tex.create_view(&TextureViewDescriptor::default());
    static NEXT_TEX_GEN: AtomicU64 = AtomicU64::new(1);
    *slot = Some(IntermediateTex {
        w,
        h,
        gen: NEXT_TEX_GEN.fetch_add(1, Ordering::Relaxed),
        _tex: tex,
        view,
    });
}

fn create_fullscreen_pipeline(
    device: &wgpu::Device,
    label: &str,
    bgl: &BindGroupLayout,
    shader: &wgpu::ShaderModule,
    format: TextureFormat,
    blend: Option<BlendState>,
) -> RenderPipeline {
    let layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some(label),
        bind_group_layouts: &[Some(bgl)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(&layout),
        vertex: VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState {
                format,
                blend,
                write_mask: ColorWrites::ALL,
            })],
        }),
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_uniform_buffer(device: &wgpu::Device, label: &str, size: usize) -> Buffer {
    device.create_buffer(&BufferDescriptor {
        label: Some(label),
        size: size.max(16) as u64,
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn uniform_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::VERTEX_FRAGMENT,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn sampler_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::Sampler(SamplerBindingType::Filtering),
        count: None,
    }
}

fn tex2d_float_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::Texture {
            sample_type: TextureSampleType::Float { filterable: true },
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn tex2d_uint_entry(binding: u32) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility: ShaderStages::FRAGMENT,
        ty: BindingType::Texture {
            sample_type: TextureSampleType::Uint,
            view_dimension: TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}
