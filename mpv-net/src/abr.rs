use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::{ACCEPT_ENCODING, RANGE};
use reqwest::{Client, Response, StatusCode};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::client::{
    build_http_client, global_estimated_bps, has_active_proxy, record_global_bandwidth,
    shared_runtime, NetClientConfig, UrlRefresher,
};
use crate::http_stream::{is_response_compressed, StreamStats};
use crate::manifest::{parse_dash, parse_hls, MediaSegment, ParsedManifest, VariantStream};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AbrMode {
    Auto,
    MaxHeight(u32),
    MaxBitrate(u64),
    ManualVariant(usize),
}

/// Time-weighted exponential moving average matching Shaka Player & hls.js.
/// Uses `alpha = exp(-ln(2) / half_life)` with zero-bias correction `est / (1 - alpha^total_weight)`.
#[derive(Clone, Debug)]
struct Ewma {
    alpha: f64,
    estimate: f64,
    total_weight: f64,
}

impl Ewma {
    fn new(half_life: f64) -> Self {
        let hl = half_life.max(0.1);
        Self {
            alpha: (-std::f64::consts::LN_2 / hl).exp(),
            estimate: 0.0,
            total_weight: 0.0,
        }
    }

    fn sample(&mut self, weight: f64, value: f64) {
        let w = weight.max(0.001);
        let adj_alpha = self.alpha.powf(w);
        self.estimate = value * (1.0 - adj_alpha) + adj_alpha * self.estimate;
        self.total_weight += w;
    }

    fn get_estimate(&self) -> f64 {
        if self.total_weight <= 0.0 {
            return 0.0;
        }
        let denom = 1.0 - self.alpha.powf(self.total_weight);
        if denom > 1e-9 {
            self.estimate / denom
        } else {
            self.estimate
        }
    }
}

/// Shaka Player + hls.js Dual-EWMA throughput & TTFB estimator with asymmetric
/// upswitch/downswitch hysteresis and upgrade cooldown.
pub struct AbrController {
    fast: Ewma,
    slow: Ewma,
    ttfb_ms: Ewma,
    bytes_sampled: u64,
    default_bps: u64,
    last_switch_seq: u64,
    last_switch_at: Option<Instant>,
}

impl AbrController {
    pub fn new() -> Self {
        Self {
            fast: Ewma::new(2.0),
            slow: Ewma::new(5.0),
            ttfb_ms: Ewma::new(5.0),
            bytes_sampled: 0,
            default_bps: global_estimated_bps(),
            last_switch_seq: 0,
            last_switch_at: None,
        }
    }

    /// Shaka/hls.js time-weighted Dual-EWMA sample. Ignores `< 16 KiB` transfers so
    /// tiny init/playlist files skewed by RTT do not drag down bandwidth estimates.
    pub fn record_sample(&mut self, bytes: usize, elapsed: Duration) {
        const MIN_SAMPLE_BYTES: usize = 16 * 1024;
        if bytes < MIN_SAMPLE_BYTES {
            return;
        }
        // hls.js minDelay floor prevents local/cached bursts from exploding the estimate
        let min_delay_s = (0.050_f64).min((bytes as f64) / 100_000.0 / 1000.0);
        let weight = elapsed.as_secs_f64().max(min_delay_s).max(0.001);
        let bps = (bytes as f64) * 8.0 / weight;
        self.fast.sample(weight, bps);
        self.slow.sample(weight, bps);
        self.bytes_sampled = self.bytes_sampled.saturating_add(bytes as u64);
    }

    /// Gaussian-weighted TTFB sample matching hls.js `sampleTTFB`.
    pub fn record_ttfb(&mut self, ttfb: Duration) {
        let secs = ttfb.as_secs_f64();
        let weight = std::f64::consts::SQRT_2 * (-secs * secs / 2.0).exp();
        self.ttfb_ms.sample(weight, (secs * 1000.0).max(5.0));
    }

    pub fn estimated_ttfb_ms(&self) -> f64 {
        if self.ttfb_ms.total_weight >= 0.001 {
            self.ttfb_ms.get_estimate()
        } else {
            100.0
        }
    }

