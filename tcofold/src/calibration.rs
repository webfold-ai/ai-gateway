//! calibration — the closed-loop learning face (INTENT-2026-08-30 G).
//!
//! The user's most-valued capability: record `predicted vs actual` for every inspected or
//! purchased listing, accumulate per-family error, and re-fit model parameters ONLY after a
//! minimum sample size (no one-sale refits). Closed-form, no gradients (SEED-2).
//!
//!   E_price  = P_predicted − P_actual
//!   E_resale = R_predicted − R_actual
//!   refit dep/price slope only when n ≥ MIN_SAMPLE, and only when |E| exceeds the
//!   confidence band's half-width — the user's confidence-interval rule.

/// One recorded outcome (predicted vs actual) for a purchase/inspection.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub family: String, // canonical entity family (tcofold::identity)
    pub price_predicted: f64,
    pub price_actual: f64,
    pub resale_predicted: f64,
    pub resale_actual: f64,
    pub power_predicted_w: f64,
    pub power_actual_w: f64,
    pub date: String,
}

impl Outcome {
    pub fn e_price(&self) -> f64 {
        self.price_predicted - self.price_actual
    }
    pub fn e_resale(&self) -> f64 {
        self.resale_predicted - self.resale_actual
    }
    pub fn e_power(&self) -> f64 {
        self.power_predicted_w - self.power_actual_w
    }
}

/// Minimum outcomes before a family's parameters may be re-fit (the user's no-one-sale rule).
pub const MIN_SAMPLE: usize = 8;

/// Family error statistics.
#[derive(Debug, Clone, Default)]
pub struct FamilyCalibration {
    pub family: String,
    pub n: usize,
    pub sum_e_price: f64,
    pub sum_e_resale: f64,
    pub sum_abs_e_price: f64,
    pub mae_price: f64,
    pub bias_price: f64, // mean E_price — sign tells underpriced/overpriced predictions
    pub mae_resale: f64,
    pub bias_resale: f64,
}

/// Accumulate predicted-vs-actual outcomes per family.
pub struct CalibrationLedger {
    pub outcomes: Vec<Outcome>,
}

impl Default for CalibrationLedger {
    fn default() -> Self {
        Self {
            outcomes: Vec::new(),
        }
    }
}

impl CalibrationLedger {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn record(&mut self, o: Outcome) {
        self.outcomes.push(o);
    }
    pub fn by_family(&mut self) -> Vec<FamilyCalibration> {
        let mut out: Vec<FamilyCalibration> = Vec::new();
        let mut map: Vec<(String, Vec<&Outcome>)> = Vec::new();
        for o in &self.outcomes {
            if let Some(m) = map.iter_mut().find(|(k, _)| k == &o.family) {
                m.1.push(o);
            } else {
                map.push((o.family.clone(), vec![o]));
            }
        }
        for (family, rows) in map {
            let n = rows.len();
            let sum_e_price: f64 = rows.iter().map(|o| o.e_price()).sum();
            let sum_abs: f64 = rows.iter().map(|o| o.e_price().abs()).sum();
            let sum_e_resale: f64 = rows.iter().map(|o| o.e_resale()).sum();
            let sum_abs_resale: f64 = rows.iter().map(|o| o.e_resale().abs()).sum();
            out.push(FamilyCalibration {
                family,
                n,
                sum_e_price,
                sum_e_resale,
                sum_abs_e_price: sum_abs,
                mae_price: if n > 0 { sum_abs / n as f64 } else { 0.0 },
                bias_price: if n > 0 { sum_e_price / n as f64 } else { 0.0 },
                mae_resale: if n > 0 {
                    sum_abs_resale / n as f64
                } else {
                    0.0
                },
                bias_resale: if n > 0 { sum_e_resale / n as f64 } else { 0.0 },
            });
        }
        out.sort_by(|a, b| b.n.cmp(&a.n));
        out
    }
}

/// The refit decision for one family. The user's rule: need `n ≥ MIN_SAMPLE` AND the bias to
/// exceed the confidence-interval half-width before touching the slope/multiples.
#[derive(Debug, Clone, PartialEq)]
pub enum Refit {
    NotReady { n: usize },
    NoChange { reason: String },
    Refit { suggested_shift: f64, n: usize },
}

/// Confidence-interval half-width for the price bias (approximate t-like for n ≥ MIN_SAMPLE):
/// half = 1.96 · σ/√n, σ estimated as the abs error (conservative). Under this → no change.
pub fn refit_decision(cal: &FamilyCalibration) -> Refit {
    if cal.n < MIN_SAMPLE {
        return Refit::NotReady { n: cal.n };
    }
    let sigma = cal.mae_price; // conservative σ estimator
    let half_width = 1.96 * sigma / (cal.n as f64).sqrt();
    if cal.bias_price.abs() <= half_width {
        Refit::NoChange {
            reason: format!(
                "price bias {:.2} within CI half-width {:.2}",
                cal.bias_price, half_width
            ),
        }
    } else {
        // suggested shift: move the predicted price by the bias to remove systematic error
        Refit::Refit {
            suggested_shift: -cal.bias_price,
            n: cal.n,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(family: &str, pp: f64, pa: f64) -> Outcome {
        Outcome {
            family: family.into(),
            price_predicted: pp,
            price_actual: pa,
            resale_predicted: 0.0,
            resale_actual: 0.0,
            power_predicted_w: 0.0,
            power_actual_w: 0.0,
            date: "2026-08-30".into(),
        }
    }

    #[test]
    fn e_price_sign_and_mae() {
        // predicted 600 vs actual 500 → E=+100 (we over-predicted the price needed)
        let o = outcome("R740", 600.0, 500.0);
        assert_eq!(o.e_price(), 100.0);
        let mut l = CalibrationLedger::new();
        l.record(outcome("R740", 600.0, 500.0));
        l.record(outcome("R740", 620.0, 520.0));
        let cal = l.by_family();
        assert_eq!(cal[0].n, 2);
        assert_eq!(cal[0].mae_price, 100.0); // |100|+|100| / 2
        assert_eq!(cal[0].bias_price, 100.0);
    }

    #[test]
    fn one_sale_never_refits() {
        let c = FamilyCalibration {
            family: "R740".into(),
            n: 1,
            sum_e_price: 100.0,
            sum_abs_e_price: 100.0,
            mae_price: 100.0,
            bias_price: 100.0,
            ..Default::default()
        };
        assert_eq!(refit_decision(&c), Refit::NotReady { n: 1 });
    }

    #[test]
    fn many_sales_within_ci_no_change() {
        // n=10, MAE 20 → half=1.96·20/√10 ≈ 12.4; bias 5 < 12.4 → no change
        let c = FamilyCalibration {
            family: "R740".into(),
            n: 10,
            sum_e_price: 50.0,
            sum_abs_e_price: 200.0,
            mae_price: 20.0,
            bias_price: 5.0,
            ..Default::default()
        };
        assert!(matches!(refit_decision(&c), Refit::NoChange { .. }));
    }

    #[test]
    fn many_sales_with_real_bias_refits() {
        // n=10, MAE 20, bias 40 → 40 > 12.4 → refit by −40
        let c = FamilyCalibration {
            family: "R740".into(),
            n: 10,
            sum_e_price: 400.0,
            sum_abs_e_price: 200.0,
            mae_price: 20.0,
            bias_price: 40.0,
            ..Default::default()
        };
        match refit_decision(&c) {
            Refit::Refit { suggested_shift, n } => {
                assert_eq!(suggested_shift, -40.0);
                assert_eq!(n, 10);
            }
            other => panic!("expected refit, got {other:?}"),
        }
    }
}
