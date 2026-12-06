use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(unix)]
use std::os::unix::fs::FileExt;
#[cfg(windows)]
use std::os::windows::fs::FileExt;

const WRITE_BUF_CAP: usize = 64 * 1024;
static SPOOL_SEQ: AtomicU64 = AtomicU64::new(1);

/// Indexed, buffered temporary disk spool for demuxer packets.
/// Batches small sequential appends in a 64 KiB buffer and flushes before
/// random-access `pread` / `read_record` lookups.
pub struct IndexedDiskSpool {
    file: File,
    path: PathBuf,
    unlink_on_drop: bool,
    write_buf: Vec<u8>,
    file_size: u64,
    total_size_atomic: AtomicU64,
    records: HashMap<u64, u32>,
}

impl IndexedDiskSpool {
    /// Creates a spool file inside `dir` (or OS temp dir if `None`/empty).
    /// `unlink_mode`: `2` = immediate unlink (Unix), `1` = delete on Drop, `0` = keep file.
    pub fn create(dir: Option<&str>, unlink_mode: i32) -> Result<Self, String> {
        let base_dir = match dir {
            Some(d) if !d.is_empty() => PathBuf::from(d),
            _ => std::env::temp_dir(),
        };
        fs::create_dir_all(&base_dir)
            .map_err(|e| format!("Failed creating cache dir {}: {e}", base_dir.display()))?;

        let pid = std::process::id();
        let mut last_err = String::new();
        for _ in 0..32 {
            let seq = SPOOL_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base_dir.join(format!("mpv-cache-{pid}-{seq}.dat"));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(file) => {
                    #[cfg_attr(not(unix), allow(unused_mut))]
                    let mut unlink_on_drop = unlink_mode >= 1;
                    if unlink_mode >= 2 {
                        #[cfg(unix)]
                        {
                            if fs::remove_file(&candidate).is_ok() {
                                unlink_on_drop = false;
                            }
                        }
                    }
                    return Ok(Self {
                        file,
                        path: candidate,
                        unlink_on_drop,
                        write_buf: Vec::with_capacity(WRITE_BUF_CAP),
                        file_size: 0,
                        total_size_atomic: AtomicU64::new(0),
                        records: HashMap::new(),
                    });
                }
                Err(e) => last_err = format!("{e}"),
            }
        }
        Err(format!("Failed creating unique cache file in {}: {last_err}", base_dir.display()))
    }

    pub fn size(&self) -> u64 {
        self.total_size_atomic.load(Ordering::Relaxed)
    }

    fn flush_write_buf(&mut self) -> Result<(), String> {
        if self.write_buf.is_empty() {
            return Ok(());
        }
        self.file
            .seek(SeekFrom::End(0))
            .map_err(|e| format!("Spool seek end failed: {e}"))?;
        self.file
            .write_all(&self.write_buf)
            .map_err(|e| format!("Spool write flush failed: {e}"))?;
        self.write_buf.clear();
        Ok(())
    }

    pub fn write_record(&mut self, data: &[u8]) -> Result<u64, String> {
        let len_u32 = u32::try_from(data.len()).map_err(|_| "Record exceeds u32 max".to_string())?;
        let pos = self.file_size;

        if self.write_buf.len() + data.len() > WRITE_BUF_CAP {
            self.flush_write_buf()?;
        }

        if data.len() >= WRITE_BUF_CAP {
            self.file
                .seek(SeekFrom::End(0))
                .map_err(|e| format!("Spool seek end failed: {e}"))?;
            self.file
                .write_all(data)
                .map_err(|e| format!("Spool direct write failed: {e}"))?;
        } else {
            self.write_buf.extend_from_slice(data);
        }

        self.file_size += data.len() as u64;
        self.total_size_atomic.store(self.file_size, Ordering::Relaxed);
        self.records.insert(pos, len_u32);
        Ok(pos)
    }

    pub fn record_len(&self, pos: u64) -> Option<u32> {
        self.records.get(&pos).copied()
    }

    pub fn read_record(&mut self, pos: u64, dst: &mut [u8]) -> Result<usize, String> {
        let len = self
            .records
            .get(&pos)
            .copied()
            .ok_or_else(|| format!("Unknown spool record at offset {pos}"))? as usize;
        if dst.len() < len {
            return Err(format!("Read buffer {} < record len {len}", dst.len()));
        }
        self.flush_write_buf()?;
        let target = &mut dst[..len];
        #[cfg(unix)]
        {
            self.file
                .read_exact_at(target, pos)
                .map_err(|e| format!("Spool pread at {pos} failed: {e}"))?;
        }
        #[cfg(all(not(unix), windows))]
        {
            let mut read = 0usize;
            while read < len {
                let n = self
                    .file
                    .seek_read(&mut target[read..], pos + read as u64)
                    .map_err(|e| format!("Spool seek_read failed: {e}"))?;
                if n == 0 {
                    return Err("Unexpected spool EOF".to_string());
                }
                read += n;
            }
        }
        Ok(len)
    }
}

impl Drop for IndexedDiskSpool {
    fn drop(&mut self) {
        let _ = self.flush_write_buf();
        if self.unlink_on_drop {
            let _ = fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spool_buffered_write_random_read_and_unlink() {
        let tmp = std::env::temp_dir().join(format!("mpv_cache_test_{}", std::process::id()));
        let path_copy;
        {
            let mut spool = IndexedDiskSpool::create(tmp.to_str(), 1).unwrap();
            path_copy = spool.path.clone();
            assert!(path_copy.exists());

            let r0 = spool.write_record(b"hello_small_packet").unwrap();
            let big = vec![0xABu8; 100_000];
            let r1 = spool.write_record(&big).unwrap();
            let r2 = spool.write_record(b"tail_packet").unwrap();

            assert_eq!(spool.record_len(r0), Some(18));
            assert_eq!(spool.record_len(r1), Some(100_000));

            let mut buf0 = vec![0u8; 18];
            assert_eq!(spool.read_record(r0, &mut buf0).unwrap(), 18);
            assert_eq!(&buf0, b"hello_small_packet");

            let mut buf2 = vec![0u8; 11];
            assert_eq!(spool.read_record(r2, &mut buf2).unwrap(), 11);
            assert_eq!(&buf2, b"tail_packet");

            let mut buf1 = vec![0u8; 100_000];
            assert_eq!(spool.read_record(r1, &mut buf1).unwrap(), 100_000);
            assert!(buf1.iter().all(|&b| b == 0xAB));
        }
        assert!(!path_copy.exists());
        let _ = fs::remove_dir(&tmp);
    }
}
