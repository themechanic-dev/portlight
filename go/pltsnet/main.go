// Package main builds libpltsnet: Tailscale (tsnet) embedded in the Portlight
// app and agent, as a C shared library. Every exported call returns a JSON
// C string that the caller frees with PlFree.
//
// The agent uses PlForwardFromTailnet (tailnet port -> local RDP server). The
// app uses PlDialTailnet on Linux and Android (dial_unix.go: one end of a
// private socket pair, nothing listening on the computer) and
// PlDialTailnetLocal on Windows (dial_local.go: a one-time local port that
// only the holder of a random token can use). PlForwardToTailnet is for
// tests only (tools/tailnet-forward.py).
package main

/*
#cgo android LDFLAGS: -llog
#include <stdlib.h>
#ifdef __ANDROID__
#include <android/log.h>
static void pl_log(const char* s) { __android_log_write(ANDROID_LOG_INFO, "pltsnet", s); }
#else
#include <stdio.h>
static void pl_log(const char* s) { fprintf(stderr, "pltsnet: %s\n", s); }
#endif
// The environment as it is now. Go's own (os.Getenv) is, in a library on Linux, the one the program started
// with: what the app set before loading this library is not in it (03/12/2026).
static int pl_env_set(const char* k) { const char* v = getenv(k); return v != NULL && *v != 0; }
*/
import "C"

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/netip"
	"os"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"
	"unsafe"

	"tailscale.com/net/netmon"
	"tailscale.com/tsnet"
)

var (
	mu       sync.Mutex
	srv      *tsnet.Server
	startErr string
	verbose  bool
	// quiet: tsnet's own messages left out, for a command in a terminal (`sign-out`): see pl_tailnet::quiet.
	quiet bool
	// backend: what tsnet's engine sees goes into the app's log too, without its verbose lines (set by the
	// app's log file, pl_log_start, 03/12/2026).
	backend bool
)

func logf(format string, args ...any) {
	if runtime.GOOS != "android" {
		// Go's own standard error: on Windows the handle the app gave the process before loading this library
		// (C's stderr there is the C runtime's, fixed when the program started, before the app's log).
		fmt.Fprintf(os.Stderr, "pltsnet: %s\n", fmt.Sprintf(format, args...))
		return
	}
	cs := C.CString(fmt.Sprintf(format, args...))
	C.pl_log(cs)
	C.free(unsafe.Pointer(cs))
}

// backendLogf is tsnet's engine log for the app's log file: its [v1] and [v2] lines (several a second)
// left out, and the same line at most once a minute ("derp-4 does not know about peer …" came every few
// seconds for a phone that was off).
func backendLogf() func(string, ...any) {
	var mu sync.Mutex
	last := map[string]time.Time{}
	return func(format string, args ...any) {
		line := strings.TrimRight(fmt.Sprintf(format, args...), "\n")
		if verboseLine(line) || strings.TrimSpace(line) == "" {
			return
		}
		now := time.Now()
		mu.Lock()
		if t, ok := last[line]; ok && now.Sub(t) < time.Minute {
			mu.Unlock()
			return
		}
		if len(last) > 1000 {
			last = map[string]time.Time{}
		}
		last[line] = now
		mu.Unlock()
		logf("%s", line)
	}
}

// verboseLine: "[v1] …", "[v2] …", "wg: [v2] …", "magicsock: [v1] …": a level mark near the start.
func verboseLine(line string) bool {
	i := strings.Index(line, "[v")
	return i >= 0 && i <= 16 && len(line) > i+3 && line[i+3] == ']' && line[i+2] >= '1' && line[i+2] <= '9'
}

var (
	lastLogMu sync.Mutex
	lastLog   string
)

// userLogf logs what tsnet tells the user, but not the same line twice in a row: while nobody has signed
// in, tsnet repeats "To start this tsnet server … go to: <link>" every few seconds (19/11/2026: the
// agent's and the app's logs filled up with it).
func userLogf(format string, args ...any) {
	if quiet {
		return
	}
	line := fmt.Sprintf(format, args...)
	lastLogMu.Lock()
	same := line == lastLog
	lastLog = line
	lastLogMu.Unlock()
	if !same {
		logf("%s", line)
	}
}

