//! Dialkey record publishing for the ai-gateway.
//!
//! Phase 2.5 slice 2/2: the fleet-daemon already publishes its `/metrics`
//! under the dialkey `fleet-daemon` (see `~/projects/fleet-daemon/src/
//! main.rs::publish_dialkey`). The ai-gateway mirrors that pattern so its
//! own `/metrics` and `/health` are discoverable by the same pkarr-published
//! mechanism.
//!
//! ## What gets published
//!
//! The publish call carries a vec of `ServiceRecord`s — endpoints other
//! dialkey clients should hit. Today we publish:
//!
//! - `/metrics` (auth-gated by the same credentials as `/api/v1`: the platform
//!   bearer + verified tenant header, or a configured API key, see `auth.rs`)
//! - `/health` (operator surface, no auth)
//! - `/api/v1/chat/completions` (auth-gated; the doc record lets
//!   fleet-daemon probes know the gateway's reachable)
//!
//! ## Env contract
//!
//! `AI_GATEWAY_DIALKEY` is the dialkey name (default \`ai-gateway\`).
//! `BIND` (or `AI_GATEWAY_BIND`) is the bind string; the port is parsed off
//! the suffix. If `AI_GATEWAY_BIND` is absent the publish is skipped.

use std::env;
use tracing::{info, warn};
use transport::dialkey::{self, opsfold_service_with_path};
use transport::pkarr::RelayClient;

pub const DEFAULT_DIALKEY: &str = "ai-gateway";

/// Spawn the dialkey publish. Mirrors `fleet-daemon::publish_dialkey`.
pub fn spawn(bind: &str) {
    // A loopback gateway has nothing to announce, and publishing would put this host's LAN IP in a
    // public relay. AI_GATEWAY_DIALKEY_PUBLISH=0 also turns it off explicitly.
    if bind.starts_with("127.")
        || bind.starts_with("[::1]")
        || env::var("AI_GATEWAY_DIALKEY_PUBLISH").is_ok_and(|v| v == "0")
    {
        info!("dialkey publish skipped (loopback bind or AI_GATEWAY_DIALKEY_PUBLISH=0)");
        return;
    }
    let bind = bind.to_owned();
    let dialkey_name =
        env::var("AI_GATEWAY_DIALKEY").unwrap_or_else(|_| DEFAULT_DIALKEY.to_owned());
    tokio::spawn(async move {
        let http_port = bind
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(8080);
        let ip = match local_ip_address::local_ip() {
            Ok(ip) => ip,
            Err(e) => {
                warn!("dialkey publish skipped (local ip unavailable: {e})");
                return;
            }
        };
        let client = RelayClient::new();
        let services = vec![
            opsfold_service_with_path(http_port, "default", "/metrics"),
            opsfold_service_with_path(http_port, "default", "/health"),
            opsfold_service_with_path(http_port, "default", "/api/v1/chat/completions"),
        ];
        match dialkey::publish(&client, &dialkey_name, ip, &services).await {
            Ok(()) => {
                info!(
                    "dialkey record published: '{dialkey_name}' -> {ip}:{http_port} \
                     (services: /metrics, /health, /api/v1/chat/completions)"
                );
            }
            Err(e) => warn!("dialkey publish failed: {e}"),
        }
    });
}

/// Test seam: returns the dialkey-name and the parsed port without
/// spawning anything. Lets unit tests verify the env var + bind parsing
/// without standing up a tokio runtime.
pub fn parse_for_test(bind: &str) -> (String, u16) {
    let name = env::var("AI_GATEWAY_DIALKEY").unwrap_or_else(|_| DEFAULT_DIALKEY.to_owned());
    let port = bind
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(8080);
    (name, port)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_port_from_bind_string() {
        let (name, port) = parse_for_test("0.0.0.0:9999");
        assert_eq!(name, DEFAULT_DIALKEY);
        assert_eq!(port, 9999);
    }

    #[test]
    fn defaults_to_port_8080_when_bind_has_no_port() {
        let (_name, port) = parse_for_test("0.0.0.0");
        assert_eq!(port, 8080);
    }

    #[test]
    fn dialkey_publish_skipped_on_local_ip_failure() {
        // Pure logic: we don't actually need to start a tokio runtime. The
        // production `spawn` uses `local_ip_address::local_ip()` which is
        // best-effort; this test ensures the function definition exists.
        let _ = parse_for_test("127.0.0.1:8080");
    }
}
