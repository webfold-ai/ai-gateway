# INTENT 2026-08-30 — the inventory / analytics / learning / resale-operations layer

Status: **RECORDED INTENT + SPEC ADDITION** — what the user asked to be built around the
webfold/tcofold watcher. This file is the spec the next arcs build against. It did not happen
until it is recorded here; a request that stays in chat log did not happen.

## The user's framing (verbatim intent)

> "The next layer is not another watcher; it is the inventory, analytics, learning and
> resale-operations layer around your watcher."
> "opsfold has most of this shit already just fyi in terms of features. but be sure to check
> and do gap analysis."

Two governing instructions:
1. **Record the intention, then create an addition to the spec** (this file).
2. **Gap-analyze the workspace (esp. opsfold/investfold) before building** — stand on existing
   faces, only build what's genuinely missing.

## The full spec (as the user stated it)

### A. Multi-market discovery (adapters, not core engine)
- secondhand-mcp adapter pattern (Facebook Marketplace, eBay, Depop, Poshmark) — copy the
  pattern, don't depend on the two-contributor repo unchanged.
- Official eBay MCP (`npm-public-api-mcp`) — API-*discovery* reference only, not a
  production data layer (1 commit, early-stage).
- Facebook/ad-hoc session-cookie sources = research references only (fragile, platform risk).
- Marketplace monitoring aside, our engine core stays on the **official Browse API** +
  existing webfold acquisition.

### B. Archival layer (evidence, not bookmarks)
- ArchiveBox-style preservation of expired listings: HTML, screenshot, PDF, WARC.
- Browsertrix for JS-heavy pages (probably overkill for ordinary eBay API results).
- **Data model must preserve**:
  `listing_id, source, observed_at, raw_title, raw_description, raw_images, raw_price,
  raw_shipping, normalised_config, valuation_version, model_version, evidence_snapshot`.
- `valuation_version` is REQUIRED: changing depreciation/CPU weights must not erase why an
  old listing got its score — reproducibility of past valuations.

### C. Component-level canonical entity resolution
- Related forms that must match into ONE canonical entity:
  `Xeon Gold 6130` · `Intel Xeon Gold 6130` · `Gold 6130 SR3B9` · `2x Xeon Gold 6130` ·
  `Dell 6130 pair` → `{ component_family: Intel Xeon Gold 6130, socket: LGA3647, cores: 16,
  launch_year: 2017, quantity: 2 }`.
- Matching score `M(a,b) = w_t·T + w_m·M + w_s·S + w_c·C` (title / model-number / spec /
  chassis-config similarity).
- **Auto-merge only when M ≥ 0.92; 0.70 ≤ M < 0.92 → human/AI review.**
- Rationale: don't compare an R740 (8 SFF bay) to an R740xd (12 LFF) as identical.

### D. Bundle / part-out valuation graph
- Bundle graph: `R740 ─┬─ 2× Platinum 8160 ├─ 128GB DDR4 RDIMM ├─ Tesla P4 ├─ PERC H740P
  ├─ 8× caddies └─ redundant PSUs`.
- `V_resale = max(V_complete, V_part-out)`, but expected value:
  `E[V_resale] = p_complete·V_complete + p_partout·V_partout` (never assume you always
  achieve the max theoretical part value).

### E. Auction end-price prediction
- `P_final ~ D(current_bid, time_remaining, watchers, seller_quality, comparable_sales)`.
- Report P10 / P50 / P90; **require C_net(P90) ≤ B** — don't alert on "cheap" auctions that
  inflate in the final minutes.

### F. Seller / transaction / freight risk (separate from hardware condition)
- `R_transaction = r_seller + r_return + r_shipping + r_description + r_payment`.
- Signals: feedback count, negative rate, returns accepted, "untested" wording, stock photos,
  missing serial, no power-on photo, contradictory CPU/core claims, international shipping,
  freight damage exposure, pickup-only.
- `C_risk-adjusted = C_net + Pr(failure)·C_failure + Pr(shipping_damage)·C_damage`.
- May legitimately move a TESTED A$700 above an UNTESTED A$500.

### G. Closed-loop learning / calibration
- Record per inspection/purchase: `predicted_price, actual_purchase_price, predicted_resale,
  actual_resale, predicted_power, measured_power, predicted_missing_parts, actual_missing_parts,
  predicted_confidence, outcome`.
