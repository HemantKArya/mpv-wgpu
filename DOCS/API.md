# mpvx API & Options Reference

Reference for the mpvx options, commands, runtime properties and networking extensions.

---

## 1. CLI & Config Options

### Seekbar Thumbnail Preview (`--seek-preview`)

| Option | Values / Range | Default | Description |
|---|---|---|---|
| `--seek-preview` | `no` \| `auto` \| `local` \| `cached` \| `storyboard` | `auto` | Controls the 4-tier zero-subprocess thumbnail preview engine (`cache` → `storyboard` → `demux-cache` → `local`/`remote` FFmpeg worker). |
| `--seek-preview-size` | `64..640` (px) | `240` | Maximum thumbnail width/height in pixels (aspect ratio preserved). |
| `--seek-preview-cache` | `8..512` (tiles) | `128` | Maximum number of decoded BGRA tiles held in the in-memory Tier 0 LRU cache. |
| `--seek-preview-network` | `no` \| `auto` \| `cached` | `auto` | Controls network fetches for remote streams (`no` disables remote fetches, `cached` uses only already-buffered demux packets, `auto` enables storyboards + buffer-healthy sparse HTTP range previews). |

### Built-In VPN & Proxy Support

| Option | Aliases | Values / Format | Description |
|---|---|---|---|
| `--http-proxy=<url>` | `--proxy`, `--socks-proxy` | `http://`, `https://`, `socks4://`, `socks4a://`, `socks5://`, `socks5h://`, `none`, `direct` | Sets the proxy URL (supports `user:pass@host:port`). Use `socks5h://` to resolve DNS remotely through the proxy and block direct fallback on SOCKS failure. Use `none` or `direct` to bypass environment proxies. |
| `--no-proxy=<list>` | — | Comma-separated hosts / domains / CIDRs | Overrides environment `NO_PROXY` bypass rules. Pass `""` to route all hosts (including `127.0.0.1`) through the configured proxy. |
| `--http-proxy-http1=<yes\|no>` | — | `yes` \| `no` (default: `no`) | Forces HTTP/1.1 when communicating through a proxy (automatic fallback also triggers if a proxy rejects HTTP/2). |

### Native HTTP Streaming & ABR (`mpv-net`)

The demuxer packet cache exposes seekable **time** ranges through `demuxer-cache-state.seekable-ranges`. The HTTP cache works in bytes. Its `network-stats.cached-range-start` and `cached-range-end` fields describe one contiguous interval, with an exclusive end. For range-capable HTTP this interval is near the current read position. For sequential HTTP it describes the contiguous data ending at the last downloaded byte. Sparse prefetches elsewhere do not imply those bytes are continuously buffered.

Sequential HTTP applies backpressure when its unread RAM window is full. The disk spool retains consumed data for backward access within its configured budget.

| Option | Aliases | Default | Description |
|---|---|---|---|
| `--http-native=<yes\|no>` | `--fast-http` | `yes` | Enables the Rust `mpv-net` parallel HTTP streaming backend. |
| `--http-connections=<1..16>` | `--fast-http-connections` | `4` | Concurrent range connections for progressive HTTP(S) downloads. |
| `--http-chunk-size=<16384..8388608>` | `--fast-http-chunk-size` | `1048576` (`1 MiB`) | Byte-range chunk size per request. |
| `--http-cache-mb=<4..512>` | `--fast-http-cache-mb` | `16` | In-memory byte-range cache budget for `mpv-net`. |
| `--http-disk-cache=<auto\|no\|yes>` | `--fast-http-disk-cache` | `auto` | Non-blocking background disk spool cache mode. |
| `--http-disk-cache-mb=<16..4096>` | `--fast-http-disk-cache-mb` | `256` | Maximum disk spool size in MiB. |
| `--http-stall-timeout=<0.5..120.0>` | `--fast-http-stall-timeout` | `8.0` | Per-read idle stall watchdog timeout in seconds. |
| `--http-prefetch-tail=<yes\|no>` | `--fast-http-prefetch-tail` | `yes` | Speculatively prefetches container tail bytes (MP4 `moov` / MKV cues). |
| `--http-http3=<yes\|no>` | `--fast-http-http3` | `no` | Uses experimental direct HTTP/3 with servers that support it. Release builds include it. Source builds can enable it with Meson `-Drust-http3=true`. Requests through proxies use the regular HTTP client. |
| `--abr=<auto\|no\|yes>` | `--fast-http-abr` | `auto` | Controls native HLS/DASH adaptive bitrate handling. |
| `--abr-mode=<mode>` | `--fast-http-abr-mode` | `auto` | ABR selection mode: `auto`, `max-height`, `max-bitrate`, or `manual`. |
| `--abr-cap=<int64>` | `--fast-http-abr-cap` | `0` | Optional height or bitrate cap (depending on `--abr-mode`). |

---

## 2. Input & JSON IPC Commands

