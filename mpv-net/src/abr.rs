use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use reqwest::header::RANGE;
use reqwest::{Client, Response, StatusCode};
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::CancellationToken;

use crate::client::{build_http_client, shared_runtime, NetClientConfig, UrlRefresher};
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
}

pub struct AbrStream {
    variants: Vec<VariantStream>,
    segment_starts: Vec<Vec<f64>>,
    total_duration: f64,
    is_live: bool,
    active_variant: Arc<AtomicI32>,
    forced_variant: Arc<AtomicI32>,
    bytes_downloaded: Arc<AtomicU64>,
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

fn compute_segment_starts(variants: &[VariantStream]) -> (Vec<Vec<f64>>, f64) {
    let mut all_starts = Vec::with_capacity(variants.len());
    let mut max_dur = 0.0f64;
    for v in variants {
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

        let (variants, is_live) = shared_runtime().block_on(async {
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
                    let mut handles = Vec::with_capacity(variants.len());
                    for v in variants.iter() {
                        let c = client.clone();
                        let u = v.media_url.clone();
                        let tok = cancel.clone();
                        let rr = Arc::clone(&retries);
                        let sr = Arc::clone(&stall_recoveries);
                        let ur = Arc::clone(&url_refreshes);
                        let rf = refresher_clone.clone();
                        handles.push(tokio::spawn(async move {
                            let (b, _) = fetch_url_bytes(
                                &c,
                                &u,
                                None,
                                &tok,
                                stall_dur,
                                &rr,
                                &sr,
                                rf.as_ref(),
                                &ur,
                            )
                            .await?;
                            let t = String::from_utf8_lossy(&b).to_string();
                            parse_hls(&t, &u)
                        }));
                    }
                    for (idx, h) in handles.into_iter().enumerate() {
                        if let Ok(Ok(ParsedManifest::HlsMedia {
                            segments,
                            init_url,
                            init_byte_range,
                            is_live,
                            target_duration,
                            ..
                        })) = h.await
                        {
                            variants[idx].segments = segments;
                            variants[idx].init_url = init_url;
                            variants[idx].init_byte_range = init_byte_range;
                            variants[idx].is_live = is_live;
                            variants[idx].target_duration = target_duration;
                        }
                    }
                    variants.retain(|v| !v.segments.is_empty());
                    if variants.iter().any(|v| v.width > 0 || v.height > 0) {
                        variants.retain(|v| v.width > 0 || v.height > 0);
                    }
                    if variants.is_empty() {
                        return Err("HLS master contained no playable media segments".to_string());
                    }
                    let live = variants[0].is_live;
                    Ok((variants, live))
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
                )),
                ParsedManifest::DashMpd {
                    variants,
                    is_live,
                    ..
                } => Ok((variants, is_live)),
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
        let active_variant = Arc::new(AtomicI32::new(if initial_forced >= 0 { initial_forced } else { 0 }));
        let forced_variant = Arc::new(AtomicI32::new(initial_forced));
        let bytes_downloaded = Arc::new(AtomicU64::new(0));
        let ewma_bps = Arc::new(AtomicU64::new(0));
        let seek_epoch = Arc::new(AtomicU64::new(0));
        let pending_seek: Arc<Mutex<Option<(u64, f64)>>> = Arc::new(Mutex::new(None));
        let seek_notify = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel(6);

        let variants_bg = variants.clone();
        let starts_bg = segment_starts.clone();
        let active_bg = Arc::clone(&active_variant);
        let forced_bg = Arc::clone(&forced_variant);
        let bytes_bg = Arc::clone(&bytes_downloaded);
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
            let mut cur_v = if forced_bg.load(Ordering::Relaxed) >= 0 {
                (forced_bg.load(Ordering::Relaxed) as usize).min(variants_bg.len() - 1)
            } else {
                0
            };

            let mut init_cache: Vec<Option<Bytes>> = vec![None; variants_bg.len()];
            let mut seg_idx = 0usize;
            let mut active_epoch = 0u64;
            let mut seg_cancel = tok_bg.child_token();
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
                    let v_idx = cur_v.min(starts_bg.len() - 1);
                    seg_idx = find_segment_for_time(&starts_bg[v_idx], target_secs);
                    continue;
                }

                let cur_max_segs = variants_bg[cur_v].segments.len();
                if seg_idx >= cur_max_segs {
                    // Wait for either shutdown or a seek back into range!
                    tokio::select! {
                        _ = tok_bg.cancelled() => break,
                        _ = seek_notify_bg.notified() => continue,
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {
                            if epoch_bg.load(Ordering::Acquire) != active_epoch {
                                continue;
                            }
                            // Only wait briefly at EOF in case user immediately seeks; close channel if idle
                            break;
                        }
                    }
                }

                let forced = forced_bg.load(Ordering::Relaxed);
                let chosen = if forced >= 0 {
                    (forced as usize).min(variants_bg.len() - 1)
                } else {
                    let cap_fill = 1.0 - (tx.capacity() as f64 / 6.0);
                    ctrl.select_variant(&variants_bg, cur_v, cap_fill, mode, seg_idx as u64)
                };
                if chosen != cur_v {
                    inflight.retain(|(s, v, _)| *s <= seg_idx || *v == chosen);
                }
                cur_v = chosen;
                active_bg.store(cur_v as i32, Ordering::Release);

                // Keep lookahead small (current + 1) for low RAM
                let lookahead_end = (seg_idx + 2).min(variants_bg[cur_v].segments.len());
                for q_idx in seg_idx..lookahead_end {
                    let already = inflight.iter().any(|(s, _, _)| *s == q_idx);
                    if !already && q_idx < variants_bg[cur_v].segments.len() {
                        let seg: MediaSegment = variants_bg[cur_v].segments[q_idx].clone();
                        let c = client.clone();
                        let tok = seg_cancel.clone();
                        let rr = Arc::clone(&retries_bg);
                        let sr = Arc::clone(&stall_bg);
                        let ur = Arc::clone(&refresh_bg);
                        let rf = refresher_clone.clone();
                        let handle = tokio::spawn(async move {
                            fetch_url_bytes(
                                &c,
                                &seg.url,
                                seg.byte_range,
                                &tok,
                                stall_dur,
                                &rr,
                                &sr,
                                rf.as_ref(),
                                &ur,
                            )
                            .await
                        });
                        inflight.push_back((q_idx, cur_v, handle));
                    }
                }

                let item = loop {
                    match inflight.pop_front() {
                        Some((s, v, h)) if s == seg_idx => break Some((v, h)),
                        Some(_) => continue,
                        None => break None,
                    }
                };
                let Some((seg_variant, mut handle)) = item else {
                    break;
                };

                if last_init_variant != Some(seg_variant) {
                    if let Some(ref init_u) = variants_bg[seg_variant].init_url {
                        let init_bytes = if let Some(cached) = init_cache[seg_variant].clone() {
                            Some(cached)
                        } else if let Ok((ib, elapsed)) = fetch_url_bytes(
                            &client,
                            init_u,
                            variants_bg[seg_variant].init_byte_range,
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
                                r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: ib })) => r.map_err(|_| ()),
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
                        bps_bg.store(ctrl.estimated_bps(), Ordering::Relaxed);
                        let send_res = tokio::select! {
                            _ = tok_bg.cancelled() => Err(()),
                            _ = seek_notify_bg.notified() => continue,
                            r = tx.send(Ok(ReadyChunk { epoch: active_epoch, data: seg_bytes })) => r.map_err(|_| ()),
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

                seg_idx += 1;
            }
        });

        Ok(Self {
            variants,
            segment_starts,
            total_duration,
            is_live,
            active_variant,
            forced_variant,
            bytes_downloaded,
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
        let v_idx = self.current_variant().min(self.segment_starts.len().saturating_sub(1));
        let seg_idx = find_segment_for_time(&self.segment_starts[v_idx], clamped);
        let actual_pts = self.segment_starts[v_idx].get(seg_idx).copied().unwrap_or(clamped);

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
        self.variants.get(idx)
    }

    pub fn variants(&self) -> &[VariantStream] {
        &self.variants
    }

    pub fn set_variant(&self, idx: Option<usize>) -> bool {
        match idx {
            None => {
                self.forced_variant.store(-1, Ordering::Release);
                true
            }
            Some(i) if i < self.variants.len() => {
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
            cache_hits: 0,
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