func reply(v any) *C.char {
	b, err := json.Marshal(v)
	if err != nil {
		b = []byte(fmt.Sprintf(`{"error":%q}`, err.Error()))
	}
	return C.CString(string(b))
}

func fail(err error) *C.char { return reply(map[string]any{"ok": false, "error": err.Error()}) }

//export PlFree
func PlFree(p *C.char) { C.free(unsafe.Pointer(p)) }

// androidInterfaces reports the phone's addresses without netlink, which
// Android denies to apps. (The app will later pass the full list from
// ConnectivityManager.) Measured in phase 0, test 1.
func androidInterfaces() ([]netmon.Interface, error) {
	var addrs []net.Addr
	for _, t := range [][2]string{{"udp4", "8.8.8.8:53"}, {"udp6", "[2001:4860:4860::8888]:53"}} {
		c, err := net.Dial(t[0], t[1])
		if err != nil {
			continue
		}
		if ua, ok := c.LocalAddr().(*net.UDPAddr); ok && !ua.IP.IsLoopback() && !ua.IP.IsUnspecified() {
			bits := 32
			if ua.IP.To4() == nil {
				bits = 128
			}
			addrs = append(addrs, &net.IPNet{IP: ua.IP, Mask: net.CIDRMask(bits, bits)})
		}
		c.Close()
	}
	if len(addrs) == 0 {
		return nil, fmt.Errorf("no outbound route")
	}
	return []netmon.Interface{{
		Interface: &net.Interface{Index: 1, MTU: 1500, Name: "android0", Flags: net.FlagUp | net.FlagRunning},
		AltAddrs:  addrs,
	}}, nil
}

func init() {
	if runtime.GOOS == "android" {
		netmon.RegisterInterfaceGetter(androidInterfaces)
	}
	verbose = envSet("PORTLIGHT_TS_VERBOSE")
	quiet = envSet("PORTLIGHT_TS_QUIET")
	backend = envSet("PORTLIGHT_TS_LOG")
}

// envSet: the variable is set and not empty, in the environment as it is now. On Windows Go asks the system
// each time (os.Getenv); on Linux and Android C's getenv sees what the program set after it started.
func envSet(name string) bool {
	if os.Getenv(name) != "" {
		return true
	}
	k := C.CString(name)
	defer C.free(unsafe.Pointer(k))
	return C.pl_env_set(k) != 0
}

// PlStart starts the node in the background. ephemeral != 0 removes the node
// from the tailnet shortly after it goes away (used for tests).
//
//export PlStart
func PlStart(hostname, stateDir *C.char, ephemeral C.int) *C.char {
	mu.Lock()
	defer mu.Unlock()
	if srv != nil {
		return reply(map[string]any{"ok": true, "already": true})
	}
	dir := C.GoString(stateDir)
	// Apps (Android) have no HOME/TMPDIR; Tailscale's log policy needs both.
	for k, v := range map[string]string{
		"HOME": dir, "XDG_CACHE_HOME": filepath.Join(dir, "cache"), "TMPDIR": filepath.Join(dir, "tmp"),
	} {
		if os.Getenv(k) == "" {
			_ = os.MkdirAll(v, 0o700)
			_ = os.Setenv(k, v)
		}
	}
	s := &tsnet.Server{
		Hostname:  C.GoString(hostname),
		Dir:       dir,
		Ephemeral: ephemeral != 0,
		UserLogf:  userLogf,
	}
	if verbose {
		s.Logf = func(f string, a ...any) { logf(f, a...) }
	} else if backend {
		s.Logf = backendLogf()
	}
	srv = s
	startErr = ""
	go func() {
		if err := s.Start(); err != nil {
			mu.Lock()
			startErr = err.Error()
			mu.Unlock()
		}
	}()
	return reply(map[string]any{"ok": true})
}

