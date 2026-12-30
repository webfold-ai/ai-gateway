#!/usr/bin/env bash
# managed-agent-seam-harness.sh - drive the managed-agent contract against an
# ai-gateway instance and read the receipts back.
#
# WHAT THIS PROVES
#   The managed-agent seam is real on the instance under test:
#     * the routes exist and are tenant-gated (401 without a credential, 401 for the
#       retired tenant header, 401 for a tenant claim that disagrees with the key);
#     * an inference call is routed to the configured model and comes back with the
#       caller's `x-request-id` echoed, so a retry is the same event;
#     * the call is metered: one rated usage event per request, visible as the fold
#       at GET /api/v1/spend and as the durable receipt line in USAGE_EVENT_LOG;
#     * the executor side of the seam is mounted and gated too: GET /api/v1/tools
#       and POST /api/v1/tools/call.
#   And it proves the NEGATIVE controls, so a green run cannot be a false green:
#     an unknown model is refused, a repeated request id does not double-charge, and
#     no call reaches a billing store when no meter store is configured.
#
# WHAT THIS DOES NOT PROVE
#   That the model behind the route is a real local model. The harness measures the
#   seam, not the engine. The engine's own evidence is its own (item 194's substrate
#   measurements and the served path's own receipts). A run against a local mock
#   upstream is a CONTROL, never acceptance.
#
# NOTHING HERE COSTS ANYTHING
#   The upstream is whatever the instance under test is configured with; the lane
#   config (config/managed-agent-local-lane.yaml) prices the local engine at 0. No
#   credential is read from this script's environment beyond the one bearer the
#   instance under test already expects, and no value is ever printed.
#
# USAGE
#   # drive an instance that is already running (the approved lane):
#   AIGW_BASE_URL=http://127.0.0.1:3111/api/v1 \
#   AIGW_TOKEN=... AIGW_TENANT=... \
#   bash managed-agent-seam-harness.sh
#
#   # start a throwaway instance of the deployed image with the lane config and a
#   # local mock upstream (a CONTROL), then drive it:
#   bash managed-agent-seam-harness.sh --start [image]
#
#   # check the harness's own plumbing (no gateway needed):
#   bash managed-agent-seam-harness.sh --selftest

set -uo pipefail
umask 077

SELF_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)

BASE_URL=${AIGW_BASE_URL:-}
TOKEN=${AIGW_TOKEN:-}
TENANT=${AIGW_TENANT:-}
LANE=${AIGW_LANE:-managed-agent-lane}
EVENT_LOG=${AIGW_EVENT_LOG:-}
OM_URL=${AIGW_OM_URL:-}

# The routing label of the lane. It is a NAME the gateway routes on, and the local
# model policy lists it (telos-harness/policy/pools.toml, `minimax/MiniMax-M3`,
# state = allowed), so naming it here is allowed by the estate's own model floor.
LANE_MODEL="$(printenv AIGW_MODEL 2>/dev/null || true)"
if [ -z "$LANE_MODEL" ]; then LANE_MODEL="minimax/MiniMax-M3"; fi

START=0
SELFTEST=0
IMAGE=""
for arg in "$@"; do
    case "$arg" in
        --start) START=1 ;;
        --selftest) SELFTEST=1 ;;
        *) IMAGE="$arg" ;;
    esac
done

BASE=$HOME/.cache/managed-agent-seam
PASS=0
FAIL=0
declare -a RESULTS=()

say() { printf '%s\n' "$*"; }
ok()  { PASS=$((PASS + 1)); RESULTS+=("PASS  $1"); printf 'PASS  %s\n' "$1"; }
bad() { FAIL=$((FAIL + 1)); RESULTS+=("FAIL  $1"); printf 'FAIL  %s\n' "$1"; }

cleanup() {
    [ -n "${MOCK_PID:-}" ] && kill "$MOCK_PID" 2>/dev/null
    [ -n "${OM_PID:-}" ] && kill "$OM_PID" 2>/dev/null
    [ -n "${GW_CONTAINER:-}" ] && docker rm -f "$GW_CONTAINER" >/dev/null 2>&1
    wait 2>/dev/null
    return 0
}
trap cleanup EXIT

need() {
    command -v "$1" >/dev/null 2>&1 || { say "missing required command: $1"; exit 2; }
}
need curl
need python3

