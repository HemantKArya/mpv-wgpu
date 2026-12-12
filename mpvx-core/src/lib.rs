#![allow(clippy::missing_safety_doc)]

use mpv_audio::{SpscAudioRing, WsolaProcessor};
use mpv_cache::{AsyncDiskSpool, PreviewNetworkPolicy, PreviewResolution, SeekPreviewConfig, SeekPreviewEngine, ShardedPacketFreelist, ThumbnailTile};
use mpv_ipc::AsyncIpcServer;
use mpv_net::{
    aes128_cbc_decrypt, aes128_ctr_apply_in_place, ProxyEngine, ResilientHttpStream, StreamConfig,
};
use mpv_parse::{cookie, ebml, json, regex_safe::SafeRegex};
use std::cell::RefCell;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_void};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::slice;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::runtime::{Builder, Runtime};

pub const MPVX_ABI_VERSION: u32 = 1;

#[repr(i32)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum MpvxStatus {
    Ok = 0,
    ErrInvalidArg = -1,
    ErrNetwork = -2,
    ErrTimeout = -3,
    ErrEof = -4,
    ErrIo = -5,
    ErrParse = -6,
    ErrFull = -7,
    ErrEmpty = -8,
    ErrCrypto = -9,
    ErrInternal = -10,
    ErrPanic = -11,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::new("").unwrap());
}

fn set_last_error(msg: impl Into<String>) {
    let clean = msg.into().replace('\0', " ");
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = CString::new(clean).unwrap_or_else(|_| CString::new("error").unwrap());
    });
}

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(4)
            .thread_name("mpvx-tokio")
            .enable_all()
            .build()
            .expect("failed to start mpvx Tokio runtime")
    })
}

fn ffi_guard<F: FnOnce() -> MpvxStatus>(f: F) -> MpvxStatus {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(st) => st,
        Err(_) => {
            set_last_error("Rust panic crossed mpvx FFI boundary");
            MpvxStatus::ErrPanic
        }
    }
}

unsafe fn cstr_opt(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(ToOwned::to_owned)
}

#[no_mangle]
pub extern "C" fn mpvx_init(worker_threads: u32) -> MpvxStatus {
    ffi_guard(|| {
        let threads = if worker_threads == 0 {
            4
        } else {
            worker_threads.min(32) as usize
        };
        let _ = RUNTIME.get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(threads)
                .thread_name("mpvx-tokio")
                .enable_all()
                .build()
                .expect("failed to build mpvx Tokio runtime")
        });
        MpvxStatus::Ok
    })
}

