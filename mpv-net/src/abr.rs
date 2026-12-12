use std::time::Duration;

/// Representation / variant metadata from HLS `#EXT-X-STREAM-INF` or DASH `<Representation>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaVariant {
    pub id: String,
    pub bandwidth_bps: u64,
    pub width: u32,
    pub height: u32,
    pub codecs: String,
    pub uri: String,
}

/// Buffer-aware EWMA Adaptive Bitrate (ABR) controller for HLS and DASH.
///
/// Uses dual EWMA (fast + slow) throughput estimation, takes the conservative
/// minimum to react rapidly to bandwidth drops while avoiding oscillation on
/// brief spikes, and applies buffer-level safety margins.
#[derive(Debug, Clone)]
pub struct AbrController {
    fast_ewma_bps: f64,
    slow_ewma_bps: f64,
    initialized: bool,
    safety_factor: f64,
    up_switch_hysteresis: f64,
    min_buffer_for_upswitch: Duration,
    panic_buffer_threshold: Duration,
    current_index: usize,
}

impl Default for AbrController {
    fn default() -> Self {
        Self::new(2_500_000.0)
    }
}

impl AbrController {
    pub fn new(initial_estimate_bps: f64) -> Self {
        Self {
            fast_ewma_bps: initial_estimate_bps,
            slow_ewma_bps: initial_estimate_bps,
            initialized: false,
            safety_factor: 0.80,
            up_switch_hysteresis: 1.25,
            min_buffer_for_upswitch: Duration::from_secs(8),
            panic_buffer_threshold: Duration::from_secs(3),
            current_index: 0,
        }
    }

    /// Record a completed segment transfer to update bandwidth estimates.
    pub fn record_sample(&mut self, bytes: u64, elapsed: Duration) {
        let secs = elapsed.as_secs_f64().max(0.001);
        let sample_bps = (bytes as f64 * 8.0) / secs;
        if !self.initialized {
            self.fast_ewma_bps = sample_bps;
            self.slow_ewma_bps = sample_bps;
            self.initialized = true;
        } else {
            self.fast_ewma_bps = 0.35 * sample_bps + 0.65 * self.fast_ewma_bps;
            self.slow_ewma_bps = 0.12 * sample_bps + 0.88 * self.slow_ewma_bps;
        }
    }

    /// Notify the controller of a stall or retry timeout so it immediately dampens estimates.
    pub fn record_stall(&mut self) {
        self.fast_ewma_bps *= 0.5;
        self.slow_ewma_bps *= 0.75;
    }

    pub fn estimated_bandwidth_bps(&self) -> f64 {
        self.fast_ewma_bps.min(self.slow_ewma_bps)
    }

    /// Select the optimal variant index from a slice sorted by ascending `bandwidth_bps`.
    pub fn select_variant(&mut self, variants: &[MediaVariant], buffer_level: Duration) -> Option<usize> {
        if variants.is_empty() {
            return None;
        }
        if self.current_index >= variants.len() {
            self.current_index = 0;
        }

        // Panic floor: drop immediately to lowest rung when buffer is critically low.
        if buffer_level < self.panic_buffer_threshold {
            self.current_index = 0;
            return Some(0);
        }

        let effective_bps = self.estimated_bandwidth_bps() * self.safety_factor;
        let mut best_idx = 0usize;
        for (i, v) in variants.iter().enumerate() {
            if (v.bandwidth_bps as f64) <= effective_bps {
                best_idx = i;
            }
        }

        if best_idx > self.current_index {
            // Require sufficient buffer headroom + hysteresis before stepping up.
            let target_bps = variants[best_idx].bandwidth_bps as f64;
            if buffer_level < self.min_buffer_for_upswitch
                || effective_bps < target_bps * self.up_switch_hysteresis
            {
                best_idx = self.current_index;
            }
        }

        self.current_index = best_idx;
        Some(best_idx)
    }
}

/// Parse an HLS Master Playlist (`#EXT-X-STREAM-INF`) into sorted `MediaVariant`s.
pub fn parse_hls_master(playlist: &str, base_url: Option<&str>) -> Vec<MediaVariant> {
    let mut variants = Vec::new();
    let mut pending_bw: Option<u64> = None;
    let mut pending_res: (u32, u32) = (0, 0);
    let mut pending_codecs = String::new();
    let base = base_url.and_then(|b| url::Url::parse(b).ok());

    for raw in playlist.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending_bw = None;
            pending_res = (0, 0);
            pending_codecs.clear();
            let mut quoted = false;
            for part in attrs.split(|c| {
                if c == '"' {
                    quoted = !quoted;
                }
                c == ',' && !quoted
            }) {
                if let Some(v) = part.trim().strip_prefix("BANDWIDTH=") {
                    pending_bw = v.trim().parse::<u64>().ok();
                } else if let Some(v) = part.trim().strip_prefix("RESOLUTION=") {
                    if let Some((w, h)) = v.trim().split_once('x') {
                        pending_res = (w.parse().unwrap_or(0), h.parse().unwrap_or(0));
                    }
                } else if let Some(v) = part.trim().strip_prefix("CODECS=") {
                    pending_codecs = v.trim_matches('"').to_string();
                }
            }
        } else if !line.starts_with('#') {
            if let Some(bw) = pending_bw.take() {
                let resolved_uri = match &base {
                    Some(b) => b.join(line).map(|u| u.to_string()).unwrap_or_else(|_| line.to_string()),
                    None => line.to_string(),
                };
                variants.push(MediaVariant {
                    id: format!("{}p-{}k", pending_res.1, bw / 1000),
                    bandwidth_bps: bw,
                    width: pending_res.0,
                    height: pending_res.1,
                    codecs: pending_codecs.clone(),
                    uri: resolved_uri,
                });
            }
        }
    }
    variants.sort_by_key(|v| v.bandwidth_bps);
    variants
}
