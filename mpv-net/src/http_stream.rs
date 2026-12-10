use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_RANGE, ETAG, IF_RANGE, RANGE};
use reqwest::{Client, Response, StatusCode};
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::cache::{DiskSpoolHandle, SparseSpoolCache};
use crate::client::{
    build_http_client, has_active_proxy, record_global_bandwidth, shared_runtime, NetClientConfig,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct StreamStats {
    pub bytes_downloaded: u64,
    pub cache_hits: u64,
    pub bandwidth_bps: u64,
    pub active_requests: u32,
    pub retries: u32,
    pub seeks: u32,
    pub cached_ram_bytes: u64,
    pub cached_disk_bytes: u64,
    pub cached_range_start: u64,
    pub cached_range_end: u64,
    pub reconnects: u32,
    pub stall_recoveries: u32,
    pub url_refreshes: u32,
    pub is_sequential_seekable: bool,
}

struct ActiveChunk {
    data: Mutex<Vec<u8>>,
    expected_len: usize,
}

impl ActiveChunk {
    fn new(expected_len: usize) -> Self {
        Self {
            data: Mutex::new(Vec::with_capacity(expected_len.min(8 * 1024 * 1024))),
            expected_len,
        }
    }

    fn current_len(&self) -> usize {
        self.data.lock().unwrap().len()
    }
}

struct StreamInner {
    url: RwLock<String>,
    etag: RwLock<Option<String>>,
    client: RwLock<Client>,
    cfg: NetClientConfig,
    chunk_size: usize,
    total_size: Option<u64>,
    seekable: bool,
    is_sequential: bool,
    mime_type: Option<String>,
    read_pos: AtomicU64,
    downloaded_end: AtomicU64,
    verified_eof: AtomicBool,
    bytes_downloaded: AtomicU64,
    cache_hits: AtomicU64,
    ewma_bps: AtomicU64,
    active_requests: AtomicU32,
    retries: AtomicU32,
    reconnects: AtomicU32,
    stall_recoveries: AtomicU32,
    url_refreshes: AtomicU32,
    seeks: AtomicU32,
    closed: AtomicBool,
    master_cancel: CancellationToken,
    cache: Mutex<SparseSpoolCache>,
    active_chunks: Mutex<HashMap<u64, Arc<ActiveChunk>>>,
    disk_spool: Arc<DiskSpoolHandle>,
    seq_tail: Mutex<(u64, Vec<u8>)>,
    fatal_error: Mutex<Option<String>>,
    chunk_notify: Notify,
    prefetch_notify: Notify,
}

impl StreamInner {
    fn is_cancelled(&self) -> bool {
        self.closed.load(Ordering::Acquire) || self.master_cancel.is_cancelled()
    }

    fn prefetch_lookahead(&self) -> u64 {
        (self.cfg.concurrency.clamp(1, 16) * 2).max(4).min(
            (self.cfg.max_cache_bytes / self.chunk_size).saturating_sub(1).max(2),
        ) as u64
    }

    fn current_url(&self) -> String {
        self.url.read().unwrap().clone()
    }

    fn current_etag(&self) -> Option<String> {
        self.etag.read().unwrap().clone()
    }

    fn current_client(&self) -> Client {
        self.client.read().unwrap().clone()
    }

    fn stall_duration(&self) -> Duration {
        let s = if self.cfg.stall_timeout_secs > 0.1 {
            self.cfg.stall_timeout_secs
        } else {
            8.0
        };
        Duration::from_secs_f64(s)
    }

    fn record_bandwidth(&self, bytes: usize, elapsed: Duration) {
        if bytes < 4096 {
            return;
        }
        let secs = elapsed.as_secs_f64().max(0.0005);
        let sample_bps = ((bytes as f64) * 8.0 / secs) as u64;
        let prev = self.ewma_bps.load(Ordering::Relaxed);
        let next = if prev == 0 {
            sample_bps
        } else {
            ((prev as f64) * 0.7 + (sample_bps as f64) * 0.3) as u64
        };
        self.ewma_bps.store(next, Ordering::Relaxed);
        record_global_bandwidth(bytes, elapsed);
    }

    // Report one contiguous byte interval. An isolated tail prefetch must not
    // make every byte between the playhead and the end look buffered.
    fn buffered_range(
        &self,
        cache: &SparseSpoolCache,
        tail: Option<&(u64, Vec<u8>)>,
    ) -> (u64, u64) {
        let csz = self.chunk_size as u64;
        let limit = self.downloaded_end.load(Ordering::Acquire);
        let pos = if tail.is_some() {
            limit.saturating_sub(1)
        } else {
            self.read_pos.load(Ordering::Acquire)
        };
        let active = self.active_chunks.lock().unwrap();
        let chunk_len = |idx: u64| {
            let len = cache.complete_chunk_len(idx);
            let len = if len > 0 {
                len
            } else if let Some((_, bytes)) = tail.filter(|(tail_idx, _)| *tail_idx == idx) {
                bytes.len() as u64
            } else {
                active.get(&idx).map_or(0, |chunk| chunk.current_len() as u64)
            };
            len.min(limit.saturating_sub(idx.saturating_mul(csz)))
        };

        let mut first = pos / csz;
        let mut last = first;
        let mut len = chunk_len(first);
        if len == 0 && pos % csz == 0 && first > 0 && chunk_len(first - 1) == csz {
            first -= 1;
            last = first;
            len = csz;
        }
        if len == 0 || (last == pos / csz && len < pos % csz) {
            return (0, 0);
        }
        while first > 0 && chunk_len(first - 1) == csz {
            first -= 1;
        }
        while len == csz {
            let next_len = chunk_len(last + 1);
            if next_len == 0 {
                break;
            }
            last += 1;
            len = next_len;
        }
        (first * csz, last * csz + len)
    }

    fn try_refresh_url(&self, status_code: u16) -> Option<String> {
        let refresher = self.cfg.url_refresher.as_ref()?;
        let cur = self.current_url();
        let next = refresher(&cur, status_code)?;
        if next.is_empty() {
            return None;
        }
        *self.url.write().unwrap() = next.clone();
        self.url_refreshes.fetch_add(1, Ordering::Relaxed);
        Some(next)
    }

    async fn append_sequential_bytes(self: &Arc<Self>, mut bytes: &[u8]) {
        let csz = self.chunk_size as u64;
        let budget_chunks = (self.cfg.max_cache_bytes / self.chunk_size).max(2) as u64;
        while !bytes.is_empty() {
            if self.is_cancelled() {
                return;
            }

            // The spool is only for history. Reserve a RAM window for unread
            // bytes so slow or paused playback also works with a full spool.
            let progress = self.prefetch_notify.notified();
            let (consumed, evicted) = {
                let mut tail = self.seq_tail.lock().unwrap();
                let cur_idx = self.read_pos.load(Ordering::Acquire) / csz;
                let limit = cur_idx.saturating_add(budget_chunks).saturating_mul(csz);
                let end = self.downloaded_end.load(Ordering::Acquire);
                let count = bytes.len().min(limit.saturating_sub(end) as usize)
                    .min(self.chunk_size - tail.1.len());
                tail.1.extend_from_slice(&bytes[..count]);

                let evicted = if tail.1.len() == self.chunk_size {
                    let idx = tail.0;
                    let frozen = Bytes::from(std::mem::take(&mut tail.1));
                    tail.0 += 1;
                    self.cache.lock().unwrap().insert(idx, frozen, cur_idx, true)
                } else {
                    Vec::new()
                };
                self.downloaded_end.fetch_add(count as u64, Ordering::Release);
                (count, evicted)
            };

            if consumed == 0 {
                tokio::select! {
                    _ = self.master_cancel.cancelled() => return,
                    _ = progress => {},
                }
                continue;
            }
            bytes = &bytes[consumed..];
            self.bytes_downloaded.fetch_add(consumed as u64, Ordering::Relaxed);
            self.chunk_notify.notify_waiters();
            flush_spills_async(Arc::clone(self), evicted).await;
        }
    }

    fn flush_sequential_tail(&self) -> Vec<(u64, Bytes)> {
        let evicted = {
            let mut tail = self.seq_tail.lock().unwrap();
            let cur_idx = self.read_pos.load(Ordering::Acquire) / (self.chunk_size as u64);
            if !tail.1.is_empty() {
                let idx = tail.0;
                let frozen = Bytes::from(std::mem::take(&mut tail.1));
                tail.0 += 1;
                let mut g = self.cache.lock().unwrap();
                g.insert(idx, frozen, cur_idx, self.is_sequential)
            } else {
                Vec::new()
            }
        };
        self.chunk_notify.notify_waiters();
        evicted
    }

    fn read_seq_chunk_or_tail(&self, inner: &Arc<StreamInner>, idx: u64) -> Option<Bytes> {
        let cur_idx = self.read_pos.load(Ordering::Acquire) / (self.chunk_size as u64);
        let on_disk = {
            let tail = self.seq_tail.lock().unwrap();
            if tail.0 == idx && !tail.1.is_empty() {
                return Some(Bytes::copy_from_slice(&tail.1));
            }
            let g = self.cache.lock().unwrap();
            if let Some(b) = g.get_ram_or_pending(idx) {
                return Some(b);
            }
            g.has_on_disk(idx)
        };
        if !on_disk {
            return None;
        }
        // Promote from disk outside the RAM cache lock.
        let promoted = self.disk_spool.read_chunk(idx)?;
        let evicted = {
            let mut g = self.cache.lock().unwrap();
            g.insert_ram_only(idx, promoted.clone(), cur_idx, self.is_sequential)
        };
        spawn_spill_flush(inner, evicted);
        Some(promoted)
    }
}

/// High-throughput HTTP(S) stream using HTTP/2 multiplexing, parallel byte-range
/// prefetching, speculative MP4/MKV tail-index prefetch, bounded sparse + disk-spill
/// cache (even for 200 OK non-Range streams), stall watchdogs, transparent TCP reconnects,
/// signed-URL refresh callbacks, and instant seek cancellation.
pub struct FastHttpStream {
    inner: Arc<StreamInner>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ParsedContentRange {
    pub start: Option<u64>,
    pub end: Option<u64>,
    pub total: Option<u64>,
}

pub(crate) fn parse_content_range(header_val: &str) -> Option<ParsedContentRange> {
    let trimmed = header_val.trim();
    // Case-insensitive "bytes " prefix per RFC 9110
    if trimmed.len() < 6 || !trimmed[..5].eq_ignore_ascii_case("bytes") {
        return None;
    }
    let rest = trimmed[5..].trim();
    let (range_part, total_part) = rest.split_once('/')?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    let range_trimmed = range_part.trim();
    if range_trimmed == "*" {
        return Some(ParsedContentRange {
            start: None,
            end: None,
            total,
        });
    }
    let (start_s, end_s) = range_trimmed.split_once('-')?;
    let start = start_s.trim().parse::<u64>().ok()?;
    let end = end_s.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    Some(ParsedContentRange {
        start: Some(start),
        end: Some(end),
        total,
    })
}

/// Media3 `HttpUtil.getContentLength` reconciliation: falls back to `Content-Range`
/// when proxies strip `Content-Length`, and resolves discrepancies via `max()`.
pub(crate) fn reconcile_content_length(
    content_length: Option<u64>,
    cr: Option<&ParsedContentRange>,
) -> Option<u64> {
    let from_range = cr.and_then(|c| Some(c.end?.checked_sub(c.start?)?.checked_add(1)?));
    match (content_length, from_range) {
        (None, Some(rl)) => Some(rl),
        (Some(cl), Some(rl)) if cl != rl => Some(cl.max(rl)),
        (cl, _) => cl,
    }
}

pub(crate) fn is_response_compressed(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(|s| {
            let t = s.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("identity")
        })
        .unwrap_or(false)
}

/// RFC 9110 §13.1.5 forbids weak ETags (`W/"..."`) in `If-Range`; servers reject
/// them and fall back to `200 OK` full responses.
fn strong_etag_only(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("W/") || trimmed.starts_with("w/") {
        return None;
    }
    Some(trimmed.to_string())
}

fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()
}

fn is_url_expired_status(status: StatusCode) -> bool {
    status == StatusCode::UNAUTHORIZED
        || status == StatusCode::FORBIDDEN
        || status == StatusCode::GONE
}

async fn flush_spills_async(inner: Arc<StreamInner>, evicted: Vec<(u64, Bytes)>) {
    if evicted.is_empty() {
        return;
    }
    let spool = Arc::clone(&inner.disk_spool);
    let results = tokio::task::spawn_blocking(move || {
        evicted
            .into_iter()
            .map(|(idx, data)| {
                let len = data.len();
                let ok = spool.write_chunk(idx, &data);
                (idx, len, ok)
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();

    if !results.is_empty() {
        let mut g = inner.cache.lock().unwrap();
        for (idx, len, ok) in results {
            g.mark_spilled(idx, len, ok);
        }
    }
}

fn spawn_spill_flush(inner: &Arc<StreamInner>, evicted: Vec<(u64, Bytes)>) {
    if evicted.is_empty() {
        return;
    }
    let inner_c = Arc::clone(inner);
    shared_runtime().spawn(flush_spills_async(inner_c, evicted));
}

async fn read_first_packet(
    resp: &mut Response,
    max_bytes: usize,
    stall_dur: Duration,
    master_cancel: &CancellationToken,
    seek_tok: &CancellationToken,
) -> Result<Option<Vec<u8>>, (String, bool)> {
    loop {
        let next = tokio::select! {
            _ = master_cancel.cancelled() => return Err(("Cancelled".to_string(), false)),
            _ = seek_tok.cancelled() => return Err(("Cancelled".to_string(), false)),
            res = tokio::time::timeout(stall_dur, resp.chunk()) => res,
        };
        match next {
            Err(_) => return Err((format!("Read stalled for {:?}", stall_dur), true)),
            Ok(Err(e)) => {
                let is_timeout = e.is_timeout();
                return Err((format!("HTTP body read error: {e}"), is_timeout));
            }
            Ok(Ok(None)) => return Ok(None),
            Ok(Ok(Some(chunk))) => {
                if chunk.is_empty() {
                    continue;
                }
                let take = chunk.len().min(max_bytes);
                return Ok(Some(chunk[..take].to_vec()));
            }
        }
    }
}

async fn stream_response_into_active(
    inner: &StreamInner,
    mut resp: Response,
    active: &ActiveChunk,
    stall_dur: Duration,
    seek_tok: &CancellationToken,
) -> Result<(), (String, bool)> {
    let expected = active.expected_len;
    loop {
        if active.current_len() >= expected {
            break;
        }
        let next = tokio::select! {
            _ = inner.master_cancel.cancelled() => return Err(("Cancelled".to_string(), false)),
            _ = seek_tok.cancelled() => return Err(("Cancelled".to_string(), false)),
            res = tokio::time::timeout(stall_dur, resp.chunk()) => res,
        };
        match next {
            Err(_) => return Err((format!("Read stalled for {:?}", stall_dur), true)),
            Ok(Err(e)) => {
                let is_timeout = e.is_timeout();
                return Err((format!("HTTP body read error: {e}"), is_timeout));
            }
            Ok(Ok(None)) => break,
            Ok(Ok(Some(chunk))) => {
                if chunk.is_empty() {
                    continue;
                }
                let (appended, cur_len) = {
                    let mut buf = active.data.lock().unwrap();
                    let take = chunk.len().min(expected.saturating_sub(buf.len()));
                    if take > 0 {
                        buf.extend_from_slice(&chunk[..take]);
                    }
                    (take, buf.len())
                };
                if appended > 0 {
                    inner
                        .bytes_downloaded
                        .fetch_add(appended as u64, Ordering::Relaxed);
                    inner.chunk_notify.notify_waiters();
                }
                if cur_len >= expected {
                    break;
                }
            }
        }
    }
    Ok(())
}

async fn finalize_active_chunk(
    inner: &Arc<StreamInner>,
    idx: u64,
    epoch: u64,
    active: &Arc<ActiveChunk>,
    t0: Instant,
) {
    let committed = {
        let mut g = inner.cache.lock().unwrap();
        if g.epoch == epoch {
            inner.active_chunks.lock().unwrap().remove(&idx);
            let frozen = {
                let mut ag = active.data.lock().unwrap();
                Bytes::from(std::mem::take(&mut *ag))
            };
            let len = frozen.len();
            let evicted = g.insert(
                idx,
                frozen,
                inner.read_pos.load(Ordering::Acquire) / (inner.chunk_size as u64),
                inner.is_sequential,
            );
            Some((len, evicted))
        } else {
            None
        }
    };
    inner.chunk_notify.notify_waiters();
    if let Some((len, evicted)) = committed {
        inner.record_bandwidth(len, t0.elapsed());
        flush_spills_async(Arc::clone(inner), evicted).await;
    }
}

fn fail_active_chunk(
    inner: &Arc<StreamInner>,
    idx: u64,
    epoch: u64,
    seek_tok: &CancellationToken,
    err: String,
) {
    {
        let mut cg = inner.cache.lock().unwrap();
        if cg.epoch == epoch {
            cg.in_flight.remove(&idx);
            inner.active_chunks.lock().unwrap().remove(&idx);
            if !inner.is_cancelled() && !seek_tok.is_cancelled() {
                cg.chunk_errors.insert(idx, err);
            }
        }
    }
    inner.chunk_notify.notify_waiters();
}

async fn fetch_range_progressive_from(
    inner: &Arc<StreamInner>,
    chunk_idx: u64,
    start: u64,
    end: u64,
    epoch: u64,
    seek_tok: &CancellationToken,
    active: &Arc<ActiveChunk>,
    initial_attempt: u32,
) -> Result<(), String> {
    let max_attempts = 6u32;
    let mut attempt = initial_attempt;
    let mut refreshes_used = 0u32;
    let expected_len = active.expected_len;
    let stall_dur = inner.stall_duration();

    loop {
        if inner.is_cancelled() || seek_tok.is_cancelled() {
            return Err("Cancelled".to_string());
        }
        attempt += 1;
        let t0 = Instant::now();
        let written = active.current_len();
        if written >= expected_len {
            return Ok(());
        }
        let req_start = start + written as u64;
        if req_start > end {
            return Ok(());
        }
        let range_hdr = format!("bytes={req_start}-{end}");
        let req_url = inner.current_url();
        let client = inner.current_client();

        let mut req = client
            .get(&req_url)
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, &range_hdr);
        if let Some(etag) = inner.current_etag() {
            if let Ok(val) = reqwest::header::HeaderValue::from_str(&etag) {
                req = req.header(IF_RANGE, val);
            }
        }

        let resp_res = tokio::select! {
            _ = inner.master_cancel.cancelled() => return Err("Cancelled".to_string()),
            _ = seek_tok.cancelled() => return Err("Cancelled".to_string()),
            res = tokio::time::timeout(stall_dur.max(Duration::from_secs(5)), req.send()) => res,
        };

        let transient_err = match resp_res {
            Err(_) => {
                inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                format!("HTTP headers stalled for {:?}", stall_dur)
            }
            Ok(Ok(resp)) => {
                let status = resp.status();
                if status == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                    return Err(
                        "HTTP 407 Proxy Authentication Required — check proxy credentials"
                            .to_string(),
                    );
                } else if status == StatusCode::PARTIAL_CONTENT {
                    let mismatch_msg = if is_response_compressed(resp.headers()) {
                        Some(
                            "Proxy/server returned Content-Encoding compression on byte-range response"
                                .to_string(),
                        )
                    } else {
                        resp.headers()
                            .get(CONTENT_RANGE)
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_content_range)
                            .and_then(|c| c.start)
                            .filter(|&s| s != req_start)
                            .map(|got_start| {
                                format!(
                                    "Proxy returned mismatched Content-Range start {got_start}, expected {req_start}"
                                )
                            })
                    };
                    if let Some(err_msg) = mismatch_msg {
                        drop(resp);
                        inner.reconnects.fetch_add(1, Ordering::Relaxed);
                        err_msg
                    } else {
                        match stream_response_into_active(
                            inner,
                            resp,
                            active,
                            stall_dur,
                            seek_tok,
                        )
                        .await
                        {
                            Ok(()) => {
                                let got = active.current_len();
                                if got < expected_len && attempt < max_attempts {
                                    inner.reconnects.fetch_add(1, Ordering::Relaxed);
                                    format!(
                                        "Truncated partial chunk ({}/{} bytes)",
                                        got, expected_len
                                    )
                                } else {
                                    if got > written {
                                        inner.record_bandwidth(got - written, t0.elapsed());
                                    }
                                    let _ = epoch;
                                    return Ok(());
                                }
                            }
                            Err((e, stalled)) => {
                                if e == "Cancelled" {
                                    return Err(e);
                                }
                                if stalled {
                                    inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                                }
                                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                                e
                            }
                        }
                    }
                } else if status == StatusCode::OK {
                    // OOM GUARD: Do NOT read an unrequested full-file 200 OK body past req_start==0.
                    if req_start == 0 {
                        match stream_response_into_active(
                            inner,
                            resp,
                            active,
                            stall_dur,
                            seek_tok,
                        )
                        .await
                        {
                            Ok(()) if active.current_len() >= expected_len => {
                                inner.record_bandwidth(expected_len, t0.elapsed());
                                return Ok(());
                            }
                            Ok(()) => {
                                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                                "Short 200 OK slice at start=0".to_string()
                            }
                            Err((e, stalled)) => {
                                if e == "Cancelled" {
                                    return Err(e);
                                }
                                if stalled {
                                    inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                                }
                                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                                e
                            }
                        }
                    } else {
                        drop(resp);
                        inner.reconnects.fetch_add(1, Ordering::Relaxed);
                        "Server ignored Range request (returned 200 OK)".to_string()
                    }
                } else if is_url_expired_status(status) && refreshes_used < 2 {
                    if inner.try_refresh_url(status.as_u16()).is_some() {
                        refreshes_used += 1;
                        continue;
                    }
                    return Err(format!("HTTP error {status} fetching {range_hdr}"));
                } else if is_retryable_status(status) {
                    format!("Transient HTTP status {status}")
                } else {
                    return Err(format!("HTTP error {status} fetching {range_hdr}"));
                }
            }
            Ok(Err(e)) => {
                if e.is_timeout() {
                    inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                }
                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                format!("HTTP request error: {e}")
            }
        };

        if attempt >= max_attempts {
            return Err(format!(
                "Chunk {chunk_idx} ({range_hdr}) failed after {max_attempts} attempts: {transient_err}"
            ));
        }

        inner.retries.fetch_add(1, Ordering::Relaxed);
        let jitter_ms = ((chunk_idx.wrapping_mul(37) + u64::from(attempt) * 19) % 40) + 1;
        let backoff_ms = ((80u64 << (attempt - 1)).min(1500)) + jitter_ms;
        tokio::select! {
            _ = inner.master_cancel.cancelled() => return Err("Cancelled".to_string()),
            _ = seek_tok.cancelled() => return Err("Cancelled".to_string()),
            _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
        }
    }
}

struct ActiveReqGuard<'a>(&'a AtomicU32);
impl Drop for ActiveReqGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn spawn_chunk_fetch_progressive(
    inner: Arc<StreamInner>,
    permit: Option<OwnedSemaphorePermit>,
    idx: u64,
    epoch: u64,
    tok: CancellationToken,
    active: Arc<ActiveChunk>,
) {
    let chunk_sz = inner.chunk_size as u64;
    let total = match inner.total_size {
        Some(t) if t > 0 => t,
        _ => return,
    };
    let start = idx * chunk_sz;
    if start >= total {
        return;
    }
    let end = (start + chunk_sz - 1).min(total - 1);

    shared_runtime().spawn(async move {
        if tok.is_cancelled() || inner.is_cancelled() {
            return;
        }
        inner.active_requests.fetch_add(1, Ordering::Relaxed);
        let _req_guard = ActiveReqGuard(&inner.active_requests);
        let t0 = Instant::now();

        match fetch_range_progressive_from(&inner, idx, start, end, epoch, &tok, &active, 0).await {
            Ok(()) => finalize_active_chunk(&inner, idx, epoch, &active, t0).await,
            Err(err) => fail_active_chunk(&inner, idx, epoch, &tok, err),
        }
        drop(permit);
        inner.prefetch_notify.notify_one();
    });
}

fn finish_initial_chunk_fetch(
    inner: Arc<StreamInner>,
    resp: Response,
    active: Arc<ActiveChunk>,
    tok: CancellationToken,
    open_t0: Instant,
) {
    shared_runtime().spawn(async move {
        inner.active_requests.fetch_add(1, Ordering::Relaxed);
        let _req_guard = ActiveReqGuard(&inner.active_requests);
        let stall_dur = inner.stall_duration();
        let expected = active.expected_len;

        let initial_res =
            stream_response_into_active(&inner, resp, &active, stall_dur, &tok).await;
        match initial_res {
            Ok(()) if active.current_len() >= expected => {
                finalize_active_chunk(&inner, 0, 0, &active, open_t0).await;
                return;
            }
            Err((e, _)) if e == "Cancelled" => {
                fail_active_chunk(&inner, 0, 0, &tok, e);
                return;
            }
            Err((_e, stalled)) => {
                if stalled {
                    inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                }
                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                inner.retries.fetch_add(1, Ordering::Relaxed);
            }
            Ok(()) => {
                inner.reconnects.fetch_add(1, Ordering::Relaxed);
                inner.retries.fetch_add(1, Ordering::Relaxed);
            }
        }

        let end = (expected.saturating_sub(1)) as u64;
        match fetch_range_progressive_from(&inner, 0, 0, end, 0, &tok, &active, 1).await {
            Ok(()) => finalize_active_chunk(&inner, 0, 0, &active, open_t0).await,
            Err(err) => fail_active_chunk(&inner, 0, 0, &tok, err),
        }
    });
}

fn run_prefetch_coordinator(inner: Arc<StreamInner>) {
    let conc = inner.cfg.concurrency.clamp(1, 16);
    if conc == 1 {
        return;
    }
    // Leave one connection slot available for the chunk playback needs now.
    let sem = Arc::new(Semaphore::new(conc - 1));
    let lookahead = inner.prefetch_lookahead();

    // Speculative MP4 moov / MKV Cues tail prefetch right on open
    if inner.cfg.prefetch_tail {
        let csz = inner.chunk_size as u64;
        if let Some(total) = inner.total_size.filter(|total| *total > csz * 2) {
            if let Ok(permit) = Arc::clone(&sem).try_acquire_owned() {
                let last_idx = (total - 1) / csz;
                let start = last_idx * csz;
                let end = (start + csz - 1).min(total - 1);
                let expected = (end - start + 1) as usize;
                let ac = Arc::new(ActiveChunk::new(expected));
                let (epoch, tok) = {
                    let mut g = inner.cache.lock().unwrap();
                    g.in_flight.insert(last_idx);
                    inner
                        .active_chunks
                        .lock()
                        .unwrap()
                        .insert(last_idx, Arc::clone(&ac));
                    (g.epoch, g.seek_cancel.clone())
                };
                spawn_chunk_fetch_progressive(
                    Arc::clone(&inner),
                    Some(permit),
                    last_idx,
                    epoch,
                    tok,
                    ac,
                );
            }
        }
    }

    shared_runtime().spawn(async move {
        let Some(total) = inner.total_size else {
            return;
        };
        let csz = inner.chunk_size as u64;
        let max_chunks = total.div_ceil(csz);

        loop {
            if inner.is_cancelled() {
                break;
            }

            // Give chunk 0 exclusive startup bandwidth for its first 64 KiB so
            // lookahead connections do not starve Time-to-First-Frame.
            let wait_chunk0 = {
                let _g = inner.cache.lock().unwrap();
                let acs = inner.active_chunks.lock().unwrap();
                acs.get(&0).is_some_and(|ac| ac.current_len() < 64 * 1024)
            };
            if wait_chunk0 {
                tokio::select! {
                    _ = inner.master_cancel.cancelled() => break,
                    _ = inner.chunk_notify.notified() => {}
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {}
                }
                continue;
            }

            let dl = inner.bytes_downloaded.load(Ordering::Relaxed);
            let cur_lookahead = if dl < csz { lookahead.min(2) } else { lookahead };
            let mut to_fetch = Vec::new();
            let (epoch, tok) = {
                let mut g = inner.cache.lock().unwrap();
                let mut acs = inner.active_chunks.lock().unwrap();
                let cur_idx = inner.read_pos.load(Ordering::Acquire) / csz;
                g.chunk_errors.retain(|&idx, _| idx >= cur_idx && idx <= cur_idx + lookahead);
                for offset in 0..=cur_lookahead {
                    let idx = cur_idx + offset;
                    if idx >= max_chunks {
                        break;
                    }
                    if !g.contains(idx) && !g.in_flight.contains(&idx) &&
                        !g.chunk_errors.contains_key(&idx)
                    {
                        let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                            break;
                        };
                        let start = idx * csz;
                        let end = (start + csz - 1).min(total - 1);
                        let expected = (end - start + 1) as usize;
                        let ac = Arc::new(ActiveChunk::new(expected));
                        g.in_flight.insert(idx);
                        acs.insert(idx, Arc::clone(&ac));
                        to_fetch.push((idx, ac, permit));
                    }
                }
                (g.epoch, g.seek_cancel.clone())
            };

            for (idx, ac, permit) in to_fetch {
                spawn_chunk_fetch_progressive(
                    Arc::clone(&inner),
                    Some(permit),
                    idx,
                    epoch,
                    tok.clone(),
                    ac,
                );
            }

            tokio::select! {
                _ = inner.master_cancel.cancelled() => break,
                _ = inner.prefetch_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }
    });
}

fn run_sequential_pump(inner: Arc<StreamInner>, mut resp: Response) {
    shared_runtime().spawn(async move {
        let _guard = ActiveReqGuard(&inner.active_requests);
        let stall_dur = inner.stall_duration();
        let mut reconnect_attempts = 0u32;
        let max_reconnects = 8u32;
        let mut refreshes_used = 0u32;
        let mut skip_prefix: u64 = 0;

        loop {
            if inner.is_cancelled() {
                break;
            }

            let next = tokio::select! {
                _ = inner.master_cancel.cancelled() => break,
                res = tokio::time::timeout(stall_dur, resp.chunk()) => res,
            };

            let disconnect_reason = match next {
                Ok(Ok(Some(chunk))) => {
                    reconnect_attempts = 0;
                    let skip = (chunk.len() as u64).min(skip_prefix) as usize;
                    skip_prefix -= skip as u64;
                    inner.append_sequential_bytes(&chunk[skip..]).await;
                    continue;
                }
                Ok(Ok(None)) => {
                    let dl = inner.downloaded_end.load(Ordering::Acquire);
                    match inner.total_size {
                        Some(tot) if dl < tot => {
                            format!("Premature EOF from server ({dl}/{tot} bytes)")
                        }
                        _ => {
                            let evicted = inner.flush_sequential_tail();
                            flush_spills_async(Arc::clone(&inner), evicted).await;
                            inner.verified_eof.store(true, Ordering::Release);
                            inner.chunk_notify.notify_waiters();
                            break;
                        }
                    }
                }
                Ok(Err(e)) => {
                    if e.is_timeout() {
                        inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                    }
                    format!("Stream read error: {e}")
                }
                Err(_) => {
                    inner.stall_recoveries.fetch_add(1, Ordering::Relaxed);
                    format!("Sequential stream stalled for {:?}", stall_dur)
                }
            };

            // Auto-reconnect from downloaded_end without emitting false EOF!
            reconnect_attempts += 1;
            if reconnect_attempts > max_reconnects {
                *inner.fatal_error.lock().unwrap() = Some(format!(
                    "{disconnect_reason} (gave up after {max_reconnects} reconnects)"
                ));
                inner.chunk_notify.notify_waiters();
                break;
            }

            inner.reconnects.fetch_add(1, Ordering::Relaxed);
            inner.retries.fetch_add(1, Ordering::Relaxed);
            let backoff_ms = (100u64 << (reconnect_attempts - 1).min(4)).min(1500);
            tokio::select! {
                _ = inner.master_cancel.cancelled() => break,
                _ = tokio::time::sleep(Duration::from_millis(backoff_ms)) => {}
            }

            let resume_at = inner.downloaded_end.load(Ordering::Acquire);
            let req_url = inner.current_url();
            let client = inner.current_client();
            let mut req = client.get(&req_url).header(ACCEPT_ENCODING, "identity");
            if resume_at > 0 {
                req = req.header(RANGE, format!("bytes={resume_at}-"));
                if let Some(etag) = inner.current_etag() {
                    if let Ok(val) = reqwest::header::HeaderValue::from_str(&etag) {
                        req = req.header(IF_RANGE, val);
                    }
                }
            }

            let re_res = tokio::select! {
                _ = inner.master_cancel.cancelled() => break,
                r = req.send() => r,
            };

            match re_res {
                Ok(new_resp) => {
                    let st = new_resp.status();
                    if st == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                        *inner.fatal_error.lock().unwrap() = Some(
                            "HTTP 407 Proxy Authentication Required on sequential reconnect"
                                .to_string(),
                        );
                        inner.chunk_notify.notify_waiters();
                        break;
                    } else if st == StatusCode::PARTIAL_CONTENT {
                        let cr_start = new_resp
                            .headers()
                            .get(CONTENT_RANGE)
                            .and_then(|v| v.to_str().ok())
                            .and_then(parse_content_range)
                            .and_then(|c| c.start);
                        if is_response_compressed(new_resp.headers()) {
                            continue;
                        }
                        match cr_start {
                            Some(s) if s == resume_at => {
                                skip_prefix = 0;
                                resp = new_resp;
                            }
                            Some(0) if resume_at <= 32 * 1024 * 1024 => {
                                skip_prefix = resume_at;
                                resp = new_resp;
                            }
                            None => {
                                skip_prefix = 0;
                                resp = new_resp;
                            }
                            Some(_) => {
                                // Mismatched range start from proxy: retry
                                continue;
                            }
                        }
                    } else if st == StatusCode::OK {
                        if resume_at <= 32 * 1024 * 1024 {
                            skip_prefix = resume_at;
                            resp = new_resp;
                        } else {
                            *inner.fatal_error.lock().unwrap() =
                                Some("Server refused Range on reconnect past 32 MiB".to_string());
                            inner.chunk_notify.notify_waiters();
                            break;
                        }
                    } else if is_url_expired_status(st) && refreshes_used < 2 {
                        if inner.try_refresh_url(st.as_u16()).is_some() {
                            refreshes_used += 1;
                            reconnect_attempts = reconnect_attempts.saturating_sub(1);
                            continue;
                        }
                        *inner.fatal_error.lock().unwrap() =
                            Some(format!("HTTP {st} on sequential reconnect"));
                        inner.chunk_notify.notify_waiters();
                        break;
                    } else if !is_retryable_status(st) {
                        *inner.fatal_error.lock().unwrap() =
                            Some(format!("HTTP {st} on sequential reconnect"));
                        inner.chunk_notify.notify_waiters();
                        break;
                    }
                }
                Err(_) => {
                    // Loop to retry reconnect
                }
            }
        }
    });
}

