use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};

#[repr(align(64))]
struct CacheAligned<T>(T);

/// Wait-free single-producer single-consumer byte ring buffer for real-time audio callbacks.
/// Producer updates `write_idx`, consumer updates `read_idx` — both cache-line padded to avoid
/// false sharing across threads, with zero heap allocations and zero mutexes on push/pop.
pub struct SpscAudioRing {
    mask: usize,
    capacity: usize,
    buf: UnsafeCell<Box<[u8]>>,
    write_idx: CacheAligned<AtomicUsize>,
    read_idx: CacheAligned<AtomicUsize>,
}

unsafe impl Send for SpscAudioRing {}
unsafe impl Sync for SpscAudioRing {}

impl SpscAudioRing {
    pub fn new(min_capacity_bytes: usize) -> Self {
        let cap = min_capacity_bytes.max(1024).next_power_of_two();
        Self {
            mask: cap - 1,
            capacity: cap,
            buf: UnsafeCell::new(vec![0u8; cap].into_boxed_slice()),
            write_idx: CacheAligned(AtomicUsize::new(0)),
            read_idx: CacheAligned(AtomicUsize::new(0)),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn available_read(&self) -> usize {
        let w = self.write_idx.0.load(Ordering::Acquire);
        let r = self.read_idx.0.load(Ordering::Relaxed);
        w.wrapping_sub(r)
    }

    pub fn available_write(&self) -> usize {
        let w = self.write_idx.0.load(Ordering::Relaxed);
        let r = self.read_idx.0.load(Ordering::Acquire);
        self.capacity - w.wrapping_sub(r)
    }

    /// Producer pushes up to `data.len()` bytes without blocking or allocating.
    pub fn push(&self, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let w = self.write_idx.0.load(Ordering::Relaxed);
        let r = self.read_idx.0.load(Ordering::Acquire);
        let free = self.capacity - w.wrapping_sub(r);
        let to_write = data.len().min(free);
        if to_write == 0 {
            return 0;
        }

        let start = w & self.mask;
        let first = to_write.min(self.capacity - start);
        let second = to_write - first;

        // SAFETY: SPSC contract ensures indices [w, w + to_write) are exclusively owned by producer
        // while `write_idx` has not yet been published with Release ordering.
        unsafe {
            let buf = &mut *self.buf.get();
            buf[start..start + first].copy_from_slice(&data[..first]);
            if second > 0 {
                buf[..second].copy_from_slice(&data[first..to_write]);
            }
        }

        self.write_idx
            .0
            .store(w.wrapping_add(to_write), Ordering::Release);
        to_write
    }

    /// Consumer pops up to `out.len()` bytes without blocking, allocating, or locking.
    pub fn pop(&self, out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let w = self.write_idx.0.load(Ordering::Acquire);
        let r = self.read_idx.0.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r);
        let to_read = out.len().min(avail);
        if to_read == 0 {
            return 0;
        }

        let start = r & self.mask;
        let first = to_read.min(self.capacity - start);
        let second = to_read - first;

        // SAFETY: SPSC contract ensures [r, r + to_read) was published before `write_idx` Release store.
        unsafe {
            let buf = &*self.buf.get();
            out[..first].copy_from_slice(&buf[start..start + first]);
            if second > 0 {
                out[first..to_read].copy_from_slice(&buf[..second]);
            }
        }

        self.read_idx
            .0
            .store(r.wrapping_add(to_read), Ordering::Release);
        to_read
    }

    /// Resets the ring empty. Must only be called when consumer fast-path is quiesced
    /// or while holding the state lock with consumer fast-path disabled.
    pub fn clear(&self) {
        let w = self.write_idx.0.load(Ordering::Acquire);
        self.read_idx.0.store(w, Ordering::Release);
    }
}

/// Pre-allocated scratch buffer for audio format conversion so the real-time
/// audio thread avoids malloc/free jitter.
pub struct ConvertScratch {
    buf: Vec<u8>,
}

impl ConvertScratch {
    pub fn new(initial_cap: usize) -> Self {
        Self {
            buf: vec![0u8; initial_cap],
        }
    }

    pub fn ensure(&mut self, needed: usize) -> *mut u8 {
        if needed > self.buf.len() {
            self.buf.resize(needed.next_power_of_two(), 0);
        }
        self.buf.as_mut_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn spsc_wraparound_and_stress() {
        let ring = Arc::new(SpscAudioRing::new(4096));
        let total = 2_000_000usize;

        let prod = {
            let ring = ring.clone();
            thread::spawn(move || {
                let mut sent = 0usize;
                let mut chunk = [0u8; 313];
                while sent < total {
                    let rem = (total - sent).min(chunk.len());
                    for (i, b) in chunk[..rem].iter_mut().enumerate() {
                        *b = ((sent + i) & 0xff) as u8;
                    }
                    let n = ring.push(&chunk[..rem]);
                    sent += n;
                    if n == 0 {
                        thread::yield_now();
                    }
                }
            })
        };

        let mut recvd = 0usize;
        let mut out = [0u8; 257];
        while recvd < total {
            let n = ring.pop(&mut out);
            for (i, &b) in out[..n].iter().enumerate() {
                assert_eq!(b, ((recvd + i) & 0xff) as u8);
            }
            recvd += n;
            if n == 0 {
                thread::yield_now();
            }
        }
        prod.join().unwrap();
    }
}
