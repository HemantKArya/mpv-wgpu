pub mod freelist;
pub mod preview;
pub mod spool;

pub use freelist::ShardedPacketFreelist;
pub use preview::{PreviewNetworkPolicy, PreviewResolution, PreviewStats, SeekPreviewConfig, SeekPreviewEngine, StoryboardCue, ThumbnailTile};
pub use spool::{AsyncDiskSpool, SpoolError};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freelist_reuses_buffers_and_tracks_bytes() {
        let pool = ShardedPacketFreelist::new(1024 * 1024, 4);
        let buf = pool.acquire(10_000);
        assert!(buf.capacity() >= 16_384);
        assert_eq!(pool.bytes_in_use(), buf.capacity());
        let cap = buf.capacity();
        pool.release(buf);
        assert_eq!(pool.bytes_in_use(), 0);
        assert_eq!(pool.bytes_cached(), cap);

        let buf2 = pool.acquire(12_000);
        assert_eq!(buf2.capacity(), cap);
        assert_eq!(pool.bytes_cached(), 0);
        pool.release(buf2);
    }

    #[tokio::test]
    async fn disk_spool_write_read_and_eviction() {
        let path = std::env::temp_dir().join("mpvx_test_spool.bin");
        let mut spool = AsyncDiskSpool::open(&path, 64 * 1024).await.unwrap();
        let payload = vec![0xABu8; 4096];
        spool.write_chunk(1024, &payload).await.unwrap();

        let mut out = vec![0u8; 512];
        let n = spool.read_at(1536, &mut out).await.unwrap().unwrap();
        assert_eq!(n, 512);
        assert!(out.iter().all(|&b| b == 0xAB));
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn temporary_spool_never_truncates_an_existing_file() {
        let path = std::env::temp_dir().join(format!("mpvx-existing-{}.bin", std::process::id()));
        tokio::fs::write(&path, b"keep me").await.unwrap();
        assert!(AsyncDiskSpool::open_temporary(&path, 65536).await.is_err());
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"keep me");
        tokio::fs::remove_file(path).await.unwrap();
    }

    #[tokio::test]
    async fn spool_replaces_overlapping_offsets_and_evicts_on_wrap() {
        let path = std::env::temp_dir().join(format!("mpvx-wrap-{}.bin", std::process::id()));
        let mut spool = AsyncDiskSpool::open_temporary(&path, 64 * 1024).await.unwrap();
        spool.write_chunk(0, &[1; 16 * 1024]).await.unwrap();
        spool.write_chunk(8192, &[2; 16 * 1024]).await.unwrap();
        spool.write_chunk(24576, &[3; 32 * 1024]).await.unwrap();
        spool.write_chunk(57344, &[4; 16 * 1024]).await.unwrap();

        let mut out = [0; 32];
        assert_eq!(spool.read_at(0, &mut out).await.unwrap(), None);
        for (offset, byte) in [(8192, 2), (24576, 3), (57344, 4)] {
            assert_eq!(spool.read_at(offset, &mut out).await.unwrap(), Some(32));
            assert_eq!(out, [byte; 32]);
        }
        drop(spool);
        assert!(!path.exists());
    }
}
