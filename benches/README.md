# Real cross-gateway LLM benchmark

Compares `ai-gateway` against real litellm, bifrost, and portkey-ai/gateway instances, all
pointed at one shared mock upstream (`fixtures/mock_upstream.py`) instead of a real provider —
isolates gateway overhead from real-provider network variance, no API keys, no cost.

Replaces the `SYNTHETIC`-labeled placeholder baselines in `ptyktos-qa`'s AI-gateway comparison
docs with real measured numbers, and fills in the `cargo bench --bench {ttft,cache_hit,fault_injection}`
targets `ptyktos-evals/layers/ai-gateway/bench-mapping.toml` already expects.

## Setup

```sh
uv venv .venv && uv pip install --python .venv/bin/python guidellm aiperf   # TTFT/ITL tools -- see ttft.rs for why these aren't hand-rolled
docker compose -f ../docker-compose.gateway-bench.yml up -d --build   # litellm + bifrost + portkey + mock-upstream

# ai-gateway itself runs natively, not dockerized (its Dockerfile needs a
# private-git-deps SSH forward + local `kleis` build-context not available
# in every environment) -- it already compiles here, so just run it:
CONFIG_FILE_PATH=fixtures/bench-config.yaml PORT=3100 \
  cargo run --release --manifest-path ../Cargo.toml --bin hub &
```

## Running

```sh
cargo bench --bench ttft             # delegates to guidellm (primary) + aiperf (cross-check)
cargo bench --bench cache_hit        # hand-rolled: repeated-prompt latency probe
cargo bench --bench fault_injection  # hand-rolled: mock upstream 503-injection probe
```

Set `MOCK_FAULT_RATE` in `docker-compose.gateway-bench.yml`'s `mock-upstream` service (e.g. `0.3`)
and restart that one container before running `fault_injection` — it's `0.0` by default so the
other two benches aren't affected by injected failures.

## Teardown

```sh
docker compose -f ../docker-compose.gateway-bench.yml down
```

## Scope

Included: ai-gateway, litellm, bifrost, portkey-ai/gateway (all OpenAI-compatible, self-hostable,
single- or near-single-container).

Deliberately excluded — see `/home/ctown/.claude/plans/pure-kindling-ocean.md` for the reasoning:
- `agentgateway` — wrong tool category (MCP tool-federation proxy, not a chat-completions gateway)
- `llmgateway`, Tyk AI Gateway — deferred, open setup unknowns (llmgateway's caching support is
  unverified; Tyk needs a non-default AI-specific compose profile)
- Large-concurrency SSE soak testing (`xk6-sse`) — a distinct test shape from the per-request
  TTFT/ITL measurement here; a reasonable follow-up, not wired in yet

## Honesty rule this directory follows

No number is fabricated or filled in when a tool doesn't return one. `ttft.rs` explicitly prints
`n/a` with the raw output path when guidellm/aiperf's JSON doesn't contain the expected field
(their exact schema wasn't confirmed field-by-field before this was written — verify against a
real run's output, don't trust a filled-in value). A target that's unreachable is reported as
`UNREACHABLE`, never silently skipped.
