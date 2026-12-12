# Linux startup comparison

Five attempts per build and synthetic format. Median milliseconds from
process launch through exit after one video frame, including teardown.
Video and audio outputs were null. This tests playback readiness, not display
latency. The threaded HTTP fixture adds 40 ms per request and limits each
response to 160000 bytes/s. Parallel responses can exceed that aggregate rate.
Tests ran on a shared 16-core machine with other builds active. Differences
of a few milliseconds should not be interpreted as wins.

| Fixture | Ubuntu mpv | Upstream | Tuned upstream | mpvx stream-fast |
| --- | ---: | ---: | ---: | ---: |
| MPEG-TS | 3217 | 3190 | 674 | 711 |
| HLS | 1227 | 1156 | 1006 | 994 |
| MP4 | 1049 | 837 | 636 | 640 |
| DASH | 993 | 894 | 812 | 804 |
| First request returns 503 | 0/5 opened | 0/5 opened | 0/5 opened | 5/5 opened, 888 ms |

Ubuntu 26.04 provided mpv 0.41.0-2ubuntu4. Upstream was mpv 55de5f1627 built
with the same FFmpeg and libplacebo as mpvx. Raw rows contain player,
filename, milliseconds and exit code. Control means mpvx without the profile,
run three times. Tuned runs used two decoder threads, 250 ms analysis and
skip_estimate_duration_from_pts. The mpvx profile is more selective.
The data supports faster startup against defaults and improved recovery.
It does not establish universal speed, memory or battery improvements.

To reproduce in the Linux build container, install the distro mpv and
build unmodified sources at /tmp/up/build using mpvx/deps.sh dependencies.
Run with LD_LIBRARY_PATH unset from the mpvx repository root.

    python3 mpvx/bench.py 5 --profile=stream-fast
    TUNED_UPSTREAM=1 python3 mpvx/bench.py 5

The separate HLS test exercises edition switching with two synthetic
renditions. The startup benchmark measures a single rendition.
