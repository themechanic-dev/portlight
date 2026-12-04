#!/usr/bin/env python3
"""Call one Portlight tool the way Claude does, through portlight-mcp (tests, M6).

    python3 -I tools/mcp-try.py [--mcp PATH] [--png FILE] TOOL ['{"json": "arguments"}']

Starts the bridge, says hello (initialize), calls the tool, and while the answer is "waiting", asks again
with wait_for_request, as Claude would. Prints the text; an image goes to --png.
"""
import base64
import json
import re
import subprocess
import sys
import time


def main():
    args = sys.argv[1:]
    mcp, png = "/opt/portlight/portlight-mcp", None
    while args and args[0].startswith("--"):
        flag = args.pop(0)
        if flag == "--mcp":
            mcp = args.pop(0)
        elif flag == "--png":
            png = args.pop(0)
        else:
            sys.exit(f"unknown option {flag}")
    if not args:
        sys.exit(__doc__)
    tool = args[0]
    arguments = json.loads(args[1]) if len(args) > 1 else {}

    bridge = subprocess.Popen([mcp], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    ids = iter(range(1, 10**6))

    def ask(method, params=None):
        i = next(ids)
        bridge.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params or {}}) + "\n")
        bridge.stdin.flush()
        while True:
            line = bridge.stdout.readline()
            if not line:
                sys.exit("the bridge ended")
            m = json.loads(line)
            if m.get("id") == i:
                return m

    hello = ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "mcp-try", "version": "1"}})
    print(f"[{time.strftime('%H:%M:%S')}] server {hello['result']['serverInfo']}", flush=True)
    bridge.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
    bridge.stdin.flush()

    started = time.time()
    answer = ask("tools/call", {"name": tool, "arguments": arguments})
    while True:
        result = answer.get("result") or {}
        texts = [c.get("text", "") for c in result.get("content", []) if c.get("type") == "text"]
        waiting = texts and texts[0].startswith("waiting:")
        stamp = f"[{time.strftime('%H:%M:%S')} +{time.time() - started:.1f}s]"
        if not waiting:
            break
        print(f"{stamp} {texts[0][:300]}", flush=True)
        rid = int(re.search(r"request (\d+)", texts[0]).group(1))
        answer = ask("tools/call", {"name": "wait_for_request", "arguments": {"id": rid}})
    if "error" in answer:
        print(f"{stamp} JSON-RPC error: {answer['error']}", flush=True)
    for c in result.get("content", []):
        if c.get("type") == "text":
            print(f"{stamp} {'ERROR ' if result.get('isError') else ''}{c['text']}", flush=True)
        elif c.get("type") == "image":
            data = base64.b64decode(c["data"])
            if png:
                with open(png, "wb") as f:
                    f.write(data)
            print(f"{stamp} image {c.get('mimeType')} {len(data)} bytes{' -> ' + png if png else ''}", flush=True)
    bridge.stdin.close()
    bridge.wait(timeout=5)


if __name__ == "__main__":
    main()
