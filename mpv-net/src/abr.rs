use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::RANGE;
use reqwest::{Client, Response, StatusCode};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::client::{
    build_http_client, global_estimated_bps, record_global_bandwidth, shared_runtime,
    NetClientConfig, UrlRefresher,
};
use crate::http_stream::StreamStats;
use crate::manifest::{parse_dash, parse_hls, MediaSegment, ParsedManifest, VariantStream};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbrMode {
    Auto,
    MaxHeight(u32),
    MaxBitrate(u64),
    ManualVariant(usize),
}

/// Dual-EWMA throughput estimator + BOLA-inspired buffer hysteresis controller.
pub struct AbrController {
    fast_bps: f64,
    slow_bps: f64,
    last_switch_seq: u64,
}

impl AbrController {
    pub fn new() -> Self {
        Self {
            fast_bps: 0.0,
            slow_bps: 0.0,
            last_switch_seq: 0,
        }
    }

    pub fn record_sample(&mut self, bytes: usize, elapsed: Duration) {
        if bytes < 4096 {
            return;
        }
        let secs = elapsed.as_secs_f64().max(0.001);
        let bps = (bytes as f64) * 8.0 / secs;
        if self.fast_bps == 0.0 {
            self.fast_bps = bps;
            self.slow_bps = bps;
        } else {
            self.fast_bps = self.fast_bps * 0.55 + bps * 0.45;
            self.slow_bps = self.slow_bps * 0.85 + bps * 0.15;
        }
    }

    pub fn estimated_bps(&self) -> u64 {
        self.fast_bps.min(self.slow_bps).max(0.0) as u64
    }

    pub fn select_variant(
        &mut self,
        variants: &[VariantStream],
        cur_idx: usize,
        buffer_ratio: f64,
        mode: AbrMode,
        seq: u64,
    ) -> usize {
        if variants.is_empty() {
            return 0;
        }
        let max_idx = variants.len() - 1;
        if let AbrMode::ManualVariant(idx) = mode {
            return idx.min(max_idx);
        }

        let eligible = |v: &VariantStream| -> bool {
            match mode {
                AbrMode::MaxHeight(h) => v.height == 0 || v.height <= h,
                AbrMode::MaxBitrate(b) => v.bandwidth_bps <= b,
                _ => true,
            }
        };

        if self.fast_bps <= 0.0 {
            let start = variants
                .iter()
                .enumerate()
                .filter(|(_, v)| eligible(v))
                .map(|(i, _)| i)
                .next()
                .unwrap_or(0);
            return start;
        }

        let margin = if buffer_ratio < 0.35 {
            0.55
        } else if buffer_ratio > 0.70 {
            0.90
        } else {
            0.78
        };
        let safe_bps = self.fast_bps.min(self.slow_bps) * margin;

        let mut target = variants
            .iter()
            .enumerate()
            .filter(|(_, v)| eligible(v) && (v.bandwidth_bps as f64) <= safe_bps)
            .map(|(i, _)| i)
            .last()
            .unwrap_or_else(|| {
                variants
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| eligible(v))
                    .map(|(i, _)| i)
                    .next()
                    .unwrap_or(0)
            });

        if target > cur_idx && seq <= self.last_switch_seq {
            target = cur_idx;
        } else if target != cur_idx {
            self.last_switch_seq = seq;
        }
        target
    }
}

struct ReadyChunk {
    epoch: u64,
    data: Bytes,
    is_eof: bool,
}

type SegCacheKey = (String, Option<(u64, u64)>);

struct SegLruCache {
    order: VecDeque<SegCacheKey>,
    map: HashMap<SegCacheKey, Bytes>,
    total_bytes: usize,
    max_bytes: usize,
}

impl SegLruCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            order: VecDeque::new(),
            map: HashMap::new(),
            total_bytes: 0,
            max_bytes,
        }
    }

    fn contains(&self, key: &SegCacheKey) -> bool {
        self.map.contains_key(key)
    }

    fn get(&mut self, key: &SegCacheKey) -> Option<Bytes> {
        let val = self.map.get(key)?.clone();
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
        Some(val)
    }

    fn insert(&mut self, key: SegCacheKey, data: Bytes) {
        const MAX_SINGLE_SEG: usize = 8 * 1024 * 1024;
        if data.is_empty() || data.len() > MAX_SINGLE_SEG || data.len() > self.max_bytes {
            return;
        }
        if let Some(old) = self.map.insert(key.clone(), data.clone()) {
            self.total_bytes = self.total_bytes.saturating_sub(old.len());
            if let Some(pos) = self.order.iter().position(|k| k == &key) {
                self.order.remove(pos);
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(data.len());
        self.order.push_back(key);
        while self.total_bytes > self.max_bytes {
            let Some(evict) = self.order.pop_front() else {
                break;
            };
            if let Some(rem) = self.map.remove(&evict) {
                self.total_bytes = self.total_bytes.saturating_sub(rem.len());
            }
        }
    }
}

pub struct AbrStream {
    variants_meta: Vec<VariantStream>,
    starts_live: Arc<RwLock<Vec<Vec<f64>>>>,
    total_duration: f64,
    is_live: bool,
    active_variant: Arc<AtomicI32>,
    forced_variant: Arc<AtomicI32>,
    bytes_downloaded: Arc<AtomicU64>,
    cache_hits: Arc<AtomicU64>,
    ewma_bps: Arc<AtomicU64>,
    retries: Arc<AtomicU32>,
    stall_recoveries: Arc<AtomicU32>,
    url_refreshes: Arc<AtomicU32>,
    seeks: AtomicU32,
    seek_epoch: Arc<AtomicU64>,
    pending_seek: Arc<Mutex<Option<(u64, f64)>>>,
    seek_notify: Arc<Notify>,
    cancel: CancellationToken,
    closed: Arc<AtomicBool>,
    rx: Mutex<mpsc::Receiver<Result<ReadyChunk, String>>>,
    pending: Mutex<Bytes>,
    eof: AtomicBool,
}

async fn read_segment_body(
    mut resp: Response,
    stall_dur: Duration,
    cancel: &CancellationToken,
) -> Result<Bytes, (String, bool)> {
    let cap = resp
        .content_length()
        .map(|n| (n as usize).min(64 * 1024 * 1024))
        .unwrap_or(256 * 1024);
    let mut out = Vec::with_capacity(cap);
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => return Err(("Cancelled".to_string(), false)),
            res = tokio::time::timeout(stall_dur, resp.chunk()) => res,
        };
        match next {
            Err(_) => return Err((format!("Segment read stalled for {:?}", stall_dur), true)),
            Ok(Err(e)) => {
                let is_t = e.is_timeout();
                return Err((format!("Segment body error: {e}"), is_t));
            }
            Ok(Ok(None)) => break,
            Ok(Ok(Some(chunk))) => out.extend_from_slice(&chunk),
        }
    }
    Ok(Bytes::from(out))
}