- Calibration error `E_price = P_predicted − P_actual`; `E_resale = R_predicted − R_actual`.
- **Update the model only after enough observations** (min sample size + confidence
  intervals) — do NOT re-fit an R740 depreciation curve after one sale.

### H. Inventory cost basis (InvenTree / Snipe-IT patterns — EXISTING in investfold/opsfold)
- Track every physical part: `part_id, serial_number, server_id, purchase_cost,
  allocated_cost, condition, location, tested, resale_status, resale_price`.
- `C_basis = Σ C_part,i + C_freight + C_repair + C_labour`.
- `Profit = R_sale − C_basis − F_selling − C_shipping − C_return` — **no double counting**:
  a cheap R740 + separately-sourced RAM keeps the RAM's original cost basis (never treated
  as free).

### I. Liquidity / sell-through / time-to-sale
- `V_liquid = P50 · p(sell within H)`.
- `Sell-through = sold_comparables / (sold + active comparables)`.
- `E[R] = median_sale_price · sell-through_probability`.
- Survival model `Pr(T≤t) = 1 − e^{−λt}`, λ from discount-vs-median, reputation, listing
  quality, shipping, platform, category demand, complete-vs-part.
- Discount slow-movers: `R_effective = R_net · e^{−r·E[T_sale]}`.

### J. Image-versus-title contradiction detection (Label Studio for the dataset)
- Vision inspects: CPU count, DIMMs, caddies, PSUs, PCIe risers, RAID controller, front-bay
  layout, bent rails, missing bezels, asset tags / serial labels.
- `C_listing = w_t·C_text + w_i·C_image + w_s·C_spec` — title says "128GB" but photo shows
  eight 8GB DIMMs → flag.

### K. Geographic value (Australian delivered cost)
- `C_delivered = P_item + P_shipping + P_freight_risk + P_pickup_travel`.
- `C_pickup = distance · vehicle_cost_per_km + time_value` — 2U/4U heavy machines change
  rank materially; a cheap interstate server often loses to a more expensive local pickup.

### L. Portfolio / duplicate-exposure limits
- Do not recommend five similar servers; cap exposure per component-family / chassis class.
- Budget-gated aggregate.

### M. "Why this deal" explanation + uncertainty
- Alert must say WHY, with uncertainty ranges, e.g.:
  > R740 listing is A$180 below the estimated AU market median, but the advantage falls to
  > A$40 after likely caddies, freight and three-year power cost. Confidence: 64%. Main
  > uncertainty: unknown drive-bay configuration.
- The analytics/learning layer keeps model monitoring (Evidently-style drift on the
  deal-score model).

### N. Human approval gate
- No external action (buy/bid/contact) without human approval.

## Priorities the user listed (order they want)

1. Canonical component + server identity matching
2. Auction final-price prediction
3. Complete-vs-part-out optimisation
4. Seller/freight/return risk scoring
5. Versioned evidence snapshots
6. Actual-outcome feedback + calibration
7. "Why this deal" + uncertainty
8. Portfolio-level buying limits
9. AU pickup + freight economics
10. Human approval gate

## The user's stated stack guidance

- InvenTree (parts/stock/BOM/suppliers) — but opsfold/investfold already have the cost-basis +
  asset/inventory faces; verify before adopting.
- Snipe-IT (asset lifecycle) — same; opsfold inventory aggregator exists.
- NetBox (DCIM/topology) — the workspace has netfold / network inventory.
- DuckDB (analytical SQL over snapshots) — probably unnecessary in fold; the ledger + closed
  form covers it; revisit only if fold's own analytics can't.
- Evidently (drift) — closed-form monitoring in fold instead.
- Label Studio (labelling) — build a review-queue surface instead.
- ebay-scrapers / omkarcloud — reference for normalisation adapter only.

## The most important principle the user underlined

> "Use sell-through rate. Use E[R]. Do not treat every theoretical resale price as guaranteed.
> The most useful final output is: Buy: R740 at A$620. Ready cost: A$735. Three-year power:
> A$1,690. Expected resale: A$510, 72% prob sale within 60 days. Net three-year: A$1,915.
> Best alternative: DL380 Gen10 at A$480 — A$260 lower expected ownership cost. Main
> uncertainty: front-bay configuration not visible."

That moves the project from "find cheap listings" to **optimise capital, capability,
liquidity and resale risk**.