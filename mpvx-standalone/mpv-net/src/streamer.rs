use crate::error::{compute_backoff, NetError};
use crate::proxy::ProxyEngine;
use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::{header, Client, Response, Version};
use std::pin::Pin;
use std::time::Duration;
use tracing::{debug, warn};

#[derive(Debug, Clone)]
pub struct StreamConfig {
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub max_retries: u32,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
    pub enable_http3: bool,
    pub enable_http2: bool,
    pub user_agent: String,
    pub proxy: ProxyEngine,
    pub custom_headers: Vec<(String, String)>,
}

impl Default for StreamConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(15),
            max_retries: 6,
            base_backoff: Duration::from_millis(250),
            max_backoff: Duration::from_secs(12),
            enable_http3: true,
            enable_http2: true,
            user_agent: "mpvx/0.1 (Rust HTTP/2+3)".to_string(),
            proxy: ProxyEngine::from_env().unwrap_or_default(),
            custom_headers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct StreamStats {
    pub bytes_downloaded: u64,
    pub reconnect_count: u64,
    pub retry_count: u64,
    pub content_length: Option<u64>,
    pub active_http_version: u32,
    pub seekable: bool,
    pub proxy_range_recovered: bool,
}

type ByteStream = Pin<Box<dyn futures_util::Stream<Item = Result<Bytes, reqwest::Error>> + Send>>;

/// Resilient async HTTP/2 + HTTP/3 media streamer with:
/// - Proxy/VPN `Range: bytes=0-0` recovery (prevents VOD from degrading into unseekable "live TV")
/// - VPN tunnel-flap socket-pool flush & transparent `Range` resume
/// - HTTP/3 -> HTTP/2 -> HTTP/1.1 automatic protocol downgrade
/// - Decorrelated jitter backoff + `Retry-After` honoring
pub struct ResilientHttpStream {
    url: String,
    cfg: StreamConfig,
    client: Client,
    http3_disabled_after_fault: bool,
    offset: u64,
    etag: Option<String>,
    pending: Bytes,
    body: Option<ByteStream>,
    stats: StreamStats,
}

impl ResilientHttpStream {
    pub async fn open(url: String, cfg: StreamConfig) -> Result<Self, NetError> {
        url::Url::parse(&url).map_err(|e| NetError::InvalidUrl(e.to_string()))?;
        let client = Self::build_client(&cfg, &url, cfg.enable_http3)?;
        let mut s = Self {
            url,
            cfg,
            client,
            http3_disabled_after_fault: false,
            offset: 0,
            etag: None,
            pending: Bytes::new(),
            body: None,
            stats: StreamStats::default(),
        };
        s.connect_at(0).await?;

        // Proxy/VPN VOD safeguard: if a proxy re-chunked the response and stripped
        // Content-Length or Accept-Ranges, run a 1-byte `Range: bytes=0-0` probe to
        // recover true total length and seekability so mpv never mistakes VOD for live TV.
        if s.stats.content_length.is_none() || !s.stats.seekable {
            if let Ok(Some(total)) = s.probe_range_total_size().await {
                s.stats.content_length = Some(total);
                s.stats.seekable = true;
                s.stats.proxy_range_recovered = true;
                debug!(url = %s.url, total, "recovered VOD length & seekability via Range:0-0 probe");
            }
        }
        Ok(s)
    }

    fn build_client(cfg: &StreamConfig, target_url: &str, allow_h3: bool) -> Result<Client, NetError> {
        let mut builder = Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .user_agent(&cfg.user_agent)
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Some(Duration::from_secs(15)))
            .http2_keep_alive_while_idle(true);

        if let Some(proxy_str) = cfg.proxy.resolve_for(target_url) {
            let proxy = reqwest::Proxy::all(proxy_str)
                .map_err(|e| NetError::ProxyError(e.to_string()))?;
            builder = builder.proxy(proxy);
        } else {
            // Explicitly bypass ambient proxy if NO_PROXY matched
            builder = builder.no_proxy();
        }

        if !cfg.enable_http2 && !allow_h3 {
            builder = builder.http1_only();
        }