async fn fetch_url_bytes(
    client: &Client,
    url: &str,
    range: Option<(u64, u64)>,
    cancel: &CancellationToken,
    stall_dur: Duration,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
) -> Result<(Bytes, Duration), String> {
    let mut active_url = url.to_string();
    let mut attempt = 0u32;
    let mut refreshes_used = 0u32;

    loop {
        if cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }
        attempt += 1;
        let t0 = Instant::now();
        let mut req = client.get(&active_url);
        if let Some((s, e)) = range {
            req = req.header(RANGE, format!("bytes={s}-{e}"));
        }
        let res = tokio::select! {
            _ = cancel.cancelled() => return Err("Cancelled".to_string()),
            r = tokio::time::timeout(stall_dur.max(Duration::from_secs(5)), req.send()) => r,
        };
        match res {
            Err(_) => {
                stall_recoveries.fetch_add(1, Ordering::Relaxed);
                if attempt < 4 {
                    retries.fetch_add(1, Ordering::Relaxed);
                } else {
                    return Err(format!("Segment request stalled ({active_url})"));
                }
            }
            Ok(Ok(resp)) if resp.status().is_success() => {
                match read_segment_body(resp, stall_dur, cancel).await {
                    Ok(b) => return Ok((b, t0.elapsed())),
                    Err((e, _)) if e == "Cancelled" => return Err(e),
                    Err((e, stalled)) => {
                        if stalled {
                            stall_recoveries.fetch_add(1, Ordering::Relaxed);
                        }
                        if attempt < 4 {
                            retries.fetch_add(1, Ordering::Relaxed);
                            log::debug!("Retrying segment {active_url}: {e}");
                        } else {
                            return Err(format!("Segment error ({active_url}): {e}"));
                        }
                    }
                }
            }
            Ok(Ok(resp))
                if (resp.status() == StatusCode::UNAUTHORIZED
                    || resp.status() == StatusCode::FORBIDDEN
                    || resp.status() == StatusCode::GONE)
                    && refreshes_used < 2 =>
            {
                if let Some(refresher) = url_refresher {
                    if let Some(fresh) = refresher(&active_url, resp.status().as_u16()) {
                        if !fresh.is_empty() {
                            active_url = fresh;
                            url_refreshes.fetch_add(1, Ordering::Relaxed);
                            refreshes_used += 1;
                            continue;
                        }
                    }
                }
                return Err(format!("HTTP {} fetching {active_url}", resp.status()));
            }
            Ok(Ok(resp))
                if attempt < 4
                    && (resp.status().is_server_error() || resp.status().as_u16() == 429) =>
            {
                retries.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Ok(resp)) => return Err(format!("HTTP {} fetching {active_url}", resp.status())),
            Ok(Err(e)) if attempt < 4 => {
                if e.is_timeout() {
                    stall_recoveries.fetch_add(1, Ordering::Relaxed);
                }
                retries.fetch_add(1, Ordering::Relaxed);
                log::debug!("Retrying segment {active_url}: {e}");
            }
            Ok(Err(e)) => return Err(format!("Segment request error ({active_url}): {e}")),
        }
        tokio::select! {
            _ = cancel.cancelled() => return Err("Cancelled".to_string()),
            _ = tokio::time::sleep(Duration::from_millis(120 * u64::from(attempt))) => {}
        }
    }
}

fn compute_segment_starts_for_variant(v: &VariantStream) -> (Vec<f64>, f64) {
    let mut starts = Vec::with_capacity(v.segments.len());
    let mut acc = 0.0f64;
    for s in &v.segments {
        starts.push(acc);
        let d = if s.duration_secs > 0.0 {
            s.duration_secs
        } else if v.target_duration > 0.0 {
            v.target_duration
        } else {
            2.0
        };
        acc += d;
    }
    (starts, acc)
}

fn compute_segment_starts(variants: &[VariantStream]) -> (Vec<Vec<f64>>, f64) {
    let mut all_starts = Vec::with_capacity(variants.len());
    let mut max_dur = 0.0f64;
    for v in variants {
        let (starts, acc) = compute_segment_starts_for_variant(v);
        if acc > max_dur {
            max_dur = acc;
        }
        all_starts.push(starts);
    }
    (all_starts, max_dur)
}

fn find_segment_for_time(starts: &[f64], target_secs: f64) -> usize {
    if starts.is_empty() {
        return 0;
    }
    let idx = starts.partition_point(|&t| t <= target_secs);
    idx.saturating_sub(1).min(starts.len() - 1)
}

fn variant_eligible(v: &VariantStream, mode: AbrMode) -> bool {
    match mode {
        AbrMode::MaxHeight(h) => v.height == 0 || v.height <= h,
        AbrMode::MaxBitrate(b) => v.bandwidth_bps <= b,
        _ => true,
    }
}

fn pick_initial_variant(variants: &[VariantStream], mode: AbrMode) -> usize {
    if variants.is_empty() {
        return 0;
    }
    if let AbrMode::ManualVariant(idx) = mode {
        return idx.min(variants.len() - 1);
    }
    let gbps = global_estimated_bps();
    if gbps > 0 {
        let cap_bps = ((gbps as f64) * 0.5).min(3_500_000.0);
        if let Some(best) = variants
            .iter()
            .enumerate()
            .filter(|(_, v)| variant_eligible(v, mode) && (v.bandwidth_bps as f64) <= cap_bps)
            .map(|(i, _)| i)
            .last()
        {
            return best;
        }
    }
    variants
        .iter()
        .enumerate()
        .filter(|(_, v)| variant_eligible(v, mode))
        .map(|(i, _)| i)
        .next()
        .unwrap_or(0)
}

enum SegStreamOutcome {
    Completed {
        bytes: usize,
        net_dur: Duration,
        cached_data: Option<Bytes>,
    },
    SeekInterrupted,
    Cancelled,
    ChannelClosed,
    Failed(String),
}

struct OpenedSegResp {
    resp: Response,
    active_url: String,
    refreshes_used: u32,
    range_mode: bool,
    skip_prefix: u64,
    open_elapsed: Duration,
}

