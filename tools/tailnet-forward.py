#!/usr/bin/env python3
"""Dev tool: join the tailnet through libpltsnet as a temporary (ephemeral)
device and forward a local port to an agent on it, so plain TCP test clients
can reach the agent the way the app will.

  tailnet-forward.py --lib libpltsnet.so --dir STATE --peer portlight-test-agent

Writes STATE/sign-in-url while a sign-in is needed and STATE/local-port once
forwarding. Logs the peer's path (direct or relay) every few seconds. Leaves
the tailnet when STATE/stop appears, or on SIGTERM/SIGINT.
"""

import argparse
import ctypes
import json
import os
import signal
import time


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--lib", required=True, help="path of libpltsnet.so")
    ap.add_argument("--dir", required=True, help="state folder of this temporary device")
    ap.add_argument("--hostname", default="portlight-test-viewer")
    ap.add_argument("--peer", required=True, help="tailnet name of the agent")
    ap.add_argument("--port", type=int, default=3389, help="the agent's tailnet port")
    a = ap.parse_args()
    os.makedirs(a.dir, mode=0o700, exist_ok=True)

    lib = ctypes.CDLL(a.lib)
    for name in ("PlStart", "PlStatus", "PlForwardToTailnet", "PlLogout"):
        getattr(lib, name).restype = ctypes.c_void_p
    lib.PlStart.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int]
    lib.PlForwardToTailnet.argtypes = [ctypes.c_char_p]
    lib.PlFree.argtypes = [ctypes.c_void_p]

    def call(fn, *args):
        p = fn(*args)
        try:
            return json.loads(ctypes.string_at(p).decode())
        finally:
            lib.PlFree(p)

    def log(msg) -> None:
        print(f"[tailnet-forward] {time.strftime('%H:%M:%S')} {msg}", flush=True)

    stop = {"now": False}

    def on_signal(*_):
        stop["now"] = True

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)

    log(call(lib.PlStart, a.hostname.encode(), a.dir.encode(), 1))
    url_file = os.path.join(a.dir, "sign-in-url")
    stop_file = os.path.join(a.dir, "stop")
    said_url, forwarding, last_path_log = "", False, 0.0
    try:
        while not stop["now"] and not os.path.exists(stop_file):
            st = call(lib.PlStatus)
            state = st.get("state")
            if state == "NeedsLogin" and st.get("auth_url") and st["auth_url"] != said_url:
                said_url = st["auth_url"]
                with open(url_file, "w") as f:
                    f.write(said_url + "\n")
                log(f"sign in needed: see {url_file}")
            if state == "Running":
                if os.path.exists(url_file):
                    os.remove(url_file)
                peer = next((p for p in st.get("peers", []) if p.get("name") == a.peer), None)
                if peer and not forwarding and peer.get("online"):
                    ip = next((i for i in peer.get("ips", []) if ":" not in i), None)
                    if ip:
                        r = call(lib.PlForwardToTailnet, f"{ip}:{a.port}".encode())
                        log(f"forward to {a.peer}:{a.port}: {r}")
                        if r.get("ok"):
                            forwarding = True
                            with open(os.path.join(a.dir, "local-port"), "w") as f:
                                f.write(f"{r['local_port']}\n")
                if peer and time.monotonic() - last_path_log > 5:
                    last_path_log = time.monotonic()
                    path = "direct" if peer.get("direct") else f"relay {peer.get('relay') or '?'}"
                    log(f"{a.peer}: online={peer.get('online')} path={path}")
            time.sleep(0.5)
    finally:
        log(f"leaving the tailnet: {call(lib.PlLogout)}")


if __name__ == "__main__":
    main()
