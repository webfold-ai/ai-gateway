# The runtime seam: a coding agent talks to this gateway and nothing else

A coding agent (pi today, the Rust loop next) needs from a model plane exactly two things: **one
API shape** and **the list of models it may ask for**. This gateway already serves both —
`/api/v1/chat/completions`, `/api/v1/completions`, `/api/v1/embeddings`, `/api/v1/models` — and
routes each request to the provider that should answer it.

So a runtime should not carry a vendor dialect per provider, nor a catalogue of 466 models with
per-vendor compat rules. It should carry one endpoint. This document is how, with the numbers from
the run that proved it.

## What was measured (2026-11-27, `webfold-ai/ai-gateway@main`)

| step | result |
|---|---|
| `cargo build --release` on the build box (`hub`, 71.9 MB) | 3 m 31 s, finished clean |
| gateway started from a YAML config, one `openai`-type provider pointed at OpenRouter | `/health` → `Working!` |
| `GET /api/v1/models` with the platform token | `[{id: minimax/minimax-m2.7}, {id: nvidia/nemotron-3.5-lightning:free}, {id: minimax/minimax-m3}]` |
| `POST /api/v1/chat/completions`, `model: minimax/minimax-m3` | **`http=200`, 2.16 s**, `prompt_tokens: 183`, OpenRouter generation id `gen-1795740765-…` |
| a coding agent (pi) registered as a client, `--provider ai-gateway --model nvidia/nemotron-3.5-lightning:free` | returned `gateway` — a full harness turn through the gateway |

The model ids in `/api/v1/models` come from the YAML `models:` block, so the runtime's model list is
the operator's config, not a copy inside the runtime.

## Wiring a runtime

`examples/pi-provider.ts` is the whole client: ~40 lines, no HTTP code, no dialect, no catalogue. It
calls `pi.registerProvider` with `api: "openai-completions"` and the gateway's base URL, and takes
four environment variables so nothing is baked in:

```
AI_GATEWAY_URL     default http://10.0.63.10:3111/api/v1
AI_GATEWAY_TOKEN   the bearer the gateway expects
AI_GATEWAY_TENANT  sent as x-webfold-tenant (required in platform-token mode). The previous name x-ptyktos-tenant is accepted through 0.11.x (response header x-webfold-deprecation on both gates, plus a once-per-process warning on the servelet gate) and refused from 0.12.0; if both are sent they must agree, and a header that is not readable text (or is sent twice with different values) is refused.
AI_GATEWAY_MODELS  comma-separated ids; default minimax/minimax-m3
```

A minimal gateway config that serves one provider (see `config-example.yaml` for the full surface):

```yaml
providers:
  - key: openrouter
    type: openai
    api_key: ${OPENROUTER_API_KEY}
    base_url: https://openrouter.ai/api/v1
models:
  - key: minimax/minimax-m3
    type: minimax/minimax-m3
    provider: openrouter
pipelines:
  - name: default
    type: chat
    plugins:
      - model-router:
          models: [minimax/minimax-m3]
```

```
HUB_MODE=yaml CONFIG_FILE_PATH=gateway-config.yaml PORT=3111 \
  OPENROUTER_API_KEY=… AI_GATEWAY_PLATFORM_TOKEN=… ./hub
```

## Two things that will bite the next person

1. **The router matches the request's `model` against the model entry's `type`, not its `key`**
   (`src/pipelines/pipeline.rs:382`, `if payload.model == model.model_type`). A config with
   `key: minimax-m3, type: minimax/minimax-m3` answers `404 No matching model found for: minimax-m3`
   when the client asks for the `key`. Set `key` and `type` to the same client-facing id.
2. **A model's `max_tokens` reservation is charged against the upstream balance before the call.**
   A 32,000-token reservation against a small OpenRouter balance is refused with `402 … can only
   afford 11,675`, and the runtime sees a bare `402 status code (no body)`. Publish a `maxTokens`
   the balance can cover; for a smoke test, a `:free` model is the dependable path.

## Why this matters for the runtime

`webfold-ai/peregrine-agent` still carries `packages/ai/src/dialect` (38 files), `packages/ai/src/providers`
(197), `packages/ai/src/auth*` (42) and `packages/catalog` (467 files, 466 models) — 744 files whose
job is exactly what this gateway does: speak each vendor's API shape, hold each provider's
credentials, and know each model's limits. With the runtime pointed here those become dead weight,
and the pieces that remain runtime-side are the ones with no business being in a model plane: tool
executors, the terminal UI, and the session store.