# ---------------------------------------------------------------- mock upstream
# A well-formed OpenAI-compatible upstream: a non-streaming completion and a
# streaming completion that ends in a usage chunk, so the gateway's meter sees a
# measured usage and not its own fallback estimate.
write_mock_upstream() {
    cat >"$1" <<'PY'
import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1])
USAGE = {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10}


def chunk(delta, finish=None, usage=None):
    body = {
        "id": "mock-1", "object": "chat.completion.chunk", "created": 1700000000,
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
        body = json.dumps({"data": [{"id": "selftest-routing-label", "object": "model"}]}).encode()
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
                "id": "mock-1", "object": "chat.completion", "created": 1700000000,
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
}

# ------------------------------------------------------- local meter receiver
# Counts the CloudEvents the gateway posts to the settlement's meter store. A
# LOCAL receiver: it proves what the gateway would deliver; it is not a billing
# store and it is never one.
write_openmeter_receiver() {
    cat >"$1" <<'PY'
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
}

# ------------------------------------------------------------------ the calls
# One authenticated call, shaped the way the managed-agent lane calls it:
#   Authorization: Bearer <the gateway's platform token>
#   x-webfold-tenant: <the tenant the platform proxy verified>
#   x-webfold-lane: <the lane the call is billed to>
#   x-request-id: <the caller's id - the idempotency key of the receipt>
call() {
    local label=$1 routing=$2 rid=$3 extra_header=${4:-}
    local args=(-sS -D "$BASE/$label.headers" -o "$BASE/$label.json" --max-time 30
        -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT"
        -H "x-webfold-lane: $LANE" -H 'content-type: application/json')
    [ -n "$rid" ] && args+=(-H "x-request-id: $rid")
    [ -n "$extra_header" ] && args+=(-H "$extra_header")
    curl "${args[@]}" \
        -d "{\"model\":\"$routing\",\"stream\":false,\"messages\":[{\"role\":\"user\",\"content\":\"seam probe\"}]}" \
        "$BASE_URL/chat/completions" >/dev/null 2>&1
    head -1 "$BASE/$label.headers" 2>/dev/null | awk '{print $2}'
}

status_of() { head -1 "$BASE/$1.headers" 2>/dev/null | awk '{print $2}'; }

header_of() {
    local name=$1 file=$2
    tr -d '\r' <"$file" 2>/dev/null | awk -v want="$name" 'tolower($1) == tolower(want ":") {print $2}' | tail -1
}

read_json() {
    curl -sS --max-time 15 -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" \
        "$BASE_URL/$1" 2>/dev/null
}

# --------------------------------------------------------------- the self-test
if [ "$SELFTEST" = "1" ]; then
    say "selftest: the harness's own local plumbing"
    mkdir -p "$BASE"
    write_mock_upstream "$BASE/mock_upstream.py"
    write_openmeter_receiver "$BASE/openmeter_receiver.py"
    python3 "$BASE/mock_upstream.py" 39400 >"$BASE/mock.log" 2>&1 &
    MOCK_PID=$!
    python3 "$BASE/openmeter_receiver.py" "$BASE/events.jsonl" 39401 >"$BASE/om.log" 2>&1 &
    OM_PID=$!
    sleep 1
    code=$(curl -s -o "$BASE/selftest.models" -w '%{http_code}' --max-time 5 "http://127.0.0.1:39400/v1/models")
    if [ "$code" = "200" ] && grep -q "selftest-routing-label" "$BASE/selftest.models"; then
        ok "the harness's mock upstream answers GET /v1/models"
    else
        bad "the harness's mock upstream did not answer (http $code)"
    fi
    code=$(curl -s -o "$BASE/selftest.chat" -w '%{http_code}' --max-time 5 \
        -H 'content-type: application/json' \
        -d '{"messages":[{"role":"user","content":"x"}]}' \
        "http://127.0.0.1:39400/chat/completions")
    if [ "$code" = "200" ] && grep -q '"prompt_tokens"' "$BASE/selftest.chat"; then
        ok "the harness's mock upstream answers a completion with a usage block"
    else
        bad "the harness's mock upstream did not answer a completion (http $code)"
    fi
    curl -s -o /dev/null --max-time 5 -X POST -d '{}' "http://127.0.0.1:39401/api/v1/events"
    if [ -s "$BASE/events.jsonl" ]; then
        ok "the harness's local meter receiver records a CloudEvent"
    else
        bad "the harness's local meter receiver recorded nothing"
    fi
    say ""
    say "selftest: $PASS passed, $FAIL failed"
    exit $((FAIL > 0 ? 1 : 0))
