# mpvx Internals & Changelog

## Internal Design Highlights

### Memory Ordering & False-Sharing Elimination
- **`SpscAudioRing` (`mpv-audio/src/ring.rs`)**: `head` and `tail` `AtomicUsize` cursors are isolated on separate `#[repr(align(64))]` cache lines using `Acquire`/`Release` ordering, sustaining `155–332 MSamples/sec` across producer/consumer threads without mutexes.
- **`ShardedPacketFreelist` (`mpv-cache/src/freelist.rs`)**: Shards 11 power-of-two size classes across thread-hashed `#[repr(align(64))]` bins, sustaining `4.94–6.70M ops/sec` under 8-thread contention with atomic in-use/cached byte tracking.

### Network & Proxy/VPN State Machine (`mpv-net`)
1. **System CA & Proxy Resolution**: Uses `rustls-tls-native-roots` + `rustls-tls-webpki-roots` and `ProxyEngine::from_env()` with domain suffix and IPv4/IPv6 CIDR `NO_PROXY` matching.
2. **VOD vs. Live TV Classification**: On open, if `Content-Length` or `Accept-Ranges: bytes` is absent (common behind chunking proxies/VPN middleboxes), fires a 1-byte `Range: bytes=0-0` probe. A `206 Partial Content` with `Content-Range: bytes 0-0/<total>` restores VOD length and seekability; a `200 OK` confirms genuine non-seekable Live TV.
3. **Fault Recovery**: Mid-stream TCP drops, timeouts, and `429`/`5xx` responses flush stale pooled sockets (`rebuild_fresh_client`), downgrade HTTP/3 to HTTP/2/1.1 if QUIC fails, apply decorrelated jitter backoff (`Retry-After` aware), and resume at the exact committed byte offset.

### Native 4-Tier Seek-Preview State Machine (`mpv-cache/src/preview.rs`)
- Quantizes hover timestamps into configurable buckets (`default 1.0s`).
- Enforces dual LRU caps (`max_tiles` AND `max_ram_bytes`) so rapid scrubbing never balloons memory.
- Coalesces superseded Tier-4 worker requests (`latest-hover-wins`) and strictly honors `--seek-preview-network=cached` / `no`.

### Binary Size Control
- `[profile.release-small]` enables `opt-level = "z"`, full `lto = true`, `codegen-units = 1`, and `strip = "symbols"`.
- Linking with `-ffunction-sections -fdata-sections -Wl,--gc-sections` and stripping trims the linked C11+Rust executable footprint to **2.1–2.3 MB**.

## Changelog (`v0.1.0`)
- **Added**: Six-crate Rust workspace (`mpvx-core`, `mpv-net`, `mpv-cache`, `mpv-audio`, `mpv-parse`, `mpv-ipc`) with unified C11 FFI (`include/mpvx.h`).
- **Added**: Native zero-Lua 4-tier hover seek-preview engine (`mpv-cache/src/preview.rs` + `mpv/player/seek_preview_native.c`) and CLI options `--seek-preview`, `--seek-preview-size`, `--seek-preview-cache`, `--seek-preview-network`.
- **Added**: Native proxy/VPN VOD `Range:0-0` recovery, IPv4/IPv6 CIDR `NO_PROXY`, `socks5h://` remote DNS, and `rustls-tls-native-roots`.
- **Added**: 100% drop-in upstream C11 symbol shims (`mp_scaletempo2_*`, `cookies_lavf`, `sd_filter_regex`, `mp_init_ipc`/`mp_uninit_ipc`/`mp_ipc_start_anon_client`).
- **Added**: 6 cross-platform GitHub Actions workflows (Linux x86_64/arm64, macOS arm64/x86_64, Windows x86_64, Android arm64-v8a/armeabi-v7a/x86_64) + `scripts/verify-archive.sh`.
- **Removed**: Legacy C files `audio/filter/af_scaletempo2_internals.c`, `input/ipc-unix.c`, `sub/filter_regex.c`, `stream/cookies.c`, and prototype `seek_preview.lua`.
- **Fixed**: Multi-channel (`1–16` ch) WSOLA stride handling in `MpvxWsola`, ELF/Mach-O symbol matching in `scripts/verify-archive.sh`, and `Accept-Encoding: identity` Range-offset safety.
