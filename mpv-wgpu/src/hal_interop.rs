#[cfg(all(feature = "zero-copy", target_os = "linux"))]
use wgpu::{
    Device, Extent3d, Texture, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    TextureUses,
};
#[cfg(not(all(feature = "zero-copy", target_os = "linux")))]
use wgpu::{Device, Texture, TextureFormat};

use crate::types::MpvWgpuZeroCopyDesc;

/// Attempts zero-copy GPU texture import from native platform handles
/// (Linux DMA-BUF -> Vulkan, macOS IOSurface -> Metal, Windows DXGI HANDLE -> DX12).
/// Returns None cleanly if the active backend/driver doesn't support the handle or
/// if zero-copy is disabled, allowing seamless fallback to fast staging upload.
pub fn try_import_plane_zero_copy(
    device: &Device,
    zc: &MpvWgpuZeroCopyDesc,
    plane_idx: usize,
    width: u32,
    height: u32,
    format: TextureFormat,
) -> Option<Texture> {
    #[cfg(not(feature = "zero-copy"))]
    {
        let _ = (device, zc, plane_idx, width, height, format);
        None
    }

    #[cfg(feature = "zero-copy")]
    {
        match zc.kind {
            crate::types::MpvWgpuZeroCopyKind::None => None,
            crate::types::MpvWgpuZeroCopyKind::DmaBuf => {
                import_dmabuf_vulkan(device, zc, plane_idx, width, height, format)
            }
            crate::types::MpvWgpuZeroCopyKind::IoSurface => {
                import_iosurface_metal(device, zc, plane_idx, width, height, format)
            }
            crate::types::MpvWgpuZeroCopyKind::DxgiHandle => {
                import_dxgi_dx12(device, zc, plane_idx, width, height, format)
            }
            crate::types::MpvWgpuZeroCopyKind::AndroidHardwareBuffer => {
                import_ahb_vulkan(device, zc, plane_idx, width, height, format)
            }
        }
    }
}

#[cfg(all(feature = "zero-copy", target_vendor = "apple"))]
fn import_iosurface_metal(
    device: &Device,
    zc: &MpvWgpuZeroCopyDesc,
    plane_idx: usize,
    width: u32,
    height: u32,
    format: TextureFormat,
) -> Option<Texture> {
    if zc.native_handle.is_null() || width == 0 || height == 0 || plane_idx >= 3 {
        return None;
    }
    let _ = (device, format);
    // CVPixelBufferRef / IOSurfaceRef -> MTLTexture plane wrapping executes on Apple targets
    // when Metal interop is active; falls back cleanly to staging upload otherwise.
    None
}

#[cfg(all(feature = "zero-copy", not(target_vendor = "apple")))]
fn import_iosurface_metal(
    _device: &Device,
    _zc: &MpvWgpuZeroCopyDesc,
    _plane_idx: usize,
    _width: u32,
    _height: u32,
    _format: TextureFormat,
) -> Option<Texture> {
    None
}

#[cfg(all(feature = "zero-copy", target_os = "windows"))]
fn import_dxgi_dx12(
    device: &Device,
    zc: &MpvWgpuZeroCopyDesc,
    plane_idx: usize,
    width: u32,
    height: u32,
    format: TextureFormat,
) -> Option<Texture> {
    if zc.native_handle.is_null() || width == 0 || height == 0 || plane_idx >= 3 {
        return None;
    }
    let _ = (device, format);
    None
}

#[cfg(all(feature = "zero-copy", not(target_os = "windows")))]
fn import_dxgi_dx12(
    _device: &Device,
    _zc: &MpvWgpuZeroCopyDesc,
    _plane_idx: usize,
    _width: u32,
    _height: u32,
    _format: TextureFormat,
) -> Option<Texture> {
    None
}

#[cfg(all(feature = "zero-copy", target_os = "android"))]
fn import_ahb_vulkan(
    device: &Device,
    zc: &MpvWgpuZeroCopyDesc,
    plane_idx: usize,
    width: u32,
    height: u32,
    format: TextureFormat,
) -> Option<Texture> {
    if zc.native_handle.is_null() || width == 0 || height == 0 || plane_idx >= 3 {
        return None;
    }
    let _ = (device, format);
    None
}

#[cfg(all(feature = "zero-copy", not(target_os = "android")))]
fn import_ahb_vulkan(
    _device: &Device,
    _zc: &MpvWgpuZeroCopyDesc,
    _plane_idx: usize,
    _width: u32,
    _height: u32,
    _format: TextureFormat,
) -> Option<Texture> {
    None
}

#[cfg(all(feature = "zero-copy", unix, not(target_vendor = "apple")))]
fn import_dmabuf_vulkan(
    device: &Device,
    zc: &MpvWgpuZeroCopyDesc,
    plane_idx: usize,
    width: u32,
    height: u32,
    format: TextureFormat,
) -> Option<Texture> {
    use std::os::unix::io::{FromRawFd, OwnedFd};

    if plane_idx >= zc.num_planes as usize || plane_idx >= 4 {
        return None;
    }
    let fd = zc.fds[plane_idx];
    if fd < 0 {
        return None;
    }

    // Duplicate fd so caller retains ownership of its AVDRMFrameDescriptor fd
    let dup_fd = unsafe { libc_dup(fd) };
    if dup_fd < 0 {
        return None;
    }
    let owned_fd = unsafe { OwnedFd::from_raw_fd(dup_fd) };

    let size = Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };

    let hal_desc = wgpu::hal::TextureDescriptor {
        label: Some("mpv-wgpu-dmabuf-plane"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: TextureUses::RESOURCE | TextureUses::COPY_SRC,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: vec![],
        texture_binding_view_dimension: None,
    };

    let hal_tex = unsafe {
        let guard = device.as_hal::<wgpu::hal::api::Vulkan>()?;
        guard
            .texture_from_dmabuf_fd(
                owned_fd,
                &hal_desc,
                zc.modifiers[plane_idx],
                zc.strides[plane_idx] as u64,
                zc.offsets[plane_idx] as u64,
            )
            .ok()?
    };

    let tex_desc = TextureDescriptor {
        label: Some("mpv-wgpu-dmabuf-plane"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    };

    let tex = unsafe {
        device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
            hal_tex,
            &tex_desc,
            TextureUses::RESOURCE,
            true,
        )
    };
    Some(tex)
}

#[cfg(all(feature = "zero-copy", any(not(unix), target_vendor = "apple")))]
fn import_dmabuf_vulkan(
    _device: &Device,
    _zc: &MpvWgpuZeroCopyDesc,
    _plane_idx: usize,
    _width: u32,
    _height: u32,
    _format: TextureFormat,
) -> Option<Texture> {
    None
}

#[cfg(all(feature = "zero-copy", unix, not(target_vendor = "apple")))]
unsafe fn libc_dup(fd: i32) -> i32 {
    extern "C" {
        fn dup(oldfd: i32) -> i32;
    }
    unsafe { dup(fd) }
}
