use crc32fast::Hasher as Crc32;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use thiserror::Error;
use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};

#[derive(Debug, Error)]
pub enum SpoolError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("CRC32 mismatch at stream offset {stream_offset}: expected {expected:#x}, got {actual:#x}")]
    CorruptChunk {
        stream_offset: u64,
        expected: u32,
        actual: u32,
    },
    #[error("chunk larger than spool capacity")]
    OversizedChunk,
}

#[derive(Debug, Clone, Copy)]
struct SpoolEntry {
    file_offset: u64,
    len: usize,
    crc32: u32,
}

/// Asynchronous bounded ring-file disk spool cache with in-memory BTree offset index
/// and CRC32 integrity verification on every readback.
pub struct AsyncDiskSpool {
    path: PathBuf,
    file: File,
    max_bytes: u64,
    write_cursor: u64,
    used_bytes: u64,
    index: BTreeMap<u64, SpoolEntry>,
    fifo_order: VecDeque<u64>,
}

impl AsyncDiskSpool {
    pub async fn open(path: impl AsRef<Path>, max_bytes: u64) -> Result<Self, SpoolError> {
        let path_buf = path.as_ref().to_path_buf();
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path_buf)
            .await?;

        Ok(Self {
            path: path_buf,
            file,
            max_bytes: max_bytes.max(64 * 1024),
            write_cursor: 0,
            used_bytes: 0,
            index: BTreeMap::new(),
            fifo_order: VecDeque::new(),
        })
    }

    pub async fn write_chunk(&mut self, stream_offset: u64, data: &[u8]) -> Result<(), SpoolError> {
        let len = data.len() as u64;
        if len > self.max_bytes {
            return Err(SpoolError::OversizedChunk);
        }
        if data.is_empty() {
            return Ok(());
        }

        // Wrap ring cursor if chunk does not fit at tail.
        if self.write_cursor + len > self.max_bytes {
            self.write_cursor = 0;
        }
        let target_start = self.write_cursor;
        let target_end = target_start + len;

        // Evict any existing chunks whose physical file range overlaps [target_start, target_end).
        while let Some(&oldest_key) = self.fifo_order.front() {
            if let Some(entry) = self.index.get(&oldest_key) {
                let e_start = entry.file_offset;
                let e_end = e_start + entry.len as u64;
                let overlaps = target_start < e_end && e_start < target_end;
                let over_budget = self.used_bytes + len > self.max_bytes;
                if overlaps || over_budget {
                    let removed = self.index.remove(&oldest_key).unwrap();
                    self.used_bytes = self.used_bytes.saturating_sub(removed.len as u64);
                    self.fifo_order.pop_front();
                } else {
                    break;
                }
            } else {
                self.fifo_order.pop_front();
            }
        }

        let mut crc = Crc32::new();
        crc.update(data);
        let checksum = crc.finalize();

        self.file.seek(SeekFrom::Start(target_start)).await?;
        self.file.write_all(data).await?;

        if let Some(prev) = self.index.insert(
            stream_offset,
            SpoolEntry {
                file_offset: target_start,
                len: data.len(),
                crc32: checksum,
            },
        ) {
            self.used_bytes = self.used_bytes.saturating_sub(prev.len as u64);
        }
        self.fifo_order.push_back(stream_offset);
        self.write_cursor = target_end;
        self.used_bytes += len;
        Ok(())
    }

    /// Read bytes starting at `stream_offset` if present in the disk spool.
    /// Returns `Ok(None)` on cache miss.
    pub async fn read_at(
        &mut self,
        stream_offset: u64,
        dst: &mut [u8],
    ) -> Result<Option<usize>, SpoolError> {
        let Some((&chunk_start, &entry)) = self.index.range(..=stream_offset).next_back() else {
            return Ok(None);
        };
        let chunk_end = chunk_start + entry.len as u64;
        if stream_offset >= chunk_end {
            return Ok(None);
        }

        let mut chunk_buf = vec![0u8; entry.len];
        self.file.seek(SeekFrom::Start(entry.file_offset)).await?;
        self.file.read_exact(&mut chunk_buf).await?;

        let mut crc = Crc32::new();
        crc.update(&chunk_buf);
        let actual = crc.finalize();
        if actual != entry.crc32 {
            self.index.remove(&chunk_start);
            return Err(SpoolError::CorruptChunk {
                stream_offset: chunk_start,
                expected: entry.crc32,
                actual,
            });
        }

        let inner_off = (stream_offset - chunk_start) as usize;
        let copy_len = (entry.len - inner_off).min(dst.len());
        dst[..copy_len].copy_from_slice(&chunk_buf[inner_off..inner_off + copy_len]);
        Ok(Some(copy_len))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}
