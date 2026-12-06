use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::ring::{ConvertScratch, SpscAudioRing};
use crate::wsola::{Scaletempo2Engine, Scaletempo2Opts};

#[repr(C)]
#[derive(Copy, Clone)]
pub struct MpvAudioScaletempo2Opts {
    pub min_playback_rate: f32,
    pub max_playback_rate: f32,
    pub ola_window_size_ms: f32,
    pub wsola_search_interval_ms: f32,
}

impl From<&MpvAudioScaletempo2Opts> for Scaletempo2Opts {
    fn from(o: &MpvAudioScaletempo2Opts) -> Self {
        Self {
            min_playback_rate: o.min_playback_rate,
            max_playback_rate: o.max_playback_rate,
            ola_window_size_ms: o.ola_window_size_ms,
            wsola_search_interval_ms: o.wsola_search_interval_ms,
        }
    }
}

pub struct MpvAudioRing {
    inner: SpscAudioRing,
}

pub struct MpvAudioScratch {
    inner: ConvertScratch,
}

pub struct MpvAudioWsola {
    inner: Scaletempo2Engine,
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_create(min_capacity_bytes: usize) -> *mut MpvAudioRing {
    match catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::new(MpvAudioRing {
            inner: SpscAudioRing::new(min_capacity_bytes),
        }))
    })) {
        Ok(p) => p,
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_push(
    ring: *const MpvAudioRing,
    data: *const u8,
    len: usize,
) -> usize {
    if ring.is_null() || data.is_null() || len == 0 {
        return 0;
    }
    let slice = std::slice::from_raw_parts(data, len);
    (&*ring).inner.push(slice)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_pop(
    ring: *const MpvAudioRing,
    out: *mut u8,
    len: usize,
) -> usize {
    if ring.is_null() || out.is_null() || len == 0 {
        return 0;
    }
    let slice = std::slice::from_raw_parts_mut(out, len);
    (&*ring).inner.pop(slice)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_available_read(ring: *const MpvAudioRing) -> usize {
    if ring.is_null() {
        return 0;
    }
    (&*ring).inner.available_read()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_available_write(ring: *const MpvAudioRing) -> usize {
    if ring.is_null() {
        return 0;
    }
    (&*ring).inner.available_write()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_clear(ring: *const MpvAudioRing) {
    if !ring.is_null() {
        (&*ring).inner.clear();
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_ring_destroy(ring: *mut MpvAudioRing) {
    if !ring.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(ring))));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_scratch_create(initial_bytes: usize) -> *mut MpvAudioScratch {
    match catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::new(MpvAudioScratch {
            inner: ConvertScratch::new(initial_bytes),
        }))
    })) {
        Ok(p) => p,
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_scratch_ensure(
    scratch: *mut MpvAudioScratch,
    needed_bytes: usize,
) -> *mut u8 {
    if scratch.is_null() {
        return std::ptr::null_mut();
    }
    match catch_unwind(AssertUnwindSafe(|| (&mut *scratch).inner.ensure(needed_bytes))) {
        Ok(p) => p,
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_scratch_destroy(scratch: *mut MpvAudioScratch) {
    if !scratch.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(scratch))));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_create(
    opts: *const MpvAudioScaletempo2Opts,
) -> *mut MpvAudioWsola {
    let rust_opts = if opts.is_null() {
        Scaletempo2Opts::default()
    } else {
        Scaletempo2Opts::from(&*opts)
    };
    match catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::new(MpvAudioWsola {
            inner: Scaletempo2Engine::new(rust_opts),
        }))
    })) {
        Ok(p) => p,
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_destroy(ctx: *mut MpvAudioWsola) {
    if !ctx.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(ctx))));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_init(
    ctx: *mut MpvAudioWsola,
    channels: i32,
    sample_rate: i32,
    opts: *const MpvAudioScaletempo2Opts,
) {
    if ctx.is_null() || channels <= 0 || sample_rate <= 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let eng = &mut (&mut *ctx).inner;
        if !opts.is_null() {
            eng.set_opts(Scaletempo2Opts::from(&*opts));
        }
        eng.init(channels as usize, sample_rate as usize);
    }));
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_reset(ctx: *mut MpvAudioWsola) {
    if !ctx.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| (&mut *ctx).inner.reset()));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_ola_hop_size(ctx: *const MpvAudioWsola) -> i32 {
    if ctx.is_null() {
        return 0;
    }
    (&*ctx).inner.ola_hop_size() as i32
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_channels(ctx: *const MpvAudioWsola) -> i32 {
    if ctx.is_null() {
        return 0;
    }
    (&*ctx).inner.channels() as i32
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_get_latency(
    ctx: *const MpvAudioWsola,
    playback_rate: f64,
) -> f64 {
    if ctx.is_null() {
        return 0.0;
    }
    (&*ctx).inner.get_latency(playback_rate)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_fill_input(
    ctx: *mut MpvAudioWsola,
    planes: *const *const u8,
    frame_size: i32,
    playback_rate: f64,
) -> i32 {
    if ctx.is_null() || planes.is_null() || frame_size <= 0 {
        return 0;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let eng = &mut (&mut *ctx).inner;
        let ch = eng.channels();
        if ch == 0 {
            return 0;
        }
        let fs = frame_size as usize;
        let raw_planes = std::slice::from_raw_parts(planes, ch);
        let mut refs: Vec<&[f32]> = Vec::with_capacity(ch);
        for &ptr in raw_planes {
            if ptr.is_null() {
                return 0;
            }
            refs.push(std::slice::from_raw_parts(ptr as *const f32, fs));
        }
        eng.fill_input_buffer(&refs, playback_rate) as i32
    })) {
        Ok(n) => n,
        Err(_) => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_set_final(ctx: *mut MpvAudioWsola) {
    if !ctx.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| (&mut *ctx).inner.set_final()));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_fill_output(
    ctx: *mut MpvAudioWsola,
    dest: *const *mut f32,
    dest_size: i32,
    playback_rate: f64,
) -> i32 {
    if ctx.is_null() || dest.is_null() || dest_size <= 0 {
        return 0;
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let eng = &mut (&mut *ctx).inner;
        let ch = eng.channels();
        if ch == 0 {
            return 0;
        }
        let ds = dest_size as usize;
        let raw_dest = std::slice::from_raw_parts(dest, ch);
        let mut slices: Vec<&mut [f32]> = Vec::with_capacity(ch);
        for &ptr in raw_dest {
            if ptr.is_null() {
                return 0;
            }
            slices.push(std::slice::from_raw_parts_mut(ptr, ds));
        }
        eng.fill_buffer(&mut slices, ds, playback_rate) as i32
    })) {
        Ok(n) => n,
        Err(_) => 0,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_audio_wsola_frames_available(
    ctx: *const MpvAudioWsola,
    playback_rate: f64,
) -> bool {
    if ctx.is_null() {
        return false;
    }
    (&*ctx).inner.frames_available(playback_rate)
}
