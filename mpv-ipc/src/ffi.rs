use std::ffi::{c_void, CStr};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};

use crate::server::{IpcCallbacks, IpcServer};

#[repr(C)]
pub struct MpvIpcCallbacks {
    pub user_data: *mut c_void,
    pub on_connect: Option<
        unsafe extern "C" fn(*mut c_void, *const c_void, *const c_char, *mut c_void) -> *mut c_void,
    >,
    pub on_line: Option<unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> *mut c_char>,
    pub poll_event: Option<unsafe extern "C" fn(*mut c_void, *mut bool) -> *mut c_char>,
    pub on_disconnect: Option<unsafe extern "C" fn(*mut c_void, bool)>,
    pub free_str: Option<unsafe extern "C" fn(*mut c_char)>,
}

pub struct MpvIpcServer {
    inner: IpcServer,
}

#[no_mangle]
pub unsafe extern "C" fn mpv_ipc_server_create(
    listen_path: *const c_char,
    cbs: *const MpvIpcCallbacks,
) -> *mut MpvIpcServer {
    if cbs.is_null() {
        return std::ptr::null_mut();
    }
    let c = &*cbs;
    let (Some(on_connect), Some(on_line), Some(poll_event), Some(on_disconnect), Some(free_str)) = (
        c.on_connect,
        c.on_line,
        c.poll_event,
        c.on_disconnect,
        c.free_str,
    ) else {
        return std::ptr::null_mut();
    };

    let rust_cbs = IpcCallbacks {
        user_data: c.user_data as usize,
        on_connect,
        on_line,
        poll_event,
        on_disconnect,
        free_str,
    };

    match catch_unwind(AssertUnwindSafe(|| {
        let path_opt = if listen_path.is_null() {
            None
        } else {
            Some(CStr::from_ptr(listen_path).to_string_lossy().into_owned())
        };
        let srv = IpcServer::create(path_opt.as_deref(), rust_cbs).ok()?;
        Some(Box::into_raw(Box::new(MpvIpcServer { inner: srv })))
    })) {
        Ok(Some(ptr)) => ptr,
        _ => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_ipc_server_attach_fd(
    srv: *mut MpvIpcServer,
    fd: i32,
    client_name: *const c_char,
    attach_ctx: *mut c_void,
) -> bool {
    if srv.is_null() || fd < 0 {
        return false;
    }
    let name = if client_name.is_null() {
        "ipc".to_string()
    } else {
        CStr::from_ptr(client_name).to_string_lossy().into_owned()
    };
    match catch_unwind(AssertUnwindSafe(|| {
        (&*srv)
            .inner
            .attach_fd(fd, &name, attach_ctx as usize)
            .is_ok()
    })) {
        Ok(ok) => ok,
        Err(_) => false,
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_ipc_notify_client(waker: *const c_void) {
    if let Some(waker) = waker.cast::<tokio::sync::Notify>().as_ref() {
        waker.notify_one();
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_ipc_server_stop(srv: *mut MpvIpcServer) {
    if let Some(srv) = srv.as_ref() {
        srv.inner.stop();
    }
}

#[no_mangle]
pub unsafe extern "C" fn mpv_ipc_server_destroy(srv: *mut MpvIpcServer) {
    if !srv.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(Box::from_raw(srv))));
    }
}
