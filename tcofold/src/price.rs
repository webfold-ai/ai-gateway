//! price — the price-history / PriceGhost-analogue face over the observations ledger.
//!
//! The `needs::Observation` ledger is append-only dated rows. This module turns the ledger
//! into a per-item price time series: for each `item_id`, the sequence of `(observed_at,
//! price_aud)` observations, then summary stats — the recency-weighted median trend, the
//! drop since the first/last observation, and a "worth watching" flag for price to fall.
//!
//! Zero-dep, closed-form (a fold over sorted rows), same spirit as needs.rs.

use crate::needs::Observation;
use std::path::Path;

/// One item's price history.
#[derive(Debug, Clone, Default)]
pub struct PriceHistory {
    pub item_id: String,
    pub title: String,
    /// (date, price_aud) ascending.
    pub series: Vec<(String, f64)>,
}

impl PriceHistory {
    pub fn n(&self) -> usize {
        self.series.len()
    }

    /// First observed price.
    pub fn first(&self) -> f64 {
        self.series.first().map(|s| s.1).unwrap_or(0.0)
    }

    /// Most recent observed price.
    pub fn last(&self) -> f64 {
        self.series.last().map(|s| s.1).unwrap_or(0.0)
    }

    /// Relative change from first-observed to latest price, as a ratio (−1 = halved, 0 = same,
    /// +1 = doubled). 0 when no price data.
    pub fn change_ratio(&self) -> f64 {
        let f = self.first();
        if f <= 0.0 {
            return 0.0;
        }
        (self.last() - f) / f
    }

    /// True when the latest price is meaningfully below the first (e.g. relisted cheaper).
    pub fn dropped(&self) -> bool {
        let f = self.first();
        f > 0.0 && self.last() < f * 0.97
    }

    /// Recency-weighted median price (the seed `P̂ = weighted_median(P_j, e^{−γΔt})`),
    /// using day-index recency within this item's own series.
    pub fn weighted_median(&self, gamma: f64) -> f64 {
        if self.series.is_empty() {
            return 0.0;
        }
        let last_day = self.series.last().and_then(|d| day_of(&d.0)).unwrap_or(0.0);
        let mut weighted: Vec<(f64, f64)> = self
            .series
            .iter()
            .map(|(date, p)| {
                let dt = last_day - day_of(date).unwrap_or(0.0);
                (*p, (-gamma * dt).exp())
            })
            .collect();
        weighted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let total: f64 = weighted.iter().map(|(_, w)| w).sum();
        if total <= 0.0 {
            return weighted.last().map(|w| w.0).unwrap_or(0.0);
        }
        let mut acc = 0.0;
        for (p, w) in &weighted {
            acc += w;
            if acc >= total / 2.0 {
                return *p;
            }
        }
        weighted.last().map(|w| w.0).unwrap_or(0.0)
    }
}

/// Build per-item price history from the ledger (groups by item_id, prices sorted by date).
pub fn price_history(path: &Path) -> Vec<PriceHistory> {
    let obs = crate::needs::read_observations(path);
    let mut by_id: Vec<Vec<&Observation>> = Vec::new();
    for o in &obs {
        if o.price_aud <= 0.0 {
            continue;
        }
        if let Some(bucket) = by_id.iter_mut().find(|b| b[0].item_id == o.item_id) {
            bucket.push(o);
        } else {
            by_id.push(vec![o]);
        }
    }
    let mut out = Vec::new();
    for bucket in by_id {
        let mut series: Vec<(String, f64)> = bucket
            .iter()
            .map(|o| (o.date.clone(), o.price_aud))
            .collect();
        // ascending by date string (ISO-ish "YYYY-MM-DD")
        series.sort_by(|a, b| a.0.cmp(&b.0));
        out.push(PriceHistory {
            item_id: bucket[0].item_id.clone(),
            title: bucket[0].title.clone(),
            series,
        });
    }
    out
}

/// Find items whose latest price dropped vs first-observed — a PriceGhost-style drop alert.
pub fn dropped_items(path: &Path) -> Vec<PriceHistory> {
    price_history(path)
        .into_iter()
        .filter(|h| h.dropped())
        .collect()
}

/// `YYYY-MM-DD` → day count since epoch (rough, fine for recency deltas).
fn day_of(date: &str) -> Option<f64> {
    let mut parts = date.split('-');
    let y: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let d: f64 = parts.next()?.parse().ok()?;
    Some(y * 365.25 + m * 30.44 + d)
}

// ─────────────────────────────────────────────────────────────────────────────
// LIQUIDITY / SELL-THROUGH / TIME-TO-SALE (INTENT-2026-08-30 item I)
// ─────────────────────────────────────────────────────────────────────────────

