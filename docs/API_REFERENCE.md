# mpvx C11 FFI & Native API Reference

All Rust subsystems are exposed through a single C11 header (`include/mpvx.h`, ABI version `1`) and the native zero-Lua seek-preview header (`mpv/player/seek_preview_native.h`). Status codes and buffer ownership are defined in the header. Per-thread diagnostics are available via `mpvx_last_error()`. Close a handle only after all users of that handle have stopped.

## Core Lifecycle
- `mpvx_status_t mpvx_init(uint32_t worker_threads)` — Initializes the global multi-threaded Tokio runtime (pass `0` for default 4 worker threads; idempotent).
- `uint32_t mpvx_abi_version(void)` — Returns `MPVX_ABI_VERSION` (`1u`).
- `const char *mpvx_last_error(void)` — Returns a thread-local NUL-terminated error message for the most recent failure.

## 1. Network Streaming & Crypto (`mpv-net`)
- `mpvx_net_stream_t *mpvx_net_open(const char *url, const mpvx_net_config_t *cfg)` — Opens an async HTTP/2+3 stream with proxy/VPN support, native OS TLS roots, automatic `Range: bytes=0-0` VOD recovery, and jittered retries. Pass `NULL` for `cfg` to use defaults (inheriting `HTTP_PROXY`/`HTTPS_PROXY`/`NO_PROXY`).
- `int64_t mpvx_net_read(mpvx_net_stream_t *stream, uint8_t *buf, size_t len)` — Reads up to `len` bytes, transparently flushing stale sockets and resuming via `Range` on mid-stream drops or timeouts. Returns `0` on true EOF, negative `mpvx_status_t` on fatal error.
- `mpvx_status_t mpvx_net_seek(mpvx_net_stream_t *stream, uint64_t offset)` — Seeks to `offset` using `Range` + `If-Range` ETag validation.
- `mpvx_status_t mpvx_net_stats(const mpvx_net_stream_t *stream, mpvx_net_stats_t *out_stats)` — Populates `bytes_downloaded`, `reconnect_count`, `retry_count`, `content_length` (`UINT64_MAX` if unknown), `active_http_version` (`11`, `20`, or `30`), and `seekable`.
- `void mpvx_net_close(mpvx_net_stream_t *stream)` — Closes the stream and frees resources.
- `mpvx_status_t mpvx_crypto_aes128_cbc_decrypt(...)` — HLS AES-128-CBC segment decryption with PKCS#7 unpadding.
- `mpvx_status_t mpvx_crypto_aes128_ctr_apply(...)` — In-place DASH CENC AES-128-CTR decryption starting at arbitrary `byte_offset`.

## 2. Sharded Packet Pool & Disk Spool (`mpv-cache`)
- `mpvx_packet_pool_t *mpvx_pool_create(size_t max_bytes, uint32_t shards)` / `mpvx_pool_alloc` / `mpvx_pool_free` / `mpvx_pool_bytes_in_use` / `mpvx_pool_destroy`.
- `mpvx_disk_spool_t *mpvx_spool_open(const char *path, uint64_t max_bytes)` / `mpvx_spool_write` / `mpvx_spool_read` / `mpvx_spool_close` — Async ring-file disk spool with BTree offset index and CRC32 integrity verification on every readback.

