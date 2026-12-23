#!/usr/bin/env python3
"""Local mock of the Altare server contract for Labs 联调 (no real server).

Contract: GET /api/status | /api/logs | /api/files,
POST /api/control {"action": "start"|"stop"|"restart"}, Bearer token.
Every payload carries mode="simulated" so the Labs panel labels it 模拟数据
and never reports real success. Wrong/missing token -> 401 (锁门).

Usage: MOCK_TOKEN=<dummy> python3 scripts/mock-altare-server.py [port]
Then in Labs 服务器面板: 名称 baxter, 地址 http://127.0.0.1:<port>,
令牌填同一个 dummy, 点「一键联调」.
"""
import json
import os
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer

TOKEN = os.environ.get("MOCK_TOKEN", "mock-dummy-token")
STATE = {"service": "running", "actions": []}


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):  # keep evidence output clean
        sys.stderr.write("%s %s\n" % (self.command, self.path))

    def _send(self, code, payload):
        body = json.dumps(payload, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _authorized(self):
        return self.headers.get("Authorization", "") == f"Bearer {TOKEN}"

    def do_GET(self):
        if not self._authorized():
            return self._send(401, {"error": "unauthorized"})
        path = self.path.split("?")[0]
        if path == "/api/status":
            return self._send(200, {
                "mode": "simulated", "server": "baxter",
                "service": STATE["service"],
                "resources": {"cpuPercent": 12, "memPercent": 41, "diskPercent": 57},
                "desktop": {"ready": False},
                "snapshot": {"slots": [], "lastManualAt": None, "autoDaily": False},
            })
        if path == "/api/logs":
            return self._send(200, {"mode": "simulated", "lines": [
                "[mock] service heartbeat ok", "[mock] no real server behind this",
            ]})
        if path == "/api/files":
            return self._send(200, {"mode": "simulated", "files": [
                {"name": "mock-readme.txt", "size": 42},
            ]})
        return self._send(404, {"error": "not found"})

    def do_POST(self):
        if not self._authorized():
            return self._send(401, {"error": "unauthorized"})
        if self.path.split("?")[0] != "/api/control":
            return self._send(404, {"error": "not found"})
        length = int(self.headers.get("Content-Length") or 0)
        try:
            action = json.loads(self.rfile.read(length) or b"{}").get("action")
        except Exception:
            action = None
        if action not in ("start", "stop", "restart"):
            return self._send(400, {"error": "action must be start|stop|restart"})
        STATE["service"] = "stopped" if action == "stop" else "running"
        STATE["actions"].append(action)
        return self._send(200, {"mode": "simulated", "action": action,
                                "service": STATE["service"]})


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 18765
    print(f"mock altare on http://127.0.0.1:{port} (mode=simulated)", flush=True)
    HTTPServer(("127.0.0.1", port), Handler).serve_forever()
