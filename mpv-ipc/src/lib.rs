use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
#[cfg(not(unix))]
use tokio::net::TcpListener;
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::{mpsc, watch};
use tracing::{debug, warn};

const MAX_IPC_LINE_BYTES: usize = 256 * 1024;
const MAX_CONSECUTIVE_DROPS: u64 = 64;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("client {0} not found")]
    UnknownClient(u64),
    #[error("client {0} outbound queue full (backpressure)")]
    BackpressureFull(u64),
}

struct ClientHandle {
    tx: mpsc::Sender<String>,
    dropped_events: AtomicU64,
}

pub type CommandHandler = Arc<dyn Fn(u64, String) + Send + Sync>;

/// Multi-client async JSON IPC server (Unix domain sockets on Unix, loopback TCP on Windows)
/// with strict per-client bounded queues so slow/stalled clients never block mpv's event loop.
pub struct AsyncIpcServer {
    #[cfg(unix)]
    socket_path: PathBuf,
    bound_addr: String,
    clients: Arc<RwLock<HashMap<u64, Arc<ClientHandle>>>>,
    shutdown_tx: watch::Sender<bool>,
}

impl AsyncIpcServer {
    pub fn start(
        rt: &tokio::runtime::Handle,
        socket_path: impl AsRef<Path>,
        per_client_queue: usize,
        on_command: CommandHandler,
    ) -> Result<Self, IpcError> {
        let path = socket_path.as_ref().to_path_buf();

        #[cfg(unix)]
        let (listener, bound_addr) = {
            if path.exists() {
                let _ = std::fs::remove_file(&path);
            }
            let _guard = rt.enter();
            let l = UnixListener::bind(&path)?;
            (l, path.to_string_lossy().into_owned())
        };

        #[cfg(not(unix))]
        let (listener, bound_addr) = {
            let bind_str = path.to_string_lossy();
            let std_listener = if bind_str.parse::<std::net::SocketAddr>().is_ok() {
                std::net::TcpListener::bind(bind_str.as_ref())?
            } else {
                std::net::TcpListener::bind("127.0.0.1:0")?
            };
            std_listener.set_nonblocking(true)?;
            let addr_str = std_listener.local_addr()?.to_string();
            let _guard = rt.enter();
            let l = TcpListener::from_std(std_listener)?;
            (l, addr_str)
        };

        let clients: Arc<RwLock<HashMap<u64, Arc<ClientHandle>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let queue_cap = per_client_queue.clamp(16, 4096);
        let next_id = Arc::new(AtomicU64::new(1));

        let clients_accept = Arc::clone(&clients);
        rt.spawn(async move {
            loop {
                tokio::select! {
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        let Ok((stream, _addr)) = accepted else {
                            continue;
                        };
                        let cid = next_id.fetch_add(1, Ordering::Relaxed);
                        let (tx, mut rx) = mpsc::channel::<String>(queue_cap);
                        let handle = Arc::new(ClientHandle {
                            tx,
                            dropped_events: AtomicU64::new(0),
                        });
                        clients_accept.write().insert(cid, handle);
                        debug!(client_id = cid, "IPC client connected");

                        let (read_half, mut write_half) = stream.into_split();
                        let clients_cleanup = Arc::clone(&clients_accept);
                        let cmd_cb = Arc::clone(&on_command);

                        // Writer task
                        let write_task = tokio::spawn(async move {
                            while let Some(mut msg) = rx.recv().await {
                                if !msg.ends_with('\n') {
                                    msg.push('\n');
                                }
                                if write_half.write_all(msg.as_bytes()).await.is_err() {
                                    break;
                                }
                            }
                        });

                        // Reader task with bounded line length
                        tokio::spawn(async move {
                            let mut reader = BufReader::new(read_half);
                            let mut line = String::new();
                            loop {
                                line.clear();
                                match reader.read_line(&mut line).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) if n > MAX_IPC_LINE_BYTES => {
                                        warn!(client_id = cid, bytes = n, "IPC line exceeded limit; disconnecting");
                                        break;
                                    }
                                    Ok(_) => {
                                        let trimmed = line.trim();
                                        if !trimmed.is_empty() {
                                            cmd_cb(cid, trimmed.to_string());
                                        }
                                    }
                                }
                            }
                            write_task.abort();
                            clients_cleanup.write().remove(&cid);
                            debug!(client_id = cid, "IPC client disconnected");
                        });
                    }
                }
            }
        });

        Ok(Self {
            #[cfg(unix)]
            socket_path: path,
            bound_addr,
            clients,
            shutdown_tx,
        })
    }

    /// Returns the socket path on Unix or the bound loopback TCP `host:port` on Windows.
    pub fn bound_addr(&self) -> &str {
        &self.bound_addr
    }

    pub fn send_to_client(&self, client_id: u64, json: String) -> Result<(), IpcError> {
        let handle = self
            .clients
            .read()
            .get(&client_id)
            .cloned()
            .ok_or(IpcError::UnknownClient(client_id))?;
        handle
            .tx
            .try_send(json)
            .map_err(|_| IpcError::BackpressureFull(client_id))
    }

    /// Broadcast an event non-blockingly to all connected clients.
    /// Slow clients drop events and are evicted once `MAX_CONSECUTIVE_DROPS` is exceeded.
    pub fn broadcast_event(&self, json: &str) {
        let mut stale = Vec::new();
        {
            let guard = self.clients.read();
            for (&cid, handle) in guard.iter() {
                match handle.tx.try_send(json.to_string()) {
                    Ok(()) => {
                        handle.dropped_events.store(0, Ordering::Relaxed);
                    }
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        let drops = handle.dropped_events.fetch_add(1, Ordering::Relaxed) + 1;
                        if drops >= MAX_CONSECUTIVE_DROPS {
                            warn!(client_id = cid, drops, "evicting stalled IPC client");
                            stale.push(cid);
                        }
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        stale.push(cid);
                    }
                }
            }
        }
        if !stale.is_empty() {
            let mut guard = self.clients.write();
            for cid in stale {
                guard.remove(&cid);
            }
        }
    }

    pub fn client_count(&self) -> usize {
        self.clients.read().len()
    }
}

