package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"context"
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"io"
	"net"
	"sync"
	"time"
)

// How long the app has to pick up a connection made by PlDialTailnetLocal.
const localPickup = 10 * time.Second

// PlDialTailnetLocal (app, Windows): connect to remoteAddr ("host:port") on
// the tailnet within ms milliseconds, then hand the connection over through a
// one-time port on 127.0.0.1: {"ok": true, "port": P, "token": T}. The port
// takes one connection whose first bytes are T (64 hex characters of 32 random
// bytes) and closes; a connection without them is dropped, and nothing picked
// up within 10 seconds ends it all. Windows has no socket pair: this way no
// other program or user of the computer can ride on this node's tailnet
// identity, as it could with PlForwardToTailnet's open port (20/11/2026, M8).
// A failed dial comes back as the answer's error, not in the log.
//
//export PlDialTailnetLocal
func PlDialTailnetLocal(remoteAddr *C.char, ms C.int) *C.char {
	s, err := current()
	if err != nil {
		return fail(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Duration(ms)*time.Millisecond)
	defer cancel()
	r, err := s.Dial(ctx, "tcp", C.GoString(remoteAddr))
	if err != nil {
		return fail(err)
	}
	raw := make([]byte, 32)
	if _, err := rand.Read(raw); err != nil {
		r.Close()
		return fail(err)
	}
	token := []byte(hex.EncodeToString(raw))
	ln, err := net.ListenTCP("tcp", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		r.Close()
		return fail(err)
	}
	_ = ln.SetDeadline(time.Now().Add(localPickup))
	go handOver(ln, r, token)
	return reply(map[string]any{"ok": true, "port": ln.Addr().(*net.TCPAddr).Port, "token": string(token)})
}

// handOver gives r to the first local connection that sends token, then
// closes the port.
func handOver(ln *net.TCPListener, r net.Conn, token []byte) {
	var once sync.Once
	taken := make(chan net.Conn, 1)
	go func() {
		for {
			c, err := ln.Accept()
			if err != nil {
				return // closed below, or the pick-up time is over
			}
			go func() {
				_ = c.SetReadDeadline(time.Now().Add(5 * time.Second))
				got := make([]byte, len(token))
				if _, err := io.ReadFull(c, got); err != nil || subtle.ConstantTimeCompare(got, token) != 1 {
					c.Close()
					return
				}
				_ = c.SetReadDeadline(time.Time{})
				won := false
				once.Do(func() {
					won = true
					taken <- c
				})
				if !won {
					c.Close()
				}
			}()
		}
	}()
	select {
	case c := <-taken:
		ln.Close()
		if tc, ok := c.(*net.TCPConn); ok {
			_ = tc.SetNoDelay(true)
		}
		pipe(c, r)
	case <-time.After(localPickup):
		ln.Close()
		r.Close()
	}
}
