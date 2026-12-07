use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::packer::{pack_rects, PackPos};
use crate::pipeline::MpvWgpuRenderer;
use crate::types::*;

pub struct MpvWgpuContext {
    pub renderer: MpvWgpuRenderer,
    adapter_cstr: CString,
    backend_cstr: CString,
}

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::new("").unwrap());
}

fn set_last_error(msg: impl Into<String>) {
    let s = msg.into().replace('\0', " ");
    if let Ok(cs) = CString::new(s) {
        LAST_ERROR.with(|cell| *cell.borrow_mut() = cs);
    }
}

static VERSION_CSTR: &[u8] = b"mpv-wgpu 0.1.0 (wgpu 31)\0";

#[no_mangle]
pub extern "C" fn mpv_wgpu_version() -> *const c_char {
    VERSION_CSTR.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn mpv_wgpu_last_error() -> *const c_char {
    LAST_ERROR.with(|cell| cell.borrow().as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_create(
    cfg: *const MpvWgpuConfig,
    surf: *const MpvWgpuSurfaceDesc,
) -> *mut MpvWgpuContext {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let c = if cfg.is_null() {
            MpvWgpuConfig::default()
        } else {
            unsafe { *cfg }
        };
        let s = if surf.is_null() {
            MpvWgpuSurfaceDesc::default()
        } else {
            unsafe { *surf }
        };
        let renderer = MpvWgpuRenderer::new_owned(&c, &s)?;
        let adapter_cstr = CString::new(renderer.dev.adapter_name.clone())
            .unwrap_or_else(|_| CString::new("unknown").unwrap());
        let backend_cstr = CString::new(renderer.dev.backend_name.clone())
            .unwrap_or_else(|_| CString::new("unknown").unwrap());
        Ok::<_, String>(Box::into_raw(Box::new(MpvWgpuContext {
            renderer,
            adapter_cstr,
            backend_cstr,
        })))
    }));

    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(e)) => {
            set_last_error(e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_last_error("Panic inside mpv_wgpu_create");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_destroy(ctx: *mut MpvWgpuContext) {
    if !ctx.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| unsafe {
            drop(Box::from_raw(ctx));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_resize(
    ctx: *mut MpvWgpuContext,
    width: u32,
    height: u32,
) -> bool {
    if ctx.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    match catch_unwind(AssertUnwindSafe(|| ctx.renderer.dev.resize(width, height))) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            set_last_error(e);
            false
        }
        Err(_) => {
            set_last_error("Panic inside mpv_wgpu_resize");
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_set_vsync(ctx: *mut MpvWgpuContext, vsync: bool) -> bool {
    if ctx.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    match ctx.renderer.dev.set_vsync(vsync) {
        Ok(()) => true,
        Err(e) => {
            set_last_error(e);
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_set_user_shader(
    ctx: *mut MpvWgpuContext,
    wgsl_source: *const c_char,
) -> bool {
    if ctx.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    let src = if wgsl_source.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(wgsl_source) }.to_string_lossy().into_owned())
    };
    match ctx.renderer.set_user_shader(src.as_deref()) {
        Ok(()) => true,
        Err(e) => {
            set_last_error(e);
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_set_icc_lut_3d(
    ctx: *mut MpvWgpuContext,
    rgba_lut: *const f32,
    size: u32,
) -> bool {
    if ctx.is_null() || rgba_lut.is_null() || size < 2 {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    let count = (size as usize).saturating_pow(3).saturating_mul(4);
    let slice = unsafe { std::slice::from_raw_parts(rgba_lut, count) };
    match ctx.renderer.set_icc_lut_3d(slice, size) {
        Ok(()) => true,
        Err(e) => {
            set_last_error(e);
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_upload_frame(
    ctx: *mut MpvWgpuContext,
    frame: *const MpvWgpuFrameDesc,
) -> bool {
    if ctx.is_null() || frame.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    let f = unsafe { &*frame };
    match catch_unwind(AssertUnwindSafe(|| ctx.renderer.upload_frame(f))) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            set_last_error(e);
            false
        }
        Err(_) => {
            set_last_error("Panic inside mpv_wgpu_upload_frame");
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_update_osd_part(
    ctx: *mut MpvWgpuContext,
    part_idx: u32,
    part: *const MpvWgpuOsdPart,
) -> bool {
    if ctx.is_null() || part.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    let p = unsafe { &*part };
    match ctx.renderer.update_osd_part(part_idx as usize, p) {
        Ok(()) => true,
        Err(e) => {
            set_last_error(e);
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_clear_osd(ctx: *mut MpvWgpuContext) {
    if !ctx.is_null() {
        unsafe { (*ctx).renderer.osd.clear() };
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_render(
    ctx: *mut MpvWgpuContext,
    params: *const MpvWgpuRenderParams,
) -> bool {
    if ctx.is_null() || params.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    let p = unsafe { &*params };
    match catch_unwind(AssertUnwindSafe(|| ctx.renderer.render_to_surface(p))) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            set_last_error(e);
            false
        }
        Err(_) => {
            set_last_error("Panic inside mpv_wgpu_render");
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_present(ctx: *mut MpvWgpuContext) -> bool {
    if ctx.is_null() {
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    match ctx.renderer.present() {
        Ok(()) => true,
        Err(e) => {
            set_last_error(e);
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_screenshot(
    ctx: *mut MpvWgpuContext,
    params: *const MpvWgpuRenderParams,
    width: u32,
    height: u32,
    out_rgba: *mut u8,
    out_size: usize,
) -> bool {
    let stride = (width as usize).saturating_mul(4);
    unsafe { mpv_wgpu_screenshot_strided(ctx, params, width, height, out_rgba, stride, out_size) }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_screenshot_strided(
    ctx: *mut MpvWgpuContext,
    params: *const MpvWgpuRenderParams,
    width: u32,
    height: u32,
    out_rgba: *mut u8,
    out_stride: usize,
    out_size: usize,
) -> bool {
    if ctx.is_null() || params.is_null() || out_rgba.is_null() || width == 0 || height == 0 {
        return false;
    }
    let min_row = (width as usize).saturating_mul(4);
    let stride = if out_stride == 0 { min_row } else { out_stride };
    let needed = stride.saturating_mul(height as usize);
    if stride < min_row || out_size < needed || needed == 0 {
        set_last_error("Output buffer too small or invalid stride for screenshot");
        return false;
    }
    let ctx = unsafe { &mut *ctx };
    let p = unsafe { &*params };
    let dst = unsafe { std::slice::from_raw_parts_mut(out_rgba, needed) };
    match catch_unwind(AssertUnwindSafe(|| {
        ctx.renderer
            .screenshot_rgba_into(p, width, height, dst, stride)
    })) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            set_last_error(e);
            false
        }
        Err(_) => {
            set_last_error("Panic inside mpv_wgpu_screenshot");
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_get_perf(
    ctx: *const MpvWgpuContext,
    out_perf: *mut MpvWgpuPerfData,
) {
    if ctx.is_null() || out_perf.is_null() {
        return;
    }
    unsafe {
        *out_perf = (*ctx).renderer.perf;
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_is_hdr_active(ctx: *const MpvWgpuContext) -> bool {
    if ctx.is_null() {
        return false;
    }
    unsafe { (*ctx).renderer.dev.hdr_active }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_adapter_name(ctx: *const MpvWgpuContext) -> *const c_char {
    if ctx.is_null() {
        return std::ptr::null();
    }
    unsafe { (*ctx).adapter_cstr.as_ptr() }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_backend_name(ctx: *const MpvWgpuContext) -> *const c_char {
    if ctx.is_null() {
        return std::ptr::null();
    }
    unsafe { (*ctx).backend_cstr.as_ptr() }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_wgpu_pack_rects(
    in_sizes: *mut PackPos,
    out_pos: *mut PackPos,
    count: i32,
    io_w: *mut i32,
    io_h: *mut i32,
    w_max: i32,
    h_max: i32,
    padding: i32,
    out_used_w: *mut i32,
    out_used_h: *mut i32,
) -> i32 {
    if count <= 0 {
        return 0;
    }
    if in_sizes.is_null() || out_pos.is_null() || io_w.is_null() || io_h.is_null() {
        return -1;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let n = count as usize;
        let in_sl = std::slice::from_raw_parts_mut(in_sizes, n);
        let out_sl = std::slice::from_raw_parts_mut(out_pos, n);
        let mut uw = 0i32;
        let mut uh = 0i32;
        let rc = pack_rects(
            in_sl,
            out_sl,
            &mut *io_w,
            &mut *io_h,
            w_max,
            h_max,
            padding,
            &mut uw,
            &mut uh,
        );
        if !out_used_w.is_null() {
            *out_used_w = uw;
        }
        if !out_used_h.is_null() {
            *out_used_h = uh;
        }
        rc
    })) {
        Ok(rc) => rc,
        Err(_) => -1,
    }
}