## 3. Native Zero-Lua 4-Tier Hover Seek-Preview (`mpv-cache` + `seek_preview_native.h`)
Low-level Rust FFI (`include/mpvx.h`):
- `mpvx_preview_t *mpvx_preview_create(uint32_t max_dim, size_t max_tiles, size_t max_ram_bytes, int32_t network_policy)` — `max_dim` clamped to `64..640`, `max_tiles` to `8..512`, `network_policy`: `0` (`Auto`), `1` (`CachedOnly`), `2` (`Off`).
- `size_t mpvx_preview_load_vtt(mpvx_preview_t *prev, const char *vtt_text, size_t len)` — Parses WebVTT storyboard `#xywh` cues for Tier-2 lookups.
- `mpvx_status_t mpvx_preview_put_tile(mpvx_preview_t *prev, double ts_secs, uint32_t w, uint32_t h, const uint8_t *data, size_t len)` — Stores a thumbnail tile into Tier-1 RAM LRU, evicting oldest tiles to strictly obey `max_tiles` and `max_ram_bytes`.
- `mpvx_status_t mpvx_preview_query(mpvx_preview_t *prev, double ts_secs, bool is_network, bool in_cache, mpvx_preview_result_t *out_res)` — Resolves hover timestamp through Tier 1 (`MPVX_PREVIEW_RAM_HIT`) → Tier 2 (`MPVX_PREVIEW_STORYBOARD`) → Tier 3 (`MPVX_PREVIEW_DEMUX_CACHE`) → Tier 4 (`MPVX_PREVIEW_WORKER`) or `MPVX_PREVIEW_SKIPPED`.
- `void mpvx_preview_destroy(mpvx_preview_t *prev)`.

High-level native player controller (`mpv/player/seek_preview_native.h`):
- `mp_seek_preview_init`, `mp_seek_preview_attach_vtt`, `mp_seek_preview_store_tile`, `mp_seek_preview_on_hover`, `mp_seek_preview_uninit`.

Player commands for embedding apps:

- `seek-preview-store-image <seconds> <width> <height> <base64>` puts an encoded image into the current file's cache.
- `seek-preview-image <seconds>` returns a libmpv node map with a byte array named `data` on a cache hit. A miss has no image result. An FFI client can instead call `mpvx_preview_copy_tile` to copy bytes into its own buffer.
- `seek-preview-request <seconds>` returns tier and geometry metadata. Demux-cache and worker results identify possible work; the player does not yet decode those misses.
- `mpvx-update-url <http-or-https-url>` reloads the current entry, preserving the playlist and its options, and seeks back to the previous relative position when the replacement is seekable.

`mpvx_spool_open` requires an unused writable path and creates a temporary file. It will never truncate an existing path. Keep the spool disabled when testing with previously released SDKs.


## 4. Audio Ring & SIMD WSOLA (`mpv-audio`)
- `mpvx_audio_ring_create` / `write` / `read` / `available` / `destroy` — Wait-free SPSC `f32` ring buffer.
- `mpvx_wsola_create(sample_rate, channels, playback_rate)` / `set_rate` / `process` / `reset` / `destroy` — Multi-channel (`1..16`) AVX2/NEON SIMD WSOLA engine.
- Upstream drop-in planar C11 shim (`mpv/audio/filter/af_scaletempo2_internals.h`): `mp_scaletempo2_init`, `reset`, `destroy`, `get_latency`, `fill_input_buffer`, `set_final`, `fill_buffer`, `frames_available`.

## 5. Safe Parsers (`mpv-parse`)
- `mpvx_parse_json_validate(input, len, max_depth)` — Bounded-depth JSON validator.
- `mpvx_parse_cookies_header(netscape_txt, len, out_buf, out_cap)` — Memory-safe Netscape `cookies.txt` parser backing `cookies_lavf`.
- `mpvx_regex_compile` / `mpvx_regex_is_match` / `mpvx_regex_free` — Linear-time `$O(n)$` regex backing `sd_filter_regex`.
- `mpvx_ebml_read_vint(buf, len, out_value)` — Zero-copy Matroska/WebM EBML VINT decoder.

## 6. Async JSON IPC Server (`mpv-ipc`)
- `mpvx_ipc_start(socket_path, per_client_queue_capacity, on_command, userdata)` / `mpvx_ipc_send_client` / `mpvx_ipc_broadcast_event` / `mpvx_ipc_client_count` / `mpvx_ipc_stop`.
- libmpv uses upstream JSON IPC to execute player commands and emit events. The Rust server is a standalone callback API. Its Windows listener only binds to loopback, and on Unix it requires an unused socket path.
