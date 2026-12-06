use bytemuck::{Pod, Zeroable};
use wgpu::{
    BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindingResource, Buffer,
    BufferDescriptor, BufferUsages, Device, Extent3d, Origin3d, Queue, Sampler,
    TexelCopyBufferLayout, TexelCopyTextureInfo, Texture, TextureAspect, TextureDescriptor,
    TextureDimension, TextureFormat, TextureUsages, TextureView, TextureViewDescriptor,
};

use crate::types::*;

#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct OsdVertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

pub struct OsdPartSlot {
    pub format: MpvWgpuOsdFormat,
    pub change_id: u64,
    pub atlas_w: u32,
    pub atlas_h: u32,
    pub texture: Option<Texture>,
    pub view: Option<TextureView>,
    pub bind_group: Option<BindGroup>,
    pub vertex_buf: Option<Buffer>,
    pub num_vertices: u32,
    pub last_target_w: u32,
    pub last_target_h: u32,
    pub quads_cache: Vec<MpvWgpuOsdQuad>,
    pub upload_scratch: Vec<u8>,
}

impl Default for OsdPartSlot {
    fn default() -> Self {
        Self {
            format: MpvWgpuOsdFormat::Empty,
            change_id: 0,
            atlas_w: 0,
            atlas_h: 0,
            texture: None,
            view: None,
            bind_group: None,
            vertex_buf: None,
            num_vertices: 0,
            last_target_w: 0,
            last_target_h: 0,
            quads_cache: Vec::new(),
            upload_scratch: Vec::new(),
        }
    }
}

pub struct OsdManager {
    pub slots: [OsdPartSlot; MPV_WGPU_MAX_OSD_PARTS],
}