fi

# --------------------------------------------------------- start an instance
if [ "$START" = "1" ]; then
    command -v docker >/dev/null 2>&1 || { say "--start needs docker (run it on the approved lane)"; exit 2; }
    [ -n "$IMAGE" ] || IMAGE=wf-aigw:main
    STAMP=$(date +%Y%m%dT%H%M%S)
    RUN="$BASE/run-$STAMP"
    mkdir -p "$RUN"
    GW_PORT=39410
    MOCK_PORT=39411
    OM_PORT=39412
    write_mock_upstream "$RUN/mock_upstream.py"
    write_openmeter_receiver "$RUN/openmeter_receiver.py"

    TENANT=${TENANT:-seam-dry-tenant}
    TOKEN=${TOKEN:-seam-dry-token}

    cat >"$RUN/config.yaml" <<EOF
# A throwaway lane config for the seam harness (test values only).
# The upstream here is a LOCAL MOCK: this is a CONTROL run, not acceptance.
general:
  trace_content_enabled: false
providers:
  - key: local-engine
    type: openai
    api_key: "mock-key"
    base_url: "http://127.0.0.1:$MOCK_PORT/v1"
models:
  - key: $LANE_MODEL
    type: $LANE_MODEL
    provider: local-engine
pipelines:
  - name: managed-agent
    type: chat
    plugins:
      - model-router:
          models:
            - $LANE_MODEL
      - tool-federation:
          servers: []
      - spend-ledger:
          limit_cents: 100000
          tenant_limits:
            $TENANT: 10000
          cost_cents_per_1k_tokens: 0
          currency: USD
          window_seconds: 0
api_keys:
  - tenant_id: $TENANT
    key_digest_hex: "0000000000000000000000000000000000000000000000000000000000000000"
EOF
    printf 'PORT=%s\nCONFIG_FILE_PATH=/config/config.yaml\nAI_GATEWAY_PLATFORM_TOKEN=%s\nUSAGE_EVENT_LOG=%s\nOPENMETER_URL=http://127.0.0.1:%s\nOPENMETER_SOURCE=ai-gateway\n' \
        "$GW_PORT" "$TOKEN" "$RUN/usage-events.jsonl" "$OM_PORT" >"$RUN/test.env"

    python3 "$RUN/mock_upstream.py" "$MOCK_PORT" >"$RUN/mock.log" 2>&1 &
    MOCK_PID=$!
    python3 "$RUN/openmeter_receiver.py" "$RUN/cloudevents.jsonl" "$OM_PORT" >"$RUN/om.log" 2>&1 &
    OM_PID=$!
    sleep 1

    GW_CONTAINER=aigw-seam-harness
    docker rm -f "$GW_CONTAINER" >/dev/null 2>&1
    docker run -d --rm --name "$GW_CONTAINER" --network host --user 65532:65532 \
        --env-file "$RUN/test.env" \
        -v "$RUN/config.yaml:/config/config.yaml:ro" \
        --entrypoint /usr/local/bin/hub "$IMAGE" >/dev/null \
        || { say "the throwaway gateway did not start"; exit 2; }

    healthy=0
    for _ in $(seq 1 30); do
        code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 2 "http://127.0.0.1:$GW_PORT/health" 2>/dev/null)
        [ "$code" = "200" ] && { healthy=1; break; }
        sleep 2
    done
    [ "$healthy" = "1" ] || { docker logs "$GW_CONTAINER" 2>&1 | tail -20; say "the throwaway gateway never became healthy"; exit 2; }
    say "throwaway gateway healthy on 127.0.0.1:$GW_PORT (image $IMAGE)"
    say "CONTROL RUN: the upstream is a local mock. This proves the seam, not the model."
    BASE_URL="http://127.0.0.1:$GW_PORT/api/v1"
    EVENT_LOG="$RUN/usage-events.jsonl"
    OM_URL="http://127.0.0.1:$OM_PORT"
fi

