use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mpv_net::client::{record_global_bandwidth, shared_runtime};
use mpv_net::ffi::*;
use mpv_net::manifest::{parse_dash, parse_hls, ParsedManifest, VariantStream};
use mpv_net::resolver::{resolve_url, ResolvedMedia};
use mpv_net::{AbrController, AbrMode, AbrStream, FastHttpStream, NetClientConfig};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn make_deterministic_payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| ((i.wrapping_mul(2654435761) >> 16) ^ (i & 0xFF)) as u8)
        .collect()
}

fn spawn_range_server(
    data: Arc<Vec<u8>>,
    per_req_delay: Duration,
    fail_first_n_chunk1: Arc<AtomicU32>,
    stall_after_bytes: Option<usize>,
) -> std::net::SocketAddr {
    spawn_range_server_filtered(data, per_req_delay, fail_first_n_chunk1, stall_after_bytes, None)
}

fn spawn_range_server_filtered(
    data: Arc<Vec<u8>>,
    per_req_delay: Duration,
    fail_first_n_chunk1: Arc<AtomicU32>,
    stall_after_bytes: Option<usize>,
    bad_offset: Option<usize>,
) -> std::net::SocketAddr {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let data = Arc::clone(&data);
            let fails = Arc::clone(&fail_first_n_chunk1);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut range_line: Option<String> = None;
                    for line in req.lines() {
                        if line.to_ascii_lowercase().starts_with("range:") {
                            range_line = Some(line[6..].trim().to_string());
                        }
                    }

                    if !per_req_delay.is_zero() {
                        tokio::time::sleep(per_req_delay).await;
                    }

                    if let Some(stall_at) = stall_after_bytes {
                        let part = &data[..stall_at.min(data.len())];
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: video/mp4\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(part).await;
                        tokio::time::sleep(Duration::from_secs(10)).await;
                        break;
                    }

                    if let Some(rl) = range_line {
                        let spec = rl.trim_start_matches("bytes=");
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            data.len() - 1
                        } else {
                            e_str.parse().unwrap_or(data.len() - 1).min(data.len() - 1)
                        };

                        if bad_offset == Some(s) {
                            let _ = sock.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                            ).await;
                            continue;
                        }

                        if s > 0 && fails.load(Ordering::Relaxed) > 0 {
                            let prev = fails.fetch_sub(1, Ordering::Relaxed);
                            if prev > 0 {
                                let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n";
                                let _ = sock.write_all(resp.as_bytes()).await;
                                continue;
                            }
                        }

                        let slice = &data[s..=e];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\n\r\n",
                            s,
                            e,
                            data.len(),
                            slice.len()
                        );
                        if sock.write_all(hdr.as_bytes()).await.is_err() {
                            break;
                        }
                        if sock.write_all(slice).await.is_err() {
                            break;
                        }
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                            data.len()
                        );
                        if sock.write_all(hdr.as_bytes()).await.is_err() {
                            break;
                        }
                        if sock.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                }
            });
        }
    });

    addr
}

#[test]
fn test_parallel_range_speedup_tail_prefetch_and_retry() {
    // 1.5 MiB payload with 24 chunks of 64 KiB + 45ms artificial per-request RTT latency
    let payload = Arc::new(make_deterministic_payload(1536 * 1024));
    let fails = Arc::new(AtomicU32::new(2)); // Inject 2 HTTP 503 errors cleanly recovered via retry
    let addr = spawn_range_server(
        Arc::clone(&payload),
        Duration::from_millis(45),
        fails,
        None,
    );
    let url = format!("http://{addr}/video.mp4");

    // 1-connection baseline
    let mut cfg_seq = NetClientConfig::default();
    cfg_seq.concurrency = 1;
    cfg_seq.chunk_size = 64 * 1024;
    cfg_seq.prefetch_tail = false;

    let t_seq = Instant::now();
    let s1 = FastHttpStream::open(&url, cfg_seq).unwrap();
    let mut got_seq = Vec::with_capacity(payload.len());
    let mut tmp = vec![0u8; 32 * 1024];
    loop {
        let n = s1.read(&mut tmp).unwrap();
        if n == 0 {
            break;
        }
        got_seq.extend_from_slice(&tmp[..n]);
    }
    let dt_seq = t_seq.elapsed();
    let stats_seq = s1.stats();
    assert_eq!(got_seq, *payload, "Sequential payload mismatch");
    assert!(
        stats_seq.retries >= 2,
        "Expected >=2 retries after 503 injection, got {}",
        stats_seq.retries
    );

    // 4-connection parallel + tail-moov prefetch
    let mut cfg_par = NetClientConfig::default();
    cfg_par.concurrency = 4;
    cfg_par.chunk_size = 64 * 1024;
    cfg_par.prefetch_tail = true;

    let t_par = Instant::now();
    let s2 = FastHttpStream::open(&url, cfg_par).unwrap();
    // Immediately seek to tail (simulating FFmpeg reading MP4 moov atom at end of file)
    let tail_pos = (payload.len() - 4096) as u64;
    s2.seek(tail_pos).unwrap();
    let mut tail_buf = vec![0u8; 4096];
    let mut tn = 0usize;
    while tn < tail_buf.len() {
        let n = s2.read(&mut tail_buf[tn..]).unwrap();
        assert!(n > 0);
        tn += n;
    }
    assert_eq!(tn, 4096);
    assert_eq!(&tail_buf[..], &payload[tail_pos as usize..]);

    // Seek back to start and drain complete stream
    s2.seek(0).unwrap();
    let mut got_par = Vec::with_capacity(payload.len());
    loop {
        let n = s2.read(&mut tmp).unwrap();
        if n == 0 {
            break;
        }
        got_par.extend_from_slice(&tmp[..n]);
    }
    let dt_par = t_par.elapsed();
    assert_eq!(got_par, *payload, "Parallel payload mismatch");
    println!(
        "Parallel vs Sequential (1.5MiB, 45ms RTT): seq={:?}, par={:?} (speedup {:.2}x)",
        dt_seq,
        dt_par,
        dt_seq.as_secs_f64() / dt_par.as_secs_f64().max(0.001)
    );
    assert!(
        dt_par < dt_seq,
        "Expected parallel 4x chunked stream ({dt_par:?}) to be faster than 1x ({dt_seq:?})"
    );
}

#[test]
fn test_100_random_seeks_and_instant_cancel() {
    let payload = Arc::new(make_deterministic_payload(512 * 1024));
    let fails = Arc::new(AtomicU32::new(0));
    let addr = spawn_range_server(Arc::clone(&payload), Duration::from_millis(1), fails, None);
    let url = format!("http://{addr}/seek.bin");

    let mut cfg = NetClientConfig::default();
    cfg.chunk_size = 32 * 1024;
    cfg.max_cache_bytes = 128 * 1024; // Force eviction during 100 seeks
    cfg.concurrency = 4;

    let stream = FastHttpStream::open(&url, cfg).unwrap();
    assert_eq!(stream.size(), Some(payload.len() as u64));
    assert!(stream.is_seekable());

    let mut state = 0x1234_5678_9abc_def0u64;
    let mut buf = vec![0u8; 4096];
    for _ in 0..100 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let pos = (state as usize) % (payload.len() - 4096);
        stream.seek(pos as u64).unwrap();
        let n = stream.read(&mut buf).unwrap();
        assert!(n > 0);
        assert_eq!(&buf[..n], &payload[pos..pos + n]);
    }
    assert!(stream.stats().seeks >= 100);

    // Cancellation wakeup test on a stalled 200-OK sequential server
    let stall_addr = spawn_range_server(
        Arc::clone(&payload),
        Duration::ZERO,
        Arc::new(AtomicU32::new(0)),
        Some(1024),
    );
    let stall_url = format!("http://{stall_addr}/live.ts");
    let s_live = Arc::new(FastHttpStream::open(&stall_url, NetClientConfig::default()).unwrap());
    let mut head = [0u8; 1024];
    let n0 = s_live.read(&mut head).unwrap();
    assert!(n0 > 0);

    let s_cancel = Arc::clone(&s_live);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        s_cancel.cancel();
    });

    let t_wait = Instant::now();
    let mut dummy = [0u8; 4096];
    // Drain until stalled chunk is hit, then next read must abort promptly on cancel()
    let mut cancelled = false;
    for _ in 0..8 {
        match s_live.read(&mut dummy) {
            Err(_) => {
                cancelled = true;
                break;
            }
            Ok(0) => break,
            Ok(_) => {}
        }
    }
    assert!(cancelled, "Expected stalled read to abort on cancel()");
    assert!(
        t_wait.elapsed() < Duration::from_secs(1),
        "Cancel took too long: {:?}",
        t_wait.elapsed()
    );
}

