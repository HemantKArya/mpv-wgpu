use std::ffi::c_void;
use std::os::raw::c_char;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(unix)]
use std::sync::atomic::Ordering;
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(unix)]
use tokio::sync::mpsc;
use tokio::sync::watch;
#[cfg(unix)]
use tokio::sync::Notify;
use tokio_util::task::TaskTracker;

#[cfg(unix)]
const MAX_LINE_BYTES: usize = 1024 * 1024;
#[cfg(unix)]
const OUTBOUND_QUEUE_CAP: usize = 256;

#[derive(Copy, Clone)]
pub struct IpcCallbacks {
    pub user_data: usize,
    pub on_connect:
        unsafe extern "C" fn(*mut c_void, *const c_void, *const c_char, *mut c_void) -> *mut c_void,
    pub on_line: unsafe extern "C" fn(*mut c_void, *const c_char, usize) -> *mut c_char,
    pub poll_event: unsafe extern "C" fn(*mut c_void, *mut bool) -> *mut c_char,
    pub on_disconnect: unsafe extern "C" fn(*mut c_void, bool),
    pub free_str: unsafe extern "C" fn(*mut c_char),
}

unsafe impl Send for IpcCallbacks {}
unsafe impl Sync for IpcCallbacks {}

#[cfg_attr(not(unix), allow(dead_code))]
struct SharedState {
    cbs: IpcCallbacks,
    next_client_id: AtomicU64,
    tasks: TaskTracker,
    cleanup_socket: Mutex<Option<PathBuf>>,
    rt: Mutex<Option<tokio::runtime::Runtime>>,
}

pub struct IpcServer {
    shared: Arc<SharedState>,
    shutdown_tx: watch::Sender<bool>,
}

impl IpcServer {
    pub fn create(listen_path: Option<&str>, cbs: IpcCallbacks) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mpv-ipc-tokio")
            .enable_all()
            .build()
            .map_err(|e| format!("Failed creating Tokio IPC runtime: {e}"))?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let shared = Arc::new(SharedState {
            cbs,
            next_client_id: AtomicU64::new(1),
            tasks: TaskTracker::new(),
            cleanup_socket: Mutex::new(None),
            rt: Mutex::new(Some(rt)),
        });

        #[cfg(unix)]
        if let Some(raw_path) = listen_path {
            if !raw_path.is_empty() {
                let listener = bind_unix_listener(raw_path, &shared)?;
                let shared_acc = shared.clone();
                let mut rx = shutdown_rx.clone();
                let guard = shared.rt.lock().unwrap();
                let handle = guard.as_ref().unwrap().handle().clone();
                drop(guard);

                shared.tasks.spawn_on(async move {
                    loop {
                        tokio::select! {
                            _ = rx.changed() => {
                                if *rx.borrow() {
                                    break;
                                }
                            }
                            accept_res = listener.accept() => {
                                match accept_res {
                                    Ok((stream, _addr)) => {
                                        let id = shared_acc.next_client_id.fetch_add(1, Ordering::Relaxed);
                                        let name = format!("ipc-{id}");
                                        spawn_client_task(shared_acc.clone(), stream, id, name, 0, rx.clone());
                                    }
                                    Err(e) => {
                                        log::warn!("IPC accept error: {e}");
                                        tokio::time::sleep(Duration::from_millis(50)).await;
                                    }
                                }
                            }
                        }
                    }
                }, &handle);
            }
        }

        #[cfg(not(unix))]
        {
            let _ = shutdown_rx;
            if let Some(raw_path) = listen_path {
                if !raw_path.is_empty() {
                    return Err(
                        "Unix domain IPC server is only supported on Unix platforms".to_string()
                    );
                }
            }
        }

