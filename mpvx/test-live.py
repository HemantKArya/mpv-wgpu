"""Optional network soak. Logs are summarized to avoid printing signed URLs."""
import argparse
import concurrent.futures
import os
import re
import subprocess
import time

PUBLIC = [
    "https://dwamdstream103.akamaized.net/hls/live/2015526/dwstream103/index.m3u8",
    "https://demo.unified-streaming.com/k8s/live/stable/live.isml/.m3u8",
]

def summarize(log):
    times = [3600*int(h) + 60*int(m) + int(s)
             for h, m, s in re.findall(r"AV: (\d+):(\d+):(\d+)", log)]
    return {
        "last_av_second": times[-1] if times else -1,
        "largest_status_gap": max((b-a for a,b in zip(times,times[1:])), default=0),
        "retries": log.count("[curl] Retry"),
        "pts_errors": log.count("Invalid audio PTS"),
        "finished": "Exiting... (End of file)" in log,
    }

def run(item):
    index, url = item
    start = time.monotonic()
    try:
        proc = subprocess.run([args.player, "--no-config", "--no-input-terminal",
            "--vo=null", "--ao=null", "--profile=stream-fast", "--hls-bitrate=min",
            f"--length={args.seconds}", url], stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT, text=True, errors="replace", timeout=args.seconds+60)
    except subprocess.TimeoutExpired:
        print(index, "timeout")
        return False
    result = summarize(proc.stdout)
    print(index, result, "elapsed", round(time.monotonic()-start, 1))
    return (proc.returncode == 0 and result["finished"] and not result["pts_errors"]
            and result["last_av_second"] >= args.seconds-2)

if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--player", default="build/mpv")
    parser.add_argument("--seconds", type=int, default=600)
    args = parser.parse_args()
    urls = os.environ.get("MPVX_LIVE_URLS", "").splitlines() or PUBLIC
    with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
        results = list(pool.map(run, enumerate(urls, 1)))
    raise SystemExit(0 if all(results) else 1)
