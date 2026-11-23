//! Tiered model routing for `PluginConfig::SwitchyardRouter`.
//!
//! Re-exports the standalone `guardfold` crate's real types directly rather than reimplementing
//! them — `Switchyard`/`Endpoint`/`Tier`/`Role`/`Strategy`/`Need`/`Destination` already exist
//! there, tested, with the exact `Switchyard::{new, with_strategy, calibrated_on, route}` shape
//! `pipelines::pipeline`'s `build_switchyard`/`switchyard_chat_completions` already call.
//!
//! Points at `guardfold` (not `modelfold::auto::switchyard`) as of 2026-09-21 — this crate's only
//! live use of `modelfold` was this one module, so depending on it just for this pair meant
//! pulling in the full `modelfold` crate for ~1,250 lines. `VerdictGate`/`VerdictResponse`/
//! `verdict_consult`/`verdict_gate_of` (the fail-open external-decision-service consult) moved to
//! `guardfold`'s `verdict-consult` feature at the same time — it was already generic, no
//! HTTP-pipeline/config coupling, so it belongs there rather than duplicated per-consumer.

pub use guardfold::switchyard::{Destination, Endpoint, Need, Role, Strategy, Switchyard, Tier};
pub use guardfold::verdict_consult::{
    VerdictGate, VerdictResponse, verdict_consult, verdict_consult_with_timeout, verdict_gate_of,
};
