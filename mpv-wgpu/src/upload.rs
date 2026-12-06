use wgpu::{
    Device, Extent3d, Origin3d, Queue, TexelCopyBufferLayout, TexelCopyTextureInfo, Texture,
    TextureAspect, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages, TextureView,
    TextureViewDescriptor,
};

use crate::hal_interop::try_import_plane_zero_copy;
use crate::types::*;

#[derive(Copy, Clone, Debug)]
pub struct PlaneSpec {
    pub width: u32,
    pub height: u32,
    pub bytes_per_pixel: u32,
    pub format: TextureFormat,
}

impl Default for PlaneSpec {
    fn default() -> Self {
        Self {
            width: 1,
            height: 1,
            bytes_per_pixel: 1,
            format: TextureFormat::R8Unorm,
        }
    }
}

pub struct VideoTexturePool {
    pub format: MpvWgpuPixelFormat,
    pub width: u32,
    pub height: u32,
    pub num_planes: usize,
    pub plane_textures: [Option<Texture>; 3],
    pub plane_views: [Option<TextureView>; 3],
    pub plane_formats: [TextureFormat; 3],
    pub is_uint_fallback: bool,
    pub generation: u64,
    pub dummy_texture: Texture,
    pub dummy_view: TextureView,
    pub staging_scratch: [Vec<u8>; 3],
}

