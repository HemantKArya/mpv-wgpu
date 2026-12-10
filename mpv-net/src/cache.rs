use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use bytes::Bytes;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DiskCacheMode {
    #[default]
    Auto = 0,
    Off = 1,
    On = 2,
}

static SPOOL_SEQ: AtomicU64 = AtomicU64::new(1);

struct DiskSpool {
    path: PathBuf,
    file: Option<File>,
    slots: BTreeMap<u64, (u64, usize)>,
    used_bytes: u64,
    next_offset: u64,
    max_bytes: u64,
}

impl DiskSpool {
    fn new(dir: Option<&Path>, max_bytes: u64) -> Result<Self, String> {
        let base_dir = dir
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let _ = std::fs::create_dir_all(&base_dir);
        let pid = std::process::id();
        let mut last_err = String::new();
        for _ in 0..8 {
            let seq = SPOOL_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = base_dir.join(format!("mpv-net-spool-{pid}-{seq}.bin"));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        slots: BTreeMap::new(),
                        used_bytes: 0,
                        next_offset: 0,
                        max_bytes: max_bytes.max(1024 * 1024),
                    });
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }
        Err(format!("Failed to create disk spool file: {last_err}"))
    }

    fn write_chunk(&mut self, idx: u64, data: &[u8]) -> bool {
        if let Some(&(off, len)) = self.slots.get(&idx) {
            if len == data.len() {
                if let Some(ref mut f) = self.file {
                    if f.seek(SeekFrom::Start(off)).is_ok() && f.write_all(data).is_ok() {
                        return true;
                    }
                }
                return false;
            }
        }

        let need = data.len() as u64;
        if self.used_bytes.saturating_add(need) > self.max_bytes {
            return false;
        }
        let Some(ref mut f) = self.file else {
            return false;
        };
        let off = self.next_offset;
        if f.seek(SeekFrom::Start(off)).is_err() || f.write_all(data).is_err() {
            return false;
        }
        if let Some((_, old_len)) = self.slots.insert(idx, (off, data.len())) {
            self.used_bytes = self.used_bytes.saturating_sub(old_len as u64);
        }
        self.next_offset = off.saturating_add(need);
        self.used_bytes = self.used_bytes.saturating_add(need);
        true
    }

    fn read_chunk(&mut self, idx: u64) -> Option<Bytes> {
        let &(off, len) = self.slots.get(&idx)?;
        let f = self.file.as_mut()?;
        if f.seek(SeekFrom::Start(off)).is_err() {
            return None;
        }
        let mut buf = vec![0u8; len];
        if f.read_exact(&mut buf).is_err() {
            return None;
        }
        Some(Bytes::from(buf))
    }
}

struct DiskSpoolHolder {
    spool: Option<DiskSpool>,
    disk_dir: Option<PathBuf>,
    max_disk_bytes: u64,
    init_failed: bool,
}

/// Thread-safe handle for spilling and reading evicted chunks on a blocking
/// worker thread without holding the RAM cache mutex.
pub struct DiskSpoolHandle {
    inner: Mutex<DiskSpoolHolder>,
}

impl DiskSpoolHandle {
    pub fn new(disk_dir: Option<String>, max_disk_bytes: u64) -> Self {
        Self {
            inner: Mutex::new(DiskSpoolHolder {
                spool: None,
                disk_dir: disk_dir.filter(|s| !s.is_empty()).map(PathBuf::from),
                max_disk_bytes: max_disk_bytes.max(1024 * 1024),
                init_failed: false,
            }),
        }
    }

    pub fn write_chunk(&self, idx: u64, data: &[u8]) -> bool {
        let mut h = self.inner.lock().unwrap();
        if h.spool.is_none() && !h.init_failed {
            match DiskSpool::new(h.disk_dir.as_deref(), h.max_disk_bytes) {
                Ok(sp) => h.spool = Some(sp),
                Err(_) => {
                    h.init_failed = true;
                    return false;
                }
            }
        }
        h.spool
            .as_mut()
            .is_some_and(|sp| sp.write_chunk(idx, data))
    }

    pub fn read_chunk(&self, idx: u64) -> Option<Bytes> {
        let mut h = self.inner.lock().unwrap();
        h.spool.as_mut().and_then(|sp| sp.read_chunk(idx))
    }
}

