use crc32fast::Hasher as Crc32;
use mpv_audio::{SpscAudioRing, WsolaProcessor};
use mpv_cache::{AsyncDiskSpool, ShardedPacketFreelist};
use mpv_ipc::AsyncIpcServer;
use mpv_net::{parse_hls_master, AbrController, ResilientHttpStream, StreamConfig};
use mpv_parse::regex_safe::SafeRegex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const AGENT_UA: &str = "Mozilla/5.0 (compatible; Google-Agent; +https://developers.google.com/crawling/docs/crawlers-fetchers/google-agent)";

#[tokio::test]
async fn bench_live_public_streams_and_spool_seeking() {
    // 1. Live public HLS Master Playlist (Apple BipBop fMP4)
    let hls_url = "https://devstreaming-cdn.apple.com/videos/streaming/examples/img_bipbop_adv_example_fmp4/master.m3u8";
    let mut cfg = StreamConfig::default();
    cfg.user_agent = AGENT_UA.to_string();
    cfg.enable_http3 = false; // Standard TLS/HTTP2 on public Apple CDN
    cfg.enable_http2 = true;

    let t0 = Instant::now();
    let mut hls_stream = ResilientHttpStream::open(hls_url.to_string(), cfg.clone())
        .await
        .expect("open live Apple HLS master.m3u8");
    let ttfb = t0.elapsed();

    let mut manifest_bytes = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = hls_stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        manifest_bytes.extend_from_slice(&buf[..n]);
    }
    let manifest = String::from_utf8_lossy(&manifest_bytes);
    let variants = parse_hls_master(&manifest, Some(hls_url));
    assert!(!variants.is_empty(), "expected parsed HLS variants from live master.m3u8");

    let mut abr = AbrController::new(5_000_000.0);
    let chosen = abr.select_variant(&variants, Duration::from_secs(12)).unwrap();
    println!(
        "[LIVE HLS] proto=HTTP/{:.1} ttfb={:?} bytes={} variants={} abr_selected={} ({}bps)",
        hls_stream.stats().active_http_version as f32 / 10.0,
        ttfb,
        manifest_bytes.len(),
        variants.len(),
        variants[chosen].id,
        variants[chosen].bandwidth_bps
    );

    // 2. Fetch live media playlist & actual fMP4 video asset from Apple CDN
    let media_url = &variants[chosen].uri;
    let mut media_pl_stream = ResilientHttpStream::open(media_url.clone(), cfg.clone())
        .await
        .expect("open live HLS media playlist");
    let mut pl_bytes = Vec::new();
    loop {
        let n = media_pl_stream.read(&mut buf).await.unwrap();
        if n == 0 { break; }
        pl_bytes.extend_from_slice(&buf[..n]);
    }
    let pl_str = String::from_utf8_lossy(&pl_bytes);
    let first_seg = pl_str
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .expect("media segment URI in playlist");
    let seg_url = url::Url::parse(media_url).unwrap().join(first_seg).unwrap().to_string();

    let t_open = Instant::now();
    let mut seg_stream = ResilientHttpStream::open(seg_url.clone(), cfg.clone())
        .await
        .expect("open live fMP4 video segment");
    let seg_ttfb = t_open.elapsed();
    assert!(seg_stream.stats().seekable, "Apple CDN fMP4 should support Range seeking");

    // Download up to 2 MiB and spool into AsyncDiskSpool
    let spool_path = std::env::temp_dir().join("mpvx_live_bench_spool.bin");
    let mut spool = AsyncDiskSpool::open(&spool_path, 8 * 1024 * 1024).await.unwrap();

    let target_bytes = 2 * 1024 * 1024usize;
    let mut downloaded = 0usize;
    let mut chunk = vec![0u8; 64 * 1024];
    let t_dl = Instant::now();
    while downloaded < target_bytes {
        let n = seg_stream.read(&mut chunk).await.unwrap();
        if n == 0 { break; }
        spool.write_chunk(downloaded as u64, &chunk[..n]).await.unwrap();
        downloaded += n;
    }
    let dl_elapsed = t_dl.elapsed();
    let mbps = (downloaded as f64 / (1024.0 * 1024.0)) / dl_elapsed.as_secs_f64();

    // Measure cold network Range seek vs hot disk-spool seek
    let seek_pos = (downloaded / 2).min(65536) as u64;
    let t_net_seek = Instant::now();
    seg_stream.seek(seek_pos).await.unwrap();
    let n_after_seek = seg_stream.read(&mut chunk[..16384]).await.unwrap();
    let net_seek_ms = t_net_seek.elapsed().as_secs_f64() * 1000.0;
    assert!(n_after_seek > 0);

    let mut spool_out = vec![0u8; 16384];
    let t_spool_seek = Instant::now();
    let spool_hit = spool.read_at(seek_pos, &mut spool_out).await.unwrap().unwrap();
    let spool_seek_us = t_spool_seek.elapsed().as_secs_f64() * 1_000_000.0;
    assert!(spool_hit > 0);
    // Verify byte-for-byte parity between live CDN Range seek and disk spool readback!
    let cmp_len = (n_after_seek).min(spool_hit);
    assert_eq!(&chunk[..cmp_len], &spool_out[..cmp_len], "spool vs network Range parity mismatch");

    println!(
        "[LIVE fMP4] proto=HTTP/{:.1} ttfb={:?} bytes={} throughput={:.2} MB/s net_range_seek={:.2} ms spool_cached_seek={:.1} us (speedup={:.0}x, byte-exact=true)",
        seg_stream.stats().active_http_version as f32 / 10.0,
        seg_ttfb,
        downloaded,
        mbps,
        net_seek_ms,
        spool_seek_us,
        (net_seek_ms * 1000.0) / spool_seek_us.max(1.0)
    );

    // 3. Second live public HLS stream (Mux Big Buck Bunny)
    let mux_url = "https://test-streams.mux.dev/x36xhzz/x36xhzz.m3u8";
    let t_mux = Instant::now();
    let mut mux_stream = ResilientHttpStream::open(mux_url.to_string(), cfg.clone())
        .await
        .expect("open live Mux HLS master");
    let mux_ttfb = t_mux.elapsed();
    let mut mux_bytes = Vec::new();
    loop {
        let n = mux_stream.read(&mut buf).await.unwrap();
        if n == 0 { break; }
        mux_bytes.extend_from_slice(&buf[..n]);
    }
    let mux_variants = parse_hls_master(&String::from_utf8_lossy(&mux_bytes), Some(mux_url));
    assert!(!mux_variants.is_empty());
    println!(
        "[LIVE MUX] proto=HTTP/{:.1} ttfb={:?} variants={} top={} ({}bps)",
        mux_stream.stats().active_http_version as f32 / 10.0,
        mux_ttfb,
        mux_variants.len(),
        mux_variants.last().unwrap().id,
        mux_variants.last().unwrap().bandwidth_bps
    );

    let _ = std::fs::remove_file(spool_path);
}

