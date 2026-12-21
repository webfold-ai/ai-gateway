# The usage meter: rated events, the spend fold, and the estimate projection

Status: implemented in `src/pipelines/usage_events.rs` and wired through
`src/pipelines/spend_ledger.rs`. Operately task
`item-739-the-spend-ledger-C4SL75Yi5iblu28ch4UHyx` (Sanguine space).

## The problem this replaces

The stream meter charged the pre-usage prompt fallback (`content-length / 4`) at span start and
then only ever added to it: `delta_cost = cost_total.saturating_sub(charged_cents)` is zero when
the provider's later usage chunk is authoritative but *lower*, so the estimate stayed in the
ledger. Measured: 10 tokens at 100 cents per 1k price to 1 cent, the ledger held 2. The first
repair kept a `charged_cents` per request and reversed the difference with an explicit
correction entry; the owner's verdict (item 739) was that a spend ledger which charges an
estimate and corrects it later is naive next to the billing stack and the other agent gateways,
and that patch was closed unmerged (PR 64).

The rule that came out of the billing work (items 203 / 367): **a ledger entry equals the
authoritative charge once known; a fallback is an estimate that is superseded, never a second
charge.** This design goes one step further: the estimate is never charged at all, so there is
nothing to correct.

## The record layer: the usage meters the billing stack reads

The ai-gateway depends on neither `iotadb` nor the saas-api; its record layer choices are the
ones already in the org. The two candidates in the item were:

* **The saas-api usage meters** (`webfold-saas-api`: `src/usage.rs`, `src/billing/openmeter.rs`,
  `src/billing/settlement.rs`, the read surface `src/usage_surface.rs` at
  `GET /v1/usage/meters`). This is what the billing stack consumes: a gateway call is recorded
  as the `llm.tokens` meter (`src/ai_gateway.rs`), the event is a CloudEvent posted to
  OpenMeter's `POST /api/v1/events` keyed by the CloudEvent `id` + `source`, and settlement
  reads the meter totals for one closed period, prices them with the catalogue term and posts
  one guarded debit per meter with a reference derived from `(tenant, period, meter)`, walking a
  persisted watermark over the paged ledger.
* **The `iotadb::experiment` event log** (`iotadb/src/experiment`): an append-only event log as
  the write-ahead log (fsync before the acknowledgement, idempotent by event id) with the lake as
  its content-addressed projection. It is the right shape for an experiment record; it is not
  where billing reads.

**Chosen: the usage meters.** `UsageSink` delivers each event as the same CloudEvent
`webfold-saas-api` posts (`OpenMeterSink`, configured by `OPENMETER_URL` / `OPENMETER_API_KEY` /
`OPENMETER_SOURCE`), because that is the store the settlement and the invoice read. Mirroring
`iotadb::experiment`'s log-then-projection discipline locally is useful (our `UsageEventLog` is
the same append-only, idempotent-by-id log), but making it the record would put the gateway's
usage in a store the billing stack does not read, and the two would have to be reconciled
forever.

The gateway keeps its own append-only log of the same events because `/spend` must be foldable
in-process and the guard needs an estimate now; the log is a projection source, and the sink is
how the record reaches the billing store. If `OPENMETER_URL` is unset the sink is the null sink:
the event is still recorded locally, and delivery is simply not configured.

## Our schema (`webfold.usage.v1`)

One immutable event per request, `RatedUsageEvent`:

