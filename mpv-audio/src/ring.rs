use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[repr(align(64))]
struct CachePaddedAtomic(AtomicUsize);

/// Wait-free Single-Producer Single-Consumer (SPSC) audio ring buffer for `f32` samples.
///
/// Head and tail indices sit on separate 64-byte cache lines to eliminate false sharing
/// between the audio decoder thread and the real-time audio output callback thread.
pub struct SpscAudioRing {
    buf: Box<[UnsafeCell<f32>]>,
    mask: usize,
    head: CachePaddedAtomic,
    tail: CachePaddedAtomic,
    reading: AtomicBool,
    writing: AtomicBool,
}

// SAFETY: The guards allow at most one operation on each end. Published
// head/tail indices order access to the shared buffer between the two ends.
unsafe impl Sync for SpscAudioRing {}
unsafe impl Send for SpscAudioRing {}

impl SpscAudioRing {
    pub fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(64).next_power_of_two();
        let mut v = Vec::with_capacity(cap);
        for _ in 0..cap {
            v.push(UnsafeCell::new(0.0f32));
        }
        Self {
            buf: v.into_boxed_slice(),
            mask: cap - 1,
            head: CachePaddedAtomic(AtomicUsize::new(0)),
            tail: CachePaddedAtomic(AtomicUsize::new(0)),
            reading: AtomicBool::new(false),
            writing: AtomicBool::new(false),
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    pub fn available_read(&self) -> usize {
        let head = self.head.0.load(Ordering::Acquire);
        let tail = self.tail.0.load(Ordering::Acquire);
        tail.wrapping_sub(head).min(self.capacity())
    }

    #[inline]
    pub fn available_write(&self) -> usize {
        self.capacity() - self.available_read()
    }

    /// Push as many samples as fit without blocking; returns number of samples written.
    pub fn write(&self, samples: &[f32]) -> usize {
        if self.writing.swap(true, Ordering::Acquire) {
            return 0;
        }
        let tail = self.tail.0.load(Ordering::Relaxed);
        let head = self.head.0.load(Ordering::Acquire);
        let free = self.capacity() - tail.wrapping_sub(head);
        let to_write = samples.len().min(free);

        for (i, &sample) in samples[..to_write].iter().enumerate() {
            let idx = (tail.wrapping_add(i)) & self.mask;
            unsafe {
                *self.buf[idx].get() = sample;
            }
        }
        self.tail.0.store(tail.wrapping_add(to_write), Ordering::Release);
        self.writing.store(false, Ordering::Release);
        to_write
    }

    /// Pop up to `out.len()` samples without blocking; returns number of samples read.
    pub fn read(&self, out: &mut [f32]) -> usize {
        if self.reading.swap(true, Ordering::Acquire) {
            return 0;
        }
        let head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Acquire);
        let avail = tail.wrapping_sub(head);
        let to_read = out.len().min(avail);

        for (i, slot) in out[..to_read].iter_mut().enumerate() {
            let idx = (head.wrapping_add(i)) & self.mask;
            unsafe {
                *slot = *self.buf[idx].get();
            }
        }
        self.head.0.store(head.wrapping_add(to_read), Ordering::Release);
        self.reading.store(false, Ordering::Release);
        to_read
    }
}
