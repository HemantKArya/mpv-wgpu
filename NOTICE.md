# Third-Party Licenses & Notices

This distribution bundles **mpvx** (mpv with Rust extensions) and its compiled
static/shared components for cross-platform multimedia playback.

## Core Components

### mpv
- **License**: GPLv2+ (default builds) or LGPLv2.1+ (when built with `-Dgpl=false`)
- **Upstream**: https://mpv.io/

### Rust Modernization Crates (`mpvx-core`, `mpv-net`, `mpv-audio`, `mpv-parse`, `mpv-cache`, `mpv-ipc`)
- **License**: MIT OR Apache-2.0
- **Scope**:
  - `mpvx-core` links the Rust extensions into libmpv.
  - `mpv-net`: Memory-safe async HTTP/2+3 parallel chunked streamer, native HLS/DASH ABR engine, `SparseSpoolCache`, and hardware-accelerated AES-CTR/CBC decryption.
  - `mpv-audio`: Lock-free real-time SPSC audio ring buffer and SIMD WSOLA time-stretch DSP (`scaletempo2`).
  - `mpv-parse`: Safe RFC 8259 JSON, UTF-8 cookie, playlist, EDL, EBML, and linear-time `regex` parsers.
  - `mpv-cache`: Sharded demux packet freelist and indexed buffered disk spool.
  - `mpv-ipc`: Async multi-client Tokio JSON IPC server with bounded backpressure.

### libplacebo

- **License** LGPL-2.1-or-later
- **Upstream** https://code.videolan.org/videolan/libplacebo

### FFmpeg
- **License**: LGPLv2.1+ or GPLv2+ (depending on build configuration)
- **Upstream**: https://ffmpeg.org/

### libass & Text Stack (`freetype`, `harfbuzz`, `fribidi`)
- **License**: ISC / FreeType License / MIT / LGPLv2.1+

### Scripting Runtimes
- **LuaJIT**: MIT License (https://luajit.org/)
- **MuJS**: ISC License (https://mujs.com/)

### Additional Bundled Rust Dependencies
Licensed under permissive open-source terms (MIT, Apache-2.0, BSD-2-Clause, BSD-3-Clause,
ISC, Zlib, Unicode-3.0, MPL-2.0). Run `cargo metadata` or inspect `Cargo.lock` for the
complete dependency tree.