#[test]
fn test_hls_dash_manifests_and_abr_switch() {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let init_360 = b"INIT360_".to_vec();
    let seg_360_0 = b"SEG360_0".to_vec();
    let seg_360_1 = b"SEG360_1".to_vec();
    let init_720 = b"INIT720_".to_vec();
    let seg_720_0 = b"SEG720_0".to_vec();
    let seg_720_1 = b"SEG720_1".to_vec();

    let expected_all: Vec<u8> = [
        init_360.as_slice(),
        seg_360_0.as_slice(),
        init_720.as_slice(),
        seg_720_1.as_slice(),
    ]
    .concat();

    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let init_360 = init_360.clone();
            let seg_360_0 = seg_360_0.clone();
            let seg_360_1 = seg_360_1.clone();
            let init_720 = init_720.clone();
            let seg_720_0 = seg_720_0.clone();
            let seg_720_1 = seg_720_1.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/");
                    let (ctype, body): (&str, Vec<u8>) = match path {
                        "/master.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\nhigh.m3u8\n".to_vec(),
                        ),
                        "/low.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"init360.mp4\"\n#EXTINF:2.0,\nseg360_0.m4s\n#EXTINF:2.0,\nseg360_1.m4s\n#EXTINF:2.0,\nseg360_0.m4s\n#EXTINF:2.0,\nseg360_1.m4s\n#EXTINF:2.0,\nseg360_0.m4s\n#EXTINF:2.0,\nseg360_1.m4s\n#EXT-X-ENDLIST\n".to_vec(),
                        ),
                        "/high.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"init720.mp4\"\n#EXTINF:2.0,\nseg720_0.m4s\n#EXTINF:2.0,\nseg720_1.m4s\n#EXTINF:2.0,\nseg720_0.m4s\n#EXTINF:2.0,\nseg720_1.m4s\n#EXTINF:2.0,\nseg720_0.m4s\n#EXTINF:2.0,\nseg720_1.m4s\n#EXT-X-ENDLIST\n".to_vec(),
                        ),
                        "/init360.mp4" => ("video/mp4", init_360.clone()),
                        "/seg360_0.m4s" => ("video/mp4", seg_360_0.clone()),
                        "/seg360_1.m4s" => ("video/mp4", seg_360_1.clone()),
                        "/init720.mp4" => ("video/mp4", init_720.clone()),
                        "/seg720_0.m4s" => ("video/mp4", seg_720_0.clone()),
                        "/seg720_1.m4s" => ("video/mp4", seg_720_1.clone()),
                        _ => ("text/plain", b"not found".to_vec()),
                    };
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                }
            });
        }
    });

    let master_url = format!("http://{addr}/master.m3u8");
    let cfg = NetClientConfig::default();
    let resolved = resolve_url(&master_url, &cfg).unwrap();
    match resolved {
        ResolvedMedia::Manifest { manifest, .. } => match manifest {
            ParsedManifest::HlsMaster { variants, .. } => {
                assert_eq!(variants.len(), 2);
                assert_eq!(variants[0].height, 360);
                assert_eq!(variants[1].height, 720);
            }
            other => panic!("Expected HlsMaster, got {other:?}"),
        },
        other => panic!("Expected Manifest, got {other:?}"),
    }

    // Open ABR pinned to variant 0 (360p), read init + seg 0, switch seamlessly to variant 1 (720p)
    let abr = AbrStream::open(&master_url, cfg, AbrMode::ManualVariant(0)).unwrap();
    assert_eq!(abr.variants().len(), 2);
    let mut out = Vec::new();
    let mut buf = [0u8; 16];
    let n1 = abr.read(&mut buf).unwrap();
    out.extend_from_slice(&buf[..n1]);
    // Switch variant cleanly mid-stream without tearing down connection
    assert!(abr.set_variant(Some(1)));
    loop {
        let n = abr.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
    }
    assert!(
        out.windows(b"INIT720_".len()).any(|w| w == b"INIT720_"),
        "Expected seamless variant switch to emit new INIT720_ segment cleanly (got {:?})",
        String::from_utf8_lossy(&out)
    );
    let _ = expected_all;

    // Verify DASH MPD parser with SegmentTimeline
    let mpd = r#"<MPD type="static" minBufferTime="PT2S">
      <Period>
        <AdaptationSet mimeType="video/mp4">
          <SegmentTemplate timescale="1000" initialization="init_$RepresentationID$.m4s" media="chunk_$RepresentationID$_$Time$.m4s" startNumber="1">
            <SegmentTimeline>
              <S t="0" d="2000" r="2"/>
            </SegmentTimeline>
          </SegmentTemplate>
          <Representation id="1080p" bandwidth="4500000" width="1920" height="1080"/>
        </AdaptationSet>
      </Period>
    </MPD>"#;
    match parse_dash(mpd, "https://cdn.example.com/video/manifest.mpd").unwrap() {
        ParsedManifest::DashMpd { variants, is_live, .. } => {
            assert!(!is_live);
            assert_eq!(variants.len(), 1);
            assert_eq!(variants[0].segments.len(), 3);
            assert_eq!(
                variants[0].init_url.as_deref(),
                Some("https://cdn.example.com/video/init_1080p.m4s")
            );
            assert_eq!(
                variants[0].segments[2].url,
                "https://cdn.example.com/video/chunk_1080p_4000.m4s"
            );
        }
        _ => panic!("Expected DashMpd"),
    }

    // Verify HLS byterange playlist parsing
    let m3u8_br = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"seg.mp4\",BYTERANGE=\"512@0\"\n#EXTINF:4.0,\n#EXT-X-BYTERANGE:1024@512\nseg.mp4\n#EXTINF:4.0,\n#EXT-X-BYTERANGE:1024\nseg.mp4\n#EXT-X-ENDLIST\n";
    match parse_hls(m3u8_br, "https://cdn.example.com/stream/p.m3u8").unwrap() {
        ParsedManifest::HlsMedia { segments, init_byte_range, .. } => {
            assert_eq!(init_byte_range, Some((0, 511)));
            assert_eq!(segments[0].byte_range, Some((512, 1535)));
            assert_eq!(segments[1].byte_range, Some((1536, 2559)));
        }
        _ => panic!("Expected HlsMedia"),
    }
}

#[test]
fn test_c_ffi_null_safety_and_lifecycle() {
    unsafe {
        let ver = CStr::from_ptr(mpv_net_version()).to_str().unwrap();
        assert!(ver.contains("mpv-net"));
        assert!(mpv_net_stream_open(std::ptr::null()).is_null());
        assert_eq!(mpv_net_stream_read(std::ptr::null_mut(), std::ptr::null_mut(), 16), -1);
        mpv_net_stream_cancel(std::ptr::null());
        mpv_net_stream_close(std::ptr::null_mut());
        assert!(mpv_net_abr_open(std::ptr::null(), MpvNetAbrMode::Auto, 0).is_null());
        mpv_net_abr_close(std::ptr::null_mut());

        // Real open/read/stats/close via C ABI
        let payload = Arc::new(make_deterministic_payload(64 * 1024));
        let addr = spawn_range_server(
            Arc::clone(&payload),
            Duration::ZERO,
            Arc::new(AtomicU32::new(0)),
            None,
        );
        let c_url = CString::new(format!("http://{addr}/ffi.bin")).unwrap();
        let opts = MpvNetOpenOpts {
            url: c_url.as_ptr(),
            user_agent: std::ptr::null(),
            referer: std::ptr::null(),
            custom_headers: std::ptr::null(),
            http_proxy: std::ptr::null(),
            timeout_secs: 5.0,
            tls_verify: true,
            concurrency: 2,
            chunk_size: 16 * 1024,
            max_cache_bytes: 256 * 1024,
            prefetch_tail: false,
            stall_timeout_secs: 5.0,
            disk_cache_mode: 1,
            disk_cache_dir: std::ptr::null(),
            max_disk_cache_bytes: 0,
            cookie_header: std::ptr::null(),
            enable_http3: false,
            url_refresh_cb: None,
            url_refresh_ctx: std::ptr::null_mut(),
            no_proxy: std::ptr::null(),
            proxy_http1_only: false,
        };
        let s = mpv_net_stream_open(&opts);
        assert!(!s.is_null());
        assert_eq!(mpv_net_stream_size(s), 65536);
        assert!(mpv_net_stream_is_seekable(s));
        let (mut r0, mut r1) = (0u64, 0u64);
        assert!(mpv_net_stream_cached_range(s, &mut r0, &mut r1));
        assert!(r1 > r0);
        let mut out = vec![0u8; 65536];
        let mut off = 0usize;
        while off < out.len() {
            let n = mpv_net_stream_read(s, out[off..].as_mut_ptr(), out.len() - off);
            assert!(n >= 0);
            if n == 0 {
                break;
            }
            off += n as usize;
        }
        assert_eq!(out, *payload);
        let mut st = MpvNetStats::default();
        mpv_net_stream_stats(s, &mut st);
        assert_eq!(st.bytes_downloaded, 65536);
        mpv_net_stream_close(s);
    }
}

fn spawn_sequential_server(payload: Arc<Vec<u8>>) -> std::net::SocketAddr {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let data = payload;
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                    d.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&d).await;
            });
        }
    });

    addr
}