func current() (*tsnet.Server, error) {
	mu.Lock()
	defer mu.Unlock()
	if srv == nil {
		return nil, fmt.Errorf("not started")
	}
	if startErr != "" {
		return nil, fmt.Errorf("start failed: %s", startErr)
	}
	return srv, nil
}

type peer struct {
	Name    string   `json:"name"`
	DNSName string   `json:"dns_name"`
	OS      string   `json:"os"`
	IPs     []string `json:"ips"`
	Online  bool     `json:"online"`
	Direct  bool     `json:"direct"`
	Relay   string   `json:"relay"`
	// The tailnet's "online" can lag (23/11/2026: a computer answering on its ports was "off" for ~3 minutes on
	// the phone): when it was last seen (unix seconds, 0 = not said), traffic now, the last handshake.
	LastSeen  int64 `json:"last_seen"`
	Active    bool  `json:"active"`
	Handshake int64 `json:"handshake"`
}

func unixOrZero(t time.Time) int64 {
	if t.IsZero() {
		return 0
	}
	return t.Unix()
}

// PlStatus reports the backend state, the sign-in URL when needed, this node
// and the other devices of the tailnet.
//
//export PlStatus
func PlStatus() *C.char {
	s, err := current()
	if err != nil {
		return reply(map[string]any{"state": "NotStarted", "error": err.Error()})
	}
	lc, err := s.LocalClient()
	if err != nil {
		return reply(map[string]any{"state": "Starting", "error": err.Error()})
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	st, err := lc.Status(ctx)
	if err != nil {
		return reply(map[string]any{"state": "Starting", "error": err.Error()})
	}
	out := map[string]any{"state": st.BackendState, "auth_url": st.AuthURL}
	if st.Self != nil {
		out["self"] = map[string]any{"name": st.Self.HostName, "ips": addrStrings(st.Self.TailscaleIPs)}
	}
	peers := []peer{}
	for _, p := range st.Peer {
		peers = append(peers, peer{Name: p.HostName, DNSName: p.DNSName, OS: p.OS, IPs: addrStrings(p.TailscaleIPs),
			Online: p.Online, Direct: p.CurAddr != "", Relay: p.Relay,
			LastSeen: unixOrZero(p.LastSeen), Active: p.Active, Handshake: unixOrZero(p.LastHandshake)})
	}
	sort.Slice(peers, func(i, j int) bool { return peers[i].Name < peers[j].Name })
	out["peers"] = peers
	return reply(out)
}

func addrStrings(a []netip.Addr) []string {
	out := make([]string, 0, len(a))
	for _, ip := range a {
		out = append(out, ip.String())
	}
	return out
}

func pipe(a, b net.Conn) {
	done := make(chan struct{}, 2)
	cp := func(dst, src net.Conn) {
		// A megabyte at a time: io.Copy's 32 KiB pieces were a system call each on Windows (ΓΝΩΣΤΑ-BUG 26/11/2026,
		// files Windows↔Windows 3–4× slower). The wrappers keep io.CopyBuffer on this buffer (no ReadFrom/WriteTo).
		// A read gives what has come: nothing waits for the megabyte.
		buf := make([]byte, 1<<20)
		_, _ = io.CopyBuffer(struct{ io.Writer }{dst}, struct{ io.Reader }{src}, buf)
		if tc, ok := dst.(interface{ CloseWrite() error }); ok {
			_ = tc.CloseWrite()
		}
		done <- struct{}{}
	}
	go cp(a, b)
	go cp(b, a)
	<-done
	<-done
	a.Close()
	b.Close()
}

// allowed reports whether the device behind a tailnet connection may use
// this node: with ownerOnly, only devices of the same Tailscale user (or, for a
// tagged node, any user the tailnet policy lets through).
func allowed(s *tsnet.Server, remote string, ownerOnly bool) (bool, string) {
	if !ownerOnly {
		return true, ""
	}
	lc, err := s.LocalClient()
	if err != nil {
		return false, err.Error()
	}
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	who, err := lc.WhoIs(ctx, remote)
	if err != nil || who == nil || who.Node == nil {
		return false, fmt.Sprintf("whois %s: %v", remote, err)
	}
	st, err := lc.StatusWithoutPeers(ctx)
	if err != nil || st.Self == nil {
		return false, fmt.Sprintf("status: %v", err)
	}
	if st.Self.Tags != nil && st.Self.Tags.Len() > 0 {
		return true, "" // tagged agent: the tailnet policy (ACL) decides who reaches it
	}
	if who.Node.User == st.Self.UserID {
		return true, ""
	}
	return false, fmt.Sprintf("device %s belongs to another user", who.Node.Name)
}

// PlForwardFromTailnet (agent): accept tailnet connections on port and pipe
// each one to localAddr: "127.0.0.1:PORT" (the agent's RDP server), or
// "unix:PATH" (a socket only root may open: the work port, M6). ownerOnly != 0
// refuses devices of other users.
//
//export PlForwardFromTailnet
func PlForwardFromTailnet(port C.int, localAddr *C.char, ownerOnly C.int) *C.char {
	s, err := current()
	if err != nil {
		return fail(err)
	}
	ln, err := s.Listen("tcp", fmt.Sprintf(":%d", int(port)))
	if err != nil {
		return fail(err)
	}
	network, target := "tcp", C.GoString(localAddr)
	if path, ok := strings.CutPrefix(target, "unix:"); ok {
		network, target = "unix", path
	}
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				logf("forward-from-tailnet: %v", err)
				return
			}
			go func() {
				if ok, why := allowed(s, c.RemoteAddr().String(), ownerOnly != 0); !ok {
					logf("refused %s: %s", c.RemoteAddr(), why)
					c.Close()
					return
				}
				l, err := net.DialTimeout(network, target, 5*time.Second)
				if err != nil {
					logf("forward-from-tailnet: local %s: %v", target, err)
					c.Close()
					return
				}
				if tc, ok := l.(*net.TCPConn); ok {
					_ = tc.SetNoDelay(true)
				}
				pipe(c, l)
			}()
		}
	}()
	return reply(map[string]any{"ok": true, "port": int(port)})
}