#[no_mangle]
pub extern "C" fn mpvx_abi_version() -> u32 {
    MPVX_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn mpvx_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

// =============================================================================
// 1. mpv-net FFI
// =============================================================================

#[repr(C)]
pub struct MpvxNetConfig {
    pub connect_timeout_ms: u32,
    pub read_timeout_ms: u32,
    pub max_retries: u32,
    pub base_backoff_ms: u32,
    pub max_backoff_ms: u32,
    pub enable_http3: bool,
    pub enable_http2: bool,
    pub user_agent: *const c_char,
    pub proxy_url: *const c_char,
    pub no_proxy: *const c_char,
}

#[repr(C)]
pub struct MpvxNetStats {
    pub bytes_downloaded: u64,
    pub reconnect_count: u64,
    pub retry_count: u64,
    pub content_length: u64,
    pub active_http_version: u32,
    pub seekable: bool,
}

pub struct MpvxNetStream(parking_lot::Mutex<ResilientHttpStream>);

#[no_mangle]
pub unsafe extern "C" fn mpvx_net_open(
    url: *const c_char,
    cfg: *const MpvxNetConfig,
) -> *mut MpvxNetStream {
    let Some(url_str) = cstr_opt(url) else {
        set_last_error("null or non-UTF8 url");
        return std::ptr::null_mut();
    };
    let mut scfg = StreamConfig::default();
    if !cfg.is_null() {
        let c = &*cfg;
        if c.connect_timeout_ms > 0 {
            scfg.connect_timeout = Duration::from_millis(c.connect_timeout_ms as u64);
        }
        if c.read_timeout_ms > 0 {
            scfg.read_timeout = Duration::from_millis(c.read_timeout_ms as u64);
        }
        scfg.max_retries = c.max_retries;
        if c.base_backoff_ms > 0 {
            scfg.base_backoff = Duration::from_millis(c.base_backoff_ms as u64);
        }
        if c.max_backoff_ms > 0 {
            scfg.max_backoff = Duration::from_millis(c.max_backoff_ms as u64);
        }
        scfg.enable_http3 = c.enable_http3;
        scfg.enable_http2 = c.enable_http2;
        if let Some(ua) = cstr_opt(c.user_agent) {
            scfg.user_agent = ua;
        }
        let proxy_url = cstr_opt(c.proxy_url);
        let no_proxy = cstr_opt(c.no_proxy);
        match ProxyEngine::new(proxy_url, no_proxy) {
            Ok(pe) => scfg.proxy = pe,
            Err(e) => {
                set_last_error(e.to_string());
                return std::ptr::null_mut();
            }
        }
    }

    match runtime().block_on(ResilientHttpStream::open(url_str, scfg)) {
        Ok(stream) => Box::into_raw(Box::new(MpvxNetStream(parking_lot::Mutex::new(stream)))),
        Err(e) => {
            set_last_error(e.to_string());
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_net_read(
    stream: *mut MpvxNetStream,
    buf: *mut u8,
    len: usize,
) -> i64 {
    if stream.is_null() || buf.is_null() || len > isize::MAX as usize {
        return MpvxStatus::ErrInvalidArg as i64;
    }
    let dst = slice::from_raw_parts_mut(buf, len);
    match runtime().block_on((*stream).0.lock().read(dst)) {
        Ok(n) => n as i64,
        Err(e) => {
            set_last_error(e.to_string());
            MpvxStatus::ErrNetwork as i64
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_net_seek(stream: *mut MpvxNetStream, offset: u64) -> MpvxStatus {
    ffi_guard(|| {
        if stream.is_null() {
            return MpvxStatus::ErrInvalidArg;
        }
        match runtime().block_on((*stream).0.lock().seek(offset)) {
            Ok(()) => MpvxStatus::Ok,
            Err(e) => {
                set_last_error(e.to_string());
                MpvxStatus::ErrNetwork
            }
        }
    })
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_net_stats(
    stream: *const MpvxNetStream,
    out_stats: *mut MpvxNetStats,
) -> MpvxStatus {
    if stream.is_null() || out_stats.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let Some(locked) = (*stream).0.try_lock() else {
        return MpvxStatus::ErrEmpty;
    };
    let s = locked.stats();
    *out_stats = MpvxNetStats {
        bytes_downloaded: s.bytes_downloaded,
        reconnect_count: s.reconnect_count,
        retry_count: s.retry_count,
        content_length: s.content_length.unwrap_or(u64::MAX),
        active_http_version: s.active_http_version,
        seekable: s.seekable,
    };
    MpvxStatus::Ok
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_net_close(stream: *mut MpvxNetStream) {
    if !stream.is_null() {
        drop(Box::from_raw(stream));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_crypto_aes128_cbc_decrypt(
    key: *const u8,
    iv: *const u8,
    in_buf: *const u8,
    in_len: usize,
    out_buf: *mut u8,
    out_len: *mut usize,
) -> MpvxStatus {
    if key.is_null() || iv.is_null() || in_buf.is_null() || out_buf.is_null() || out_len.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let k: [u8; 16] = slice::from_raw_parts(key, 16).try_into().unwrap();
    let v: [u8; 16] = slice::from_raw_parts(iv, 16).try_into().unwrap();
    let input = slice::from_raw_parts(in_buf, in_len);
    match aes128_cbc_decrypt(&k, &v, input) {
        Ok(pt) => {
            if pt.len() > *out_len {
                return MpvxStatus::ErrFull;
            }
            slice::from_raw_parts_mut(out_buf, pt.len()).copy_from_slice(&pt);
            *out_len = pt.len();
            MpvxStatus::Ok
        }
        Err(e) => {
            set_last_error(e.to_string());
            MpvxStatus::ErrCrypto
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_crypto_aes128_ctr_apply(
    key: *const u8,
    iv: *const u8,
    byte_offset: u64,
    data: *mut u8,
    len: usize,
) -> MpvxStatus {
    if key.is_null() || iv.is_null() || data.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let k: [u8; 16] = slice::from_raw_parts(key, 16).try_into().unwrap();
    let v: [u8; 16] = slice::from_raw_parts(iv, 16).try_into().unwrap();
    let buf = slice::from_raw_parts_mut(data, len);
    match aes128_ctr_apply_in_place(&k, &v, byte_offset, buf) {
        Ok(()) => MpvxStatus::Ok,
        Err(e) => {
            set_last_error(e.to_string());
            MpvxStatus::ErrCrypto
        }
    }
}

// =============================================================================
// 2. mpv-cache FFI
// =============================================================================

pub struct MpvxPacketPool(ShardedPacketFreelist);
pub struct MpvxDiskSpool(AsyncDiskSpool);

#[no_mangle]
pub extern "C" fn mpvx_pool_create(max_bytes: usize, shards: u32) -> *mut MpvxPacketPool {
    Box::into_raw(Box::new(MpvxPacketPool(ShardedPacketFreelist::new(
        max_bytes,
        shards as usize,
    ))))
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_pool_alloc(
    pool: *mut MpvxPacketPool,
    size: usize,
    out_cap: *mut usize,
) -> *mut u8 {
    if pool.is_null() || out_cap.is_null() {
        return std::ptr::null_mut();
    }
    let mut vec = (*pool).0.acquire(size);
    let cap = vec.capacity();
    let ptr = vec.as_mut_ptr();
    std::mem::forget(vec);
    *out_cap = cap;
    ptr
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_pool_free(pool: *mut MpvxPacketPool, ptr: *mut u8, cap: usize) {
    if pool.is_null() || ptr.is_null() {
        return;
    }
    let vec = Vec::from_raw_parts(ptr, 0, cap);
    (*pool).0.release(vec);
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_pool_bytes_in_use(pool: *const MpvxPacketPool) -> usize {
    if pool.is_null() {
        return 0;
    }
    (*pool).0.bytes_in_use()
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_pool_destroy(pool: *mut MpvxPacketPool) {
    if !pool.is_null() {
        drop(Box::from_raw(pool));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_spool_open(
    path: *const c_char,
    max_bytes: u64,
) -> *mut MpvxDiskSpool {
    let Some(p) = cstr_opt(path) else {
        return std::ptr::null_mut();
    };
    match runtime().block_on(AsyncDiskSpool::open_temporary(std::path::Path::new(&p), max_bytes)) {
        Ok(s) => Box::into_raw(Box::new(MpvxDiskSpool(s))),
        Err(e) => {
            set_last_error(e.to_string());
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_spool_write(
    spool: *mut MpvxDiskSpool,
    stream_offset: u64,
    data: *const u8,
    len: usize,
) -> MpvxStatus {
    if spool.is_null() || data.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let slice = slice::from_raw_parts(data, len);
    match runtime().block_on((*spool).0.write_chunk(stream_offset, slice)) {
        Ok(()) => MpvxStatus::Ok,
        Err(e) => {
            set_last_error(e.to_string());
            MpvxStatus::ErrIo
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_spool_read(
    spool: *mut MpvxDiskSpool,
    stream_offset: u64,
    out_buf: *mut u8,
    len: usize,
) -> i64 {
    if spool.is_null() || out_buf.is_null() {
        return MpvxStatus::ErrInvalidArg as i64;
    }
    let dst = slice::from_raw_parts_mut(out_buf, len);
    match runtime().block_on((*spool).0.read_at(stream_offset, dst)) {
        Ok(Some(n)) => n as i64,
        Ok(None) => MpvxStatus::ErrEmpty as i64,
        Err(e) => {
            set_last_error(e.to_string());
            MpvxStatus::ErrIo as i64
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_spool_close(spool: *mut MpvxDiskSpool) {
    if !spool.is_null() {
        drop(Box::from_raw(spool));
    }
}

// =============================================================================
// 3. mpv-audio FFI
// =============================================================================

pub struct MpvxAudioRing(SpscAudioRing);
pub struct MpvxWsola {
    inner: WsolaProcessor,
    channels: usize,
}

#[no_mangle]
pub extern "C" fn mpvx_audio_ring_create(capacity_samples: usize) -> *mut MpvxAudioRing {
    if capacity_samples > 16 * 1024 * 1024 {
        set_last_error("audio ring exceeds the 16 Mi sample limit");
        return std::ptr::null_mut();
    }
    Box::into_raw(Box::new(MpvxAudioRing(SpscAudioRing::new(capacity_samples))))
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_audio_ring_write(
    ring: *mut MpvxAudioRing,
    samples: *const f32,
    count: usize,
) -> usize {
    if ring.is_null() || samples.is_null() || count > isize::MAX as usize / size_of::<f32>() {
        return 0;
    }
    (*ring).0.write(slice::from_raw_parts(samples, count))
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_audio_ring_read(
    ring: *mut MpvxAudioRing,
    out_samples: *mut f32,
    count: usize,
) -> usize {
    if ring.is_null() || out_samples.is_null() || count > isize::MAX as usize / size_of::<f32>() {
        return 0;
    }
    (*ring).0.read(slice::from_raw_parts_mut(out_samples, count))
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_audio_ring_available(ring: *const MpvxAudioRing) -> usize {
    if ring.is_null() {
        return 0;
    }
    (*ring).0.available_read()
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_audio_ring_destroy(ring: *mut MpvxAudioRing) {
    if !ring.is_null() {
        drop(Box::from_raw(ring));
    }
}

#[no_mangle]
pub extern "C" fn mpvx_wsola_create(
    sample_rate: u32,
    channels: u32,
    playback_rate: f64,
) -> *mut MpvxWsola {
    let ch = (channels as usize).clamp(1, 16);
    Box::into_raw(Box::new(MpvxWsola {
        inner: WsolaProcessor::new(sample_rate, ch, playback_rate),
        channels: ch,
    }))
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_wsola_set_rate(
    wsola: *mut MpvxWsola,
    playback_rate: f64,
) -> MpvxStatus {
    if wsola.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    (*wsola).inner.set_rate(playback_rate);
    MpvxStatus::Ok
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_wsola_process(
    wsola: *mut MpvxWsola,
    in_interleaved: *const f32,
    in_frames: usize,
    out_interleaved: *mut f32,
    out_capacity_frames: usize,
) -> i64 {
    if wsola.is_null() || in_interleaved.is_null() || out_interleaved.is_null() {
        return MpvxStatus::ErrInvalidArg as i64;
    }
    // Channels inferred via stride (interleaved f32 frames).
    let ch = (*wsola).channels;
    let in_slice = slice::from_raw_parts(in_interleaved, in_frames.saturating_mul(ch));
    let out_slice = slice::from_raw_parts_mut(out_interleaved, out_capacity_frames.saturating_mul(ch));
    (*wsola).inner.process(in_slice, out_slice) as i64
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_wsola_reset(wsola: *mut MpvxWsola) {
    if !wsola.is_null() {
        (*wsola).inner.reset();
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_wsola_destroy(wsola: *mut MpvxWsola) {
    if !wsola.is_null() {
        drop(Box::from_raw(wsola));
    }
}

// =============================================================================
// 4. mpv-parse FFI
// =============================================================================

pub struct MpvxRegex(SafeRegex);

#[no_mangle]
pub unsafe extern "C" fn mpvx_parse_json_validate(
    input: *const c_char,
    len: usize,
    max_depth: u32,
) -> MpvxStatus {
    if input.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let bytes = slice::from_raw_parts(input as *const u8, len);
    let Ok(s) = std::str::from_utf8(bytes) else {
        return MpvxStatus::ErrParse;
    };
    match json::parse_bounded_json(s, max_depth) {
        Ok(_) => MpvxStatus::Ok,
        Err(e) => {
            set_last_error(e.to_string());
            MpvxStatus::ErrParse
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_regex_compile(pattern: *const c_char) -> *mut MpvxRegex {
    let Some(pat) = cstr_opt(pattern) else {
        return std::ptr::null_mut();
    };
    match SafeRegex::compile(&pat) {
        Ok(r) => Box::into_raw(Box::new(MpvxRegex(r))),
        Err(e) => {
            set_last_error(e.to_string());
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_regex_is_match(
    re: *const MpvxRegex,
    text: *const c_char,
    len: usize,
) -> i32 {
    if re.is_null() || text.is_null() {
        return MpvxStatus::ErrInvalidArg as i32;
    }
    let bytes = slice::from_raw_parts(text as *const u8, len);
    let Ok(s) = std::str::from_utf8(bytes) else {
        return 0;
    };
    if (*re).0.is_match(s) { 1 } else { 0 }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_regex_free(re: *mut MpvxRegex) {
    if !re.is_null() {
        drop(Box::from_raw(re));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_ebml_read_vint(
    buf: *const u8,
    len: usize,
    out_value: *mut u64,
) -> i32 {
    if buf.is_null() || out_value.is_null() {
        return MpvxStatus::ErrInvalidArg as i32;
    }
    let bytes = slice::from_raw_parts(buf, len);
    match ebml::read_vint(bytes) {
        Ok((val, consumed)) => {
            *out_value = val;
            consumed as i32
        }
        Err(_) => MpvxStatus::ErrParse as i32,
    }
}

// =============================================================================
// 5. mpv-ipc FFI
// =============================================================================

pub struct MpvxIpcServer(AsyncIpcServer);

pub type MpvxIpcCommandCb = extern "C" fn(u64, *const c_char, usize, *mut c_void);

struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}
unsafe impl Sync for SendPtr {}

#[no_mangle]
pub unsafe extern "C" fn mpvx_ipc_start(
    socket_path: *const c_char,
    per_client_queue_capacity: usize,
    on_command: MpvxIpcCommandCb,
    userdata: *mut c_void,
) -> *mut MpvxIpcServer {
    let Some(path) = cstr_opt(socket_path) else {
        return std::ptr::null_mut();
    };
    let ud = Arc::new(SendPtr(userdata));
    let handler = Arc::new(move |client_id: u64, cmd: String| {
        if let Ok(cstr) = CString::new(cmd) {
            let bytes = cstr.as_bytes();
            on_command(client_id, cstr.as_ptr(), bytes.len(), ud.0);
        }
    });
    match AsyncIpcServer::start(runtime().handle(), path, per_client_queue_capacity, handler) {
        Ok(srv) => Box::into_raw(Box::new(MpvxIpcServer(srv))),
        Err(e) => {
            set_last_error(e.to_string());
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_ipc_send_client(
    srv: *mut MpvxIpcServer,
    client_id: u64,
    json_ptr: *const c_char,
    len: usize,
) -> MpvxStatus {
    if srv.is_null() || json_ptr.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let bytes = slice::from_raw_parts(json_ptr as *const u8, len);
    let Ok(s) = std::str::from_utf8(bytes) else {
        return MpvxStatus::ErrInvalidArg;
    };
    match (*srv).0.send_to_client(client_id, s.to_string()) {
        Ok(()) => MpvxStatus::Ok,
        Err(_) => MpvxStatus::ErrFull,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_ipc_broadcast_event(
    srv: *mut MpvxIpcServer,
    json_ptr: *const c_char,
    len: usize,
) -> MpvxStatus {
    if srv.is_null() || json_ptr.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let bytes = slice::from_raw_parts(json_ptr as *const u8, len);
    let Ok(s) = std::str::from_utf8(bytes) else {
        return MpvxStatus::ErrInvalidArg;
    };
    (*srv).0.broadcast_event(s);
    MpvxStatus::Ok
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_ipc_client_count(srv: *const MpvxIpcServer) -> usize {
    if srv.is_null() {
        return 0;
    }
    (*srv).0.client_count()
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_ipc_stop(srv: *mut MpvxIpcServer) {
    if !srv.is_null() {
        drop(Box::from_raw(srv));
    }
}

// =============================================================================
// 6. Native 4-Tier Hover Seek-Preview FFI
// =============================================================================

pub struct MpvxPreview(parking_lot::Mutex<SeekPreviewEngine>);

#[repr(C)]
pub struct MpvxPreviewResult {
    pub tier: i32,
    pub bucket: u64,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub byte_len: usize,
}

#[no_mangle]
pub extern "C" fn mpvx_preview_create(
    max_dim: u32,
    max_tiles: usize,
    max_ram_bytes: usize,
    network_policy: i32,
) -> *mut MpvxPreview {
    let policy = match network_policy {
        1 => PreviewNetworkPolicy::CachedOnly,
        2 => PreviewNetworkPolicy::Off,
        _ => PreviewNetworkPolicy::Auto,
    };
    let cfg = SeekPreviewConfig {
        enabled: true,
        max_dim,
        max_tiles,
        max_ram_bytes,
        bucket_secs: 1.0,
        network_policy: policy,
    };
    Box::into_raw(Box::new(MpvxPreview(parking_lot::Mutex::new(
        SeekPreviewEngine::new(cfg),
    ))))
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_preview_load_vtt(
    prev: *mut MpvxPreview,
    vtt_text: *const c_char,
    len: usize,
) -> usize {
    if prev.is_null() || vtt_text.is_null() || len > 1024 * 1024 {
        return 0;
    }
    let bytes = slice::from_raw_parts(vtt_text as *const u8, len);
    let Ok(s) = std::str::from_utf8(bytes) else {
        return 0;
    };
    (*prev).0.lock().load_webvtt_storyboard(s)
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_preview_put_tile(
    prev: *mut MpvxPreview,
    ts_secs: f64,
    w: u32,
    h: u32,
    data: *const u8,
    len: usize,
) -> MpvxStatus {
    if prev.is_null() || data.is_null() {
        return MpvxStatus::ErrInvalidArg;
    }
    let mut engine = (*prev).0.lock();
    if !engine.accepts_tile(ts_secs, w, h, len) {
        return MpvxStatus::ErrInvalidArg;
    }
    engine.put_tile(ThumbnailTile {
        timestamp_secs: ts_secs,
        width: w,
        height: h,
        data: slice::from_raw_parts(data, len).to_vec(),
    });
    MpvxStatus::Ok
}

/// Copy an already-decoded preview tile without exposing Rust-owned memory.
#[no_mangle]
pub unsafe extern "C" fn mpvx_preview_copy_tile(
    prev: *mut MpvxPreview,
    ts_secs: f64,
    out: *mut u8,
    capacity: usize,
) -> i64 {
    if prev.is_null() || !ts_secs.is_finite() || ts_secs < 0.0 {
        return MpvxStatus::ErrInvalidArg as i64;
    }
    let engine = (*prev).0.lock();
    let Some(data) = engine.cached_tile(ts_secs) else {
        return MpvxStatus::ErrEmpty as i64;
    };
    if out.is_null() || capacity < data.len() {
        return data.len() as i64;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), out, data.len());
    data.len() as i64
}

/// Copy the matching WebVTT storyboard sprite URI for `ts_secs` (NUL-terminated).
#[no_mangle]
pub unsafe extern "C" fn mpvx_preview_copy_storyboard_uri(
    prev: *mut MpvxPreview,
    ts_secs: f64,
    out: *mut c_char,
    capacity: usize,
) -> i64 {
    if prev.is_null() || !ts_secs.is_finite() || ts_secs < 0.0 {
        return MpvxStatus::ErrInvalidArg as i64;
    }
    let engine = (*prev).0.lock();
    let Some(uri) = engine.storyboard_uri(ts_secs) else {
        return MpvxStatus::ErrEmpty as i64;
    };
    let bytes = uri.as_bytes();
    if out.is_null() || capacity <= bytes.len() {
        return bytes.len() as i64;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, bytes.len());
    *out.add(bytes.len()) = 0;
    bytes.len() as i64
}

/// Select the optimal HLS/DASH rendition index using mpv-net's AbrController.
/// mode: 0=auto, 1=manual, 2=low-latency, 3=data-saver.
/// Returns the chosen index in `0..count`, or -1 on invalid input.
#[no_mangle]
pub unsafe extern "C" fn mpvx_abr_select_rendition(
    mode: i32,
    min_bps: i64,
    max_bps: i64,
    measured_bps: f64,
    buffer_secs: f64,
    bitrates: *const i64,
    count: usize,
    current_idx: i32,
) -> i32 {
    if bitrates.is_null() || count == 0 || count > 256 {
        return -1;
    }
    let cur = if current_idx >= 0 && (current_idx as usize) < count {
        current_idx as usize
    } else {
        0
    };
    if mode == 1 {
        return cur as i32;
    }
    let slice = slice::from_raw_parts(bitrates, count);
    let min_u = if min_bps > 0 { min_bps as u64 } else { 0u64 };
    let max_u = if max_bps > 0 { max_bps as u64 } else { u64::MAX };

    // Build (orig_idx, bitrate) pairs sorted ascending by bitrate.
    let mut indexed: Vec<(usize, u64)> = slice
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| if b > 0 { Some((i, b as u64)) } else { None })
        .collect();
    if indexed.is_empty() {
        return cur as i32;
    }
    indexed.sort_by_key(|&(_, b)| b);

    // Filter to [min_u, max_u]; fall back to <= max_u, then smallest overall.
    let mut candidates: Vec<(usize, u64)> = indexed
        .iter()
        .copied()
        .filter(|&(_, b)| b >= min_u && b <= max_u)
        .collect();
    if candidates.is_empty() {
        candidates = indexed.iter().copied().filter(|&(_, b)| b <= max_u).collect();
    }
    if candidates.is_empty() {
        candidates.push(indexed[0]);
    }

    // low-latency (2) or data-saver (3): pick lowest qualifying rendition.
    if mode == 2 || mode == 3 {
        return candidates[0].0 as i32;
    }

    // auto (0): use mpv-net AbrController with measured_bps & buffer_secs.
    let est = if measured_bps.is_finite() && measured_bps > 0.0 {
        measured_bps
    } else {
        // Without a live throughput measurement yet, pick highest qualifying variant.
        return candidates[candidates.len() - 1].0 as i32;
    };
    let buf = if buffer_secs.is_finite() && buffer_secs >= 0.0 {
        std::time::Duration::from_secs_f64(buffer_secs)
    } else {
        std::time::Duration::from_secs(10)
    };
    let variants: Vec<mpv_net::abr::MediaVariant> = candidates
        .iter()
        .map(|&(idx, bw)| mpv_net::abr::MediaVariant {
            id: idx.to_string(),
            bandwidth_bps: bw,
            width: 0,
            height: 0,
            codecs: String::new(),
            uri: String::new(),
        })
        .collect();
    let mut ctrl = mpv_net::abr::AbrController::new(est);
    let chosen = ctrl.select_variant(&variants, buf).unwrap_or(0);
    candidates[chosen].0 as i32
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_preview_query(
    prev: *mut MpvxPreview,
    ts_secs: f64,
    is_network: bool,
    in_cache: bool,
    out_res: *mut MpvxPreviewResult,
) -> MpvxStatus {
    if prev.is_null() || out_res.is_null() || !ts_secs.is_finite() || ts_secs < 0.0 {
        return MpvxStatus::ErrInvalidArg;
    }
    let res = (*prev)
        .0
        .lock()
        .resolve_hover(ts_secs, is_network, in_cache);
    *out_res = match res {
        PreviewResolution::SkippedByPolicy => MpvxPreviewResult {
            tier: 0, bucket: 0, x: 0, y: 0, width: 0, height: 0, byte_len: 0,
        },
        PreviewResolution::RamCacheHit { bucket, width, height, byte_len } => MpvxPreviewResult {
            tier: 1, bucket, x: 0, y: 0, width, height, byte_len,
        },
        PreviewResolution::StoryboardSprite(c) => MpvxPreviewResult {
            tier: 2, bucket: 0, x: c.x, y: c.y, width: c.w, height: c.h, byte_len: 0,
        },
        PreviewResolution::DemuxCacheDecode { bucket, .. } => MpvxPreviewResult {
            tier: 3, bucket, x: 0, y: 0, width: 0, height: 0, byte_len: 0,
        },
        PreviewResolution::WorkerScheduled { bucket, .. } => MpvxPreviewResult {
            tier: 4, bucket, x: 0, y: 0, width: 0, height: 0, byte_len: 0,
        },
    };
    MpvxStatus::Ok
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_preview_destroy(prev: *mut MpvxPreview) {
    if !prev.is_null() {
        drop(Box::from_raw(prev));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpvx_parse_cookies_header(
    netscape_txt: *const c_char,
    len: usize,
    out_buf: *mut c_char,
    out_cap: usize,
) -> i64 {
    if netscape_txt.is_null() || out_buf.is_null() || out_cap == 0 {
        return MpvxStatus::ErrInvalidArg as i64;
    }
    let bytes = slice::from_raw_parts(netscape_txt as *const u8, len);
    let Ok(s) = std::str::from_utf8(bytes) else {
        return MpvxStatus::ErrParse as i64;
    };
    let cookies = cookie::parse_netscape_cookies(s);
    let mut formatted = String::new();
    for c in cookies {
        if !formatted.is_empty() {
            formatted.push_str("\r\n");
        }
        formatted.push_str(&format!(
            "{}={}; domain={}; path={}{}",
            c.name,
            c.value,
            c.domain,
            c.path,
            if c.secure { "; secure" } else { "" }
        ));
    }
    let out_bytes = formatted.as_bytes();
    if out_bytes.len() + 1 > out_cap {
        return MpvxStatus::ErrFull as i64;
    }
    let dst = slice::from_raw_parts_mut(out_buf as *mut u8, out_cap);
    dst[..out_bytes.len()].copy_from_slice(out_bytes);
    dst[out_bytes.len()] = 0;
    out_bytes.len() as i64
}
