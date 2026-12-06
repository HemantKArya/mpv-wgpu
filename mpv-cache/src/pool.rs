use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const NUM_SHARDS: usize = 8;

#[repr(align(64))]
struct Shard {
    items: Mutex<Vec<usize>>,
}

static NEXT_TID_HASH: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    static SHARD_HINT: Cell<usize> = Cell::new(NEXT_TID_HASH.fetch_add(1, Ordering::Relaxed) % NUM_SHARDS);
}

/// 8-way cache-line-padded sharded packet freelist eliminating global demux packet lock
/// contention while enforcing a hard per-shard cap to bound idle memory.
pub struct ShardedPacketPool {
    shards: [Shard; NUM_SHARDS],
    per_shard_cap: usize,
}

impl ShardedPacketPool {
    pub fn new(per_shard_cap: usize) -> Self {
        Self {
            shards: std::array::from_fn(|_| Shard {
                items: Mutex::new(Vec::with_capacity(64)),
            }),
            per_shard_cap: per_shard_cap.max(16),
        }
    }

    #[inline]
    fn thread_shard(&self) -> usize {
        SHARD_HINT.with(|c| c.get())
    }

    /// Pushes `ptr` onto the caller's thread-local shard.
    /// Returns `true` if cached, `false` if shard is at capacity (caller must free `ptr`).
    pub fn push(&self, ptr: *mut c_void) -> bool {
        if ptr.is_null() {
            return true;
        }
        let idx = self.thread_shard();
        let mut guard = self.shards[idx].items.lock().unwrap();
        if guard.len() >= self.per_shard_cap {
            return false;
        }
        guard.push(ptr as usize);
        true
    }

    /// Pops a packet from the caller's thread-local shard or steals from another shard.
    pub fn pop(&self) -> *mut c_void {
        let start = self.thread_shard();
        for offset in 0..NUM_SHARDS {
            let idx = (start + offset) % NUM_SHARDS;
            let Ok(mut guard) = self.shards[idx].items.try_lock() else {
                continue;
            };
            if let Some(addr) = guard.pop() {
                return addr as *mut c_void;
            }
        }
        // Fallback blocking check on local shard only
        let mut guard = self.shards[start].items.lock().unwrap();
        guard
            .pop()
            .map(|a| a as *mut c_void)
            .unwrap_or(std::ptr::null_mut())
    }

    /// Drains all shards, calling `free_cb` outside shard locks.
    pub fn drain_all(&self, free_cb: Option<unsafe extern "C" fn(*mut c_void)>) {
        let mut to_free = Vec::new();
        for s in &self.shards {
            let mut guard = s.items.lock().unwrap();
            to_free.extend(guard.drain(..));
        }
        if let Some(cb) = free_cb {
            for addr in to_free {
                unsafe { cb(addr as *mut c_void) };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn sharded_pool_multithread_cap_and_steal() {
        let pool = Arc::new(ShardedPacketPool::new(32));
        let mut handles = Vec::new();
        for t in 0..8usize {
            let p = pool.clone();
            handles.push(thread::spawn(move || {
                for i in 1..=100usize {
                    let ptr = ((t + 1) * 10000 + i * 16) as *mut c_void;
                    let _ = p.push(ptr);
                }
                let mut popped = 0usize;
                for _ in 0..50 {
                    if !p.pop().is_null() {
                        popped += 1;
                    }
                }
                assert!(popped > 0);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let drained = AtomicUsize::new(0);
        for s in &pool.shards {
            let mut g = s.items.lock().unwrap();
            assert!(g.len() <= 32);
            drained.fetch_add(g.drain(..).count(), Ordering::Relaxed);
        }
        assert!(drained.load(Ordering::Relaxed) <= 8 * 32);
    }
}
