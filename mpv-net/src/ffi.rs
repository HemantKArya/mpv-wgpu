use std::cell::RefCell;
use std::ffi::{c_void, CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

use crate::abr::{AbrMode, AbrStream};
use crate::cache::DiskCacheMode;
use crate::client::{build_http_client, shared_runtime, NetClientConfig, UrlRefresher};
use crate::crypto::{Aes128CbcState, AesCtrState};
use crate::http_stream::{FastHttpStream, StreamStats};

thread_local! {
    static LAST_ERR: RefCell<CString> = RefCell::new(CString::new("").unwrap());
}

fn set_err(msg: &str) {
    let cleaned = msg.replace('\0', " ");
    if let Ok(cs) = CString::new(cleaned) {
        LAST_ERR.with(|e| *e.borrow_mut() = cs);
    }
}

pub type MpvNetUrlRefreshFn = Option<
    unsafe extern "C" fn(*mut c_void, *const c_char, u16, *mut c_char, usize) -> bool,
>;

#[repr(C)]
pub struct MpvNetOpenOpts {
    pub url: *const c_char,
    pub user_agent: *const c_char,
    pub referer: *const c_char,
    pub custom_headers: *const c_char,
    pub http_proxy: *const c_char,
    pub timeout_secs: f64,
    pub tls_verify: bool,
    pub concurrency: u32,
    pub chunk_size: u32,
    pub max_cache_bytes: u32,
    pub prefetch_tail: bool,
    pub stall_timeout_secs: f64,
    pub disk_cache_mode: i32,
    pub disk_cache_dir: *const c_char,
    pub max_disk_cache_bytes: u64,
    pub cookie_header: *const c_char,
    pub enable_http3: bool,
    pub url_refresh_cb: MpvNetUrlRefreshFn,
    pub url_refresh_ctx: *mut c_void,
    pub no_proxy: *const c_char,
    pub proxy_http1_only: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MpvNetStats {
    pub bytes_downloaded: u64,
    pub cache_hits: u64,
    pub bandwidth_bps: u64,
    pub active_requests: u32,
    pub retries: u32,
    pub seeks: u32,
    pub current_variant: i32,
    pub cached_ram_bytes: u64,
    pub cached_disk_bytes: u64,
    pub cached_range_start: u64,
    pub cached_range_end: u64,
    pub reconnects: u32,
    pub stall_recoveries: u32,
    pub url_refreshes: u32,
    pub is_sequential_seekable: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct MpvNetVariantInfo {
    pub bandwidth_bps: u64,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
}

#[repr(C)]
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum MpvNetAbrMode {
    Auto = 0,
    MaxHeight = 1,
    MaxBitrate = 2,
    Manual = 3,
}

pub struct MpvNetStream {
    inner: FastHttpStream,
    mime_c: Option<CString>,
}

pub struct MpvNetAbrStream {
    inner: AbrStream,
}

#[derive(Copy, Clone)]
struct SendRefreshCtx {
    cb: unsafe extern "C" fn(*mut c_void, *const c_char, u16, *mut c_char, usize) -> bool,
    ctx_addr: usize,
}
unsafe impl Send for SendRefreshCtx {}
unsafe impl Sync for SendRefreshCtx {}

unsafe fn opt_cstr(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }
}

unsafe fn opts_to_cfg(opts: &MpvNetOpenOpts) -> Result<(String, NetClientConfig), String> {
    let url = opt_cstr(opts.url).ok_or_else(|| "Null URL".to_string())?;
    if url.is_empty() {
        return Err("Empty URL".to_string());
    }
    let mut cfg = NetClientConfig::default();
    if let Some(ua) = opt_cstr(opts.user_agent) {
        if !ua.is_empty() {
            cfg.user_agent = ua;
        }
    }
    cfg.referer = opt_cstr(opts.referer);
    cfg.custom_headers = opt_cstr(opts.custom_headers);
    cfg.http_proxy = opt_cstr(opts.http_proxy);
    if opts.timeout_secs > 0.0 {
        cfg.timeout_secs = opts.timeout_secs;
    }
    if opts.stall_timeout_secs > 0.0 {
        cfg.stall_timeout_secs = opts.stall_timeout_secs;
    }
    cfg.tls_verify = opts.tls_verify;
    if opts.concurrency > 0 {
        cfg.concurrency = opts.concurrency as usize;
    }
    if opts.chunk_size > 0 {
        cfg.chunk_size = opts.chunk_size as usize;
    }
    if opts.max_cache_bytes > 0 {
        cfg.max_cache_bytes = opts.max_cache_bytes as usize;
    }
    cfg.prefetch_tail = opts.prefetch_tail;
    cfg.disk_cache_mode = match opts.disk_cache_mode {
        1 => DiskCacheMode::Off,
        2 => DiskCacheMode::On,
        _ => DiskCacheMode::Auto,
    };
    cfg.disk_cache_dir = opt_cstr(opts.disk_cache_dir).filter(|s| !s.is_empty());
    if opts.max_disk_cache_bytes > 0 {
        cfg.max_disk_cache_bytes = opts.max_disk_cache_bytes;
    }
    cfg.cookie_header = opt_cstr(opts.cookie_header).filter(|s| !s.is_empty());
    cfg.enable_http3 = opts.enable_http3;
    cfg.no_proxy = opt_cstr(opts.no_proxy);
    cfg.proxy_http1_only = opts.proxy_http1_only;

    if let Some(cb) = opts.url_refresh_cb {
        let holder = SendRefreshCtx {
            cb,
            ctx_addr: opts.url_refresh_ctx as usize,
        };
        let refresher: UrlRefresher = Arc::new(move |failed_url: &str, status: u16| {
            let Ok(c_url) = CString::new(failed_url.replace('\0', "")) else {
                return None;
            };
            let mut out_buf = vec![0u8; 4096];
            let ok = unsafe {
                (holder.cb)(
                    holder.ctx_addr as *mut c_void,
                    c_url.as_ptr(),
                    status,
                    out_buf.as_mut_ptr() as *mut c_char,
                    out_buf.len(),
                )
            };
            if !ok {
                return None;
            }
            let nul_pos = out_buf.iter().position(|&b| b == 0).unwrap_or(out_buf.len());
            let s = String::from_utf8_lossy(&out_buf[..nul_pos]).trim().to_string();
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        });
        cfg.url_refresher = Some(refresher);
    }

    Ok((url, cfg))
}

fn fill_stats(st: StreamStats, variant: i32, out: *mut MpvNetStats) {
    if out.is_null() {
        return;
    }
    unsafe {
        *out = MpvNetStats {
            bytes_downloaded: st.bytes_downloaded,
            cache_hits: st.cache_hits,
            bandwidth_bps: st.bandwidth_bps,
            active_requests: st.active_requests,
            retries: st.retries,
            seeks: st.seeks,
            current_variant: variant,
            cached_ram_bytes: st.cached_ram_bytes,
            cached_disk_bytes: st.cached_disk_bytes,
            cached_range_start: st.cached_range_start,
            cached_range_end: st.cached_range_end,
            reconnects: st.reconnects,
            stall_recoveries: st.stall_recoveries,
            url_refreshes: st.url_refreshes,
            is_sequential_seekable: st.is_sequential_seekable,
        };
    }
}

#[cfg(feature = "http3")]
static VERSION_STR: &[u8] = b"mpv-net 0.2.0 (HTTP/1.1, HTTP/2, HTTP/3)\0";
#[cfg(not(feature = "http3"))]
static VERSION_STR: &[u8] = b"mpv-net 0.2.0 (HTTP/1.1, HTTP/2)\0";

#[no_mangle]
pub extern "C" fn mpv_net_version() -> *const c_char {
    VERSION_STR.as_ptr() as *const c_char
}

#[no_mangle]
pub extern "C" fn mpv_net_last_error() -> *const c_char {
    LAST_ERR.with(|e| e.borrow().as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_open(opts: *const MpvNetOpenOpts) -> *mut MpvNetStream {
    if opts.is_null() {
        set_err("Null MpvNetOpenOpts");
        return std::ptr::null_mut();
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        let (url, cfg) = opts_to_cfg(&*opts)?;
        let inner = FastHttpStream::open(&url, cfg)?;
        let mime_c = inner
            .mime_type()
            .and_then(|s| CString::new(s.replace('\0', "")).ok());
        Ok::<_, String>(Box::into_raw(Box::new(MpvNetStream { inner, mime_c })))
    }));
    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(e)) => {
            set_err(&e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_err("Panic in mpv_net_stream_open");
            std::ptr::null_mut()
        }
    }
}

pub type MpvNetReadInterrupt = Option<unsafe extern "C" fn(*mut c_void) -> bool>;

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_read(
    s: *mut MpvNetStream,
    buf: *mut u8,
    len: usize,
) -> i64 {
    mpv_net_stream_read_interruptible(s, buf, len, None, std::ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_read_interruptible(
    s: *mut MpvNetStream,
    buf: *mut u8,
    len: usize,
    interrupt: MpvNetReadInterrupt,
    ctx: *mut c_void,
) -> i64 {
    if s.is_null() || buf.is_null() {
        set_err("Null pointer passed to mpv_net_stream_read");
        return -1;
    }
    if len == 0 {
        return 0;
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        let slice = std::slice::from_raw_parts_mut(buf, len);
        let check = interrupt.map(|callback| move || callback(ctx));
        (&*s).inner.read_interruptible(slice, check.as_ref().map(|f| f as &dyn Fn() -> bool))
    }));
    match res {
        Ok(Ok(n)) => n as i64,
        Ok(Err(e)) => {
            set_err(&e);
            -1
        }
        Err(_) => {
            set_err("Panic in mpv_net_stream_read");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_seek(s: *mut MpvNetStream, pos: u64) -> i64 {
    if s.is_null() {
        return -1;
    }
    match catch_unwind(AssertUnwindSafe(|| (&*s).inner.seek(pos))) {
        Ok(Ok(new_pos)) => new_pos as i64,
        Ok(Err(e)) => {
            set_err(&e);
            -1
        }
        Err(_) => {
            set_err("Panic in mpv_net_stream_seek");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_size(s: *const MpvNetStream) -> i64 {
    if s.is_null() {
        return -1;
    }
    (&*s).inner.size().map(|sz| sz as i64).unwrap_or(-1)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_is_seekable(s: *const MpvNetStream) -> bool {
    if s.is_null() {
        return false;
    }
    (&*s).inner.is_seekable()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_cached_range(
    s: *const MpvNetStream,
    out_start: *mut u64,
    out_end: *mut u64,
) -> bool {
    if s.is_null() {
        return false;
    }
    let (st, en) = (&*s).inner.cached_range();
    if !out_start.is_null() {
        *out_start = st;
    }
    if !out_end.is_null() {
        *out_end = en;
    }
    en > st
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_update_url(
    s: *const MpvNetStream,
    new_url: *const c_char,
) -> bool {
    if s.is_null() || new_url.is_null() {
        return false;
    }
    let Some(u) = opt_cstr(new_url) else {
        return false;
    };
    if u.is_empty() {
        return false;
    }
    (&*s).inner.update_url(&u);
    true
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_mime_type(s: *const MpvNetStream) -> *const c_char {
    if s.is_null() {
        return std::ptr::null();
    }
    match &(&*s).mime_c {
        Some(cs) => cs.as_ptr(),
        None => std::ptr::null(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_cancel(s: *const MpvNetStream) {
    if !s.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| (&*s).inner.cancel()));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_stats(s: *const MpvNetStream, out: *mut MpvNetStats) {
    if s.is_null() {
        return;
    }
    fill_stats((&*s).inner.stats(), -1, out);
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_stream_close(s: *mut MpvNetStream) {
    if !s.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(s));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_open(
    opts: *const MpvNetOpenOpts,
    mode: MpvNetAbrMode,
    cap: u64,
) -> *mut MpvNetAbrStream {
    if opts.is_null() {
        set_err("Null MpvNetOpenOpts");
        return std::ptr::null_mut();
    }
    let abr_mode = match mode {
        MpvNetAbrMode::Auto => AbrMode::Auto,
        MpvNetAbrMode::MaxHeight => AbrMode::MaxHeight(cap as u32),
        MpvNetAbrMode::MaxBitrate => AbrMode::MaxBitrate(cap),
        MpvNetAbrMode::Manual => AbrMode::ManualVariant(cap as usize),
    };
    let res = catch_unwind(AssertUnwindSafe(|| {
        let (url, cfg) = opts_to_cfg(&*opts)?;
        let inner = AbrStream::open(&url, cfg, abr_mode)?;
        Ok::<_, String>(Box::into_raw(Box::new(MpvNetAbrStream { inner })))
    }));
    match res {
        Ok(Ok(ptr)) => ptr,
        Ok(Err(e)) => {
            set_err(&e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_err("Panic in mpv_net_abr_open");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_read(
    s: *mut MpvNetAbrStream,
    buf: *mut u8,
    len: usize,
) -> i64 {
    mpv_net_abr_read_interruptible(s, buf, len, None, std::ptr::null_mut())
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_read_interruptible(
    s: *mut MpvNetAbrStream,
    buf: *mut u8,
    len: usize,
    interrupt: MpvNetReadInterrupt,
    ctx: *mut c_void,
) -> i64 {
    if s.is_null() || buf.is_null() {
        return -1;
    }
    if len == 0 {
        return 0;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let slice = std::slice::from_raw_parts_mut(buf, len);
        let check = interrupt.map(|callback| move || callback(ctx));
        (&*s).inner.read_interruptible(slice, check.as_ref().map(|f| f as &dyn Fn() -> bool))
    })) {
        Ok(Ok(n)) => n as i64,
        Ok(Err(e)) => {
            set_err(&e);
            -1
        }
        Err(_) => {
            set_err("Panic in mpv_net_abr_read");
            -1
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_seek_time(
    s: *mut MpvNetAbrStream,
    target_secs: f64,
) -> f64 {
    if s.is_null() {
        return -1.0;
    }
    match catch_unwind(AssertUnwindSafe(|| (&*s).inner.seek_time(target_secs))) {
        Ok(Ok(pos)) => pos,
        Ok(Err(e)) => {
            set_err(&e);
            -1.0
        }
        Err(_) => {
            set_err("Panic in mpv_net_abr_seek_time");
            -1.0
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_duration(s: *const MpvNetAbrStream) -> f64 {
    if s.is_null() {
        return -1.0;
    }
    (&*s).inner.duration()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_is_live(s: *const MpvNetAbrStream) -> bool {
    if s.is_null() {
        return false;
    }
    (&*s).inner.is_live()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_variant_count(s: *const MpvNetAbrStream) -> u32 {
    if s.is_null() {
        return 0;
    }
    (&*s).inner.variants().len() as u32
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_variant_info(
    s: *const MpvNetAbrStream,
    idx: u32,
    out: *mut MpvNetVariantInfo,
) -> bool {
    if s.is_null() || out.is_null() {
        return false;
    }
    let Some(v) = (&*s).inner.variant_info(idx as usize) else {
        return false;
    };
    *out = MpvNetVariantInfo {
        bandwidth_bps: v.bandwidth_bps,
        width: v.width,
        height: v.height,
        frame_rate: v.frame_rate,
    };
    true
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_set_variant(
    s: *mut MpvNetAbrStream,
    variant_idx: i32,
) -> bool {
    if s.is_null() {
        return false;
    }
    let opt = if variant_idx < 0 {
        None
    } else {
        Some(variant_idx as usize)
    };
    (&*s).inner.set_variant(opt)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_cancel(s: *const MpvNetAbrStream) {
    if !s.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| (&*s).inner.cancel()));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_stats(s: *const MpvNetAbrStream, out: *mut MpvNetStats) {
    if s.is_null() {
        return;
    }
    let cur = (&*s).inner.current_variant() as i32;
    fill_stats((&*s).inner.stats(), cur, out);
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_abr_close(s: *mut MpvNetAbrStream) {
    if !s.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(s));
        }));
    }
}

pub struct MpvNetAesCtr {
    inner: AesCtrState,
}

pub struct MpvNetAesCbc {
    inner: Aes128CbcState,
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_ctr_create(
    key: *const u8,
    key_len: usize,
    iv_16: *const u8,
) -> *mut MpvNetAesCtr {
    if key.is_null() || iv_16.is_null() {
        set_err("Null key or iv pointer in mpv_net_aes_ctr_create");
        return std::ptr::null_mut();
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        let k = std::slice::from_raw_parts(key, key_len);
        let iv = std::slice::from_raw_parts(iv_16, 16);
        let inner = AesCtrState::new(k, iv)?;
        Ok::<_, String>(Box::into_raw(Box::new(MpvNetAesCtr { inner })))
    }));
    match res {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            set_err(&e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_err("Panic in mpv_net_aes_ctr_create");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_ctr_apply(
    ctx: *const MpvNetAesCtr,
    stream_pos: u64,
    data: *mut u8,
    len: usize,
) {
    if ctx.is_null() || data.is_null() || len == 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let slice = std::slice::from_raw_parts_mut(data, len);
        (&*ctx).inner.apply_at(stream_pos, slice);
    }));
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_ctr_destroy(ctx: *mut MpvNetAesCtr) {
    if !ctx.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(ctx));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_cbc_create(
    key_16: *const u8,
    iv_16: *const u8,
) -> *mut MpvNetAesCbc {
    if key_16.is_null() || iv_16.is_null() {
        set_err("Null key or iv pointer in mpv_net_aes_cbc_create");
        return std::ptr::null_mut();
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        let k = std::slice::from_raw_parts(key_16, 16);
        let iv = std::slice::from_raw_parts(iv_16, 16);
        let inner = Aes128CbcState::new(k, iv)?;
        Ok::<_, String>(Box::into_raw(Box::new(MpvNetAesCbc { inner })))
    }));
    match res {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => {
            set_err(&e);
            std::ptr::null_mut()
        }
        Err(_) => {
            set_err("Panic in mpv_net_aes_cbc_create");
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_cbc_decrypt_blocks(
    ctx: *mut MpvNetAesCbc,
    data: *mut u8,
    len: usize,
) -> bool {
    if ctx.is_null() || (data.is_null() && len > 0) {
        return false;
    }
    if len == 0 {
        return true;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let slice = std::slice::from_raw_parts_mut(data, len);
        (&mut *ctx).inner.decrypt_blocks_in_place(slice)
    })) {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            set_err(&e);
            false
        }
        Err(_) => {
            set_err("Panic in mpv_net_aes_cbc_decrypt_blocks");
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_cbc_unpad_len(
    plain_blocks: *const u8,
    len: usize,
) -> i32 {
    if plain_blocks.is_null() || len < 16 {
        return -1;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let slice = std::slice::from_raw_parts(plain_blocks, len);
        Aes128CbcState::validate_pkcs7_unpad(slice)
    })) {
        Ok(Some(n)) => n as i32,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_aes_cbc_destroy(ctx: *mut MpvNetAesCbc) {
    if !ctx.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(ctx));
        }));
    }
}

async fn wait_cancel_flag(flag_addr: usize) {
    if flag_addr == 0 {
        std::future::pending::<()>().await;
        return;
    }
    let ptr = flag_addr as *const u8;
    loop {
        if unsafe { std::ptr::read_volatile(ptr) } != 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_fetch_bytes(
    opts: *const MpvNetOpenOpts,
    range_start: i64,
    range_end: i64,
    max_bytes: usize,
    cancel_flag: *const u8,
    out_data: *mut *mut u8,
    out_len: *mut usize,
) -> bool {
    if opts.is_null() || out_data.is_null() || out_len.is_null() {
        set_err("Null pointer passed to mpv_net_fetch_bytes");
        return false;
    }
    *out_data = std::ptr::null_mut();
    *out_len = 0;

    if !cancel_flag.is_null() && std::ptr::read_volatile(cancel_flag) != 0 {
        set_err("Cancelled before fetch");
        return false;
    }

    let flag_addr = cancel_flag as usize;
    let res = catch_unwind(AssertUnwindSafe(|| {
        let (url, mut cfg) = opts_to_cfg(&*opts)?;
        if cfg.timeout_secs <= 0.0 || cfg.timeout_secs > 8.0 {
            cfg.timeout_secs = 8.0;
        } else if cfg.timeout_secs < 1.0 {
            cfg.timeout_secs = 1.0;
        }
        if cfg.stall_timeout_secs <= 0.0 || cfg.stall_timeout_secs > 8.0 {
            cfg.stall_timeout_secs = 5.0;
        }
        let cap_bytes = if max_bytes == 0 { 4 * 1024 * 1024 } else { max_bytes };
        let client = build_http_client(&cfg)?;
        let timeout_dur = std::time::Duration::from_secs_f64(cfg.timeout_secs);

        shared_runtime().block_on(async move {
            tokio::time::timeout(timeout_dur, async move {
                let mut req = client.get(&url);
                if range_start >= 0 && range_end >= range_start {
                    req = req
                        .header(
                            reqwest::header::RANGE,
                            format!("bytes={range_start}-{range_end}"),
                        )
                        .header(reqwest::header::ACCEPT_ENCODING, "identity");
                }
                let mut resp = tokio::select! {
                    r = req.send() => r.map_err(|e| format!("fetch send error: {e}"))?,
                    _ = wait_cancel_flag(flag_addr) => return Err("Fetch cancelled".to_string()),
                };
                if !resp.status().is_success() {
                    return Err(format!("HTTP error {}", resp.status().as_u16()));
                }
                let mut data = Vec::new();
                loop {
                    let chunk = tokio::select! {
                        c = resp.chunk() => c.map_err(|e| format!("fetch body error: {e}"))?,
                        _ = wait_cancel_flag(flag_addr) => return Err("Fetch cancelled".to_string()),
                    };
                    let Some(bytes) = chunk else {
                        break;
                    };
                    if data.len().saturating_add(bytes.len()) > cap_bytes {
                        return Err(format!("Fetch exceeded max_bytes ({cap_bytes})"));
                    }
                    data.extend_from_slice(&bytes);
                }
                Ok::<Vec<u8>, String>(data)
            })
            .await
            .map_err(|_| "Fetch timed out".to_string())?
        })
    }));

    match res {
        Ok(Ok(data)) => {
            if data.is_empty() {
                return true;
            }
            let boxed = data.into_boxed_slice();
            let len = boxed.len();
            let ptr = Box::into_raw(boxed) as *mut u8;
            *out_data = ptr;
            *out_len = len;
            true
        }
        Ok(Err(e)) => {
            set_err(&e);
            false
        }
        Err(_) => {
            set_err("Panic in mpv_net_fetch_bytes");
            false
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_net_free_bytes(data: *mut u8, len: usize) {
    if !data.is_null() && len > 0 {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(data, len)));
        }));
    }
}
