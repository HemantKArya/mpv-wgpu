# mpvx release candidate

Use the mpvx builds workflow on the prexa, master or main branch. A manual
run or a tag matching mpvx-* also gathers successful jobs into release-files
with source and SHA256SUMS. It does not publish a GitHub release. Verify the
downloaded files with `sha256sum -c SHA256SUMS` in the release directory.

| Platform | Outputs requested from CI | Local validation |
|---|---|---|
| Linux x64 | CLI, SDK, optional WireGuard library | Playback, preview, network and tunnel tests |
| Windows x64 and ARM64 | GPL and LGPL CLI and SDK | x64 GPL smoke test under Wine only |
| Android API 26+ | arm64-v8a, armeabi-v7a, x86 and x86_64 JNI libraries | Cross builds and ELF inspection only |
| iOS 15+ | arm64 device, arm64 and x64 simulator, XCFrameworks | Requires Apple runner validation |
| macOS | ARM and Intel CLI, app and SDK | Requires Apple runner validation |

The WireGuard companion is optional. CI builds it for mobile, macOS, Linux
x64 and Windows x64. Keep the generated C header with its matching binary.
The desktop SDK archives can require platform libraries installed separately.
The local Windows smoke build uses mpvx/windows.sh without Lua. CI uses the
upstream full build with Lua. Check the dependency licenses for each flavor,
include required notices and corresponding source, and verify application
signing and device playback before public distribution. The local test
packages are unsigned. The workflow has been linted, not run on hosted CI.

## Mobile

From the repo root, run `bash mpvx/mobile.sh aarch64-linux-android` with
ANDROID_NDK_HOME pointing to NDK r27c or compatible, the matching rustup
target, Go 1.26, CMake, Ninja, NASM, Meson, pkg-config, Jinja2 and jsonschema.
Use an isolated RUNNER_TEMP for each fresh build. Other triples are listed in
.github/workflows/mpvx.yml. The script checks downloaded tarballs against
mpvx/mobile.sha256 and pins libplacebo by commit. iOS needs Xcode. Link
the iOS static libraries with the platform frameworks used by your app and
the dependencies, including C++, zlib, CoreMedia, CoreVideo, VideoToolbox,
AudioToolbox, Foundation, Security and OpenGLES. Supply a CA file to curl
on iOS. Validate CA handling on Android. Android archives include the JNI
libraries under sdk/jniLibs. Exclude libmpvxwg.so if no tunnel is needed.

## Verification

Run `bash mpvx/check.sh` in the Linux build environment. Also run
`python3 mpvx/test-hls.py --dash --slowdown` to exercise a bandwidth drop.
The test origin sends 135000 bytes/s per request, then 32000 after seven
seconds. The player switched from 250 to 550 and back to 250 kbps and
reached the final second. The test checks the 640x360 video output and
audio timestamp errors. It does not cover arbitrary MPDs or live switching.

In mpvx/tunnel run `go test -race -timeout 45s .`. Set MPVX_PLAYER and
MPVX_FIXTURE to absolute paths to exercise real mpv playback inside the
two-peer test. The Linux run decoded 15 frames with NO_PROXY set to *.
Peer tests use a private local test network. External VPN service quality,
roaming and device suspend/resume have not been tested.

Run `python3 mpvx/test-live.py` with the player's shared library path set.
The default public feeds are DW and Unified Streaming. Override with
newline-separated MPVX_LIVE_URLS. The Linux run used --profile=stream-fast
and --hls-bitrate=min. Both streams reached 599 seconds of a 600-second
run with audio and video, no reported audio PTS errors, no curl retries and
no gaps over one second in the reported playback timestamps. A separate
NASA playlist returned 404 for the child playlists. The public feeds may
change. This checks demux and decode with null outputs. It cannot detect a
black GPU surface or prove continuity during a real network outage.

## Duration and seeking

Twelve external hosts were probed with direct playback and a remote
WireGuard peer. No peer handshake completed, so none of the remote tunnel
runs can be used to judge playback. Direct playback reported seekable VOD
for Mux HLS (10:34), Akamai DASH (10:34), Unified Streaming HLS (12:14),
W3C MP4 (0:52), W3Schools MP4 (0:10) and MDN MP4 (0:05). The other six
failed or timed out. A downloaded W3C trailer served from a controlled HTTP
origin with byte ranges returned the same 52-second duration and 26-second
midpoint directly and across a local WireGuard peer.

For a fixed timeline use duration and seekable. Do not use the end of
demuxer-cache-state.seekable-ranges or cache-duration as total duration.
If duration is unknown, display elapsed time until metadata arrives. Disable
stream-fast for finite MPEG-TS when duration matters. Check HTTP 206 and
Content-Range on range requests, playlist end markers and MPD type when a
proxy changes seekability. The player cannot infer a reliable total from
an open-ended response. The Android x86 build disables FFmpeg assembly
because the 32-bit objects otherwise contain absolute relocations.
