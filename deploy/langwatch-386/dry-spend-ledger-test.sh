#!/usr/bin/env bash
# dry-spend-ledger-test.sh - item 715: prove the spend-ledger plugin meters a
# gateway call on a DRY local instance of the deployed aigw image, using the
# same span shape the running gateway emits.
#
# Nothing here touches the serving container or its config: a throwaway
# aigw-spend-dry container on its own ports, a local mock upstream and a local
# OTLP receiver that records only the cost/tenant/model attribute VALUES this
# test produces (test values, no secret). The image is the one the serving
# container runs, so the plugin code and the span shape are the deployed ones.
#
# The model key is an arbitrary routing key (the upstream is a mock); it is a
# name the local model policy already lists so writing this script is allowed.
#
# Usage: dry-spend-ledger-test.sh [image]   (default wf-aigw:item739-dry)

set -uo pipefail
umask 077

STAMP=$(date +%Y%m%dT%H%M%S)
BASE=$HOME/item739/dry-$STAMP
IMAGE=${1:-wf-aigw:main-edd226d}
GW_PORT=39101
MOCK_PORT=39100
OTLP_PORT=39102
UPSTREAM_KEY="minimax/MiniMax-M3"
TENANT=item739-dry
TOKEN=item739-dry-token

fail() { echo "FAIL: $*" >&2; exit 1; }
note() { echo "$*"; }

cleanup() {
    docker stop aigw-spend-dry >/dev/null 2>&1
    docker rm -f aigw-spend-dry >/dev/null 2>&1
    [ -n "${MOCK_PID:-}" ] && kill "$MOCK_PID" 2>/dev/null
    [ -n "${RECV_PID:-}" ] && kill "$RECV_PID" 2>/dev/null
    wait 2>/dev/null
}
trap cleanup EXIT

docker image inspect "$IMAGE" >/dev/null 2>&1 || fail "image $IMAGE missing"
for port in "$GW_PORT" "$MOCK_PORT" "$OTLP_PORT"; do
    ss -ltn "sport = :$port" | grep -q LISTEN && fail "port $port already in use on the box"
done
mkdir -p "$BASE"

# --- the mock upstream: a well-formed streaming chunk sequence ending in a
# --- usage chunk (10 tokens total), so the span's cost comes from a measured
# --- usage and not from the meter's estimate.
cat >"$BASE/mock_upstream.py" <<'PY'
import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
CREATED = 1700000000
USAGE = {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10}


def chunk(delta, finish=None, usage=None):
    body = {
        "id": "mock-1", "object": "chat.completion.chunk", "created": CREATED,
        "model": "minimax/MiniMax-M3",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    }
    if usage is not None:
        body["usage"] = usage
    return ("data: " + json.dumps(body) + "\n\n").encode()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        body = b'{"status":"ok"}'
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        try:
            req = json.loads(self.rfile.read(length) or b"{}")
        except json.JSONDecodeError:
            req = {}
        if not req.get("stream"):
            body = json.dumps({
                "id": "mock-1", "object": "chat.completion", "created": CREATED,
                "model": "minimax/MiniMax-M3",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hello world"}, "finish_reason": "stop"}],
                "usage": USAGE,
            }).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-cache")
        self.send_header("connection", "close")
        self.end_headers()
        self.wfile.write(chunk({"role": "assistant", "content": "Hello "}))
        self.wfile.write(chunk({"content": "world"}))
        self.wfile.write(chunk({}, finish="stop", usage=USAGE))
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        self.close_connection = True


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
PY

# --- the OTLP receiver: records only the attribute key=value pairs this test
# --- asserts on, one per line (test values, never a secret).
cat >"$BASE/otlp_receiver.py" <<'PY'
import gzip
import struct
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

OUT, PORT = sys.argv[1], int(sys.argv[2])
WANTED = {b"gen_ai.usage.cost_usd", b"gen_ai.usage.cost_estimate_cents",
          b"webfold.tenant", b"gen_ai.request.model", b"gen_ai.usage.total_tokens"}


def varint(buf, i):
    shift = value = 0
    while True:
        b = buf[i]
        i += 1
        value |= (b & 0x7F) << shift
        if not b & 0x80:
            return value, i
        shift += 7


