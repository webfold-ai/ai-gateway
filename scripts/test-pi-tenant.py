"""Exercise the real Pi CLI with a disposable provider and a loopback-only gateway."""

import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading

SCRIPTS = Path(__file__).resolve().parent
OLD, NEW = "x-ptyktos-tenant", "x-webfold-tenant"
MODEL = "fixture-echo"
TENANT = "fixture-tenant"
TOKEN = "synthetic-fixture-only"


class Gateway(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        payload = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        old = self.headers.get_all(OLD, [])
        new = self.headers.get_all(NEW, [])
        valid_request = (
            self.path == "/api/v1/chat/completions"
            and self.headers.get_all("Authorization") == [f"Bearer {TOKEN}"]
            and payload["model"] == MODEL
        )
        status = 200 if valid_request and not old and new == [TENANT] else 401
        self.server.calls.append((valid_request, old, new, status))
        self.send_response(status)
        if status != 200:
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"invalid tenant"}}')
            return
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for delta, finish in [({"role": "assistant", "content": "fixture-ok"}, None), ({}, "stop")]:
            chunk = {
                "id": "fixture",
                "object": "chat.completion.chunk",
                "created": 1,
                "model": MODEL,
                "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
            }
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")


def probe(home, server, stage, current):
    server.calls = []
    result = subprocess.run(
        ["pi", "--offline", "--no-session", "--no-tools", "--no-skills",
         "--no-prompt-templates", "--no-themes", "--provider", "ai-gateway",
         "--model", MODEL, "-p", "Return fixture-ok."],
        cwd=home, timeout=45, capture_output=True,
        env={
            "HOME": str(home),
            "PATH": os.environ["PATH"],
            "PI_CODING_AGENT_DIR": str(home / ".pi/agent"),
            "AI_GATEWAY_URL": f"http://127.0.0.1:{server.server_port}/api/v1",
            "AI_GATEWAY_TOKEN": TOKEN,
            "AI_GATEWAY_TENANT": TENANT,
            "AI_GATEWAY_MODELS": MODEL,
        },
    )
    expected = (True, [], [TENANT], 200) if current else (True, [TENANT], [], 401)
    if server.calls != [expected] or (result.returncode == 0) != current:
        raise AssertionError(f"{stage} unexpected request count {len(server.calls)}, Pi exit {result.returncode}")
    if current and b"fixture-ok" not in result.stdout:
        raise AssertionError("Pi did not consume the mock response")
    print(f"{stage} one {'current' if current else 'retired'} header, HTTP {expected[-1]}, Pi exit {result.returncode}")


def exercise(home, server):
    provider = home / ".pi/agent/extensions/aigw/index.ts"
    provider.parent.mkdir(parents=True)
    custom = b"// Locally customized provider.\n" + (SCRIPTS.parent / "examples/pi-provider.ts").read_bytes()
    current = custom.replace(b"8_000", b"7_000")
    legacy = current.replace(NEW.encode(), OLD.encode())
    provider.write_bytes(legacy)
    provider.chmod(0o640)
    before = hashlib.sha256(legacy).hexdigest()
    after = hashlib.sha256(current).hexdigest()

    def change(action, expected, first=before, second=after, success=True):
        result = subprocess.run(
            [sys.executable, SCRIPTS / "migrate-pi-tenant.py", action, provider, first, second],
            capture_output=True, timeout=10,
        )
        if (result.returncode == 0) != success or provider.read_bytes() != expected:
            raise AssertionError(f"unexpected migration result for {action}")
        if provider.stat().st_mode & 0o777 != 0o640:
            raise AssertionError("provider mode changed")

    probe(home, server, "before", False)
    change("apply", legacy, first="0" * 64, success=False)
    change("apply", legacy, second="0" * 64, success=False)
    change("apply", current)
    change("apply", current, success=False)
    probe(home, server, "after", True)
    change("rollback", current, second="0" * 64, success=False)
    change("rollback", legacy)
    probe(home, server, "rollback", False)
    print("digest refusals, exact customized bytes and file mode verified")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory, ThreadingHTTPServer(("127.0.0.1", 0), Gateway) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        try:
            exercise(Path(directory), server)
        finally:
            server.shutdown()
            worker.join()
