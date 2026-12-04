package main

import "testing"

// The app's log keeps tsnet's plain lines and leaves its verbose ones out (03/12/2026).
func TestVerboseLine(t *testing.T) {
	for line, want := range map[string]bool{
		"[v1] netmap packet filter: 1 filters":                                  true,
		"wg: [v2] [AbCdE] - Sending handshake initiation":                       true,
		"[v1] magicsock: derp route for [AbCdE] set to derp-4 (shared home)":    true,
		"magicsock: derp-4 does not know about peer [AbCdE], removing route":    false,
		"magicsock: disco: node [FgHiJ] d:0123456789abcdef now using 1.2.3.4:5": false,
		"control: NetInfo: NetInfo{varies=false ipv6=true}":                     false,
		"peer [v1x] is odd":                                                     false,
		"":                                                                      false,
	} {
		if got := verboseLine(line); got != want {
			t.Errorf("verboseLine(%q) = %v, want %v", line, got, want)
		}
	}
}
