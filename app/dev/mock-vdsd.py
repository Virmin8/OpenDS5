#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""A vdsd without hardware, to run the app against: mock-vdsd.py <socket>

With --log <file>, the companion commands it gets are written there.
"""

import json
import os
import socketserver
import sys

ADDRESS = "AA:BB:CC:DD:EE:01"
last = {"command": 0, "sequence": 0, "revision": 1}
bluetooth = {"mode": "vds", "auto": False, "idle_seconds": 300}
trace = {"input": False, "output": False}
log = open(sys.argv[3], "a", buffering=1) if sys.argv[2:3] == ["--log"] else None


def report(kind, fields):
    data = bytearray(64)
    data[0] = kind
    data[1:7] = MAGIC + bytes([1, 16])
    for offset, value in fields.items():
        size = 2 if offset in (11, 13, 17, 29) else 1
        data[offset:offset + size] = value.to_bytes(size, "little")
    return list(data)


MAGIC = b"DS5B"


def companion(request):
    if request["op"] != "get":
        data = request["report"]
        if log:
            log.write(" ".join(f"{byte:02x}" for byte in data) + "\n")
        last.update(command=data[7], sequence=data[8], revision=(last["revision"] + 1) & 0xFFFF)
        return {"OK": True}
    kind = request["report_id"][0]
    if kind == 1:
        fields = {7: 1, 8: 1, 9: 80, 12: 1, 13: 100, 15: 1, 17: last["revision"], 25: 1, 26: 6, 27: 3,
                  28: 0xFF, 29: 30, 49: 7, 57: 4}
    elif kind == 3:
        fields = {7: last["command"], 8: last["sequence"], 9: 0, 11: last["revision"]}
    else:
        fields = {}
    return {"OK": True, "report": report(kind, fields)}


def answer(request):
    command = request.get("command")
    if command == "companion":
        return [companion(request)]
    if command == "bluetooth":
        if request.get("op") == "set":
            bluetooth["mode"] = request.get("mode", bluetooth["mode"])
            if "auto" in request:
                bluetooth.update(auto=request["auto"] == "on", idle_seconds=int(request["idle_seconds"]))
        return [{"OK": True, "switching": False, "listening": True, "last_error": "", **bluetooth}]
    if command == "list":
        return [{"address": ADDRESS, "connected": True, "path": "/dev/hidraw9", "profile": "dualsense", "ports": [1]}]
    if command == "list-targets":
        return [{"address": ADDRESS, "name": "DualSense Wireless Controller", "online": True, "registered": True}]
    if command == "version":
        return [{"OK": True, "version": "mock"}]
    if command == "audio":
        return [{"OK": True, "ports": []}]
    if command == "log":
        if "trace" in request:
            trace[request["scope"]] = request["trace"] == "on"
        lines = [f"line {n} from {ADDRESS}" for n in range(5)]
        return [{"OK": True, "lines": lines, "trace_input": trace["input"], "trace_output": trace["output"]}]
    if command in ("attach", "detach"):
        return [{"OK": True}]
    return [{"OK": False, "error": f"unknown command {command}"}]


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        line = self.rfile.readline()
        if line.strip():
            for reply in answer(json.loads(line)):
                self.wfile.write((json.dumps(reply) + "\n").encode())


class Server(socketserver.ThreadingUnixStreamServer):
    daemon_threads = True


if __name__ == "__main__":
    if os.path.exists(sys.argv[1]):
        os.unlink(sys.argv[1])
    Server(sys.argv[1], Handler).serve_forever()
