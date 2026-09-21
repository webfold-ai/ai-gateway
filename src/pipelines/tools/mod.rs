//! Tool-call routing: federate MCP upstream servers into one catalog, dispatch calls against it.
//! Ported from `conduit` (see `client.rs`/`federation.rs` module docs for provenance).

pub mod client;
pub mod federation;
pub mod routes;

pub use client::{McpError, McpStdioClient, McpTool};
pub use federation::{
    build_catalog, call_federated, prefixed_name, CatalogEntry, McpConfig, McpLocalConfig,
    McpRemoteConfig, Upstream,
};
pub use routes::tool_routes;