impl Drop for DiskSpool {
    fn drop(&mut self) {
        // Close handle before unlinking so Windows/Android clean up deterministically
        drop(self.file.take());
        let _ = std::fs::remove_file(&self.path);
    }
}

pub struct SparseSpoolCache {
    ram_chunks: BTreeMap<u64, Bytes>,
    ram_bytes: usize,
    max_ram_bytes: usize,
    chunk_size: usize,
    disk_mode: DiskCacheMode,
    pending_spill: HashMap<u64, Bytes>,
    pending_spill_bytes: usize,
    disk_keys: BTreeSet<u64>,
    disk_bytes_written: u64,
    pub in_flight: HashSet<u64>,
    pub epoch: u64,
    pub seek_cancel: CancellationToken,
    pub contiguous_high_water: u64,
    pub(crate) chunk_errors: HashMap<u64, String>,
}

impl SparseSpoolCache {
    pub fn new(
        max_ram_bytes: usize,
        chunk_size: usize,
        disk_mode: DiskCacheMode,
        seek_cancel: CancellationToken,
    ) -> Self {
        Self {
            ram_chunks: BTreeMap::new(),
            ram_bytes: 0,
            max_ram_bytes: max_ram_bytes.max(chunk_size * 2),
            chunk_size: chunk_size.max(16 * 1024),
            disk_mode,
            pending_spill: HashMap::new(),
            pending_spill_bytes: 0,
            disk_keys: BTreeSet::new(),
            disk_bytes_written: 0,
            in_flight: HashSet::new(),
            epoch: 0,
            seek_cancel,
            contiguous_high_water: 0,
            chunk_errors: HashMap::new(),
        }
    }

    pub fn insert_initial(&mut self, idx: u64, data: Bytes) {
        if let Some(old) = self.ram_chunks.insert(idx, data.clone()) {
            self.ram_bytes = self.ram_bytes.saturating_sub(old.len());
        }
        self.ram_bytes = self.ram_bytes.saturating_add(data.len());
    }

    pub fn contains(&self, idx: u64) -> bool {
        self.ram_chunks.contains_key(&idx)
            || self.pending_spill.contains_key(&idx)
            || self.disk_keys.contains(&idx)
    }

    pub fn get_ram_or_pending(&self, idx: u64) -> Option<Bytes> {
        self.ram_chunks
            .get(&idx)
            .cloned()
            .or_else(|| self.pending_spill.get(&idx).cloned())
    }

    pub fn has_on_disk(&self, idx: u64) -> bool {
        self.disk_keys.contains(&idx)
    }

    pub fn insert(
        &mut self,
        idx: u64,
        data: Bytes,
        cur_idx: u64,
        is_sequential: bool,
    ) -> Vec<(u64, Bytes)> {
        self.in_flight.remove(&idx);
        self.insert_ram_only(idx, data, cur_idx, is_sequential)
    }

    pub fn insert_ram_only(
        &mut self,
        idx: u64,
        data: Bytes,
        cur_idx: u64,
        is_sequential: bool,
    ) -> Vec<(u64, Bytes)> {
        self.remove_pending_spill(idx);
        if let Some(old) = self.ram_chunks.insert(idx, data.clone()) {
            self.ram_bytes = self.ram_bytes.saturating_sub(old.len());
        }
        self.ram_bytes = self.ram_bytes.saturating_add(data.len());
        self.evict_excess(idx, cur_idx, is_sequential)
    }

    fn remove_pending_spill(&mut self, idx: u64) {
        if let Some(bytes) = self.pending_spill.remove(&idx) {
            self.pending_spill_bytes -= bytes.len();
        }
    }

    pub fn mark_spilled(&mut self, idx: u64, written_len: usize, ok: bool) {
        self.remove_pending_spill(idx);
        if ok && self.disk_keys.insert(idx) {
            self.disk_bytes_written = self.disk_bytes_written.saturating_add(written_len as u64);
        }
    }

    pub(crate) fn forget_disk_chunk(&mut self, idx: u64, total: u64) {
        if self.disk_keys.remove(&idx) {
            let remaining = total.saturating_sub(idx.saturating_mul(self.chunk_size as u64));
            self.disk_bytes_written = self.disk_bytes_written
                .saturating_sub(remaining.min(self.chunk_size as u64));
        }
    }