impl FastHttpStream {
    pub fn open(url: &str, mut cfg: NetClientConfig) -> Result<Self, String> {
        let mut client = build_http_client(&cfg)?;
        let chunk_size = cfg.chunk_size.clamp(16 * 1024, 8 * 1024 * 1024);
        let cancel = CancellationToken::new();
        let mut active_url = url.to_string();
        let mut refreshes_used = 0u32;
        let proxied = has_active_proxy(&cfg);

        let (mut resp, first_chunk_elapsed) = {
            let mut attempt = 0u32;
            let max_open_attempts = 3u32;
            loop {
                attempt += 1;
                let range_end = chunk_size.saturating_sub(1);
                let send_res = shared_runtime().block_on(async {
                    let t0 = Instant::now();
                    let r = client
                        .get(&active_url)
                        .header(ACCEPT_ENCODING, "identity")
                        .header(RANGE, format!("bytes=0-{range_end}"))
                        .send()
                        .await;
                    (r, t0)
                });
                match send_res {
                    (Ok(r), t0) => {
                        let st = r.status();
                        if st == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                            return Err(format!(
                                "HTTP 407 Proxy Authentication Required opening {active_url} — check proxy credentials"
                            ));
                        }
                        if is_url_expired_status(st) && refreshes_used < 2 {
                            if let Some(ref refresher) = cfg.url_refresher {
                                if let Some(fresh) = refresher(&active_url, st.as_u16()) {
                                    if !fresh.is_empty() {
                                        active_url = fresh;
                                        refreshes_used += 1;
                                        continue;
                                    }
                                }
                            }
                        }
                        if is_retryable_status(st) && attempt < max_open_attempts {
                            let backoff = Duration::from_millis(150 * u64::from(attempt));
                            shared_runtime().block_on(async { tokio::time::sleep(backoff).await });
                            continue;
                        }
                        break (r, t0);
                    }
                    (Err(e), _) => {
                        if proxied && !cfg.proxy_http1_only {
                            log::debug!(
                                "Proxy HTTP open error ({e}), switching client to HTTP/1.1 fallback"
                            );
                            cfg.proxy_http1_only = true;
                            client = build_http_client(&cfg)?;
                            continue;
                        }
                        if attempt < max_open_attempts {
                            let backoff = Duration::from_millis(150 * u64::from(attempt));
                            shared_runtime().block_on(async { tokio::time::sleep(backoff).await });
                            continue;
                        }
                        return Err(format!("HTTP GET {active_url} failed: {e}"));
                    }
                }
            }
        };

