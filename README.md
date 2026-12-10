<div align="center">

# mpvx

**mpv with native rendering and Rust extensions for streaming, caching, audio, parsing and IPC.**

The native graphics sources come from [mpv upstream commit `afd3864`](https://github.com/mpv-player/mpv/commit/afd386480c27e8556e9fdef503a9ca82ab754d4f).

[![CI](https://img.shields.io/github/actions/workflow/status/HemantKArya/mpvx/ci.yml?style=flat-square&logo=githubactions&logoColor=white&label=CI)](https://github.com/HemantKArya/mpvx/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/HemantKArya/mpvx?style=flat-square&logo=github&label=Release)](https://github.com/HemantKArya/mpvx/releases)
[![Platforms](https://img.shields.io/badge/Platforms-Linux%20%7C%20Windows%20%7C%20macOS%20%7C%20Android%20%7C%20iOS-2ea44f?style=flat-square)](.github/workflows/)
[![License](https://img.shields.io/badge/License-GPLv2%2B%20%2F%20MIT%20%2F%20Apache--2.0-555?style=flat-square)](NOTICE.md)

[API Reference](DOCS/API.md) Â· [Changelog](CHANGELOG.md) Â· [Notices](NOTICE.md) Â· [Report Bug](https://github.com/HemantKArya/mpvx/issues)

</div>

---

## Highlights

- **Upstream mpv graphics**
  - Native `gpu` and `gpu-next` outputs and upstream libmpv rendering interfaces. Backends depend on the platform and build options.
- **Fast Startup & YouTube-Style Buffering (`mpv-net` + `mpv-cache`)**
  - Multi-connection HTTP range streaming over HTTP/1.1 and HTTP/2 with first-chunk priority.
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
  - **Tier 3:** Lazy in-process FFmpeg software keyframe worker (`AVDISCARD_NONKEY`) for unbuffered local and sparse seekable HTTP(S) streams, displayed through the native OSD.

---

## Workspace Architecture

| Component | Language | Purpose |
|---|---|---|
| [`mpv/`](mpv/) | C11 / Lua | Core player, native video outputs, HTTP stream bridge and seek previews |
| [`mpvx-core/`](mpvx-core/) | Rust | Static library linking the five Rust extensions into mpv and libmpv |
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

The source baseline is [upstream mpv at afd3864](https://github.com/mpv-player/mpv/commit/afd3864).
The native audio implementation remains available with Meson `-Drust-audio=false`.
On Unix, add `--input-ipc-async=yes` to enable the Rust listener for
`--input-ipc-server`. Existing IPC transports and POSIX subtitle filters keep
their original behavior. `--sub-filter-rust-regex-append` selects the Rust subtitle filter.

## API & Options Reference

For the full list of new CLI options, JSON IPC commands (`seek-preview-show`, `seek-preview-hide`, `seek-preview-storyboard`, `network-update-url`), runtime properties (`seek-preview-active`, `seek-preview-source`, `network-stats`, `abr-variant`), the upstream libmpv render API, and `mpv-net` C FFI (`mpv_net.h`), see **[DOCS/API.md](DOCS/API.md)**.

---

## Building & Testing

### 1. Clone the Repository
```bash
git clone https://github.com/HemantKArya/mpvx.git mpvx
cd mpvx
```

### 2. Run Rust Workspace Tests
```bash
cargo test --workspace -- --test-threads=1
```

### 3. Configure, Build & Test `mpv` + `libmpv`

Install Meson, Ninja, a C compiler, Rust, and the development libraries for FFmpeg, libass and libplacebo 7.387.0 or newer. The [upstream mpv build guide](mpv/README.md#compilation) lists platform graphics dependencies. When libplacebo is unavailable as a system package, run `bash scripts/fetch-libplacebo.sh` to give Meson the pinned source.

Windows release builds use pinned FFmpeg-Builds cross toolchains and static third-party libraries. The player ZIP contains `mpv.exe` and its console launcher `mpv.com`. The SDK supplies `bin/libmpv-2.dll`, headers, and import libraries. Both include the BD-J archives for Blu-ray menus. Vulkan uses the loader provided by the system's graphics driver when available.

The macOS player archive contains `mpv.app` and a `bin/mpv` link to the same executable. The app includes MoltenVK for Vulkan playback. The separate SDK contains libmpv and its linked dylibs. Linux archives include the Wayland client libraries used by the build and use the system's FFmpeg, graphics drivers, and other runtime libraries.

The CLI remains `mpv` and the SDK retains the standard libmpv library names and headers.
```bash
meson setup mpv/build mpv -Dlibmpv=true -Dtests=true
meson compile -C mpv/build
meson test -C mpv/build --print-errorlogs
```
*(If FFmpeg / dependencies live in a custom prefix such as `.deps/`, export `PKG_CONFIG_PATH="$PWD/.deps/lib/pkgconfig"` and `LD_LIBRARY_PATH="$PWD/.deps/lib"` before compiling and running.)*

---

### 4. Android SDK Integration (`libmpv-android-*.tar.gz`)

Prebuilt Android shared libraries (`arm64-v8a`, `armeabi-v7a`, `x86_64`, `x86` with 16 KB page alignment, MediaCodec, `libdav1d` AV1, `lua 5.2`, `libass` + `libunibreak`, `mbedtls`, AAudio/AudioTrack/OpenSLES, exported `av_jni_set_java_vm`, `mpv-net`, and `--seek-preview`) are published automatically on `main` nightly builds and tagged releases:

- Extract `lib/libmpv.so` and `lib/libc++_shared.so` into your Android module's `src/main/jniLibs/<abi>/`.
- Include C headers from `include/mpv/` (`client.h`, `render.h`, `render_gl.h`, `render_d3d11.h`, `stream_cb.h`, `mpv_net.h`).
- Use the standard libmpv Android window ID or the OpenGL ES render API with the host EGL context.

### 5. iOS SDK Integration

Pick the archive for the device or simulator architecture. Link `lib/libmpv.a` and add `include/` to your header search paths. The archive contains the built-in C and Rust dependencies. Link `libc++`, `libz`, `libbz2`, `libiconv`, and the Foundation, CoreFoundation, CoreMedia, CoreVideo, VideoToolbox, AudioToolbox, AVFoundation, CoreText, OpenGLES, Metal, and Security frameworks.

---

## Licensing & Notices

- **mpv core:** [GPLv2+](LICENSE) by default (or [LGPLv2.1+](LICENSE.LGPL) when configured with `-Dgpl=false`).
- **Rust modernization crates (`mpvx-core`, `mpv-net`, `mpv-audio`, `mpv-parse`, `mpv-cache`, `mpv-ipc`):** Dual-licensed under [MIT](LICENSE-MIT) OR [Apache-2.0](LICENSE-APACHE).
- See [NOTICE.md](NOTICE.md) and [CHANGELOG.md](CHANGELOG.md) for full third-party notices and release history.
