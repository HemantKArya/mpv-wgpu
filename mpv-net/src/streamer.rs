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
            enable_http3: false,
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
    using_http3: bool,
    offset: u64,
    etag: Option<String>,
    pending: Bytes,
    body: Option<ByteStream>,
    stats: StreamStats,
}

impl ResilientHttpStream {
    pub async fn open(url: String, cfg: StreamConfig) -> Result<Self, NetError> {
        let parsed = url::Url::parse(&url).map_err(|e| NetError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(NetError::InvalidUrl("expected HTTP or HTTPS".into()));
        }
        let use_http3 = cfg.enable_http3 && parsed.scheme() == "https" && !cfg.proxy.is_configured();
        let (client, using_http3) = if use_http3 {
            match Self::build_client(&cfg, true) {
                Ok(client) => (client, true),
                Err(_) => (Self::build_client(&cfg, false)?, false),
            }
        } else {
            (Self::build_client(&cfg, false)?, false)
        };
        let mut s = Self {
            url,
            cfg,
            client,
            using_http3,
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
                debug!(total, "recovered VOD length & seekability via Range:0-0 probe");
            }
        }
        Ok(s)
    }

    fn build_client(cfg: &StreamConfig, use_http3: bool) -> Result<Client, NetError> {
        let mut builder = Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .user_agent(&cfg.user_agent)
            .no_proxy()
            .no_gzip()
            .no_brotli()
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(60))
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Some(Duration::from_secs(15)))
            .http2_keep_alive_while_idle(true);

        if cfg.proxy.is_configured() {
            // Reevaluate the bypass policy for every request, including redirects.
            let policy = cfg.proxy.clone();
            builder = builder.proxy(reqwest::Proxy::custom(move |url| {
                policy.resolve_for(url.as_str()).map(ToOwned::to_owned)
            }));
        }

        if use_http3 {
            builder = builder.http3_prior_knowledge()
                .redirect(reqwest::redirect::Policy::none());
        } else if !cfg.enable_http2 {
            builder = builder.http1_only();
        }

        builder.build().map_err(|e| NetError::ConnectionReset(e.to_string()))
    }

    fn rebuild_fresh_client(&mut self) -> Result<(), NetError> {
        self.client = Self::build_client(&self.cfg, self.using_http3)?;
        Ok(())
    }

    fn content_range(resp: &Response) -> Option<(u64, u64, Option<u64>)> {
        let value = resp.headers().get(header::CONTENT_RANGE)?.to_str().ok()?;
        let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
        let (start, end) = range.split_once('-')?;
        let start = start.parse().ok()?;
        let end = end.parse().ok()?;
        let span = u64::checked_sub(end, start)?.checked_add(1)?;
        let total = if total == "*" { None } else { Some(total.parse().ok()?) };
        if total.is_some_and(|n| end >= n) || resp.content_length().is_some_and(|n| n != span) {
            return None;
        }
        Some((start, end, total))
    }

    async fn probe_range_total_size(&self) -> Result<Option<u64>, NetError> {
        let mut req = self
            .client
            .get(&self.url)
            .header(header::ACCEPT_ENCODING, "identity")
            .header(header::RANGE, "bytes=0-0");
        if self.using_http3 {
            req = req.version(Version::HTTP_3);
        }
        for (k, v) in &self.cfg.custom_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let Ok(Ok(resp)) = tokio::time::timeout(Duration::from_secs(4), req.send()).await else {
            return Ok(None);
        };
        Ok(match (resp.status().as_u16(), Self::content_range(&resp)) {
            (206, Some((0, 0, total))) => total,
            _ => None,
        })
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
            if self.using_http3 {
                req = req.version(Version::HTTP_3);
            }
            for (k, v) in &self.cfg.custom_headers {
                req = req.header(k.as_str(), v.as_str());
            }
            if offset > 0 {
                req = req.header(header::RANGE, format!("bytes={offset}-"));
                if let Some(ref etag) = self.etag {
                    req = req.header(header::IF_RANGE, etag);
                }
            }

            let timeout = if self.using_http3 {
                self.cfg.connect_timeout.min(Duration::from_secs(2))
            } else {
                self.cfg.connect_timeout
            };
            let resp_res = tokio::time::timeout(timeout, req.send()).await;
            if self.using_http3 && match &resp_res {
                Ok(Ok(resp)) => resp.status().is_redirection(),
                _ => true,
            } {
                self.using_http3 = false;
                self.rebuild_fresh_client()?;
                continue;
            }
            let err = match resp_res {
                Ok(Ok(resp)) => {
                    let status = resp.status().as_u16();
                    let retry_after = Self::parse_retry_after(&resp);
                    if let Some(status_err) = NetError::classify_status(status, retry_after, offset) {
                        status_err
                    } else {
                        let range = Self::content_range(&resp);
                        let total = range.and_then(|(_, _, total)| total);
                        let etag = resp.headers().get(header::ETAG).and_then(|v| v.to_str().ok());
                        if (offset > 0 && status != 206)
                            || (status == 206 && !range.is_some_and(|(start, _, _)| start == offset))
                            || (offset > 0 && self.stats.content_length.zip(total).is_some_and(|(a, b)| a != b))
                            || (offset > 0 && self.etag.as_deref().zip(etag).is_some_and(|(a, b)| a != b))
                            || resp.headers().get(header::CONTENT_ENCODING).is_some_and(|v| v.as_bytes() != b"identity")
                        {
                            return Err(NetError::InvalidRangeResponse { offset });
                        }
                        self.stats.active_http_version = match resp.version() {
                            Version::HTTP_10 => 10,
                            Version::HTTP_3 => 30,
                            Version::HTTP_2 => 20,
                            _ => 11,
                        };
                        if offset == 0 {
                            self.stats.content_length = if status == 206 {
                                total
                            } else {
                                resp.content_length()
                            };
                            self.stats.seekable = resp
                                .headers()
                                .get(header::ACCEPT_RANGES)
                                .and_then(|v| v.to_str().ok())
                                .map(|v| v.eq_ignore_ascii_case("bytes"))
                                .unwrap_or(false)
                                || status == 206;
                            self.etag = etag.filter(|v| !v.starts_with("W/")).map(ToOwned::to_owned);
                        } else if status == 206 {
                            self.stats.seekable = true;
                            if self.stats.content_length.is_none() {
                                self.stats.content_length = total;
                            }
                        }
                        self.offset = offset;
                        self.pending = Bytes::new();
                        self.body = Some(Box::pin(resp.bytes_stream()));
                        debug!(offset, version = self.stats.active_http_version, "stream connected");
                        return Ok(());
                    }
                }
                Ok(Err(e)) => NetError::classify_reqwest(&e, self.cfg.connect_timeout),
                Err(_) => NetError::Timeout(self.cfg.connect_timeout),
            };

            if matches!(err, NetError::ConnectionReset(_) | NetError::Timeout(_) | NetError::DnsFailure(_)) {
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
        if let Some(length) = self.stats.content_length {
            if offset == length {
                self.offset = offset;
                self.pending = Bytes::new();
                self.body = None;
                return Ok(());
            }
            if offset > length {
                return Err(NetError::RangeNotSatisfiable { offset });
            }
        }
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
        if self.stats.content_length == Some(self.offset) {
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
                        if self.offset < total {
                            if !self.stats.seekable || midstream_retries >= self.cfg.max_retries {
                                return Err(NetError::PrematureEof { offset: self.offset, expected: Some(total) });
                            }
                            warn!(offset = self.offset, total, "premature EOF detected; flushing pool and resuming via Range");
                            self.body = None;
                            let _ = self.rebuild_fresh_client();
                            self.stats.retry_count += 1;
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