/// Market liquidity for a component-family via sell-through:
/// sell_through = sold / (sold + active) — the chance a like listing sells within H.
pub fn sell_through(sold: u32, active: u32) -> f64 {
    let total = sold + active;
    if total == 0 {
        return 0.0;
    }
    sold as f64 / total as f64
}

/// Exponential time-to-sale survival: Pr(T ≤ t) = 1 − e^{−λ·t}.
/// λ (per day) is built from: discount-vs-median (deeper discount ⇒ faster), seller
/// reputation (higher ⇒ faster), category demand (0.5 low / 1 / 2 high).
pub fn lambda(discount_frac: f64, seller_reputation: f64, demand: f64) -> f64 {
    let base = 0.01; // ~100-day median at zero discount
    let disc = if discount_frac > 0.0 {
        1.0 + discount_frac.clamp(0.0, 2.0)
    } else {
        1.0
    };
    let seller = 0.5 + (seller_reputation / 100.0).clamp(0.0, 1.0);
    base * disc * seller * demand.max(0.5)
}

/// Pr(sold within `t` days).
pub fn p_sold_within(lambda: f64, t_days: f64) -> f64 {
    1.0 - (-lambda * t_days).exp()
}

/// Expected days-to-sell for an exponential with rate λ: E[T] = 1/λ.
pub fn expected_days(lambda: f64) -> f64 {
    if lambda <= 0.0 {
        f64::INFINITY
    } else {
        1.0 / lambda
    }
}

/// Effective resale after discounting slow movers (the user's R_effective = R_net·e^{−r·E[T]}).
/// `r` = annual value-of-money rate. A 900-in-180-days item ranks below 780-in-14-days.
pub fn effective_resale(net_aud: f64, expected_days: f64, r_annual: f64) -> f64 {
    net_aud * (-r_annual * (expected_days / 365.0)).exp()
}

/// A short version fingerprint for a set of valuation parameters, so old scores stay
/// reproducible when parameters change (INTENT B: valuation_version).
/// FNV-1a over the concatenated parameters — cheap, deterministic, no dep.
pub fn valuation_fingerprint(params: &[f64]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for p in params {
        for b in p.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    h
}

#[test]
fn sell_through_and_survival_example() {
    // user's framing: 900-in-180-days vs 780-in-2-weeks
    let slow = PriceHistory {
        item_id: "a".into(),
        title: String::new(),
        series: vec![("2026-08-30".into(), 900.0)],
    };
    assert_eq!(slow.first(), 900.0);
    // 900 with λ=0.003 (≈333 days, very slow) vs 780 with λ=0.05 (20 days, liquid) at r=0.35
    let r_slow = effective_resale(900.0, expected_days(0.003), 0.35);
    let r_fast = effective_resale(780.0, expected_days(0.05), 0.35);
    assert!(
        r_fast > r_slow,
        "780-in-2wk must beat 900-in-333d effective resale: {r_fast:.0} vs {r_slow:.0}"
    );
    // sell-through sanity
    assert!((sell_through(30, 10) - 0.75).abs() < 1e-9);
    // p(old within 60d) high for a fast λ
    assert!(p_sold_within(0.05, 60.0) > 0.9);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_history_groups_and_orders() {
        let mut page = String::new();
        // two dates for the same item — appended in older-first order
        let o1 = Observation {
            date: "2026-08-28".into(),
            category: "mini-pc-sff".into(),
            query: "ms-01".into(),
            item_id: "100".into(),
            price_aud: 900.0,
            delivery_aud: 0.0,
            condition: String::new(),
            title: "MS-01".into(),
            image_url: String::new(),
            purchase_type: String::new(),
            watchers: 0,
            seller: String::new(),
            seller_score: 0.0,
            source_channel: String::new(),
            valuation_version: String::new(),
            evidence_snapshot: String::new(),
        };
        let o2 = Observation {
            date: "2026-08-30".into(),
            price_aud: 850.0,
            ..o1.clone()
        };
        page.push_str(&crate::needs::obs_to_line(&o1));
        page.push('\n');
        page.push_str(&crate::needs::obs_to_line(&o2));
        let tmp = std::env::temp_dir().join("tcofold_price_test");
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(&tmp, page).unwrap();
        let histories = price_history(&tmp);
        assert_eq!(histories.len(), 1);
        let h = &histories[0];
        assert_eq!(h.n(), 2);
        assert!((h.first() - 900.0).abs() < 1e-6);
        assert!((h.last() - 850.0).abs() < 1e-6);
        assert!(h.dropped());
        assert!(h.change_ratio() < 0.0);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn fingerprint_deterministic_and_sensitive() {
        let a = valuation_fingerprint(&[0.34, 0.14, 4.0]);
        let b = valuation_fingerprint(&[0.34, 0.14, 4.0]);
        let c = valuation_fingerprint(&[0.34, 0.15, 4.0]);
        assert_eq!(a, b);
        assert_ne!(a, c, "changing a parameter must change the version");
    }
}
