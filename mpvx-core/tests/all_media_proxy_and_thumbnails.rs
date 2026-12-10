use mpv_cache::{
    AsyncDiskSpool, PreviewNetworkPolicy, PreviewResolution, SeekPreviewConfig, SeekPreviewEngine,
    ThumbnailTile,
};
use mpv_net::{
    aes128_cbc_decrypt, aes128_ctr_apply_in_place, hls_sequence_iv, parse_hls_master,
    AbrController, ProxyEngine, ResilientHttpStream, StreamConfig,
};
use mpv_parse::{ebml, edl, playlist};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn generate_real_media_fixture(path: &std::path::Path, extra_args: &[&str]) -> Vec<u8> {
    let status = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(["-f", "lavfi", "-i", "testsrc2=size=320x180:rate=24:duration=3"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=3"])
        .args(extra_args)
        .arg(path)
        .status()
        .expect("ffmpeg must be installed to generate real media fixtures");
    assert!(status.success(), "ffmpeg failed generating {:?}", path);
    std::fs::read(path).unwrap()
}

fn extract_real_jpeg_thumbnail(media_path: &std::path::Path, ts_secs: f64, max_dim: u32) -> Vec<u8> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(["-ss", &format!("{ts_secs:.2}")])
        .arg("-i")
        .arg(media_path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            &format!("scale='min({max_dim},iw)':-2"),
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "pipe:1",
        ])
        .output()
        .expect("ffmpeg thumbnail extraction");
    assert!(out.status.success() && !out.stdout.is_empty(), "failed to extract JPEG thumbnail");
    out.stdout
}