impl Drop for AsyncIpcServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    #[cfg(not(unix))]
    use tokio::net::TcpStream;
    #[cfg(unix)]
    use tokio::net::UnixStream;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn ipc_server_roundtrip_and_broadcast() {
        let sock_path = std::env::temp_dir().join("mpvx_unit_ipc.sock");
        let (tx, rx) = oneshot::channel::<(u64, String)>();
        let tx = Arc::new(parking_lot::Mutex::new(Some(tx)));

        let srv = AsyncIpcServer::start(
            &tokio::runtime::Handle::current(),
            &sock_path,
            32,
            Arc::new(move |cid, cmd| {
                if let Some(sender) = tx.lock().take() {
                    let _ = sender.send((cid, cmd));
                }
            }),
        )
        .unwrap();

        #[cfg(unix)]
        let (r, mut w) = UnixStream::connect(&sock_path).await.unwrap().into_split();
        #[cfg(not(unix))]
        let (r, mut w) = TcpStream::connect(srv.bound_addr())
            .await
            .unwrap()
            .into_split();

        w.write_all(b"{\"command\":[\"get_property\",\"pause\"]}\n")
            .await
            .unwrap();

        let (cid, received) = rx.await.unwrap();
        assert!(received.contains("get_property"));
        assert_eq!(srv.client_count(), 1);

        srv.send_to_client(cid, r#"{"error":"success"}"#.to_string())
            .unwrap();
        srv.broadcast_event(r#"{"event":"file-loaded"}"#);

        let mut reader = BufReader::new(r);
        let mut line1 = String::new();
        let mut line2 = String::new();
        reader.read_line(&mut line1).await.unwrap();
        reader.read_line(&mut line2).await.unwrap();
        assert!(line1.contains("success"));
        assert!(line2.contains("file-loaded"));
    }
}
