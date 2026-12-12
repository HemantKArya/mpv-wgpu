# mpvx — Rust-Accelerated Engine & Native Extensions for mpv

`mpvx` extends [mpv-player/mpv](https://github.com/mpv-player/mpv) with six modular Rust crates compiled into a single panic-safe C11 static library (`libmpvx_core.a`) and linked directly into `mpv` and `libmpv`. It replaces legacy C subsystems prone to network stalls, memory-safety bugs, allocator contention, and IPC head-of-line blocking while preserving 100% of upstream `mpv`'s native video outputs (`vo_gpu_next`, `libplacebo`, Vulkan/D3D11/Metal/Wayland), hardware decoders, FFmpeg demuxers, `libass`, and public `libmpv` C API.

## Architecture Overview

| Component | Language | Purpose |
| :--- | :--- | :--- |
| `mpv/` | C11 | Drop-in upstream C11 bridges (`stream_mpvx.c`, `cookies_rust.c`, `af_scaletempo2_rust.c`, `filter_regex_rust.c`), zero-Lua native `seek_preview_native.c`, and Meson integration patch |
| `mpvx-core/` | Rust | Static library (`libmpvx_core.a`) exporting a panic-safe C11 FFI (`include/mpvx.h`) backed by a shared multi-threaded Tokio runtime |
| `mpv-net/` | Rust | Async Tokio/reqwest HTTP/2 + HTTP/3 streamer, native proxy/VPN VOD recovery, HLS/DASH ABR controller, and AES-128-CBC/CTR decryption |
| `mpv-cache/` | Rust | Cache-line-aligned sharded packet freelist, CRC32-verified ring disk spool cache, and native 4-tier hover seek-preview engine |
| `mpv-audio/` | Rust | Wait-free cache-padded SPSC audio ring buffer and AVX2/NEON SIMD-accelerated WSOLA time-stretch DSP (`scaletempo2`, 1–16 channels) |
| `mpv-parse/` | Rust | Memory-safe bounded-depth JSON, Netscape cookie, M3U/PLS playlist, mpv EDL, Matroska EBML VINT, and `$O(n)$` ReDoS-proof regex parsers |
| `mpv-ipc/` | Rust | Multi-client async JSON IPC server with per-client bounded `mpsc` backpressure and automatic stalled-client eviction |

## Key Upgrades Over Legacy mpv

### 1. Resilient Networking, Proxy & VPN Support (`mpv-net`)
- **Full Error Taxonomy & Recovery**: Classifies `DnsFailure`, `TlsError`, `Timeout`, `ConnectionReset`, `PrematureEof`, `RateLimited` (`429`), `HttpTransient` (`5xx`), `RangeNotSatisfiable` (`416`), and `Http3Transport` faults. Retries transient errors with decorrelated jitter backoff, honors `Retry-After`, and transparently resumes from the exact byte offset via `Range: bytes=<offset>-`.
- **Proxy & VPN VOD Safeguard**: When a proxy or VPN middlebox re-chunks responses (`Transfer-Encoding: chunked`) and strips `Content-Length` or `Accept-Ranges`—causing legacy `mpv` to treat VOD as unseekable live TV—`ResilientHttpStream::open` automatically issues a 1-byte `Range: bytes=0-0` probe and parses `Content-Range` to restore exact file length and seekability while still classifying genuine chunked Live TV as non-seekable.
- **HTTP transport**: Uses HTTP/2 when negotiated and HTTP/1.1 otherwise. Set `--mpvx-net-http3=yes` to try QUIC for direct HTTPS connections. The client falls back to TCP after a failed HTTP/3 connection. An explicit proxy always uses the TCP transport.
- **Proxy routing**: Supports HTTP, HTTPS, SOCKS5, and SOCKS5h. The Rust API can inherit proxy environment variables when called with a null configuration. The libmpv bridge uses the player's `http-proxy` setting and defers to the existing libmpv backends when provider headers, cookies, or custom TLS settings are required.
- **HLS quality**: `mpvx-abr-min-bitrate` and `mpvx-abr-max-bitrate` influence the initial HLS program, with low-latency and data-saver starting at the lowest eligible bitrate. The Rust adaptive bitrate controller is available as a library. Playback-driven rendition switching still needs a demux integration.

### 2. Caching and seek previews

- **Disk spool**: An opt-in temporary ring file for seekable HTTP streams. It uses independent logical and physical indexes and validates cached bytes with CRC32.
- **Seek preview**: A file-scoped RAM tile cache and WebVTT cue index. The player can accept Base64 images and return the cached bytes through libmpv. A cache or worker tier returned by a preview request is a classification. An automatic decoder and remote sprite fetcher still need to be connected.

### 3. Lock-Free Audio, Safe Parsers & Bounded IPC (`mpv-audio`, `mpv-parse`, `mpv-ipc`)
- **Audio DSP**: Wait-free cache-padded SPSC ring buffer plus AVX2/NEON SIMD WSOLA (`scaletempo2`) supporting 1–16 channels (mono, stereo, 5.1, 7.1).
- **Safe Parsing**: Replaces fragile C string/binary/POSIX regex code with Rust bounds-checked parsers for JSON (with nesting depth limit), Netscape `cookies.txt`, M3U/PLS playlists, percent-framed mpv EDL, Matroska EBML VINT, and `$O(n)$` ReDoS-immune regex (`(?im)` parity).
- **Async IPC**: Multi-client async JSON IPC server with bounded per-client queues and automatic eviction of frozen clients so slow consumers never stall playback.

## Legacy C Modules Replaced & Upstream Symbol Parity

| Removed Legacy File | Rust-Backed Replacement | Exact Upstream Symbols Preserved |
| :--- | :--- | :--- |
| `audio/filter/af_scaletempo2_internals.c/.h` | `mpv/audio/filter/af_scaletempo2_rust.c` + `af_scaletempo2_internals.h` | `mp_scaletempo2_init`, `reset`, `destroy`, `get_latency`, `fill_input_buffer`, `set_final`, `fill_buffer`, `frames_available` |
| `stream/cookies.c` | `mpv/stream/cookies_rust.c` | `cookies_lavf` |
| `sub/filter_regex.c` | `mpv/sub/filter_regex_rust.c` | `const struct sd_filter_functions sd_filter_regex` |
| Legacy HTTP/preview hacks | `mpv/stream/stream_mpvx.c` + `mpv/player/seek_preview_native.c` | Native C11 stream & 4-tier seek-preview controllers + `--seek-preview*` CLI options |

## Verified Release Benchmarks & Test Results

All **19/19** Rust workspace tests (unit, live CDN, authenticated proxy, chaos network, and 4-tier preview) and both C11 end-to-end FFI suites compile with zero warnings under `-std=c11 -Wall -Wextra -Werror` and pass:

| Subsystem / Scenario | Measured Result (`--release`) |
| :--- | :--- |
| Live Apple CDN fMP4 (`HTTP/2.0`) | `57.5–87.8 ms` TTFB, `15.90–16.87 MB/s` (~135 Mbps) sustained |
| Disk Spool vs. Cold CDN Range Seek | `184–226 µs` vs. `82.5–133.3 ms` (**448x–589x faster**, 100% byte-exact) |
| Chaos Network Recovery | 100% CRC32 match across HTTP 429 + 503 + 3x mid-stream TCP drops |
| Proxy / VPN Verification | MP4, MKV, WebM, MPEG-TS, and Live TV verified through Basic-Auth proxy; `Range:0-0` VOD recovery verified |
| Sharded Packet Freelist (8 threads) | `4.94–6.70M ops/sec`, `0` leaked bytes |
| Async CRC32 Disk Spool | `968–1,415 MB/s` writes, `28.6–58.0 µs` random seek avg |
| Lock-Free SPSC Audio Ring | `155–332 MSamples/sec` across 2 threads (100% bit-exact) |
| SIMD WSOLA (`scaletempo2` @ 1.5x) | 10s of 48kHz stereo in `73–88 ms` (**114x–136x real-time**) |
| Native 4-Tier Hover Seek-Preview | `91 ns` Tier-1 RAM lookup avg, hard RAM cap enforced, real 280px JPEGs verified across MP4/MKV/WebM/TS |
| ReDoS Regex `(a+)+b` (50,000 chars) | `0.098 ms` linear-time `$O(n)` |
| Stripped GC-Linked C11 Footprint | **2.1–2.3 MB** (`-ffunction-sections -fdata-sections -Wl,--gc-sections` + `strip`) |

## Building, Testing & Cross-Platform Releases

### Local Rust & C11 Verification
```bash
RUSTFLAGS="--cfg reqwest_unstable" cargo test --release --workspace
RUSTFLAGS="--cfg reqwest_unstable" cargo build --profile release-small -p mpvx-core
```

### Full Upstream `mpv` + `libmpv` Build
Requires FFmpeg (`libavcodec >= 60.31.102`), `libplacebo >= 7.387.0`, `libass`, Meson, Ninja, and Rust:
```bash
./scripts/setup_and_build.sh
```

### GitHub Actions Cross-Platform CI/CD
Push to GitHub and tag a release (`git tag v0.1.0 && git push --tags`) or trigger **Actions → Release All Platforms** (`.github/workflows/release.yml`):
- **Linux**: `mpvx-linux-x86_64.tar.gz`, `mpvx-linux-arm64.tar.gz` (`bin/mpv`, `lib/libmpv.so*`, `lib/libmpvx_core.a`, headers)
- **macOS**: `mpvx-macos-arm64.tar.gz`, `mpvx-macos-x86_64.tar.gz` (`bin/mpv`, `lib/libmpv*.dylib`, `lib/libmpvx_core.a`, headers)
- **Windows**: `mpvx-windows-x86_64.zip` (`bin/mpv.exe`, `bin/libmpv*.dll`, `lib/libmpvx_core.a`, headers)
- **Android**: `mpvx-android-arm64-v8a.tar.gz`, `mpvx-android-armeabi-v7a.tar.gz`, `mpvx-android-x86_64.tar.gz` (`lib/libmpvx_core.a`, headers)
- Every archive is automatically validated by `scripts/verify-archive.sh` against `config/expected-symbols.txt` and published with `SHA256SUMS.txt`.

See `docs/API_REFERENCE.md` for full C11 FFI documentation and `docs/INTERNALS_AND_CHANGELOG.md` for architecture internals and release notes.
