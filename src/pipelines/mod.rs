mod otel;
// `auto` disabled 2026-09-21 while verifying T3 (TIM-SPEC.md switchyard work): this module is
// a disconnected, uncommitted, never-successfully-compiled duplicate of `modelfold::auto`
// (missing `rayon` dependency, a broken `crate::boost` import path in `boost/quant.rs` that
// should be `crate::pipelines::auto::boost` or `modelfold::boost`, plus rustc-2024-edition
// pattern-binding errors in `countlm.rs`). Nothing outside this module references it — grepped
// for `pipelines::auto` and `::auto::` across `src/`, only self-references found. The intended,
// live implementation is `pipelines::switchyard` re-exporting `modelfold::auto::switchyard`
// directly (see that module's doc comment). Re-enable only once this is finished (add `rayon`,
// fix the import paths) or delete it if it's confirmed superseded.
// pub mod auto;
pub mod app_metrics;
pub mod budget;
pub mod decision_log;
pub mod per_tenant_quota;
pub mod pipeline;
pub mod quota;
pub mod rtk_filter;
pub mod spend_ledger;
pub mod switchyard;
pub mod telos_gate;
pub mod tools;
pub mod usage_events;

/// The servelet surface: the same pipeline, served by the house HTTP stack.
#[cfg(feature = "servelet-surface")]
pub mod servelet_surface;