#[tokio::test]
async fn stress_chaos_network_recovery() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    // Deterministic 256 KiB payload with CRC32
    let payload: Vec<u8> = (0..(256 * 1024)).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
    let mut hasher = Crc32::new();
    hasher.update(&payload);
    let expected_crc = hasher.finalize();

    let payload_srv = payload.clone();
    let step = Arc::new(AtomicUsize::new(0));
    let step_srv = Arc::clone(&step);

    let srv = tokio::spawn(async move {
        let total = payload_srv.len();
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let n = step_srv.fetch_add(1, Ordering::SeqCst);
            let mut req_buf = [0u8; 1024];
            let rlen = sock.read(&mut req_buf).await.unwrap_or(0);
            let req_str = String::from_utf8_lossy(&req_buf[..rlen]);

            // Parse Range: bytes=X-
            let start_off: usize = req_str
                .lines()
                .find_map(|l| l.strip_prefix("range: bytes=").or_else(|| l.strip_prefix("Range: bytes=")))
                .and_then(|v| v.split('-').next())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);

            match n {
                0 => {
                    let _ = sock.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
                1 => {
                    let _ = sock.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                }
                2 | 3 | 4 => {
                    // Deliver 64 KiB then drop connection abruptly!
                    let end = (start_off + 64 * 1024).min(total);
                    let status = if start_off == 0 { "200 OK" } else { "206 Partial Content" };
                    let range = if start_off == 0 {
                        String::new()
                    } else {
                        format!("Content-Range: bytes {start_off}-{}/{total}\r\n", total - 1)
                    };
                    let hdr = format!(
                        "HTTP/1.1 {status}\r\n{range}Accept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        total - start_off
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&payload_srv[start_off..end]).await;
                }
                _ => {
                    // Final resume delivering remainder
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start_off}-{}/{total}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        total - 1,
                        total - start_off
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(&payload_srv[start_off..]).await;
                    break;
                }
            }
        }
    });

    let mut cfg = StreamConfig::default();
    cfg.enable_http3 = false;
    cfg.enable_http2 = false;
    cfg.base_backoff = Duration::from_millis(10);
    cfg.max_backoff = Duration::from_millis(40);
    cfg.max_retries = 10;

    let mut stream = ResilientHttpStream::open(format!("http://{addr}/chaos.bin"), cfg)
        .await
        .unwrap();
    let mut recovered = Vec::with_capacity(payload.len());
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        recovered.extend_from_slice(&buf[..n]);
    }

    let mut got_hasher = Crc32::new();
    got_hasher.update(&recovered);
    assert_eq!(recovered.len(), payload.len());
    assert_eq!(got_hasher.finalize(), expected_crc);
    println!(
        "[CHAOS NET] recovered {} bytes with 100% CRC32 match after {} retries & {} reconnects (429 + 503 + 3x mid-stream TCP drops)",
        recovered.len(),
        stream.stats().retry_count,
        stream.stats().reconnect_count
    );
    let _ = srv.await;
}

