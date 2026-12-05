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

## Tenant header window (platform-token mode)

The trusted platform proxy presents `AI_GATEWAY_PLATFORM_TOKEN` as the bearer together with a verified tenant header.

| release | `x-webfold-tenant` | `x-ptyktos-tenant` |
|---|---|---|
| 0.10.x and 0.11.x | accepted | accepted, marked deprecated: response header `x-webfold-deprecation` (both gates), plus one warning per process on the servelet gate |
| 0.12.0 and later | required | refused: 401 with the body `x-ptyktos-tenant was removed in 0.12.0: send x-webfold-tenant`, whatever the new header says |

Both headers sent must name the same tenant; if they differ the request is 401 (never resolved to either). A tenant header that is not
readable text (not UTF-8 / not visible ASCII), a blank one, an invalid tenant value, or the same header sent twice with different values
is refused (401), also when the other header is valid. The rule lives in one function (`auth::platform_tenant_at`) used by both gates (the
axum middleware and the servelet gate); both are tested against the same case table (`auth::tests::GATE_CASES`), once inside the window and
once after the cutoff.

**The cutoff is code, not a date in a document.** `auth::old_header_accepted(version)` is true before `OLD_TENANT_HEADER_REMOVED_IN`
(0.12.0) and false from it (an unreadable version fails closed); `AppState.accept_deprecated_tenant_header` carries the running binary's
decision to both gates. A `const` assertion in `src/auth.rs` fails the BUILD when this crate's own version (`CARGO_PKG_VERSION`) is at or
past 0.12.0 while the deprecated-header branch still exists, so the version cannot be bumped without removing the branch. To bump to
0.12.0: delete `DEPRECATED_TENANT_HEADER`, the old arms of `platform_tenant_at`, the deprecation marker in both gates and
`GateCase::after_cutoff` (the table then has one expectation), then delete the assertion.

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
