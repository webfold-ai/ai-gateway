# `ai-gateway`

> A high-scale LLM gateway in Rust: one API in front of every provider, with the observability to prove what happened.

`ai-gateway` is the model plane. It takes an OpenAI-shaped request, decides which provider should answer it,
routes it, and returns the answer — with OpenTelemetry traces for every hop. It is the only place that talks to
a model provider.

It began as a fork of the [Traceloop Hub](https://github.com/traceloop/hub) gateway: the provider routing, the
OpenAI-compatible surface, the management API and the benchmarks are upstream's; the Webfold AI work is the
provider set, the pipelines and the admission gate.

## What is in the box

| area | what it is |
|---|---|
| `src/routes.rs`, `src/openapi.rs` | The OpenAI-compatible surface and the OpenAPI description of it |
| `src/pipelines/` | The pipelines: the request pipeline that a provider answer goes through (routing, the auto pipeline, the boost and CountLM arms) |
| `src/auth.rs` | The credential path: who may call the gateway and with which key |
| `src/models/`, `src/ai_models/` | The provider and model registries |
| `src/management/` | The management API: providers, keys, configuration |
| `src/config/` | The configuration surface, with `config-example.yaml` as the reference |
| `src/artifact_routes.rs` | The artifact routes |
| `src/dialkey_publish.rs` | Publishing the gateway's own reachability |
| `benches/` | The benchmarks: `ttft` (time to first token), `cache_hit` and `fault_injection`, with fixtures |
| `migrations/` | The database migrations for the management state |
| `helm/`, `Dockerfile*`, `docker-compose.gateway-bench.yml` | Deployment |

## Run it

```sh
git clone https://github.com/webfold-ai/ai-gateway.git
cd ai-gateway
cargo build --release
```

The configuration is a YAML file; `config-example.yaml` is the annotated reference, and
`--config <path>` points the gateway at yours. The Helm chart and the Dockerfiles are the deployment path.

## The benchmarks

| bench | what it measures |
|---|---|
| `ttft` | Time to first token, per provider and per configuration |
| `cache_hit` | The cache hit rate and what it saves |
| `fault_injection` | What the gateway does when a provider fails, times out or misbehaves |

Each writes its report and its fixtures under `benches/`. The numbers in this README are the bench outputs on
the machine that produced them; nothing here is a projection.

## What this gateway does not do

- It is not the inference engine. It routes to providers and to the local engine; the engine itself is
  `webfold-ai/peregrine-ng`.
- It is not the training path. That is `webfold-ai/webtrainer`.
- It is not a place to keep model weights. It is a proxy with telemetry.
- It is not the store. Durable state lives in `webfold-ai/iotadb`.

## State

- The crate publishes as `hub` with the `hub_lib` library alongside it; the benchmarks are separate binaries.
- CI runs the repository's own gates (fmt, clippy, test) plus the supply-chain and Scorecard workflows.
- There is **no published throughput figure for the gateway as a whole**. The per-bench reports are the
  record: they name the machine, the provider and the configuration, and they are the numbers to quote — not a
  headline.

## Part of the stack

This repository is one part of the Webfold AI stack. The parts you need are **not** here:

| what | where |
|---|---|
| **the evals** — one binary, closed-form scoring, no model calls in the judging path | [`webfold-ai/agent-evals`](https://github.com/webfold-ai/agent-evals) |
| **the gates** — the caretakers that refuse work (policy, provenance, scope) | [`webfold-ai/caretaker`](https://github.com/webfold-ai/caretaker) |
| **the store** — the substrate; new storage code belongs here | [`webfold-ai/iotadb`](https://github.com/webfold-ai/iotadb) |
| **the training** — the distributed fleet and the Gram/RidgeFold shards | [`webfold-ai/webtrainer`](https://github.com/webfold-ai/webtrainer) |
| **the models** — the model crates and the checkpoint format | [`webfold-ai/modelfold`](https://github.com/webfold-ai/modelfold), [`webfold-ai/seed-format`](https://github.com/webfold-ai/seed-format) |
| **the serving** — the engine, the gateway and the admission guard | [`webfold-ai/peregrine-ng`](https://github.com/webfold-ai/peregrine-ng), [`webfold-ai/ai-gateway`](https://github.com/webfold-ai/ai-gateway), [`webfold-ai/guardfold`](https://github.com/webfold-ai/guardfold) |
| **the statistics** — the monoid, the Gram, the significance tests | [`webfold-ai/statfold`](https://github.com/webfold-ai/statfold) |
| **the product** — the extraction engine | [`webfold-ai/webfold`](https://github.com/webfold-ai/webfold) |
| **the HTTP substrate** — the small crates the API is composed of | [`Ptyktos/servelet`](https://github.com/Ptyktos/servelet) |

**The evals are the gate.** A change is measured by `agent-evals` (or by the benchmark harness in this
repository), never by a private script:

```sh
git clone https://github.com/webfold-ai/agent-evals && cd agent-evals
cargo build --release
./target/release/agent_evals list                    # every benchmark it knows
./target/release/agent_evals run <bench> --dataset=<file>.jsonl
```

## Attribution

A fork of the [Traceloop Hub](https://github.com/traceloop/hub) gateway (Apache-2.0); the upstream authors are
credited in `LICENSE` and `NOTICE`. The provider set, the pipelines and the admission gate are Webfold AI work.

## License

[Apache-2.0](./LICENSE) · [`SECURITY.md`](./SECURITY.md) if present in this repository.

## Part of

**Webfold AI** — an Australian AI lab based in Tasmania, Australia. <https://webfold.ai>