impl OsdManager {
    pub fn new() -> Self {
        Self {
            slots: std::array::from_fn(|_| OsdPartSlot::default()),
        }
    }

    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.format = MpvWgpuOsdFormat::Empty;
            slot.change_id = 0;
            slot.num_vertices = 0;
            slot.quads_cache.clear();
        }
    }

    pub fn update_part(
        &mut self,
        device: &Device,
        queue: &Queue,
        bgl: &BindGroupLayout,
        sampler: &Sampler,
        part_idx: usize,
        part: &MpvWgpuOsdPart,
    ) -> Result<(), String> {
        if part_idx >= MPV_WGPU_MAX_OSD_PARTS {
            return Err(format!("OSD part index {part_idx} out of range"));
        }
        let slot = &mut self.slots[part_idx];

        if part.format == MpvWgpuOsdFormat::Empty
            || part.num_quads == 0
            || part.atlas_w == 0
            || part.atlas_h == 0
            || part.atlas_data.is_null()
            || part.quads.is_null()
        {
            slot.format = MpvWgpuOsdFormat::Empty;
            slot.num_vertices = 0;
            slot.change_id = part.change_id;
            slot.quads_cache.clear();
            return Ok(());
        }

        // Reuse cached atlas + quads if change_id matches
        if slot.change_id == part.change_id && slot.change_id != 0 && slot.format == part.format {
            return Ok(());
        }

        let tex_fmt = match part.format {
            MpvWgpuOsdFormat::LibassA8 => TextureFormat::R8Unorm,
            MpvWgpuOsdFormat::BgraPremul => TextureFormat::Bgra8Unorm,
            MpvWgpuOsdFormat::Empty => unreachable!(),
        };
        let bpp = match part.format {
            MpvWgpuOsdFormat::LibassA8 => 1u32,
            MpvWgpuOsdFormat::BgraPremul => 4u32,
            MpvWgpuOsdFormat::Empty => 1u32,
        };

        let need_tex = slot.texture.is_none()
            || slot.atlas_w != part.atlas_w
            || slot.atlas_h != part.atlas_h
            || slot.format != part.format;

        if need_tex {
            let tex = device.create_texture(&TextureDescriptor {
                label: Some("mpv-wgpu-osd-atlas"),
                size: Extent3d {
                    width: part.atlas_w,
                    height: part.atlas_h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: tex_fmt,
                usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let view = tex.create_view(&TextureViewDescriptor::default());
            let bg = device.create_bind_group(&BindGroupDescriptor {
                label: Some("mpv-wgpu-osd-bg"),
                layout: bgl,
                entries: &[
                    BindGroupEntry {
                        binding: 0,
                        resource: BindingResource::TextureView(&view),
                    },
                    BindGroupEntry {
                        binding: 1,
                        resource: BindingResource::Sampler(sampler),
                    },
                ],
            });
            slot.texture = Some(tex);
            slot.view = Some(view);
            slot.bind_group = Some(bg);
            slot.atlas_w = part.atlas_w;
            slot.atlas_h = part.atlas_h;
        }

        let quads = unsafe { std::slice::from_raw_parts(part.quads, part.num_quads as usize) };

        let stride = if part.atlas_stride == 0 {
            part.atlas_w * bpp
        } else {
            part.atlas_stride
        };
        let total_bytes = (stride as usize) * (part.atlas_h as usize);
        let atlas_slice = unsafe { std::slice::from_raw_parts(part.atlas_data, total_bytes) };

        // Dirty-rect optimization: when reusing an existing atlas texture of matching dimensions,
        // compute tight bounding region covered by active quads (plus 1px bilinear padding).
        let (mut upload_w, mut upload_h) = (part.atlas_w, part.atlas_h);
        if !need_tex && !quads.is_empty() {
            let mut max_x = 0i32;
            let mut max_y = 0i32;
            for q in quads {
                if q.src_w > 0 && q.src_h > 0 {
                    max_x = max_x.max(q.src_x.saturating_add(q.src_w).saturating_add(1));
                    max_y = max_y.max(q.src_y.saturating_add(q.src_h).saturating_add(1));
                }
            }
            if max_x > 0 && max_y > 0 {
                upload_w = (max_x as u32).min(part.atlas_w);
                upload_h = (max_y as u32).min(part.atlas_h);
            }
        }

        let dirty_row_bytes = (upload_w as usize) * (bpp as usize);
        if upload_w < part.atlas_w && stride >= upload_w * bpp {
            let packed_row = dirty_row_bytes;
            let needed = packed_row * (upload_h as usize);
            slot.upload_scratch.resize(needed, 0);
            for row in 0..(upload_h as usize) {
                let src_off = row * (stride as usize);
                let dst_off = row * packed_row;
                slot.upload_scratch[dst_off..dst_off + packed_row]
                    .copy_from_slice(&atlas_slice[src_off..src_off + packed_row]);
            }
            queue.write_texture(
                TexelCopyTextureInfo {
                    texture: slot.texture.as_ref().unwrap(),
                    mip_level: 0,
                    origin: Origin3d::ZERO,
                    aspect: TextureAspect::All,
                },
                &slot.upload_scratch[..needed],
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(packed_row as u32),
                    rows_per_image: Some(upload_h),
                },
                Extent3d {
                    width: upload_w,
                    height: upload_h,
                    depth_or_array_layers: 1,
                },
            );
        } else {
            let used_bytes = (stride as usize) * (upload_h as usize);
            queue.write_texture(
                TexelCopyTextureInfo {
                    texture: slot.texture.as_ref().unwrap(),
                    mip_level: 0,
                    origin: Origin3d::ZERO,
                    aspect: TextureAspect::All,
                },
                &atlas_slice[..used_bytes],
                TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(upload_h),
                },
                Extent3d {
                    width: upload_w,
                    height: upload_h,
                    depth_or_array_layers: 1,
                },
            );
        }

        slot.quads_cache.clear();
        slot.quads_cache.extend_from_slice(quads);
        slot.format = part.format;
        slot.change_id = part.change_id;
        slot.last_target_w = 0; // force vertex rebuild for current viewport
        Ok(())
    }

    pub fn prepare_vertices(&mut self, device: &Device, queue: &Queue, target_w: u32, target_h: u32) {
        if target_w == 0 || target_h == 0 {
            return;
        }
        let tw = target_w as f32;
        let th = target_h as f32;

        for slot in &mut self.slots {
            if slot.format == MpvWgpuOsdFormat::Empty || slot.quads_cache.is_empty() {
                slot.num_vertices = 0;
                continue;
            }
            if slot.last_target_w == target_w && slot.last_target_h == target_h && slot.vertex_buf.is_some() {
                continue;
            }

            let aw = slot.atlas_w.max(1) as f32;
            let ah = slot.atlas_h.max(1) as f32;
            let mut verts = Vec::with_capacity(slot.quads_cache.len() * 6);

            for q in &slot.quads_cache {
                let x0 = (q.dst_x as f32 / tw) * 2.0 - 1.0;
                let x1 = ((q.dst_x + q.dst_w) as f32 / tw) * 2.0 - 1.0;
                let y0 = 1.0 - (q.dst_y as f32 / th) * 2.0;
                let y1 = 1.0 - ((q.dst_y + q.dst_h) as f32 / th) * 2.0;

                let u0 = q.src_x as f32 / aw;
                let v0 = q.src_y as f32 / ah;
                let u1 = (q.src_x + q.src_w) as f32 / aw;
                let v1 = (q.src_y + q.src_h) as f32 / ah;

                // libass color is 0xRRGGBBAA where AA is inverted transparency in ASS,
                // wait: mpv's osd_libass.c converts libass color into straight RGBA or premul!
                // We unpack R=24..31, G=16..23, B=8..15, A=0..7.
                let color = if slot.format == MpvWgpuOsdFormat::LibassA8 {
                    let r = ((q.color_rgba >> 24) & 0xff) as f32 / 255.0;
                    let g = ((q.color_rgba >> 16) & 0xff) as f32 / 255.0;
                    let b = ((q.color_rgba >> 8) & 0xff) as f32 / 255.0;
                    let a = (q.color_rgba & 0xff) as f32 / 255.0;
                    [r * a, g * a, b * a, a]
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                };

                let tl = OsdVertex { pos: [x0, y0], uv: [u0, v0], color };
                let tr = OsdVertex { pos: [x1, y0], uv: [u1, v0], color };
                let bl = OsdVertex { pos: [x0, y1], uv: [u0, v1], color };
                let br = OsdVertex { pos: [x1, y1], uv: [u1, v1], color };

                verts.extend_from_slice(&[tl, bl, tr, tr, bl, br]);
            }

            let raw = bytemuck::cast_slice::<OsdVertex, u8>(&verts);
            let need_new_buf = slot
                .vertex_buf
                .as_ref()
                .map(|b| (b.size() as usize) < raw.len())
                .unwrap_or(true);

            if need_new_buf {
                slot.vertex_buf = Some(device.create_buffer(&BufferDescriptor {
                    label: Some("mpv-wgpu-osd-vb"),
                    size: raw.len().max(64) as u64,
                    usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            if let Some(buf) = slot.vertex_buf.as_ref() {
                queue.write_buffer(buf, 0, raw);
            }
            slot.num_vertices = verts.len() as u32;
            slot.last_target_w = target_w;
            slot.last_target_h = target_h;
        }
    }
}