| field | meaning |
|---|---|
| `schema` | `webfold.usage.v1` |
| `request_id` | the idempotency key, minted once at admission (UUID) |
| `tenant` | the authenticated tenant |
| `key` | the calling key / lane (`x-webfold-lane`), when carried |
| `meter` | `llm.tokens` - the meter the saas-api already records a gateway call under |
| `model` | the served name the gateway routed to |
| `provider` | the provider that served it |
| `tokens_input` / `tokens_output` / `tokens_cached` | token classes; `cached` is a subset of input |
| `latency_ms` | from admission to the record |
| `price_version` | the exact price applied, e.g. `cents-per-1k=100:currency=USD` |
| `cost_cents` | the rated cost |
| `estimated` | `true` when the provider sent no usage: the count is the fallback and the cost is an explicit unknown |
| `occurred_at` | Unix seconds (the fold's day key is UTC) |

`append` refuses a `request_id` it already holds, so a retry or a re-delivery is the same record
and never a second charge.

## The projections

* **`/spend` is a fold.** `UsageEventLog::fold` groups a tenant's events by `(model, key, day)`
  and sums the token classes and the cost, splitting out `estimated_cents`. An event whose
  provider sent no usage is counted in `estimated_events` and `estimated_cents` and is **never**
  added to `cost_cents`: an estimate is not a charge. It is a pure function of the append-only
  log: recomputable, never mutated. `GET /spend` returns it for the authenticated tenant only.
* **The estimate is a separate, labelled projection.** `EstimateProjection` holds one row per
  open request, every row `estimated: true` by construction - including once the provider's
  usage has arrived, because a projection is still an estimate until the event settles.
  `StreamMeter::settle` updates it from the stream so far and the budget guard checks
  `spent + projected` against the ceiling; it never writes the ledger. `GET /spend/estimates`
  exposes it. When the stream ends, the settled event is appended (which clears the estimate)
  and is the only thing charged.
* **A disconnect finalizes the event.** A client that goes away drops the stream and the meter
  without running its end path; `Drop for StreamMeter` appends the partial usage as a labelled
  event (still `estimated` unless the provider's usage had arrived) and clears the projection.
  Nothing is left in flight, and nothing unmeasured is charged.
* **No-usage is an explicit unknown.** A stream with no provider usage chunk produces an event
  with `estimated: true` and the fallback token count; the cost is labelled, not fabricated as
  authoritative, and it is not posted to the settlement meter. LangWatch's spend events have
  the same idea: a request whose outcome never arrives is recorded as `settled` with an unknown
  cost and `needs_reconciliation`.

## Delivery, identity and durability

* **One owner per call (the ownership rule).** The saas-api's gateway proxy
  (`webfold-saas-api`'s `src/ai_gateway.rs`) already records a gateway call as the `llm.tokens`
  meter after the call returns. A call that comes through it carries the `x-ptyktos-member`
  header it sets; the gateway records that call with `billing_owned: true` and does **not** post
  it to the meter store. A call made directly to the gateway has no such header and is posted.
  The rule is on the event, so the record says who owns the charge.
* **The idempotency key is the caller's identity, not a fresh UUID.** The gateway honours
  `x-request-id`: the key is `<tenant>:<x-request-id>` (tenant-scoped so tenants cannot
  collide), and only a caller that sends no id gets a generated UUID. A retry that repeats the
  header is the same event and charges once.
* **Delivery has an outbox, not a log line.** A failed post is counted
  (`ptyktos_gateway_usage_delivery_failures_total`), kept in a bounded outbox
  (`ptyktos_gateway_usage_outbox_pending`; the overflow is counted in
  `ptyktos_gateway_usage_events_dropped_total`, never silent) and retried by
  `UsageRecorder::retry_pending`.
* **The fold survives a restart through a durable local copy.** With `USAGE_EVENT_LOG` set,
  `UsageEventLog` appends each event as one JSON line and `fsync`s it before returning, and a
  reopened log reads them back - the fold is recomputed from that copy. OpenMeter remains the
  billing record; the local copy is what makes the projection recomputable without it.


## Correspondences

**OpenMeter** (`https://openmeter.io/docs/metering/overview`,
`https://openmeter.io/docs/billing/overview`): a *meter* aggregates usage of a *subject* over
time; an *event* is a single usage event; the *subject* identifies the consumer. Ours: meter
`llm.tokens`, subject the tenant, one event per request, with the rated fields in `data` beside
`value`. OpenMeter is the record; our fold is a local projection of the same events.

**LiteLLM** (`https://docs.litellm.ai/docs/proxy/cost_tracking`): it writes one spend-log row per
request (`LiteLLM_SpendLogs`, carrying the API key hash, the user, the team id and
`response_cost`), returns `x-litellm-response-cost`, and checks budgets against the aggregated
spend for the key / team / user. Ours: the event is the spend-log row (request id, tenant, key,
model, provider, tokens, cost, price version), the budget guard checks the same aggregated
figure, and we add what the row-only design cannot do: the fold is recomputable and idempotent.

**LangWatch** (`https://langwatch.ai/docs/ai-gateway/billing-events`,
`https://langwatch.ai/docs/ai-gateway/budgets`,
`https://langwatch.ai/docs/ai-gateway/cookbooks/metering-and-rebilling`): a spend event per
gateway request - tokens by class, cost, virtual key, end user - final after the provider
answers; budgets are a USD cap per scope checked against the ClickHouse spend ledger; a
settled event with unknown cost is explicitly marked for reconciliation. Ours follows the same
shape: one event, final usage authoritative, the estimate a labelled projection, and the record
the only source of the fold.

**The billing stack** (`webfold-saas-api`): `src/usage.rs` (the meter list and the event
identity), `src/billing/openmeter.rs` (CloudEvent ingest, idempotent on id + source),
`src/billing/settlement.rs` (arrears per tenant / period / meter, reference-keyed idempotent
debit, the watermark), `src/billing/formance.rs` (the ledger), `src/usage_surface.rs` (the
`/v1/usage` read surface), `docs/billing/PREPAID-WALLET.md` (the owner's wallet decisions).

## What was removed

* The pre-usage prompt fallback charge and the correction entry: no `Op::CorrectSpend`, no
  `corrected_cents`, no correction metric. The fallback remains only as a labelled estimate
  (the guard and the `estimated` event field).
* The per-chunk ledger mutation. The stream now appends one event and charges it once; a
  stream cut at the ceiling charges the remaining headroom once and returns the typed refusal.

## Tests

* `pipelines::usage_events`: idempotency by request id, the fold's grouping and sums, the
  estimate split, the estimate projection is not the ledger, the CloudEvent shape.
* `pipelines::spend_ledger`: the three dry-instance shapes of PR 64 as one fold - lower
  (authoritative 3 is the only charge), higher (10), no usage (the fallback cost, labelled
  estimated) - plus the same request id twice does not double, and the log fold is recomputable
  from the events.
* The platform tests in `pipelines::pipeline`: `/spend` is the fold, the cut is typed, the
  estimate is visible but uncharged.
