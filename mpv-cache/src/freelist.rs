use parking_lot::Mutex;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Size classes (powers of two from 4 KiB up to 4 MiB) for packet buffers.
const SIZE_CLASSES: [usize; 11] = [
    4 * 1024,
    8 * 1024,
    16 * 1024,
    32 * 1024,
    64 * 1024,
    128 * 1024,
    256 * 1024,
    512 * 1024,
    1024 * 1024,
    2 * 1024 * 1024,
    4 * 1024 * 1024,
];

#[repr(align(64))]
struct CacheAlignedShard {
    bins: Mutex<[Vec<Vec<u8>>; SIZE_CLASSES.len()]>,
}

impl CacheAlignedShard {
    fn new() -> Self {
        Self {
            bins: Mutex::new(std::array::from_fn(|_| Vec::with_capacity(16))),
        }
    }
}

/// Cache-line-aligned sharded packet freelist eliminating allocator contention
/// between demuxer, network reader, and decoder threads.
pub struct ShardedPacketFreelist {
    shards: Vec<CacheAlignedShard>,
    max_cached_bytes: usize,
    cached_bytes: AtomicUsize,
    in_use_bytes: AtomicUsize,
}

impl ShardedPacketFreelist {
    pub fn new(max_cached_bytes: usize, shard_count: usize) -> Self {
        let count = shard_count.clamp(1, 64).next_power_of_two();
        let shards = (0..count).map(|_| CacheAlignedShard::new()).collect();
        Self {
            shards,
            max_cached_bytes,
            cached_bytes: AtomicUsize::new(0),
            in_use_bytes: AtomicUsize::new(0),
        }
    }

    fn size_class_index(size: usize) -> Option<usize> {
        SIZE_CLASSES.iter().position(|&c| c >= size)
    }

    fn shard_index(&self) -> usize {
        let mut h = DefaultHasher::new();
        std::thread::current().id().hash(&mut h);
        (h.finish() as usize) & (self.shards.len() - 1)
    }

    /// Acquire a packet buffer with at least `min_size` bytes capacity.
    pub fn acquire(&self, min_size: usize) -> Vec<u8> {
        let Some(cls) = Self::size_class_index(min_size) else {
            let v = Vec::with_capacity(min_size);
            self.in_use_bytes.fetch_add(v.capacity(), Ordering::Relaxed);
            return v;
        };

        let shard = &self.shards[self.shard_index()];
        let maybe_buf = {
            let mut bins = shard.bins.lock();
            bins[cls].pop()
        };

        if let Some(mut buf) = maybe_buf {
            self.cached_bytes.fetch_sub(buf.capacity(), Ordering::Relaxed);
            self.in_use_bytes.fetch_add(buf.capacity(), Ordering::Relaxed);
            buf.clear();
            buf
        } else {
            let cap = SIZE_CLASSES[cls];
            let v = Vec::with_capacity(cap);
            self.in_use_bytes.fetch_add(v.capacity(), Ordering::Relaxed);
            v
        }
    }

    /// Return a packet buffer to its size-class shard or drop it if cache budget is full.
    pub fn release(&self, mut buf: Vec<u8>) {
        let cap = buf.capacity();
        self.in_use_bytes.fetch_sub(cap, Ordering::Relaxed);

        let Some(cls) = SIZE_CLASSES.iter().position(|&c| c == cap) else {
            return;
        };

        let current_cached = self.cached_bytes.load(Ordering::Relaxed);
        if current_cached.saturating_add(cap) > self.max_cached_bytes {
            return;
        }

        buf.clear();
        let shard = &self.shards[self.shard_index()];
        let mut bins = shard.bins.lock();
        if bins[cls].len() < 64 {
            bins[cls].push(buf);
            self.cached_bytes.fetch_add(cap, Ordering::Relaxed);
        }
    }

    pub fn bytes_in_use(&self) -> usize {
        self.in_use_bytes.load(Ordering::Relaxed)
    }

    pub fn bytes_cached(&self) -> usize {
        self.cached_bytes.load(Ordering::Relaxed)
    }
}
