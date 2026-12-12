// Optional in-process WireGuard transport for libmpv clients.
package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/base64"
	"encoding/hex"
	"fmt"
	"golang.zx2c4.com/wireguard/conn"
	"golang.zx2c4.com/wireguard/device"
	"golang.zx2c4.com/wireguard/tun/netstack"
	"io"
	"net"
	"net/netip"
	"strconv"
	"strings"
	"sync"
	"time"
	"unsafe"
)

type tunnel struct {
	dev      *device.Device
	stack    *netstack.Net
	listener net.Listener
	token    string
	ctx      context.Context
	cancel   context.CancelFunc
	wg       sync.WaitGroup
}

func start(key, peer, endpoint, address, dns string) (*tunnel, error) {
	priv, e1 := base64.StdEncoding.DecodeString(key)
	pub, e2 := base64.StdEncoding.DecodeString(peer)
	ep, e3 := netip.ParseAddrPort(endpoint)
	ip, e4 := netip.ParseAddr(address)
	var resolvers []netip.Addr
	for _, raw := range strings.Split(dns, ",") {
		resolver, err := netip.ParseAddr(strings.TrimSpace(raw))
		if err != nil || !resolver.Is4() || resolver.IsUnspecified() || len(resolvers) >= 4 {
			return nil, fmt.Errorf("invalid DNS")
		}
		resolvers = append(resolvers, resolver)
	}
	if e1 != nil || e2 != nil || e3 != nil || e4 != nil || len(priv) != 32 || len(pub) != 32 ||
		ep.Port() == 0 || ep.Addr().Zone() != "" || !ip.Is4() || ip.IsUnspecified() {
		return nil, fmt.Errorf("invalid WireGuard parameters")
	}
	iface, stack, err := netstack.CreateNetTUN([]netip.Addr{ip}, resolvers, 1280)
	if err != nil {
		return nil, err
	}
	dev := device.NewDevice(iface, conn.NewDefaultBind(), device.NewLogger(device.LogLevelSilent, ""))
	config := fmt.Sprintf("private_key=%x\npublic_key=%x\nendpoint=%s\nallowed_ip=0.0.0.0/0\npersistent_keepalive_interval=25\n", priv, pub, ep)
	if err = dev.IpcSet(config); err == nil {
		err = dev.Up()
	}
	if err != nil {
		dev.Close()
		return nil, err
	}
	l, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		dev.Close()
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	var secret [24]byte
	rand.Read(secret[:])
	t := &tunnel{dev: dev, stack: stack, listener: l, token: hex.EncodeToString(secret[:]), ctx: ctx, cancel: cancel}
	t.wg.Add(1)
	go t.accept()
	return t, nil
}

func (t *tunnel) close() {
	t.cancel()
	t.listener.Close()
	t.wg.Wait()
	t.dev.Close()
}
func (t *tunnel) accept() {
	defer t.wg.Done()
	slots := make(chan struct{}, 32)
	for {
		c, err := t.listener.Accept()
		if err != nil {
			return
		}
		select {
		case slots <- struct{}{}:
			t.wg.Add(1)
			go func() { defer t.wg.Done(); defer func() { <-slots }(); t.serve(c) }()
		default:
			c.Close()
		}
	}
}

// SOCKS5 CONNECT only. Name resolution stays inside the tunnel.
func (t *tunnel) serve(c net.Conn) {
	defer c.Close()
	stop := context.AfterFunc(t.ctx, func() { c.Close() })
	defer stop()
	c.SetDeadline(time.Now().Add(10 * time.Second))
	var buf [256]byte
	read := func(n int) bool { _, err := io.ReadFull(c, buf[:n]); return err == nil }
	if !read(2) || buf[0] != 5 {
		return
	}
	n := int(buf[1])
	if !read(n) {
		return
	}
	auth := false
	for _, v := range buf[:n] {
		auth = auth || v == 2
	}
	if !auth {
		c.Write([]byte{5, 255})
		return
	}
	c.Write([]byte{5, 2})
	if !read(2) || buf[0] != 1 || !read(int(buf[1])) || !read(1) {
		return
	}
	n = int(buf[0])
	if !read(n) || subtle.ConstantTimeCompare(buf[:n], []byte(t.token)) != 1 {
		c.Write([]byte{1, 1})
		return
	}
	c.Write([]byte{1, 0})
	if !read(4) || buf[0] != 5 || buf[1] != 1 || buf[2] != 0 {
		return
	}
	var host string
	switch buf[3] {
	case 1:
		if !read(4) {
			return
		}
		host = net.IP(buf[:4]).String()
	case 3:
		if !read(1) {
			return
		}
		n = int(buf[0])
		if n == 0 || !read(n) {
			return
		}
		host = string(buf[:n])
	default:
		return
	}
	if !read(2) {
		return
	}
	port := strconv.Itoa(int(buf[0])*256 + int(buf[1]))
	ctx, cancel := context.WithTimeout(t.ctx, 8*time.Second)
	remote, err := t.stack.DialContext(ctx, "tcp4", net.JoinHostPort(host, port))
	cancel()
	reply := []byte{5, 0, 0, 1, 0, 0, 0, 0, 0, 0}
	if err != nil {
		reply[1] = 4
		c.Write(reply)
		return
	}
	defer remote.Close()
	stopRemote := context.AfterFunc(t.ctx, func() { remote.Close() })
	defer stopRemote()
	c.SetDeadline(time.Time{})
	c.Write(reply)
	done := make(chan struct{})
	go func() { io.Copy(remote, c); remote.Close(); close(done) }()
	io.Copy(c, remote)
	c.Close()
	<-done
}

var active sync.Map

//export mpvx_wireguard_open
func mpvx_wireguard_open(key, peer, endpoint, address, dns *C.char) *C.char {
	t, err := start(C.GoString(key), C.GoString(peer), C.GoString(endpoint), C.GoString(address), C.GoString(dns))
	if err != nil {
		return nil
	}
	url := "socks5h://mpvx:" + t.token + "@" + t.listener.Addr().String()
	active.Store(url, t)
	return C.CString(url)
}

//export mpvx_wireguard_close
func mpvx_wireguard_close(url *C.char) {
	if t, ok := active.LoadAndDelete(C.GoString(url)); ok {
		t.(*tunnel).close()
	}
	C.free(unsafe.Pointer(url))
}
func main() {}