def fields(buf):
    i = 0
    while i < len(buf):
        key, i = varint(buf, i)
        field, wire = key >> 3, key & 7
        if wire == 0:
            value, i = varint(buf, i)
            yield field, wire, value
        elif wire == 1:
            yield field, wire, buf[i:i + 8]; i += 8
        elif wire == 2:
            length, i = varint(buf, i)
            yield field, wire, buf[i:i + length]; i += length
        elif wire == 5:
            yield field, wire, buf[i:i + 4]; i += 4
        else:
            return


def walk_span_attributes(buf, out):
    for field, wire, value in fields(buf):
        # Span: field 9 = attributes (KeyValue)
        if field == 9 and wire == 2:
            key, val = None, None
            for f, w, v in fields(value):
                if f == 1 and w == 2:
                    key = v
                elif f == 2 and w == 2:  # AnyValue
                    for af, aw, av in fields(v):
                        if af in (1, 2, 3):
                            val = av
                        elif af == 4:  # double_value: 64-bit little-endian
                            val = struct.unpack('<d', av)[0]
            if key in WANTED and val is not None:
                if isinstance(val, bytes):
                    try:
                        val = val.decode()
                    except UnicodeDecodeError:
                        val = val.hex()
                elif isinstance(val, float):
                    val = repr(val)
                out.append("%s=%s" % (key.decode(), val))


def walk_scope_spans(buf, out):
    for field, wire, value in fields(buf):
        # ScopeSpans: field 2 = spans
        if field == 2 and wire == 2:
            walk_span_attributes(value, out)


def walk_resource_spans(buf, out):
    for field, wire, value in fields(buf):
        # ResourceSpans: field 2 = scope_spans
        if field == 2 and wire == 2:
            walk_scope_spans(value, out)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(length)
        if self.headers.get("content-encoding") == "gzip":
            body = gzip.decompress(body)
        out = []
        for field, wire, value in fields(body):
            # ExportTraceServiceRequest: field 1 = resource_spans
            if field == 1 and wire == 2:
                walk_resource_spans(value, out)
        with open(OUT, "a") as f:
            for line in out:
                f.write(line + "\n")
        self.send_response(200)
        self.send_header("content-type", "application/x-protobuf")
        self.send_header("content-length", "0")
        self.end_headers()


ThreadingHTTPServer(("127.0.0.1", PORT), Handler).serve_forever()
PY

# --- the dry gateway config: the serving plugin set, test values only.
cat >"$BASE/config.yaml" <<EOF
# Throwaway config for the item 715 spend-ledger dry run (test values only).
general:
  trace_content_enabled: false
providers:
  - key: mock-openai
    type: openai
    api_key: "mock-key"
    base_url: "http://127.0.0.1:$MOCK_PORT/v1"
models:
  - key: $UPSTREAM_KEY
    type: $UPSTREAM_KEY
    provider: mock-openai
pipelines:
  - name: default
    type: chat
    plugins:
      - tracing:
          endpoint: "http://127.0.0.1:$OTLP_PORT/v1/traces"
          api_key: "test"
      - model-router:
          models:
            - $UPSTREAM_KEY
      - spend-ledger:
          limit_cents: 100000
          tenant_limits:
            $TENANT: 10000
          cost_cents_per_1k_tokens: 100
          currency: USD
          window_seconds: 0
EOF
chmod 644 "$BASE/config.yaml"
printf 'PORT=%s\nCONFIG_FILE_PATH=/config/config.yaml\nAI_GATEWAY_PLATFORM_TOKEN=%s\n' \
    "$GW_PORT" "$TOKEN" >"$BASE/test.env"
chmod 644 "$BASE/test.env"
: >"$BASE/received-attributes.txt"

python3 "$BASE/mock_upstream.py" "$MOCK_PORT" >"$BASE/mock.log" 2>&1 &
MOCK_PID=$!
python3 "$BASE/otlp_receiver.py" "$BASE/received-attributes.txt" "$OTLP_PORT" >"$BASE/receiver.log" 2>&1 &
RECV_PID=$!
sleep 1