async fn open_segment_response(
    client: &Client,
    url: &str,
    range: Option<(u64, u64)>,
    resume_offset: usize,
    initial_attempt: u32,
    cancel: &CancellationToken,
    seek_notify: &Notify,
    stall_dur: Duration,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
) -> Result<OpenedSegResp, SegStreamOutcome> {
    let mut active_url = url.to_string();
    let mut attempt = initial_attempt;
    let mut refreshes_used = 0u32;

    loop {
        if cancel.is_cancelled() {
            return Err(SegStreamOutcome::Cancelled);
        }
        attempt += 1;
        let t_send = Instant::now();
        let mut req = client.get(&active_url);
        let mut range_mode = false;
        let skip_prefix;
        if let Some((s, e)) = range {
            let rs = s.saturating_add(resume_offset as u64);
            if rs > e {
                return Err(SegStreamOutcome::Completed {
                    bytes: resume_offset,
                    net_dur: Duration::ZERO,
                    cached_data: None,
                });
            }
            req = req.header(RANGE, format!("bytes={rs}-{e}"));
            range_mode = true;
            skip_prefix = 0;
        } else if resume_offset > 0 {
            req = req.header(RANGE, format!("bytes={resume_offset}-"));
            range_mode = true;
            skip_prefix = resume_offset as u64;
        } else {
            skip_prefix = 0;
        }

        let res = tokio::select! {
            _ = cancel.cancelled() => return Err(SegStreamOutcome::Cancelled),
            _ = seek_notify.notified() => return Err(SegStreamOutcome::SeekInterrupted),
            r = tokio::time::timeout(stall_dur.max(Duration::from_secs(5)), req.send()) => r,
        };

        match res {
            Err(_) => {
                stall_recoveries.fetch_add(1, Ordering::Relaxed);
                if attempt < 4 {
                    retries.fetch_add(1, Ordering::Relaxed);
                } else {
                    return Err(SegStreamOutcome::Failed(format!(
                        "Segment request stalled ({active_url})"
                    )));
                }
            }
            Ok(Ok(resp)) if resp.status().is_success() => {
                let effective_skip =
                    if range_mode && resume_offset > 0 && resp.status() == StatusCode::OK {
                        skip_prefix
                    } else {
                        0
                    };
                return Ok(OpenedSegResp {
                    resp,
                    active_url,
                    refreshes_used,
                    range_mode,
                    skip_prefix: effective_skip,
                    open_elapsed: t_send.elapsed(),
                });
            }
            Ok(Ok(resp))
                if (resp.status() == StatusCode::UNAUTHORIZED
                    || resp.status() == StatusCode::FORBIDDEN
                    || resp.status() == StatusCode::GONE)
                    && refreshes_used < 2 =>
            {
                if let Some(refresher) = url_refresher {
                    if let Some(fresh) = refresher(&active_url, resp.status().as_u16()) {
                        if !fresh.is_empty() {
                            active_url = fresh;
                            url_refreshes.fetch_add(1, Ordering::Relaxed);
                            refreshes_used += 1;
                            continue;
                        }
                    }
                }
                return Err(SegStreamOutcome::Failed(format!(
                    "HTTP {} fetching {active_url}",
                    resp.status()
                )));
            }
            Ok(Ok(resp))
                if attempt < 4
                    && (resp.status().is_server_error() || resp.status().as_u16() == 429) =>
            {
                retries.fetch_add(1, Ordering::Relaxed);
            }
            Ok(Ok(resp)) => {
                return Err(SegStreamOutcome::Failed(format!(
                    "HTTP {} fetching {active_url}",
                    resp.status()
                )));
            }
            Ok(Err(e)) if attempt < 4 => {
                if e.is_timeout() {
                    stall_recoveries.fetch_add(1, Ordering::Relaxed);
                }
                retries.fetch_add(1, Ordering::Relaxed);
                log::debug!("Retrying segment {active_url}: {e}");
            }
            Ok(Err(e)) => {
                return Err(SegStreamOutcome::Failed(format!(
                    "Segment request error ({active_url}): {e}"
                )));
            }
        }

        tokio::select! {
            _ = cancel.cancelled() => return Err(SegStreamOutcome::Cancelled),
            _ = seek_notify.notified() => return Err(SegStreamOutcome::SeekInterrupted),
            _ = tokio::time::sleep(Duration::from_millis(120 * u64::from(attempt))) => {}
        }
    }
}