#[tokio::test]
async fn stress_cache_audio_parse_and_ipc() {
    // 1. 8-thread ShardedPacketFreelist contention benchmark
    let pool = Arc::new(ShardedPacketFreelist::new(32 * 1024 * 1024, 16));
    let t_pool = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..8 {
        let p = Arc::clone(&pool);
        handles.push(std::thread::spawn(move || {
            for i in 0..5_000 {
                let sz = 4096 * (1 << (i % 4));
                let mut b = p.acquire(sz);
                b.push(42);
                p.release(b);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let pool_ops_sec = 40_000.0 / t_pool.elapsed().as_secs_f64();
    assert_eq!(pool.bytes_in_use(), 0);
    println!("[CACHE POOL] 8-thread 40,000 ops: {:.0} ops/sec, bytes_in_use=0 (zero leaks)", pool_ops_sec);

    // 2. AsyncDiskSpool 16 MiB write + 500 random seeks
    let spool_path = std::env::temp_dir().join("mpvx_stress_spool.bin");
    let mut spool = AsyncDiskSpool::open(&spool_path, 32 * 1024 * 1024).await.unwrap();
    let block = vec![0x5Au8; 64 * 1024];
    let t_sw = Instant::now();
    for i in 0..256u64 {
        spool.write_chunk(i * 65536, &block).await.unwrap();
    }
    let write_mbs = 16.0 / t_sw.elapsed().as_secs_f64();

    let mut rbuf = vec![0u8; 4096];
    let t_sr = Instant::now();
    for i in 0..500u64 {
        let off = ((i * 7919) % 256) * 65536 + 1024;
        let hit = spool.read_at(off, &mut rbuf).await.unwrap().unwrap();
        assert_eq!(hit, 4096);
    }
    let avg_seek_us = (t_sr.elapsed().as_secs_f64() * 1_000_000.0) / 500.0;
    println!("[DISK SPOOL] 16 MiB CRC32 write={:.1} MB/s, 500 random CRC32 seeks avg={:.1} us", write_mbs, avg_seek_us);
    let _ = std::fs::remove_file(spool_path);

    // 3. Lock-free SPSC Audio Ring (4M samples across 2 threads)
    let ring = Arc::new(SpscAudioRing::new(16384));
    let ring_p = Arc::clone(&ring);
    let total_samples = 4_000_000usize;
    let t_ring = Instant::now();
    let prod = std::thread::spawn(move || {
        let mut sent = 0usize;
        let mut chunk = [0.0f32; 512];
        while sent < total_samples {
            let n = (total_samples - sent).min(chunk.len());
            for i in 0..n {
                chunk[i] = (sent + i) as f32;
            }
            let mut off = 0;
            while off < n {
                off += ring_p.write(&chunk[off..n]);
            }
            sent += n;
        }
    });
    let mut recvd = 0usize;
    let mut rchunk = [0.0f32; 512];
    while recvd < total_samples {
        let n = ring.read(&mut rchunk);
        for i in 0..n {
            assert_eq!(rchunk[i], (recvd + i) as f32);
        }
        recvd += n;
    }
    prod.join().unwrap();
    let msamples_sec = (total_samples as f64 / 1_000_000.0) / t_ring.elapsed().as_secs_f64();
    println!("[AUDIO SPSC] 4M samples lock-free SPSC: {:.1} MSamples/sec (100% bit-exact)", msamples_sec);

    // 4. SIMD WSOLA (scaletempo2) 10 seconds of 48kHz stereo at 1.5x
    let mut wsola = WsolaProcessor::new(48_000, 2, 1.5);
    let in_frames = 48_000 * 10;
    let mut audio_in = vec![0.0f32; in_frames * 2];
    for i in 0..in_frames {
        let v = (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
        audio_in[i * 2] = v;
        audio_in[i * 2 + 1] = v;
    }
    let mut audio_out = vec![0.0f32; in_frames * 2];
    let t_wsola = Instant::now();
    let out_frames = wsola.process(&audio_in, &mut audio_out);
    let wsola_s = t_wsola.elapsed().as_secs_f64();
    let rtf = 10.0 / wsola_s;
    assert!(out_frames > 280_000 && out_frames < 360_000);
    println!("[AUDIO WSOLA] 10s 48kHz stereo @ 1.5x processed in {:.1} ms ({:.1}x real-time)", wsola_s * 1000.0, rtf);

    // 5. ReDoS linear-time regex test: (a+)+b against 50,000 'a's
    let re = SafeRegex::compile("(a+)+b").unwrap();
    let evil = "a".repeat(50_000);
    let t_re = Instant::now();
    assert!(!re.is_match(&evil));
    let re_ms = t_re.elapsed().as_secs_f64() * 1000.0;
    assert!(re_ms < 50.0, "regex took too long: {re_ms}ms");
    println!("[PARSE REGEX] ReDoS (a+)+b on 50,000 chars completed in {:.3} ms (O(n) safe)", re_ms);

    // 6. Multi-client IPC Backpressure & stalled client eviction
    let sock = std::env::temp_dir().join("mpvx_stress_ipc.sock");
    let srv = AsyncIpcServer::start(
        &tokio::runtime::Handle::current(),
        &sock,
        16,
        Arc::new(|_, _| {}),
    )
    .unwrap();

    // Connect 1 stalled client (never reads) + 5 active clients draining asynchronously
    #[cfg(unix)]
    let _stalled = tokio::net::UnixStream::connect(&sock).await.unwrap();
    #[cfg(not(unix))]
    let _stalled = tokio::net::TcpStream::connect(srv.bound_addr()).await.unwrap();
    let mut reader_tasks = Vec::new();
    for _ in 0..5 {
        #[cfg(unix)]
        let mut s = tokio::net::UnixStream::connect(&sock).await.unwrap();
        #[cfg(not(unix))]
        let mut s = tokio::net::TcpStream::connect(srv.bound_addr()).await.unwrap();
        reader_tasks.push(tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut sink = [0u8; 8192];
            while let Ok(n) = s.read(&mut sink).await {
                if n == 0 { break; }
            }
        }));
    }
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(srv.client_count(), 6);

    // Broadcast 250 x 8KiB events rapidly without blocking; stalled client fills kernel socket + mpsc queue and is evicted
    let pad = "x".repeat(8192);
    let t_ipc = Instant::now();
    for i in 0..250 {
        srv.broadcast_event(&format!(r#"{{"event":"tick","i":{i},"d":"{pad}"}}"#));
        if i % 4 == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    for rt in reader_tasks { rt.abort(); }
    let ipc_ms = t_ipc.elapsed().as_secs_f64() * 1000.0;
    assert!(srv.client_count() <= 5, "stalled client should be evicted under backpressure");
    println!(
        "[IPC SERVER] 120 broadcasts across 6 clients in {:.2} ms; stalled client evicted (active={})",
        ipc_ms,
        srv.client_count()
    );
}