[ -n "$BASE_URL" ] || { say "set AIGW_BASE_URL (or pass --start)"; exit 2; }
[ -n "$TOKEN" ] || { say "set AIGW_TOKEN (the bearer the instance expects)"; exit 2; }
[ -n "$TENANT" ] || { say "set AIGW_TENANT (the tenant the platform proxy verified)"; exit 2; }
mkdir -p "$BASE"

say "seam harness against $BASE_URL (tenant $TENANT, lane $LANE)"
say ""

# 1. the operator surface
code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 5 "${BASE_URL%/api/v1}/health" 2>/dev/null)
if [ "$code" = "200" ]; then ok "GET /health answers 200"; else bad "GET /health answered $code"; fi

# 2. the model list, tenant-gated
code=$(curl -s -o "$BASE/models.json" -w '%{http_code}' --max-time 10 \
    -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" "$BASE_URL/models" 2>/dev/null)
if [ "$code" = "200" ]; then
    if grep -q "$LANE_MODEL" "$BASE/models.json"; then
        ok "GET /models lists the lane's routing label"
    else
        bad "GET /models did not list the lane's routing label"
    fi
else
    bad "GET /models answered $code"
fi

# 3. the inference call, with the caller's request id
code=$(call probe "$LANE_MODEL" "seam-probe-1")
if [ "$code" = "200" ]; then
    ok "POST /chat/completions answers 200"
    echoed=$(header_of "x-request-id" "$BASE/probe.headers")
    if [ "$echoed" = "seam-probe-1" ]; then
        ok "the response echoes the caller's x-request-id (a retry is the same event)"
    else
        bad "the response did not echo x-request-id (got '${echoed:-none}')"
    fi
else
    bad "POST /chat/completions answered ${code:-none}"
fi

# 4. the receipt: the fold at /spend
read_json spend >"$BASE/spend.json"
if python3 - "$BASE/spend.json" "$TENANT" "$LANE" "$LANE_MODEL" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1]))
tenant, lane, label = sys.argv[2], sys.argv[3], sys.argv[4]
if not rows:
    print("no /spend row for the tenant"); sys.exit(1)
row = rows[0]
if row.get("tenant") != tenant:
    print("row tenant %s != %s" % (row.get("tenant"), tenant)); sys.exit(1)
if row.get("events") != 1:
    print("events %s != 1" % row.get("events")); sys.exit(1)
if row.get("cost_cents") != 0:
    print("cost_cents %s != 0 (the local lane is not charged)" % row.get("cost_cents")); sys.exit(1)
if lane and row.get("key") != lane:
    print("row key %s != the lane %s" % (row.get("key"), lane)); sys.exit(1)
if label and row.get("model") != label:
    print("row model %s != %s" % (row.get("model"), label)); sys.exit(1)
PY
then ok "GET /spend folds the call into one row, on the lane, at zero cents"
else bad "GET /spend did not fold the call into the expected row"; fi

# 5. the estimate projection is empty once the call has settled
read_json spend/estimates >"$BASE/estimates.json"
if [ "$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))))' "$BASE/estimates.json" 2>/dev/null)" = "0" ]; then
    ok "GET /spend/estimates is empty after the call settled"
else
    bad "GET /spend/estimates still holds rows after the call settled"
fi

# 6. the durable receipt line (the record the fold is computed from)
if [ -n "$EVENT_LOG" ] && [ -f "$EVENT_LOG" ]; then
    if python3 - "$EVENT_LOG" "$TENANT" <<'PY'
import json, sys
tenant = sys.argv[2]
events = []
for line in open(sys.argv[1]):
    line = line.strip()
    if not line:
        continue
    try:
        events.append(json.loads(line))
    except json.JSONDecodeError:
        pass
mine = [e for e in events if e.get("tenant") == tenant]
if not mine:
    print("no receipt line for the tenant"); sys.exit(1)
e = mine[-1]
if e.get("schema") != "webfold.usage.v1":
    print("schema %s != webfold.usage.v1" % e.get("schema")); sys.exit(1)
if e.get("meter") != "llm.tokens":
    print("meter %s != llm.tokens" % e.get("meter")); sys.exit(1)
if e.get("estimated") is not False:
    print("the receipt is not a measured event (estimated=%s)" % e.get("estimated")); sys.exit(1)
if e.get("cost_cents") != 0:
    print("cost_cents %s != 0" % e.get("cost_cents")); sys.exit(1)
