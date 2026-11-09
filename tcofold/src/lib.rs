//! tcofold — server Total-Cost-of-Ownership / valuation face.
//!
//! Closed-form arithmetic only (SEED-2: no backprop; FACE-2: no trained lift). The seed
//! spec is `~/Downloads/what is the best server i can get for under 800aud.md` — the
//! equations here implement that document's models:
//!
//!   C_ready   = C_purchase + C_shipping + C_tax + Σ q_i·(P_i + S_i + L_i) + C_risk
//!   C_energy  = ∫₀^H P(t)·π(t)·e^{−rt} dt   (practical: H·8760·[P_idle(1−u)+P_load·u]·π)
//!   R_future  = R_current·(1−d)^H          (depreciation; d a named parameter, learnable later)
//!   C_net     = C_ready + C_energy + C_maintenance − R_future
//!   U_l       = Σ_k w_k·z(x_lk)            (capability, min–max → [0,1] per axis)
//!   R_bundle  = min(R_complete, Σ_i R_part,i − C_disassembly)   (part-out resale)
//!   V_l       = U_l / C_net,l              (value per net dollar)
//!
//! Every number is either measured (a listing price, a spec parsed from a real title) or a
//! named SYNTHETIC placeholder (electricity AUD/kWh, emission factor, part replacement cost).
//! `tainted` on a number marks it as a placeholder; downstream must label it `SYNTHETIC`.

pub mod bills;
pub mod calibration;
pub mod channel;
pub mod cpu_data;
pub mod deal;
pub mod fleet;
pub mod identity;
pub mod needs;
pub mod ops;
pub mod parts;
pub mod portfolio2;
pub mod price;
pub mod rent;
pub mod spec;
pub mod tco;
pub mod uses;
pub mod vector;

pub use channel::{AuctionTerms, RiskModel, SourceKind, ValueBand};
pub use cpu_data::{parse_cpu_page, CpuFact};
pub use fleet::{fit_spec, fleet_fit, FleetFit, FleetNode};
pub use needs::{Category, MarketStats, Observation, Verdict};
pub use price::{dropped_items, price_history, PriceHistory};
pub use spec::{ServerSpec, SpecField};
pub use tco::{Capability, Compare, EnergyModel, NodeConfig, TcoModel, TcoResult, Upgrade};