        Ok(Self {
            shared,
            shutdown_tx,
        })
    }

    pub fn attach_fd(&self, fd: i32, client_name: &str, attach_ctx: usize) -> Result<(), String> {
        #[cfg(unix)]
        {
            use std::os::unix::io::FromRawFd;
            let std_stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
            std_stream
                .set_nonblocking(true)
                .map_err(|e| format!("set_nonblocking on fd {fd} failed: {e}"))?;
            let guard = self.shared.rt.lock().unwrap();
            let Some(rt) = guard.as_ref() else {
                return Err("IPC runtime already shut down".to_string());
            };
            let _enter = rt.enter();
            let tokio_stream = UnixStream::from_std(std_stream)
                .map_err(|e| format!("UnixStream::from_std failed: {e}"))?;
            let id = self.shared.next_client_id.fetch_add(1, Ordering::Relaxed);
            spawn_client_task(
                self.shared.clone(),
                tokio_stream,
                id,
                client_name.to_string(),
                attach_ctx,
                self.shutdown_tx.subscribe(),
            );
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (fd, client_name, attach_ctx);
            Err("attach_fd is only supported on Unix".to_string())
        }
    }

    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(path) = self.shared.cleanup_socket.lock().unwrap().take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.stop();
        let rt = self.shared.rt.lock().unwrap().take();
        if let Some(rt) = rt {
            self.shared.tasks.close();
            rt.block_on(self.shared.tasks.wait());
        }
    }
}

#[cfg(unix)]
fn bind_unix_listener(
    path: &str,
    shared: &Arc<SharedState>,
) -> Result<tokio::net::UnixListener, String> {
    #[cfg(target_os = "linux")]
    if let Some(abs_name) = path.strip_prefix('@') {
        use std::os::linux::net::SocketAddrExt;
        let addr = std::os::unix::net::SocketAddr::from_abstract_name(abs_name.as_bytes())
            .map_err(|e| format!("Invalid abstract socket name '{path}': {e}"))?;
        let std_l = std::os::unix::net::UnixListener::bind_addr(&addr)
            .map_err(|e| format!("Failed binding abstract socket '{path}': {e}"))?;
        std_l
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;
        let guard = shared.rt.lock().unwrap();
        let _enter = guard.as_ref().unwrap().enter();
        return tokio::net::UnixListener::from_std(std_l)
            .map_err(|e| format!("UnixListener::from_std failed: {e}"));
    }

    let p = PathBuf::from(path);
    let _ = std::fs::remove_file(&p);

    use std::os::unix::fs::PermissionsExt;
    let std_l = std::os::unix::net::UnixListener::bind(&p)
        .map_err(|e| format!("Failed binding IPC socket '{path}': {e}"))?;
    let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    std_l
        .set_nonblocking(true)
        .map_err(|e| format!("set_nonblocking failed: {e}"))?;
    let guard = shared.rt.lock().unwrap();
    let _enter = guard.as_ref().unwrap().enter();
    let listener = tokio::net::UnixListener::from_std(std_l)
        .map_err(|e| format!("UnixListener::from_std failed: {e}"))?;

    *shared.cleanup_socket.lock().unwrap() = Some(p);
    Ok(listener)
}

#[cfg(unix)]
unsafe fn take_cstr(
    ptr: *mut c_char,
    free_fn: unsafe extern "C" fn(*mut c_char),
) -> Option<Vec<u8>> {
    if ptr.is_null() {
        return None;
    }
    let bytes = CStr::from_ptr(ptr).to_bytes().to_vec();
    free_fn(ptr);
    Some(bytes)
}