impl VideoTexturePool {
    pub fn new(device: &Device, queue: &Queue) -> Self {
        let dummy_texture = device.create_texture(&TextureDescriptor {
            label: Some("mpv-wgpu-dummy-plane"),
            size: Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        queue.write_texture(
            TexelCopyTextureInfo {
                texture: &dummy_texture,
                mip_level: 0,
                origin: Origin3d::ZERO,
                aspect: TextureAspect::All,
            },
            &[128u8],
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(1),
                rows_per_image: Some(1),
            },
            Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let dummy_view = dummy_texture.create_view(&TextureViewDescriptor::default());

        Self {
            format: MpvWgpuPixelFormat::Unknown,
            width: 0,
            height: 0,
            num_planes: 0,
            plane_textures: [None, None, None],
            plane_views: [None, None, None],
            plane_formats: [
                TextureFormat::R8Unorm,
                TextureFormat::R8Unorm,
                TextureFormat::R8Unorm,
            ],
            is_uint_fallback: false,
            generation: 0,
            dummy_texture,
            dummy_view,
            staging_scratch: [Vec::new(), Vec::new(), Vec::new()],
        }
    }

    pub fn upload_frame(
        &mut self,
        device: &Device,
        queue: &Queue,
        supports_16bit_norm: bool,
        allow_zero_copy: bool,
        frame: &MpvWgpuFrameDesc,
    ) -> Result<(), String> {
        if frame.width == 0 || frame.height == 0 {
            return Err("Invalid frame dimensions 0x0".to_string());
        }

        let (specs_arr, n_planes, is_uint) =
            plane_specs_array(frame.format, frame.width, frame.height, supports_16bit_norm)?;
        let specs = &specs_arr[..n_planes];
        self.is_uint_fallback = is_uint;

        let need_realloc = self.format != frame.format
            || self.width != frame.width
            || self.height != frame.height
            || self.num_planes != n_planes
            || specs
                .iter()
                .enumerate()
                .any(|(i, s)| self.plane_formats[i] != s.format || self.plane_textures[i].is_none());

        // Attempt zero-copy HAL import first if frame provides native handles
        if allow_zero_copy && frame.zero_copy.kind != MpvWgpuZeroCopyKind::None {
            let mut imported: [Option<Texture>; 3] = [None, None, None];
            let mut all_ok = true;
            for (i, spec) in specs.iter().enumerate() {
                if let Some(tex) = try_import_plane_zero_copy(
                    device,
                    &frame.zero_copy,
                    i,
                    spec.width,
                    spec.height,
                    spec.format,
                ) {
                    imported[i] = Some(tex);
                } else {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                for (i, tex_opt) in imported.into_iter().enumerate() {
                    if let Some(tex) = tex_opt {
                        self.plane_views[i] = Some(tex.create_view(&TextureViewDescriptor::default()));
                        self.plane_textures[i] = Some(tex);
                        self.plane_formats[i] = specs[i].format;
                    }
                }
                self.format = frame.format;
                self.width = frame.width;
                self.height = frame.height;
                self.num_planes = n_planes;
                self.generation = self.generation.wrapping_add(1);
                return Ok(());
            }
        }

        if need_realloc {
            for i in 0..3 {
                if i < n_planes {
                    let s = specs[i];
                    let tex = device.create_texture(&TextureDescriptor {
                        label: Some("mpv-wgpu-video-plane"),
                        size: Extent3d {
                            width: s.width,
                            height: s.height,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: TextureDimension::D2,
                        format: s.format,
                        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                        view_formats: &[],
                        texture_binding_view_dimension: None,
                    });
                    self.plane_views[i] = Some(tex.create_view(&TextureViewDescriptor::default()));
                    self.plane_textures[i] = Some(tex);
                    self.plane_formats[i] = s.format;
                } else {
                    self.plane_views[i] = None;
                    self.plane_textures[i] = None;
                }
            }
            self.format = frame.format;
            self.width = frame.width;
            self.height = frame.height;
            self.num_planes = n_planes;
            self.generation = self.generation.wrapping_add(1);
        }

        for (i, spec) in specs.iter().enumerate() {
            let ptr = frame.planes[i];
            if ptr.is_null() {
                return Err(format!("Null plane pointer for plane {i}"));
            }
            let min_row_bytes = spec.width * spec.bytes_per_pixel;
            let stride = if frame.strides[i] == 0 {
                min_row_bytes
            } else {
                frame.strides[i]
            };
            if stride < min_row_bytes {
                return Err(format!(
                    "Plane {i} stride {stride} smaller than row bytes {min_row_bytes}"
                ));
            }
            let total_bytes = (stride as usize) * (spec.height as usize);
            let data = unsafe { std::slice::from_raw_parts(ptr, total_bytes) };
            let tex = self.plane_textures[i].as_ref().unwrap();
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            if spec.height > 1 && stride % align != 0 {
                let padded_stride = ((stride + align - 1) / align) * align;
                let needed = (padded_stride as usize) * (spec.height as usize);
                self.staging_scratch[i].resize(needed, 0);
                let copy_bytes = (min_row_bytes as usize).min(stride as usize);
                for row in 0..(spec.height as usize) {
                    let src_off = row * (stride as usize);
                    let dst_off = row * (padded_stride as usize);
                    self.staging_scratch[i][dst_off..dst_off + copy_bytes]
                        .copy_from_slice(&data[src_off..src_off + copy_bytes]);
                }
                queue.write_texture(
                    TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: 0,
                        origin: Origin3d::ZERO,
                        aspect: TextureAspect::All,
                    },
                    &self.staging_scratch[i][..needed],
                    TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_stride),
                        rows_per_image: Some(spec.height),
                    },
                    Extent3d {
                        width: spec.width,
                        height: spec.height,
                        depth_or_array_layers: 1,
                    },
                );
            } else {
                queue.write_texture(
                    TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: 0,
                        origin: Origin3d::ZERO,
                        aspect: TextureAspect::All,
                    },
                    data,
                    TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(stride),
                        rows_per_image: Some(spec.height),
                    },
                    Extent3d {
                        width: spec.width,
                        height: spec.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }

        Ok(())
    }

    pub fn view(&self, idx: usize) -> &TextureView {
        self.plane_views[idx].as_ref().unwrap_or(&self.dummy_view)
    }
}

pub fn plane_specs_array(
    fmt: MpvWgpuPixelFormat,
    w: u32,
    h: u32,
    supports_16bit_norm: bool,
) -> Result<([PlaneSpec; 3], usize, bool), String> {
    let cw2 = w.div_ceil(2);
    let ch2 = h.div_ceil(2);
    let f16_r = if supports_16bit_norm {
        TextureFormat::R16Unorm
    } else {
        TextureFormat::R16Uint
    };
    let f16_rg = if supports_16bit_norm {
        TextureFormat::Rg16Unorm
    } else {
        TextureFormat::Rg16Uint
    };
    let is_uint = fmt.is_16bit_storage() && !supports_16bit_norm;
    let d = PlaneSpec::default();

    let (arr, count) = match fmt {
        MpvWgpuPixelFormat::Rgba8 | MpvWgpuPixelFormat::Rgb0 => ([PlaneSpec {
            width: w,
            height: h,
            bytes_per_pixel: 4,
            format: TextureFormat::Rgba8Unorm,
        }, d, d], 1),
        MpvWgpuPixelFormat::Bgra8 | MpvWgpuPixelFormat::Bgr0 => ([PlaneSpec {
            width: w,
            height: h,
            bytes_per_pixel: 4,
            format: TextureFormat::Bgra8Unorm,
        }, d, d], 1),
        MpvWgpuPixelFormat::Gray8 => ([PlaneSpec {
            width: w,
            height: h,
            bytes_per_pixel: 1,
            format: TextureFormat::R8Unorm,
        }, d, d], 1),
        MpvWgpuPixelFormat::Gray16 => ([PlaneSpec {
            width: w,
            height: h,
            bytes_per_pixel: 2,
            format: f16_r,
        }, d, d], 1),
        MpvWgpuPixelFormat::Nv12 | MpvWgpuPixelFormat::Nv21 => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: cw2,
                height: ch2,
                bytes_per_pixel: 2,
                format: TextureFormat::Rg8Unorm,
            },
            d,
        ], 2),
        MpvWgpuPixelFormat::P010 | MpvWgpuPixelFormat::P016 => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: cw2,
                height: ch2,
                bytes_per_pixel: 4,
                format: f16_rg,
            },
            d,
        ], 2),
        MpvWgpuPixelFormat::Yuv420p => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: cw2,
                height: ch2,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: cw2,
                height: ch2,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
        ], 3),
        MpvWgpuPixelFormat::Yuv422p => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: cw2,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: cw2,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
        ], 3),
        MpvWgpuPixelFormat::Yuv444p => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 1,
                format: TextureFormat::R8Unorm,
            },
        ], 3),
        MpvWgpuPixelFormat::Yuv420p10
        | MpvWgpuPixelFormat::Yuv420p12
        | MpvWgpuPixelFormat::Yuv420p16 => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: cw2,
                height: ch2,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: cw2,
                height: ch2,
                bytes_per_pixel: 2,
                format: f16_r,
            },
        ], 3),
        MpvWgpuPixelFormat::Yuv422p10 => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: cw2,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: cw2,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
        ], 3),
        MpvWgpuPixelFormat::Yuv444p10 => ([
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
            PlaneSpec {
                width: w,
                height: h,
                bytes_per_pixel: 2,
                format: f16_r,
            },
        ], 3),
        MpvWgpuPixelFormat::Unknown => return Err("Unknown pixel format".to_string()),
    };

    Ok((arr, count, is_uint))
}

pub fn plane_specs(
    fmt: MpvWgpuPixelFormat,
    w: u32,
    h: u32,
    supports_16bit_norm: bool,
) -> Result<(Vec<PlaneSpec>, bool), String> {
    let (arr, n, is_uint) = plane_specs_array(fmt, w, h, supports_16bit_norm)?;
    Ok((arr[..n].to_vec(), is_uint))
}
