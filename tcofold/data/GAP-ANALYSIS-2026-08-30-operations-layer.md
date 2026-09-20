# GAP ANALYSIS 2026-08-30 — operations-layer spec vs existing fold/opsfold/investfold faces

Companion to `INTENT-2026-08-30-operations-layer.md`. Method: `find-primitive.sh` + reading
the actual modules (functions, not headers). The user's own claim — "opsfold has most of this
shit already" — is largely CONFIRMED for the financial/asset core; the genuinely missing layer
is identity matching, auction/end-price modeling, transaction risk, calibration, and the
explanation surface.

Legend: ✅ built & read · 🟡 partial/build-on · ❌ missing (build new in fold).

## Feature × status

| Spec item (from INTENT) | status | where (READ) |
|---|---|---|
| **H. Inventory cost basis** (every part: purchase_cost → C_basis → Profit, FIFO, no double count) | ✅ | `investfold/src/portfolio.rs`: `Lot{quantity,cost_basis,acquisition_ms}`, `Position::add_lot/ cost_basis/ reduce_fifo` — FIFO lots, per-lot basis, fee-inclusive costs. Exact spec H. |
| **H. Asset / supplier layer** (InvenTree/SnipeIT-style) | ✅ | `opsfold/src/inventory.rs`: `GlobalId` (parts/assets/stock discriminator), `ChangeRecord` (per-object change log w/ before/after/diff), `aggregate`/`resolve`/`search` routes, `FieldSpec`/`KindSpec` catalogue. The aggregator over Part-DB/SnipeIT/InvenTree lives here. |
| **Returns / performance** (XIRR/TWR) | ✅ | `investfold/src/portfolio.rs`: `xirr(account, final_value, end)`, `twr(account, prices)`. Values a server-lot's proceeds over time. |
| **C. Canonical component identity** (M(a,b) ≥ 0.92 merge) | ❌ | No entity-resolution / matching scoring face anywhere. `spec::parse_title` + `cpu_data` resolve ONE title; no canonical family, no quantity, no score. NEW. |
| **D. Part-out valuation** (`max(V_complete,V_partout)` + `E[V]=p·V`) | 🟡 | `tco::resale_estimate` computes complete vs part-out and takes min/net (seed formula), but no **part-out probability** `p`, no bundle graph nodes. Build the probability + graph on tco. |
| **E. Auction end-price P10/P50/P90** + `C_net(P90)≤B` | ❌ | No auction (bids/end time) model. `ebay_au` reads SRP auction prices as fixed. NEW. |
| **F. Seller/transaction/freight risk** (untested-vs-tested re-rank) | ❌ | `tco.rs` has hardware `condition_priority` only; no transaction-risk term, no `C_risk-adjusted`. NEW. |
| **G. Closed-loop calibration** (predicted vs actual, min-sample refit) | ❌ | No purchase_outcome ledger, no E_price/E_resale. NEW (`PriceHistory` in tcofold::price is a start for the price axis only). |
| **I. Liquidity / sell-through / time-to-sale** | 🟡 | `tcofold::price::PriceHistory` (series, weighted median) is the price axis seed; no sell-through ratio, no survival `1−e^{−λt}`, no `R_effective = R·e^{−rE[T]}`. Build survival + sell-through in tcofold. |
| **J. Image-vs-title contradiction** | ❌ | No vision layer. `listing.image_url` now captured (ebay_au) but not inspected. NEW (Label-Studio-analogue review queue). |
| **K. AU delivered cost** (freight risk + pickup travel) | 🟡 | `equivel`? no. Currently `ready = price + delivery + missing`. No pickup distance / freight-risk term. Add to tco/needs. |
| **L. Portfolio / duplicate-exposure limits** | 🟡 | `investfold` has account/portfolio structure but server-specific class-cap limits not modeled. Could set on `fleet`/needs. |
| **M. "Why this deal" + uncertainty** | 🟡 | `tco.rs` prints columns; no confidence band, no human explanation string. NEW surface. |
| **N. Human approval gate** | ❌ | No confirmation/approval step anywhere in the sweep (it's all offline scoring). NEW (CLI gate in the sweep). |
| **A. Multi-market discovery** | ❌ | webfold social has DuckDuckGo/web; no FB/Depop/Poshmark adapters (and FB is research-only per user). Keep eBay-centered; adapter pattern reference only. |
| **B. Archival evidence + valuation_version** | 🟡 | webfold `scrape`/headless can capture; `tcofold::needs::Observation` has no evidence snapshot or valuation_version column. Add version + evidence fields. |
| Auction/bid/watchers extraction | ✅ | `ebay_au` parser now extracts `watchers`, `purchase_type` (Buy It Now / or Best Offer), `image_url` — the raw inputs E and J need. |

## Verdict on the user's claim

CONFIRMED: **investfold holds the entire cost-basis + returns layer (H, profit, XIRR/TWR) and
opsfold holds the asset/inventory/change-log aggregator (H)**, and tcofold now extracts the raw
auction/price/watcher/image evidence (E/J inputs). The user was right that much of the financial
core already exists and should be stood on, not re-built.

## Genuinely missing — the build list (priority order per user)

1. **Component identity** (`tcofold::match_`): canonical family, M(a,b) scoring, auto-merge ≥0.92, review 0.70–0.92.
2. **Auction end-price model** (`tcofold::tco`): P10/P50/P90 from current-bid + watchers + seller + time-remaining; `C_net(P90)≤B` gate.
3. **Transaction risk** (`tcofold::tco`): `R_transaction` from seller/return/shipping/untested signals → `C_risk-adjusted` re-rank.
4. **Part-out probability + bundle graph** (extend `tco::resale_estimate`): `E[V] = p_complete·V_complete + p_partout·V_partout`.
5. **Calibration ledger** (`tcofold`): purchase_outcome rows, E_price/E_resale, min-sample refit gate.
6. **Liquidity + time-to-sale** (`tcofold::price` extend): sell-through ratio, `Pr(T≤t)=1−e^{−λt}`, `R_effective`.
7. **Evidence + valuation_version** (extend `needs::Observation`): archive snapshot + version so old scores are reproducible.
8. **"Why this deal" + uncertainty** and **human approval gate** (sweep surface).
9. **AU freight/pickup cost** + **duplicate-exposure cap**.

NOT building now (per my own gate, and user's "check, don't depend"): DuckDB (fold ledger
suffices), Label Studio (build the review queue in fold), Evidently (closed-form drift in
fold), InvenTree/SnipeIT adoption (opsfold/investfold already cover the faces).

## Rung to stand on

- Cost basis / FIFO / XIRR/TWR → **investfold`portfolio`** (do NOT rebuild).
- Asset/lifecycle/change-log → **opsfold`inventory`**.
- Price series → **tcofold`price`**. Evidence extraction → **webfold`ebay_au`/`watch`**.
- All NEW closed-form work lands in **tcofold** (identity, auction model, risk, calibration,
  liquidity), keeping SEED-2/FACE-2.