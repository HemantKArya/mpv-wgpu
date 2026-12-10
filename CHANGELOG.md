# Changelog

All notable changes and architectural improvements in **mpvx** are documented in this file.

---

## [Unreleased]

### Seeking and buffering

- Interrupt obsolete HTTP reads when a seek supersedes them.
- Preserve unread sequential HTTP data when the player is paused or disk spill cannot keep up.
- Report contiguous buffered byte ranges, contain speculative failures to their own ranges, and refetch unreadable disk blocks.
- Allow HLS and DASH seeks to recover from an earlier failed segment.

### Rendering

- Restore upstream mpv's native video outputs, hardware decoding and libmpv rendering APIs.
- Build the remaining Rust extensions through `mpvx-core`. The libmpv library and CLI retain mpv-compatible filenames.

### Added

- **Built-In Seekbar Thumbnail Previews (`--seek-preview`)**
  - **Core Engine:** Implemented a zero-subprocess, 4-tier native preview engine (`mpv/player/seek_preview.{h,c}`) with latest-wins request coalescing, automatic 15s idle teardown, and in-memory compositing through mpv’s OSD (`OSDTYPE_EXTERNAL2`).
  - **Tier 0 (LRU Tile Cache):** Configurable in-memory BGRA tile cache (`--seek-preview-cache`, default `128`) for instant re-hover lookups.
  - **Tier 1 (Storyboard Sprite Sheets):** Added `mpv_net_fetch_bytes` / `mpv_net_free_bytes` in `mpv-net` and storyboard extraction in `ytdl_hook.lua` (`sb0`/`sb1`/`sb2`) with single-pass BGRA sheet caching and tile cropping.
  - **Tier 2 (Zero-I/O Demux Cache):** Added `demux_copy_cached_keyframe` in `mpv/demux/demux.c` to decode keyframes already resident in the demuxer cache without disk or network I/O.
  - **Tier 3 (Lazy FFmpeg Keyframe Worker):** Added a lightweight software keyframe decoder (`AVDISCARD_NONKEY`, `AV_CODEC_FLAG2_FAST`, HDR10/HLG brightness lift) supporting unbuffered local files and sparse seekable HTTP(S) ranges gated by playback buffer health.
  - **Options & Controls:** Added `--seek-preview`, `--seek-preview-size`, `--seek-preview-cache`, `--seek-preview-network`, IPC commands (`seek-preview-show`, `seek-preview-hide`, `seek-preview-storyboard`), and read-only properties (`seek-preview-active`, `seek-preview-source`).
  - *User Impact:* Hovering over the seekbar shows crisp frame previews right away without spawning a second player process, writing temporary files, or interrupting playback.

- **Built-In VPN & Proxy Support (`mpv-net` + `mpv`)**
  - **Protocol & Auth Support:** Added native `http://`, `https://`, `socks4://`, `socks4a://`, `socks5://`, and `socks5h://` (remote DNS leak protection) proxying with Basic/SOCKS5 credentials, `--proxy`, `--socks-proxy`, `--no-proxy`, and `--http-proxy-http1`.
  - **Resilience & Leak Prevention:** Added automatic HTTP/1.1 fallback when a proxy rejects HTTP/2, `407` fast-fail diagnostics, HTTP/2 keep-alive probes, and strict refusal of direct fallback when a SOCKS proxy fails.
  - **Media3-Inspired Range & Size Integrity:** Enforced `Accept-Encoding: identity` on media byte-ranges, post-redirect URL pinning, `Content-Range` / `Content-Length` reconciliation, unbounded fallback on `206 .../*` responses, and `Content-Range` mismatch rejection.
  - *User Impact:* Eliminates broken durations, truncated streams, corrupted chunks, and DNS leaks when watching online video over VPNs or strict proxies.

---

### Changed

- **Streaming Startup & Buffer Architecture**
  - **Parallel HTTP/2+3 Engine:** Integrated `mpv-net` (`FastHttpStream`) with multi-connection range chunking, first-chunk prioritization, and minimal initial probing.
  - **Symmetric In-Cache Seeking:** Expanded default forward and backward demuxer caches (`150 MiB` ahead / `150 MiB` behind), added range joining, and eliminated redundant HTTP re-requests or false rebuffer pauses when seeking inside buffered video.
  - **Non-Blocking Disk Spill:** Added asynchronous disk spooling (`mpv-cache`) for both seekable (`206`) and non-seekable (`200 OK`) streams.
  - **Rebuffer & Drop Recovery:** Added adaptive rebuffer backoff, transparent TCP drop recovery without premature EOF, and fast keyframe recovery after high-resolution seeks.
  - *User Impact:* Online links start significantly faster, and scrubbing forward or backward within the buffered bar feels instant and stutter-free.

- **Adaptive Bitrate (ABR) Engine (`mpv-net`)**
  - **Shaka Player & hls.js Algorithms:** Replaced basic throughput heuristics with time-weighted Dual-EWMA (`2.0s` fast / `5.0s` slow), Gaussian TTFB estimation, asymmetric upgrade/downgrade hysteresis, `2.0s` switch cooldowns, and cross-stream bandwidth memory.
  - **In-Flight Stall Rescue:** Monitors active segment downloads and cleanly downswitches mid-segment before the playback buffer empties.
  - *User Impact:* Streams start at an appropriate quality, adapt smoothly to bandwidth changes, and avoid quality ping-ponging or mid-playback freezes.

- **Modernized Renderer, Audio & Tooling (`mpv-wgpu`, `mpv-audio`, `mpv-parse`, `mpv-ipc`)**
  - Replaced legacy platform video outputs with a unified `wgpu` GPU pipeline (Vulkan, Metal, DirectX 12, OpenGL ES) featuring skyline OSD packing, dirty-rect updates, blue-noise dithering, temporal interpolation, and compute HDR peak detection.
  - Maintained full `mpv` codec, subtitle, filter, and platform parity across Windows, macOS, Linux, Android, and iOS CI targets.
  - *User Impact:* Smaller, cleaner cross-platform binaries with modern GPU rendering and full `mpv` compatibility.
