# langwatch-386 - the recovered deploy recipe

The compose files and the ai-gateway serving config for the `langwatch-386` stack on
the build box (`10.0.63.10`). The host copies were lost; these are re-created from the
running containers (`docker inspect`: image, entrypoint, command, user, workdir, ports,
mounts, volumes, networks, healthchecks, restart policy, `depends_on`) and from the
compose labels the containers still carry.

| file | what it is |
| --- | --- |
| `compose.yml` | the main stack: app, workers, langwatch_nlp, langevals, postgres, redis, clickhouse |
| `aigw.yml` | the gateway half: aigw and aigw-mock (project `langwatch-386`, env file `aigw/aigw.env`) |
| `aigw/config.yaml` | the ai-gateway serving config TEMPLATE: credentials are `${NAME}`, and it carries the spend-ledger plugin |
| `aigw/aigw-env.template` | every variable name the gateway reads - names only, never a value |
| `src-env.template` | every variable name the main stack reads - names only, never a value |
| `dry-spend-ledger-test.sh` | the dry-instance test of the spend ledger and the span shape (runs on the box) |

## Env is carried by name, never by value

No env file is committed and no value appears in any file here. Compose loads the
host's own files (`src.env`, `aigw/aigw.env`); the `environment:` entries in
`aigw.yml` are bare names, so a value can only come from the env file or the caller's
shell. The gateway config's `${NAME}` placeholders are substituted at load time and a
missing name is a startup error, never an empty value.

Values move by script, not by ask: `docker inspect` the running container into a `0600`
env file, hand that file to `docker run --env-file`, delete it afterwards. The item 715
receipts (`~/.cache/item715-redeploy/`) are that procedure.

## The spend ledger

`aigw/config.yaml` configures the `spend-ledger` plugin on the serving pipeline. It
enforces the per-tenant (and per-lane) ceiling before the upstream call, charges the
real token usage - streamed chunks included - and exposes the caller's own rows at
`GET /api/v1/spend`. The span it meters carries `gen_ai.usage.cost_estimate_cents` and
`gen_ai.usage.cost_usd` from the same cents (one conversion, `pipelines::otel::cents_to_usd`),
which is the attribute the trace ledger normaliser reads.

The serving config on the box has carried the plugin since the 2026-12-20 11:53
`apply-config` (sha256 `6548f776...`), so the deployed gateway now meters its traffic.

### The dry test

`dry-spend-ledger-test.sh` runs a throwaway instance of the deployed image
(`wf-aigw:main-edd226d`) with the same plugin set, a local mock upstream and a local
OTLP receiver. It never touches the serving container or its config. Run it on the box:

```sh
bash ~/item715/dry-spend-ledger-test.sh
```

Measured on 2026-12-20 (box):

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
agree with each other (2 cents / 0.02 USD), so the item's attribute agreement holds,
but the charged amount can exceed the priced usage. A refund path in the quota kernel
is the fix; it is not in this change.

## Running it

```sh
# main stack (creates the langwatch-386_default network)
docker compose -f compose.yml --env-file src.env up -d
# gateway half (the network must exist)
docker compose -f aigw.yml --env-file aigw/aigw.env up -d
```

The serving `aigw` container was last replaced by the item 715 redeploy script
(`docker run`, receipts in `~/.cache/item715-redeploy/`), not by compose, so
`compose up` would recreate it. Use the script for a running deployment; use
`aigw.yml` for a clean rebuild.

## Recovered details worth knowing

- `app` and `workers` share the `stored-objects` volume; `postgres` uses `db-data`,
  `clickhouse` `clickhouse-data`, `redis` `redis-data`.
- `app`, `workers` wait on healthy `clickhouse`, `postgres`, `redis`.
- `langwatch-386-redis-1` is `Exited (255)`; `redis:alpine` and a `redis-cli ping`
  healthcheck are the reconstruction (the container was not running to inspect).
- `app` is published on `38600:5560`, `aigw` on `127.0.0.1:38682:3000`,
  `aigw-mock` on `127.0.0.1:38681:8081`; the rest are internal only.
