use std::ffi::c_void;
use std::num::NonZeroU64;
use std::ptr::NonNull;
use std::sync::Arc;

use raw_window_handle::{
    AndroidNdkWindowHandle, AppKitWindowHandle, RawDisplayHandle, RawWindowHandle,
    WaylandDisplayHandle, WaylandWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
    XlibDisplayHandle, XlibWindowHandle,
};
use wgpu::{
    Adapter, Backends, CompositeAlphaMode, Device, DeviceDescriptor, ExperimentalFeatures,
    Features, Instance, InstanceDescriptor, InstanceFlags, Limits, MemoryHints, PowerPreference,
    PresentMode, Queue, RequestAdapterOptions, Surface, SurfaceCapabilities, SurfaceColorSpace,
    SurfaceConfiguration, SurfaceTargetUnsafe, TextureFormat, TextureUsages, Trace,
};

use crate::types::*;

pub struct WgpuDeviceState {
    pub instance: Option<Instance>,
    pub surface: Option<Surface<'static>>,
    pub surface_config: Option<SurfaceConfiguration>,
    pub surface_caps: Option<SurfaceCapabilities>,
    pub adapter: Option<Adapter>,
    pub device: Arc<Device>,
    pub queue: Arc<Queue>,
    pub target_format: TextureFormat,
    pub target_color_space: SurfaceColorSpace,
    pub supports_16bit_norm: bool,
    pub supports_timestamps: bool,
    pub hdr_active: bool,
    pub hdr_headroom: f32,
    pub adapter_name: String,
    pub backend_name: String,
    pub width: u32,
    pub height: u32,
    pub vsync: bool,
    pub want_alpha: bool,
    pub hdr_mode: MpvWgpuHdrMode,
}