// PlForwardToTailnet (TESTS ONLY: tools/tailnet-forward.py): open a listener
// on 127.0.0.1 and pipe each local connection to remoteAddr ("host:port") on
// the tailnet. Returns the local port. It stays open, and any program of the
// computer can use it: the app never does (PlDialTailnet, PlDialTailnetLocal).
//
//export PlForwardToTailnet
func PlForwardToTailnet(remoteAddr *C.char) *C.char {
	s, err := current()
	if err != nil {
		return fail(err)
	}
	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		return fail(err)
	}
	remote := C.GoString(remoteAddr)
	go func() {
		for {
			l, err := ln.Accept()
			if err != nil {
				return
			}
			if tc, ok := l.(*net.TCPConn); ok {
				_ = tc.SetNoDelay(true)
			}
			go func() {
				ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
				defer cancel()
				r, err := s.Dial(ctx, "tcp", remote)
				if err != nil {
					logf("forward-to-tailnet: %s: %v", remote, err)
					l.Close()
					return
				}
				pipe(l, r)
			}()
		}
	}()
	return reply(map[string]any{"ok": true, "local_port": ln.Addr().(*net.TCPAddr).Port})
}

// PlLogout removes this node from the tailnet and stops it.
//
//export PlLogout
func PlLogout() *C.char {
	mu.Lock()
	s := srv
	srv = nil
	mu.Unlock()
	if s == nil {
		return reply(map[string]any{"ok": true})
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	errText := ""
	if lc, err := s.LocalClient(); err == nil {
		if err := lc.Logout(ctx); err != nil {
			errText = err.Error()
		}
	}
	_ = s.Close()
	return reply(map[string]any{"ok": errText == "", "error": errText})
}

func main() {}