        // Pin post-redirect final URL immediately (Media3 / hls.js pattern) so subsequent
        // range chunks do not bounce across geo-CDN redirectors or expiring tokens.
        let redirected_url = resp.url().as_str().to_string();
        if !redirected_url.is_empty() {
            active_url = redirected_url;
        }

        if matches!(
            resp.status(),
            StatusCode::RANGE_NOT_SATISFIABLE
                | StatusCode::BAD_REQUEST
                | StatusCode::NOT_IMPLEMENTED
        ) {
            resp = shared_runtime().block_on(async {
                client
                    .get(&active_url)
                    .header(ACCEPT_ENCODING, "identity")
                    .send()
                    .await
                    .map_err(|e| format!("HTTP GET (no-range fallback) {active_url} failed: {e}"))
            })?;
            let rurl = resp.url().as_str().to_string();
            if !rurl.is_empty() {
                active_url = rurl;
            }
        }

        if resp.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
            return Err(format!(
                "HTTP 407 Proxy Authentication Required opening {active_url} — check proxy credentials"
            ));
        }

        let mut status = resp.status();
        if !status.is_success() {
            return Err(format!("HTTP error status {status} opening {active_url}"));
        }

        let mut parsed_cr = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range);
        let mut is_compressed = is_response_compressed(resp.headers());

        // CRITICAL PROXY FIX: If a proxy returned 206 Partial Content WITHOUT a valid known
        // total size (`bytes 0-1048575/*` or stripped Content-Range), with start != 0, or with
        // unexpected compression, DO NOT truncate the file at 1 MiB — re-open with an unbounded
        // GET so the full media streams sequentially and preserves exact length.
        if status == StatusCode::PARTIAL_CONTENT {
            let valid_seekable_206 = !is_compressed
                && parsed_cr
                    .map(|c| c.total.is_some() && c.start == Some(0))
                    .unwrap_or(false);
            if !valid_seekable_206 {
                drop(resp);
                resp = shared_runtime().block_on(async {
                    client
                        .get(&active_url)
                        .header(ACCEPT_ENCODING, "identity")
                        .send()
                        .await
                        .map_err(|e| {
                            format!("HTTP GET (unbounded fallback after incomplete 206) {active_url} failed: {e}")
                        })
                })?;
                let rurl = resp.url().as_str().to_string();
                if !rurl.is_empty() {
                    active_url = rurl;
                }
                if resp.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED {
                    return Err(format!(
                        "HTTP 407 Proxy Authentication Required opening {active_url}"
                    ));
                }
                status = resp.status();
                if !status.is_success() {
                    return Err(format!("HTTP error status {status} opening {active_url}"));
                }
                parsed_cr = resp
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range);
                is_compressed = is_response_compressed(resp.headers());
            }
        }

        let mime_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.split(';').next().unwrap_or(s).trim().to_string());

        let etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .and_then(strong_etag_only);

        let total_from_range = if status == StatusCode::PARTIAL_CONTENT {
            parsed_cr.and_then(|c| c.total)
        } else {
            None
        };
        let raw_content_length = resp
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok());
        // Media3 rule: if compressed (e.g. server ignored Accept-Encoding: identity),
        // Content-Length is the compressed wire length, NOT uncompressed media bytes.
        let sequential_total_size = if is_compressed {
            None
        } else {
            reconcile_content_length(raw_content_length, parsed_cr.as_ref())
        };

        let seek_cancel = cancel.child_token();

        if status == StatusCode::PARTIAL_CONTENT {
            if let Some(total) = total_from_range {
                let stall_dur = Duration::from_secs_f64(
                    if cfg.stall_timeout_secs > 0.1 {
                        cfg.stall_timeout_secs
                    } else {
                        8.0
                    },
                );
                let expected_len = (chunk_size as u64).min(total) as usize;
                let first_opt = shared_runtime()
                    .block_on(read_first_packet(
                        &mut resp,
                        expected_len,
                        stall_dur,
                        &cancel,
                        &seek_cancel,
                    ))
                    .map_err(|(e, _)| format!("Failed reading initial HTTP range chunk: {e}"))?;
                let first_pkt = first_opt.unwrap_or_default();
                let first_len = first_pkt.len();

                let mut cache = SparseSpoolCache::new(
                    cfg.max_cache_bytes,
                    chunk_size,
                    cfg.disk_cache_mode,
                    seek_cancel.clone(),
                );
                let disk_spool = Arc::new(DiskSpoolHandle::new(
                    cfg.disk_cache_dir.clone(),
                    cfg.max_disk_cache_bytes,
                ));
                let mut active_chunks = HashMap::new();
                let mut chunk0_active: Option<Arc<ActiveChunk>> = None;

                if first_len >= expected_len || total == 0 {
                    cache.insert_initial(0u64, Bytes::from(first_pkt));
                } else {
                    let ac = Arc::new(ActiveChunk::new(expected_len));
                    {
                        let mut buf = ac.data.lock().unwrap();
                        buf.extend_from_slice(&first_pkt);
                    }
                    cache.in_flight.insert(0u64);
                    active_chunks.insert(0u64, Arc::clone(&ac));
                    chunk0_active = Some(ac);
                }

                let inner = Arc::new(StreamInner {
                    url: RwLock::new(active_url),
                    etag: RwLock::new(etag),
                    client: RwLock::new(client),
                    cfg,
                    chunk_size,
                    total_size: Some(total),
                    seekable: true,
                    is_sequential: false,
                    mime_type,
                    read_pos: AtomicU64::new(0),
                    downloaded_end: AtomicU64::new(total),
                    verified_eof: AtomicBool::new(true),
                    bytes_downloaded: AtomicU64::new(first_len as u64),
                    cache_hits: AtomicU64::new(0),
                    ewma_bps: AtomicU64::new(0),
                    active_requests: AtomicU32::new(0),
                    retries: AtomicU32::new(0),
                    reconnects: AtomicU32::new(0),
                    stall_recoveries: AtomicU32::new(0),
                    url_refreshes: AtomicU32::new(refreshes_used),
                    seeks: AtomicU32::new(0),
                    closed: AtomicBool::new(false),
                    master_cancel: cancel,
                    cache: Mutex::new(cache),
                    active_chunks: Mutex::new(active_chunks),
                    disk_spool,
                    seq_tail: Mutex::new((0, Vec::new())),
                    fatal_error: Mutex::new(None),
                    chunk_notify: Notify::new(),
                    prefetch_notify: Notify::new(),
                });
                if let Some(ac0) = chunk0_active {
                    finish_initial_chunk_fetch(
                        Arc::clone(&inner),
                        resp,
                        ac0,
                        seek_cancel,
                        first_chunk_elapsed,
                    );
                } else {
                    inner.record_bandwidth(first_len, first_chunk_elapsed.elapsed());
                }
                run_prefetch_coordinator(Arc::clone(&inner));
                return Ok(Self { inner });
            }
        }

        // Progressive / unseekable stream (200 OK or unknown Content-Range total):
        // Uses unified SparseSpoolCache (with DiskCacheMode::Auto spilling) so ALL
        // previously downloaded bytes remain locally seekable via `seek()`!
        let disk_spool = Arc::new(DiskSpoolHandle::new(
            cfg.disk_cache_dir.clone(),
            cfg.max_disk_cache_bytes,
        ));
        let cache = SparseSpoolCache::new(
            cfg.max_cache_bytes,
            chunk_size,
            cfg.disk_cache_mode,
            seek_cancel,
        );

        let inner = Arc::new(StreamInner {
            url: RwLock::new(active_url),
            etag: RwLock::new(etag),
            client: RwLock::new(client),
            cfg,
            chunk_size,
            total_size: sequential_total_size,
            seekable: false,
            is_sequential: true,
            mime_type,
            read_pos: AtomicU64::new(0),
            downloaded_end: AtomicU64::new(0),
            verified_eof: AtomicBool::new(false),
            bytes_downloaded: AtomicU64::new(0),
            cache_hits: AtomicU64::new(0),
            ewma_bps: AtomicU64::new(0),
            active_requests: AtomicU32::new(1),
            retries: AtomicU32::new(0),
            reconnects: AtomicU32::new(0),
            stall_recoveries: AtomicU32::new(0),
            url_refreshes: AtomicU32::new(refreshes_used),
            seeks: AtomicU32::new(0),
            closed: AtomicBool::new(false),
            master_cancel: cancel,
            cache: Mutex::new(cache),
            active_chunks: Mutex::new(HashMap::new()),
            disk_spool,
            seq_tail: Mutex::new((0, Vec::new())),
            fatal_error: Mutex::new(None),
            chunk_notify: Notify::new(),
            prefetch_notify: Notify::new(),
        });

        run_sequential_pump(Arc::clone(&inner), resp);
        Ok(Self { inner })
    }

    pub fn read(&self, out: &mut [u8]) -> Result<usize, String> {
        self.read_interruptible(out, None)
    }

    pub(crate) fn read_interruptible(
        &self,
        out: &mut [u8],
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<usize, String> {
        if self.inner.is_sequential {
            self.read_sequential(out, interrupt)
        } else {
            self.read_range(out, interrupt)
        }
    }

    fn read_sequential(
        &self,
        out: &mut [u8],
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<usize, String> {
        let inner = &self.inner;
        let csz = inner.chunk_size as u64;
        let mut total_copied = 0usize;

        while total_copied < out.len() {
            let stop_reason = if inner.is_cancelled() {
                Some("Cancelled")
            } else if interrupt.is_some_and(|check| check()) {
                Some("Interrupted")
            } else {
                None
            };
            if let Some(reason) = stop_reason {
                return if total_copied > 0 {
                    Ok(total_copied)
                } else {
                    Err(reason.to_string())
                };
            }
            let pos = inner.read_pos.load(Ordering::Acquire);
            let dl_end = inner.downloaded_end.load(Ordering::Acquire);
            let is_eof = inner.verified_eof.load(Ordering::Acquire);

            if pos >= dl_end {
                if total_copied > 0 {
                    break;
                }
                if let Some(err) = inner.fatal_error.lock().unwrap().clone() {
                    return Err(err);
                }
                if is_eof {
                    return Ok(0);
                }
                shared_runtime().block_on(async {
                    let notified = inner.chunk_notify.notified();
                    if inner.downloaded_end.load(Ordering::Acquire) > pos
                        || inner.verified_eof.load(Ordering::Acquire)
                        || inner.is_cancelled()
                        || inner.fatal_error.lock().unwrap().is_some()
                    {
                        return;
                    }
                    tokio::select! {
                        _ = inner.master_cancel.cancelled() => {},
                        _ = notified => {},
                        _ = tokio::time::sleep(Duration::from_millis(25)) => {},
                    }
                });
                continue;
            }

            let idx = pos / csz;
            let off = (pos % csz) as usize;

            if let Some(chunk) = inner.read_seq_chunk_or_tail(inner, idx) {
                if off < chunk.len() {
                    inner.cache_hits.fetch_add(1, Ordering::Relaxed);
                    let avail = chunk.len() - off;
                    let n = avail.min(out.len() - total_copied);
                    out[total_copied..total_copied + n].copy_from_slice(&chunk[off..off + n]);
                    total_copied += n;
                    inner.read_pos.fetch_add(n as u64, Ordering::Release);
                    inner.prefetch_notify.notify_one();
                    continue;
                }
            }

            if total_copied > 0 {
                break;
            }
            return Err(format!(
                "Sequential cache evicted byte offset {pos} (enable disk cache to seek further back)"
            ));
        }

        Ok(total_copied)
    }

    fn read_range(
        &self,
        out: &mut [u8],
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<usize, String> {
        let inner = &self.inner;
        let total = inner.total_size.unwrap_or(0);
        let csz = inner.chunk_size as u64;
        let mut total_copied = 0usize;

        while total_copied < out.len() {
            let stop_reason = if inner.is_cancelled() {
                Some("Cancelled")
            } else if interrupt.is_some_and(|check| check()) {
                Some("Interrupted")
            } else {
                None
            };
            if let Some(reason) = stop_reason {
                return if total_copied > 0 {
                    Ok(total_copied)
                } else {
                    Err(reason.to_string())
                };
            }
            let pos = inner.read_pos.load(Ordering::Acquire);
            if pos >= total {
                break;
            }
            let idx = pos / csz;
            let off = (pos % csz) as usize;

            enum CacheLookup {
                Ram(Bytes),
                ActiveCopied(usize),
                ActivePending,
                OnDisk,
                Miss,
            }

            let lookup = {
                let g = inner.cache.lock().unwrap();
                if let Some(b) = g.get_ram_or_pending(idx) {
                    CacheLookup::Ram(b)
                } else if let Some(ac) = inner.active_chunks.lock().unwrap().get(&idx) {
                    let buf = ac.data.lock().unwrap();
                    if off < buf.len() {
                        let avail = buf.len() - off;
                        let n = avail.min(out.len() - total_copied);
                        out[total_copied..total_copied + n].copy_from_slice(&buf[off..off + n]);
                        CacheLookup::ActiveCopied(n)
                    } else {
                        CacheLookup::ActivePending
                    }
                } else if g.has_on_disk(idx) {
                    CacheLookup::OnDisk
                } else {
                    CacheLookup::Miss
                }
            };

            match lookup {
                CacheLookup::Ram(chunk) => {
                    inner.cache_hits.fetch_add(1, Ordering::Relaxed);
                    if off < chunk.len() {
                        let avail = chunk.len() - off;
                        let n = avail.min(out.len() - total_copied);
                        out[total_copied..total_copied + n].copy_from_slice(&chunk[off..off + n]);
                        total_copied += n;
                        inner.read_pos.fetch_add(n as u64, Ordering::Release);
                        inner.prefetch_notify.notify_one();
                    } else {
                        break;
                    }
                    continue;
                }
                CacheLookup::ActiveCopied(n) => {
                    total_copied += n;
                    inner.read_pos.fetch_add(n as u64, Ordering::Release);
                    inner.prefetch_notify.notify_one();
                    continue;
                }
                CacheLookup::OnDisk => {
                    if let Some(chunk) = inner.disk_spool.read_chunk(idx) {
                        let evicted = {
                            let mut g = inner.cache.lock().unwrap();
                            g.insert_ram_only(idx, chunk.clone(), idx, false)
                        };
                        spawn_spill_flush(inner, evicted);
                        inner.cache_hits.fetch_add(1, Ordering::Relaxed);
                        if off < chunk.len() {
                            let avail = chunk.len() - off;
                            let n = avail.min(out.len() - total_copied);
                            out[total_copied..total_copied + n]
                                .copy_from_slice(&chunk[off..off + n]);
                            total_copied += n;
                            inner.read_pos.fetch_add(n as u64, Ordering::Release);
                            inner.prefetch_notify.notify_one();
                        } else {
                            break;
                        }
                        continue;
                    }
                    inner.cache.lock().unwrap().forget_disk_chunk(idx, total);
                }
                CacheLookup::ActivePending | CacheLookup::Miss => {}
            }

            if total_copied > 0 {
                inner.prefetch_notify.notify_one();
                break;
            }

            {
                let mut g = inner.cache.lock().unwrap();
                if let Some(error) = g.chunk_errors.get(&idx) {
                    return Err(error.clone());
                }
                if !g.contains(idx) && !g.in_flight.contains(&idx) {
                    let start = idx * csz;
                    let end = (start + csz - 1).min(total - 1);
                    let expected = (end - start + 1) as usize;
                    let ac = Arc::new(ActiveChunk::new(expected));
                    g.in_flight.insert(idx);
                    inner
                        .active_chunks
                        .lock()
                        .unwrap()
                        .insert(idx, Arc::clone(&ac));
                    let epoch = g.epoch;
                    let tok = g.seek_cancel.clone();
                    drop(g);
                    spawn_chunk_fetch_progressive(
                        Arc::clone(inner),
                        None,
                        idx,
                        epoch,
                        tok,
                        ac,
                    );
                }
            }
            inner.prefetch_notify.notify_one();

            shared_runtime().block_on(async {
                let notified = inner.chunk_notify.notified();
                {
                    let g = inner.cache.lock().unwrap();
                    let active_ready = inner
                        .active_chunks
                        .lock()
                        .unwrap()
                        .get(&idx)
                        .is_some_and(|ac| ac.data.lock().unwrap().len() > off);
                    if g.contains(idx)
                        || active_ready
                        || inner.is_cancelled()
                        || g.chunk_errors.contains_key(&idx)
                    {
                        return;
                    }
                }
                tokio::select! {
                    _ = inner.master_cancel.cancelled() => {},
                    _ = notified => {},
                    _ = tokio::time::sleep(Duration::from_millis(25)) => {},
                }
            });
        }

        Ok(total_copied)
    }

    pub fn seek(&self, pos: u64) -> Result<u64, String> {
        let inner = &self.inner;
        if inner.is_sequential {
            let tail = inner.seq_tail.lock().unwrap();
            let cache = inner.cache.lock().unwrap();
            let (start, end) = inner.buffered_range(&cache, Some(&tail));
            if pos >= start && pos <= end &&
                (end > start || pos == inner.downloaded_end.load(Ordering::Acquire))
            {
                inner.seeks.fetch_add(1, Ordering::Relaxed);
                inner.read_pos.store(pos, Ordering::Release);
                inner.prefetch_notify.notify_one();
                return Ok(pos);
            }
            return Err(format!(
                "Sequential stream cannot seek outside cached range [{start}, {end}] (requested {pos})"
            ));
        }

        if !inner.seekable {
            return Err("Stream does not support seeking".to_string());
        }
        let total = inner.total_size.unwrap_or(0);
        let clamped = pos.min(total);
        let csz = inner.chunk_size as u64;
        let target_idx = clamped / csz;

        let mut g = inner.cache.lock().unwrap();
        inner.seeks.fetch_add(1, Ordering::Relaxed);
        let old_idx = inner.read_pos.swap(clamped, Ordering::AcqRel) / csz;
        g.chunk_errors.clear();
        let need_cancel_inflight = !g.in_flight.contains(&target_idx) &&
            (!g.contains(target_idx) || old_idx.abs_diff(target_idx) > inner.prefetch_lookahead());
        if need_cancel_inflight {
            g.seek_cancel.cancel();
            g.seek_cancel = inner.master_cancel.child_token();
            g.epoch = g.epoch.wrapping_add(1);
            g.in_flight.clear();
            inner.active_chunks.lock().unwrap().clear();
        }
        drop(g);
        inner.chunk_notify.notify_waiters();
        inner.prefetch_notify.notify_one();
        Ok(clamped)
    }

    pub fn update_url(&self, new_url: &str) {
        if new_url.is_empty() {
            return;
        }
        *self.inner.url.write().unwrap() = new_url.to_string();
        self.inner.url_refreshes.fetch_add(1, Ordering::Relaxed);
        self.inner.cache.lock().unwrap().chunk_errors.clear();
        self.inner.chunk_notify.notify_waiters();
        self.inner.prefetch_notify.notify_one();
    }

    pub fn cached_range(&self) -> (u64, u64) {
        let tail = self.inner.is_sequential.then(|| self.inner.seq_tail.lock().unwrap());
        let cache = self.inner.cache.lock().unwrap();
        self.inner.buffered_range(&cache, tail.as_deref())
    }

    pub fn size(&self) -> Option<u64> {
        self.inner.total_size
    }

    pub fn is_seekable(&self) -> bool {
        self.inner.seekable
    }

    pub fn is_sequential_seekable(&self) -> bool {
        self.inner.is_sequential
    }

    pub fn mime_type(&self) -> Option<&str> {
        self.inner.mime_type.as_deref()
    }

    pub fn cancel(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.master_cancel.cancel();
        self.inner.chunk_notify.notify_waiters();
        self.inner.prefetch_notify.notify_waiters();
    }

    pub fn stats(&self) -> StreamStats {
        let tail = self.inner.is_sequential.then(|| self.inner.seq_tail.lock().unwrap());
        let g = self.inner.cache.lock().unwrap();
        let ram_bytes = g.ram_bytes() + tail.as_ref().map_or(0, |tail| tail.1.len() as u64);
        let disk_bytes = g.disk_bytes();
        let (rstart, rend) = self.inner.buffered_range(&g, tail.as_deref());
        drop(g);
        drop(tail);

        StreamStats {
            bytes_downloaded: self.inner.bytes_downloaded.load(Ordering::Relaxed),
            cache_hits: self.inner.cache_hits.load(Ordering::Relaxed),
            bandwidth_bps: self.inner.ewma_bps.load(Ordering::Relaxed),
            active_requests: self.inner.active_requests.load(Ordering::Relaxed),
            retries: self.inner.retries.load(Ordering::Relaxed),
            seeks: self.inner.seeks.load(Ordering::Relaxed),
            cached_ram_bytes: ram_bytes,
            cached_disk_bytes: disk_bytes,
            cached_range_start: rstart,
            cached_range_end: rend,
            reconnects: self.inner.reconnects.load(Ordering::Relaxed),
            stall_recoveries: self.inner.stall_recoveries.load(Ordering::Relaxed),
            url_refreshes: self.inner.url_refreshes.load(Ordering::Relaxed),
            is_sequential_seekable: self.inner.is_sequential,
        }
    }
}

impl Drop for FastHttpStream {
    fn drop(&mut self) {
        self.cancel();
    }
}
