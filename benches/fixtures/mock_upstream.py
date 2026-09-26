#!/usr/bin/env python3
"""Dependency-free OpenAI-compatible mock upstream for the gateway-bench harness.

Implements POST /v1/chat/completions (streaming + non-streaming) with a fixed,
configurable latency and deterministic output, so gateway overhead (cache,
routing, TTFT, fault handling) is measured in isolation from real-provider
network variance. Not a general-purpose OpenAI mock -- only the fields this
benchmark's fixtures exercise.

Env vars:
  MOCK_LATENCY_MS   fixed per-request latency before responding (default 20)
  MOCK_FAULT_RATE   fraction of requests (0.0-1.0) answered with HTTP 503 (default 0.0)
  MOCK_PORT         listen port (default 9000)
"""
import json
import os
import random
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LATENCY_S = float(os.environ.get("MOCK_LATENCY_MS", "20")) / 1000.0
FAULT_RATE = float(os.environ.get("MOCK_FAULT_RATE", "0.0"))
PORT = int(os.environ.get("MOCK_PORT", "9000"))

FIXED_COMPLETION = "This is a deterministic mock completion used for gateway benchmarking."
FIXED_TOKENS = FIXED_COMPLETION.split()


def chat_completion_body(model: str, stream: bool) -> dict:
    return {
        "id": "mock-chatcmpl-0",
        "object": "chat.completion",
        "model": model,
        "choices": [
            {
                "index": 0,
                "message": {"role": "assistant", "content": FIXED_COMPLETION},
                "finish_reason": "stop",
            }
        ],
        "usage": {"prompt_tokens": 8, "completion_tokens": len(FIXED_TOKENS), "total_tokens": 8 + len(FIXED_TOKENS)},
    }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass  # keep benchmark output clean; real errors still raise

    def do_GET(self):
        if self.path == "/health":
            body = b'{"status":"ok"}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(404)
        self.end_headers()

    def do_POST(self):
        if self.path not in ("/v1/chat/completions", "/chat/completions"):
            self.send_response(404)
            self.end_headers()
            return

        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length else b"{}"
        try:
            req = json.loads(raw or b"{}")
        except json.JSONDecodeError:
            req = {}

        time.sleep(LATENCY_S)

        if FAULT_RATE > 0.0 and random.random() < FAULT_RATE:
            self.send_response(503)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(b'{"error":{"message":"mock upstream fault injection","type":"server_error"}}')
            return

        model = req.get("model", "mock-model")
        stream = bool(req.get("stream", False))

        if not stream:
            body = json.dumps(chat_completion_body(model, stream)).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return

        # SSE streaming: one chunk per token, [DONE] sentinel at the end.
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Transfer-Encoding", "chunked")
        self.end_headers()

        def write_chunk(data: bytes):
            self.wfile.write(b"%x\r\n" % len(data))
            self.wfile.write(data)
            self.wfile.write(b"\r\n")

        for i, token in enumerate(FIXED_TOKENS):
            delta = {
                "id": "mock-chatcmpl-0",
                "object": "chat.completion.chunk",
                "model": model,
                "choices": [{"index": 0, "delta": {"content": token + " "}, "finish_reason": None}],
            }
            write_chunk(("data: " + json.dumps(delta) + "\n\n").encode())
        write_chunk(b"data: [DONE]\n\n")
        write_chunk(b"")  # terminate chunked encoding


def main():
    server = ThreadingHTTPServer(("0.0.0.0", PORT), Handler)
    print(f"mock_upstream listening on :{PORT} (latency={LATENCY_S*1000:.0f}ms, fault_rate={FAULT_RATE})")
    server.serve_forever()


if __name__ == "__main__":
    main()
