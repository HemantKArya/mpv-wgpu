"""Compare first-frame process time on throttled local HTTP media."""
import http.server, os, pathlib, subprocess, threading, time, tempfile, sys
P = pathlib.Path
root = P.cwd()
players = {"ubuntu":"/usr/bin/mpv", "upstream":"/tmp/up/build/mpv", "mpvx":str(root/"build/mpv")}
class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self,*args): pass
    def do_GET(self):
        time.sleep(.04)
        path = P(self.path).name
        if path == "retry.mp4":
            self.server.requests += 1
            if self.server.requests == 1:
                self.send_error(503)
                return
            path = "clip.mp4"
        data = P(path).read_bytes()
        start = int(self.headers.get("Range","bytes=0-")[6:].split("-")[0])
        self.send_response(206 if "Range" in self.headers else 200)
        if "Range" in self.headers:
            self.send_header("Content-Range", f"bytes {start}-{len(data)-1}/{len(data)}")
        self.send_header("Content-Length",str(len(data)-start))
        self.send_header("Accept-Ranges","bytes")
        self.end_headers()
        try:
            for i in range(start,len(data),4096):
                chunk=data[i:i+4096]
                time.sleep(len(chunk)/160000)
                self.wfile.write(chunk)
        except OSError: pass

with tempfile.TemporaryDirectory() as td:
    os.chdir(td)
    def ff(*args):
        subprocess.run(["ffmpeg","-loglevel","error",*args],check=True)
    ff("-f","lavfi","-i","testsrc2=s=640x360:r=25","-f","lavfi","-i","sine","-t","12","-c:v","libx264","-b:v","680k","-g","25","-c:a","aac","-movflags","+faststart","clip.mp4")
    for args in [["clip.ts"],["-hls_time","1","-hls_list_size","0","clip.m3u8"],["-seg_duration","1","clip.mpd"]]:
        ff("-i","clip.mp4","-c","copy",*args)
    srv=http.server.ThreadingHTTPServer(("127.0.0.1",0), Handler)
    threading.Thread(target=srv.serve_forever,daemon=True).start()
    if os.getenv("TUNED_UPSTREAM"):
        players = {"upstream":players["upstream"]}
    for i in range(int(sys.argv[1])):
        for path in ["clip.ts","clip.m3u8","clip.mp4","clip.mpd","retry.mp4"]:
            names=list(players) + ["control"] if i < 3 else list(players)
            for name in names[i%3:]+names[:i%3]:
                exe=players.get(name, players.get("mpvx"))
                opts = sys.argv[2:] if name=="mpvx" else []
                if os.getenv("TUNED_UPSTREAM"):
                    if name != "upstream":
                        continue
                    opts = ["--vd-lavc-threads=2", "--demuxer-lavf-analyzeduration=0.25",
                            "--demuxer-lavf-o=skip_estimate_duration_from_pts=1"]
                env=os.environ.copy()
                if name!="ubuntu": env["LD_LIBRARY_PATH"]="/opt/mpvx/lib"
                srv.requests=0
                t=time.monotonic()
                try:
                    proc=subprocess.run([exe,"--no-config","--vo=null","--ao=null","--frames=1","--really-quiet",*opts,f"http://127.0.0.1:{srv.server_port}/{path}"],env=env,timeout=16,stdout=subprocess.PIPE,stderr=subprocess.STDOUT)
                    code=proc.returncode
                except subprocess.TimeoutExpired: code=124
                print(name,path,round((time.monotonic()-t)*1000),code,flush=True)