#[cfg(unix)]
fn spawn_client_task(
    shared: Arc<SharedState>,
    stream: UnixStream,
    client_id: u64,
    client_name: String,
    attach_ctx: usize,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let notify = Arc::new(Notify::new());
    shared.clone().tasks.spawn(async move {
        let c_name = CString::new(client_name.as_str()).unwrap_or_else(|_| CString::new("ipc").unwrap());
        let shared_c = shared.clone();
        let connect_notify = notify.clone();
        let client_ctx_res = tokio::task::spawn_blocking(move || unsafe {
            (shared_c.cbs.on_connect)(
                shared_c.cbs.user_data as *mut c_void,
                Arc::as_ptr(&connect_notify).cast(),
                c_name.as_ptr(),
                attach_ctx as *mut c_void,
            ) as usize
        })
        .await;

        let Ok(client_ctx_addr) = client_ctx_res else {
            return;
        };
        if client_ctx_addr == 0 {
            return;
        }

        let (read_half, mut write_half) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(OUTBOUND_QUEUE_CAP);

        let mut writer_handle = tokio::spawn(async move {
            while let Some(msg) = out_rx.recv().await {
                if write_half.write_all(&msg).await.is_err() {
                    break;
                }
            }
        });

        let mut reader = BufReader::new(read_half);
        let mut line_buf = Vec::with_capacity(512);
        let mut server_shutting_down = false;

        // Notify once on start so any initial queued events flush cleanly
        notify.notify_one();

        loop {
            if *shutdown_rx.borrow() {
                server_shutting_down = true;
                break;
            }

            let remaining = MAX_LINE_BYTES + 1 - line_buf.len();
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        server_shutting_down = true;
                        break;
                    }
                }
                _ = notify.notified() => {
                    let sc = shared.clone();
                    let ev_res = tokio::task::spawn_blocking(move || {
                        let mut msgs = Vec::new();
                        let mut hit_shutdown = false;
                        for _ in 0..OUTBOUND_QUEUE_CAP {
                            let mut stop = false;
                            let ptr = unsafe {
                                (sc.cbs.poll_event)(client_ctx_addr as *mut c_void, &mut stop)
                            };
                            if stop {
                                hit_shutdown = true;
                                break;
                            }
                            if ptr.is_null() {
                                break;
                            }
                            if let Some(b) = unsafe { take_cstr(ptr, sc.cbs.free_str) } {
                                if !b.is_empty() {
                                    msgs.push(b);
                                }
                            }
                        }
                        (msgs, hit_shutdown)
                    }).await;

                    match ev_res {
                        Ok((msgs, hit_shutdown)) => {
                            let mut queue_full = false;
                            let batch_full = msgs.len() == OUTBOUND_QUEUE_CAP;
                            for m in msgs {
                                if out_tx.try_send(m).is_err() {
                                    queue_full = true;
                                    break;
                                }
                            }
                            if hit_shutdown || queue_full {
                                break;
                            }
                            if batch_full {
                                notify.notify_one();
                            }
                        }
                        Err(_) => break,
                    }
                }
                read_res = tokio::io::AsyncReadExt::take(&mut reader, remaining as u64)
                    .read_until(b'\n', &mut line_buf) => {
                    match read_res {
                        Ok(0) => break, // EOF
                        Ok(_) => {
                            if line_buf.len() > MAX_LINE_BYTES {
                                log::warn!("IPC client {client_id} exceeded max line limit ({MAX_LINE_BYTES} bytes)");
                                break;
                            }
                            if line_buf.last() == Some(&b'\n') {
                                let line = std::mem::take(&mut line_buf);
                                let sc = shared.clone();
                                let reply_res = tokio::task::spawn_blocking(move || unsafe {
                                    let ptr = (sc.cbs.on_line)(
                                        client_ctx_addr as *mut c_void,
                                        line.as_ptr() as *const c_char,
                                        line.len(),
                                    );
                                    take_cstr(ptr, sc.cbs.free_str)
                                }).await;
                                match reply_res {
                                    Ok(Some(rep)) if !rep.is_empty() => {
                                        if out_tx.try_send(rep).is_err() {
                                            break;
                                        }
                                    }
                                    Ok(_) => {}
                                    Err(_) => break,
                                }
                            } else if n > 0 {
                                // Partial EOF line without '\n' — ignore cleanly on next read(0)
                            }
                        }
                        Err(_) => break,
                    }
                }
            }
        }

        drop(out_tx);
        if tokio::time::timeout(Duration::from_millis(100), &mut writer_handle).await.is_err() {
            writer_handle.abort();
            let _ = writer_handle.await;
        }
        let sc = shared.clone();
        let _ = tokio::task::spawn_blocking(move || unsafe {
            (sc.cbs.on_disconnect)(client_ctx_addr as *mut c_void, server_shutting_down);
        })
        .await;
    });
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader as StdBufReader, Write as StdWrite};
    use std::sync::atomic::AtomicUsize;

    extern "C" fn test_connect(
        ud: *mut c_void,
        _notify: *const c_void,
        _name: *const c_char,
        ctx: *mut c_void,
    ) -> *mut c_void {
        if ctx.is_null() {
            ud
        } else {
            ctx
        }
    }

    unsafe extern "C" fn test_line(
        cctx: *mut c_void,
        line: *const c_char,
        len: usize,
    ) -> *mut c_char {
        let cnt = &*(cctx as *const AtomicUsize);
        cnt.fetch_add(1, Ordering::Relaxed);
        let s = std::slice::from_raw_parts(line as *const u8, len);
        let reply = format!(
            r#"{{"echo":{:?},"error":"success"}}"#,
            String::from_utf8_lossy(s).trim()
        ) + "\n";
        CString::new(reply).unwrap().into_raw()
    }

    extern "C" fn test_poll(_cctx: *mut c_void, _stop: *mut bool) -> *mut c_char {
        std::ptr::null_mut()
    }

    extern "C" fn test_disc(_cctx: *mut c_void, _shut: bool) {}

    unsafe extern "C" fn test_free(s: *mut c_char) {
        if !s.is_null() {
            drop(CString::from_raw(s));
        }
    }

    #[test]
    fn concurrent_10_clients_echo_and_shutdown() {
        let sock_path =
            std::env::temp_dir().join(format!("mpv_ipc_unit_{}.sock", std::process::id()));
        let count = Box::new(AtomicUsize::new(0));
        let count_ptr = Box::into_raw(count);

        let cbs = IpcCallbacks {
            user_data: count_ptr as usize,
            on_connect: test_connect,
            on_line: test_line,
            poll_event: test_poll,
            on_disconnect: test_disc,
            free_str: test_free,
        };

        let srv = IpcServer::create(sock_path.to_str(), cbs).unwrap();
        let mut threads = Vec::new();
        for i in 0..10 {
            let p = sock_path.clone();
            threads.push(std::thread::spawn(move || {
                let mut stream = loop {
                    if let Ok(s) = std::os::unix::net::UnixStream::connect(&p) {
                        break s;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                };
                let cmd = format!("{{\"command\":[\"get_version\"],\"request_id\":{i}}}\n");
                stream.write_all(cmd.as_bytes()).unwrap();
                let mut br = StdBufReader::new(stream);
                let mut resp = String::new();
                br.read_line(&mut resp).unwrap();
                assert!(
                    resp.contains("\"error\":\"success\""),
                    "client {i} got: {resp}"
                );
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        drop(srv);
        assert!(!sock_path.exists());
        assert_eq!(unsafe { (*count_ptr).load(Ordering::Relaxed) }, 10);

        // Now test attach_fd with socketpair + real command roundtrip
        let srv2 = IpcServer::create(None, cbs).unwrap();
        let (mut cli_end, srv_end) = std::os::unix::net::UnixStream::pair().unwrap();
        use std::os::unix::io::IntoRawFd;
        srv2.attach_fd(srv_end.into_raw_fd(), "pair-0", count_ptr as usize)
            .unwrap();
        cli_end
            .write_all(b"{\"command\":[\"get_version\"]}\n")
            .unwrap();
        let mut br = StdBufReader::new(cli_end);
        let mut line = String::new();
        br.read_line(&mut line).unwrap();
        assert!(line.contains("\"error\":\"success\""), "got: {line}");
        drop(br);
        drop(srv2);
        assert_eq!(unsafe { (*count_ptr).load(Ordering::Relaxed) }, 11);
        unsafe { drop(Box::from_raw(count_ptr)) };
    }
}
