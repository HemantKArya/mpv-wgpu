use std::ffi::{CStr, CString};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mpv_net::client::shared_runtime;
use mpv_net::ffi::*;
use mpv_net::manifest::{parse_dash, parse_hls, ParsedManifest};
use mpv_net::resolver::{resolve_url, ResolvedMedia};
use mpv_net::{AbrMode, AbrStream, FastHttpStream, NetClientConfig};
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

#[test]
fn test_sequential_200_ok_disk_spill_and_in_cache_seek() {
    let payload = Arc::new(make_deterministic_payload(4 * 1024 * 1024));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();

    let data = Arc::clone(&payload);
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
                    let (ct, body): (&str, Vec<u8>) = match path {
                        "/index.m3u8" => (
                            "application/vnd.apple.mpegurl",
                            b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n#EXTINF:4.0,\nseg2.ts\n#EXTINF:4.0,\nseg3.ts\n#EXT-X-ENDLIST\n".to_vec(),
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