impl WgpuDeviceState {
    pub fn new_owned(cfg: &MpvWgpuConfig, surf_desc: &MpvWgpuSurfaceDesc) -> Result<Self, String> {
        let backends = match cfg.backend {
            MpvWgpuBackend::Auto => Backends::all(),
            MpvWgpuBackend::Vulkan => Backends::VULKAN,
            MpvWgpuBackend::Metal => Backends::METAL,
            MpvWgpuBackend::Dx12 => Backends::DX12,
            MpvWgpuBackend::Gl => Backends::GL,
        };

        let mut flags = InstanceFlags::default();
        if cfg.debug {
            flags |= InstanceFlags::VALIDATION | InstanceFlags::DEBUG;
        }

        let mut desc = InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        desc.flags = flags;

        let instance = Instance::new(desc);

        let surface = create_surface_from_desc(&instance, surf_desc)?;

        let power_preference = match cfg.power_pref {
            MpvWgpuPowerPref::Auto | MpvWgpuPowerPref::High => PowerPreference::HighPerformance,
            MpvWgpuPowerPref::Low => PowerPreference::LowPower,
        };

        let adapter = pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
            power_preference,
            force_fallback_adapter: false,
            compatible_surface: surface.as_ref(),
            apply_limit_buckets: false,
        }))
        .or_else(|_| {
            if cfg.allow_software {
                pollster::block_on(instance.request_adapter(&RequestAdapterOptions {
                    power_preference: PowerPreference::None,
                    force_fallback_adapter: true,
                    compatible_surface: surface.as_ref(),
                    apply_limit_buckets: false,
                }))
            } else {
                Err(wgpu::RequestAdapterError::NotFound {
                    active_backends: backends,
                    requested_backends: backends,
                    supported_backends: backends,
                    no_fallback_backends: Backends::empty(),
                    no_adapter_backends: Backends::empty(),
                    incompatible_surface_backends: Backends::empty(),
                })
            }
        })
        .map_err(|e| format!("Failed to find suitable wgpu adapter: {e:?}"))?;

        let info = adapter.get_info();
        let adapter_name = info.name.clone();
        let backend_name = format!("{:?}", info.backend);

        let avail = adapter.features();
        let supports_16bit_norm = avail.contains(Features::TEXTURE_FORMAT_16BIT_NORM);
        let supports_timestamps = avail.contains(Features::TIMESTAMP_QUERY);

        let mut req_features = Features::empty();
        if supports_16bit_norm {
            req_features |= Features::TEXTURE_FORMAT_16BIT_NORM;
        }
        if supports_timestamps {
            req_features |= Features::TIMESTAMP_QUERY;
        }

        let limits = adapter.limits();
        let (device, queue) = pollster::block_on(adapter.request_device(&DeviceDescriptor {
            label: Some("mpv-wgpu-device"),
            required_features: req_features,
            required_limits: Limits::downlevel_defaults().using_resolution(limits),
            experimental_features: ExperimentalFeatures::disabled(),
            memory_hints: MemoryHints::Performance,
            trace: Trace::Off,
            default_queue: Default::default(),
        }))
        .map_err(|e| format!("Failed to create wgpu device: {e:?}"))?;

        let mut state = Self {
            instance: Some(instance),
            surface,
            surface_config: None,
            surface_caps: None,
            adapter: Some(adapter),
            device: Arc::new(device),
            queue: Arc::new(queue),
            target_format: TextureFormat::Rgba8Unorm,
            target_color_space: SurfaceColorSpace::Auto,
            supports_16bit_norm,
            supports_timestamps,
            hdr_active: false,
            hdr_headroom: 1.0,
            adapter_name,
            backend_name,
            width: cfg.width.max(1),
            height: cfg.height.max(1),
            vsync: cfg.vsync,
            want_alpha: cfg.want_alpha,
            hdr_mode: cfg.hdr_mode,
        };

        state.configure_surface(cfg.width, cfg.height)?;
        Ok(state)
    }

    pub fn from_external(
        device: Arc<Device>,
        queue: Arc<Queue>,
        target_format: TextureFormat,
        width: u32,
        height: u32,
    ) -> Self {
        let feats = device.features();
        Self {
            instance: None,
            surface: None,
            surface_config: None,
            surface_caps: None,
            adapter: None,
            device,
            queue,
            target_format,
            target_color_space: SurfaceColorSpace::Auto,
            supports_16bit_norm: feats.contains(Features::TEXTURE_FORMAT_16BIT_NORM),
            supports_timestamps: feats.contains(Features::TIMESTAMP_QUERY),
            hdr_active: matches!(
                target_format,
                TextureFormat::Rgba16Float | TextureFormat::Rgb10a2Unorm
            ),
            hdr_headroom: 1.0,
            adapter_name: "External wgpu::Device".to_string(),
            backend_name: "External".to_string(),
            width: width.max(1),
            height: height.max(1),
            vsync: true,
            want_alpha: false,
            hdr_mode: MpvWgpuHdrMode::Auto,
        }
    }

    pub fn configure_surface(&mut self, width: u32, height: u32) -> Result<(), String> {
        let (Some(surface), Some(adapter)) = (self.surface.as_ref(), self.adapter.as_ref()) else {
            self.width = width.max(1);
            self.height = height.max(1);
            return Ok(());
        };

        if width == 0 || height == 0 {
            return Ok(());
        }

        let caps = surface.get_capabilities(adapter);
        let (format, color_space, hdr_active) = choose_surface_format(&caps, self.hdr_mode);
        let present_mode = choose_present_mode(&caps, self.vsync);
        let alpha_mode = choose_alpha_mode(&caps, self.want_alpha);

        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space,
            width,
            height,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };

        surface.configure(&self.device, &config);

        self.target_format = format;
        self.target_color_space = color_space;
        self.hdr_active = hdr_active;
        self.width = width;
        self.height = height;
        self.surface_config = Some(config);
        self.surface_caps = Some(caps);
        Ok(())
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        if width == 0 || height == 0 {
            return Ok(());
        }
        if self.width == width && self.height == height && self.surface_config.is_some() {
            return Ok(());
        }
        self.configure_surface(width, height)
    }

    pub fn set_vsync(&mut self, vsync: bool) -> Result<(), String> {
        if self.vsync == vsync {
            return Ok(());
        }
        self.vsync = vsync;
        self.configure_surface(self.width, self.height)
    }
}

fn choose_surface_format(
    caps: &SurfaceCapabilities,
    hdr_mode: MpvWgpuHdrMode,
) -> (TextureFormat, SurfaceColorSpace, bool) {
    if hdr_mode == MpvWgpuHdrMode::Enable {
        // Prefer 16-bit extended linear or 10-bit PQ when explicitly requested and supported
        for fc in &caps.format_capabilities {
            if fc.format == TextureFormat::Rgba16Float
                && fc
                    .color_spaces
                    .contains(wgpu::SurfaceColorSpaces::EXTENDED_SRGB_LINEAR)
            {
                return (fc.format, SurfaceColorSpace::ExtendedSrgbLinear, true);
            }
            if fc.format == TextureFormat::Rgb10a2Unorm
                && fc.color_spaces.contains(wgpu::SurfaceColorSpaces::BT2100_PQ)
            {
                return (fc.format, SurfaceColorSpace::Bt2100Pq, true);
            }
        }
    }

    // Prefer non-sRGB linear/normalized 8-bit formats so our WGSL shader controls OETF + dithering cleanly
    for preferred in [
        TextureFormat::Bgra8Unorm,
        TextureFormat::Rgba8Unorm,
        TextureFormat::Rgb10a2Unorm,
    ] {
        if caps.formats.contains(&preferred) {
            return (preferred, SurfaceColorSpace::Auto, false);
        }
    }

    let fallback = caps
        .formats
        .first()
        .copied()
        .unwrap_or(TextureFormat::Bgra8Unorm);
    (fallback, SurfaceColorSpace::Auto, false)
}

