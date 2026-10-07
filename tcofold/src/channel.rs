//! channel — the Australian channel + auction-economics face.
//!
//! Records INTENT-2026-08-30-au-channels. Closed-form only; no new deps.
//!
//! Models the four acquisition channels (auction houses, ITAD/private, refurbishers, parts
//! dealers) with their different testing/warranty/risk tier, and the auction economics the
//! user specified:
//!
//!   C_auction = P_hammer + buyer_premium + GST_adj + freight + collection + repair_allowance
//!   H_max     = (R_expected − C_freight − C_parts − C_testing − C_risk − Π) / (1 + b)
//!   P_adjusted= P_listed + missing_parts + shipping + repair − warranty_value
//!   V_warranty= Pr(failure)·(C_repair + C_replacement + C_downtime)
//!   C_risk-adj= C_all-in + C_failure_risk − V_warranty
//!   Part_opp  = (E[resale] − purchase − fees − shipping) / purchase
//!   band      = P_floor < P_secondary_median < P_refurbished_retail

use crate::needs::Observation;

/// Channel tier — the user's "do not treat all refurbished as equal" classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Refurbisher, // tested, 3-12mo warranty, medium-high price
    Auction,     // gov/corp liquidation, low price, minimal testing, no warranty
    Itad,        // private asset-disposition lots, lowest, variable, high risk
    PartsDealer, // working pulls, medium price, varies
    Private,     // Gumtree/FB private sale — title-only protections
    Retailer,    // new / fully refurb, strongest warranty, highest price
}

impl SourceKind {
    pub fn label(&self) -> &'static str {
        match self {
            SourceKind::Refurbisher => "refurbisher",
            SourceKind::Auction => "auction",
            SourceKind::Itad => "itad",
            SourceKind::PartsDealer => "parts-dealer",
            SourceKind::Private => "private",
            SourceKind::Retailer => "retailer",
        }
    }

    /// Risk multiplier on failure probability (0..1 scale).
    pub fn risk(&self) -> f64 {
        match self {
            SourceKind::Itad | SourceKind::Private => 0.30,
            SourceKind::Auction => 0.25,
            SourceKind::PartsDealer => 0.15,
            SourceKind::Refurbisher => 0.06,
            SourceKind::Retailer => 0.02,
        }
    }

    /// Whether a tested/warranty-backed guarantee is typical.
    pub fn warranty(&self) -> bool {
        matches!(self, SourceKind::Refurbisher | SourceKind::Retailer)
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "refurbisher" => Some(SourceKind::Refurbisher),
            "auction" => Some(SourceKind::Auction),
            "itad" => Some(SourceKind::Itad),
            "parts" | "parts-dealer" => Some(SourceKind::PartsDealer),
            "private" => Some(SourceKind::Private),
            "retailer" => Some(SourceKind::Retailer),
            _ => None,
        }
    }
}

/// Lot-specific auction terms — the user's "store the actual sale page, not one Grays rule".
#[derive(Debug, Clone, Default)]
pub struct AuctionTerms {
    pub buyer_premium_rate: f64, // 0.22 = 22%
    pub gst_included: bool,
    pub warranty: bool,
    pub inspection_available: bool,
    pub delivery_available: bool,
    pub freelance: bool, // freight / collection required
}

impl AuctionTerms {
    /// The all-in auction cost the buyer actually pays.
    /// C_auction = hammer + premium + GST_adj + freight + collection + repair_allowance
    pub fn all_in(&self, hammer: f64, freight: f64, collection: f64, repair_allowance: f64) -> f64 {
        let premium = hammer * self.buyer_premium_rate;
        let gst = if self.gst_included || self.freelance {
            0.0
        } else {
            (hammer + premium) * 0.10
        };
        hammer + premium + gst + freight + collection + repair_allowance
    }

    /// Max hammer before bidding with expected net resale R, fixed costs F, target profit Π.
    /// H_max = (R − C_freight − C_parts − C_testing − C_risk − Π) / (1 + b)
    pub fn max_hammer(
        &self,
        r_expected: f64,
        freight: f64,
        parts: f64,
        testing: f64,
        risk: f64,
        profit_target: f64,
    ) -> f64 {
        (r_expected - freight - parts - testing - risk - profit_target)
            / (1.0 + self.buyer_premium_rate)
    }
}

/// Warranty value and risk-adjusted cost (INTENT: V_warranty, C_risk-adjusted).
#[derive(Debug, Clone, Default)]
pub struct RiskModel {
    pub failure_prob: f64, // Pr(failure) over ownership
    pub rep_freight: f64,
    pub replace_cost: f64,
    pub downtime_cost: f64,
}

impl RiskModel {
    pub fn warranty_value(&self) -> f64 {
        self.failure_prob * (self.rep_freight + self.replace_cost + self.downtime_cost)
    }

