use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE, REFERER, USER_AGENT};
use reqwest::Client;
use tokio::runtime::{Builder, Runtime};

use crate::cache::DiskCacheMode;

pub type UrlRefresher = Arc<dyn Fn(&str, u16) -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct NetClientConfig {
    pub user_agent: String,
    pub referer: Option<String>,
    pub custom_headers: Option<String>,
    pub http_proxy: Option<String>,
    pub no_proxy: Option<String>,
    pub proxy_http1_only: bool,
    pub timeout_secs: f64,
    pub stall_timeout_secs: f64,
    pub tls_verify: bool,
    pub concurrency: usize,
    pub chunk_size: usize,
    pub max_cache_bytes: usize,
    pub prefetch_tail: bool,
    pub disk_cache_mode: DiskCacheMode,
    pub disk_cache_dir: Option<String>,
    pub max_disk_cache_bytes: u64,
    pub cookie_header: Option<String>,
    pub enable_http3: bool,
    pub url_refresher: Option<UrlRefresher>,
}

impl fmt::Debug for NetClientConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NetClientConfig")
            .field("user_agent", &self.user_agent)
            .field("http_proxy", &self.http_proxy)
            .field("no_proxy", &self.no_proxy)
            .field("proxy_http1_only", &self.proxy_http1_only)
            .field("timeout_secs", &self.timeout_secs)
            .field("stall_timeout_secs", &self.stall_timeout_secs)
            .field("tls_verify", &self.tls_verify)
            .field("concurrency", &self.concurrency)
            .field("chunk_size", &self.chunk_size)
            .field("max_cache_bytes", &self.max_cache_bytes)
            .field("disk_cache_mode", &self.disk_cache_mode)
            .field("max_disk_cache_bytes", &self.max_disk_cache_bytes)
            .field("enable_http3", &self.enable_http3)
            .field("has_url_refresher", &self.url_refresher.is_some())
            .finish()
    }
}

impl Default for NetClientConfig {
    fn default() -> Self {
        Self {
            user_agent: "mpvx/0.1 (mpv-net HTTP/2)".to_string(),
            referer: None,
            custom_headers: None,
            http_proxy: None,
            no_proxy: None,
            proxy_http1_only: false,
            timeout_secs: 15.0,
            stall_timeout_secs: 8.0,
            tls_verify: true,
            concurrency: 4,
            chunk_size: 1024 * 1024,
            max_cache_bytes: 24 * 1024 * 1024,
            prefetch_tail: true,
            disk_cache_mode: DiskCacheMode::Auto,
            disk_cache_dir: None,
            max_disk_cache_bytes: 256 * 1024 * 1024,
            cookie_header: None,
            enable_http3: false,
            url_refresher: None,
        }
    }
}

/// Shared multi-threaded Tokio runtime reused across all `MpvNet` streams so
/// DNS/TCP/TLS/HTTP2 connection pools remain warm between seeks and playlist items.
pub fn shared_runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 8))
            .unwrap_or(4);
        Builder::new_multi_thread()
            .worker_threads(threads)
            .thread_name("mpv-net-io")
            .enable_all()
            .build()
            .expect("Failed to initialize mpv-net Tokio runtime")
    })
}

#[derive(Clone, PartialEq, Eq)]
struct ClientKey {
    user_agent: String,
    referer: Option<String>,
    custom_headers: Option<String>,
    http_proxy: Option<String>,
    no_proxy: Option<String>,
    proxy_http1_only: bool,
    connect_timeout_ms: u64,
    stall_timeout_ms: u64,
    tls_verify: bool,
    cookie_header: Option<String>,
    enable_http3: bool,
}

static LAST_ESTIMATED_BPS: AtomicU64 = AtomicU64::new(0);

/// Records a completed transfer sample into the process-wide EWMA bandwidth
/// estimator so new ABR streams can pick an informed starting variant immediately.
pub fn record_global_bandwidth(bytes: usize, elapsed: Duration) {
    if bytes < 16 * 1024 {
        return;
    }
    let secs = elapsed.as_secs_f64().max(0.0005);
    let sample_bps = ((bytes as f64) * 8.0 / secs) as u64;
    let mut prev = LAST_ESTIMATED_BPS.load(Ordering::Relaxed);
    loop {
        let next = if prev == 0 {
            sample_bps
        } else {
            ((prev as f64) * 0.7 + (sample_bps as f64) * 0.3) as u64
        };
        match LAST_ESTIMATED_BPS.compare_exchange_weak(
            prev,
            next,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(actual) => prev = actual,
        }
    }
}

/// Returns the last measured process-wide bandwidth in bits per second, or 0 if unset.
pub fn global_estimated_bps() -> u64 {
    LAST_ESTIMATED_BPS.load(Ordering::Relaxed)
}

/// Returns true if `spec` explicitly disables proxying (`none` or `direct`).
pub fn is_proxy_disabled(spec: &str) -> bool {
    let trimmed = spec.trim();
    trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("direct")
}

/// Returns true if `spec` configures a SOCKS4/SOCKS4a/SOCKS5/SOCKS5h proxy URL.
pub fn is_socks_proxy(spec: &str) -> bool {
    let lower = spec.trim().to_ascii_lowercase();
    lower.starts_with("socks5h://")
        || lower.starts_with("socks5://")
        || lower.starts_with("socks4a://")
        || lower.starts_with("socks4://")
}

fn normalize_proxy_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("http://{trimmed}")
    }
}