    pub(crate) fn complete_chunk_len(&self, idx: u64) -> u64 {
        self.ram_chunks
            .get(&idx)
            .or_else(|| self.pending_spill.get(&idx))
            .map_or_else(|| {
                if self.disk_keys.contains(&idx) { self.chunk_size as u64 } else { 0 }
            }, |chunk| chunk.len() as u64)
    }

    fn evict_excess(
        &mut self,
        protect_idx: u64,
        cur_idx: u64,
        is_sequential: bool,
    ) -> Vec<(u64, Bytes)> {
        let back_keep = (self.max_ram_bytes / (4 * self.chunk_size)).max(2) as u64;
        let min_keep = cur_idx.saturating_sub(back_keep);
        let should_spill = match self.disk_mode {
            DiskCacheMode::Off => false,
            DiskCacheMode::Auto | DiskCacheMode::On => true,
        };
        let mut spilled = Vec::new();

        while self.ram_bytes > self.max_ram_bytes && self.ram_chunks.len() > 2 {
            let behind_key = self
                .ram_chunks
                .keys()
                .next()
                .copied()
                .filter(|&k| k < min_keep && k != protect_idx && k != cur_idx);
            let evict_key = behind_key.or_else(|| {
                self.ram_chunks
                    .keys()
                    .copied()
                    .filter(|&k| {
                        k != protect_idx && k != cur_idx &&
                            (!is_sequential || k < cur_idx || self.disk_keys.contains(&k))
                    })
                    .max_by_key(|&k| k.abs_diff(cur_idx))
            }).unwrap_or(protect_idx);
            if evict_key == protect_idx || evict_key == cur_idx {
                break;
            }
            if let Some(removed) = self.ram_chunks.remove(&evict_key) {
                self.ram_bytes = self.ram_bytes.saturating_sub(removed.len());
                // Bound pending writes separately from the resident cache.
                // Slow storage must not turn a seek burst into a RAM backlog.
                if should_spill && !self.disk_keys.contains(&evict_key) &&
                    !self.pending_spill.contains_key(&evict_key) &&
                    removed.len() <= self.max_ram_bytes.saturating_sub(self.pending_spill_bytes)
                {
                    self.pending_spill_bytes += removed.len();
                    self.pending_spill.insert(evict_key, removed.clone());
                    spilled.push((evict_key, removed));
                }
            } else {
                break;
            }
        }
        spilled
    }

    pub fn ram_bytes(&self) -> u64 {
        self.ram_bytes.saturating_add(self.pending_spill_bytes) as u64
    }

    pub fn disk_bytes(&self) -> u64 {
        self.disk_bytes_written
    }

    pub fn cached_byte_range(&self, total_size: Option<u64>) -> (u64, u64) {
        let mut min_idx: Option<u64> = None;
        let mut max_idx: Option<u64> = None;

        if let (Some(&first), Some(&last)) =
            (self.ram_chunks.keys().next(), self.ram_chunks.keys().next_back())
        {
            min_idx = Some(first);
            max_idx = Some(last);
        }
        if let (Some(&sf), Some(&sl)) =
            (self.disk_keys.first(), self.disk_keys.last())
        {
            min_idx = Some(min_idx.map_or(sf, |m| m.min(sf)));
            max_idx = Some(max_idx.map_or(sl, |m| m.max(sl)));
        }
        for &pk in self.pending_spill.keys() {
            min_idx = Some(min_idx.map_or(pk, |m| m.min(pk)));
            max_idx = Some(max_idx.map_or(pk, |m| m.max(pk)));
        }

        let (Some(lo), Some(hi)) = (min_idx, max_idx) else {
            return (0, 0);
        };
        let csz = self.chunk_size as u64;
        let start = lo.saturating_mul(csz);
        let hi_len = self
            .ram_chunks
            .get(&hi)
            .or_else(|| self.pending_spill.get(&hi))
            .map_or(csz, |b| b.len() as u64);
        let mut end = hi.saturating_mul(csz).saturating_add(hi_len);
        if let Some(t) = total_size {
            end = end.min(t);
        }
        (start, end)
    }
}