async fn stream_segment_progressive(
    client: &Client,
    seg: &MediaSegment,
    initial_resp: Option<OpenedSegResp>,
    epoch: u64,
    tx: &mpsc::Sender<Result<ReadyChunk, String>>,
    cancel: &CancellationToken,
    global_cancel: &CancellationToken,
    seek_notify: &Notify,
    stall_dur: Duration,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
    bytes_counter: &AtomicU64,
) -> SegStreamOutcome {
    let mut bytes_sent = 0usize;
    let mut net_dur = Duration::ZERO;
    let mut attempt = 0u32;
    let mut pending_open = initial_resp;
    let mut active_url = seg.url.clone();
    let mut acc: Vec<Bytes> = Vec::new();
    let mut acc_bytes = 0usize;
    let mut acc_capped = false;

    loop {
        if global_cancel.is_cancelled() || cancel.is_cancelled() {
            return SegStreamOutcome::Cancelled;
        }
        let opened = match pending_open.take() {
            Some(o) => o,
            None => match open_segment_response(
                client,
                &active_url,
                seg.byte_range,
                bytes_sent,
                attempt,
                cancel,
                seek_notify,
                stall_dur,
                retries,
                stall_recoveries,
                url_refresher,
                url_refreshes,
            )
            .await
            {
                Ok(o) => o,
                Err(outcome) => return outcome,
            },
        };
        active_url = opened.active_url;
        let _ = opened.refreshes_used;
        let _ = opened.range_mode;
        net_dur += opened.open_elapsed;
        let mut resp = opened.resp;
        let mut skip_rem = opened.skip_prefix;

        attempt += 1;
        let stream_err: Option<(String, bool)>;
        loop {
            let t_chunk = Instant::now();
            let next = tokio::select! {
                _ = global_cancel.cancelled() => return SegStreamOutcome::Cancelled,
                _ = cancel.cancelled() => return SegStreamOutcome::Cancelled,
                _ = seek_notify.notified() => return SegStreamOutcome::SeekInterrupted,
                res = tokio::time::timeout(stall_dur, resp.chunk()) => res,
            };
            net_dur += t_chunk.elapsed();
            match next {
                Err(_) => {
                    stream_err = Some((format!("Segment read stalled for {:?}", stall_dur), true));
                    break;
                }
                Ok(Err(e)) => {
                    let is_t = e.is_timeout();
                    stream_err = Some((format!("Segment body error: {e}"), is_t));
                    break;
                }
                Ok(Ok(None)) => {
                    let cached_data = if !acc_capped && acc_bytes > 0 {
                        if acc.len() == 1 {
                            acc.pop()
                        } else {
                            let mut merged = Vec::with_capacity(acc_bytes);
                            for part in acc.drain(..) {
                                merged.extend_from_slice(&part);
                            }
                            Some(Bytes::from(merged))
                        }
                    } else {
                        None
                    };
                    return SegStreamOutcome::Completed {
                        bytes: bytes_sent,
                        net_dur,
                        cached_data,
                    };
                }
                Ok(Ok(Some(chunk))) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    let slice = if skip_rem > 0 {
                        let skip = (chunk.len() as u64).min(skip_rem) as usize;
                        skip_rem -= skip as u64;
                        if skip >= chunk.len() {
                            continue;
                        }
                        chunk.slice(skip..)
                    } else {
                        chunk
                    };
                    let n = slice.len();
                    bytes_sent += n;
                    bytes_counter.fetch_add(n as u64, Ordering::Relaxed);
                    if !acc_capped {
                        if acc_bytes + n <= 8 * 1024 * 1024 {
                            acc.push(slice.clone());
                            acc_bytes += n;
                        } else {
                            acc_capped = true;
                            acc.clear();
                        }
                    }
                    // Exclude downstream backpressure wait from net_dur so ABR never drops
                    // quality simply because the local demux/playback buffer is full.
                    let sent = tokio::select! {
                        _ = global_cancel.cancelled() => return SegStreamOutcome::Cancelled,
                        _ = cancel.cancelled() => return SegStreamOutcome::Cancelled,
                        _ = seek_notify.notified() => return SegStreamOutcome::SeekInterrupted,
                        r = tx.send(Ok(ReadyChunk { epoch, data: slice, is_eof: false })) => r,
                    };
                    if sent.is_err() {
                        return SegStreamOutcome::ChannelClosed;
                    }
                }
            }
        }

        if let Some((e, stalled)) = stream_err {
            if stalled {
                stall_recoveries.fetch_add(1, Ordering::Relaxed);
            }
            if attempt < 4 {
                retries.fetch_add(1, Ordering::Relaxed);
                log::debug!("Retrying progressive segment {active_url}: {e}");
            } else {
                return SegStreamOutcome::Failed(format!("Segment error ({active_url}): {e}"));
            }
        }
    }
}

async fn ensure_variant_loaded(
    v_idx: usize,
    variants_live: &Arc<RwLock<Vec<VariantStream>>>,
    starts_live: &Arc<RwLock<Vec<Vec<f64>>>>,
    client: &Client,
    cancel: &CancellationToken,
    stall_dur: Duration,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
) -> bool {
    let media_url = {
        let g = variants_live.read().unwrap();
        let Some(v) = g.get(v_idx) else {
            return false;
        };
        if !v.segments.is_empty() {
            return true;
        }
        v.media_url.clone()
    };
    if media_url.is_empty() {
        return false;
    }

    let Ok((b, _)) = fetch_url_bytes(
        client,
        &media_url,
        None,
        cancel,
        stall_dur,
        retries,
        stall_recoveries,
        url_refresher,
        url_refreshes,
    )
    .await
    else {
        return false;
    };
    let text = String::from_utf8_lossy(&b).to_string();
    let Ok(ParsedManifest::HlsMedia {
        segments,
        init_url,
        init_byte_range,
        is_live,
        target_duration,
        ..
    }) = parse_hls(&text, &media_url)
    else {
        return false;
    };
    if segments.is_empty() {
        return false;
    }

    let mut vg = variants_live.write().unwrap();
    let mut sg = starts_live.write().unwrap();
    if let Some(v) = vg.get_mut(v_idx) {
        if v.segments.is_empty() {
            v.segments = segments;
            v.init_url = init_url;
            v.init_byte_range = init_byte_range;
            v.is_live = is_live;
            v.target_duration = target_duration;
            let (starts, _) = compute_segment_starts_for_variant(v);
            if let Some(s) = sg.get_mut(v_idx) {
                *s = starts;
            }
        }
        return !v.segments.is_empty();
    }
    false
}