fn resolve_env_proxy() -> Option<String> {
    for var in [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() && !is_proxy_disabled(trimmed) {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Returns true when a proxy (explicit or environment) is active for this config.
pub fn has_active_proxy(cfg: &NetClientConfig) -> bool {
    match cfg.http_proxy.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => !is_proxy_disabled(s),
        _ => resolve_env_proxy().is_some(),
    }
}

static CLIENT_POOL: OnceLock<Mutex<Vec<(ClientKey, Client)>>> = OnceLock::new();
const MAX_CACHED_CLIENTS: usize = 16;

pub fn build_http_client(cfg: &NetClientConfig) -> Result<Client, String> {
    let proxied = has_active_proxy(cfg);
    let max_connect = if proxied { 20.0 } else { 10.0 };
    let connect_secs = if cfg.timeout_secs > 0.1 {
        cfg.timeout_secs.min(max_connect)
    } else {
        max_connect
    };
    let stall_secs = if cfg.stall_timeout_secs > 0.1 {
        cfg.stall_timeout_secs
    } else {
        8.0
    };

    // QUIC is a direct UDP transport. Keep proxy and HTTP/1-only requests
    // on the normal HTTP client even when the caller enables HTTP/3.
    let enable_http3 =
        cfg!(feature = "http3") && cfg.enable_http3 && !proxied && !cfg.proxy_http1_only;

    let key = ClientKey {
        user_agent: cfg.user_agent.clone(),
        referer: cfg.referer.clone(),
        custom_headers: cfg.custom_headers.clone(),
        http_proxy: cfg.http_proxy.clone(),
        no_proxy: cfg.no_proxy.clone(),
        proxy_http1_only: cfg.proxy_http1_only,
        connect_timeout_ms: (connect_secs * 1000.0).round() as u64,
        stall_timeout_ms: (stall_secs * 1000.0).round() as u64,
        tls_verify: cfg.tls_verify,
        cookie_header: cfg.cookie_header.clone(),
        enable_http3,
    };

    let pool = CLIENT_POOL.get_or_init(|| Mutex::new(Vec::new()));
    if let Some(client) = pool
        .lock()
        .unwrap()
        .iter()
        .find(|(k, _)| k == &key)
        .map(|(_, c)| c.clone())
    {
        return Ok(client);
    }

    let mut headers = HeaderMap::new();
    if let Ok(ua) = HeaderValue::from_str(&cfg.user_agent) {
        headers.insert(USER_AGENT, ua);
    }
    if let Some(ref ref_str) = cfg.referer {
        if !ref_str.is_empty() {
            if let Ok(val) = HeaderValue::from_str(ref_str) {
                headers.insert(REFERER, val);
            }
        }
    }
    if let Some(ref cookie_str) = cfg.cookie_header {
        let trimmed = cookie_str.trim();
        if !trimmed.is_empty() {
            if let Ok(val) = HeaderValue::from_str(trimmed) {
                headers.insert(COOKIE, val);
            }
        }
    }
    if let Some(ref raw) = cfg.custom_headers {
        for line in raw.lines() {
            let trimmed = line.trim();
            if let Some((k, v)) = trimmed.split_once(':') {
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.trim().as_bytes()),
                    HeaderValue::from_str(v.trim()),
                ) {
                    headers.insert(name, val);
                }
            }
        }
    }

    // IMPORTANT: Use read_timeout (per-read idle stall watchdog) instead of total .timeout(),
    // which previously killed long-lived progressive (200 OK) streams after 15 seconds.
    let mut builder = Client::builder()
        .default_headers(headers)
        .connect_timeout(Duration::from_secs_f64(connect_secs))
        .read_timeout(Duration::from_secs_f64(stall_secs))
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(20))
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(90));

    if cfg.proxy_http1_only {
        builder = builder.http1_only();
    } else {
        builder = builder
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Duration::from_secs(15))
            .http2_keep_alive_timeout(Duration::from_secs(10))
            .http2_keep_alive_while_idle(true);
    }

    #[cfg(feature = "http3")]
    if enable_http3 {
        builder = builder.http3_prior_knowledge();
    }

    if !cfg.tls_verify {
        builder = builder.danger_accept_invalid_certs(true);
    }

    let apply_no_proxy = |proxy: reqwest::Proxy| -> reqwest::Proxy {
        match cfg.no_proxy.as_deref() {
            Some(np) if np.trim().is_empty() => proxy.no_proxy(None),
            Some(np) => proxy.no_proxy(reqwest::NoProxy::from_string(np)),
            None => proxy.no_proxy(reqwest::NoProxy::from_env()),
        }
    };

    match cfg.http_proxy.as_deref().map(str::trim) {
        Some(proxy_url) if !proxy_url.is_empty() => {
            if is_proxy_disabled(proxy_url) {
                builder = builder.no_proxy();
            } else {
                let normalized = normalize_proxy_url(proxy_url);
                let proxy = reqwest::Proxy::all(&normalized)
                    .map_err(|e| format!("Invalid proxy '{proxy_url}': {e}"))?;
                builder = builder.no_proxy().proxy(apply_no_proxy(proxy));
            }
        }
        _ => {
            if cfg.no_proxy.is_some() {
                if let Some(env_proxy) = resolve_env_proxy() {
                    let normalized = normalize_proxy_url(&env_proxy);
                    let proxy = reqwest::Proxy::all(&normalized)
                        .map_err(|e| format!("Invalid env proxy '{env_proxy}': {e}"))?;
                    builder = builder.no_proxy().proxy(apply_no_proxy(proxy));
                }
            }
        }
    }

    let client = builder
        .build()
        .map_err(|e| format!("Failed to build reqwest client: {e}"))?;

    let mut guard = pool.lock().unwrap();
    if let Some((_, existing)) = guard.iter().find(|(k, _)| k == &key) {
        return Ok(existing.clone());
    }
    if guard.len() >= MAX_CACHED_CLIENTS {
        guard.remove(0);
    }
    guard.push((key, client.clone()));
    Ok(client)
}