    /// C_risk-adjusted = C_all-in + C_failure_risk − V_warranty
    pub fn risk_adjusted(&self, all_in: f64, warranty_present: bool) -> f64 {
        all_in + self.failure_prob * self.replace_cost
            - if warranty_present {
                self.warranty_value()
            } else {
                0.0
            }
    }
}

/// Part-opportunity: buy a complete server, sell the components.
/// (E[resale] − purchase − fees − shipping) / purchase
pub fn part_opportunity(resale_value: f64, purchase: f64, fees: f64, shipping: f64) -> f64 {
    if purchase <= 0.0 {
        return 0.0;
    }
    (resale_value - purchase - fees - shipping) / purchase
}

/// The three-point valuation band.
/// P_floor < P_secondary_median < P_refurbished_retail.
#[derive(Debug, Clone, Default)]
pub struct ValueBand {
    pub floor: f64,              // auction / liquidation floor
    pub secondary_median: f64,   // eBay sold midpoint
    pub refurbished_retail: f64, // tested-ceiling
}

impl ValueBand {
    pub fn is_ordered(&self) -> bool {
        self.floor <= self.secondary_median && self.secondary_median <= self.refurbished_retail
    }

    /// Interesting when: C_all-in < secondary_median − required_margin.
    pub fn interesting(&self, all_in: f64, required_margin: f64) -> bool {
        all_in < self.secondary_median - required_margin
    }
}

/// Attach a channel to an observation (spec: Observation gains source_channel).
pub fn channel_of(obs: &Observation) -> SourceKind {
    let s = obs.query.to_lowercase();
    // the needs file can carry a `channel=` query prefix; the sweep sets obs.query to it.
    SourceKind::from_str(&s).unwrap_or_else(|| {
        // fallback: infer from known domain substrings in the ledger contexts
        if s.contains("grays")
            || s.contains("pickles")
            || s.contains("allbids")
            || s.contains("slattery")
        {
            SourceKind::Auction
        } else if s.contains("itad") || s.contains("buyback") || s.contains("cycle") {
            SourceKind::Itad
        } else if s.contains("retail") {
            SourceKind::Retailer
        } else if s.contains("parts") || s.contains("pull") {
            SourceKind::PartsDealer
        } else if s.contains("private") || s.contains("gumtree") {
            SourceKind::Private
        } else {
            SourceKind::Refurbisher
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_hammer_example_matches_user() {
        // R=1200, fixed=250, target=200, b=0.165 → (1200-250-200)/1.165 ≈ 643.8 (≈644)
        let terms = AuctionTerms {
            buyer_premium_rate: 0.165,
            ..Default::default()
        };
        let h = terms.max_hammer(1200.0, 100.0, 100.0, 30.0, 20.0, 200.0); // freight+parts+testing+risk
        assert!((h - 643.7).abs() < 0.2, "got {h}");
    }

    #[test]
    fn all_in_applies_premium_and_gst() {
        let terms = AuctionTerms {
            buyer_premium_rate: 0.22,
            gst_included: true,
            ..Default::default()
        };
        // hammer 500, 22% premium → 610; gst_incl so no extra; freight/collection/repair
        let c = terms.all_in(500.0, 80.0, 20.0, 0.0);
        assert!((c - (500.0 + 110.0 + 80.0 + 20.0)).abs() < 1e-6);
    }

    #[test]
    fn warranty_value_and_risk_adjust() {
        let rm = RiskModel {
            failure_prob: 0.1,
            rep_freight: 50.0,
            replace_cost: 400.0,
            downtime_cost: 100.0,
        };
        let v = rm.warranty_value();
        assert!((v - 55.0).abs() < 1e-6); // 0.1 * (50+400+100)
                                          // with warranty present the risk_adjusted subtracts it; without adds risk
        let with = rm.risk_adjusted(700.0, true);
        let without = rm.risk_adjusted(700.0, false);
        assert!(with < without);
    }

    #[test]
    fn part_opportunity_positive_case() {
        // buy server $400, resale parts $900, fees 15%, shipping $40
        let opp = part_opportunity(900.0, 400.0, 135.0, 40.0);
        assert!((opp - (900.0 - 400.0 - 135.0 - 40.0) / 400.0).abs() < 1e-6);
    }

    #[test]
    fn band_ordering_and_interesting() {
        let band = ValueBand {
            floor: 300.0,
            secondary_median: 700.0,
            refurbished_retail: 1500.0,
        };
        assert!(band.is_ordered());
        assert!(band.interesting(500.0, 150.0)); // 500 < 700−150
        assert!(!band.interesting(600.0, 150.0));
    }

    #[test]
    fn channel_from_prefix_and_infer() {
        assert_eq!(SourceKind::from_str("auction"), Some(SourceKind::Auction));
        assert_eq!(
            SourceKind::from_str("refurbisher"),
            Some(SourceKind::Refurbisher)
        );
        let obs = Observation {
            query: "grays".into(),
            ..Default::default()
        };
        assert_eq!(channel_of(&obs), SourceKind::Auction);
    }
}