impl AbrStream {
    pub fn open(manifest_url: &str, cfg: NetClientConfig, mode: AbrMode) -> Result<Self, String> {
        let client = build_http_client(&cfg)?;
        let cancel = CancellationToken::new();
        let stall_dur = Duration::from_secs_f64(if cfg.stall_timeout_secs > 0.1 {
            cfg.stall_timeout_secs
        } else {
            8.0
        });
        let refresher_clone = cfg.url_refresher.clone();
        let retries = Arc::new(AtomicU32::new(0));
        let stall_recoveries = Arc::new(AtomicU32::new(0));
        let url_refreshes = Arc::new(AtomicU32::new(0));

        let (variants, is_live, initial_loaded_v) = shared_runtime().block_on(async {
            let (raw, _) = fetch_url_bytes(
                &client,
                manifest_url,
                None,
                &cancel,
                stall_dur,
                &retries,
                &stall_recoveries,
                refresher_clone.as_ref(),
                &url_refreshes,
            )
            .await?;
            let text = String::from_utf8_lossy(&raw).to_string();
            let parsed = if text.trim_start().starts_with("#EXTM3U") {
                parse_hls(&text, manifest_url)?
            } else {
                parse_dash(&text, manifest_url)?
            };

            match parsed {
                ParsedManifest::HlsMaster { mut variants, .. } => {
                    if variants.iter().any(|v| v.width > 0 || v.height > 0) {
                        variants.retain(|v| v.width > 0 || v.height > 0);
                    }
                    if variants.is_empty() {
                        return Err("HLS master contained no playable media variants".to_string());
                    }

                    let preferred = pick_initial_variant(&variants, mode);
                    let mut try_order = Vec::with_capacity(variants.len());
                    try_order.push(preferred);
                    for i in 0..variants.len() {
                        if i != preferred && variant_eligible(&variants[i], mode) {
                            try_order.push(i);
                        }
                    }
                    for i in 0..variants.len() {
                        if i != preferred && !variant_eligible(&variants[i], mode) {
                            try_order.push(i);
                        }
                    }

                    let mut loaded_idx = None;
                    for idx in try_order {
                        let u = variants[idx].media_url.clone();
                        if let Ok((b, _)) = fetch_url_bytes(
                            &client,
                            &u,
                            None,
                            &cancel,
                            stall_dur,
                            &retries,
                            &stall_recoveries,
                            refresher_clone.as_ref(),
                            &url_refreshes,
                        )
                        .await
                        {
                            let t = String::from_utf8_lossy(&b).to_string();
                            if let Ok(ParsedManifest::HlsMedia {
                                segments,
                                init_url,
                                init_byte_range,
                                is_live,
                                target_duration,
                                ..
                            }) = parse_hls(&t, &u)
                            {
                                if !segments.is_empty() {
                                    variants[idx].segments = segments;
                                    variants[idx].init_url = init_url;
                                    variants[idx].init_byte_range = init_byte_range;
                                    variants[idx].is_live = is_live;
                                    variants[idx].target_duration = target_duration;
                                    loaded_idx = Some(idx);
                                    break;
                                }
                            }
                        }
                    }

                    let Some(loaded_v) = loaded_idx else {
                        return Err("HLS master contained no playable media segments".to_string());
                    };
                    let live = variants[loaded_v].is_live;
                    Ok((variants, live, loaded_v))
                }
                ParsedManifest::HlsMedia {
                    segments,
                    init_url,
                    init_byte_range,
                    is_live,
                    target_duration,
                    ..
                } => Ok((
                    vec![VariantStream {
                        id: "default".to_string(),
                        bandwidth_bps: 1_000_000,
                        width: 0,
                        height: 0,
                        codecs: String::new(),
                        frame_rate: 0.0,
                        media_url: manifest_url.to_string(),
                        init_url,
                        init_byte_range,
                        segments,
                        is_live,
                        target_duration,
                        media_kind: crate::manifest::MediaKind::VideoAudioMuxed,
                    }],
                    is_live,
                    0usize,
                )),
                ParsedManifest::DashMpd {
                    variants,
                    is_live,
                    ..
                } => Ok((variants, is_live, 0usize)),
            }
        })?;

        let num_segs = variants.iter().map(|v| v.segments.len()).max().unwrap_or(0);
        if num_segs == 0 {
            return Err("Manifest has zero media segments".to_string());
        }

        let (segment_starts, max_dur) = compute_segment_starts(&variants);
        let total_duration = if is_live || max_dur <= 0.0 { -1.0 } else { max_dur };

        let initial_forced = match mode {
            AbrMode::ManualVariant(i) => (i.min(variants.len() - 1)) as i32,
            _ => -1,
        };
        let variants_meta = variants.clone();
        let variants_live = Arc::new(RwLock::new(variants));
        let starts_live = Arc::new(RwLock::new(segment_starts));
        let active_variant = Arc::new(AtomicI32::new(initial_loaded_v as i32));
        let forced_variant = Arc::new(AtomicI32::new(initial_forced));
        let bytes_downloaded = Arc::new(AtomicU64::new(0));
        let cache_hits = Arc::new(AtomicU64::new(0));
        let ewma_bps = Arc::new(AtomicU64::new(0));
        let seek_epoch = Arc::new(AtomicU64::new(0));
        let pending_seek: Arc<Mutex<Option<(u64, f64)>>> = Arc::new(Mutex::new(None));
        let seek_notify = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel(64);

        let variants_bg = Arc::clone(&variants_live);
        let starts_bg = Arc::clone(&starts_live);
        let active_bg = Arc::clone(&active_variant);
        let forced_bg = Arc::clone(&forced_variant);
        let bytes_bg = Arc::clone(&bytes_downloaded);
        let cache_hits_bg = Arc::clone(&cache_hits);
        let bps_bg = Arc::clone(&ewma_bps);
        let retries_bg = Arc::clone(&retries);
        let stall_bg = Arc::clone(&stall_recoveries);
        let refresh_bg = Arc::clone(&url_refreshes);
        let epoch_bg = Arc::clone(&seek_epoch);
        let pending_seek_bg = Arc::clone(&pending_seek);
        let seek_notify_bg = Arc::clone(&seek_notify);
        let tok_bg = cancel.clone();

        shared_runtime().spawn(async move {
            let mut ctrl = AbrController::new();
            let mut last_init_variant: Option<usize> = None;
            let mut cur_v = initial_loaded_v;
            let num_variants = variants_bg.read().unwrap().len();
            let mut init_cache: Vec<Option<Bytes>> = vec![None; num_variants];
            let mut seg_cache = SegLruCache::new(32 * 1024 * 1024);
            let mut sent_eof_epoch: Option<u64> = None;
            let mut seg_idx = 0usize;
            let mut active_epoch = 0u64;
            let mut seg_cancel = tok_bg.child_token();
            let mut bg_warm_started = false;
            let mut inflight: VecDeque<(
                usize,
                usize,
                tokio::task::JoinHandle<Result<(Bytes, Duration), String>>,
            )> = VecDeque::new();

            loop {
                if tok_bg.is_cancelled() {
                    break;
                }

                // Apply any queued time seek
                if let Some((new_ep, target_secs)) = pending_seek_bg.lock().unwrap().take() {
                    seg_cancel.cancel();
                    for (_, _, h) in inflight.drain(..) {
                        h.abort();
                    }
                    seg_cancel = tok_bg.child_token();
                    active_epoch = new_ep;
                    last_init_variant = None;
                    let sg = starts_bg.read().unwrap();
                    let starts_slice = sg
                        .get(cur_v)
                        .filter(|s| !s.is_empty())
                        .or_else(|| sg.iter().find(|s| !s.is_empty()))
                        .map(|s| s.as_slice())
                        .unwrap_or(&[]);
                    seg_idx = find_segment_for_time(starts_slice, target_secs);
                    continue;
                }

                let forced = forced_bg.load(Ordering::Relaxed);
                let mut chosen = if forced >= 0 {
                    (forced as usize).min(num_variants - 1)
                } else if seg_idx == 0 {
                    cur_v
                } else {
                    let cap_fill = 1.0 - (tx.capacity() as f64 / 64.0);
                    let vg = variants_bg.read().unwrap();
                    ctrl.select_variant(&vg, cur_v, cap_fill, mode, seg_idx as u64)
                };

                if chosen != cur_v {
                    if !ensure_variant_loaded(
                        chosen,
                        &variants_bg,
                        &starts_bg,
                        &client,
                        &seg_cancel,
                        stall_dur,
                        &retries_bg,
                        &stall_bg,
                        refresher_clone.as_ref(),
                        &refresh_bg,
                    )
                    .await
                    {
                        chosen = cur_v;
                    }
                }

                if chosen != cur_v {
                    let mut kept = VecDeque::new();
                    for (s, v, h) in inflight.drain(..) {
                        if s <= seg_idx || v == chosen {
                            kept.push_back((s, v, h));
                        } else {
                            h.abort();
                        }
                    }
                    inflight = kept;
                    cur_v = chosen;
                }
                active_bg.store(cur_v as i32, Ordering::Release);

                let cur_max_segs = variants_bg.read().unwrap()[cur_v].segments.len();
                if seg_idx >= cur_max_segs {
                    if sent_eof_epoch != Some(active_epoch) {
                        let send_res = tokio::select! {
                            _ = tok_bg.cancelled() => break,
                            _ = seek_notify_bg.notified() => continue,
                            r = tx.send(Ok(ReadyChunk {
                                epoch: active_epoch,
                                data: Bytes::new(),
                                is_eof: true,
                            })) => r,
                        };
                        if send_res.is_err() {
                            break;
                        }
                        sent_eof_epoch = Some(active_epoch);
                    }
                    // Park cleanly at 0% CPU until the user seeks back into the playlist or closes.
                    tokio::select! {
                        _ = tok_bg.cancelled() => break,
                        _ = seek_notify_bg.notified() => continue,
                    }
                }

                // After segment 0 begins streaming smoothly, lazily warm any other HLS
                // playlists in the background so future ABR switches have zero manifest RTT.
                if !bg_warm_started && seg_idx >= 1 && num_variants > 1 {
                    bg_warm_started = true;
                    let uncached: Vec<usize> = {
                        let vg = variants_bg.read().unwrap();
                        vg.iter()
                            .enumerate()
                            .filter(|(i, v)| *i != cur_v && v.segments.is_empty())
                            .map(|(i, _)| i)
                            .collect()
                    };
                    if !uncached.is_empty() {
                        let vb = Arc::clone(&variants_bg);
                        let sb = Arc::clone(&starts_bg);
                        let c = client.clone();
                        let t = tok_bg.clone();
                        let rr = Arc::clone(&retries_bg);
                        let sr = Arc::clone(&stall_bg);
                        let ur = Arc::clone(&refresh_bg);
                        let rf = refresher_clone.clone();
                        tokio::spawn(async move {
                            for idx in uncached {
                                if t.is_cancelled() {
                                    break;
                                }
                                let _ = ensure_variant_loaded(
                                    idx, &vb, &sb, &c, &t, stall_dur, &rr, &sr, rf.as_ref(), &ur,
                                )
                                .await;
                            }
                        });
                    }
                }

                // Queue 1-segment lookahead starting after segment 0 so seg0 gets full startup bandwidth.
                if seg_idx >= 1 {
                    let next_idx = seg_idx + 1;
                    let next_seg_opt = {
                        let vg = variants_bg.read().unwrap();
                        vg[cur_v].segments.get(next_idx).cloned()
                    };
                    if let Some(next_seg) = next_seg_opt {
                        let next_key = (next_seg.url.clone(), next_seg.byte_range);
                        let already = inflight.iter().any(|(s, v, _)| *s == next_idx && *v == cur_v)
                            || seg_cache.contains(&next_key);
                        if !already {
                            let c = client.clone();
                            let tok = seg_cancel.clone();
                            let rr = Arc::clone(&retries_bg);
                            let sr = Arc::clone(&stall_bg);
                            let ur = Arc::clone(&refresh_bg);
                            let rf = refresher_clone.clone();
                            let handle = tokio::spawn(async move {
                                fetch_url_bytes(
                                    &c,
                                    &next_seg.url,
                                    next_seg.byte_range,
                                    &tok,
                                    stall_dur,
                                    &rr,
                                    &sr,
                                    rf.as_ref(),
                                    &ur,
                                )
                                .await
                            });
                            inflight.push_back((next_idx, cur_v, handle));
                        }
                    }
                }

                let prefetched_item = loop {
                    match inflight.front() {
                        Some((s, _, _)) if *s < seg_idx => {
                            let (_, _, h) = inflight.pop_front().unwrap();
                            h.abort();
                        }
                        Some((s, v, _)) if *s == seg_idx && *v == cur_v => {
                            let (_, v, h) = inflight.pop_front().unwrap();
                            break Some((v, h));
                        }
                        Some((s, _, _)) if *s == seg_idx => {
                            let (_, _, h) = inflight.pop_front().unwrap();
                            h.abort();
                        }
                        _ => break None,
                    }
                };

                let (seg, init_url_opt, init_range_opt) = {
                    let vg = variants_bg.read().unwrap();
                    let v = &vg[cur_v];
                    (
                        v.segments[seg_idx].clone(),
                        v.init_url.clone(),
                        v.init_byte_range,
                    )
                };
                let seg_key = (seg.url.clone(), seg.byte_range);

                if let Some(cached_seg) = seg_cache.get(&seg_key) {
                    if let Some((_, h)) = prefetched_item {
                        h.abort();
                    }
                    if last_init_variant != Some(cur_v) {
                        if let Some(ref init_u) = init_url_opt {
                            let init_bytes = if let Some(cached) = init_cache[cur_v].clone() {
                                Some(cached)
                            } else if let Ok((ib, elapsed)) = fetch_url_bytes(
                                &client,
                                init_u,
                                init_range_opt,
                                &seg_cancel,
                                stall_dur,
                                &retries_bg,
                                &stall_bg,
                                refresher_clone.as_ref(),
                                &refresh_bg,
                            )
                            .await
                            {
                                bytes_bg.fetch_add(ib.len() as u64, Ordering::Relaxed);
                                ctrl.record_sample(ib.len(), elapsed);
                                record_global_bandwidth(ib.len(), elapsed);
                                init_cache[cur_v] = Some(ib.clone());
                                Some(ib)
                            } else {
                                None
                            };
                            if let Some(ib) = init_bytes {
                                let send_res = tokio::select! {
                                    _ = tok_bg.cancelled() => Err(()),
                                    _ = seek_notify_bg.notified() => continue,
                                    r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: ib, is_eof: false })) => r.map_err(|_| ()),
                                };
                                if send_res.is_err() {
                                    break;
                                }
                            }
                        }
                        last_init_variant = Some(cur_v);
                    }
                    cache_hits_bg.fetch_add(1, Ordering::Relaxed);
                    let send_res = tokio::select! {
                        _ = tok_bg.cancelled() => Err(()),
                        _ = seek_notify_bg.notified() => continue,
                        r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: cached_seg, is_eof: false })) => r.map_err(|_| ()),
                    };
                    if send_res.is_err() {
                        break;
                    }
                    seg_idx += 1;
                    continue;
                }

                if let Some((seg_variant, mut handle)) = prefetched_item {
                    if last_init_variant != Some(seg_variant) {
                        if let Some(ref init_u) = init_url_opt {
                            let init_bytes = if let Some(cached) = init_cache[seg_variant].clone() {
                                Some(cached)
                            } else if let Ok((ib, elapsed)) = fetch_url_bytes(
                                &client,
                                init_u,
                                init_range_opt,
                                &seg_cancel,
                                stall_dur,
                                &retries_bg,
                                &stall_bg,
                                refresher_clone.as_ref(),
                                &refresh_bg,
                            )
                            .await
                            {
                                bytes_bg.fetch_add(ib.len() as u64, Ordering::Relaxed);
                                ctrl.record_sample(ib.len(), elapsed);
                                record_global_bandwidth(ib.len(), elapsed);
                                init_cache[seg_variant] = Some(ib.clone());
                                Some(ib)
                            } else {
                                None
                            };
                            if let Some(ib) = init_bytes {
                                let send_res = tokio::select! {
                                    _ = tok_bg.cancelled() => Err(()),
                                    _ = seek_notify_bg.notified() => {
                                        handle.abort();
                                        continue;
                                    }
                                    r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: ib, is_eof: false })) => r.map_err(|_| ()),
                                };
                                if send_res.is_err() {
                                    break;
                                }
                            }
                        }
                        last_init_variant = Some(seg_variant);
                    }

                    let awaited = tokio::select! {
                        _ = tok_bg.cancelled() => break,
                        _ = seek_notify_bg.notified() => {
                            handle.abort();
                            continue;
                        }
                        res = &mut handle => res,
                    };

                    match awaited {
                        Ok(Ok((seg_bytes, elapsed))) => {
                            bytes_bg.fetch_add(seg_bytes.len() as u64, Ordering::Relaxed);
                            ctrl.record_sample(seg_bytes.len(), elapsed);
                            record_global_bandwidth(seg_bytes.len(), elapsed);
                            bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                            seg_cache.insert(seg_key, seg_bytes.clone());
                            let send_res = tokio::select! {
                                _ = tok_bg.cancelled() => Err(()),
                                _ = seek_notify_bg.notified() => continue,
                                r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: seg_bytes, is_eof: false })) => r.map_err(|_| ()),
                            };
                            if send_res.is_err() {
                                break;
                            }
                        }
                        Ok(Err(e)) => {
                            if e == "Cancelled" && epoch_bg.load(Ordering::Acquire) != active_epoch {
                                continue;
                            }
                            let _ = tx.send(Err(e)).await;
                            break;
                        }
                        Err(e) => {
                            if e.is_cancelled() && epoch_bg.load(Ordering::Acquire) != active_epoch {
                                continue;
                            }
                            let _ = tx.send(Err(format!("Segment join error: {e}"))).await;
                            break;
                        }
                    }
                } else {
                    // Progressive segment streaming: send init + open seg_idx concurrently when uncached,
                    // then stream seg_idx TCP chunks directly to mpv without buffering the whole segment.
                    let mut initial_resp_opt: Option<OpenedSegResp> = None;

                    if last_init_variant != Some(cur_v) {
                        if let Some(ref init_u) = init_url_opt {
                            if let Some(cached) = init_cache[cur_v].clone() {
                                let send_res = tokio::select! {
                                    _ = tok_bg.cancelled() => Err(()),
                                    _ = seek_notify_bg.notified() => continue,
                                    r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: cached, is_eof: false })) => r.map_err(|_| ()),
                                };
                                if send_res.is_err() {
                                    break;
                                }
                            } else {
                                let seg_c = client.clone();
                                let seg_url = seg.url.clone();
                                let seg_br = seg.byte_range;
                                let seg_tok = seg_cancel.clone();
                                let seg_rr = Arc::clone(&retries_bg);
                                let seg_sr = Arc::clone(&stall_bg);
                                let seg_ur = Arc::clone(&refresh_bg);
                                let seg_rf = refresher_clone.clone();
                                let dummy_notify = Arc::new(Notify::new());
                                let mut open_handle = tokio::spawn(async move {
                                    open_segment_response(
                                        &seg_c,
                                        &seg_url,
                                        seg_br,
                                        0,
                                        0,
                                        &seg_tok,
                                        &dummy_notify,
                                        stall_dur,
                                        &seg_rr,
                                        &seg_sr,
                                        seg_rf.as_ref(),
                                        &seg_ur,
                                    )
                                    .await
                                });

                                let init_res = tokio::select! {
                                    _ = tok_bg.cancelled() => {
                                        open_handle.abort();
                                        break;
                                    }
                                    _ = seek_notify_bg.notified() => {
                                        open_handle.abort();
                                        continue;
                                    }
                                    r = fetch_url_bytes(
                                        &client,
                                        init_u,
                                        init_range_opt,
                                        &seg_cancel,
                                        stall_dur,
                                        &retries_bg,
                                        &stall_bg,
                                        refresher_clone.as_ref(),
                                        &refresh_bg,
                                    ) => r,
                                };

                                if let Ok((ib, elapsed)) = init_res {
                                    bytes_bg.fetch_add(ib.len() as u64, Ordering::Relaxed);
                                    ctrl.record_sample(ib.len(), elapsed);
                                    record_global_bandwidth(ib.len(), elapsed);
                                    init_cache[cur_v] = Some(ib.clone());
                                    let send_res = tokio::select! {
                                        _ = tok_bg.cancelled() => {
                                            open_handle.abort();
                                            Err(())
                                        }
                                        _ = seek_notify_bg.notified() => {
                                            open_handle.abort();
                                            continue;
                                        }
                                        r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: ib, is_eof: false })) => r.map_err(|_| ()),
                                    };
                                    if send_res.is_err() {
                                        open_handle.abort();
                                        break;
                                    }
                                }

                                let seg_opened = tokio::select! {
                                    _ = tok_bg.cancelled() => {
                                        open_handle.abort();
                                        break;
                                    }
                                    _ = seek_notify_bg.notified() => {
                                        open_handle.abort();
                                        continue;
                                    }
                                    r = &mut open_handle => r,
                                };
                                match seg_opened {
                                    Ok(Ok(o)) => initial_resp_opt = Some(o),
                                    Ok(Err(SegStreamOutcome::SeekInterrupted)) => continue,
                                    Ok(Err(SegStreamOutcome::Cancelled)) => {
                                        if epoch_bg.load(Ordering::Acquire) != active_epoch {
                                            continue;
                                        }
                                        break;
                                    }
                                    Ok(Err(SegStreamOutcome::Failed(e))) => {
                                        let _ = tx.send(Err(e)).await;
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        last_init_variant = Some(cur_v);
                    }

                    match stream_segment_progressive(
                        &client,
                        &seg,
                        initial_resp_opt,
                        active_epoch,
                        &tx,
                        &seg_cancel,
                        &tok_bg,
                        &seek_notify_bg,
                        stall_dur,
                        &retries_bg,
                        &stall_bg,
                        refresher_clone.as_ref(),
                        &refresh_bg,
                        &bytes_bg,
                    )
                    .await
                    {
                        SegStreamOutcome::Completed { bytes, net_dur, cached_data } => {
                            if let Some(cd) = cached_data {
                                seg_cache.insert(seg_key, cd);
                            }
                            ctrl.record_sample(bytes, net_dur);
                            record_global_bandwidth(bytes, net_dur);
                            bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                        }
                        SegStreamOutcome::SeekInterrupted => continue,
                        SegStreamOutcome::Cancelled => {
                            if epoch_bg.load(Ordering::Acquire) != active_epoch {
                                continue;
                            }
                            break;
                        }
                        SegStreamOutcome::ChannelClosed => break,
                        SegStreamOutcome::Failed(e) => {
                            let _ = tx.send(Err(e)).await;
                            break;
                        }
                    }
                }

                seg_idx += 1;
            }
        });

        Ok(Self {
            variants_meta,
            starts_live,
            total_duration,
            is_live,
            active_variant,
            forced_variant,
            bytes_downloaded,
            cache_hits,
            ewma_bps,
            retries,
            stall_recoveries,
            url_refreshes,
            seeks: AtomicU32::new(0),
            seek_epoch,
            pending_seek,
            seek_notify,
            cancel,
            closed,
            rx: Mutex::new(rx),
            pending: Mutex::new(Bytes::new()),
            eof: AtomicBool::new(false),
        })
    }

    pub fn read(&self, out: &mut [u8]) -> Result<usize, String> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.closed.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }
        {
            let mut p = self.pending.lock().unwrap();
            if !p.is_empty() {
                let n = p.len().min(out.len());
                out[..n].copy_from_slice(&p[..n]);
                *p = p.slice(n..);
                return Ok(n);
            }
        }
        if self.eof.load(Ordering::Acquire) {
            return Ok(0);
        }

        loop {
            let cur_epoch = self.seek_epoch.load(Ordering::Acquire);
            let mut rx_g = self.rx.lock().unwrap();
            let next = shared_runtime().block_on(async {
                tokio::select! {
                    _ = self.cancel.cancelled() => None,
                    msg = rx_g.recv() => Some(msg),
                }
            });
            drop(rx_g);

            match next {
                None => return Err("Cancelled".to_string()),
                Some(None) => {
                    self.eof.store(true, Ordering::Release);
                    return Ok(0);
                }
                Some(Some(Err(e))) => return Err(e),
                Some(Some(Ok(chunk))) => {
                    if chunk.epoch < cur_epoch {
                        continue;
                    }
                    if chunk.is_eof {
                        self.eof.store(true, Ordering::Release);
                        return Ok(0);
                    }
                    let n = chunk.data.len().min(out.len());
                    out[..n].copy_from_slice(&chunk.data[..n]);
                    if n < chunk.data.len() {
                        *self.pending.lock().unwrap() = chunk.data.slice(n..);
                    }
                    return Ok(n);
                }
            }
        }
    }

    pub fn seek_time(&self, target_secs: f64) -> Result<f64, String> {
        if self.closed.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return Err("Stream cancelled".to_string());
        }
        let clamped = if self.total_duration > 0.0 {
            target_secs.clamp(0.0, self.total_duration)
        } else {
            target_secs.max(0.0)
        };
        let v_idx = self.current_variant();
        let (seg_idx, actual_pts) = {
            let sl = self.starts_live.read().unwrap();
            let starts_slice = sl
                .get(v_idx)
                .filter(|s| !s.is_empty())
                .or_else(|| sl.iter().find(|s| !s.is_empty()))
                .map(|s| s.as_slice())
                .unwrap_or(&[]);
            let idx = find_segment_for_time(starts_slice, clamped);
            let pts = starts_slice.get(idx).copied().unwrap_or(clamped);
            (idx, pts)
        };
        let _ = seg_idx;

        let new_epoch = self.seek_epoch.fetch_add(1, Ordering::AcqRel) + 1;
        *self.pending.lock().unwrap() = Bytes::new();
        self.eof.store(false, Ordering::Release);
        *self.pending_seek.lock().unwrap() = Some((new_epoch, clamped));
        self.seeks.fetch_add(1, Ordering::Relaxed);
        self.seek_notify.notify_one();
        Ok(actual_pts)
    }

    pub fn duration(&self) -> f64 {
        self.total_duration
    }

    pub fn is_live(&self) -> bool {
        self.is_live
    }

    pub fn variant_info(&self, idx: usize) -> Option<&VariantStream> {
        self.variants_meta.get(idx)
    }

    pub fn variants(&self) -> &[VariantStream] {
        &self.variants_meta
    }

    pub fn set_variant(&self, idx: Option<usize>) -> bool {
        match idx {
            None => {
                self.forced_variant.store(-1, Ordering::Release);
                true
            }
            Some(i) if i < self.variants_meta.len() => {
                self.forced_variant.store(i as i32, Ordering::Release);
                true
            }
            Some(_) => false,
        }
    }

    pub fn current_variant(&self) -> usize {
        self.active_variant.load(Ordering::Acquire).max(0) as usize
    }

    pub fn cancel(&self) {
        self.closed.store(true, Ordering::Release);
        self.cancel.cancel();
        self.seek_notify.notify_waiters();
    }

    pub fn stats(&self) -> StreamStats {
        StreamStats {
            bytes_downloaded: self.bytes_downloaded.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            bandwidth_bps: self.ewma_bps.load(Ordering::Relaxed),
            active_requests: 0,
            retries: self.retries.load(Ordering::Relaxed),
            seeks: self.seeks.load(Ordering::Relaxed),
            cached_ram_bytes: 0,
            cached_disk_bytes: 0,
            cached_range_start: 0,
            cached_range_end: 0,
            reconnects: 0,
            stall_recoveries: self.stall_recoveries.load(Ordering::Relaxed),
            url_refreshes: self.url_refreshes.load(Ordering::Relaxed),
            is_sequential_seekable: false,
        }
    }
}

impl Drop for AbrStream {
    fn drop(&mut self) {
        self.cancel();
    }
}