        builder.build().map_err(|e| NetError::ConnectionReset(e.to_string()))
    }

    fn rebuild_fresh_client(&mut self) -> Result<(), NetError> {
        let allow_h3 = self.cfg.enable_http3 && !self.http3_disabled_after_fault;
        self.client = Self::build_client(&self.cfg, &self.url, allow_h3)?;
        Ok(())
    }

    fn parse_content_range_total(resp: &Response) -> Option<u64> {
        let cr = resp.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
        // Format: "bytes 0-0/123456" or "bytes 16-100/123456"
        let total_part = cr.split('/').nth(1)?.trim();
        if total_part == "*" {
            return None;
        }
        total_part.parse::<u64>().ok()
    }

    async fn probe_range_total_size(&self) -> Result<Option<u64>, NetError> {
        let mut req = self
            .client
            .get(&self.url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::RANGE, "bytes=0-0");
        for (k, v) in &self.cfg.custom_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_secs(4), req.send()).await else {
            return Ok(None);
        };
        if resp.status().as_u16() == 206 {
            Ok(Self::parse_content_range_total(&resp))
        } else {
            Ok(None)
        }
    }

    fn parse_retry_after(resp: &Response) -> Option<Duration> {
        resp.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(Duration::from_secs)
    }

    async fn connect_at(&mut self, offset: u64) -> Result<(), NetError> {
        let mut attempt = 0u32;
        loop {
            let mut req = self
                .client
                .get(&self.url)
                .header(header::ACCEPT_ENCODING, "identity");
            for (k, v) in &self.cfg.custom_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if offset > 0 {
                req = req.header(header::RANGE, format!("bytes={offset}-"));
                if let Some(ref etag) = self.etag {
                    req = req.header(header::IF_RANGE, etag);
                }
            }

            let resp_res = tokio::time::timeout(self.cfg.connect_timeout, req.send()).await;
            let err = match resp_res {
                Ok(Ok(resp)) => {
                    let status = resp.status().as_u16();
                    let retry_after = Self::parse_retry_after(&resp);
                    if let Some(status_err) = NetError::classify_status(status, retry_after, offset) {
                        status_err
                    } else {
                        self.stats.active_http_version = match resp.version() {
                            Version::HTTP_3 => 30,
                            Version::HTTP_2 => 20,
                            _ => 11,
                        };
                        if offset == 0 {
                            self.stats.content_length = resp
                                .content_length()
                                .or_else(|| Self::parse_content_range_total(&resp));
                            self.stats.seekable = resp
                                .headers()
                                .get(header::ACCEPT_RANGES)
                                .and_then(|v| v.to_str().ok())
                                .map(|v| v.eq_ignore_ascii_case("bytes"))
                                .unwrap_or(false)
                                || status == 206;
                            self.etag = resp
                                .headers()
                                .get(header::ETAG)
                                .and_then(|v| v.to_str().ok())
                                .map(ToOwned::to_owned);
                        } else if status == 206 {
                            self.stats.seekable = true;
                            if self.stats.content_length.is_none() {
                                self.stats.content_length = Self::parse_content_range_total(&resp);
                            }
                        }
                        self.offset = offset;
                        self.pending = Bytes::new();
                        self.body = Some(Box::pin(resp.bytes_stream()));
                        debug!(url = %self.url, offset, version = self.stats.active_http_version, "stream connected");
                        return Ok(());
                    }
                }
                Ok(Err(e)) => NetError::classify_reqwest(&e, self.cfg.connect_timeout),
                Err(_) => NetError::Timeout(self.cfg.connect_timeout),
            };

            if err.should_downgrade_protocol() && !self.http3_disabled_after_fault {
                warn!("HTTP/3 fault detected; downgrading to HTTP/2/1.1");
                self.http3_disabled_after_fault = true;
                self.rebuild_fresh_client()?;
            } else if matches!(err, NetError::ConnectionReset(_) | NetError::Timeout(_) | NetError::DnsFailure(_)) {
                // Flush stale pooled sockets on VPN tunnel flap or proxy reset
                let _ = self.rebuild_fresh_client();
            }

            if !err.is_retryable() || attempt >= self.cfg.max_retries {
                return Err(if attempt > 0 {
                    NetError::RetriesExhausted {
                        attempts: attempt,
                        last_error: err.to_string(),
                    }
                } else {
                    err
                });
            }

            let delay = compute_backoff(
                attempt,
                self.cfg.base_backoff,
                self.cfg.max_backoff,
                err.retry_after_hint(),
            );
            warn!(attempt, ?delay, error = %err, "transient network error; backing off");
            self.stats.retry_count += 1;
            attempt += 1;
            tokio::time::sleep(delay).await;
        }
    }

    pub async fn seek(&mut self, offset: u64) -> Result<(), NetError> {
        if offset == self.offset && self.body.is_some() {
            return Ok(());
        }
        self.stats.reconnect_count += 1;
        self.connect_at(offset).await
    }

    /// Read up to `dst.len()` bytes, transparently recovering from mid-stream VPN/proxy resets or timeouts.
    pub async fn read(&mut self, dst: &mut [u8]) -> Result<usize, NetError> {
        if dst.is_empty() {
            return Ok(0);
        }

        if !self.pending.is_empty() {
            let n = self.pending.len().min(dst.len());
            dst[..n].copy_from_slice(&self.pending.split_to(n));
            self.offset += n as u64;
            return Ok(n);
        }

        let mut midstream_retries = 0u32;
        loop {
            if self.body.is_none() {
                self.stats.reconnect_count += 1;
                self.connect_at(self.offset).await?;
            }

            let next_chunk = {
                let body = self.body.as_mut().unwrap();
                tokio::time::timeout(self.cfg.read_timeout, body.next()).await
            };

            match next_chunk {
                Ok(Some(Ok(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.stats.bytes_downloaded += chunk.len() as u64;
                    let n = chunk.len().min(dst.len());
                    dst[..n].copy_from_slice(&chunk[..n]);
                    if n < chunk.len() {
                        self.pending = chunk.slice(n..);
                    }
                    self.offset += n as u64;
                    return Ok(n);
                }
                Ok(None) => {
                    if let Some(total) = self.stats.content_length {
                        if self.offset < total && self.stats.seekable && midstream_retries < self.cfg.max_retries {
                            warn!(offset = self.offset, total, "premature EOF detected; flushing pool and resuming via Range");
                            self.body = None;
                            let _ = self.rebuild_fresh_client();
                            self.stats.retry_count += 1;
                            self.stats.reconnect_count += 1;
                            midstream_retries += 1;
                            let delay = compute_backoff(midstream_retries, self.cfg.base_backoff, self.cfg.max_backoff, None);
                            tokio::time::sleep(delay).await;
                            continue;
                        }
                    }
                    return Ok(0);
                }
                Ok(Some(Err(e))) => {
                    let net_err = NetError::classify_reqwest(&e, self.cfg.read_timeout);
                    self.body = None;
                    let _ = self.rebuild_fresh_client();
                    if !net_err.is_retryable() || !self.stats.seekable || midstream_retries >= self.cfg.max_retries {
                        return Err(net_err);
                    }
                    midstream_retries += 1;
                    self.stats.retry_count += 1;
                    self.stats.reconnect_count += 1;
                    let delay = compute_backoff(midstream_retries, self.cfg.base_backoff, self.cfg.max_backoff, None);
                    tokio::time::sleep(delay).await;
                }
                Err(_) => {
                    self.body = None;
                    let _ = self.rebuild_fresh_client();
                    if !self.stats.seekable || midstream_retries >= self.cfg.max_retries {
                        return Err(NetError::Timeout(self.cfg.read_timeout));
                    }
                    midstream_retries += 1;
                    self.stats.retry_count += 1;
                    self.stats.reconnect_count += 1;
                    let delay = compute_backoff(midstream_retries, self.cfg.base_backoff, self.cfg.max_backoff, None);
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    pub fn stats(&self) -> &StreamStats {
        &self.stats
    }
}
