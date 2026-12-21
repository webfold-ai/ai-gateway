# langwatch-386 - the recovered deploy recipe

The compose files and the ai-gateway serving config for the `langwatch-386` stack on
the build box. The host copies were lost; these are re-created from the running AND
stopped containers (`docker inspect` reads a stopped container too: image, entrypoint,
command, user, workdir, stop_signal, ports, mounts, volumes, networks, healthchecks,
restart policy, `depends_on`) and from the compose labels the containers still carry.

| file | what it is |
| --- | --- |
| `compose.yml` | the main stack: app, workers, langwatch_nlp, langevals, postgres, redis, clickhouse |
| `aigw.yml` | the gateway half: aigw and aigw-mock (project `langwatch-386`, env file `aigw/aigw.env`) |
| `aigw/config.yaml` | the ai-gateway serving config TEMPLATE: credentials are env placeholders, and it carries the spend-ledger plugin |
| `aigw/aigw-env.template` | every variable name the gateway reads - names only, never a value |
| `src-env.template` | every variable name the main stack reads - names only, never a value |
| `read-live-facts.py` | read-only: the project containers' facts from `docker inspect` (env NAMES only) |
| `compare-live.py` | field-by-field comparison of these compose files against a live-facts reading |
| `dry-spend-ledger-test.sh` | the dry-instance test of the spend ledger and the span shape (runs on the box) |

## Env is carried by name, never by value

No env file is committed and no value appears in any file here. Compose loads the
host's own files; the `environment:` entries in `aigw.yml` are bare names, so a value
can only come from the env file or the caller's shell. The gateway config's
placeholder names are substituted at load time and a missing name is a startup error,
never an empty value.

Values move by script, not by ask: `docker inspect` the running container into a `0600`
env file, hand that file to `docker run --env-file`, delete it afterwards. The item 715
receipts (`~/.cache/item715-redeploy/`) are that procedure.

## The spend ledger

`aigw/config.yaml` configures the `spend-ledger` plugin on the serving pipeline. It
enforces the per-tenant (and per-lane) ceiling before the upstream call, charges the
real token usage - streamed chunks included - and exposes the caller's own rows at
`GET /api/v1/spend`. The span it meters carries `gen_ai.usage.cost_estimate_cents` and
`gen_ai.usage.cost_usd` from the same cents (one conversion,
`pipelines::otel::cents_to_usd`), which is the attribute the trace ledger normaliser
reads.

The serving config on the box has carried the plugin since the 2026-12-20 11:53
`apply-config` (sha256 `6548f776...`), so the deployed gateway meters its traffic.

The template is a SHAPE, not a drop-in: it uses placeholder names where the deployed
file has literal values, so deploying it with the carried env would fail at startup on
the first name the env does not define - by design. On the box `aigw/config.yaml` IS the
deployed config; the copy in this repo is the template.

### The dry test

`dry-spend-ledger-test.sh` runs a throwaway instance of the deployed image with the
same plugin set, a local mock upstream and a local OTLP receiver. It never touches the
serving container or its config. Run it on the box:

```sh
bash dry-spend-ledger-test.sh wf-aigw:main-edd226d
```

Measured on 2026-12-20:

```
dry gateway healthy on 127.0.0.1:39101 (image wf-aigw:main-edd226d)
completion: 3 SSE data lines
/spend rows: 1  tenant=item715-dry spent_cents=2 limit_cents=10000 admitted=2 denied=0
span: gen_ai.request.model=minimax/MiniMax-M3
      gen_ai.usage.cost_estimate_cents=2
      gen_ai.usage.cost_usd=0.02
      gen_ai.usage.total_tokens=10
      webfold.tenant=item715-dry
PASS: the spend ledger charged 2 cent and the span carried cost_usd 0.02 for tenant item715-dry
```

**A finding to fix separately:** the measured usage is 10 tokens, which the configured
price (100 cents / 1k tokens) prices at 1 cent, but the meter charged 2. The stream
meter charges the request's prompt-token fallback (`content-length / 4`) on the first
chunk, before the provider's authoritative usage chunk arrives, and a later settle
never refunds a lower authoritative cost (`saturating_sub`). The span and the ledger
agree with each other, but the charged amount can exceed the priced usage. A refund
path in the quota kernel is the fix; it is not in this change.

## Apply and rollback

The deployment directory on the box is the working dir of both compose projects; the
env files there are `src/.env` (main stack) and `aigw/aigw.env` (gateway half).

**Before any apply, keep the current copy - that copy is the rollback:**

```sh
cd <the deployment directory>
stamp=$(date +%Y%m%dT%H%M%S)
cp -p compose.yml "compose.yml.$stamp" && cp -p aigw.yml "aigw.yml.$stamp"
```

### A. The aigw service only (the safe, narrow apply)

```sh
docker compose -f aigw.yml --env-file aigw/aigw.env up -d --no-deps aigw
```

`--no-deps` and the explicit service keep aigw-mock and every container of the main
stack untouched. Even so this RECREATES `aigw` (it is not a compose-managed container
today: it was last created by `docker run` in the item 715 redeploy), so it is a real
restart of the serving gateway.

Rollback, in order of preference:

1. `./redeploy-aigw.sh rollback` (on the box at `~/item715/`) - stops the new
   container, renames the kept `aigw-previous-<stamp>` back and starts it; it prints
   the `/health` result. Use it when the apply was the one the script deployed.
2. Otherwise the kept copy plus the same command:
   `cp -p aigw.yml.<stamp> aigw.yml && docker compose -f aigw.yml --env-file aigw/aigw.env up -d --no-deps aigw`.

### B. The whole stack

```sh
docker compose -f compose.yml --env-file src/.env up -d
```

This is NOT a no-op for the running stack: it recreates every service whose definition
changed - `app`, `workers` and `redis` included (their stored healthcheck is the
literal `${...}` expression and redis's restart policy differs from a resolved
compose), with the app and workers downtime that implies. Run it only in a window that
accepts that.

Rollback:

```sh
cp -p compose.yml.<stamp> compose.yml
docker compose -f compose.yml --env-file src/.env up -d
```

(That recreates the services back to the kept definitions. If a service must come back
byte-identically and compose cannot, the container it replaced is the fallback - check
`docker ps -a` before the apply.)

## Recovered details worth knowing

- `app` and `workers` share the `stored-objects` volume; `postgres` uses `db-data`,
  `clickhouse` `clickhouse-data`, `redis` `redis-data`.
- `app`, `workers` wait on healthy `clickhouse`, `postgres`, `redis`.
- **Redis is absent from the box today.** The independent review read it while it was
  `Exited (255)`: restart policy `no`, healthcheck `[CMD, redis-cli, ping]`. Those two
  fields (and only those) are the review's reading, not a guess; a fresh container
  would need its own inspect.
- `app` is published on `38600:5560`, `aigw` on `127.0.0.1:38682:3000`,
  `aigw-mock` on `127.0.0.1:38681:8081`; the rest are internal only.
- `postgres` stops on SIGINT (`stop_signal: SIGINT`).

## The field comparison

On the box, read the live facts (read-only, env names only), then compare:

```sh
python3 read-live-facts.py > live-facts.json
python3 compare-live.py live-facts.json
```

It compares, per service, image, entrypoint, command, user, workdir, stop_signal,
restart policy, every healthcheck field, ports, expose (one way), depends_on
conditions, mounts and the env file path. Last run: **8 services live (redis absent,
the two review-read fields checked) + 9 authored, 0 hard mismatches**.
