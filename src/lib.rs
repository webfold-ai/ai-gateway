pub mod ai_models;
// TEMPORARILY disabled: depends on conduit::artifact, which conduit itself
// has disabled upstream (conduit/src/lib.rs) pending a `bedrock` iotadb-API-
// drift fix unrelated to this crate. Restore both together.
// pub mod artifact_routes;
pub mod auth;
pub mod config;
pub mod dialkey_publish;
pub mod management;
pub mod models;
pub mod openapi;
pub mod pipelines;
pub mod policies;
pub mod providers;
pub mod redact;

// The vendored core modules in `redact` keep the shared core's own `crate::` paths so the copy
// stays byte-identical to telos `conduit/redact` at the recorded sha; these aliases give those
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
