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
OM_PORT=39103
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
    [ -n "${OM_PID:-}" ] && kill "$OM_PID" 2>/dev/null
    wait 2>/dev/null
}
trap cleanup EXIT

docker image inspect "$IMAGE" >/dev/null 2>&1 || fail "image $IMAGE missing"
for port in "$GW_PORT" "$MOCK_PORT" "$OTLP_PORT" "$OM_PORT"; do
    ss -ltn "sport = :$port" | grep -q LISTEN && fail "port $port already in use on the box"
done
mkdir -p "$BASE"

# --- the mock upstream: a well-formed streaming chunk sequence ending in a
# --- usage chunk (10 tokens total), so the span's cost comes from a measured
# --- usage and not from the meter's estimate.
cat >"$BASE/mock_upstream.py" <<'PY'
import json
import sys
import time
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
        text = ""
        for message in req.get("messages") or []:
            if message.get("role") == "user":
                text = str(message.get("content") or "").lower()
        if "slow" in text:
            # A stream that stays open: the dry client disconnects mid-stream.
            self.wfile.write(chunk({"role": "assistant", "content": "Hello "}))
            self.wfile.flush()
            time.sleep(1)
            self.wfile.write(chunk({"content": "world"}))
            self.wfile.flush()
            time.sleep(30)
        elif "no-usage" in text:
            # No usage chunk at all: the gateway must record an explicit estimate.
            self.wfile.write(chunk({"role": "assistant", "content": "Hello "}))
            self.wfile.write(chunk({"content": "world"}))
            self.wfile.write(b"data: [DONE]\n\n")
        else:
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

# --- the OpenMeter receiver: counts the CloudEvents the gateway posts to the
# --- settlement's meter store (test values only).
cat >"$BASE/openmeter_receiver.py" <<'PY'
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

OUT, PORT = sys.argv[1], int(sys.argv[2])


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        n = int(self.headers.get("content-length") or 0)
        body = self.rfile.read(n)
        if self.path == "/api/v1/events":
            with open(OUT, "a") as f:
                f.write(body.decode("utf-8", "replace") + "\n")
        self.send_response(204)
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
printf 'PORT=%s\nCONFIG_FILE_PATH=/config/config.yaml\nAI_GATEWAY_PLATFORM_TOKEN=%s\nOPENMETER_URL=http://127.0.0.1:%s\nOPENMETER_SOURCE=ai-gateway\n' \
    "$GW_PORT" "$TOKEN" "$OM_PORT" >"$BASE/test.env"
chmod 644 "$BASE/test.env"
: >"$BASE/received-attributes.txt"

python3 "$BASE/mock_upstream.py" "$MOCK_PORT" >"$BASE/mock.log" 2>&1 &
MOCK_PID=$!
python3 "$BASE/otlp_receiver.py" "$BASE/received-attributes.txt" "$OTLP_PORT" >"$BASE/receiver.log" 2>&1 &
RECV_PID=$!
: >"$BASE/openmeter-events.jsonl"
python3 "$BASE/openmeter_receiver.py" "$BASE/openmeter-events.jsonl" "$OM_PORT" >"$BASE/openmeter.log" 2>&1 &
OM_PID=$!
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

call_gateway() {
    local label=$1 content=$2 rid=$3 member=$4 max=$5
    local args=(-sS -o "$BASE/$label.txt" --max-time "$max"
        -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT"
        -H 'content-type: application/json')
    if [ "$rid" != "-" ]; then args+=(-H "x-request-id: $rid"); fi
    if [ "$member" != "-" ]; then args+=(-H "x-ptyktos-member: $member"); fi
    curl "${args[@]}" \
        -d "{\"model\":\"$UPSTREAM_KEY\",\"stream\":true,\"messages\":[{\"role\":\"user\",\"content\":\"$content\"}]}" \
        "http://127.0.0.1:$GW_PORT/api/v1/chat/completions" \
        || note "$label: client ended (expected for the disconnect shape)"
    note "$label: $(grep -c '^data:' "$BASE/$label.txt" 2>/dev/null || true) SSE data lines"
}

read_json() {
    curl -sS -o "$1" --max-time 10 \
        -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" \
        "http://127.0.0.1:$GW_PORT/api/v1/$2" || note "read $2 failed"
}

# The review shapes, in order:
#   usage + retry (same x-request-id)  -> one event, one charge
#   no usage chunk                    -> a labelled estimate, never a charge
#   two identical calls with NO id    -> two events, two charges (never content dedupe)
#   client disconnect mid-stream      -> an event appended, the estimate cleared
call_gateway usage-1 "usage" dry-A - 20
sleep 1
call_gateway usage-retry "usage" dry-A - 20
sleep 1
call_gateway no-usage "no-usage" dry-B - 20
sleep 1
call_gateway no-id-1 "usage" - - 20
sleep 1
call_gateway no-id-2 "usage" - - 20
sleep 2
read_json "$BASE/spend-after.json" spend
read_json "$BASE/estimates-after.json" spend/estimates

