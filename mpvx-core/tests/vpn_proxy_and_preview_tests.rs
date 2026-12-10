use mpv_cache::{
    PreviewNetworkPolicy, PreviewResolution, SeekPreviewConfig, SeekPreviewEngine, ThumbnailTile,
};
use mpv_net::{ProxyEngine, ResilientHttpStream, StreamConfig};
use std::time::Instant;

#[test]
fn proxy_cidr_and_socks5h_leak_free() {
    let pe = ProxyEngine::new(
        Some("socks5h://vpnuser:topsecret@127.0.0.1:1080".into()),
        Some("localhost, 10.0.0.0/8, 192.168.1.0/24, fc00::/7, .corp.internal".into()),
    )
    .unwrap();
    assert!(pe.should_bypass("http://10.42.0.5:8080/stream.mp4"));
    assert!(pe.should_bypass("http://192.168.1.99/nas/movie.mkv"));
    assert!(pe.should_bypass("http://[fd12:3456::1]/local.ts"));
    assert!(pe.should_bypass("https://video.corp.internal/vod.m3u8"));
    assert!(!pe.should_bypass("https://192.168.2.5/external.mp4"));
    assert!(!pe.should_bypass("https://www.youtube.com/watch?v=test"));
    assert_eq!(
        pe.redacted_proxy().unwrap(),
        "socks5h://vpnuser:***@127.0.0.1:1080"
    );
}

#[tokio::test]
async fn proxy_stripped_headers_recovers_vod_via_range_0_0_probe() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // Simulate a broken proxy/VPN middlebox that strips Content-Length & Accept-Ranges
    // on initial GET (which makes original mpv treat VOD as unseekable live TV!),
    // while the origin still honors `Range: bytes=0-0` -> `206 Partial Content` + `Content-Range`.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = vec![0x42u8; 131_072]; // 128 KiB VOD
    let body_srv = body.clone();

    let srv = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let mut req = [0u8; 1024];
            let n = sock.read(&mut req).await.unwrap_or(0);
            let s = String::from_utf8_lossy(&req[..n]).to_ascii_lowercase();
            if s.contains("range: bytes=0-0") {
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/{}\r\nContent-Length: 1\r\nConnection: close\r\n\r\n",
                    body_srv.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&body_srv[..1]).await;
            } else {
                // Chunked response with NO Content-Length and NO Accept-Ranges!
                let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(hdr.as_bytes()).await;
                let chunk_hdr = format!("{:x}\r\n", body_srv.len());
                let _ = sock.write_all(chunk_hdr.as_bytes()).await;
                let _ = sock.write_all(&body_srv).await;
                let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
            }
        }
    });

    let mut cfg = StreamConfig::default();
    cfg.enable_http3 = false;
    cfg.enable_http2 = false;
    cfg.proxy = ProxyEngine::default();
    let stream = ResilientHttpStream::open(format!("http://{addr}/vod.mp4"), cfg)
        .await
        .unwrap();

    assert!(stream.stats().proxy_range_recovered, "expected Range:0-0 VOD recovery");
    assert!(stream.stats().seekable, "VOD must remain seekable behind header-stripping proxy");
    assert_eq!(stream.stats().content_length, Some(131_072));
    println!(
        "[PROXY VOD RECOVERY] stripped Content-Length/Accept-Ranges recovered: seekable={}, total={} bytes",
        stream.stats().seekable,
        stream.stats().content_length.unwrap()
    );
    srv.abort();
}

#[test]
fn seek_preview_4_tier_engine_and_ram_cap_stress() {
    let cfg = SeekPreviewConfig {
        enabled: true,
        max_dim: 280,
        max_tiles: 160,
        max_ram_bytes: 2 * 1024 * 1024, // 2 MiB hard RAM ceiling
        bucket_secs: 1.0,
        network_policy: PreviewNetworkPolicy::Auto,
    };
    let mut eng = SeekPreviewEngine::new(cfg);

    // Load WebVTT storyboard (Tier 2)
    let vtt = "WEBVTT\n\n00:00:10.000 --> 00:00:15.000\nsprite_01.jpg#xywh=280,0,280,158\n\n00:00:15.000 --> 00:00:20.000\nsprite_01.jpg#xywh=560,0,280,158\n";
    assert_eq!(eng.load_webvtt_storyboard(vtt), 2);

    // Tier 2 hit (storyboard sprite, zero video decoding)
    match eng.resolve_hover(12.4, true, false) {
        PreviewResolution::StoryboardSprite(c) => {
            assert_eq!(c.x, 280);
            assert_eq!(c.w, 280);
        }
        other => panic!("expected Tier-2 storyboard hit, got {other:?}"),
    }

    // Tier 3 hit (already buffered in demux/disk-spool cache, zero network I/O)
    assert!(matches!(
        eng.resolve_hover(42.0, true, true),
        PreviewResolution::DemuxCacheDecode { .. }
    ));

    // Tier 4 rapid hover scrubbing coalescing (latest-hover-wins)
    for sec in 100..150 {
        let _ = eng.resolve_hover(sec as f64, true, false);
    }
    assert_eq!(eng.stats().worker_coalesced, 49);

    // Tier 1 RAM LRU cap stress: insert 300 x 32 KiB tiles (9.6 MiB total) into 2 MiB budget
    let payload = vec![0xCCu8; 32 * 1024];
    for i in 0..300 {
        eng.put_tile(ThumbnailTile {
            timestamp_secs: i as f64,
            width: 280,
            height: 158,
            data: payload.clone(),
        });
    }
    let st = eng.stats();
    assert!(st.cached_bytes <= 2 * 1024 * 1024, "RAM ceiling violated!");
    assert!(st.cached_tiles <= 64);
    assert!(st.evicted_tiles >= 236);

    // Benchmark Tier-1 RAM lookup latency (10,000 hover queries)
    let t0 = Instant::now();
    for i in 0..10_000 {
        let ts = 250.0 + (i % 40) as f64;
        assert!(matches!(
            eng.resolve_hover(ts, true, false),
            PreviewResolution::RamCacheHit { .. }
        ));
    }
    let avg_ns = t0.elapsed().as_nanos() as f64 / 10_000.0;
    println!(
        "[4-TIER SEEK PREVIEW] RAM cap enforced ({} KiB / 2048 KiB, {} evicted), Tier-1 lookup avg={:.0} ns, coalesced={}",
        st.cached_bytes / 1024,
        st.evicted_tiles,
        avg_ns,
        st.worker_coalesced
    );

    // Policy check: `--seek-preview-network=cached` blocks Tier-4 remote fetches
    let mut cached_only = SeekPreviewEngine::new(SeekPreviewConfig {
        network_policy: PreviewNetworkPolicy::CachedOnly,
        ..Default::default()
    });
    assert_eq!(
        cached_only.resolve_hover(99.0, true, false),
        PreviewResolution::SkippedByPolicy
    );
    assert!(matches!(
        cached_only.resolve_hover(99.0, true, true),
        PreviewResolution::DemuxCacheDecode { .. }
    ));
}