### `seek-preview-show <pts> <x> <y> [<w> [<h> [<output>]]]`
Requests and displays a seek preview thumbnail for timestamp `pts` (seconds) at OSD coordinates `(x, y)` with optional target size `(w, h)`. Coalesces rapid calls (latest-wins) and renders into the reserved internal BGRA OSD slot.

Use `output=frame` with the native libmpv command API to request a preview without displaying an overlay. Observe `seek-preview-serial` and call `seek-preview-frame` for the completed BGRA byte array and its size, stride and timestamp.

### `seek-preview-hide`
Cancels any in-flight preview fetch/decode and hides the active seek preview overlay.

### `seek-preview-storyboard <action> [<url> [<duration> [<rows> [<cols> [<tile_w> [<tile_h>]]]]]]`
Manages Tier 1 storyboard sprite sheets (used automatically by `ytdl_hook.lua` or custom scripts/frontends):
- `clear`: Clears all registered storyboard fragments.
- `add <url> <duration> <rows> <cols> [<tile_w> [<tile_h>]]`: Appends a sprite sheet fragment covering `duration` seconds arranged as `rows × cols`.

### `network-update-url <url>`
Updates the active `mpv-net` stream URL at runtime (for example, to refresh an expired signed/tokenized CDN URL without reopening the player).

---

## 3. Properties

| Property | Access | Type | Description |
|---|---|---|---|
| `seek-preview-active` | Read-only | `bool` | `true` while a decoded preview frame is currently displayed on the OSD. |
| `seek-preview-source` | Read-only | `string` | Source of the active preview: `"none"`, `"cache"`, `"storyboard"`, `"demux-cache"`, `"local"`, or `"remote"`. |
| `network-stats` *(alias `fast-http-stats`)* | Read-only | `map` | Live `mpv-net` telemetry (`bytes_downloaded`, `cache_hits`, `bandwidth_bps`, `active_requests`, `retries`, `seeks`, `current_variant`, `cached_ram_bytes`, `cached_disk_bytes`, `cached_range_start`, `cached_range_end`, `reconnects`, `stall_recoveries`, `url_refreshes`, `is_sequential_seekable`). |
| `abr-variant` | Read/Write | `int` | Current ABR variant index (`0..N-1`), or `-1` for automatic Dual-EWMA selection. |

---

## 4. libmpv Render API

Embedding uses upstream libmpv's [render API](../mpv/include/mpv/render.h). Use [OpenGL](../mpv/include/mpv/render_gl.h), [D3D11](../mpv/include/mpv/render_d3d11.h) where supported, or the `sw` software API. Flutter clients can use their normal libmpv texture integration and platform-specific render API.

## 5. `mpv-net` C FFI (`mpv-net/include/mpv_net.h`)

Key functions exported by the Rust `mpv-net` library:

- **Lifecycle & Errors:** `mpv_net_version()`, `mpv_net_last_error()`
- **Range-Chunked HTTP Stream (`MpvNetStream`):** `mpv_net_stream_open()`, `mpv_net_stream_read()`, `mpv_net_stream_seek()`, `mpv_net_stream_size()`, `mpv_net_stream_is_seekable()`, `mpv_net_stream_cached_range()`, `mpv_net_stream_update_url()`, `mpv_net_stream_mime_type()`, `mpv_net_stream_cancel()`, `mpv_net_stream_stats()`, `mpv_net_stream_close()`
- **Interruptible reads** use `mpv_net_stream_read_interruptible()` or `mpv_net_abr_read_interruptible()`. The callback runs on the caller's reading thread. An interruption leaves the stream open and may return bytes already copied.
- **Pooled Cancellation-Aware Fetch:**
  - `mpv_net_fetch_bytes(opts, range_start, range_end, max_bytes, cancel_flag, out_data, out_len)` — executes a pooled HTTP(S) GET (or `Range` GET with `Accept-Encoding: identity`) honoring all `MpvNetOpenOpts` proxy/`no_proxy`/`proxy_http1_only`/TLS settings and polling `*cancel_flag != 0` between chunks.
  - `mpv_net_free_bytes(data, len)` — frees buffers returned by `mpv_net_fetch_bytes`.
- **Native HLS/DASH ABR (`MpvNetAbrStream`):** `mpv_net_abr_open()`, `mpv_net_abr_read()`, `mpv_net_abr_seek_time()`, `mpv_net_abr_duration()`, `mpv_net_abr_is_live()`, `mpv_net_abr_variant_count()`, `mpv_net_abr_variant_info()`, `mpv_net_abr_set_variant()`, `mpv_net_abr_cancel()`, `mpv_net_abr_stats()`, `mpv_net_abr_close()`
- **Hardware-Accelerated Crypto:** `mpv_net_aes_ctr_{create,apply,destroy}()` and `mpv_net_aes_cbc_{create,decrypt_blocks,unpad_len,destroy}()`