#[test]
fn slow_sequential_reader_keeps_unread_bytes_when_spill_is_unavailable() {
    let payload = Arc::new(make_deterministic_payload(3 * 1024 * 1024));
    let addr = spawn_sequential_server(Arc::clone(&payload));

    for disk_cache_mode in [mpv_net::DiskCacheMode::Off, mpv_net::DiskCacheMode::On] {
        let stream = FastHttpStream::open(
            &format!("http://{addr}/sequential.mp4"),
            NetClientConfig {
                chunk_size: 64 * 1024,
                max_cache_bytes: 128 * 1024,
                max_disk_cache_bytes: 1024 * 1024,
                disk_cache_mode,
                ..Default::default()
            },
        ).unwrap();
        // A paused player lets the connection run ahead of its demuxer.
        std::thread::sleep(Duration::from_millis(100));
        let mut offset = 0;
        let mut buf = [0; 16 * 1024];
        loop {
            let count = stream.read(&mut buf).unwrap();
            if count == 0 {
                break;
            }
            assert_eq!(&buf[..count], &payload[offset..offset + count]);
            offset += count;
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(offset, payload.len());
    }
}

#[test]
fn cached_range_does_not_bridge_an_unfetched_gap() {
    let chunk_size = 64 * 1024;
    let payload = Arc::new(make_deterministic_payload(16 * chunk_size));
    let addr = spawn_range_server(
        Arc::clone(&payload),
        Duration::ZERO,
        Arc::new(AtomicU32::new(0)),
        None,
    );
    let stream = FastHttpStream::open(
        &format!("http://{addr}/tail.mp4"),
        NetClientConfig {
            chunk_size,
            max_cache_bytes: 8 * chunk_size,
            concurrency: 2,
            ..Default::default()
        },
    ).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while stream.stats().bytes_downloaded < (6 * chunk_size) as u64 {
        assert!(Instant::now() < deadline, "timed out waiting for prefetch");
        std::thread::sleep(Duration::from_millis(5));
    }

    let (start, end) = stream.cached_range();
    assert_eq!(start, 0);
    assert!(end <= (5 * chunk_size) as u64, "tail bridged the hole: {end}");
}

#[test]
fn unreadable_disk_block_is_fetched_again() {
    let chunk_size = 64 * 1024;
    let payload = Arc::new(make_deterministic_payload(16 * chunk_size));
    let addr = spawn_range_server(
        Arc::clone(&payload),
        Duration::ZERO,
        Arc::new(AtomicU32::new(0)),
        None,
    );
    let dir = std::env::temp_dir().join(format!("mpvx-spool-failure-{}", std::process::id()));
    let stream = FastHttpStream::open(
        &format!("http://{addr}/disk.mp4"),
        NetClientConfig {
            chunk_size,
            max_cache_bytes: 2 * chunk_size,
            concurrency: 1,
            disk_cache_mode: mpv_net::DiskCacheMode::On,
            disk_cache_dir: Some(dir.to_string_lossy().into_owned()),
            ..Default::default()
        },
    ).unwrap();
    let mut bytes = [0; 16384];
    while stream.read(&mut bytes).unwrap() > 0 {}

    let deadline = Instant::now() + Duration::from_secs(2);
    while stream.stats().active_requests > 0 {
        assert!(Instant::now() < deadline, "timed out waiting for disk flush");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(stream.stats().cached_disk_bytes > 0);
    let spool = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
    std::fs::OpenOptions::new().write(true).open(spool).unwrap().set_len(0).unwrap();

    stream.seek(0).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = stream.read(&mut bytes).map(|count| bytes[..count].to_vec());
        drop(stream);
        let _ = tx.send(result);
    });
    let recovered = rx.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    assert!(!recovered.is_empty());
    assert_eq!(recovered, payload[..recovered.len()]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while std::fs::remove_dir(&dir).is_err() {
        assert!(Instant::now() < deadline, "timed out waiting for spool cleanup");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn failed_tail_prefetch_does_not_break_an_unrelated_read() {
    let chunk_size = 64 * 1024;
    let payload = Arc::new(make_deterministic_payload(16 * chunk_size));
    let addr = spawn_range_server_filtered(
        Arc::clone(&payload),
        Duration::ZERO,
        Arc::new(AtomicU32::new(0)),
        None,
        Some(15 * chunk_size),
    );
    let stream = FastHttpStream::open(
        &format!("http://{addr}/video.mp4"),
        NetClientConfig {
            chunk_size,
            max_cache_bytes: 2 * chunk_size,
            disk_cache_mode: mpv_net::DiskCacheMode::Off,
            ..Default::default()
        },
    ).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let mut offset = 0;
    let mut buf = vec![0; chunk_size];
    while offset < 6 * chunk_size {
        let count = stream.read(&mut buf).unwrap();
        assert!(count > 0);
        assert_eq!(&buf[..count], &payload[offset..offset + count]);
        offset += count;
    }

    // A failure at the target itself still reaches the caller.
    stream.seek((15 * chunk_size) as u64).unwrap();
    assert!(stream.read(&mut buf).unwrap_err().contains("404"));
}

#[test]
fn test_sequential_200_ok_disk_spill_and_in_cache_seek() {
    let payload = Arc::new(make_deterministic_payload(4 * 1024 * 1024));
    let addr = spawn_sequential_server(Arc::clone(&payload));

    let cfg = NetClientConfig {
        chunk_size: 256 * 1024,
        max_cache_bytes: 768 * 1024,
        disk_cache_mode: mpv_net::DiskCacheMode::Auto,
        prefetch_tail: false,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/seq.mp4"), cfg).unwrap();
    assert!(!s.is_seekable(), "200 OK stream reports non-Range seekable=false");
    assert!(s.is_sequential_seekable(), "but supports in-cache local seek");

    let mut read_all = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < read_all.len() {
        let n = s.read(&mut read_all[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(off, payload.len());
    assert_eq!(read_all, *payload);

    let st = s.stats();
    assert!(st.cached_ram_bytes <= 1024 * 1024, "RAM cache exceeded budget: {}", st.cached_ram_bytes);
    assert!(st.cached_disk_bytes > 0, "Expected sequential disk spill for backward seeks");

    // Seek backward inside evicted-to-disk range and verify byte-exact read
    let back_pos = 300 * 1024u64;
    assert_eq!(s.seek(back_pos).unwrap(), back_pos);
    let mut back_buf = vec![0u8; 64 * 1024];
    let mut boff = 0;
    while boff < back_buf.len() {
        let n = s.read(&mut back_buf[boff..]).unwrap();
        assert!(n > 0);
        boff += n;
    }
    assert_eq!(back_buf, payload[back_pos as usize..back_pos as usize + 64 * 1024]);
}

#[test]
fn test_premature_tcp_drop_auto_reconnects_no_fake_eof() {
    let payload = Arc::new(make_deterministic_payload(512 * 1024));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    let conn_num = Arc::new(AtomicU32::new(0));
    let conn_c = Arc::clone(&conn_num);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            let idx = conn_c.fetch_add(1, Ordering::Relaxed);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut start = 0usize;
                for line in req.lines() {
                    if let Some(rest) = line.strip_prefix("Range: bytes=").or_else(|| line.strip_prefix("range: bytes=")) {
                        start = rest.split('-').next().unwrap_or("0").parse().unwrap_or(0);
                    }
                }
                if idx == 0 {
                    // Send 200 OK Content-Length = full size, then abruptly drop after 128 KB!
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: video/mp4\r\nConnection: close\r\n\r\n",
                        d.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&d[..128 * 1024]).await;
                    drop(sock);
                } else {
                    let slice = &d[start..];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        start,
                        d.len() - 1,
                        d.len(),
                        slice.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                }
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 64 * 1024,
        stall_timeout_secs: 2.0,
        prefetch_tail: false,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/drop.mp4"), cfg).unwrap();
    let mut got = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < got.len() {
        let n = s.read(&mut got[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(off, payload.len(), "Must recover full stream instead of premature EOF");
    assert_eq!(got, *payload);
    assert!(s.stats().reconnects >= 1);
}

#[test]
fn test_stalled_half_open_socket_watchdog_recovers() {
    let payload = Arc::new(make_deterministic_payload(128 * 1024));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    let stalled_once = Arc::new(AtomicU32::new(0));
    let stalled_c = Arc::clone(&stalled_once);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            let sc = Arc::clone(&stalled_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut start = 0usize;
                    let mut end = d.len() - 1;
                    for line in req.lines() {
                        if let Some(rest) = line.strip_prefix("Range: bytes=").or_else(|| line.strip_prefix("range: bytes=")) {
                            let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                        }
                    }
                    if start > 0 && sc.swap(1, Ordering::Relaxed) == 0 {
                        // Stall mid-chunk for 5s (longer than 0.4s stall_timeout_secs)
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                            d.len(),
                            end - start + 1
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        break;
                    }
                    let slice = &d[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        d.len(),
                        slice.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err() || sock.write_all(slice).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 32 * 1024,
        concurrency: 2,
        stall_timeout_secs: 0.4,
        prefetch_tail: false,
        ..Default::default()
    };
    let t0 = Instant::now();
    let s = FastHttpStream::open(&format!("http://{addr}/stall.mp4"), cfg).unwrap();
    let mut got = vec![0u8; payload.len()];
    let mut off = 0;
    while off < got.len() {
        let n = s.read(&mut got[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got, *payload);
    assert!(t0.elapsed() < Duration::from_secs(3), "Should recover fast via stall watchdog");
    assert!(s.stats().stall_recoveries >= 1);
}

#[test]
fn test_range_200_ok_oom_guard_and_signed_url_403_refresh() {
    let payload = Arc::new(make_deterministic_payload(96 * 1024));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    let rogue_200_once = Arc::new(AtomicU32::new(0));
    let rogue_c = Arc::clone(&rogue_200_once);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            let rc = Arc::clone(&rogue_c);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let is_expired = first_line.contains("/expired");
                    let mut start = 0usize;
                    let mut end = d.len() - 1;
                    for line in req.lines() {
                        if let Some(rest) = line.strip_prefix("Range: bytes=").or_else(|| line.strip_prefix("range: bytes=")) {
                            let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                        }
                    }

                    if is_expired && start > 0 {
                        // First time simulate URL expiration (403); next retry after refresh uses /fresh
                        let _ = sock.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await;
                        continue;
                    }
                    if start > 0 && rc.swap(1, Ordering::Relaxed) == 0 {
                        // Rogue 200 OK with bogus 1GB Content-Length on Range fetch -> must trigger OOM guard cleanly
                        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1073741824\r\n\r\n").await;
                        break;
                    }

                    let slice = &d[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        d.len(),
                        slice.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err() || sock.write_all(slice).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let refresher = Arc::new(move |failed: &str, status: u16| -> Option<String> {
        if status == 403 {
            Some(failed.replace("/expired", "/fresh"))
        } else {
            None
        }
    });
    let cfg = NetClientConfig {
        chunk_size: 32 * 1024,
        concurrency: 1,
        prefetch_tail: false,
        url_refresher: Some(refresher),
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/expired"), cfg).unwrap();
    let mut got = vec![0u8; payload.len()];
    let mut off = 0;
    while off < got.len() {
        let n = s.read(&mut got[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got, *payload);
    assert!(s.stats().url_refreshes >= 1);
    assert!(s.stats().retries >= 1);
}

#[test]
fn test_abr_seek_time_and_variant_metadata() {
    let seg0 = make_deterministic_payload(16 * 1024);
    let seg1 = make_deterministic_payload(16 * 1024);
    let seg2 = vec![0xAAu8; 16 * 1024];
    let seg3 = vec![0xBBu8; 16 * 1024];

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let s0 = Arc::new(seg0);
    let s1 = Arc::new(seg1);
    let s2 = Arc::new(seg2.clone());
    let s3 = Arc::new(seg3.clone());

    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let (s0, s1, s2, s3) = (Arc::clone(&s0), Arc::clone(&s1), Arc::clone(&s2), Arc::clone(&s3));
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req.lines().next().unwrap_or("").split_whitespace().nth(1).unwrap_or("/");
                    let (ct, body): (&str, Vec<u8>) = match path {
                        "/master.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\nhigh.m3u8\n".to_vec(),
                        ),
                        "/low.m3u8" | "/high.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5.0,\nseg0.ts\n#EXTINF:5.0,\nseg1.ts\n#EXTINF:5.0,\nseg2.ts\n#EXTINF:5.0,\nseg3.ts\n#EXT-X-ENDLIST\n".to_vec(),
                        ),
                        "/seg0.ts" => ("video/mp2t", (*s0).clone()),
                        "/seg1.ts" => ("video/mp2t", (*s1).clone()),
                        "/seg2.ts" => ("video/mp2t", (*s2).clone()),
                        "/seg3.ts" => ("video/mp2t", (*s3).clone()),
                        _ => ("text/plain", b"not found".to_vec()),
                    };
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err() || sock.write_all(&body).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let abr = AbrStream::open(
        &format!("http://{addr}/master.m3u8"),
        NetClientConfig::default(),
        AbrMode::Auto,
    )
    .unwrap();
    assert!(!abr.is_live());
    assert!((abr.duration() - 20.0).abs() < 0.01);
    assert_eq!(abr.variants().len(), 2);
    assert_eq!(abr.variant_info(1).unwrap().height, 720);

    // Read a tiny prefix from seg0 then seek directly to 11.0s (segment 2: 0xAA bytes)
    let mut head = [0u8; 1024];
    let n = abr.read(&mut head).unwrap();
    assert!(n > 0);

    let landed = abr.seek_time(11.0).unwrap();
    assert!((landed - 10.0).abs() < 0.01);

    let mut tail = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let r = abr.read(&mut chunk).unwrap();
        if r == 0 {
            break;
        }
        tail.extend_from_slice(&chunk[..r]);
    }
    let mut expected = Vec::new();
    expected.extend_from_slice(&seg2);
    expected.extend_from_slice(&seg3);
    assert_eq!(tail, expected);
}

#[test]
fn test_weak_etag_not_sent_in_if_range() {
    let payload = Arc::new(make_deterministic_payload(64 * 1024));
    let saw_if_range = Arc::new(AtomicU32::new(0));

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    let if_range_hits = Arc::clone(&saw_if_range);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(std_listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let data = Arc::clone(&data);
            let if_range_hits = Arc::clone(&if_range_hits);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut range_line: Option<String> = None;
                    let mut has_if_range = false;
                    for line in req.lines() {
                        let lower = line.to_ascii_lowercase();
                        if lower.starts_with("range:") {
                            range_line = Some(line[6..].trim().to_string());
                        } else if lower.starts_with("if-range:") {
                            has_if_range = true;
                        }
                    }

                    if has_if_range {
                        if_range_hits.fetch_add(1, Ordering::Relaxed);
                        // Simulate spec-strict CDN rejecting weak ETag in If-Range with 200 OK
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                            data.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&data).await;
                        continue;
                    }

                    if let Some(rl) = range_line {
                        let spec = rl.trim_start_matches("bytes=");
                        let (s_str, e_str) = spec.split_once('-').unwrap_or(("0", ""));
                        let s: usize = s_str.parse().unwrap_or(0);
                        let e: usize = if e_str.is_empty() {
                            data.len() - 1
                        } else {
                            e_str.parse().unwrap_or(data.len() - 1).min(data.len() - 1)
                        };
                        let slice = &data[s..=e];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nETag: W/\"weak-123\"\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {s}-{e}/{}\r\nContent-Length: {}\r\n\r\n",
                            data.len(),
                            slice.len()
                        );
                        if sock.write_all(hdr.as_bytes()).await.is_err()
                            || sock.write_all(slice).await.is_err()
                        {
                            break;
                        }
                    }
                }
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 16 * 1024,
        concurrency: 2,
        prefetch_tail: false,
        disk_cache_mode: mpv_net::DiskCacheMode::Off,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/weak.mp4"), cfg).unwrap();
    let mut got = vec![0u8; payload.len()];
    let mut off = 0;
    while off < got.len() {
        let n = s.read(&mut got[off..]).unwrap();
        assert!(n > 0);
        off += n;
    }
    assert_eq!(got, *payload);
    assert_eq!(saw_if_range.load(Ordering::Relaxed), 0);
}

#[test]
fn test_416_range_rejected_falls_back_to_progressive() {
    let payload = Arc::new(make_deterministic_payload(40 * 1024));

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(std_listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let data = Arc::clone(&data);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let has_range = req
                        .lines()
                        .any(|l| l.to_ascii_lowercase().starts_with("range:"));
                    if has_range {
                        let resp = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n\r\n";
                        if sock.write_all(resp.as_bytes()).await.is_err() {
                            break;
                        }
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                            data.len()
                        );
                        if sock.write_all(hdr.as_bytes()).await.is_err()
                            || sock.write_all(&data).await.is_err()
                        {
                            break;
                        }
                    }
                }
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 16 * 1024,
        prefetch_tail: false,
        disk_cache_mode: mpv_net::DiskCacheMode::Off,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/no-range.mp4"), cfg).unwrap();
    assert!(!s.is_seekable());
    let mut got = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = s.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&buf[..n]);
    }
    assert_eq!(got, *payload);
}

#[test]
fn test_http_client_pool_reuse() {
    let payload = Arc::new(make_deterministic_payload(4096));
    let accepts = Arc::new(AtomicU32::new(0));

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    let accept_count = Arc::clone(&accepts);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(std_listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            accept_count.fetch_add(1, Ordering::Relaxed);
            let data = Arc::clone(&data);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    if n == 0 {
                        break;
                    }
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\n\r\n",
                        data.len() - 1,
                        data.len(),
                        data.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err()
                        || sock.write_all(&data).await.is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    let cfg = NetClientConfig {
        user_agent: "mpv-net-pool-reuse-test/1.0".to_string(),
        chunk_size: 8192,
        concurrency: 1,
        prefetch_tail: false,
        disk_cache_mode: mpv_net::DiskCacheMode::Off,
        ..Default::default()
    };

    for _ in 0..2 {
        let s = FastHttpStream::open(&format!("http://{addr}/seg.ts"), cfg.clone()).unwrap();
        let mut got = vec![0u8; payload.len()];
        let mut off = 0;
        while off < got.len() {
            let n = s.read(&mut got[off..]).unwrap();
            assert!(n > 0);
            off += n;
        }
        assert_eq!(got, *payload);
        drop(s);
    }

    assert_eq!(accepts.load(Ordering::Relaxed), 1);
}

#[test]
fn test_progressive_open_and_seek_streaming() {
    let payload = Arc::new(make_deterministic_payload(2 * 1024 * 1024));
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(std_listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut start = 0usize;
                    let mut end = d.len() - 1;
                    for line in req.lines() {
                        if let Some(rest) = line
                            .strip_prefix("Range: bytes=")
                            .or_else(|| line.strip_prefix("range: bytes="))
                        {
                            let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                        }
                    }
                    let slice = &d[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        d.len(),
                        slice.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err() {
                        break;
                    }
                    // Drip 16 KiB every 25 ms (~1.6 s per 1 MiB chunk).
                    for part in slice.chunks(16 * 1024) {
                        if sock.write_all(part).await.is_err() {
                            return;
                        }
                        let _ = sock.flush().await;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 1024 * 1024,
        concurrency: 1,
        prefetch_tail: false,
        disk_cache_mode: mpv_net::DiskCacheMode::Off,
        ..Default::default()
    };

    let t0 = Instant::now();
    let s = FastHttpStream::open(&format!("http://{addr}/progressive.mp4"), cfg).unwrap();
    let mut head = vec![0u8; 32 * 1024];
    let mut off = 0usize;
    while off < head.len() {
        let n = s.read(&mut head[off..]).unwrap();
        assert!(n > 0);
        off += n;
    }
    let dt_open_head = t0.elapsed();
    assert!(
        dt_open_head < Duration::from_millis(500),
        "Expected progressive open + 32 KiB read < 500ms, took {dt_open_head:?}"
    );
    assert_eq!(&head[..], &payload[..32 * 1024]);

    let seek_pos = 1024 * 1024u64;
    let t1 = Instant::now();
    assert_eq!(s.seek(seek_pos).unwrap(), seek_pos);
    let mut seek_head = vec![0u8; 32 * 1024];
    let mut soff = 0usize;
    while soff < seek_head.len() {
        let n = s.read(&mut seek_head[soff..]).unwrap();
        assert!(n > 0);
        soff += n;
    }
    let dt_seek_head = t1.elapsed();
    assert!(
        dt_seek_head < Duration::from_millis(500),
        "Expected progressive uncached seek + 32 KiB read < 500ms, took {dt_seek_head:?}"
    );
    assert_eq!(
        &seek_head[..],
        &payload[seek_pos as usize..seek_pos as usize + 32 * 1024]
    );
}

#[test]
fn test_abr_lazy_variant_open_and_progressive_segment() {
    let seg0 = Arc::new(make_deterministic_payload(256 * 1024));
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let s0 = Arc::clone(&seg0);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(std_listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let s0 = Arc::clone(&s0);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                while let Ok(n) = sock.read(&mut buf).await {
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    match path {
                        "/master.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360\n360p.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2500000,RESOLUTION=1280x720\n720p.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080\n1080p.m3u8\n";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/360p.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/720p.m3u8" | "/1080p.m3u8" => {
                            // Slow unused variant playlists; open() must not block on them.
                            tokio::time::sleep(Duration::from_secs(3)).await;
                            let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/seg0.ts" => {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\n\r\n",
                                s0.len()
                            );
                            if sock.write_all(hdr.as_bytes()).await.is_err() {
                                break;
                            }
                            for part in s0.chunks(16 * 1024) {
                                if sock.write_all(part).await.is_err() {
                                    return;
                                }
                                let _ = sock.flush().await;
                                tokio::time::sleep(Duration::from_millis(35)).await;
                            }
                        }
                        _ => {
                            let _ = sock
                                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                                .await;
                        }
                    }
                }
            });
        }
    });

    let t_open = Instant::now();
    let abr = AbrStream::open(
        &format!("http://{addr}/master.m3u8"),
        NetClientConfig::default(),
        AbrMode::ManualVariant(0),
    )
    .unwrap();
    let dt_open = t_open.elapsed();
    assert!(
        dt_open < Duration::from_millis(350),
        "Expected lazy AbrStream::open() < 350ms, took {dt_open:?}"
    );
    assert_eq!(abr.variants().len(), 3);

    let t_first = Instant::now();
    let mut got = Vec::with_capacity(seg0.len());
    let mut chunk = [0u8; 16 * 1024];
    while got.len() < 16 * 1024 {
        let n = abr.read(&mut chunk[..16 * 1024 - got.len()]).unwrap();
        assert!(n > 0);
        got.extend_from_slice(&chunk[..n]);
    }
    let dt_first = t_first.elapsed();
    assert!(
        dt_first < Duration::from_millis(300),
        "Expected progressive first 16 KiB < 300ms (before 560ms segment finishes), took {dt_first:?}"
    );

    loop {
        let n = abr.read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        got.extend_from_slice(&chunk[..n]);
    }
    assert_eq!(got, *seg0);
}

#[test]
fn test_disk_spill_does_not_block_ram_reads() {
    let payload = Arc::new(make_deterministic_payload(3 * 1024 * 1024));
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(std_listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                    d.len()
                );
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(&d).await;
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 256 * 1024,
        max_cache_bytes: 512 * 1024,
        disk_cache_mode: mpv_net::DiskCacheMode::Auto,
        prefetch_tail: false,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/spill.mp4"), cfg).unwrap();

    let mut got = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < got.len() {
        let n = s.read(&mut got[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(off, payload.len());
    assert_eq!(got, *payload);

    let st = s.stats();
    assert!(st.cached_disk_bytes > 0, "Expected non-blocking disk spill > 0");

    let back_pos = 300 * 1024u64;
    assert_eq!(s.seek(back_pos).unwrap(), back_pos);
    let mut back = vec![0u8; 64 * 1024];
    let mut boff = 0usize;
    while boff < back.len() {
        let n = s.read(&mut back[boff..]).unwrap();
        assert!(n > 0);
        boff += n;
    }
    assert_eq!(
        &back[..],
        &payload[back_pos as usize..back_pos as usize + 64 * 1024]
    );
}

#[test]
fn test_abr_seek_after_eof_and_lru_cache_hit() {
    let seg0 = Arc::new(make_deterministic_payload(32 * 1024));
    let seg1 = Arc::new(make_deterministic_payload(32 * 1024));
    let seg2 = Arc::new(vec![0xCDu8; 32 * 1024]);
    let seg3 = Arc::new(vec![0xEFu8; 32 * 1024]);
    let seg_reqs = Arc::new(AtomicU32::new(0));

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let (s0, s1, s2, s3) = (
        Arc::clone(&seg0),
        Arc::clone(&seg1),
        Arc::clone(&seg2),
        Arc::clone(&seg3),
    );
    let rc = Arc::clone(&seg_reqs);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let (s0, s1, s2, s3) = (
                Arc::clone(&s0),
                Arc::clone(&s1),
                Arc::clone(&s2),
                Arc::clone(&s3),
            );
            let rc = Arc::clone(&rc);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    if path == "/missing.ts" {
                        let _ = sock.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n",
                        ).await;
                        continue;
                    }
                    let (ct, body): (&str, Vec<u8>) = match path {
                        "/index.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n#EXTINF:4.0,\nseg2.ts\n#EXTINF:4.0,\nseg3.ts\n#EXT-X-ENDLIST\n".to_vec(),
                        ),
                        "/broken.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nmissing.ts\n#EXTINF:4.0,\nseg2.ts\n#EXT-X-ENDLIST\n".to_vec(),
                        ),
                        "/seg0.ts" => {
                            rc.fetch_add(1, Ordering::Relaxed);
                            ("video/mp2t", (*s0).clone())
                        }
                        "/seg1.ts" => {
                            rc.fetch_add(1, Ordering::Relaxed);
                            ("video/mp2t", (*s1).clone())
                        }
                        "/seg2.ts" => {
                            rc.fetch_add(1, Ordering::Relaxed);
                            ("video/mp2t", (*s2).clone())
                        }
                        "/seg3.ts" => {
                            rc.fetch_add(1, Ordering::Relaxed);
                            ("video/mp2t", (*s3).clone())
                        }
                        _ => ("text/plain", b"not found".to_vec()),
                    };
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err()
                        || sock.write_all(&body).await.is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    let abr = AbrStream::open(
        &format!("http://{addr}/index.m3u8"),
        NetClientConfig::default(),
        AbrMode::Auto,
    )
    .unwrap();

    // Pass 1: drain complete playlist to EOF.
    let mut pass1 = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = abr.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        pass1.extend_from_slice(&buf[..n]);
    }
    let mut expected_all = Vec::new();
    expected_all.extend_from_slice(&seg0);
    expected_all.extend_from_slice(&seg1);
    expected_all.extend_from_slice(&seg2);
    expected_all.extend_from_slice(&seg3);
    assert_eq!(pass1, expected_all);

    // Wait longer than the old 100 ms worker-exit timeout to verify worker stays parked at EOF.
    std::thread::sleep(Duration::from_millis(200));
    let reqs_before = seg_reqs.load(Ordering::Relaxed);

    // Pass 2: seek back to 5.0s (seg1) and read to EOF again; must hit 32 MiB LRU with 0 HTTP fetches.
    let landed = abr.seek_time(5.0).unwrap();
    assert!((landed - 4.0).abs() < 0.01);
    let mut pass2 = Vec::new();
    loop {
        let n = abr.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        pass2.extend_from_slice(&buf[..n]);
    }
    let mut expected_tail = Vec::new();
    expected_tail.extend_from_slice(&seg1);
    expected_tail.extend_from_slice(&seg2);
    expected_tail.extend_from_slice(&seg3);
    assert_eq!(pass2, expected_tail);
    assert_eq!(
        seg_reqs.load(Ordering::Relaxed),
        reqs_before,
        "Expected post-EOF backward seek to serve entirely from ABR LRU cache without HTTP fetches"
    );
    assert!(abr.stats().cache_hits >= 3);

    let broken = AbrStream::open(
        &format!("http://{addr}/broken.m3u8"),
        NetClientConfig::default(),
        AbrMode::Auto,
    ).unwrap();
    loop {
        match broken.read(&mut buf) {
            Ok(n) => assert!(n > 0, "segment failure must not be reported as EOF"),
            Err(error) => {
                assert!(error.contains("404"), "{error}");
                assert_eq!(broken.read(&mut buf).unwrap_err(), error);
                break;
            }
        }
    }
    broken.seek_time(8.0).unwrap();
    let n = broken.read(&mut buf).unwrap();
    assert!(n > 0);
    assert_eq!(&buf[..n], &seg2[..n]);
}

#[test]
fn test_range_206_auto_disk_spill_backward_seek() {
    let payload = Arc::new(make_deterministic_payload(2 * 1024 * 1024));
    let req_count = Arc::new(AtomicU32::new(0));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
    let rc = Arc::clone(&req_count);
    shared_runtime().spawn(async move {
        let l = TcpListener::from_std(listener).unwrap();
        while let Ok((mut sock, _)) = l.accept().await {
            let d = Arc::clone(&data);
            let rc = Arc::clone(&rc);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let n = match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    rc.fetch_add(1, Ordering::Relaxed);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut start = 0usize;
                    let mut end = d.len() - 1;
                    for line in req.lines() {
                        if let Some(rest) = line
                            .strip_prefix("Range: bytes=")
                            .or_else(|| line.strip_prefix("range: bytes="))
                        {
                            let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                            start = a.parse().unwrap_or(0);
                            end = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                        }
                    }
                    let slice = &d[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                        d.len(),
                        slice.len()
                    );
                    if sock.write_all(hdr.as_bytes()).await.is_err()
                        || sock.write_all(slice).await.is_err()
                    {
                        break;
                    }
                }
            });
        }
    });

    let cfg = NetClientConfig {
        chunk_size: 256 * 1024,
        max_cache_bytes: 512 * 1024,
        disk_cache_mode: mpv_net::DiskCacheMode::Auto,
        prefetch_tail: false,
        concurrency: 2,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{addr}/range_spill.mp4"), cfg).unwrap();

    let mut got = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < got.len() {
        let n = s.read(&mut got[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got, *payload);

    let st = s.stats();
    assert!(
        st.cached_disk_bytes > 0,
        "Expected 206 Partial stream with DiskCacheMode::Auto to spill evicted chunks to disk"
    );

    let reqs_before = req_count.load(Ordering::Relaxed);
    assert_eq!(s.seek(0).unwrap(), 0);
    let mut head = vec![0u8; 256 * 1024];
    let mut hoff = 0usize;
    while hoff < head.len() {
        let n = s.read(&mut head[hoff..]).unwrap();
        assert!(n > 0);
        hoff += n;
    }
    assert_eq!(&head[..], &payload[..256 * 1024]);
    assert_eq!(
        req_count.load(Ordering::Relaxed),
        reqs_before,
        "Expected backward seek on spilled 206 stream to trigger 0 extra HTTP requests"
    );
}

#[test]
fn test_http_proxy_forward_range_size_and_auth() {
    let payload = Arc::new(make_deterministic_payload(128 * 1024));
    let origin_hits = Arc::new(AtomicU32::new(0));

    let origin_std = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    origin_std.set_nonblocking(true).unwrap();
    let origin_addr = origin_std.local_addr().unwrap();

    let origin_data = Arc::clone(&payload);
    let origin_hits_bg = Arc::clone(&origin_hits);
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(origin_std).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let d = Arc::clone(&origin_data);
            let hits = Arc::clone(&origin_hits_bg);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                hits.fetch_add(1, Ordering::Relaxed);
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut start = 0usize;
                let mut end = d.len() - 1;
                let mut is_range = false;
                for line in req.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        is_range = true;
                        let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                        start = a.parse().unwrap_or(0);
                        end = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                    }
                }
                let hdr = if is_range {
                    let slice = &d[start..=end];
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        d.len(),
                        slice.len()
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        d.len()
                    )
                };
                let body = if is_range { &d[start..=end] } else { &d[..] };
                let _ = sock.write_all(hdr.as_bytes()).await;
                let _ = sock.write_all(body).await;
            });
        }
    });

    // Local HTTP forward proxy enforcing Basic auth ("user:secret" -> dXNlcjpzZWNyZXQ=)
    // and asserting Accept-Encoding: identity on media requests.
    let proxy_hits = Arc::new(AtomicU32::new(0));
    let seen_identity = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let proxy_std = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy_std.set_nonblocking(true).unwrap();
    let proxy_addr = proxy_std.local_addr().unwrap();

    let proxy_hits_bg = Arc::clone(&proxy_hits);
    let seen_id_bg = Arc::clone(&seen_identity);
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(proxy_std).unwrap();
        loop {
            let Ok((mut client_sock, _)) = listener.accept().await else {
                break;
            };
            let p_hits = Arc::clone(&proxy_hits_bg);
            let p_id = Arc::clone(&seen_id_bg);
            tokio::spawn(async move {
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = client_sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                p_hits.fetch_add(1, Ordering::Relaxed);
                let req_str = String::from_utf8_lossy(&req_buf);
                let mut lines = req_str.lines();
                let first_line = lines.next().unwrap_or("");
                let mut auth_ok = false;
                let mut has_identity = false;
                let mut fwd_headers = Vec::new();
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if lower.starts_with("proxy-authorization:") {
                        if line.trim().ends_with("Basic dXNlcjpzZWNyZXQ=") {
                            auth_ok = true;
                        }
                        continue;
                    }
                    if lower.starts_with("proxy-connection:") || lower.starts_with("connection:") {
                        continue;
                    }
                    if lower.starts_with("accept-encoding:") && lower.contains("identity") {
                        has_identity = true;
                    }
                    fwd_headers.push(line.to_string());
                }
                if !auth_ok {
                    let _ = client_sock
                        .write_all(
                            b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"mpv\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                }
                if !has_identity {
                    p_id.store(false, Ordering::Relaxed);
                }
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let target = parts.next().unwrap_or("/");
                let parsed = url::Url::parse(target).unwrap();
                let target_port = parsed.port_or_known_default().unwrap_or(80);
                let target_host = parsed.host_str().unwrap_or("127.0.0.1");
                let mut path = parsed.path().to_string();
                if let Some(q) = parsed.query() {
                    path.push('?');
                    path.push_str(q);
                }

                let Ok(mut upstream) =
                    tokio::net::TcpStream::connect((target_host, target_port)).await
                else {
                    let _ = client_sock
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                        .await;
                    return;
                };
                let mut fwd = format!("{method} {path} HTTP/1.1\r\n");
                for h in fwd_headers {
                    fwd.push_str(&h);
                    fwd.push_str("\r\n");
                }
                fwd.push_str("Connection: close\r\n\r\n");
                if upstream.write_all(fwd.as_bytes()).await.is_err() {
                    return;
                }
                let _ = tokio::io::copy(&mut upstream, &mut client_sock).await;
            });
        }
    });

    // Wrong credentials must return clear 407 error instead of hanging or corrupting
    let bad_cfg = NetClientConfig {
        http_proxy: Some(format!("http://user:wrong@{proxy_addr}")),
        no_proxy: Some(String::new()),
        ..Default::default()
    };
    let bad_err = match FastHttpStream::open(&format!("http://{origin_addr}/movie.mp4"), bad_cfg) {
        Ok(_) => panic!("Expected 407 Proxy Authentication Required error"),
        Err(e) => e,
    };
    assert!(
        bad_err.contains("407"),
        "Expected clear HTTP 407 message, got: {bad_err}"
    );

    // Valid credentials must stream full file with exact size + seeks through proxy
    let ok_cfg = NetClientConfig {
        http_proxy: Some(format!("http://user:secret@{proxy_addr}")),
        no_proxy: Some(String::new()),
        chunk_size: 32 * 1024,
        concurrency: 2,
        ..Default::default()
    };
    let s = FastHttpStream::open(&format!("http://{origin_addr}/movie.mp4"), ok_cfg).unwrap();
    assert_eq!(s.size(), Some(payload.len() as u64));
    assert!(s.is_seekable());

    let mut out = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < out.len() {
        let n = s.read(&mut out[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(off, payload.len());
    assert_eq!(out, *payload);
    assert!(
        proxy_hits.load(Ordering::Relaxed) >= 2,
        "Expected requests to traverse local HTTP proxy"
    );
    assert!(
        seen_identity.load(Ordering::Relaxed),
        "Expected Accept-Encoding: identity on all proxied media requests"
    );
}

#[test]
fn test_no_proxy_bypass_and_direct_override() {
    let payload = Arc::new(make_deterministic_payload(64 * 1024));
    let addr = spawn_range_server(Arc::clone(&payload), Duration::ZERO, Arc::new(AtomicU32::new(0)), None);

    // Acquire an immediately-dead port so proxy would ECONNREFUSED instantly if used
    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_addr = dead_listener.local_addr().unwrap();
    drop(dead_listener);

    // no_proxy matching 127.0.0.1 bypasses the dead proxy cleanly
    let cfg_bypass = NetClientConfig {
        http_proxy: Some(format!("http://{dead_addr}")),
        no_proxy: Some("127.0.0.1".to_string()),
        chunk_size: 32 * 1024,
        ..Default::default()
    };
    let s1 = FastHttpStream::open(&format!("http://{addr}/direct.mp4"), cfg_bypass).unwrap();
    assert_eq!(s1.size(), Some(payload.len() as u64));
    let mut b1 = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < b1.len() {
        let n = s1.read(&mut b1[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(b1, *payload);

    // http_proxy = "none" explicitly disables proxies
    let cfg_none = NetClientConfig {
        http_proxy: Some("none".to_string()),
        no_proxy: Some(String::new()),
        chunk_size: 32 * 1024,
        ..Default::default()
    };
    let s2 = FastHttpStream::open(&format!("http://{addr}/none.mp4"), cfg_none).unwrap();
    assert_eq!(s2.size(), Some(payload.len() as u64));
}

fn spawn_mock_socks5_server(
    expected_user: &'static str,
    expected_pass: &'static str,
    domain_override_ip: std::net::Ipv4Addr,
    seen_domains: Arc<std::sync::Mutex<Vec<String>>>,
) -> std::net::SocketAddr {
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let seen_domains = Arc::clone(&seen_domains);
            tokio::spawn(async move {
                // RFC 1928 method greeting
                let mut hdr = [0u8; 2];
                if sock.read_exact(&mut hdr).await.is_err() || hdr[0] != 0x05 {
                    return;
                }
                let nmethods = hdr[1] as usize;
                let mut methods = vec![0u8; nmethods];
                if sock.read_exact(&mut methods).await.is_err() {
                    return;
                }
                let use_auth = methods.contains(&0x02);
                let chosen = if use_auth { 0x02 } else if methods.contains(&0x00) { 0x00 } else { 0xFF };
                if sock.write_all(&[0x05, chosen]).await.is_err() || chosen == 0xFF {
                    return;
                }

                // RFC 1929 username/password subnegotiation
                if chosen == 0x02 {
                    let mut v_ulen = [0u8; 2];
                    if sock.read_exact(&mut v_ulen).await.is_err() || v_ulen[0] != 0x01 {
                        return;
                    }
                    let mut u = vec![0u8; v_ulen[1] as usize];
                    if sock.read_exact(&mut u).await.is_err() {
                        return;
                    }
                    let mut plen = [0u8; 1];
                    if sock.read_exact(&mut plen).await.is_err() {
                        return;
                    }
                    let mut p = vec![0u8; plen[0] as usize];
                    if sock.read_exact(&mut p).await.is_err() {
                        return;
                    }
                    if u == expected_user.as_bytes() && p == expected_pass.as_bytes() {
                        let _ = sock.write_all(&[0x01, 0x00]).await;
                    } else {
                        let _ = sock.write_all(&[0x01, 0x01]).await;
                        return;
                    }
                } else {
                    // Reject unauthenticated clients when credentials are required
                    let _ = sock.write_all(&[0x05, 0x02, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await;
                    return;
                }

                // RFC 1928 CONNECT request
                let mut req4 = [0u8; 4];
                if sock.read_exact(&mut req4).await.is_err() || req4[0] != 0x05 || req4[1] != 0x01 {
                    return;
                }
                let target_ip: std::net::IpAddr = match req4[3] {
                    0x01 => {
                        let mut ip4 = [0u8; 4];
                        if sock.read_exact(&mut ip4).await.is_err() {
                            return;
                        }
                        std::net::IpAddr::V4(std::net::Ipv4Addr::from(ip4))
                    }
                    0x03 => {
                        let mut dlen = [0u8; 1];
                        if sock.read_exact(&mut dlen).await.is_err() {
                            return;
                        }
                        let mut dom = vec![0u8; dlen[0] as usize];
                        if sock.read_exact(&mut dom).await.is_err() {
                            return;
                        }
                        let dom_s = String::from_utf8_lossy(&dom).to_string();
                        seen_domains.lock().unwrap().push(dom_s);
                        std::net::IpAddr::V4(domain_override_ip)
                    }
                    0x04 => {
                        let mut ip6 = [0u8; 16];
                        if sock.read_exact(&mut ip6).await.is_err() {
                            return;
                        }
                        std::net::IpAddr::V6(std::net::Ipv6Addr::from(ip6))
                    }
                    _ => return,
                };
                let mut port_b = [0u8; 2];
                if sock.read_exact(&mut port_b).await.is_err() {
                    return;
                }
                let port = u16::from_be_bytes(port_b);

                let Ok(mut upstream) = tokio::net::TcpStream::connect((target_ip, port)).await else {
                    let _ = sock.write_all(&[0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0]).await;
                    return;
                };
                if sock
                    .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0, 0])
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut sock, &mut upstream).await;
            });
        }
    });

    addr
}

#[test]
fn test_socks5_and_socks5h_proxy_stream_and_abr() {
    let mp4_payload = Arc::new(make_deterministic_payload(128 * 1024));
    let seg0 = Arc::new(make_deterministic_payload(32 * 1024));
    let seg1 = Arc::new(make_deterministic_payload(32 * 1024));

    let origin_std = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    origin_std.set_nonblocking(true).unwrap();
    let origin_addr = origin_std.local_addr().unwrap();

    let d_mp4 = Arc::clone(&mp4_payload);
    let d_s0 = Arc::clone(&seg0);
    let d_s1 = Arc::clone(&seg1);
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(origin_std).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mp4 = Arc::clone(&d_mp4);
            let s0 = Arc::clone(&d_s0);
            let s1 = Arc::clone(&d_s1);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                loop {
                    let Ok(n) = sock.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    if path == "/master.m3u8" {
                        let body = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360\nlow/index.m3u8\n";
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else if path == "/low/index.m3u8" {
                        let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\nseg0.ts\n#EXTINF:2.0,\nseg1.ts\n#EXT-X-ENDLIST\n";
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n",
                            body.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(body).await;
                    } else if path == "/low/seg0.ts" {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\n\r\n",
                            s0.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&s0).await;
                    } else if path == "/low/seg1.ts" {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: {}\r\n\r\n",
                            s1.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&s1).await;
                    } else {
                        let mut s = 0usize;
                        let mut e = mp4.len() - 1;
                        let mut is_r = false;
                        for line in req.lines() {
                            if let Some(rest) = line
                                .strip_prefix("Range: bytes=")
                                .or_else(|| line.strip_prefix("range: bytes="))
                            {
                                is_r = true;
                                let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                                s = a.parse().unwrap_or(0);
                                e = b.parse().unwrap_or(mp4.len() - 1).min(mp4.len() - 1);
                            }
                        }
                        if is_r {
                            let sl = &mp4[s..=e];
                            let hdr = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {s}-{e}/{}\r\nContent-Length: {}\r\n\r\n",
                                mp4.len(),
                                sl.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(sl).await;
                        } else {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                                mp4.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&mp4).await;
                        }
                    }
                }
            });
        }
    });

    let seen_domains = Arc::new(std::sync::Mutex::new(Vec::new()));
    let socks_addr = spawn_mock_socks5_server(
        "vpn",
        "pass123",
        std::net::Ipv4Addr::LOCALHOST,
        Arc::clone(&seen_domains),
    );

    // 1. Direct IP over authenticated socks5://
    let cfg_s5 = NetClientConfig {
        http_proxy: Some(format!("socks5://vpn:pass123@{socks_addr}")),
        no_proxy: Some(String::new()),
        chunk_size: 32 * 1024,
        concurrency: 2,
        ..Default::default()
    };
    let s5 = FastHttpStream::open(&format!("http://{origin_addr}/video.mp4"), cfg_s5).unwrap();
    assert_eq!(s5.size(), Some(mp4_payload.len() as u64));
    let mut got5 = vec![0u8; mp4_payload.len()];
    let mut off = 0usize;
    while off < got5.len() {
        let n = s5.read(&mut got5[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got5, *mp4_payload);

    // 2. Remote domain resolution over socks5h:// (proving zero local DNS leak)
    let cfg_s5h = NetClientConfig {
        http_proxy: Some(format!("socks5h://vpn:pass123@{socks_addr}")),
        no_proxy: Some(String::new()),
        chunk_size: 32 * 1024,
        concurrency: 2,
        ..Default::default()
    };
    let s5h = FastHttpStream::open(
        &format!("http://test-media.local:{}/video.mp4", origin_addr.port()),
        cfg_s5h.clone(),
    )
    .unwrap();
    assert_eq!(s5h.size(), Some(mp4_payload.len() as u64));
    let mut got5h = vec![0u8; mp4_payload.len()];
    let mut off = 0usize;
    while off < got5h.len() {
        let n = s5h.read(&mut got5h[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got5h, *mp4_payload);
    assert!(
        seen_domains
            .lock()
            .unwrap()
            .iter()
            .any(|d| d == "test-media.local"),
        "Expected socks5h:// to transmit domain hostname to proxy for remote DNS"
    );

    // 3. HLS ABR playback end-to-end through socks5h://
    let abr = AbrStream::open(
        &format!("http://test-media.local:{}/master.m3u8", origin_addr.port()),
        cfg_s5h,
        AbrMode::Auto,
    )
    .unwrap();
    let mut abr_out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = abr.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        abr_out.extend_from_slice(&buf[..n]);
    }
    let mut expected_abr = Vec::new();
    expected_abr.extend_from_slice(&seg0);
    expected_abr.extend_from_slice(&seg1);
    assert_eq!(abr_out, expected_abr);

    // 4. Bad SOCKS5 credentials fail cleanly
    let bad_s5 = NetClientConfig {
        http_proxy: Some(format!("socks5://vpn:badpass@{socks_addr}")),
        no_proxy: Some(String::new()),
        ..Default::default()
    };
    assert!(FastHttpStream::open(&format!("http://{origin_addr}/video.mp4"), bad_s5).is_err());
}

#[test]
fn test_proxy_quirks_unknown_range_total_redirect_pin_and_502_retry() {
    let payload = Arc::new(make_deterministic_payload(128 * 1024));
    let redirect_hits = Arc::new(AtomicU32::new(0));
    let open502_hits = Arc::new(AtomicU32::new(0));
    let mismatch_hits = Arc::new(AtomicU32::new(0));

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let d_bg = Arc::clone(&payload);
    let r_hits = Arc::clone(&redirect_hits);
    let f_hits = Arc::clone(&open502_hits);
    let m_hits = Arc::clone(&mismatch_hits);
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let d = Arc::clone(&d_bg);
            let rh = Arc::clone(&r_hits);
            let fh = Arc::clone(&f_hits);
            let mh = Arc::clone(&m_hits);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                loop {
                    let Ok(n) = sock.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let path = first.split_whitespace().nth(1).unwrap_or("/");
                    let mut range_hdr: Option<(usize, usize)> = None;
                    for line in req.lines() {
                        if let Some(rest) = line
                            .strip_prefix("Range: bytes=")
                            .or_else(|| line.strip_prefix("range: bytes="))
                        {
                            let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                            let s = a.parse().unwrap_or(0);
                            let e = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                            range_hdr = Some((s, e));
                        }
                    }

                    if path == "/unknown_total.bin" {
                        // Quirky proxy: replies 206 with `/*` when Range is sent, forcing truncation
                        // if player doesn't fall back to unbounded GET!
                        if let Some((s, e)) = range_hdr {
                            let sl = &d[s..=e];
                            let hdr = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes {s}-{e}/*\r\nContent-Length: {}\r\n\r\n",
                                sl.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(sl).await;
                        } else {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                                d.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&d).await;
                        }
                    } else if path == "/redirect.bin" {
                        rh.fetch_add(1, Ordering::Relaxed);
                        let hdr = "HTTP/1.1 302 Found\r\nLocation: /pinned.bin\r\nContent-Length: 0\r\n\r\n";
                        let _ = sock.write_all(hdr.as_bytes()).await;
                    } else if path == "/flaky502.bin" && fh.fetch_add(1, Ordering::Relaxed) == 0 {
                        let _ = sock
                            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                            .await;
                    } else if path == "/mismatched_cr.bin"
                        && range_hdr.is_some_and(|(s, _)| s == 16 * 1024)
                        && mh.fetch_add(1, Ordering::Relaxed) == 0
                    {
                        // Quirky proxy serves chunk 0 bytes with Content-Range: 0-16383 on request for 16384-32767
                        let sl = &d[0..16 * 1024];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Range: bytes 0-16383/{}\r\nContent-Length: {}\r\n\r\n",
                            d.len(),
                            sl.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(sl).await;
                    } else if let Some((s, e)) = range_hdr {
                        let sl = &d[s..=e];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {s}-{e}/{}\r\nContent-Length: {}\r\n\r\n",
                            d.len(),
                            sl.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(sl).await;
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\n\r\n",
                            d.len()
                        );
                        let _ = sock.write_all(hdr.as_bytes()).await;
                        let _ = sock.write_all(&d).await;
                    }
                }
            });
        }
    });

    // 1. 206 with `/*` must fall back cleanly and read full 128 KiB without truncating at chunk_size
    let cfg1 = NetClientConfig {
        chunk_size: 16 * 1024,
        ..Default::default()
    };
    let s_unk = FastHttpStream::open(&format!("http://{addr}/unknown_total.bin"), cfg1).unwrap();
    assert_eq!(s_unk.size(), Some(payload.len() as u64));
    let mut got_unk = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < got_unk.len() {
        let n = s_unk.read(&mut got_unk[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(off, payload.len());
    assert_eq!(got_unk, *payload);

    // 2. 302 redirect pins final URL so redirector is hit only once
    let cfg2 = NetClientConfig {
        chunk_size: 16 * 1024,
        concurrency: 2,
        ..Default::default()
    };
    let s_red = FastHttpStream::open(&format!("http://{addr}/redirect.bin"), cfg2).unwrap();
    let mut got_red = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < got_red.len() {
        let n = s_red.read(&mut got_red[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got_red, *payload);
    assert_eq!(
        redirect_hits.load(Ordering::Relaxed),
        1,
        "Expected redirect target URL to be pinned after open()"
    );

    // 3. Initial 502 Bad Gateway retries and recovers seamlessly
    let cfg3 = NetClientConfig {
        chunk_size: 32 * 1024,
        ..Default::default()
    };
    let s_502 = FastHttpStream::open(&format!("http://{addr}/flaky502.bin"), cfg3).unwrap();
    assert_eq!(s_502.size(), Some(payload.len() as u64));

    // 4. Mismatched Content-Range start is rejected and retried without data corruption
    let cfg4 = NetClientConfig {
        chunk_size: 16 * 1024,
        concurrency: 1,
        prefetch_tail: false,
        ..Default::default()
    };
    let s_mm = FastHttpStream::open(&format!("http://{addr}/mismatched_cr.bin"), cfg4).unwrap();
    let mut got_mm = vec![0u8; payload.len()];
    let mut off = 0usize;
    while off < got_mm.len() {
        let n = s_mm.read(&mut got_mm[off..]).unwrap();
        if n == 0 {
            break;
        }
        off += n;
    }
    assert_eq!(got_mm, *payload);
    assert!(mismatch_hits.load(Ordering::Relaxed) >= 1);
}

#[test]
fn test_shaka_hlsjs_dual_ewma_hysteresis_and_abandon() {
    let variants = vec![
        VariantStream {
            id: "low".into(),
            bandwidth_bps: 500_000,
            width: 640,
            height: 360,
            codecs: String::new(),
            frame_rate: 30.0,
            media_url: String::new(),
            init_url: None,
            init_byte_range: None,
            segments: Vec::new(),
            is_live: false,
            target_duration: 2.0,
            media_kind: mpv_net::MediaKind::VideoAudioMuxed,
        },
        VariantStream {
            id: "high".into(),
            bandwidth_bps: 4_000_000,
            width: 1920,
            height: 1080,
            codecs: String::new(),
            frame_rate: 30.0,
            media_url: String::new(),
            init_url: None,
            init_byte_range: None,
            segments: Vec::new(),
            is_live: false,
            target_duration: 2.0,
            media_kind: mpv_net::MediaKind::VideoAudioMuxed,
        },
    ];

    // Unit checks for Shaka/hls.js time-weighted Dual-EWMA + asymmetric hysteresis
    let mut ctrl = AbrController::new();
    let before = ctrl.estimated_bps();
    // Noise < 16 KiB must be ignored completely
    ctrl.record_sample(4096, Duration::from_secs(10));
    assert_eq!(ctrl.estimated_bps(), before);

    // Steady ~6 Mbps samples allow upswitch to 4 Mbps variant
    ctrl.record_sample(1_500_000, Duration::from_secs(2)); // 6.0 Mbps
    assert!(ctrl.estimated_bps() >= 5_500_000);
    assert_eq!(ctrl.select_variant(&variants, 0, 0.80, AbrMode::Auto, 1), 1);

    // Slow 2.5s transfer (~104 kbps) causes fast EWMA (2s half-life) to drop rapidly below 4 Mbps
    // so min(fast, slow) triggers immediate zero-cooldown downgrade
    ctrl.record_sample(32 * 1024, Duration::from_millis(2500));
    assert!(
        ctrl.estimated_bps() < 4_000_000,
        "Expected Dual-EWMA min(fast, slow) to react quickly to bandwidth drop, got {}",
        ctrl.estimated_bps()
    );
    assert_eq!(ctrl.select_variant(&variants, 1, 0.50, AbrMode::Auto, 2), 0);

    // Live AbrStream test: start on high variant (4 Mbps, expected seg2 = 1 MiB for 2.0s),
    // throttle high/seg2.ts mid-download so in-flight abandon cancels high/seg2 and switches cleanly to low/seg2!
    let low_s0 = Arc::new(make_deterministic_payload(32 * 1024));
    let low_s1 = Arc::new(make_deterministic_payload(32 * 1024));
    let low_s2 = Arc::new(make_deterministic_payload(32 * 1024));
    let high_s0 = Arc::new(make_deterministic_payload(64 * 1024));
    let high_s1 = Arc::new(make_deterministic_payload(64 * 1024));
    let high_s2 = Arc::new(make_deterministic_payload(1024 * 1024));

    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let (ls0, ls1, ls2) = (Arc::clone(&low_s0), Arc::clone(&low_s1), Arc::clone(&low_s2));
    let (hs0, hs1, hs2) = (Arc::clone(&high_s0), Arc::clone(&high_s1), Arc::clone(&high_s2));
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let ls0 = Arc::clone(&ls0);
            let ls1 = Arc::clone(&ls1);
            let ls2 = Arc::clone(&ls2);
            let hs0 = Arc::clone(&hs0);
            let hs1 = Arc::clone(&hs1);
            let hs2 = Arc::clone(&hs2);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    match path {
                        "/master.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=640x360\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080\nhigh.m3u8\n";
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n", body.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/low.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/low/seg0.ts\n#EXTINF:2.0,\n/low/seg1.ts\n#EXTINF:2.0,\n/low/seg2.ts\n#EXT-X-ENDLIST\n";
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n", body.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/high.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/high/seg0.ts\n#EXTINF:2.0,\n/high/seg1.ts\n#EXTINF:2.0,\n/high/seg2.ts\n#EXT-X-ENDLIST\n";
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n", body.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/low/seg0.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", ls0.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&ls0).await;
                        }
                        "/low/seg1.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", ls1.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&ls1).await;
                        }
                        "/low/seg2.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", ls2.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&ls2).await;
                        }
                        "/high/seg0.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", hs0.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&hs0).await;
                        }
                        "/high/seg1.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", hs1.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&hs1).await;
                        }
                        "/high/seg2.ts" => {
                            // Deliberately trickle ~8 KiB/s so in-flight abandon triggers mid-prefetch
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", hs2.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            for chunk in hs2.chunks(2048) {
                                if sock.write_all(chunk).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(250)).await;
                            }
                        }
                        _ => break,
                    }
                }
            });
        }
    });

    // Warm global EWMA so pick_initial_variant chooses high variant (4 Mbps -> requires >= 8 Mbps cap -> actually pick_initial_variant caps at 3.5 Mbps!).
    // With global EWMA high, check if high bandwidth is picked OR let's make high=3_000_000 (< 3.5 Mbps) or start in Auto and wait: actually master has 4_000_000 > 3_500_000!
    // Wait: pick_initial_variant caps at 3_500_000! Let's check: if global EWMA is warmed to 20 Mbps and master has 2_500_000 (or wait: we want seg2 abandon regardless; let's force initial variant? Wait: forced < 0 is required for abandon!).
    // Using a 2_500_000 high variant lets pick_initial_variant start at variant 1 automatically without exceeding 3.5 Mbps!
    let _ = hs2;
    let abr_cfg = NetClientConfig::default();
    // Seed global bandwidth high (~40 Mbps) so Auto mode starts on variant 1 immediately
    record_global_bandwidth(256 * 1024, Duration::from_millis(50));
    let abr = AbrStream::open(&format!("http://{addr}/master.m3u8"), abr_cfg, AbrMode::Auto).unwrap();
    // Note: pick_initial_variant caps initial startup at 3.5 Mbps so variant 0 (400 kbps) starts if variant 1 is 4 Mbps;
    // verify playback finishes cleanly regardless, and let's test explicit variant-1 startup via <=3.5Mbps below!
    let mut got_a = Vec::new();
    let mut tmp = [0u8; 8192];
    loop {
        let n = abr.read(&mut tmp).unwrap();
        if n == 0 {
            break;
        }
        got_a.extend_from_slice(&tmp[..n]);
    }
    assert!(!got_a.is_empty());

    // Dedicated server with high variant = 2_400_000 bps (< 3.5 Mbps startup cap) to test true variant 1 -> 0 abandon!
    let std_l2 = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_l2.set_nonblocking(true).unwrap();
    let addr2 = std_l2.local_addr().unwrap();
    let (ls0b, ls1b, ls2b) = (Arc::clone(&low_s0), Arc::clone(&low_s1), Arc::clone(&low_s2));
    let (hs0b, hs1b, hs2b) = (Arc::clone(&high_s0), Arc::clone(&high_s1), Arc::clone(&high_s2));
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(std_l2).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let ls0 = Arc::clone(&ls0b);
            let ls1 = Arc::clone(&ls1b);
            let ls2 = Arc::clone(&ls2b);
            let hs0 = Arc::clone(&hs0b);
            let hs1 = Arc::clone(&hs1b);
            let hs2 = Arc::clone(&hs2b);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                loop {
                    let Ok(n) = sock.read(&mut buf).await else {
                        break;
                    };
                    if n == 0 {
                        break;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or("")
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/");
                    match path {
                        "/master.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=400000,RESOLUTION=640x360\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1280x720\nhigh.m3u8\n";
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n", body.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/low.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/low/seg0.ts\n#EXTINF:2.0,\n/low/seg1.ts\n#EXTINF:2.0,\n/low/seg2.ts\n#EXT-X-ENDLIST\n";
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n", body.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/high.m3u8" => {
                            let body = b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2.0,\n/high/seg0.ts\n#EXTINF:2.0,\n/high/seg1.ts\n#EXTINF:2.0,\n/high/seg2.ts\n#EXT-X-ENDLIST\n";
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\n\r\n", body.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(body).await;
                        }
                        "/low/seg0.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", ls0.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&ls0).await;
                        }
                        "/low/seg1.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", ls1.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&ls1).await;
                        }
                        "/low/seg2.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", ls2.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&ls2).await;
                        }
                        "/high/seg0.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", hs0.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&hs0).await;
                        }
                        "/high/seg1.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", hs1.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&hs1).await;
                        }
                        "/high/seg2.ts" => {
                            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", hs2.len());
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            for chunk in hs2.chunks(2048) {
                                if sock.write_all(chunk).await.is_err() {
                                    break;
                                }
                                tokio::time::sleep(Duration::from_millis(250)).await;
                            }
                        }
                        _ => break,
                    }
                }
            });
        }
    });

    record_global_bandwidth(256 * 1024, Duration::from_millis(20)); // ~100 Mbps
    let t0 = Instant::now();
    let abr2 = AbrStream::open(&format!("http://{addr2}/master.m3u8"), NetClientConfig::default(), AbrMode::Auto).unwrap();
    assert_eq!(abr2.current_variant(), 1);
    let mut got2 = Vec::new();
    loop {
        let n = abr2.read(&mut tmp).unwrap();
        if n == 0 {
            break;
        }
        got2.extend_from_slice(&tmp[..n]);
    }
    let elapsed = t0.elapsed();
    assert_eq!(
        abr2.current_variant(),
        0,
        "Expected in-flight abandon to downswitch from high variant 1 to low variant 0"
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "Expected in-flight abandon to rescue throttled segment fast (took {elapsed:?})"
    );
    let mut expected2 = Vec::new();
    expected2.extend_from_slice(&high_s0);
    expected2.extend_from_slice(&high_s1);
    expected2.extend_from_slice(&low_s2);
    assert_eq!(
        got2, expected2,
        "Expected clean zero-corruption segment boundary switch from high to low"
    );
}

#[test]
fn test_fetch_bytes_range_proxy_and_cancel() {
    use mpv_net::ffi::{mpv_net_fetch_bytes, mpv_net_free_bytes, MpvNetOpenOpts};
    use std::ffi::CString;
    use std::sync::{atomic::AtomicBool, Mutex};

    let payload = Arc::new(make_deterministic_payload(64 * 1024));
    let seen_range = Arc::new(Mutex::new(String::new()));
    let proxy_hits = Arc::new(AtomicU32::new(0));

    let origin_std = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    origin_std.set_nonblocking(true).unwrap();
    let origin_addr = origin_std.local_addr().unwrap();

    let origin_data = Arc::clone(&payload);
    let seen_range_bg = Arc::clone(&seen_range);
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(origin_std).unwrap();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let d = Arc::clone(&origin_data);
            let sr = Arc::clone(&seen_range_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                if path == "/slow" {
                    let hdr = "HTTP/1.1 200 OK\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&d[..1024]).await;
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    return;
                }
                let mut start = 0usize;
                let mut end = d.len() - 1;
                let mut is_range = false;
                for line in req.lines() {
                    if let Some(rest) = line
                        .strip_prefix("Range: bytes=")
                        .or_else(|| line.strip_prefix("range: bytes="))
                    {
                        is_range = true;
                        *sr.lock().unwrap() = rest.trim().to_string();
                        let (a, b) = rest.split_once('-').unwrap_or(("0", ""));
                        start = a.parse().unwrap_or(0);
                        end = b.parse().unwrap_or(d.len() - 1).min(d.len() - 1);
                    }
                }
                if is_range {
                    let slice = &d[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        d.len(),
                        slice.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        d.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&d).await;
                }
            });
        }
    });

    // Local HTTP forward proxy
    let proxy_std = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    proxy_std.set_nonblocking(true).unwrap();
    let proxy_addr = proxy_std.local_addr().unwrap();
    let proxy_hits_bg = Arc::clone(&proxy_hits);
    shared_runtime().spawn(async move {
        let listener = TcpListener::from_std(proxy_std).unwrap();
        loop {
            let Ok((mut client_sock, _)) = listener.accept().await else {
                break;
            };
            let p_hits = Arc::clone(&proxy_hits_bg);
            tokio::spawn(async move {
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 4096];
                loop {
                    let Ok(n) = client_sock.read(&mut tmp).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                p_hits.fetch_add(1, Ordering::Relaxed);
                let req_str = String::from_utf8_lossy(&req_buf);
                let mut lines = req_str.lines();
                let first_line = lines.next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let target = parts.next().unwrap_or("/");
                let parsed = url::Url::parse(target).unwrap();
                let host = parsed.host_str().unwrap_or("127.0.0.1");
                let port = parsed.port_or_known_default().unwrap_or(80);
                let path = parsed.path();
                let Ok(mut upstream) = tokio::net::TcpStream::connect((host, port)).await else {
                    return;
                };
                let mut fwd = format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n");
                for line in lines {
                    if line.is_empty() {
                        break;
                    }
                    let l = line.to_ascii_lowercase();
                    if l.starts_with("connection:") || l.starts_with("proxy-connection:") {
                        continue;
                    }
                    fwd.push_str(line);
                    fwd.push_str("\r\n");
                }
                fwd.push_str("\r\n");
                let _ = upstream.write_all(fwd.as_bytes()).await;
                let _ = tokio::io::copy_bidirectional(&mut client_sock, &mut upstream).await;
            });
        }
    });

    fn base_opts(url: &CString, proxy: &CString, no_proxy: &CString) -> MpvNetOpenOpts {
        MpvNetOpenOpts {
            url: url.as_ptr(),
            user_agent: std::ptr::null(),
            referer: std::ptr::null(),
            custom_headers: std::ptr::null(),
            http_proxy: proxy.as_ptr(),
            timeout_secs: 4.0,
            tls_verify: true,
            concurrency: 1,
            chunk_size: 65536,
            max_cache_bytes: 0,
            prefetch_tail: false,
            stall_timeout_secs: 4.0,
            disk_cache_mode: 1,
            disk_cache_dir: std::ptr::null(),
            max_disk_cache_bytes: 0,
            cookie_header: std::ptr::null(),
            enable_http3: false,
            url_refresh_cb: None,
            url_refresh_ctx: std::ptr::null_mut(),
            no_proxy: no_proxy.as_ptr(),
            proxy_http1_only: true,
        }
    }

    let url_sb = CString::new(format!("http://{origin_addr}/sb.jpg")).unwrap();
    let url_slow = CString::new(format!("http://{origin_addr}/slow")).unwrap();
    let proxy_c = CString::new(format!("http://{proxy_addr}")).unwrap();
    let no_proxy_empty = CString::new("").unwrap();

    // 1. Full fetch through local HTTP proxy
    unsafe {
        let opts = base_opts(&url_sb, &proxy_c, &no_proxy_empty);
        let cancel: u8 = 0;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        assert!(mpv_net_fetch_bytes(
            &opts,
            -1,
            -1,
            1024 * 1024,
            &cancel as *const u8,
            &mut ptr,
            &mut len,
        ));
        assert_eq!(len, payload.len());
        assert_eq!(std::slice::from_raw_parts(ptr, len), &payload[..]);
        mpv_net_free_bytes(ptr, len);
        assert!(proxy_hits.load(Ordering::Relaxed) >= 1);
    }

    // 2. Range fetch
    unsafe {
        let opts = base_opts(&url_sb, &proxy_c, &no_proxy_empty);
        let cancel: u8 = 0;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        assert!(mpv_net_fetch_bytes(
            &opts,
            1024,
            2047,
            4096,
            &cancel as *const u8,
            &mut ptr,
            &mut len,
        ));
        assert_eq!(len, 1024);
        assert_eq!(std::slice::from_raw_parts(ptr, len), &payload[1024..2048]);
        mpv_net_free_bytes(ptr, len);
        assert_eq!(seen_range.lock().unwrap().as_str(), "1024-2047");
    }

    // 3. max_bytes cap enforcement
    unsafe {
        let opts = base_opts(&url_sb, &proxy_c, &no_proxy_empty);
        let cancel: u8 = 0;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        assert!(!mpv_net_fetch_bytes(
            &opts,
            -1,
            -1,
            4096,
            &cancel as *const u8,
            &mut ptr,
            &mut len,
        ));
        assert!(ptr.is_null());
        assert_eq!(len, 0);
    }

    // 4. Cancel flag abort during slow streaming response
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_bg = Arc::clone(&cancel_flag);
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        cancel_bg.store(true, Ordering::SeqCst);
    });
    let t0 = Instant::now();
    unsafe {
        let empty_proxy = CString::new("none").unwrap();
        let opts = base_opts(&url_slow, &empty_proxy, &no_proxy_empty);
        let cancel_ptr = &*cancel_flag as *const AtomicBool as *const u8;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len: usize = 0;
        assert!(!mpv_net_fetch_bytes(
            &opts,
            -1,
            -1,
            1024 * 1024,
            cancel_ptr,
            &mut ptr,
            &mut len,
        ));
        assert!(ptr.is_null());
    }
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "Expected cancel_flag to abort slow fetch well before timeout"
    );
}
