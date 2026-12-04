//go:build unix

package main

/*
#include <stdlib.h>
*/
import "C"

import (
	"context"
	"net"
	"os"
	"syscall"
	"time"
)

// PlDialTailnet (app, Linux and Android): connect to remoteAddr ("host:port")
// on the tailnet and return one end of a socket pair joined to that
// connection, {"ok": true, "fd": N}; the caller owns the fd. Unlike
// PlForwardToTailnet nothing listens on the computer, so no other program or
// user of it can reach the remote through this node's tailnet identity.
//
//export PlDialTailnet
func PlDialTailnet(remoteAddr *C.char) *C.char {
	return dialTailnet(C.GoString(remoteAddr), 15*time.Second)
}

// PlDialTailnetWithin is PlDialTailnet giving up after ms milliseconds: for
// quick questions to every device (the app's "who are you"), where a device
// that drops the packets must not hold the answer for 15 seconds.
//
//export PlDialTailnetWithin
func PlDialTailnetWithin(remoteAddr *C.char, ms C.int) *C.char {
	return dialTailnet(C.GoString(remoteAddr), time.Duration(ms)*time.Millisecond)
}

func dialTailnet(remote string, within time.Duration) *C.char {
	s, err := current()
	if err != nil {
		return fail(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), within)
	defer cancel()
	r, err := s.Dial(ctx, "tcp", remote)
	if err != nil {
		return fail(err)
	}
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM|syscall.SOCK_CLOEXEC, 0)
	if err != nil {
		r.Close()
		return fail(err)
	}
	ours := os.NewFile(uintptr(fds[0]), "pltsnet-pair")
	l, err := net.FileConn(ours) // a dup: ours is closed right after
	ours.Close()
	if err != nil {
		syscall.Close(fds[1])
		r.Close()
		return fail(err)
	}
	go pipe(l, r)
	return reply(map[string]any{"ok": true, "fd": fds[1]})
}