fn choose_present_mode(caps: &SurfaceCapabilities, vsync: bool) -> PresentMode {
    if vsync {
        if caps.present_modes.contains(&PresentMode::Fifo) {
            PresentMode::Fifo
        } else {
            PresentMode::AutoVsync
        }
    } else if caps.present_modes.contains(&PresentMode::Mailbox) {
        PresentMode::Mailbox
    } else if caps.present_modes.contains(&PresentMode::Immediate) {
        PresentMode::Immediate
    } else {
        PresentMode::AutoNoVsync
    }
}

fn choose_alpha_mode(caps: &SurfaceCapabilities, want_alpha: bool) -> CompositeAlphaMode {
    if want_alpha {
        if caps.alpha_modes.contains(&CompositeAlphaMode::PreMultiplied) {
            return CompositeAlphaMode::PreMultiplied;
        }
        if caps.alpha_modes.contains(&CompositeAlphaMode::PostMultiplied) {
            return CompositeAlphaMode::PostMultiplied;
        }
    }
    if caps.alpha_modes.contains(&CompositeAlphaMode::Opaque) {
        CompositeAlphaMode::Opaque
    } else {
        caps.alpha_modes
            .first()
            .copied()
            .unwrap_or(CompositeAlphaMode::Auto)
    }
}

fn create_surface_from_desc(
    instance: &Instance,
    surf: &MpvWgpuSurfaceDesc,
) -> Result<Option<Surface<'static>>, String> {
    match surf.kind {
        MpvWgpuSurfaceKind::Headless => Ok(None),
        MpvWgpuSurfaceKind::Wayland => {
            let dpy = NonNull::new(surf.display).ok_or("Wayland display is null")?;
            let wl_surf = NonNull::new(surf.window).ok_or("Wayland surface is null")?;
            let raw_display_handle =
                Some(RawDisplayHandle::Wayland(WaylandDisplayHandle::new(dpy)));
            let raw_window_handle = RawWindowHandle::Wayland(WaylandWindowHandle::new(wl_surf));
            let s = unsafe {
                instance.create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle,
                    raw_window_handle,
                })
            }
            .map_err(|e| format!("Failed to create Wayland wgpu surface: {e:?}"))?;
            Ok(Some(s))
        }
        MpvWgpuSurfaceKind::Xlib => {
            let dpy = NonNull::new(surf.display);
            let win = surf.window as usize as std::os::raw::c_ulong;
            if win == 0 {
                return Err("X11 Window ID is 0".to_string());
            }
            let raw_display_handle =
                Some(RawDisplayHandle::Xlib(XlibDisplayHandle::new(dpy, 0)));
            let raw_window_handle = RawWindowHandle::Xlib(XlibWindowHandle::new(win));
            let s = unsafe {
                instance.create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle,
                    raw_window_handle,
                })
            }
            .map_err(|e| format!("Failed to create Xlib wgpu surface: {e:?}"))?;
            Ok(Some(s))
        }
        MpvWgpuSurfaceKind::Win32 => {
            let hwnd = NonZeroU64::new(surf.window as usize as u64)
                .and_then(|_| std::num::NonZeroIsize::new(surf.window as isize))
                .ok_or("Win32 HWND is null")?;
            let mut win_handle = Win32WindowHandle::new(hwnd);
            win_handle.hinstance = std::num::NonZeroIsize::new(surf.display as isize);
            let raw_display_handle = Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new()));
            let raw_window_handle = RawWindowHandle::Win32(win_handle);
            let s = unsafe {
                instance.create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle,
                    raw_window_handle,
                })
            }
            .map_err(|e| format!("Failed to create Win32 wgpu surface: {e:?}"))?;
            Ok(Some(s))
        }
        MpvWgpuSurfaceKind::Metal => {
            #[cfg(target_vendor = "apple")]
            {
                if surf.window.is_null() {
                    return Err("Metal CAMetalLayer is null".to_string());
                }
                let s = unsafe {
                    instance.create_surface_unsafe(SurfaceTargetUnsafe::CoreAnimationLayer(
                        surf.window,
                    ))
                }
                .map_err(|e| format!("Failed to create Metal wgpu surface: {e:?}"))?;
                Ok(Some(s))
            }
            #[cfg(not(target_vendor = "apple"))]
            {
                let _ = (surf.window, AppKitWindowHandle::new);
                Err("Metal surface requested on non-Apple target".to_string())
            }
        }
        MpvWgpuSurfaceKind::Android => {
            let nw = NonNull::new(surf.window).ok_or("Android ANativeWindow is null")?;
            let raw_window_handle =
                RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(nw));
            let s = unsafe {
                instance.create_surface_unsafe(SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: None,
                    raw_window_handle,
                })
            }
            .map_err(|e| format!("Failed to create Android wgpu surface: {e:?}"))?;
            Ok(Some(s))
        }
    }
}

pub fn make_nonnull_void(ptr: *mut c_void) -> Option<NonNull<c_void>> {
    NonNull::new(ptr)
}
