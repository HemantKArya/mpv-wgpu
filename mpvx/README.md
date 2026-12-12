# mpvx for Prexa

[Startup measurements and limitations](results/README.md)

Experimental branch based on mpv 55de5f1627. No external daemon or IPC.
The CLI and libmpv share the curl multi worker and the same demuxer. The
Rust module compiles to a position-independent object without a Rust runtime
or heap. It schedules retries and selects rebuffer thresholds. FFmpeg still
parses HLS and DASH and decodes media. Optional adaptive HLS uses mpv program editions.

## Build and check

Use the packages in .github/workflows/mpvx.yml inside a fresh Ubuntu 26.04
build container. Run from the repository root. The dependency script expects
an isolated /tmp and writes /opt/mpvx. Use Rust 1.85+ and Meson 1.3+.

    bash mpvx/deps.sh
    export PKG_CONFIG_PATH=/opt/mpvx/lib/pkgconfig
    meson setup build -Dmpvx=true -Dlibcurl=enabled -Dbuildtype=release -Dtests=true
    ninja -C build
    bash mpvx/check.sh
    bash mpvx/package.sh

The two Linux x86_64 archives in dist contain the CLI and the SDK separately.
Set LD_LIBRARY_PATH to the absolute path of the extracted lib directory.
These are development artifacts for compatible systems with the system
dependencies installed. Check ldd, bundle license notices and meet source
distribution obligations before redistribution. Use the SDK headers and
link against libmpv normally. The optional C preview helper is header-only.
For Meson cross builds also pass -Dmpvx-target with the installed rustc
target triple, for example aarch64-linux-android. Supply matching C toolchain
and dependencies. Upstream build jobs do not automatically enable mpvx.

Keep the FFmpeg safety gate in stream/stream_curl.c. Older releases have a
nested I/O cleanup bug. Check curl-enabled and mpvx-net-stats at runtime.
Use mpvx/update.sh manually on a clean git branch to review upstream changes
in a separate integration branch. Resolve conflicts, rerun checks and commit
the result, or use git merge --abort during a merge. Nothing is pushed.

## Starting a network video

Use `--profile=stream-fast` on a slow connection. In libmpv initialize the
handle, run the command below before loadfile, then set any per-title overrides.

    const char *fast[] = {"apply-profile", "stream-fast", NULL};
    int result = mpv_command(player, fast);

The profile sets vd-lavc-threads=2 and demuxer-lavf-fast-start=yes. The latter
skips the MPEG-TS duration tail scan over the network and limits the default
stream analysis window to 250 ms on network TS, HLS and DASH inputs with at
most one program. Playback can start with an unknown duration or miss a
late track. Use the normal profile for archival transport streams and for
high-resolution software decoding on machines that need more threads.
Settings persist on that handle. To return to the original defaults set
demuxer-lavf-fast-start=no and vd-lavc-threads=0. Do not enable initial
cache pause for minimum latency.

For experimental adaptive HLS, set `--hls-adaptive=yes` before loading a
seekable VOD master with multiple video programs. The initial choice favors
the lowest advertised video rate. mpvx uses the demuxer's measured input
rate and buffered seconds, allows 28 percent bandwidth headroom and holds
a switch for ten seconds. A switch reselects the edition and makes an exact
seek to the playhead. Expect a brief pause and possibly another download.
Use hls-bitrate to cap the rate. Manual edition and video selection take
precedence. Leave this off for live content and complex filter graphs.
Use `--dash-adaptive=yes` for seekable DASH VOD with a single video angle,
aligned segments and multiple same-codec video representations. The DASH
demuxer exposes tracks instead of HLS programs. mpvx switches only the video
track and seeks to the current time. The same bitrate cap, timing and manual
selection rules apply. FFmpeg does not reliably preserve adaptation-set
identity. Leave this off for multicamera, HDR/SDR mixes, live or DRM content.
These switches can briefly interrupt playback. Both options default to off.

## Embedded WireGuard

The optional Go library uses wireguard-go and a userspace IP stack. It runs
in the app process without root, TUN permissions or a helper process. No Go
runtime is loaded by libmpv itself. Build the companion with Go 1.26 and cgo.

    cd mpvx/tunnel
    go test -race -timeout 45s .
    go build -trimpath -buildmode=c-shared -ldflags="-s -w" -o libmpvxwg.so .

Link the library and include the generated header. Supply base64 keys, a
numeric UDP peer endpoint with port, one assigned IPv4 address without CIDR,
and up to four comma-separated IPv4 DNS resolvers. The peer must already be configured for
the assigned address and Internet forwarding.

```c
char *route = mpvx_wireguard_open(private_key, peer_public_key, endpoint,
                                   client_ipv4, dns_ipv4);
if (!route)
    return -1;
if (mpv_set_option_string(player, "curl-enabled", "yes") < 0 ||
    mpv_set_option_string(player, "http-proxy", route) < 0) {
    mpvx_wireguard_close(route);
    return -1;
}
// Initialize and play with this handle. Share route with a preview if needed.
// After destroying all handles using this route, close exactly once.
mpvx_wireguard_close(route);
```

