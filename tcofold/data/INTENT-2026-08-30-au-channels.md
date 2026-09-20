# INTENT 2026-08-30 part 2 — Australian channel + auction-economics layer

Status: **RECORDED INTENT + SPEC ADDITION (part 2)** — appended to the operations-layer spec.
The user's governing instruction: record intention, gap-analyze (esp. opsfold/investfold), then
build only what's missing. This file records the AU-channel and auction-economics spec.

## The user's framing

> "The best deals are often not in normal retail search results; they appear as liquidation
> lots, ex-government stock, incomplete servers or private bulk clearances."
> Monitor four channels: **auction houses, ITAD companies, refurbishers, specialist parts
> dealers**. Auctions/ITAD = lowest price, refurbishers = better testing+warranty.

## Channel inventory to monitor (user's list)

**Refurbishers/retail-refurb** — Australian Computer Traders, 2nds Tech, PC LAN (e.g. DL380
Gen10 512GB w/ dual Gold 6240), Reboot IT (Melb/Springvale pickup), Recompute (1-yr parts+
labour warranty), Hybrid Hardware (working pulls; exact-as-pictured; accessories excluded),
XS Network Tech (Sydney-held), Techbuyer AU (premium new-ish), Reebelo (marketplace).

**Auction houses** — Grays (gov/corp liquidation; *lot-specific* terms), Pickles, Mason Gray
Strange (SA/Adelaide), ALLBIDS (ACT gov), Slattery (NSW/VIC/QLD), Ross's (WA/Perth),
AuctionFinder (aggregator, not seller).

**ITAD / private supply** — Cycle IT, ITC Asset Management (ISO 27001 / NIST 800-88 claims),
CirculaTech (chain-of-custody), Shred-X, Reused IT Storages (bulk buyback). Send a **retired
asset manifest** request (model/serial/CPU/RAM/cage/RAID/GPU/test status/location/quantity/
price/collection); seek the **pre-auction asset list**.

**Parts-focused** — Hybrid HW pulls, ACT components, 2nds Tech rails/caddies, PC LAN parts,
Reboot IT low-grade, ALLBIDS/Grays bulk pallets.

## The monitoring order (user's priority)

1..4 ACT, 2nds Tech, PC LAN, Reboot IT → 5..10 Grays, Pickles, ALLBIDS, Slattery, MGS,
Ross's → 11 Cycle IT/Reused IT (private) → 12 Techbuyer/Reebelo (price benchmark).

## Three-point valuation band (the core pricing idea)

```
P_floor             <  P_secondary_median            <  P_refurbished_retail
(auction/liquidation)  (eBay sold)                     (tested refurbisher)
```
- Auction lots = liquidation floor.
- Hybrid Hardware / working-pulls = working-parts floor.
- Recompute / ACT = tested-refurbished ceiling.
- eBay sold = secondary-market midpoint.
Interesting when `C_all-in < P_secondary_median − required_margin`, with hardware floors met.

## Formula set to implement (closed-form, all in one face)

**Auction all-in cost**
```
C_auction = P_hammer + P_buyer_premium + P_GST_adj + P_freight + P_collection + P_repair_allowance
```
Buyer premium: parameter (e.g. Grays 22%, Ross's 16.5%). GST treatment lot-specific. Freight/
collection can exceed hammer for heavy 2U/4U. Grays lot: 22% premium, GST-incl, no warranty,
as-is where-is, no cooling-off, buyer removes, photos = guides only — **store lot-specific terms**.

**Max hammer price before bidding**
```
H_max = (R_expected − C_freight − C_parts − C_testing − C_risk − Π_target) / (1 + b)
```
e.g. R=1200, fixed=250, target=200, b=0.165 → H_max ≈ (1200−250−200)/1.165 ≈ $644.

**Adjusted listed price (Hybrid-vs-Recompute style)**
```
P_adjusted = P_listed + P_missing_parts + P_shipping + P_expected_repair − V_warranty
```
Hybrid → raise missing/repair allowances; Recompute → add premium but cut failure reserve.

**Warranty value / risk-adjusted cost**
```
V_warranty = Pr(failure)·(C_repair + C_replacement + C_downtime)
C_risk-adjusted = C_all-in + C_failure_risk − V_warranty
```

**Part opportunity** (complete server → sell components)
```
Part_opportunity = (E[resale_value] − purchase − fees − shipping) / purchase
```

**Basis / net / margin** (also in INTENT part 1 · H, investfold already)
```
C_basis = P_server + P_parts + P_shipping + P_testing + P_repair
R_net   = P_sale − F_marketplace − P_outbound_shipping − P_packing − P_return_reserve
Profit  = R_net − C_basis ;  Margin% = Profit / R_net × 100
```

**Three scenarios** per candidate: Downside (P10 resale, higher repair), Normal (median sold,
expected power), Upside (P90 part-out/resale). Decide survivability under downside.

## Channel classification (source tier — do NOT treat all "refurbished" as equal)

| Source type | price | testing | warranty | risk |
|---|---|---|---|---|
| ITAD private lot | lowest | variable | minimal | high |
| Government auction | low | unknown | none | very high |
| Refurbisher | med/high | tested | 3–12 mo | lower |
| Parts dealer | med | pulls | varies | medium |
| Retailer | highest | new | strongest | lowest |

Store per-lot: buyer_premium_rate, gst_included, warranty_text, cooling_off_text,
inspection_available, delivery_available, collection_deadline, seller_identity, sale_location.

## Consumer-guarantee / ACL audit (recorded, not legal advice)

- Under $100K incl GST a business can be a "consumer" for guarantees, but the **resupply
  exception** (goods bought for resale) can remove them — critical for our resale use.
- Traditional agent-run auction: **most guarantees don't apply**; only title, undisturbed
  possession, no hidden debts survive. Misleading claims still prohibited.
- Warranty (seller promise) ≠ consumer guarantee (automatic) ≠ auction exclusion.
- Get legal/accounting advice before relying on the $100K threshold for resupply.

## What this maps to in fold (gap + rung)

| Spec piece | status | where |
|---|---|---|
| Channel/source-kind dimension | ❌ build NEW | tcofold::channel (this arc) |
| Auction economics (all-in, max-hammer, buyer premium) | ❌ build NEW | tcofold::channel |
| Three-point band (floor/median/ceiling) | 🟡 needs.cs covers median; build band | tcofold::channel + price |
| Part-opportunity score | ❌ build NEW | tcofold::channel |
| Warranty value + risk-adjusted cost | ❌ (tco has hardware condition only) | tcofold::channel |
| Observation carries source_channel | ❌ extend | needs::Observation |
| Cost basis / FIFO / margin | ✅ EXISTING (do not rebuild) | investfold::portfolio |
| Asset/change-log | ✅ EXISTING | opsfold::inventory |

## Build plan this arc

1. `tcofold::channel` — SourceKind tier enum + per-lot auction terms + formulas (all-in,
   H_max, P_adjusted, warranty value, risk-adjusted, part-opportunity, three-point band).
2. Extend `needs::Observation` with `source_channel: String` (refurbisher/auction/itad/etc).
3. `needs.homelab` gains `channel=` directives; sweep passes them through.
4. Unit tests: H_max with b=0.165 ≈ $644; all-in with 22% premium; part-opportunity; band ordering.