call_gateway disconnect "slow" dry-D - 6 &
DISCONNECT_PID=$!
sleep 3
read_json "$BASE/estimates-mid.json" spend/estimates
wait "$DISCONNECT_PID" 2>/dev/null
sleep 2
read_json "$BASE/spend-final.json" spend
read_json "$BASE/estimates-final.json" spend/estimates

note "waiting for the batch span exporter and the sink deliveries"
for _ in $(seq 1 30); do
    [ "$(wc -l <"$BASE/openmeter-events.jsonl")" -ge 5 ] && break
    sleep 2
done
sleep 2
docker stop aigw-spend-dry >/dev/null 2>&1
sleep 2

echo "--- /spend rows (the fold) ---"
python3 - "$BASE/spend-after.json" "$BASE/spend-final.json" <<'PY'
import json, sys
for label, path in (("after four calls", sys.argv[1]), ("final", sys.argv[2])):
    rows = json.load(open(path))
    print("%s: rows %d" % (label, len(rows)))
    for r in rows:
        print("  tenant=%s key=%s served=%s day=%s events=%s estimated_events=%s cost_cents=%s estimated_cents=%s" % (
            r.get("tenant"), r.get("key"), r.get("model"), r.get("day"), r.get("events"),
            r.get("estimated_events"), r.get("cost_cents"), r.get("estimated_cents")))
PY

echo "--- span attributes received (cost/tenant/model) ---"
sort -u "$BASE/received-attributes.txt" | sed 's/^/  /'

echo "--- the meter store (OpenMeter) received ---"
wc -l <"$BASE/openmeter-events.jsonl" | sed 's/^/  CloudEvents: /'

python3 - "$BASE/received-attributes.txt" <<'PY'
import sys
attrs = {}
for line in open(sys.argv[1]):
    k, _, v = line.strip().partition("=")
    attrs.setdefault(k, []).append(v)
cents = sorted(int(c) for c in attrs.get("gen_ai.usage.cost_estimate_cents", []))
usd = sorted(round(float(u) * 100) for u in attrs.get("gen_ai.usage.cost_usd", []))
if cents != usd:
    print("FAIL: span cost_usd values %s do not match cost_estimate_cents %s" % (usd, cents))
    sys.exit(1)
print("PASS: every span cost_usd is its cost_estimate_cents / 100: %s" % cents)
PY

python3 - "$BASE/spend-after.json" "$BASE/spend-final.json" "$BASE/estimates-mid.json" "$BASE/estimates-final.json" "$BASE/openmeter-events.jsonl" <<'PY'
import json, sys
after = json.load(open(sys.argv[1]))
final = json.load(open(sys.argv[2]))
mid = json.load(open(sys.argv[3]))
end = json.load(open(sys.argv[4]))
delivered = [json.loads(line) for line in open(sys.argv[5]) if line.strip()]
measured = [e for e in delivered if e.get("type") == "llm.tokens"]
estimated = [e for e in delivered if e.get("type") == "llm.tokens.estimated"]
failures = []
a = after[0] if after else {}
f = final[0] if final else {}
if not after:
    failures.append("no /spend row after the first calls")
else:
    if a.get("events") != 4:
        failures.append("events %s != 4 (the retry must not append; no-usage and the two no-id calls do)" % a.get("events"))
    if a.get("cost_cents") != 3:
        failures.append("cost_cents %s != 3 (three measured calls; the estimate is never charged)" % a.get("cost_cents"))
    if a.get("estimated_events") != 1:
        failures.append("estimated_events %s != 1" % a.get("estimated_events"))
    if not (a.get("estimated_cents") or 0) > 0:
        failures.append("the no-usage call is not labelled")
if len(measured) != 3:
    failures.append("delivered llm.tokens %d != 3 (the two identical no-id calls are two requests)" % len(measured))
if len(estimated) != 2:
    failures.append("delivered llm.tokens.estimated %d != 2 (no-usage + disconnect)" % len(estimated))
if any(e.get("data", {}).get("estimated") is not True for e in estimated):
    failures.append("an estimate on the estimate meter is not labelled estimated")
if any(e.get("data", {}).get("estimated") for e in measured):
    failures.append("an estimate reached the settlement meter")
if not final:
    failures.append("no /spend row at the end")
else:
    if f.get("events") != 5:
        failures.append("events %s != 5 (the disconnect appends)" % f.get("events"))
    if f.get("estimated_events") != 2:
        failures.append("estimated_events %s != 2" % f.get("estimated_events"))
if not mid:
    failures.append("no estimate row while the stream was open")
if any(not e.get("estimated") for e in mid):
    failures.append("an estimate row is not labelled estimated")
if end:
    failures.append("the estimate projection is not empty after the disconnect: %s" % end)
if failures:
    print("FAIL: " + "; ".join(failures))
    sys.exit(1)
print("PASS: shapes - retry deduped, no-id requests distinct, estimate delivered separately and uncharged, disconnect finalized")
PY
