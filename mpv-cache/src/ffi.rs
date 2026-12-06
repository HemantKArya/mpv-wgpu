use std::ffi::{c_void, CStr};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::pool::ShardedPacketPool;
use crate::spool::IndexedDiskSpool;

pub struct MpvCachePool {
    inner: ShardedPacketPool,
}

pub struct MpvCacheSpool {
    inner: IndexedDiskSpool,
}

#[no_mangle]
pub extern "C" fn mpv_cache_pool_create(per_shard_cap: usize) -> *mut MpvCachePool {
    match catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::new(MpvCachePool {
            inner: ShardedPacketPool::new(per_shard_cap),
        }))
    })) {
        Ok(p) => p,
        Err(_) => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_pool_push(
    pool: *const MpvCachePool,
    ptr: *mut c_void,
) -> bool {
    if pool.is_null() {
        return false;
    }
    (&*pool).inner.push(ptr)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_pool_pop(pool: *const MpvCachePool) -> *mut c_void {
    if pool.is_null() {
        return std::ptr::null_mut();
    }
    (&*pool).inner.pop()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_pool_drain(
    pool: *const MpvCachePool,
    free_cb: Option<unsafe extern "C" fn(*mut c_void)>,
) {
    if !pool.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| (&*pool).inner.drain_all(free_cb)));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_pool_destroy(
    pool: *mut MpvCachePool,
    free_cb: Option<unsafe extern "C" fn(*mut c_void)>,
) {
    if !pool.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            (&*pool).inner.drain_all(free_cb);
            drop(Box::from_raw(pool));
        }));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_spool_create(
    cache_dir: *const c_char,
    unlink_mode: i32,
) -> *mut MpvCacheSpool {
    match catch_unwind(AssertUnwindSafe(|| {
        let dir_str = if cache_dir.is_null() {
            None
        } else {
            Some(CStr::from_ptr(cache_dir).to_string_lossy().into_owned())
        };
        let spool = IndexedDiskSpool::create(dir_str.as_deref(), unlink_mode).ok()?;
        Some(Box::into_raw(Box::new(MpvCacheSpool { inner: spool })))
    })) {
        Ok(Some(p)) => p,
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_spool_write_record(
    spool: *mut MpvCacheSpool,
    data: *const u8,
    len: usize,
) -> i64 {
    if spool.is_null() || (data.is_null() && len > 0) {
        return -1;
    }
    let slice = if len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len)
    };
    match catch_unwind(AssertUnwindSafe(|| (&mut *spool).inner.write_record(slice))) {
        Ok(Ok(pos)) => i64::try_from(pos).unwrap_or(-1),
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_spool_record_len(
    spool: *const MpvCacheSpool,
    pos: u64,
) -> i64 {
    if spool.is_null() {
        return -1;
    }
    (&*spool)
        .inner
        .record_len(pos)
        .map(|l| l as i64)
        .unwrap_or(-1)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_spool_read_record(
    spool: *mut MpvCacheSpool,
    pos: u64,
    out_buf: *mut u8,
    max_len: usize,
) -> i32 {
    if spool.is_null() || (out_buf.is_null() && max_len > 0) {
        return -1;
    }
    let dst = if max_len == 0 {
        &mut [][..]
    } else {
        std::slice::from_raw_parts_mut(out_buf, max_len)
    };
    match catch_unwind(AssertUnwindSafe(|| (&mut *spool).inner.read_record(pos, dst))) {
        Ok(Ok(n)) => n as i32,
        _ => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_spool_size(spool: *const MpvCacheSpool) -> u64 {
    if spool.is_null() {
        return 0;
    }
    (&*spool).inner.size()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_cache_spool_destroy(spool: *mut MpvCacheSpool) {
    if !spool.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(spool))));
    }
}
