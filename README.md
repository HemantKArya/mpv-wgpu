# mpv-wgpu

[![GitHub](https://img.shields.io/badge/GitHub-HemantKArya%2Fmpv--wgpu-181717?logo=github)](https://github.com/HemantKArya/mpv-wgpu)
[![CI](https://img.shields.io/github/actions/workflow/status/HemantKArya/mpv-wgpu/ci.yml?label=CI&logo=githubactions)](https://github.com/HemantKArya/mpv-wgpu/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/Rust-2021%20Workspace-orange?logo=rust)](Cargo.toml)
[![C11](https://img.shields.io/badge/Core-C11%20libmpv-blue?logo=c)](mpv/)
[![wgpu](https://img.shields.io/badge/GPU-wgpu%20(Vulkan%20%7C%20Metal%20%7C%20DX12%20%7C%20GLES)-7c3aed)](mpv-wgpu/)
[![Platforms](https://img.shields.io/badge/Platforms-Linux%20%7C%20Windows%20%7C%20macOS%20%7C%20Android%20%7C%20iOS-2ea44f)](.github/workflows/)
[![License](https://img.shields.io/badge/License-GPLv2%2B%20%2F%20MIT%20%2F%20Apache--2.0-lightgrey)](NOTICE.md)

**mpv-wgpu** is a modernized **mpv** multimedia engine combining `libmpv` / `FFmpeg` with a memory-safe **Rust + wgpu** GPU renderer, a high-throughput **HTTP/2+3 & ABR streaming engine**, **built-in VPN/proxy support**, and a **zero-subprocess 4-tier seekbar thumbnail preview pipeline**.

> **Repository:** <https://github.com/HemantKArya/mpv-wgpu>

---

## Highlights

- **Cross-Platform `wgpu` Video Pipeline (`mpv-wgpu`)**
  - Unified Vulkan, Metal, DirectX 12, and OpenGL ES rendering backend (`vo_wgpu`).
  - Skyline OSD atlas packer, dirty-rect compositing, Roberts R2 blue-noise dithering, GPU temporal interpolation, and compute-shader HDR peak detection.
- **Fast Startup & YouTube-Style Buffering (`mpv-net` + `mpv-cache`)**
  - Multi-connection HTTP/2+3 chunked range streaming with first-chunk priority.
  - Symmetric `150 MiB` forward + `150 MiB` backward demuxer cache with non-blocking disk spill for both seekable (`206`) and live/non-seekable (`200 OK`) streams.
  - Instant, zero-rebuffer forward and backward seeking anywhere within buffered media.
- **Smart Adaptive Bitrate (`mpv-net` ABR)**
  - Native HLS & DASH adaptive streaming modeled after **Shaka Player** and **hls.js**: Dual-EWMA (`2.0s` / `5.0s`) bandwidth estimation, asymmetric hysteresis, switch cooldowns, and mid-segment stall rescue.
- **Built-In VPN & Proxy Engine**
  - Native `http://`, `https://`, `socks4://`, `socks4a://`, `socks5://`, and `socks5h://` (remote DNS leak protection) support via `--http-proxy`, `--proxy`, `--socks-proxy`, `--no-proxy`, and `--http-proxy-http1`.
  - **Media3-grade range safety:** `Accept-Encoding: identity` on media ranges, post-redirect URL pinning, `Content-Range` / `Content-Length` reconciliation, `206 .../*` handling, and automatic HTTP/1.1 proxy fallback.
- **Zero-Subprocess Seekbar Thumbnails (`--seek-preview`)**
  - **Tier 0:** In-memory LRU BGRA tile cache (`--seek-preview-cache`).
  - **Tier 1:** Native storyboard sprite sheets (YouTube `sb0`/`sb1`/`sb2` via `ytdl_hook.lua` & `mpv-net`).
  - **Tier 2:** Zero-I/O keyframe extraction directly from the demuxer packet cache.
  - **Tier 3:** Lazy in-process FFmpeg software keyframe worker (`AVDISCARD_NONKEY`) for unbuffered local and sparse seekable HTTP(S) streams, rendered in RAM via `vo_wgpu`.

---

## Workspace Architecture

| Component | Language | Purpose |
|---|---|---|
| [`mpv/`](mpv/) | C11 / Lua | Core player, demuxers, `vo_wgpu`, `stream_fasthttp`, and `seek_preview` engine |
| [`mpv-wgpu/`](mpv-wgpu/) | Rust / WGSL | `wgpu` GPU renderer, shaders, HDR tone-mapping, and BGRA/libass OSD compositor |
| [`mpv-net/`](mpv-net/) | Rust | Async Tokio/reqwest HTTP/2+3 streamer, HLS/DASH ABR, proxy engine, and AES-CTR/CBC |
| [`mpv-cache/`](mpv-cache/) | Rust | Sharded packet freelist and asynchronous indexed disk spool cache |
| [`mpv-audio/`](mpv-audio/) | Rust | Lock-free SPSC audio ring buffer and SIMD WSOLA time-stretch DSP (`scaletempo2`) |
| [`mpv-parse/`](mpv-parse/) | Rust | Safe JSON, cookie, playlist, EDL, EBML, and linear-time regex parsers |
| [`mpv-ipc/`](mpv-ipc/) | Rust | Multi-client async JSON IPC server with bounded backpressure |

---

## Quick Usage

### Seekbar Thumbnail Previews
```bash
# Default: automatic 4-tier previews (cache -> storyboard -> demux-cache -> local/remote worker)
mpv video.mp4

# Customize thumbnail max dimension (64..640) and RAM tile cache (8..512)
mpv --seek-preview=auto --seek-preview-size=280 --seek-preview-cache=160 video.mp4

# Restrict to local + already-buffered network frames only
mpv --seek-preview=auto --seek-preview-network=cached https://example.com/video.mp4
```

### Proxy & VPN Streaming
```bash
# Route both media and DNS remotely through SOCKS5h
mpv --socks-proxy=socks5h://user:pass@127.0.0.1:1080 https://example.com/stream.m3u8

# HTTP/HTTPS proxy with custom bypass rules
mpv --proxy=http://127.0.0.1:8080 --no-proxy=localhost,127.0.0.1,.local https://example.com/video.mp4
```

---

## Building & Testing

### 1. Clone the Repository
```bash
git clone https://github.com/HemantKArya/mpv-wgpu.git
cd mpv-wgpu
```

### 2. Run Rust Workspace Tests
```bash
cargo test --workspace -- --test-threads=1
```

### 3. Configure, Build & Test `mpv` + `libmpv`
```bash
meson setup mpv/build mpv -Dlibmpv=true -Dtests=true
meson compile -C mpv/build
meson test -C mpv/build --print-errorlogs
```
*(If FFmpeg / dependencies live in a custom prefix such as `.deps/`, export `PKG_CONFIG_PATH="$PWD/.deps/lib/pkgconfig"` and `LD_LIBRARY_PATH="$PWD/.deps/lib"` before compiling and running.)*

---

## Licensing & Notices

- **mpv core:** GPLv2+ by default (or LGPLv2.1+ when configured with `-Dgpl=false`).
- **Rust modernization crates (`mpv-wgpu`, `mpv-net`, `mpv-audio`, `mpv-parse`, `mpv-cache`, `mpv-ipc`):** Dual-licensed under `MIT OR Apache-2.0`.
- See [NOTICE.md](NOTICE.md) and [CHANGELOG.md](CHANGELOG.md) for full third-party notices and release history.
