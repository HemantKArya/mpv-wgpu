pub mod abr;
pub mod crypto;
pub mod error;
pub mod proxy;
pub mod streamer;

pub use abr::{parse_hls_master, AbrController, MediaVariant};
pub use crypto::{aes128_cbc_decrypt, aes128_ctr_apply_in_place, hls_sequence_iv};
pub use error::{compute_backoff, NetError};
pub use proxy::ProxyEngine;
pub use streamer::{ResilientHttpStream, StreamConfig, StreamStats};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn proxy_no_proxy_matching() {
        let pe = ProxyEngine::new(
            Some("socks5h://user:secret@127.0.0.1:1080".into()),
            Some("localhost, .internal.lan, 10.0.0.1".into()),
        )
        .unwrap();
        assert!(pe.should_bypass("http://localhost:8080/live.m3u8"));
        assert!(pe.should_bypass("https://cdn.internal.lan/video.mp4"));
        assert!(!pe.should_bypass("https://example.com/stream.mpd"));
        assert_eq!(
            pe.redacted_proxy().unwrap(),
            "socks5h://user:***@127.0.0.1:1080"
        );
    }

    #[test]
    fn hls_quoted_codec_lists_keep_both_codecs() {
        let variants = parse_hls_master(
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=900000,CODECS=\"avc1.4d401e,mp4a.40.2\"\nstream.m3u8\n",
            Some("https://example.test/hls/master.m3u8"),
        );
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].codecs, "avc1.4d401e,mp4a.40.2");
        assert_eq!(variants[0].uri, "https://example.test/hls/stream.m3u8");
    }

    #[test]
    fn abr_panic_and_hysteresis() {
        let variants = vec![
            MediaVariant { id: "360p".into(), bandwidth_bps: 800_000, width: 640, height: 360, codecs: "avc1".into(), uri: "360.m3u8".into() },
            MediaVariant { id: "720p".into(), bandwidth_bps: 2_800_000, width: 1280, height: 720, codecs: "avc1".into(), uri: "720.m3u8".into() },
            MediaVariant { id: "1080p".into(), bandwidth_bps: 6_000_000, width: 1920, height: 1080, codecs: "avc1".into(), uri: "1080.m3u8".into() },
        ];
        let mut abr = AbrController::new(1_000_000.0);
        // Low buffer triggers panic drop to lowest variant
        assert_eq!(abr.select_variant(&variants, Duration::from_secs(1)), Some(0));
        // High throughput + healthy buffer steps up
        abr.record_sample(4_000_000, Duration::from_secs(1)); // 32 Mbps
        assert_eq!(abr.select_variant(&variants, Duration::from_secs(12)), Some(2));
        // Stall cuts estimate rapidly
        abr.record_stall();
        assert!(abr.estimated_bandwidth_bps() < 20_000_000.0);
    }

    #[test]
    fn aes_ctr_roundtrip_with_seek() {
        let key = [0x2bu8; 16];
        let iv = [0x01u8; 16];
        let original = b"mpvx zero-copy encrypted DASH media payload!";
        let mut buf = original.to_vec();
        aes128_ctr_apply_in_place(&key, &iv, 32, &mut buf).unwrap();
        assert_ne!(&buf, original);
        aes128_ctr_apply_in_place(&key, &iv, 32, &mut buf).unwrap();
        assert_eq!(&buf, original);
    }

    #[tokio::test]
    async fn incorrect_range_responses_do_not_move_the_read_cursor() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let full = "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: 8\r\nConnection: close\r\n\r\nabcdefgh";
            let wrong_start = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-7/8\r\nContent-Length: 7\r\nConnection: close\r\n\r\nbcdefgh";
            for response in [full, full, wrong_start] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                socket.read(&mut request).await.unwrap();
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let config = StreamConfig {
            proxy: ProxyEngine::default(),
            ..StreamConfig::default()
        };
        let mut stream = ResilientHttpStream::open(format!("http://{addr}/media"), config).await.unwrap();
        for _ in 0..2 {
            assert!(matches!(stream.seek(3).await, Err(NetError::InvalidRangeResponse { offset: 3 })));
        }
        let mut first = [0];
        assert_eq!(stream.read(&mut first).await.unwrap(), 1);
        assert_eq!(first, *b"a");
        stream.seek(8).await.unwrap();
        assert_eq!(stream.read(&mut first).await.unwrap(), 0);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn resilient_stream_recovers_from_503_and_midstream_drop() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let full_body = b"0123456789abcdefMPVX_RESUMED_OK!".to_vec();
        let body_clone = full_body.clone();
        let req_num = Arc::new(AtomicUsize::new(0));
        let req_clone = Arc::clone(&req_num);

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { break };
                let n = req_clone.fetch_add(1, Ordering::SeqCst);
                let mut req_buf = [0u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let total = body_clone.len();

                if n == 0 {
                    // Attempt 0: transient 503 error
                    let _ = sock.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                } else if n == 1 {
                    // Attempt 1: send first 16 bytes then abruptly close (premature EOF)
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body_clone[..16]).await;
                } else {
                    // Attempt 2: serve Range resume (206 Partial Content) from byte 16
                    let rest = &body_clone[16..];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes 16-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        total - 1,
                        total,
                        rest.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(rest).await;
                    break;
                }
            }
        });

        let mut cfg = StreamConfig::default();
        cfg.enable_http3 = false;
        cfg.enable_http2 = false;
        cfg.base_backoff = Duration::from_millis(20);
        cfg.max_backoff = Duration::from_millis(50);
        cfg.max_retries = 5;

        let url = format!("http://{addr}/video.ts");
        let mut stream = ResilientHttpStream::open(url, cfg).await.unwrap();
        let mut out = Vec::new();
        let mut chunk = [0u8; 64];
        loop {
            let n = stream.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(out, full_body);
        assert!(stream.stats().retry_count >= 2);
        let _ = srv.await;
    }
}