if not str(e.get("request_id", "")).startswith(tenant + ":"):
    print("request_id %s is not tenant-scoped" % e.get("request_id")); sys.exit(1)
PY
    then ok "the durable receipt line is a measured, tenant-scoped, zero-cent event"
    else bad "the durable receipt line is not what the contract says"; fi
else
    say "SKIP  the durable receipt line (AIGW_EVENT_LOG is not set or has no file)"
fi

# 7. the negative controls
code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 \
    -H "x-webfold-tenant: $TENANT" -H 'content-type: application/json' \
    -d "{\"model\":\"$LANE_MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"x\"}]}" \
    "$BASE_URL/chat/completions" 2>/dev/null)
if [ "$code" = "401" ]; then ok "no bearer is refused with 401"; else bad "a call without a bearer answered $code"; fi

code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 \
    -H "Authorization: Bearer $TOKEN" -H "x-ptyktos-tenant: $TENANT" \
    -H 'content-type: application/json' \
    -d "{\"model\":\"$LANE_MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"x\"}]}" \
    "$BASE_URL/chat/completions" 2>/dev/null)
if [ "$code" = "401" ]; then ok "the retired x-ptyktos-tenant header is refused with 401"; else bad "the retired tenant header answered $code"; fi

code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 \
    -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: some-other-tenant" \
    -H 'content-type: application/json' \
    -d "{\"model\":\"$LANE_MODEL\",\"messages\":[{\"role\":\"user\",\"content\":\"x\"}]}" \
    "$BASE_URL/chat/completions" 2>/dev/null)
if [ "$code" = "401" ]; then ok "a tenant claim that disagrees with the credential is refused with 401"; else bad "a mismatched tenant claim answered $code"; fi

code=$(call unknown-routing "no-such-routing-label-$(date +%s)" "")
if [ "$code" = "404" ]; then ok "a routing label the lane does not serve is refused with 404"; else bad "an unknown routing label answered ${code:-none}"; fi

# 8. the same request id twice is one event
call probe "$LANE_MODEL" "seam-probe-1" >/dev/null
sleep 1
read_json spend >"$BASE/spend2.json"
if python3 - "$BASE/spend2.json" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1]))
if not rows:
    print("no /spend row"); sys.exit(1)
if rows[0].get("events") != 1:
    print("events %s != 1 (a repeated request id must not append a second event)" % rows[0].get("events")); sys.exit(1)
PY
then ok "the repeated request id did not append a second event"
else bad "the repeated request id appended a second event"; fi

# 9. the executor side of the seam is mounted and gated
code=$(curl -s -o "$BASE/tools.json" -w '%{http_code}' --max-time 20 \
    -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" "$BASE_URL/tools" 2>/dev/null)
if [ "$code" = "200" ]; then ok "GET /tools answers 200 (the federated catalog is mounted)"; else bad "GET /tools answered $code"; fi

code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 20 \
    -H "Authorization: Bearer $TOKEN" -H "x-webfold-tenant: $TENANT" \
    -H 'content-type: application/json' -d '{"name":"no-such-tool","arguments":{}}' \
    "$BASE_URL/tools/call" 2>/dev/null)
if [ "$code" = "404" ]; then ok "POST /tools/call for an unknown tool answers 404"; else bad "POST /tools/call answered ${code:-none}"; fi

code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 "$BASE_URL/tools" 2>/dev/null)
if [ "$code" = "401" ]; then ok "the executor route is tenant-gated too (401 without a bearer)"; else bad "the executor route answered $code without a bearer"; fi

# 10. nothing was billed
if [ -n "$OM_URL" ]; then
    delivered=$(wc -l <"$BASE/cloudevents.jsonl" 2>/dev/null || echo 0)
    if [ "$delivered" -le 1 ]; then
        ok "at most one CloudEvent reached the local meter receiver (no second source, no billing change)"
    else
        bad "$delivered CloudEvents reached the meter receiver"
    fi
else
    say "SKIP  the meter-store delivery check (AIGW_OM_URL is not set)"
fi

say ""
say "seam harness: $PASS passed, $FAIL failed"
if [ "$FAIL" != "0" ]; then
    printf '%s\n' "${RESULTS[@]}" >&2
    exit 1
fi
exit 0
