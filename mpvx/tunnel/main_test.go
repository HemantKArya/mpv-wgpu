package main

import (
	"context"
	"crypto/ecdh"
	"crypto/rand"
	"encoding/base64"
	"golang.org/x/net/proxy"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"os"
	"os/exec"
	"regexp"
	"strings"
	"sync/atomic"
	"testing"
	"time"
)

func TestTunnel(t *testing.T) {
	key := func() (string, string) {
		k, err := ecdh.X25519().GenerateKey(rand.Reader)
		if err != nil {
			t.Fatal(err)
		}
		return base64.StdEncoding.EncodeToString(k.Bytes()), base64.StdEncoding.EncodeToString(k.PublicKey().Bytes())
	}
	a, ap := key()
	b, bp := key()
	server, err := start(b, ap, "127.0.0.1:1", "10.55.0.2", "10.55.0.2")
	if err != nil {
		t.Fatal(err)
	}
	defer server.close()
	info, err := server.dev.IpcGet()
	if err != nil {
		t.Fatal(err)
	}
	_, line, ok := strings.Cut(info, "listen_port=")
	if !ok {
		t.Fatal("no UDP port")
	}
	port, _, _ := strings.Cut(line, "\n")
	client, err := start(a, bp, "127.0.0.1:"+port, "10.55.0.1", "10.55.0.2")
	if err != nil {
		t.Fatal(err)
	}
	defer client.close()
	l, err := server.stack.ListenTCPAddrPort(netip.MustParseAddrPort("10.55.0.2:8000"))
	if err != nil {
		t.Fatal(err)
	}
	defer l.Close()
	go func() {
		c, err := l.Accept()
		if err != nil {
			return
		}
		defer c.Close()
		io.Copy(c, c)
	}()
	dial := func(token string) (net.Conn, error) {
		d, err := proxy.SOCKS5("tcp", client.listener.Addr().String(), &proxy.Auth{User: "mpvx", Password: token}, nil)
		if err != nil {
			return nil, err
		}
		return d.Dial("tcp", "10.55.0.2:8000")
	}
	if c, err := dial("bad"); err == nil {
		c.Close()
		t.Fatal("unauthorized connection")
	}
	c, err := dial(client.token)
	if err != nil {
		t.Fatal(err)
	}
	defer c.Close()
	c.SetDeadline(time.Now().Add(5 * time.Second))
	msg := "mpvx encrypted transport"
	if _, err = c.Write([]byte(msg)); err != nil {
		t.Fatal(err)
	}
	buf := make([]byte, len(msg))
	if _, err = io.ReadFull(c, buf); err != nil || string(buf) != msg {
		t.Fatal("echo failed", err)
	}

	if player := os.Getenv("MPVX_PLAYER"); player != "" {
		web, err := server.stack.ListenTCPAddrPort(netip.MustParseAddrPort("10.55.0.2:8080"))
		if err != nil {
			t.Fatal(err)
		}
		var served atomic.Int32
		httpd := &http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			served.Add(1)
			http.ServeFile(w, r, os.Getenv("MPVX_FIXTURE"))
		})}
		defer httpd.Close()
		go httpd.Serve(web)
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		probe := func(url, route string) string {
			cmd := exec.CommandContext(ctx, player, "--no-config", "--vo=null", "--ao=null", "--frames=15", "--curl-enabled=yes",
				"--start=50%", "--term-status-msg=CHECK ${duration} ${seekable} ${time-pos}", "--http-proxy="+route, url)
			cmd.Env = append(os.Environ(), "NO_PROXY=*", "no_proxy=*")
			log, err := cmd.CombinedOutput()
			rows := regexp.MustCompile(`CHECK ([0-9:]+) yes ([0-9:]+)`).FindAllStringSubmatch(string(log), -1)
			if err != nil || len(rows) == 0 {
				t.Fatalf("missing duration or seekability, error %v", err)
			}
			first := rows[0]
			if first[2] == "00:00:00" {
				t.Fatal("midpoint seek failed")
			}
			for _, row := range rows {
				if row[1] != first[1] {
					t.Fatal("duration changed")
				}
			}
			return first[0]
		}
		direct := httptest.NewServer(httpd.Handler)
		defer direct.Close()
		before := probe(direct.URL+"/video.mp4", "")
		served.Store(0)
		after := probe("http://10.55.0.2:8080/video.mp4", "socks5h://mpvx:"+client.token+"@"+client.listener.Addr().String())
		if before != after || served.Load() == 0 {
			t.Fatal("metadata mismatch", before, after)
		}
		t.Log(before, after)
		t.Log("video played over WireGuard")
	}
}
