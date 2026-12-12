use std::collections::{HashMap, VecDeque};

/// Network policy for Tier-4 remote thumbnail decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewNetworkPolicy {
    /// Allow all 4 tiers (RAM cache -> storyboard -> demux/spool -> local/remote worker).
    Auto = 0,
    /// Restrict network files to RAM cache, storyboard, and already-buffered frames only.
    CachedOnly = 1,
    /// Disable network seek previews completely.
    Off = 2,
}

#[derive(Debug, Clone)]
pub struct SeekPreviewConfig {
    pub enabled: bool,
    /// Max thumbnail dimension in pixels (clamped to 64..=640, default 280).
    pub max_dim: u32,
    /// Max cached tiles in RAM (clamped to 8..=512, default 160).
    pub max_tiles: usize,
    /// Hard RAM byte ceiling across all cached tiles (default 24 MiB).
    pub max_ram_bytes: usize,
    /// Timestamp quantization bucket in seconds (default 1.0s).
    pub bucket_secs: f64,
    pub network_policy: PreviewNetworkPolicy,
}

impl Default for SeekPreviewConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_dim: 280,
            max_tiles: 160,
            max_ram_bytes: 24 * 1024 * 1024,
            bucket_secs: 1.0,
            network_policy: PreviewNetworkPolicy::Auto,
        }
    }
}

impl SeekPreviewConfig {
    pub fn normalized(mut self) -> Self {
        self.max_dim = self.max_dim.clamp(64, 640);
        self.max_tiles = self.max_tiles.clamp(8, 512);
        self.max_ram_bytes = self.max_ram_bytes.clamp(1024 * 1024, 128 * 1024 * 1024);
        self.bucket_secs = if self.bucket_secs.is_finite() {
            self.bucket_secs.clamp(0.1, 30.0)
        } else {
            1.0
        };
        self
    }
}

