pub mod ai_models;
// TEMPORARILY disabled: depends on conduit::artifact, which conduit itself
// has disabled upstream (conduit/src/lib.rs) pending a `bedrock` iotadb-API-
// drift fix unrelated to this crate. Restore both together.
// pub mod artifact_routes;
pub mod auth;
pub mod config;
pub mod dialkey_publish;
// The hooks surface, vendored from `telos` `conduit/src/hooks` at tag v0.2.0 (the conduit
// repository was consolidated into telos, Orca item 228). The `examples` submodule is
// omitted: it is edition-2021 test code that calls `std::env::set_var`, which is unsafe in
// this crate's edition 2024. Nothing in the gateway uses it. `ensure_parent` is the one
// clippy fix (a collapsed `if`), so clippy -D warnings stays green.
pub mod hooks;
pub mod management;
pub mod models;
pub mod openapi;
pub mod pipelines;
pub mod policies;
pub mod providers;
pub mod redact;

// The vendored core modules in `redact` keep the shared core's own `crate::` paths so the copy
// stays byte-identical to telos `conduit/redact` at the recorded tag; these aliases give those
// paths the same meaning here.
pub(crate) use redact::{Category, entropy, placeholder, region};
pub mod routes;
pub mod state;
pub mod types;
pub mod wire;

pub mod version;

pub use axum;
pub use reqwest;
pub use serde;
pub use serde_json;

/// The gateway's server on the house HTTP stack (servelet).
#[cfg(feature = "servelet-surface")]
pub mod routes_servelet;