    pub fn estimated_bps(&self) -> u64 {
        if self.fast.total_weight >= 0.001 && self.bytes_sampled >= 16 * 1024 {
            self.fast.get_estimate().min(self.slow.get_estimate()).max(0.0) as u64
        } else {
            self.default_bps
        }
    }

    /// Resets Dual-EWMA after an emergency in-flight abandon so recovery starts at
    /// the safer lower variant bitrate immediately (`hls.js` pattern).
    pub fn reset_to_bps(&mut self, bps: u64) {
        self.fast = Ewma::new(2.0);
        self.slow = Ewma::new(5.0);
        if bps > 0 {
            self.fast.sample(1.0, bps as f64);
            self.slow.sample(1.0, bps as f64);
            self.bytes_sampled = self.bytes_sampled.max(64 * 1024);
        }
        self.default_bps = bps;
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

        let est_bps = self.estimated_bps() as f64;
        if est_bps <= 0.0 {
            return variants
                .iter()
                .enumerate()
                .filter(|(_, v)| eligible(v))
                .map(|(i, _)| i)
                .next()
                .unwrap_or(0);
        }

        // Asymmetric Shaka/hls.js hysteresis: conservative on upgrades, responsive on downgrades
        let upgrade_factor = if buffer_ratio > 0.70 {
            0.85
        } else if buffer_ratio < 0.35 {
            0.55
        } else {
            0.75
        };
        let downgrade_factor = if buffer_ratio < 0.35 { 0.65 } else { 0.90 };

        let lowest_eligible = || {
            variants
                .iter()
                .enumerate()
                .filter(|(_, v)| eligible(v))
                .map(|(i, _)| i)
                .next()
                .unwrap_or(0)
        };

        let up_target = variants
            .iter()
            .enumerate()
            .filter(|(_, v)| eligible(v) && (v.bandwidth_bps as f64) <= est_bps * upgrade_factor)
            .map(|(i, _)| i)
            .last()
            .unwrap_or_else(&lowest_eligible);

        let down_target = variants
            .iter()
            .enumerate()
            .filter(|(_, v)| eligible(v) && (v.bandwidth_bps as f64) <= est_bps * downgrade_factor)
            .map(|(i, _)| i)
            .last()
            .unwrap_or_else(&lowest_eligible);

        let cur_safe_idx = cur_idx.min(max_idx);
        let cur_bw = variants[cur_safe_idx].bandwidth_bps as f64;
        let cur_is_eligible = eligible(&variants[cur_safe_idx]);

        let target = if !cur_is_eligible || cur_bw > est_bps * downgrade_factor {
            // Emergency / clear downgrade: zero cooldown!
            down_target
        } else if up_target > cur_safe_idx {
            // Upswitch gated by sequence + 2s Shaka switch interval cooldown
            let cooldown_ok = seq > self.last_switch_seq
                && self
                    .last_switch_at
                    .map_or(true, |t| t.elapsed() >= Duration::from_secs(2));
            if cooldown_ok {
                up_target
            } else {
                cur_safe_idx
            }
        } else {
            cur_safe_idx
        };

        if target != cur_safe_idx {
            self.last_switch_seq = seq;
            self.last_switch_at = Some(Instant::now());
        }
        target
    }
}

struct ReadyChunk {
    epoch: u64,
    data: Bytes,
    is_eof: bool,
}

type ChunkResult = Result<ReadyChunk, (u64, String)>;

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
    rx: Mutex<mpsc::Receiver<ChunkResult>>,
    pending: Mutex<Bytes>,
    terminal: Mutex<Option<(u64, Result<(), String>)>>,
}

async fn read_segment_body(
    mut resp: Response,
    stall_dur: Duration,
    cancel: &CancellationToken,
    progress_bytes: Option<&AtomicU64>,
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
            Ok(Ok(Some(chunk))) => {
                out.extend_from_slice(&chunk);
                if let Some(pb) = progress_bytes {
                    pb.fetch_add(chunk.len() as u64, Ordering::Relaxed);
                }
            }
        }
    }
    Ok(Bytes::from(out))
}

