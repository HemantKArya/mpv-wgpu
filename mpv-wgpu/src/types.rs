use std::ffi::c_void;

pub const MPV_WGPU_MAX_OSD_PARTS: usize = 6;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuBackend {
    #[default]
    Auto = 0,
    Vulkan = 1,
    Metal = 2,
    Dx12 = 3,
    Gl = 4,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuPowerPref {
    #[default]
    Auto = 0,
    Low = 1,
    High = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuPixelFormat {
    #[default]
    Unknown = 0,
    Rgba8 = 1,
    Bgra8 = 2,
    Rgb0 = 3,
    Bgr0 = 4,
    Gray8 = 5,
    Gray16 = 6,
    Nv12 = 7,
    Nv21 = 8,
    P010 = 9,
    P016 = 10,
    Yuv420p = 11,
    Yuv422p = 12,
    Yuv444p = 13,
    Yuv420p10 = 14,
    Yuv420p12 = 15,
    Yuv420p16 = 16,
    Yuv422p10 = 17,
    Yuv444p10 = 18,
}

impl MpvWgpuPixelFormat {
    pub fn bit_depth(self) -> u32 {
        match self {
            Self::P010 | Self::Yuv420p10 | Self::Yuv422p10 | Self::Yuv444p10 => 10,
            Self::Yuv420p12 => 12,
            Self::Gray16 | Self::P016 | Self::Yuv420p16 => 16,
            _ => 8,
        }
    }

    pub fn is_16bit_storage(self) -> bool {
        matches!(
            self,
            Self::Gray16
                | Self::P010
                | Self::P016
                | Self::Yuv420p10
                | Self::Yuv420p12
                | Self::Yuv420p16
                | Self::Yuv422p10
                | Self::Yuv444p10
        )
    }

    pub fn is_rgb(self) -> bool {
        matches!(self, Self::Rgba8 | Self::Bgra8 | Self::Rgb0 | Self::Bgr0)
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuColorMatrix {
    #[default]
    Auto = 0,
    Bt601 = 1,
    Bt709 = 2,
    Bt2020Ncl = 3,
    Bt2020Cl = 4,
    Smpte240m = 5,
    Rgb = 6,
    Xyz = 7,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuColorLevels {
    #[default]
    Limited = 0,
    Full = 1,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuColorPrimaries {
    #[default]
    Auto = 0,
    Bt709 = 1,
    Bt601_525 = 2,
    Bt601_625 = 3,
    Bt2020 = 4,
    DisplayP3 = 5,
    Srgb = 6,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuTransfer {
    #[default]
    Auto = 0,
    Bt1886 = 1,
    Srgb = 2,
    Linear = 3,
    Pq = 4,
    Hlg = 5,
    Gamma22 = 6,
    Gamma28 = 7,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuChromaLoc {
    #[default]
    Left = 0,
    Center = 1,
    TopLeft = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuScaleAlgo {
    #[default]
    Bilinear = 0,
    Bicubic = 1,
    Mitchell = 2,
    Lanczos3 = 3,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuToneMap {
    #[default]
    Auto = 0,
    Bt2390 = 1,
    Spline = 2,
    Reinhard = 3,
    Mobius = 4,
    Hable = 5,
    Clip = 6,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuHdrMode {
    #[default]
    Auto = 0,
    Disable = 1,
    Enable = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuSurfaceKind {
    #[default]
    Headless = 0,
    Wayland = 1,
    Xlib = 2,
    Win32 = 3,
    Metal = 4,
    Android = 5,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuOsdFormat {
    #[default]
    Empty = 0,
    LibassA8 = 1,
    BgraPremul = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum MpvWgpuZeroCopyKind {
    #[default]
    None = 0,
    DmaBuf = 1,
    IoSurface = 2,
    DxgiHandle = 3,
    AndroidHardwareBuffer = 4,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct MpvWgpuRect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuColorSpace {
    pub matrix: MpvWgpuColorMatrix,
    pub levels: MpvWgpuColorLevels,
    pub primaries: MpvWgpuColorPrimaries,
    pub transfer: MpvWgpuTransfer,
    pub chroma_location: MpvWgpuChromaLoc,
    pub bit_depth: u32,
    pub max_luma: f32,
    pub min_luma: f32,
    pub max_cll: f32,
    pub max_fall: f32,
}

impl Default for MpvWgpuColorSpace {
    fn default() -> Self {
        Self {
            matrix: MpvWgpuColorMatrix::Auto,
            levels: MpvWgpuColorLevels::Limited,
            primaries: MpvWgpuColorPrimaries::Auto,
            transfer: MpvWgpuTransfer::Auto,
            chroma_location: MpvWgpuChromaLoc::Left,
            bit_depth: 8,
            max_luma: 0.0,
            min_luma: 0.0,
            max_cll: 0.0,
            max_fall: 0.0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuEqualizer {
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub hue: f32,
    pub gamma: f32,
}

impl Default for MpvWgpuEqualizer {
    fn default() -> Self {
        Self {
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            hue: 0.0,
            gamma: 1.0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuConfig {
    pub backend: MpvWgpuBackend,
    pub power_pref: MpvWgpuPowerPref,
    pub hdr_mode: MpvWgpuHdrMode,
    pub width: u32,
    pub height: u32,
    pub allow_software: bool,
    pub vsync: bool,
    pub want_alpha: bool,
    pub debug: bool,
    pub zero_copy: bool,
}

impl Default for MpvWgpuConfig {
    fn default() -> Self {
        Self {
            backend: MpvWgpuBackend::Auto,
            power_pref: MpvWgpuPowerPref::Auto,
            hdr_mode: MpvWgpuHdrMode::Auto,
            width: 1280,
            height: 720,
            allow_software: true,
            vsync: true,
            want_alpha: false,
            debug: false,
            zero_copy: true,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuSurfaceDesc {
    pub kind: MpvWgpuSurfaceKind,
    pub display: *mut c_void,
    pub window: *mut c_void,
}

impl Default for MpvWgpuSurfaceDesc {
    fn default() -> Self {
        Self {
            kind: MpvWgpuSurfaceKind::Headless,
            display: std::ptr::null_mut(),
            window: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuZeroCopyDesc {
    pub kind: MpvWgpuZeroCopyKind,
    pub num_planes: u32,
    pub fds: [i32; 4],
    pub offsets: [u32; 4],
    pub strides: [u32; 4],
    pub modifiers: [u64; 4],
    pub drm_format: u32,
    pub native_handle: *mut c_void,
}

impl Default for MpvWgpuZeroCopyDesc {
    fn default() -> Self {
        Self {
            kind: MpvWgpuZeroCopyKind::None,
            num_planes: 0,
            fds: [-1; 4],
            offsets: [0; 4],
            strides: [0; 4],
            modifiers: [0; 4],
            drm_format: 0,
            native_handle: std::ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuFrameDesc {
    pub format: MpvWgpuPixelFormat,
    pub width: u32,
    pub height: u32,
    pub num_planes: u32,
    pub planes: [*const u8; 4],
    pub strides: [u32; 4],
    pub color: MpvWgpuColorSpace,
    pub zero_copy: MpvWgpuZeroCopyDesc,
}

impl Default for MpvWgpuFrameDesc {
    fn default() -> Self {
        Self {
            format: MpvWgpuPixelFormat::Unknown,
            width: 0,
            height: 0,
            num_planes: 0,
            planes: [std::ptr::null(); 4],
            strides: [0; 4],
            color: MpvWgpuColorSpace::default(),
            zero_copy: MpvWgpuZeroCopyDesc::default(),
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct MpvWgpuOsdQuad {
    pub dst_x: i32,
    pub dst_y: i32,
    pub dst_w: i32,
    pub dst_h: i32,
    pub src_x: i32,
    pub src_y: i32,
    pub src_w: i32,
    pub src_h: i32,
    pub color_rgba: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuOsdPart {
    pub format: MpvWgpuOsdFormat,
    pub change_id: u64,
    pub atlas_data: *const u8,
    pub atlas_w: u32,
    pub atlas_h: u32,
    pub atlas_stride: u32,
    pub quads: *const MpvWgpuOsdQuad,
    pub num_quads: u32,
}

impl Default for MpvWgpuOsdPart {
    fn default() -> Self {
        Self {
            format: MpvWgpuOsdFormat::Empty,
            change_id: 0,
            atlas_data: std::ptr::null(),
            atlas_w: 0,
            atlas_h: 0,
            atlas_stride: 0,
            quads: std::ptr::null(),
            num_quads: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuRenderParams {
    pub target_w: u32,
    pub target_h: u32,
    pub src_rect: MpvWgpuRect,
    pub dst_rect: MpvWgpuRect,
    pub rotate_deg: i32,
    pub vflip: bool,
    pub bg_rgba: [f32; 4],
    pub scale_algo: MpvWgpuScaleAlgo,
    pub tone_map: MpvWgpuToneMap,
    pub deband: bool,
    pub deband_threshold: f32,
    pub deband_range: f32,
    pub deband_iterations: i32,
    pub dither_depth: f32,
    pub target_peak_nits: f32,
    pub equalizer: MpvWgpuEqualizer,
    pub has_frame: bool,
    pub interpolation: bool,
    pub interp_factor: f32,
    pub hdr_compute_peak: bool,
}

impl Default for MpvWgpuRenderParams {
    fn default() -> Self {
        Self {
            target_w: 1280,
            target_h: 720,
            src_rect: MpvWgpuRect::default(),
            dst_rect: MpvWgpuRect::default(),
            rotate_deg: 0,
            vflip: false,
            bg_rgba: [0.0, 0.0, 0.0, 1.0],
            scale_algo: MpvWgpuScaleAlgo::Bilinear,
            tone_map: MpvWgpuToneMap::Auto,
            deband: false,
            deband_threshold: 48.0,
            deband_range: 16.0,
            deband_iterations: 1,
            dither_depth: 0.0,
            target_peak_nits: 0.0,
            equalizer: MpvWgpuEqualizer::default(),
            has_frame: false,
            interpolation: false,
            interp_factor: 1.0,
            hdr_compute_peak: true,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuPassTiming {
    pub duration_ns: u64,
    pub name: [u8; 64],
}

impl Default for MpvWgpuPassTiming {
    fn default() -> Self {
        Self {
            duration_ns: 0,
            name: [0; 64],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct MpvWgpuPerfData {
    pub count: u32,
    pub passes: [MpvWgpuPassTiming; 16],
}

impl Default for MpvWgpuPerfData {
    fn default() -> Self {
        Self {
            count: 0,
            passes: [MpvWgpuPassTiming::default(); 16],
        }
    }
}
