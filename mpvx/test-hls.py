"""Exercise the actual HLS or DASH switch with two aligned renditions."""
import sys, http.server, os, subprocess, tempfile, threading, time
from pathlib import Path

slowdown = "--slowdown" in sys.argv

class Origin(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def copyfile(self, source, target):
        try:
            while chunk := source.read(8192):
                rate = 135000
                if slowdown and time.monotonic() - start > 7:
                    rate = 32000
                time.sleep(len(chunk)/rate)
                target.write(chunk)
        except OSError:
            pass

exe = Path("build/mpv").resolve()
with tempfile.TemporaryDirectory() as td:
    os.chdir(td)
    master = "#EXTM3U\n"
    for name, size, rate in [("low","320x180",250000),("high","640x360",550000)]:
        env = os.environ.copy()
        env.pop("LD_LIBRARY_PATH", None)
        subprocess.run(["ffmpeg","-loglevel","error","-f","lavfi","-i",
                        f"testsrc2=s={size}:rate=24","-f","lavfi","-i","sine",
                        "-t","45","-c:v","libx264","-preset","veryfast","-g","24",
                        "-b:v",str(rate-80000),"-c:a","aac","-b:a","64000",
                        "-hls_time","1","-hls_list_size","0",name+".m3u8"],
                       env=env,check=True)
        master += f"#EXT-X-STREAM-INF:BANDWIDTH={rate},RESOLUTION={size}\n{name}.m3u8\n"
    Path("master.m3u8").write_text(master)
    dash = "--dash" in sys.argv
    if dash:
        subprocess.run(["ffmpeg","-loglevel","error","-i","low.m3u8","-i","high.m3u8",
                        "-map","0:v","-map","1:v","-map","0:a","-c","copy","-tag:v","avc1","-tag:a","mp4a","-bsf:a","aac_adtstoasc",
                        "-b:v:0","250000","-b:v:1","550000","-seg_duration","1",
                        "-adaptation_sets","id=0,streams=v id=1,streams=a",
                        "-f","dash","master.mpd"],env=env,check=True)
    fmt = "DASH" if dash else "HLS"
    item = "master.mpd" if dash else "master.m3u8"
    server = http.server.ThreadingHTTPServer(("127.0.0.1",0),Origin)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    env = dict(os.environ, LD_LIBRARY_PATH="/opt/mpvx/lib")
    start = time.monotonic()
    result=subprocess.run([exe,"--no-config","--vo=null","--ao=null","--length=28" if slowdown else "--length=12",
        f"--{fmt.lower()}-adaptive=yes","--profile=stream-fast","--no-input-terminal",
        f"http://127.0.0.1:{server.server_port}/{item}"],env=env,
        stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,timeout=65)
    if "adaptation" not in result.stdout or result.returncode or "Invalid audio PTS" in result.stdout:
        print(result.stdout[:1100],result.stdout[-350:])
    assert "Could not find codec parameters" not in result.stdout
    assert "Invalid audio PTS" not in result.stdout and "00:00:11" in result.stdout
    assert result.returncode == 0 and f"{fmt} adaptation 250000 -> 550000" in result.stdout
    assert "VO: [null] 640x360" in result.stdout, result.stdout[-400:]
    if slowdown:
        assert f"{fmt} adaptation 550000 -> 250000" in result.stdout, result.stdout[-500:]
        assert "00:00:27" in result.stdout
    print(f"{fmt} switch and timestamp checks passed")
