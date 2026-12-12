use crc32fast::Hasher as Crc32;
use std::collections::BTreeMap;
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
    #[error("stream offset overflows")]
    OffsetOverflow,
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
    index: BTreeMap<u64, SpoolEntry>,
    physical_index: BTreeMap<u64, u64>,
}

impl AsyncDiskSpool {
    pub async fn open(path: impl AsRef<Path>, max_bytes: u64) -> Result<Self, SpoolError> {
        Self::open_file(path.as_ref(), max_bytes, false).await
    }

    pub async fn open_temporary(path: &Path, max_bytes: u64) -> Result<Self, SpoolError> {
        Self::open_file(path, max_bytes, true).await
    }

    async fn open_file(path: &Path, max_bytes: u64, temporary: bool) -> Result<Self, SpoolError> {
        let path_buf = path.to_path_buf();
        let mut options = OpenOptions::new();
        options.create_new(true).read(true).write(true);
        #[cfg(windows)]
        if temporary {
            const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
            options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
        }
        let file = options.open(&path_buf).await?;
        #[cfg(unix)]
        if temporary {
            tokio::fs::remove_file(&path_buf).await?;
        }

        Ok(Self {
            path: path_buf,
            file,
            max_bytes: max_bytes.max(64 * 1024),
            write_cursor: 0,
            index: BTreeMap::new(),
            physical_index: BTreeMap::new(),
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

        let stream_end = stream_offset.checked_add(len).ok_or(SpoolError::OffsetOverflow)?;
        if len > self.max_bytes - self.write_cursor {
            self.write_cursor = 0;
        }
        let target_start = self.write_cursor;
        let target_end = target_start + len;

        // A previous entry may start before the new range and extend into it.
        // The two indexes remain non-overlapping, so only the predecessor and
        // entries starting inside each range need inspection.
        if let Some((&start, &offset)) = self.physical_index.range(..target_start).next_back() {
            if start + self.index[&offset].len as u64 > target_start {
                self.remove(offset);
            }
        }
        while let Some((_, &offset)) = self.physical_index.range(target_start..target_end).next() {
            self.remove(offset);
        }
        if let Some((&offset, entry)) = self.index.range(..stream_offset).next_back() {
            if offset + entry.len as u64 > stream_offset {
                self.remove(offset);
            }
        }
        while let Some((&offset, _)) = self.index.range(stream_offset..stream_end).next() {
            self.remove(offset);
        }
        // Small writes must not grow the in-memory index without bound.
        if self.index.len() >= 32_768 {
            if let Some((_, &offset)) = self.physical_index.range(target_end..).next()
                .or_else(|| self.physical_index.first_key_value())
            {
                self.remove(offset);
            }
        }

        let mut crc = Crc32::new();
        crc.update(data);
        let checksum = crc.finalize();

        self.file.seek(SeekFrom::Start(target_start)).await?;
        self.file.write_all(data).await?;

        self.index.insert(
            stream_offset,
            SpoolEntry {
                file_offset: target_start,
                len: data.len(),
                crc32: checksum,
            },
        );
        self.physical_index.insert(target_start, stream_offset);
        self.write_cursor = target_end;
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
            self.remove(chunk_start);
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

    fn remove(&mut self, offset: u64) {
        if let Some(entry) = self.index.remove(&offset) {
            self.physical_index.remove(&entry.file_offset);
        }
    }
}
