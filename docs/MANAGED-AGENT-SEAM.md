# The managed-agent seam: inference, execution, and the receipt

Status: the seam is **specified and measured against the pinned source**; the one
piece that makes it *executable end to end for a managed agent* is on the Telos
side and is named in §4. This note is the contract the Telos lane needs, the exact
readback of what this gateway already serves, and the four gaps between them.

Everything below is read from the pinned tree at `c44e07e929cc8e508756f55b13d77273a7440d90`
(this repository's `main` at dispatch) and from the sibling repositories named in
each section, read-only. No credential value, no live charge and no production
change is in this note or in the two files that accompany it.

## 1. The seam in one paragraph

A managed agent (the Telos lane's runtime) needs three things from this gateway and
one thing from the executor:

| need | the exact surface | where it lives |
|---|---|---|
| inference | `POST {base}/chat/completions`, OpenAI-shaped | `src/pipelines/pipeline.rs:135-149` (axum), `src/pipelines/servelet_surface.rs` (servelet) |
| the list of what it may ask for | `GET {base}/models` | `src/pipelines/pipeline.rs:117-127`, `src/ai_models/registry.rs:89` |
| execution (the executor's tools) | `GET {base}/tools`, `POST {base}/tools/call` | `src/pipelines/tools/routes.rs:156-157` |
| the receipt for what it cost | `GET {base}/spend`, `GET {base}/spend/estimates` | `src/pipelines/spend_ledger.rs:744-770` |

`{base}` is the gateway's base URL ending in `/api/v1`: the axum router nests the
pipeline there (`src/routes.rs:38`) and the servelet router nests it the same way
(`src/routes_servelet.rs`, `servelet_router::Router::nest("/api/v1", pipeline)`).
The Telos lane already speaks this shape: its own gateway is an OpenAI-compatible
client of `ai-gateway` (`telos/conduit/src/bin/gateway_server.rs:16`,
`CONDUIT_LOCAL_UPSTREAM` = "base URL of `ai-gateway` (our inference)").

## 2. The named parts

### 2.1 The local, allowlisted routing label

`minimax/MiniMax-M3` — the routing label the estate's own model policy lists as
allowed (`telos-harness/policy/pools.toml`, `[[model]] id = "minimax/MiniMax-M3"`,
`state = "allowed"`). It is the label the existing dry harness already uses, and it
says why: *"The model key is an arbitrary routing key (the upstream is a mock); it is
a name the local model policy already lists so writing this script is allowed"*
(`deploy/langwatch-386/dry-spend-ledger-test.sh`). A routing label is not a vendor:
the provider's `base_url` decides where the call actually goes, so the same label
routes to the local engine at zero charge and to a rented provider at its price.

The other labels the policy allows, for the record (not exhaustive — the policy
file is the authority): `minimax/MiniMax-M4`, `zai/glm-5.4`, `zai/glm-5.3`,
`zai/glm-5.3-flash`, `opencode-go/subq-savant-1.5`,
`openrouter/qwen/qwen4-35b-a3b`, `openrouter/subquadratic/subq-savant-1.5`,
`openrouter/mistralai/mistral-5-flash`, `openrouter/mistralai/mistral-5-nano`,
`openrouter/deepseek/deepseek-v4.1-flash-1214`. The policy's absolute bans are
`kimi`, `kimi-coding` and `moonshotai` — no file can lift them.

### 2.2 The runner API

`POST {base}/chat/completions`, OpenAI-shaped, and `GET {base}/models` beside it.
The request's `model` field is matched against the model entry's **type**, not its
key (`src/pipelines/pipeline.rs:542`), while `GET /models` lists the entry's **key**
(`src/ai_models/registry.rs:89-95`). A config whose `key` and `type` differ
therefore advertises a name the router refuses — the first thing
`docs/runtime-seam.md` warns about, and the reason the lane config pins both to the
same value.

### 2.3 The executor API

Two layers, and they are not the same thing:

* **In this gateway**: the federated MCP catalog, `GET {base}/tools` (the list) and
  `POST {base}/tools/call` (the dispatch), backed by local stdio MCP servers
  (`src/pipelines/tools/routes.rs`). The servers are spawned lazily on the first
  request, not at router-build time.
* **The executor itself**: Cubicle's `computer-gateway`, which owns the isolated
  computer sessions: `POST /v1/exec` (submit), `GET /v1/exec/{id}/events`,
  `POST /v1/exec/{id}/cancel`, `POST /v1/computers/{id}/tokens` (capability
  tokens), `GET /v1/computers/{id}/audit` (the tamper-evident chain),
  `POST /v1/computers/{id}/takeover` (`cubicle-274/seapen/computer-gateway/src/app.rs:92-126`).
  Cubicle's MCP faces (`atspi-kbm-mcp`, `cua-adapter`, `atspi-ego-lite`) are what a
  `tool-federation` server entry would run, so the gateway's tool routes and
  Cubicle's exec routes are the two ends of the executor seam.

### 2.4 The isolated, approved execution lane (no cloud spend)

The lane this repository can already describe, and the one the new
`config/managed-agent-local-lane.yaml` wires up:

```
managed agent  --Bearer + x-webfold-tenant-->  ai-gateway
                                                    |
                          model-router -------------+-------------- local engine
                          spend-ledger (price 0)   |              webtrainer's served path
                          telos-gate               |              serving/peregrine/src/serve/server.rs
                                                    |              GET /health, GET /v1/models,
                                                    |              POST /v1/completions, POST /v1/chat/completions
                          tool-federation ---------+-------------- the executor's MCP face
                                                                            (Cubicle: POST /v1/exec)
```

The local engine is reached the same way every OpenAI-compatible provider is
reached: `type: openai` plus a `base_url` (`src/providers/openai/provider.rs:65-84`;
the Anthropic provider has the same seam at `src/providers/anthropic/provider.rs:25-55`).
The checked-in example is `config/item194-4bit-moe-gateway.yaml`
(provider `local-apeiron` → `http://127.0.0.1:8080`, model `qwen3.6-35b-a3b-q4km`).

**What is honest about this lane today** (`docs/ITEM-194-4BIT-MOE-SERVING.md`):

* the *served route* is specified and the *substrate* is measured — Qwen2.5-0.5B Q8_0
  on the box at prefill 160.16 tok/s, decode 64.46 tok/s, the 4-bit artefact reading
  2.19 GB/s from SSD and 16.62 GB/s from RAM;
* the *model class* (Qwen3.6-35B-A3B / Qwen4-35B-A3B-M) is **not yet servable by our
  own stack**: the fused GPU decode context refuses routed experts and non-softmax
  mixers (`§4`), and the runnable served endpoint and the served pack live in
  **apeiron PR #44, which is OPEN and CONFLICTING** (`§6.1`).

So: the gateway side of the no-charge lane is complete and this note's harness
exercises it; the **engine** side of a vertical acceptance is blocked on the apeiron
lane, not on this repository. That is the honest split, and it is why no claim of a
vertical acceptance is made here.

### 2.5 The known-caller inventory

`tenant-callers.tsv` is the release gate's list of who calls this gateway and how:
22 rows, each with the route, the minimum gateway version, the header name, the
reviewed source location, the deployed version and a deployment receipt digest
(`tenant_cutoff.rs::check`, run at build time by `build.rs`). The two rows that
belong to the Telos lane are:

```
telos-static-chat   /v1/chat/completions   0.1.0   x-webfold-tenant   telos/conduit/src/servelet_gateway.rs#Gateway::chat
telos-static-usage  /v1/usage              0.1.0   x-webfold-tenant   telos/conduit/src/servelet_gateway.rs#Gateway::usage
```

The header the inventory names is the one the gateway accepts today
(`x-webfold-tenant`, `src/auth.rs:109`); the retired one (`x-ptyktos-tenant`,
`src/auth.rs:111`) is refused.

## 3. The exact readback

### 3.1 Routes

| route | method | note |
|---|---|---|
| `/api/v1/chat/completions` | POST | the inference surface (model-router or switchyard plugin) |
| `/api/v1/completions` | POST | model-router plugin only |
| `/api/v1/embeddings` | POST | model-router plugin only |
| `/api/v1/models` | GET | the routing labels this pipeline serves |
| `/api/v1/tools` | GET | the federated MCP catalog (tool-federation plugin) |
| `/api/v1/tools/call` | POST | the dispatch (tool-federation plugin) |
| `/api/v1/spend` | GET | the fold over this tenant's rated events (spend-ledger plugin) |
| `/api/v1/spend/estimates` | GET | the labelled mid-stream estimates (spend-ledger plugin) |
| `/health` | GET | operator surface, unauthenticated |
| `/metrics` | GET | **not** an operator surface: it is guarded like `/api/v1` |
| `/api-docs/openapi.json` | GET | operator surface, unauthenticated |

Sources: `src/routes.rs:38-63`, `src/pipelines/pipeline.rs:117-149` and `:213-234`,
`src/pipelines/tools/routes.rs:156-157`, `src/pipelines/spend_ledger.rs:744-770`.
The servelet stack serves `/api/v1/{models,chat/completions,completions,embeddings}`
plus the three operator surfaces, and **no** tools and **no** spend routes
(`src/pipelines/servelet_surface.rs`).

### 3.2 Auth (two modes, both fail closed)

* **API-key table**: `API_KEY_SERVER_SECRET` (the HMAC key) plus the `api_keys:`
  block, whose `key_digest_hex` is `HMAC-SHA256(SHA-256(secret), "auth/api-key")`
  over the raw key; the raw key is never stored (`src/auth.rs:245`,
  `src/state.rs:93`). The tenant comes from the table.
* **Platform token**: `AI_GATEWAY_PLATFORM_TOKEN` plus **exactly one**
  `x-webfold-tenant` header (`src/state.rs:99`, `src/auth.rs:109`). The tenant is
  accepted only in this mode; a repeated or opaque tenant claim is refused, and
  the retired `x-ptyktos-tenant` header is refused outright (`src/auth.rs:111`).

The credential is attached to the request at `src/auth.rs:289`, so every handler can
see the tenant and the caller's model allowlist.

### 3.3 The usage receipt

The record is one immutable event per request (`src/pipelines/usage_events.rs:115`),
schema `webfold.usage.v1`:

| field | meaning |
|---|---|
| `request_id` | the idempotency key: `<tenant>:<x-request-id>`, or `<tenant>:<minted id>` |
| `tenant` | the authenticated tenant |
| `key` | the calling lane (`x-webfold-lane`, `src/pipelines/budget.rs:51`) |
| `meter` | `llm.tokens` for a measured event, `llm.tokens.estimated` for an estimate |
| `model` | the routing label that served it |
| `provider` | the provider that served it |
| `tokens_input` / `tokens_output` / `tokens_cached` | the token classes |
| `latency_ms` | admission to record |
| `price_version` | the exact price applied |
| `cost_cents` | the rated cost |
| `estimated` | `true` when the provider sent no usage: an explicit unknown, never a charge |
| `occurred_at` | unix seconds |

How a caller uses it:

* send `x-request-id`; the gateway **echoes it on the response**
  (`src/pipelines/spend_ledger.rs:571` and `:663-667`), so a retry is the same event
  and never a second charge;
* read the fold at `GET /api/v1/spend` (tenant-scoped; the tenant comes from the
  credential, never from a query parameter);
* read the open requests' labelled estimates at `GET /api/v1/spend/estimates`;
* the durable copy is one JSON line per event when `USAGE_EVENT_LOG` is set
  (`src/pipelines/usage_events.rs:664`), and each delivered event appends its id to
  `<log>.delivered`;
* the billing hand-off is the OpenMeter sink (`OPENMETER_URL`,
  `src/pipelines/usage_events.rs:526`), posting the same CloudEvent the saas-api
  posts. **With `OPENMETER_URL` unset the sink is the null sink**
  (`src/pipelines/usage_events.rs:508`): the event is still recorded locally and
  nothing is delivered anywhere. That is the "no billing change, no live charge"
  setting for an acceptance run.

## 4. The contract the Telos lane must meet

The Telos lane's runtime already speaks this gateway's shape. `telos/conduit` runs
its own gateway on `/v1/chat/completions` and `/v1/usage`, and it has two upstream
legs: the rented provider (`CONDUIT_UPSTREAM`) and **our own inference stack**
(`CONDUIT_LOCAL_UPSTREAM`, "base URL of `ai-gateway` (our inference)",
`telos/conduit/src/bin/gateway_server.rs:16`). The policy decides the leg per
request from the key source, and the comment in the code says exactly why:

> "Which upstream is decided by the key source the policy chose, so a local model
> never leaves for a rented provider by accident."
> — `telos/conduit/src/servelet_gateway.rs:272-283`

and, when a local model is requested and no local upstream is configured:

> `local_inference_not_configured` — refused rather than sent to a provider we would
> then pay for.

**The blocker, named exactly.** For the local leg, `HttpUpstream` is built with an
**empty** API key (`telos/conduit/src/bin/gateway_server.rs:207-212`) and
`KeySource::Own` sends **no** `Authorization` header and **no** `x-webfold-tenant`
(`telos/conduit/src/servelet_gateway.rs:88-110`). This gateway's gate refuses a
request under `/api/v1` with no bearer (`src/auth.rs:245-258`): the local leg is
answered **401**.

So the managed-agent lane cannot reach the local engine through this gateway as the
code stands today. Two ways to close it, and the choice is the lead's, not this
lane's:

1. **Telos side (no change to this repository):** the local leg presents the
   gateway's platform token and exactly one `x-webfold-tenant`, and the gateway's
   platform token is what `AI_GATEWAY_PLATFORM_TOKEN` already expects. The tenant
   claim is the same one the lane already resolves from the account.
2. **This repository (needs the owner's approval):** a configured local-lane
   credential, so the local leg is admitted without a platform proxy. That is a new
   admission path and it is not something this lane adds on its own.

Option 1 is the smaller change and it keeps one admission path. This lane's
recommendation is option 1; the contract to relay is: *the local leg sends
`Authorization: Bearer <AI_GATEWAY_PLATFORM_TOKEN>` and `x-webfold-tenant:
<tenant>`, and sends `x-request-id` so the receipt is idempotent.*

One caveat on the claim: it must be sent **once**. The gate accepts exactly one
verified tenant claim and refuses a repeated or opaque one
(`src/auth.rs:115-135`), and the gateway's own runtime-seam note warns that "the
pinned Servelet decoder can hide repeats, so verify a corrected decoder before
rollout" (`docs/runtime-seam.md:34`). A lane that forwards the caller's headers
through a decoder that collapses duplicates is therefore asserting a tenant it
cannot prove it sent once.

## 5. The gaps, each with its evidence and its smallest fix

**G1 — the per-tenant model allowlist is declared and never enforced.**
`ApiKeyEntry.allowed_models` is documented as "the model_types this key is allowed
to drive" (`src/auth.rs:68-72`), is copied onto the credential
(`src/auth.rs:198`) and is carried by every handler's credential — but **no code
reads it**: a search of `src/` and `tests/` finds the field only at its definition,
at the one assignment, and at `None` in test fixtures. The router's only gate is
the pipeline's own model list (`src/pipelines/pipeline.rs:542`). So a key scoped to
one model can still drive any model the pipeline lists, including a rented one.
*Smallest fix:* in the model-router handler, refuse a request whose `model` is not
in `Credential.allowed_models` when the list is present (403, before the upstream
call). The credential is already attached by the gate, so the handler needs it as
one more extractor. This is the control that keeps a managed agent on the local
label and off a paid one.

**G2 — the Telos lane's local leg is refused with 401.** §4 above. The fix is on
the Telos side (option 1) and needs the lead's contract decision.

**G3 — the servelet surface has no meter.** `src/pipelines/servelet_surface.rs:162-164`:
"The servelet surface has no spend-ledger middleware (the budget gate is axum-stack
wiring, item 687); it is not the served surface, so it admits without a meter rather
than pretending to have one." If the managed-agent lane is ever served by the house
stack, that surface produces **no** receipt and enforces **no** ceiling.
*Smallest fix:* either wire the spend ledger into the servelet pipeline, or state
in the deployment that the managed-agent lane is served by the axum surface only —
and then pin it.

**G4 — there is no per-request receipt readback.** `/spend` is a fold
(`src/pipelines/usage_events.rs:370-413`); the event itself lives in the durable log
and in the sink. A managed agent that must cite "the receipt for *this* request" has
no route to it: the fold is per (model, lane, day), not per request.
*Smallest fix:* `GET /api/v1/spend/requests/{request_id}` over the same log,
tenant-scoped, 404 when the id is not this tenant's.

## 6. The harness

`deploy/managed-agent-seam/managed-agent-seam-harness.sh` drives the contract above
against any instance and reads the receipts back. It asserts, and refuses to pass
without:

1. `GET /health` → 200;
2. `GET /api/v1/models` → 200 and it lists the lane's routing label;
3. `POST /api/v1/chat/completions` → 200 **and** the response echoes the caller's
   `x-request-id`;
4. `GET /api/v1/spend` → one row, this tenant, this lane, this label, `events = 1`,
   `cost_cents = 0`;
5. `GET /api/v1/spend/estimates` → empty once the call has settled;
6. the durable receipt line: schema `webfold.usage.v1`, meter `llm.tokens`,
   `estimated = false`, `cost_cents = 0`, `request_id` tenant-scoped;
7. the negative controls: no bearer → 401; the retired `x-ptyktos-tenant` → 401; a
   tenant claim that disagrees with the credential → 401; an unknown routing label →
   404; the **same** `x-request-id` twice → still one event;
8. the executor side: `GET /api/v1/tools` → 200, `POST /api/v1/tools/call` for an
   unknown tool → 404, and the tools route is tenant-gated too (401 without a
   bearer);
9. at most one CloudEvent reached the local meter receiver (no second source, no
   billing change).

It has two modes beyond driving a running instance:

* `--start [image]` starts a throwaway instance of the deployed image with the lane
  config and a **local mock upstream**, and then drives it. That run is a
  **CONTROL** — it proves the seam, not the model, and the harness says so on the
  console;
* `--selftest` exercises the harness's own local plumbing (the mock upstream and the
  local meter receiver) with no gateway at all.

Run it on the approved lane:

```sh
AIGW_BASE_URL=http://127.0.0.1:3111/api/v1 \
AIGW_TOKEN=... AIGW_TENANT=... AIGW_EVENT_LOG=/path/to/usage-events.jsonl \
  bash deploy/managed-agent-seam/managed-agent-seam-harness.sh
```

## 7. What was executed here, and what was not

This session ran on the owner's workstation, where the estate's own floor refuses
local builds and local containers:

* `cargo` and `cargo-slot` → refused (`/etc/telos/remote-build-policy.json`,
  `mode: strict`, `remote_builders: ["10.0.63.10"]`): *"Never a local build."*
* the one sanctioned remote route, `cargo remote -- …` → **not installed**
  (`cargo remote` → "no such command: `remote`");
* the remote builder itself → `ssh 10.0.63.10` → `Permission denied
  (publickey,keyboard-interactive)`;
* `docker` → refused on the workstation by the same floor.

So **no Rust build, no test run and no gateway instance could be produced in this
session**, and this note therefore claims no test count and no live measurement of
the gateway's own behaviour. What was executed here:

| check | result |
|---|---|
| `bash -n deploy/managed-agent-seam/managed-agent-seam-harness.sh` | clean |
| `bash deploy/managed-agent-seam/managed-agent-seam-harness.sh --selftest` | **3 passed, 0 failed** (the mock upstream answers `/v1/models` and a completion with a usage block; the local meter receiver records a CloudEvent) |
| `config/managed-agent-local-lane.yaml` parsed and its shape checked against `src/types/mod.rs` (`PluginConfig`: model-router, tool-federation, telos-gate, spend-ledger; `ApiKeyEntry`: tenant_id, key_digest_hex, allowed_models) | clean |

The gateway's own behaviour is asserted by the harness on the approved lane, which
is where the deployed image and the local engine live.

## 8. Boundaries honoured

No live charge, no credential value read or written, no production or billing
change, no executor promotion, no change outside this repository, and no write
outside this worktree and this session's own cache. The sibling repositories
(Cubicle, Caretaker, Saga, Galvanize, Telos, webtrainer, apeiron) were read only.
