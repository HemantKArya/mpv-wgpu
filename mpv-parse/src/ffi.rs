use std::ffi::{c_void, CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::cookies::parse_cookies_to_lavf;
use crate::ebml;
use crate::edl::{parse_edl_records, EdlRecord};
use crate::json::{parse_json_lenient, JsonVal};
use crate::playlist::DynamicLineBuf;
use crate::regex_filter::MpvRegexSet;

fn to_owned_c_buf(bytes: &[u8], out_len: *mut usize) -> *mut c_char {
    let clean: Vec<u8> = bytes.iter().copied().filter(|&b| b != 0).collect();
    let len = clean.len();
    match CString::new(clean) {
        Ok(cs) => {
            if !out_len.is_null() {
                unsafe { *out_len = len };
            }
            cs.into_raw()
        }
        Err(_) => std::ptr::null_mut(),
    }
}

#[repr(C)]
pub struct MpvJsonVisitor {
    pub on_null: unsafe extern "C" fn(*mut c_void),
    pub on_bool: unsafe extern "C" fn(*mut c_void, bool),
    pub on_int: unsafe extern "C" fn(*mut c_void, i64),
    pub on_double: unsafe extern "C" fn(*mut c_void, f64),
    pub on_string: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char, usize),
    pub on_array: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
    pub array_item_ptr: unsafe extern "C" fn(*mut c_void, usize) -> *mut c_void,
    pub on_object: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
    pub object_entry_val_ptr:
        unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *const c_char, usize) -> *mut c_void,
}