async fn fetch_url_bytes_detailed(
    client: &Client,
    url: &str,
    range: Option<(u64, u64)>,
    allow_gzip: bool,
    cancel: &CancellationToken,
    stall_dur: Duration,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
    progress_bytes: Option<&AtomicU64>,
) -> Result<(Bytes, Duration, String), String> {
    let mut active_url = url.to_string();
    let mut attempt = 0u32;
    let mut refreshes_used = 0u32;

    loop {
        if cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }
        attempt += 1;
        if let Some(pb) = progress_bytes {
            pb.store(0, Ordering::Relaxed);
        }
        let t0 = Instant::now();
        let mut req = client.get(&active_url);
        if !allow_gzip {
            req = req.header(ACCEPT_ENCODING, "identity");
        }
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
                if !allow_gzip && range.is_some() && is_response_compressed(resp.headers()) {
                    if attempt < 4 {
                        retries.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    return Err(format!(
                        "Proxy/server returned compressed byte-range segment for {active_url}"
                    ));
                }
                let final_url = resp.url().as_str().to_string();
                let resolved_url = if final_url.is_empty() {
                    active_url.clone()
                } else {
                    final_url
                };
                match read_segment_body(resp, stall_dur, cancel, progress_bytes).await {
                    Ok(b) => return Ok((b, t0.elapsed(), resolved_url)),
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
            Ok(Ok(resp)) if resp.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
                return Err(format!(
                    "HTTP 407 Proxy Authentication Required fetching {active_url} — check proxy credentials"
                ));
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

async fn fetch_url_bytes(
    client: &Client,
    url: &str,
    range: Option<(u64, u64)>,
    allow_gzip: bool,
    cancel: &CancellationToken,
    stall_dur: Duration,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
) -> Result<(Bytes, Duration), String> {
    let (b, dur, _) = fetch_url_bytes_detailed(
        client,
        url,
        range,
        allow_gzip,
        cancel,
        stall_dur,
        retries,
        stall_recoveries,
        url_refresher,
        url_refreshes,
        None,
    )
    .await?;
    Ok((b, dur))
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
        ttfb: Option<Duration>,
    },
    SeekInterrupted,
    AbandonDownswitch,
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
    ttfb_abandon_cap: Option<Duration>,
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
        let mut req = client.get(&active_url).header(ACCEPT_ENCODING, "identity");
        let mut range_mode = false;
        let skip_prefix;
        if let Some((s, e)) = range {
            let rs = s.saturating_add(resume_offset as u64);
            if rs > e {
                return Err(SegStreamOutcome::Completed {
                    bytes: resume_offset,
                    net_dur: Duration::ZERO,
                    cached_data: None,
                    ttfb: None,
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

        let wait_cap = if resume_offset == 0 {
            ttfb_abandon_cap.unwrap_or_else(|| stall_dur.max(Duration::from_secs(5)))
        } else {
            stall_dur.max(Duration::from_secs(5))
        };

        let res = tokio::select! {
            _ = cancel.cancelled() => return Err(SegStreamOutcome::Cancelled),
            _ = seek_notify.notified() => return Err(SegStreamOutcome::SeekInterrupted),
            r = tokio::time::timeout(wait_cap, req.send()) => r,
        };

        match res {
            Err(_) => {
                stall_recoveries.fetch_add(1, Ordering::Relaxed);
                if resume_offset == 0 && ttfb_abandon_cap.is_some() {
                    return Err(SegStreamOutcome::AbandonDownswitch);
                }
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
                let final_u = resp.url().as_str();
                if !final_u.is_empty() {
                    active_url = final_u.to_string();
                }
                return Ok(OpenedSegResp {
                    resp,
                    active_url,
                    refreshes_used,
                    range_mode,
                    skip_prefix: effective_skip,
                    open_elapsed: t_send.elapsed(),
                });
            }
            Ok(Ok(resp)) if resp.status() == StatusCode::PROXY_AUTHENTICATION_REQUIRED => {
                return Err(SegStreamOutcome::Failed(format!(
                    "HTTP 407 Proxy Authentication Required fetching {active_url} — check proxy credentials"
                )));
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
    tx: &mpsc::Sender<ChunkResult>,
    cancel: &CancellationToken,
    global_cancel: &CancellationToken,
    seek_notify: &Notify,
    stall_dur: Duration,
    ttfb_abandon_cap: Option<Duration>,
    retries: &AtomicU32,
    stall_recoveries: &AtomicU32,
    url_refresher: Option<&UrlRefresher>,
    url_refreshes: &AtomicU32,
    bytes_counter: &AtomicU64,
) -> SegStreamOutcome {
    let mut bytes_sent = 0usize;
    let mut net_dur = Duration::ZERO;
    let mut first_ttfb: Option<Duration> = None;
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
                if bytes_sent == 0 { ttfb_abandon_cap } else { None },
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
        if first_ttfb.is_none() {
            first_ttfb = Some(opened.open_elapsed);
        }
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
                        ttfb: first_ttfb,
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

    let Ok((b, _, final_media_url)) = fetch_url_bytes_detailed(
        client,
        &media_url,
        None,
        true,
        cancel,
        stall_dur,
        retries,
        stall_recoveries,
        url_refresher,
        url_refreshes,
        None,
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
    }) = parse_hls(&text, &final_media_url)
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

struct PrefetchTask {
    seg_idx: usize,
    variant: usize,
    started_at: Instant,
    progress_bytes: Arc<AtomicU64>,
    handle: tokio::task::JoinHandle<Result<(Bytes, Duration), String>>,
}

fn find_lower_abandon_variant(
    variants: &[VariantStream],
    cur_v: usize,
    mode: AbrMode,
    seg_dur: f64,
    elapsed_s: f64,
    progress_bytes: u64,
    est_bps: f64,
    ttfb_est_s: f64,
    buf_starve_s: f64,
) -> Option<usize> {
    if cur_v == 0 || variants.len() < 2 {
        return None;
    }
    let dur = seg_dur.max(1.0);
    let min_mon_s = ttfb_est_s.max(dur * 0.5).max(0.4);
    if elapsed_s <= min_mon_s {
        return None;
    }

    let cur_bw = variants[cur_v].bandwidth_bps.max(100_000) as f64;
    let expected_bytes = ((dur * cur_bw) / 8.0).max(progress_bytes as f64);
    let (remaining_s, bwe) = if progress_bytes > 0 {
        let streaming_s = (elapsed_s - ttfb_est_s.min(elapsed_s * 0.8)).max(0.05);
        let rate_bps_bytes = (progress_bytes as f64) / streaming_s;
        let rem = (expected_bytes - progress_bytes as f64) / rate_bps_bytes.max(1.0);
        (rem, (rate_bps_bytes * 8.0).max(16_000.0))
    } else {
        let bw = est_bps.max(100_000.0);
        let rem = expected_bytes * 8.0 / bw + ttfb_est_s;
        (rem, bw)
    };

    if remaining_s <= buf_starve_s {
        return None;
    }

    let mut fallback: Option<usize> = None;
    for next_v in (0..cur_v).rev() {
        if !variant_eligible(&variants[next_v], mode) {
            continue;
        }
        let next_bw = variants[next_v].bandwidth_bps.max(64_000) as f64;
        let next_load_s = ttfb_est_s + (dur * next_bw) / bwe.max(1.0);
        if next_load_s < remaining_s * 0.75 && next_load_s < dur * 10.0 {
            fallback = Some(next_v);
            if next_load_s < buf_starve_s.min(dur + ttfb_est_s) {
                return Some(next_v);
            }
        }
    }
    fallback
}

fn find_lowest_lower_eligible(variants: &[VariantStream], cur_v: usize, mode: AbrMode) -> Option<usize> {
    (0..cur_v).find(|&i| variant_eligible(&variants[i], mode))
}

impl AbrStream {
    pub fn open(manifest_url: &str, mut cfg: NetClientConfig, mode: AbrMode) -> Result<Self, String> {
        let mut client = build_http_client(&cfg)?;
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
            let (raw, _, resolved_manifest_url) = match fetch_url_bytes_detailed(
                &client,
                manifest_url,
                None,
                true,
                &cancel,
                stall_dur,
                &retries,
                &stall_recoveries,
                refresher_clone.as_ref(),
                &url_refreshes,
                None,
            )
            .await
            {
                Ok(ok) => ok,
                Err(first_err) => {
                    if has_active_proxy(&cfg)
                        && !cfg.proxy_http1_only
                        && !first_err.starts_with("HTTP 407")
                    {
                        cfg.proxy_http1_only = true;
                        client = build_http_client(&cfg)?;
                        fetch_url_bytes_detailed(
                            &client,
                            manifest_url,
                            None,
                            true,
                            &cancel,
                            stall_dur,
                            &retries,
                            &stall_recoveries,
                            refresher_clone.as_ref(),
                            &url_refreshes,
                            None,
                        )
                        .await?
                    } else {
                        return Err(first_err);
                    }
                }
            };
            let text = String::from_utf8_lossy(&raw).to_string();
            let parsed = if text.trim_start().starts_with("#EXTM3U") {
                parse_hls(&text, &resolved_manifest_url)?
            } else {
                parse_dash(&text, &resolved_manifest_url)?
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
                        if let Ok((b, _, resolved_u)) = fetch_url_bytes_detailed(
                            &client,
                            &u,
                            None,
                            true,
                            &cancel,
                            stall_dur,
                            &retries,
                            &stall_recoveries,
                            refresher_clone.as_ref(),
                            &url_refreshes,
                            None,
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
                            }) = parse_hls(&t, &resolved_u)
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
                        media_url: resolved_manifest_url.clone(),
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
            let mut inflight: VecDeque<PrefetchTask> = VecDeque::new();

            // One failed segment ends this position only. A seek must still be
            // able to restart the worker, including when the queue is full.
            let wait_after_failure = async |epoch, error| {
                if epoch_bg.load(Ordering::Acquire) != epoch {
                    return true;
                }
                tokio::select! {
                    _ = tok_bg.cancelled() => return false,
                    _ = seek_notify_bg.notified() => return true,
                    result = tx.send(Err((epoch, error))) => {
                        if result.is_err() {
                            return false;
                        }
                    },
                }
                if epoch_bg.load(Ordering::Acquire) != epoch {
                    return true;
                }
                tokio::select! {
                    _ = tok_bg.cancelled() => false,
                    _ = seek_notify_bg.notified() => true,
                }
            };

            loop {
                if tok_bg.is_cancelled() {
                    break;
                }

                // Apply any queued time seek
                if let Some((new_ep, target_secs)) = pending_seek_bg.lock().unwrap().take() {
                    seg_cancel.cancel();
                    for t in inflight.drain(..) {
                        t.handle.abort();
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
                    for t in inflight.drain(..) {
                        if t.seg_idx <= seg_idx || t.variant == chosen {
                            kept.push_back(t);
                        } else {
                            t.handle.abort();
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
                        let already = inflight
                            .iter()
                            .any(|t| t.seg_idx == next_idx && t.variant == cur_v)
                            || seg_cache.contains(&next_key);
                        if !already {
                            let c = client.clone();
                            let tok = seg_cancel.clone();
                            let rr = Arc::clone(&retries_bg);
                            let sr = Arc::clone(&stall_bg);
                            let ur = Arc::clone(&refresh_bg);
                            let rf = refresher_clone.clone();
                            let prog = Arc::new(AtomicU64::new(0));
                            let prog_bg = Arc::clone(&prog);
                            let handle = tokio::spawn(async move {
                                let (b, d, _) = fetch_url_bytes_detailed(
                                    &c,
                                    &next_seg.url,
                                    next_seg.byte_range,
                                    false,
                                    &tok,
                                    stall_dur,
                                    &rr,
                                    &sr,
                                    rf.as_ref(),
                                    &ur,
                                    Some(&prog_bg),
                                )
                                .await?;
                                Ok((b, d))
                            });
                            inflight.push_back(PrefetchTask {
                                seg_idx: next_idx,
                                variant: cur_v,
                                started_at: Instant::now(),
                                progress_bytes: prog,
                                handle,
                            });
                        }
                    }
                }

                let prefetched_item = loop {
                    match inflight.front() {
                        Some(t) if t.seg_idx < seg_idx => {
                            inflight.pop_front().unwrap().handle.abort();
                        }
                        Some(t) if t.seg_idx == seg_idx && t.variant == cur_v => {
                            break Some(inflight.pop_front().unwrap());
                        }
                        Some(t) if t.seg_idx == seg_idx => {
                            inflight.pop_front().unwrap().handle.abort();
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
                    if let Some(pt) = prefetched_item {
                        pt.handle.abort();
                    }
                    if last_init_variant != Some(cur_v) {
                        if let Some(ref init_u) = init_url_opt {
                            let init_bytes = if let Some(cached) = init_cache[cur_v].clone() {
                                Some(cached)
                            } else if let Ok((ib, elapsed)) = fetch_url_bytes(
                                &client,
                                init_u,
                                init_range_opt,
                                false,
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

                if let Some(pt) = prefetched_item {
                    let seg_variant = pt.variant;
                    let mut handle = pt.handle;
                    let started_at = pt.started_at;
                    let progress_bytes = pt.progress_bytes;
                    if last_init_variant != Some(seg_variant) {
                        if let Some(ref init_u) = init_url_opt {
                            let init_bytes = if let Some(cached) = init_cache[seg_variant].clone() {
                                Some(cached)
                            } else if let Ok((ib, elapsed)) = fetch_url_bytes(
                                &client,
                                init_u,
                                init_range_opt,
                                false,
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

                    // Monitor prefetched task every 100ms for hls.js-style in-flight abandon
                    // BEFORE any byte of this segment is written into tx!
                    let mut abandoned_to: Option<usize> = None;
                    let awaited = loop {
                        tokio::select! {
                            _ = tok_bg.cancelled() => {
                                handle.abort();
                                break Err("cancelled_outer".to_string());
                            }
                            _ = seek_notify_bg.notified() => {
                                handle.abort();
                                break Err("seek_interrupted".to_string());
                            }
                            res = &mut handle => break Ok(res),
                            _ = tokio::time::sleep(Duration::from_millis(100)), if forced < 0 && seg_variant > 0 => {
                                let vg = variants_bg.read().unwrap();
                                let prog = progress_bytes.load(Ordering::Relaxed);
                                let buf_starve_s = ((64usize.saturating_sub(tx.capacity())) as f64 * 0.15).max(0.5);
                                if let Some(next_v) = find_lower_abandon_variant(
                                    &vg,
                                    seg_variant,
                                    mode,
                                    seg.duration_secs,
                                    started_at.elapsed().as_secs_f64(),
                                    prog,
                                    ctrl.estimated_bps() as f64,
                                    ctrl.estimated_ttfb_ms() / 1000.0,
                                    buf_starve_s,
                                ) {
                                    handle.abort();
                                    abandoned_to = Some(next_v);
                                    break Err("abandoned".to_string());
                                }
                            }
                        }
                    };

                    if let Some(next_v) = abandoned_to {
                        if ensure_variant_loaded(
                            next_v,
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
                            let next_bw = variants_bg.read().unwrap()[next_v].bandwidth_bps;
                            ctrl.reset_to_bps(next_bw);
                            bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                            cur_v = next_v;
                            active_bg.store(cur_v as i32, Ordering::Release);
                        }
                        continue;
                    }

                    let awaited = match awaited {
                        Ok(r) => r,
                        Err(sig) if sig == "seek_interrupted" => continue,
                        Err(_) => break,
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
                            if wait_after_failure(active_epoch, e).await {
                                continue;
                            }
                            break;
                        }
                        Err(e) => {
                            if e.is_cancelled() && epoch_bg.load(Ordering::Acquire) != active_epoch {
                                continue;
                            }
                            if wait_after_failure(active_epoch, format!("Segment join error: {e}")).await {
                                continue;
                            }
                            break;
                        }
                    }
                } else {
                    let lower_abandon_v = if forced < 0 {
                        let vg = variants_bg.read().unwrap();
                        find_lowest_lower_eligible(&vg, cur_v, mode)
                    } else {
                        None
                    };
                    let ttfb_abandon_cap = lower_abandon_v
                        .map(|_| Duration::from_secs_f64((seg.duration_secs.max(1.5) * 0.6).clamp(1.2, 4.0)));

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
                                        ttfb_abandon_cap,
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
                                        false,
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
                                    Ok(Err(SegStreamOutcome::AbandonDownswitch)) => {
                                        if let Some(next_v) = lower_abandon_v {
                                            if ensure_variant_loaded(
                                                next_v,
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
                                                let next_bw =
                                                    variants_bg.read().unwrap()[next_v].bandwidth_bps;
                                                ctrl.reset_to_bps(next_bw);
                                                bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                                                cur_v = next_v;
                                                active_bg.store(cur_v as i32, Ordering::Release);
                                                continue;
                                            }
                                        }
                                    }
                                    Ok(Err(SegStreamOutcome::Cancelled)) => {
                                        if epoch_bg.load(Ordering::Acquire) != active_epoch {
                                            continue;
                                        }
                                        break;
                                    }
                                    Ok(Err(SegStreamOutcome::Failed(e))) => {
                                        if wait_after_failure(active_epoch, e).await {
                                            continue;
                                        }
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
                        ttfb_abandon_cap,
                        &retries_bg,
                        &stall_bg,
                        refresher_clone.as_ref(),
                        &refresh_bg,
                        &bytes_bg,
                    )
                    .await
                    {
                        SegStreamOutcome::Completed { bytes, net_dur, cached_data, ttfb } => {
                            if let Some(cd) = cached_data {
                                seg_cache.insert(seg_key, cd);
                            }
                            if let Some(t) = ttfb {
                                ctrl.record_ttfb(t);
                            }
                            ctrl.record_sample(bytes, net_dur);
                            record_global_bandwidth(bytes, net_dur);
                            bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                        }
                        SegStreamOutcome::AbandonDownswitch => {
                            if let Some(next_v) = lower_abandon_v {
                                if ensure_variant_loaded(
                                    next_v,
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
                                    let next_bw =
                                        variants_bg.read().unwrap()[next_v].bandwidth_bps;
                                    ctrl.reset_to_bps(next_bw);
                                    bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                                    cur_v = next_v;
                                    active_bg.store(cur_v as i32, Ordering::Release);
                                }
                            }
                            continue;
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
                            if wait_after_failure(active_epoch, e).await {
                                continue;
                            }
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
            terminal: Mutex::new(None),
        })
    }

    pub fn read(&self, out: &mut [u8]) -> Result<usize, String> {
        self.read_interruptible(out, None)
    }

    pub(crate) fn read_interruptible(
        &self,
        out: &mut [u8],
        interrupt: Option<&dyn Fn() -> bool>,
    ) -> Result<usize, String> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.closed.load(Ordering::Acquire) || self.cancel.is_cancelled() {
            return Err("Cancelled".to_string());
        }
        if interrupt.is_some_and(|check| check()) {
            return Err("Interrupted".to_string());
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
        let epoch = self.seek_epoch.load(Ordering::Acquire);
        if let Some((_, result)) = self.terminal.lock().unwrap().as_ref()
            .filter(|(terminal_epoch, _)| *terminal_epoch == epoch)
        {
            return result.clone().map(|()| 0);
        }

        loop {
            let mut rx_g = self.rx.lock().unwrap();
            let next = shared_runtime().block_on(async {
                loop {
                    if interrupt.is_some_and(|check| check()) {
                        return Err("Interrupted".to_string());
                    }
                    tokio::select! {
                        _ = self.cancel.cancelled() => return Err("Cancelled".to_string()),
                        msg = rx_g.recv() => return Ok(msg),
                        _ = tokio::time::sleep(Duration::from_millis(25)), if interrupt.is_some() => {},
                    }
                }
            })?;
            drop(rx_g);

            match next {
                None => {
                    *self.terminal.lock().unwrap() = Some((epoch, Ok(())));
                    return Ok(0);
                }
                Some(Err((failed_epoch, error))) => {
                    if failed_epoch != self.seek_epoch.load(Ordering::Acquire) {
                        continue;
                    }
                    *self.terminal.lock().unwrap() = Some((failed_epoch, Err(error.clone())));
                    return Err(error);
                }
                Some(Ok(chunk)) => {
                    if chunk.epoch != self.seek_epoch.load(Ordering::Acquire) {
                        continue;
                    }
                    if chunk.is_eof {
                        *self.terminal.lock().unwrap() = Some((chunk.epoch, Ok(())));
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

        let mut pending_seek = self.pending_seek.lock().unwrap();
        let new_epoch = self.seek_epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        *self.pending.lock().unwrap() = Bytes::new();
        *self.terminal.lock().unwrap() = None;
        *pending_seek = Some((new_epoch, clamped));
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
