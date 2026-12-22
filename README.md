# ai-gateway

![ai-gateway](assets/social-card.png)

An LLM gateway written in Rust. It accepts OpenAI-style requests, sends them to the model provider you configure, and records OpenTelemetry traces for each request.

## Status

Research preview. Not published on crates.io. The package is named `hub` and the library is `hub_lib`. It depends on several private Webfold AI repositories, so it builds only with read access to them. The build and run steps below were not run for this README, so treat them as not verified here. No throughput figure is published for the gateway as a whole.

## What it does

Your application calls the gateway with a chat, completion or embeddings request. The gateway picks a provider and model from its configuration, forwards the request, and returns the answer. It can run from a YAML file, or from a Postgres database that holds providers, keys and settings. A separate management API edits that database state.

Each request produces OpenTelemetry traces, so you can see which provider answered and how long it took. The `benches/` directory holds three benchmarks: time to first token (`ttft`), cache hit rate (`cache_hit`) and behaviour when a provider fails (`fault_injection`). Each writes its own report next to its fixtures. Quote those reports, with the machine and configuration they name, instead of a headline number.

## Quick start

```sh
cargo build --release
CONFIG_FILE_PATH=config.yaml ./target/release/hub
```

`config-example.yaml` is the annotated reference for the YAML file. The defaults in `src/main.rs` are: gateway port 3000 (`PORT`), management port 8080 (`MANAGEMENT_PORT`), bind address 0.0.0.0 (`HUB_BIND_HOST`). Set `HUB_MODE=database` and `DATABASE_URL` to use the database mode instead of YAML. The `Dockerfile` and the `helm/` chart are the deployment path.

## Scope and non-goals

- It routes requests. It is not an inference engine and does not host model weights.
- It is not a training tool.
- It does not store long-term data beyond the management database.

## Licence

Apache-2.0. See `LICENSE`.

## Attribution

This code began as a copy of the Traceloop Hub gateway (https://github.com/traceloop/hub, Apache-2.0). The provider routing, the OpenAI-compatible surface, the management API and the benchmark harness come from that project. Webfold AI added extra providers, request pipelines and an admission gate.

## Security contact

There is no `SECURITY.md` in this repository yet. Report vulnerabilities privately to the repository owners by opening a private security advisory on GitHub or contacting the repository owners directly. Do not publish details before a fix exists.

## Tenant identity

The trusted platform proxy sends its private bearer and exactly one `x-webfold-tenant`.
Handlers require one valid tenant in platform mode and reject retired or ambiguous claims
with 401. A configured API key still selects its tenant from the key table. A conflicting
claim is rejected. The pinned Servelet decoder can collapse repeated fields before the
handler sees them. Hold rollout until a corrected release and route checks confirm that
every occurrence reaches the handler.

### Release check

`build.rs` reads [the caller inventory](tenant-callers.tsv) on every build. Each row identifies
a caller or receiver, route, minimum reviewed version, tenant field and source location.
Relative routes refer to the gateway under `/api/v1/`. The Telos rows cover two distinct
account readers, POST `/v1/chat/completions` and GET `/v1/usage`. In both cases the bearer
selects an account. Any tenant assertion must match that account. Only chat can dispatch
to an upstream. Usage reads the account's ledger. Each reader needs its own deployment
receipt confirming the decoder and account checks, even when no upstream is configured.
Versions refer to the package containing the caller or its deployment definition. For Pi use
the hub release containing the installed extension. Before 0.12.0 the inventory distinguishes
unverified deployments (`pending`) from confirmed old callers (`stale`). From 0.12.0, including
prereleases, each caller needs a deployed version at or above the minimum and the SHA-256
digest of its reviewed migration receipt. Record the installed revision, effective configuration
and redacted successful and rejected probes in that receipt.
Reviewers must verify the receipt against the rollout. The build checks its format and presence
without contacting live systems. Runtime identity checks apply at every version.

Run `cargo test -p hub --test tenant_cutoff` for boundary and mutation tests. Coordinate caller
changes and drain old instances before switching the gateway. Hold a release if any installed
copy or optional override remains unverified.

### Migrating a customized Pi provider

For a stopped, owner-managed installation, review the existing file and the expected result
independently. Record both SHA-256 digests before authorizing the change. Use a private copy
to rehearse the following commands. Keep every installation marked stale until readback and
an authenticated request confirm the running extension has switched.

```sh
python3 scripts/migrate-pi-tenant.py apply "$extension" "$before_sha256" "$after_sha256"
python3 scripts/migrate-pi-tenant.py rollback "$extension" "$before_sha256" "$after_sha256"
```

The commands are alternatives. Rollback restores the retired spelling and must stay out of
service with a strict gateway. Both operations require a regular, singly linked file owned by
the current user and the reviewed two occurrences (documentation and provider header).
For the disposable loopback test, run `python3 scripts/test-pi-tenant.py` with Pi on PATH.

## Build stamp

`build.rs` stamps the source commit and the cargo profile into the binary: `hub --version` prints
`hub <version> commit <sha> (<short>) profile <release|debug> opt-level <n>`, plus
` [uncommitted tree]` when the worktree was dirty (any `git status --porcelain` line counts: an edited tracked file, but also an untracked
file such as an uncommitted `Cargo.lock`) and ` [tree state unknown]` when it could not tell; the commit is the text `unknown`
when there is no git and no build argument, never empty. The deployed stack accepts an image only when this line says a full commit sha,
`profile release`, an optimised `opt-level` (1, 2, 3, s or z) and no bracketed marker (the webfold-saas-api stack's `accept-image.sh`
reads the line FROM the image); a debug build is refused. A Docker build context has no `.git`: pass
`--build-arg HUB_GIT_SHA=<sha>` (and `HUB_GIT_DIRTY=1` if the tree is dirty; without it the state is `unknown`). `/health` stays
unauthenticated and reports no version.