unsafe fn emit_json_val(
    v: &JsonVal,
    user_ctx: *mut c_void,
    dst: *mut c_void,
    vis: &MpvJsonVisitor,
) {
    match v {
        JsonVal::Null => (vis.on_null)(dst),
        JsonVal::Bool(b) => (vis.on_bool)(dst, *b),
        JsonVal::Int(i) => (vis.on_int)(dst, *i),
        JsonVal::Float(f) => (vis.on_double)(dst, *f),
        JsonVal::Str(s) => (vis.on_string)(user_ctx, dst, s.as_ptr() as *const c_char, s.len()),
        JsonVal::Array(arr) => {
            let items = (vis.on_array)(user_ctx, dst, arr.len());
            if !items.is_null() {
                for (i, item) in arr.iter().enumerate() {
                    let sub_dst = (vis.array_item_ptr)(items, i);
                    emit_json_val(item, user_ctx, sub_dst, vis);
                }
            }
        }
        JsonVal::Object(entries) => {
            let kvs = (vis.on_object)(user_ctx, dst, entries.len());
            if !kvs.is_null() {
                for (i, (k, val)) in entries.iter().enumerate() {
                    let sub_dst = (vis.object_entry_val_ptr)(
                        user_ctx,
                        kvs,
                        i,
                        k.as_ptr() as *const c_char,
                        k.len(),
                    );
                    emit_json_val(val, user_ctx, sub_dst, vis);
                }
            }
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_free_str(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_json_node(
    src: *const c_char,
    src_len: usize,
    max_depth: i32,
    user_ctx: *mut c_void,
    root_dst: *mut c_void,
    visitor: *const MpvJsonVisitor,
    out_consumed: *mut usize,
) -> bool {
    if src.is_null() || root_dst.is_null() || visitor.is_null() {
        return false;
    }
    let slice = std::slice::from_raw_parts(src as *const u8, src_len);
    match catch_unwind(AssertUnwindSafe(|| {
        let (val, consumed) = parse_json_lenient(slice, max_depth)?;
        emit_json_val(&val, user_ctx, root_dst, &*visitor);
        Ok::<usize, ()>(consumed)
    })) {
        Ok(Ok(consumed)) => {
            if !out_consumed.is_null() {
                *out_consumed = consumed;
            }
            true
        }
        _ => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_json_escape(
    s: *const u8,
    len: usize,
    out_len: *mut usize,
) -> *mut c_char {
    if s.is_null() && len > 0 {
        return std::ptr::null_mut();
    }
    let bytes = if len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(s, len)
    };
    let res = catch_unwind(AssertUnwindSafe(|| {
        let txt = String::from_utf8_lossy(bytes);
        serde_json::to_string(txt.as_ref()).ok()
    }));
    match res {
        Ok(Some(json_str)) => to_owned_c_buf(json_str.as_bytes(), out_len),
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_cookies_to_lavf(
    data: *const u8,
    len: usize,
    out_len: *mut usize,
) -> *mut c_char {
    let bytes = if data.is_null() || len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len)
    };
    match catch_unwind(AssertUnwindSafe(|| parse_cookies_to_lavf(bytes))) {
        Ok(s) => to_owned_c_buf(s.as_bytes(), out_len),
        Err(_) => std::ptr::null_mut(),
    }
}

pub struct MpvLineBuf {
    inner: DynamicLineBuf,
}

#[no_mangle]
pub extern "C" fn mpv_parse_linebuf_create() -> *mut MpvLineBuf {
    Box::into_raw(Box::new(MpvLineBuf {
        inner: DynamicLineBuf::new(),
    }))
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_linebuf_clear(lb: *mut MpvLineBuf) {
    if !lb.is_null() {
        (&mut *lb).inner.clear();
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_linebuf_push_bytes(
    lb: *mut MpvLineBuf,
    data: *const u8,
    len: usize,
) -> bool {
    if lb.is_null() || (data.is_null() && len > 0) {
        return false;
    }
    let slice = if len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len)
    };
    (&mut *lb).inner.push_bytes(slice).is_ok()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_linebuf_push_utf16(
    lb: *mut MpvLineBuf,
    unit: u16,
    pending_hi: *mut u16,
) -> i32 {
    if lb.is_null() || pending_hi.is_null() {
        return -1;
    }
    let mut hi = if *pending_hi != 0 {
        Some(*pending_hi)
    } else {
        None
    };
    let res = (&mut *lb).inner.push_utf16_unit(unit, &mut hi);
    *pending_hi = hi.unwrap_or(0);
    match res {
        Ok(true) => 1,
        Ok(false) => 0,
        Err(()) => -1,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_linebuf_finalize(
    lb: *mut MpvLineBuf,
    out_len: *mut usize,
) -> *const c_char {
    if lb.is_null() {
        return std::ptr::null();
    }
    let (slice, len) = (&mut *lb).inner.finalize_line();
    if !out_len.is_null() {
        *out_len = len;
    }
    slice.as_ptr() as *const c_char
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_linebuf_destroy(lb: *mut MpvLineBuf) {
    if !lb.is_null() {
        drop(Box::from_raw(lb));
    }
}

pub struct MpvEdlDoc {
    records: Vec<EdlRecord>,
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_create(data: *const u8, len: usize) -> *mut MpvEdlDoc {
    let bytes = if data.is_null() || len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len)
    };
    match catch_unwind(AssertUnwindSafe(|| parse_edl_records(bytes))) {
        Ok(Ok(records)) => Box::into_raw(Box::new(MpvEdlDoc { records })),
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_record_count(doc: *const MpvEdlDoc) -> usize {
    if doc.is_null() {
        return 0;
    }
    (&*doc).records.len()
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_record_is_header(
    doc: *const MpvEdlDoc,
    rec_idx: usize,
) -> bool {
    if doc.is_null() {
        return false;
    }
    (&*doc)
        .records
        .get(rec_idx)
        .map(|r| r.is_header)
        .unwrap_or(false)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_record_param_count(
    doc: *const MpvEdlDoc,
    rec_idx: usize,
) -> usize {
    if doc.is_null() {
        return 0;
    }
    (&*doc)
        .records
        .get(rec_idx)
        .map(|r| r.params.len())
        .unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_param_name(
    doc: *const MpvEdlDoc,
    rec_idx: usize,
    p_idx: usize,
    out_len: *mut usize,
) -> *const c_char {
    if doc.is_null() {
        return std::ptr::null();
    }
    let Some(p) = (&*doc).records.get(rec_idx).and_then(|r| r.params.get(p_idx)) else {
        return std::ptr::null();
    };
    if !out_len.is_null() {
        *out_len = p.0.len();
    }
    p.0.as_ptr() as *const c_char
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_param_val(
    doc: *const MpvEdlDoc,
    rec_idx: usize,
    p_idx: usize,
    out_len: *mut usize,
) -> *const c_char {
    if doc.is_null() {
        return std::ptr::null();
    }
    let Some(p) = (&*doc).records.get(rec_idx).and_then(|r| r.params.get(p_idx)) else {
        return std::ptr::null();
    };
    if !out_len.is_null() {
        *out_len = p.1.len();
    }
    p.1.as_ptr() as *const c_char
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_edl_destroy(doc: *mut MpvEdlDoc) {
    if !doc.is_null() {
        drop(Box::from_raw(doc));
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_ebml_id(
    data: *const u8,
    len: usize,
    out_id: *mut u32,
    out_len: *mut i32,
) -> bool {
    if data.is_null() || len == 0 {
        return false;
    }
    let slice = std::slice::from_raw_parts(data, len);
    match ebml::parse_id(slice) {
        Some((id, l)) => {
            if !out_id.is_null() {
                *out_id = id;
            }
            if !out_len.is_null() {
                *out_len = l as i32;
            }
            true
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_ebml_length(
    data: *const u8,
    len: usize,
    out_val: *mut u64,
    out_len: *mut i32,
) -> bool {
    if data.is_null() || len == 0 {
        return false;
    }
    let slice = std::slice::from_raw_parts(data, len);
    match ebml::parse_vint_length(slice) {
        Some((val, l)) => {
            if !out_val.is_null() {
                *out_val = val;
            }
            if !out_len.is_null() {
                *out_len = l as i32;
            }
            true
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_ebml_signed_length(
    data: *const u8,
    len: usize,
    out_val: *mut i64,
    out_len: *mut i32,
) -> bool {
    if data.is_null() || len == 0 {
        return false;
    }
    let slice = std::slice::from_raw_parts(data, len);
    match ebml::parse_signed_length(slice) {
        Some((val, l)) => {
            if !out_val.is_null() {
                *out_val = val;
            }
            if !out_len.is_null() {
                *out_len = l as i32;
            }
            true
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_ebml_uint(
    data: *const u8,
    len: usize,
    out_val: *mut u64,
) -> bool {
    if data.is_null() && len > 0 {
        return false;
    }
    let slice = if len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len)
    };
    match ebml::parse_uint(slice) {
        Some(v) => {
            if !out_val.is_null() {
                *out_val = v;
            }
            true
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_ebml_sint(
    data: *const u8,
    len: usize,
    out_val: *mut i64,
) -> bool {
    if data.is_null() && len > 0 {
        return false;
    }
    let slice = if len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, len)
    };
    match ebml::parse_sint(slice) {
        Some(v) => {
            if !out_val.is_null() {
                *out_val = v;
            }
            true
        }
        None => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_ebml_find_cluster(data: *const u8, len: usize) -> isize {
    if data.is_null() || len < 4 {
        return -1;
    }
    let slice = std::slice::from_raw_parts(data, len);
    ebml::find_cluster_id(slice).map(|i| i as isize).unwrap_or(-1)
}

pub struct MpvRegexSetImpl {
    inner: MpvRegexSet,
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_regex_create(
    patterns: *const *const c_char,
    count: usize,
) -> *mut MpvRegexSetImpl {
    if patterns.is_null() || count == 0 {
        return std::ptr::null_mut();
    }
    match catch_unwind(AssertUnwindSafe(|| {
        let ptrs = std::slice::from_raw_parts(patterns, count);
        let mut list = Vec::with_capacity(count);
        for &p in ptrs {
            if p.is_null() {
                continue;
            }
            list.push(CStr::from_ptr(p).to_string_lossy().into_owned());
        }
        if list.is_empty() {
            return Err("empty patterns".to_string());
        }
        let inner = MpvRegexSet::compile(&list)?;
        Ok::<_, String>(Box::into_raw(Box::new(MpvRegexSetImpl { inner })))
    })) {
        Ok(Ok(ptr)) => ptr,
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_regex_first_match(
    set: *const MpvRegexSetImpl,
    text: *const c_char,
    len: usize,
) -> i32 {
    if set.is_null() || text.is_null() {
        return -1;
    }
    let slice = std::slice::from_raw_parts(text as *const u8, len);
    let txt = String::from_utf8_lossy(slice);
    (&*set)
        .inner
        .first_match(txt.as_ref())
        .map(|i| i as i32)
        .unwrap_or(-1)
}

#[no_mangle]
pub unsafe extern "C" fn mpv_parse_regex_destroy(set: *mut MpvRegexSetImpl) {
    if !set.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(set))));
    }
}