/// Decoded or compressed thumbnail tile stored in the bounded RAM LRU cache.
#[derive(Debug, Clone)]
pub struct ThumbnailTile {
    pub timestamp_secs: f64,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// WebVTT storyboard cue (`sprite.jpg#xywh=x,y,w,h`) for zero-decode Tier-2 previews.
#[derive(Debug, Clone, PartialEq)]
pub struct StoryboardCue {
    pub start_secs: f64,
    pub end_secs: f64,
    pub uri: String,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PreviewResolution {
    /// Tier 1: Instant RAM LRU cache hit (<10us).
    RamCacheHit {
        bucket: u64,
        width: u32,
        height: u32,
        byte_len: usize,
    },
    /// Tier 2: WebVTT / HLS / DASH storyboard sprite crop (zero video decoding).
    StoryboardSprite(StoryboardCue),
    /// Tier 3: Timestamp falls inside already-buffered demux/disk-spool cache (zero network I/O).
    DemuxCacheDecode { bucket: u64, timestamp_secs: f64 },
    /// Tier 4: Schedule background keyframe worker (latest-hover-wins coalesced).
    WorkerScheduled { bucket: u64, timestamp_secs: f64 },
    /// Blocked by user policy (e.g. `--seek-preview=off` or `--seek-preview-network=cached`).
    SkippedByPolicy,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewStats {
    pub ram_hits: u64,
    pub storyboard_hits: u64,
    pub demux_cache_hits: u64,
    pub worker_scheduled: u64,
    pub worker_coalesced: u64,
    pub evicted_tiles: u64,
    pub cached_tiles: usize,
    pub cached_bytes: usize,
}

/// Native 4-tier Hover Seek-Preview Engine:
/// Tier 1: Bounded RAM LRU tile cache (tile count + hard RAM byte cap)
/// Tier 2: WebVTT / Storyboard sprite index (binary search, zero decode)
/// Tier 3: Buffered demux/disk-spool keyframe fast-path
/// Tier 4: Latest-hover-wins coalescing worker scheduler (respects network policy)
pub struct SeekPreviewEngine {
    cfg: SeekPreviewConfig,
    tiles: HashMap<u64, ThumbnailTile>,
    lru: VecDeque<u64>,
    cached_bytes: usize,
    storyboard: Vec<StoryboardCue>,
    pending_worker_bucket: Option<u64>,
    stats: PreviewStats,
}

impl SeekPreviewEngine {
    pub fn new(cfg: SeekPreviewConfig) -> Self {
        Self {
            cfg: cfg.normalized(),
            tiles: HashMap::new(),
            lru: VecDeque::new(),
            cached_bytes: 0,
            storyboard: Vec::new(),
            pending_worker_bucket: None,
            stats: PreviewStats::default(),
        }
    }

    #[inline]
    pub fn quantize(&self, ts_secs: f64) -> u64 {
        (ts_secs.max(0.0) / self.cfg.bucket_secs).floor() as u64
    }

    /// Parse a WebVTT storyboard file into sorted `StoryboardCue`s for Tier-2 lookups.
    pub fn load_webvtt_storyboard(&mut self, vtt: &str) -> usize {
        self.storyboard.clear();
        if vtt.len() > 1024 * 1024 {
            return 0;
        }
        let mut lines = vtt.lines();
        while let Some(raw) = lines.next() {
            let line = raw.trim();
            if let Some((start_s, end_s)) = line.split_once("-->") {
                let (Some(start), Some(end)) = (
                    Self::parse_vtt_ts(start_s.trim()),
                    Self::parse_vtt_ts(end_s.split_whitespace().next().unwrap_or("")),
                ) else {
                    continue;
                };
                if end <= start {
                    continue;
                }
                if let Some(payload) = lines.next() {
                    let p = payload.trim();
                    if let Some((uri, frag)) = p.split_once("#xywh=") {
                        let nums: Option<Vec<u32>> = frag
                            .split(',')
                            .map(|n| n.trim().parse().ok())
                            .collect();
                        if let Some([x, y, w, h]) = nums.as_deref() {
                            if uri.is_empty() || *w == 0 || *h == 0 ||
                                x.checked_add(*w).is_none() || y.checked_add(*h).is_none()
                            {
                                continue;
                            }
                            self.storyboard.push(StoryboardCue {
                                start_secs: start,
                                end_secs: end,
                                uri: uri.to_string(),
                                x: *x,
                                y: *y,
                                w: *w,
                                h: *h,
                            });
                        }
                    }
                }
            }
        }
        self.storyboard
            .sort_by(|a, b| a.start_secs.total_cmp(&b.start_secs));
        self.storyboard.len()
    }

    fn parse_vtt_ts(s: &str) -> Option<f64> {
        let parts: Vec<&str> = s.split(':').collect();
        let total = match parts.len() {
            2 => {
                let m: f64 = parts[0].parse().ok()?;
                let sec: f64 = parts[1].parse().ok()?;
                m * 60.0 + sec
            }
            3 => {
                let h: f64 = parts[0].parse().ok()?;
                let m: f64 = parts[1].parse().ok()?;
                let sec: f64 = parts[2].parse().ok()?;
                h * 3600.0 + m * 60.0 + sec
            }
            _ => return None,
        };
        (total.is_finite() && total >= 0.0).then_some(total)
    }

    fn lookup_storyboard(&self, ts_secs: f64) -> Option<StoryboardCue> {
        if self.storyboard.is_empty() {
            return None;
        }
        let idx = self
            .storyboard
            .partition_point(|c| c.start_secs <= ts_secs)
            .saturating_sub(1);
        let cue = &self.storyboard[idx];
        if ts_secs >= cue.start_secs && ts_secs <= cue.end_secs {
            Some(cue.clone())
        } else {
            None
        }
    }

    /// Insert a decoded/compressed tile into Tier-1 RAM cache with strict tile-count & byte-budget LRU eviction.
    pub fn put_tile(&mut self, tile: ThumbnailTile) {
        if !self.accepts_tile(tile.timestamp_secs, tile.width, tile.height, tile.data.len()) {
            return;
        }
        let bucket = self.quantize(tile.timestamp_secs);
        let tile_bytes = tile.data.len();

        if let Some(old) = self.tiles.remove(&bucket) {
            self.cached_bytes = self.cached_bytes.saturating_sub(old.data.len());
            self.lru.retain(|&b| b != bucket);
        }

        while (self.tiles.len() >= self.cfg.max_tiles
            || self.cached_bytes.saturating_add(tile_bytes) > self.cfg.max_ram_bytes)
            && !self.lru.is_empty()
        {
            if let Some(victim) = self.lru.pop_front() {
                if let Some(removed) = self.tiles.remove(&victim) {
                    self.cached_bytes = self.cached_bytes.saturating_sub(removed.data.len());
                    self.stats.evicted_tiles += 1;
                }
            }
        }

        if tile_bytes <= self.cfg.max_ram_bytes {
            self.cached_bytes += tile_bytes;
            self.tiles.insert(bucket, tile);
            self.lru.push_back(bucket);
        }
        if self.pending_worker_bucket == Some(bucket) {
            self.pending_worker_bucket = None;
        }
        self.stats.cached_tiles = self.tiles.len();
        self.stats.cached_bytes = self.cached_bytes;
    }

    pub fn accepts_tile(&self, timestamp: f64, width: u32, height: u32, len: usize) -> bool {
        timestamp.is_finite() && timestamp >= 0.0 &&
            width > 0 && width <= self.cfg.max_dim &&
            height > 0 && height <= self.cfg.max_dim &&
            len > 0 && len <= self.cfg.max_ram_bytes
    }

    pub fn cached_tile(&self, timestamp: f64) -> Option<&[u8]> {
        self.tiles.get(&self.quantize(timestamp)).map(|tile| tile.data.as_slice())
    }

    pub fn storyboard_uri(&self, timestamp: f64) -> Option<&str> {
        if !timestamp.is_finite() || timestamp < 0.0 {
            return None;
        }
        self.storyboard
            .iter()
            .find(|c| timestamp >= c.start_secs && timestamp < c.end_secs)
            .map(|c| c.uri.as_str())
    }

    /// Resolve a hover-bar preview request through the 4-tier hierarchy.
    pub fn resolve_hover(
        &mut self,
        ts_secs: f64,
        is_network_stream: bool,
        in_demux_or_spool_cache: bool,
    ) -> PreviewResolution {
        if !self.cfg.enabled || !ts_secs.is_finite() || ts_secs < 0.0 {
            return PreviewResolution::SkippedByPolicy;
        }
        if is_network_stream && self.cfg.network_policy == PreviewNetworkPolicy::Off {
            return PreviewResolution::SkippedByPolicy;
        }

        let bucket = self.quantize(ts_secs);

        // Tier 1: Instant RAM LRU cache hit
        if let Some(tile) = self.tiles.get(&bucket) {
            let w = tile.width;
            let h = tile.height;
            let len = tile.data.len();
            self.lru.retain(|&b| b != bucket);
            self.lru.push_back(bucket);
            self.stats.ram_hits += 1;
            return PreviewResolution::RamCacheHit {
                bucket,
                width: w,
                height: h,
                byte_len: len,
            };
        }

        // Tier 2: WebVTT / Storyboard sprite sheet (zero decoding)
        if let Some(cue) = self.lookup_storyboard(ts_secs) {
            self.stats.storyboard_hits += 1;
            return PreviewResolution::StoryboardSprite(cue);
        }

        // Tier 3: Already-buffered demux/disk-spool frame (zero network traffic)
        if in_demux_or_spool_cache {
            self.stats.demux_cache_hits += 1;
            return PreviewResolution::DemuxCacheDecode {
                bucket,
                timestamp_secs: ts_secs,
            };
        }

        // Tier 4: Local/remote background worker with latest-hover-wins coalescing
        if is_network_stream && self.cfg.network_policy == PreviewNetworkPolicy::CachedOnly {
            return PreviewResolution::SkippedByPolicy;
        }

        if let Some(prev) = self.pending_worker_bucket.replace(bucket) {
            if prev != bucket {
                self.stats.worker_coalesced += 1;
            }
        }
        self.stats.worker_scheduled += 1;
        PreviewResolution::WorkerScheduled {
            bucket,
            timestamp_secs: ts_secs,
        }
    }

    pub fn get_tile(&self, bucket: u64) -> Option<&ThumbnailTile> {
        self.tiles.get(&bucket)
    }

    pub fn stats(&self) -> PreviewStats {
        self.stats
    }

    pub fn config(&self) -> &SeekPreviewConfig {
        &self.cfg
    }
}