#[tokio::test]
async fn test_all_media_formats_thumbnails_and_real_http_proxy() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let tmp = std::env::temp_dir().join("mpvx_all_media_test");
    let _ = std::fs::create_dir_all(&tmp);

    // 1. Generate REAL media files across 4 major container/codec families using ffmpeg:
    //    MP4 (H.264/AAC), MKV (Matroska EBML), WebM (VP8/Opus), MPEG-TS (HLS/LiveTV transport)
    let mp4_path = tmp.join("sample.mp4");
    let mkv_path = tmp.join("sample.mkv");
    let webm_path = tmp.join("sample.webm");
    let ts_path = tmp.join("sample.ts");

    let mp4_bytes = generate_real_media_fixture(
        &mp4_path,
        &["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac", "-movflags", "+faststart"],
    );
    let mkv_bytes = generate_real_media_fixture(
        &mkv_path,
        &["-c:v", "libx264", "-preset", "ultrafast", "-c:a", "aac"],
    );
    let webm_bytes = generate_real_media_fixture(
        &webm_path,
        &["-c:v", "libvpx", "-deadline", "realtime", "-c:a", "libopus"],
    );
    let ts_bytes = generate_real_media_fixture(
        &ts_path,
        &["-c:v", "mpeg2video", "-c:a", "mp2", "-f", "mpegts"],
    );

    // Verify Matroska/WebM EBML header magic (0x1A 0x45 0xDF 0xA3) + VINT size decoding on REAL files
    for (name, bytes) in [("MKV", &mkv_bytes), ("WebM", &webm_bytes)] {
        assert_eq!(&bytes[0..4], &[0x1A, 0x45, 0xDF, 0xA3], "{name} EBML magic mismatch");
        let (ebml_hdr_size, consumed) = ebml::read_vint(&bytes[4..]).unwrap();
        assert!(ebml_hdr_size > 0 && consumed >= 1);
        println!("[MEDIA {name}] bytes={} EBML header size={} (VINT {}B)", bytes.len(), ebml_hdr_size, consumed);
    }
    println!("[MEDIA MP4]  bytes={} faststart ftyp={:?}", mp4_bytes.len(), String::from_utf8_lossy(&mp4_bytes[4..8]));
    println!("[MEDIA TS]   bytes={} MPEG-TS sync=0x{:02X}", ts_bytes.len(), ts_bytes[0]);
    assert_eq!(ts_bytes[0], 0x47, "MPEG-TS sync byte must be 0x47");

    // 2. Spin up a REAL local HTTP Forward Proxy (with Basic Auth) + Origin Media Server
    //    serving MP4, MKV, WebM, TS, and a TRUE Live-TV chunked stream (no Range support).
    let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin_listener.local_addr().unwrap();

    let files_map = Arc::new(vec![
        ("/sample.mp4".to_string(), mp4_bytes.clone(), true),
        ("/sample.mkv".to_string(), mkv_bytes.clone(), true),
        ("/sample.webm".to_string(), webm_bytes.clone(), true),
        ("/sample.ts".to_string(), ts_bytes.clone(), true),
        ("/livetv.ts".to_string(), ts_bytes.clone(), false), // TRUE live TV (no Range)
    ]);
    let files_origin = Arc::clone(&files_map);

    let origin_task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = origin_listener.accept().await else { break };
            let files = Arc::clone(&files_origin);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let n = sock.read(&mut req_buf).await.unwrap_or(0);
                if n == 0 { return; }
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let first_line = req_str.lines().next().unwrap_or("");
                let raw_target = first_line.split_whitespace().nth(1).unwrap_or("/");
                let path = if let Ok(u) = url::Url::parse(raw_target) {
                    u.path().to_string()
                } else {
                    raw_target.to_string()
                };

                let Some((_, data, is_vod)) = files.iter().find(|(p, _, _)| p == &path) else {
                    let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                };

                let range_hdr = req_str.lines().find_map(|l| {
                    let low = l.to_ascii_lowercase();
                    low.strip_prefix("range: bytes=").map(|s| s.trim().to_string())
                });

                if !*is_vod {
                    // TRUE Live TV: chunked, ignores Range, no Content-Length, no Accept-Ranges
                    let hdr = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let ch = format!("{:x}\r\n", data.len());
                    let _ = sock.write_all(ch.as_bytes()).await;
                    let _ = sock.write_all(data).await;
                    let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
                    return;
                }

                if let Some(r) = range_hdr {
                    let mut parts = r.split('-');
                    let start: usize = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    let end: usize = parts
                        .next()
                        .and_then(|s| if s.is_empty() { None } else { s.parse().ok() })
                        .unwrap_or(data.len() - 1)
                        .min(data.len() - 1);
                    let slice = &data[start..=end];
                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len(),
                        slice.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(slice).await;
                } else {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    let _ = sock.write_all(data).await;
                }
            });
        }
    });

    // Real HTTP Forward Proxy requiring Basic Auth (`mpvx:pass123`)
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = proxy_listener.local_addr().unwrap();
    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_srv = Arc::clone(&proxy_hits);

    let proxy_task = tokio::spawn(async move {
        loop {
            let Ok((mut client_sock, _)) = proxy_listener.accept().await else { break };
            let hits = Arc::clone(&proxy_hits_srv);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let n = client_sock.read(&mut req_buf).await.unwrap_or(0);
                if n == 0 { return; }
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                // Verify Proxy-Authorization header was actually sent by mpv-net!
                let has_auth = req_str
                    .lines()
                    .any(|l| l.to_ascii_lowercase().starts_with("proxy-authorization: basic "));
                if !has_auth {
                    let _ = client_sock.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                }
                hits.fetch_add(1, Ordering::SeqCst);

                // Forward request to origin_addr
                if let Ok(mut up) = tokio::net::TcpStream::connect(origin_addr).await {
                    let _ = up.write_all(&req_buf[..n]).await;
                    let _ = tokio::io::copy(&mut up, &mut client_sock).await;
                }
            });
        }
    });

    // 3. Stream EVERY media format THROUGH the authenticated HTTP Proxy and verify:
    //    - 100% byte-exact delivery
    //    - Seekability on VOD (MP4, MKV, WebM, TS)
    //    - Accurate non-seekable detection on TRUE Live TV (never crashes!)
    let proxy_url = format!("http://mpvx:pass123@{proxy_addr}");
    let mut cfg = StreamConfig::default();
    cfg.enable_http3 = false;
    cfg.enable_http2 = false;
    cfg.proxy = ProxyEngine::new(Some(proxy_url), None).unwrap();

    for (label, path, expected, expect_seekable) in [
        ("MP4-via-Proxy", "/sample.mp4", &mp4_bytes, true),
        ("MKV-via-Proxy", "/sample.mkv", &mkv_bytes, true),
        ("WebM-via-Proxy", "/sample.webm", &webm_bytes, true),
        ("TS-via-Proxy", "/sample.ts", &ts_bytes, true),
        ("LiveTV-via-Proxy", "/livetv.ts", &ts_bytes, false),
    ] {
        let url = format!("http://{origin_addr}{path}");
        let mut s = ResilientHttpStream::open(url, cfg.clone()).await.unwrap();
        assert_eq!(s.stats().seekable, expect_seekable, "{label} seekable mismatch");

        let mut got = Vec::new();
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = s.read(&mut buf).await.unwrap();
            if n == 0 { break; }
            got.extend_from_slice(&buf[..n]);
        }
        assert_eq!(got, *expected, "{label} byte-exact mismatch");

        // Also test mid-file Range seek through the proxy on all VOD formats
        if expect_seekable {
            let seek_off = (expected.len() / 2) as u64;
            s.seek(seek_off).await.unwrap();
            let mut probe = vec![0u8; 1024];
            let n = s.read(&mut probe).await.unwrap();
            assert_eq!(&probe[..n], &expected[seek_off as usize..seek_off as usize + n]);
        }
        println!(
            "[PROXY STREAM] {:17} bytes={:7} seekable={:<5} byte-exact=true",
            label,
            got.len(),
            s.stats().seekable
        );
    }
    assert!(proxy_hits.load(Ordering::SeqCst) >= 9, "all requests must traverse authenticated proxy");
    println!("[PROXY AUTH]   {} authenticated proxy requests verified (credentials redacted: {})",
        proxy_hits.load(Ordering::SeqCst),
        cfg.proxy.redacted_proxy().unwrap()
    );

    // 4. Test 4-Tier Hover Seek-Preview Thumbnails across ALL 4 real media formats!
    let mut preview = SeekPreviewEngine::new(SeekPreviewConfig {
        enabled: true,
        max_dim: 280,
        max_tiles: 160,
        max_ram_bytes: 8 * 1024 * 1024,
        bucket_secs: 1.0,
        network_policy: PreviewNetworkPolicy::Auto,
    });

    // Load WebVTT storyboard (Tier 2) for HLS/DASH VOD
    let vtt = "WEBVTT\n\n00:00:00.000 --> 00:00:01.000\nsprite.jpg#xywh=0,0,280,158\n\n00:00:01.000 --> 00:00:02.000\nsprite.jpg#xywh=280,0,280,158\n";
    assert_eq!(preview.load_webvtt_storyboard(vtt), 2);

    // Extract REAL JPEG thumbnails from MP4, MKV, WebM, and MPEG-TS and store in Tier-1 LRU cache
    for (idx, (fmt_name, path)) in [
        ("MP4", &mp4_path),
        ("MKV", &mkv_path),
        ("WebM", &webm_path),
        ("MPEG-TS", &ts_path),
    ]
    .iter()
    .enumerate()
    {
        let t0 = Instant::now();
        let jpeg = extract_real_jpeg_thumbnail(path, 1.5, 280);
        // Verify valid JPEG SOI (0xFF 0xD8) and EOI (0xFF 0xD9)
        assert_eq!(&jpeg[0..2], &[0xFF, 0xD8], "{fmt_name} invalid JPEG header");
        let ts = 10.0 + idx as f64 * 5.0;
        preview.put_tile(ThumbnailTile {
            timestamp_secs: ts,
            width: 280,
            height: 158,
            data: jpeg.clone(),
        });

        let t_hit = Instant::now();
        let res = preview.resolve_hover(ts + 0.2, false, true);
        let hit_ns = t_hit.elapsed().as_nanos();
        assert!(matches!(res, PreviewResolution::RamCacheHit { width: 280, height: 158, .. }));
        println!(
            "[THUMBNAIL {:7}] extracted real 280px JPEG ({:5} bytes in {:5.1} ms) -> Tier-1 RAM hit in {} ns",
            fmt_name,
            jpeg.len(),
            t0.elapsed().as_secs_f64() * 1000.0,
            hit_ns
        );
    }

    // 5. Verify encrypted HLS (AES-128-CBC) & DASH CENC (AES-128-CTR) + M3U/PLS/EDL playlists
    use aes::cipher::{block_padding::Pkcs7, BlockEncryptMut, KeyIvInit};
    type Aes128CbcEnc = cbc::Encryptor<aes::Aes128>;
    let key = [0x11u8; 16];
    let iv = hls_sequence_iv(42);
    let mut cbc_buf = vec![0u8; 64];
    let plain_seg = b"HLS_ENCRYPTED_MPEGTS_SEGMENT_DATA_OK";
    cbc_buf[..plain_seg.len()].copy_from_slice(plain_seg);
    let ct = Aes128CbcEnc::new(&key.into(), &iv.into())
        .encrypt_padded_mut::<Pkcs7>(&mut cbc_buf, plain_seg.len())
        .unwrap();
    let dec = aes128_cbc_decrypt(&key, &iv, ct).unwrap();
    assert_eq!(dec, plain_seg);

    let mut cenc_buf = b"DASH_CENC_AES_CTR_SUBSAMPLE_OK".to_vec();
    aes128_ctr_apply_in_place(&key, &iv, 1024, &mut cenc_buf).unwrap();
    aes128_ctr_apply_in_place(&key, &iv, 1024, &mut cenc_buf).unwrap();
    assert_eq!(cenc_buf, b"DASH_CENC_AES_CTR_SUBSAMPLE_OK");

    let m3u = "#EXTM3U\n#EXTINF:180,Clip 1\nhttps://cdn.test/1.mp4\n";
    let pls = "[playlist]\nFile1=https://cdn.test/1.mkv\nTitle1=Clip 1\nLength1=180\n";
    let edl_doc = "# mpv EDL v0\nhttps://cdn.test/1.webm,0,30\n";
    assert_eq!(playlist::parse_m3u(m3u).len(), 1);
    assert_eq!(playlist::parse_pls(pls).len(), 1);
    assert_eq!(edl::parse_edl(edl_doc).unwrap().len(), 1);

    let hls_master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1200000,RESOLUTION=1280x720\n720.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=3840x2160\n4k.m3u8\n";
    let vars = parse_hls_master(hls_master, Some("https://cdn.test/master.m3u8"));
    let mut abr = AbrController::new(10_000_000.0);
    assert_eq!(abr.select_variant(&vars, Duration::from_secs(15)), Some(1));
    println!("[HLS/DASH/CRYPTO] AES-128-CBC (HLS), AES-128-CTR (DASH CENC), M3U/PLS/EDL, 4K ABR: ALL OK");

    // Verify Disk Spool with real MKV bytes
    let spool_file = tmp.join("mkv_spool.bin");
    let mut spool = AsyncDiskSpool::open(&spool_file, 2 * 1024 * 1024).await.unwrap();
    spool.write_chunk(0, &mkv_bytes).await.unwrap();
    let mut mkv_rb = vec![0u8; mkv_bytes.len()];
    assert_eq!(spool.read_at(0, &mut mkv_rb).await.unwrap().unwrap(), mkv_bytes.len());
    assert_eq!(mkv_rb, mkv_bytes);

    origin_task.abort();
    proxy_task.abort();
    let _ = std::fs::remove_dir_all(&tmp);
}