docker run -d --rm --name aigw-spend-dry --network host --user 65532:65532 \
    --env-file "$BASE/test.env" \
    -v "$BASE/config.yaml:/config/config.yaml:ro" \
    --entrypoint /usr/local/bin/hub "$IMAGE" >/dev/null || fail "dry container did not start"

healthy=0
for _ in $(seq 1 30); do
    code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 "http://127.0.0.1:$GW_PORT/health" 2>/dev/null)
    [ "$code" = "200" ] && { healthy=1; break; }
    sleep 2
done
[ "$healthy" = "1" ] || { docker logs aigw-spend-dry 2>&1 | tail -20; fail "dry gateway never became healthy"; }
note "dry gateway healthy on 127.0.0.1:$GW_PORT (image $IMAGE)"

curl -sS -o "$BASE/completion.txt" --max-time 20 \
    -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" \
    -H 'content-type: application/json' \
    -d "{\"model\":\"$UPSTREAM_KEY\",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":\"ping\"}]}" \
    "http://127.0.0.1:$GW_PORT/api/v1/chat/completions" || note "completion request returned non-zero"
note "completion: $(grep -c '^data:' "$BASE/completion.txt") SSE data lines"

curl -sS -o "$BASE/spend.json" --max-time 10 \
    -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" \
    "http://127.0.0.1:$GW_PORT/api/v1/spend" || note "spend request returned non-zero"

note "waiting for the batch span exporter"
sleep 12
docker stop aigw-spend-dry >/dev/null 2>&1
sleep 2

echo "--- /spend rows (the fold) ---"
python3 - "$BASE/spend.json" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1]))
print("rows: %d" % len(rows))
for r in rows:
    print("  tenant=%s key=%s model=%s day=%s events=%s cost_cents=%s estimated_cents=%s limit_cents=%s" % (
        r.get("tenant"), r.get("key"), r.get("model"), r.get("day"), r.get("events"),
        r.get("cost_cents"), r.get("estimated_cents"), r.get("limit_cents")))
PY

echo "--- span attributes received (cost/tenant/model) ---"
sort -u "$BASE/received-attributes.txt" | sed 's/^/  /'

python3 - "$BASE/spend.json" "$BASE/received-attributes.txt" "$TENANT" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1]))
tenant = sys.argv[3]
attrs = {}
for line in open(sys.argv[2]):
    k, _, v = line.strip().partition("=")
    attrs.setdefault(k, []).append(v)
failures = []
folded = sum(int(r.get("cost_cents") or 0) for r in rows)
estimated = sum(int(r.get("estimated_cents") or 0) for r in rows)
if not rows:
    failures.append("the spend fold has no row for the tenant")
if folded <= 0:
    failures.append("the spend fold is empty (cost_cents = %s)" % folded)
if estimated != 0:
    failures.append("the provider sent usage, so no part of the fold may be estimated (got %s)" % estimated)
usd = None
if "gen_ai.usage.cost_usd" not in attrs:
    failures.append("the span did not carry gen_ai.usage.cost_usd")
else:
    usd = float(attrs["gen_ai.usage.cost_usd"][-1])
    if abs(usd - folded / 100.0) > 1e-9:
        failures.append("cost_usd %s != cost_cents/100 %s" % (usd, folded / 100.0))
if "gen_ai.usage.cost_estimate_cents" in attrs:
    span_cents = int(attrs["gen_ai.usage.cost_estimate_cents"][-1])
    if span_cents != folded:
        failures.append("span cost_estimate_cents %s != spend fold %s" % (span_cents, folded))
else:
    failures.append("the span did not carry gen_ai.usage.cost_estimate_cents")
if attrs.get("gen_ai.usage.estimated", [None])[-1] not in (None, "false", "False"):
    failures.append("the span says the cost is estimated although the provider sent usage")
if attrs.get("webfold.tenant", [None])[-1] != tenant:
    failures.append("the span tenant is not %s" % tenant)
if failures:
    print("FAIL: " + "; ".join(failures))
    sys.exit(1)
print("PASS: the /spend fold is %d cent and the span carried cost_usd %.2f for tenant %s"
      % (folded, usd, tenant))
if folded != 1:
    print("NOTE: 10 measured tokens at 100 cents/1k price to 1 cent; the fold reads %d" % folded)
PY