Open returns an authenticated loopback SOCKS5 URL. The handshake happens
on traffic, so success here does not verify reachability. Keep the original
pointer until close, keep the library loaded, and keep keys and the URL out
of logs and shell arguments. Open one tunnel per peer and reuse it. Limit
is 32 concurrent connections, IPv4 TCP inside the tunnel, MTU 1280, keepalive 25 seconds. Explicit
lowercase socks5h URLs override NO_PROXY for curl. Use the same settings
for independent preview handles. Non-curl protocols, external scripts and
other apps can bypass this route. For device-wide enforcement use OS VPN
controls. Verify TLS with a trusted CA bundle on mobile via tls-ca-file.
See RELEASE.md in the source tree for test coverage.

## Cross builds

* Android ARM64 uses mpvx/android.sh on Linux. Set ANDROID_NDK_HOME to NDK
  r27c and PREFIX to an isolated static Android API 26 dependency prefix with
  FFmpeg 8.1 (including libxml2 for DASH), dav1d, libass and dependencies,
  libplacebo with OpenGL, libcurl with a TLS backend, and pkg-config metadata.
  Install the aarch64-linux-android Rust target. The script exports jniLibs,
  verifies render symbols and checks 16 KiB ELF load alignment. Validate the
  CA store, GPU, audio and hardware decode on each supported Android version.
* Windows x64 uses mpvx/windows.sh inside the FFmpeg-Builds win64-gpl
  container. Mount this repo read-only at /mpvx, copy clean FFmpeg source
  at commit 22b33bc19642b4bb46470fb06dd78706c07d8eb9 to /tmp/ff and run the
  script. The script expects the image's cross toolchain and static libraries.
  The output in /tmp/win includes mpv.exe, mpv.com and libmpv-2.dll.
* These are development packages. Run platform and distribution checks
  before replacing any app binary. iOS requires a separate Apple SDK build.

## Playback

Set options before loadfile with mpv_set_option_string, omitting the leading
dashes. For more buffering on intermittent connections, use

    --cache=yes --cache-on-disk=no --cache-pause-initial=yes
    --cache-pause-wait=1 --cache-adaptive-rebuffer=yes
    --demuxer-max-bytes=48MiB --demuxer-max-back-bytes=16MiB
    --curl-buffer-size=512KiB --curl-connect-timeout=8 --curl-stall-timeout=15

Tune per bitrate and device. Packet limits exclude decoder surfaces, filters,
audio, OS buffers and per-transfer curl allocations. Repeated underruns within
30 seconds raise the resume threshold up to six seconds. Seeking resets it.
Read demuxer-cache-state as MPV_FORMAT_NODE. Draw each seekable-ranges entry
separately. seekable-ahead and seekable-behind give seconds within the range
containing the playhead, absent when unknown. A cached seek may still need
keyframes, track data or decoder work. cache-duration alone is insufficient.

For a direct endless MPEG-TS endpoint only, try --curl-live-reconnect=yes.
It opens a fresh stream after EOF or a transient failure. Expect discontinuities
and possible repeats. Leave off for VOD, radio metadata and playlists. Nested
segments never use live restart. Seekable retries resume at the first missing
byte. Retry budgets reset after 64 KiB of progress. HTTP 408, 429, 500, 502,
503 and 504 are retryable. Retry-After above ten seconds stops the retry.
No automatic credential refresh or playlist recreation is attempted.

Set --http-proxy=socks5h://127.0.0.1:1080 for proxy-side DNS or use an HTTP
proxy. Set --curl-interface=if!tun0 on Linux to bind curl sockets to an
existing tunnel when the OS allows it. These options keep the original
media URL. They do not create a VPN or enforce system-wide routing.
OS DNS, HTTP proxy exclusions, scripts and non-curl protocols can take other
routes. Use OS-level VPN controls for mandatory routing. Keep TLS checks on.
Poll mpvx-net-stats as a JSON string. active means an open curl stream,
http-version is the last opened version (10/11/20/30 or 0), and retries
counts scheduled attempts across the lifetime of this player.

## Scrub previews

On a dedicated worker, zero-initialize mpvx_preview, call mpvx_preview_open
once per seekable video and call mpvx_preview_get with seconds. Use the same
proxy, headers and credentials on a separate, uninitialized mpv_create handle
passed to open, or NULL for defaults. Never pass the playback handle. Read
p.image as a borrowed screenshot-raw map with w, h, stride and RGBA data.
Copy pixels before the next call if needed. Always call mpvx_preview_close,
including after open or seek failure. Serialize all calls and coalesce queued
pointer events to the latest position on the caller side.

This is approximate keyframe seeking in half-second buckets. Only the last
image is retained. The second player uses its own decoder and may open more
network connections. Avoid previews for unseekable live feeds, constrained
devices or providers limiting concurrent sessions. No disk thumbnail index.
