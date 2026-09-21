//! Tiered model routing for `PluginConfig::SwitchyardRouter`.
//!
//! Re-exports `modelfold::auto::switchyard`'s real types directly rather than
//! reimplementing them — `Switchyard`/`Endpoint`/`Tier`/`Role`/`Strategy`/
//! `Need`/`Destination` already exist there, tested, with the exact
//! `Switchyard::{new, with_strategy, calibrated_on, route}` shape
//! `pipelines::pipeline`'s `build_switchyard`/`switchyard_chat_completions`
//! already call. This module's only real addition is the tim consult: an
//! optional, fail-open HTTP call to a self-hosted `tim` decision service
//! (`TIM_URL`) that can raise (never lower) the tier floor before
//! `Switchyard::route` runs.

pub use modelfold::auto::switchyard::{Destination, Endpoint, Need, Role, Strategy, Switchyard, Tier};

use hashtrinity::codec::syntax::{parse_surface, render_surface, Atom, Surface, SyntaxTerm};

/// What the tim consult decided. Named for the routing action it implies,
/// not for tim's own internal verdict names — `Serve` means "no floor
/// raise", `Flagged`/`Deopt` each raise the floor by one step. See
/// `tim_gate_of` for the mapping and `pipelines::pipeline::switchyard_chat_completions`
/// for the one-directional rule this exists to serve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimGate {
    Serve,
    Flagged,
    Deopt,
}

/// The raw response from a tim `/decide` call: `{"verdict": "serve" | "flagged" | "deopt"}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimVerdict {
    pub verdict: String,
}

/// Consult a self-hosted tim decision service at `url` about `text`.
///
/// Fails open by design: any failure at any stage — network error, non-200,
/// a response that doesn't parse, a `Bu` term missing the `verdict` key —
/// returns `None`, exactly the same as `TIM_URL` being unset. A tim outage
/// must never turn into a routing outage; it only means the floor-raising
/// signal is unavailable for this request, not that requests stop being
/// served. Request/response bodies use hashtrinity's `codec::syntax`
/// (`SyntaxTerm`/`Surface::Json`), not `serde_json` — the workspace
/// convention this module's Cargo.toml entry documents.
#[must_use]
pub fn tim_consult(url: &str, text: &str) -> Option<TimVerdict> {
    let request_term = SyntaxTerm::Bu(vec![("text".to_string(), SyntaxTerm::B(Atom::Str(text.to_string())))]);
    let body = render_surface(&request_term, Surface::Json);

    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_millis(300))
        .build()
        .ok()?;
    let response = client
        .post(format!("{}/decide", url.trim_end_matches('/')))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let response_body = response.text().ok()?;
    let term = parse_surface(Surface::Json, &response_body).ok()?;
    let SyntaxTerm::Bu(fields) = term else {
        return None;
    };
    fields.into_iter().find_map(|(key, value)| {
        if key != "verdict" {
            return None;
        }
        match value {
            SyntaxTerm::B(Atom::Str(s)) => Some(TimVerdict { verdict: s }),
            _ => None,
        }
    })
}

/// Map a raw [`TimVerdict`] to the three-way routing action. An unrecognized
/// verdict string is treated as `Deopt` — the fail-safe direction, same
/// principle as `tim::Verdict::Escalate` on the library side: an unparseable
/// or unexpected signal must never be silently treated as "serve".
#[must_use]
pub fn tim_gate_of(verdict: &TimVerdict) -> TimGate {
    match verdict.verdict.as_str() {
        "serve" => TimGate::Serve,
        "flagged" => TimGate::Flagged,
        _ => TimGate::Deopt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tim_gate_of_maps_known_verdicts() {
        assert_eq!(
            tim_gate_of(&TimVerdict { verdict: "serve".into() }),
            TimGate::Serve
        );
        assert_eq!(
            tim_gate_of(&TimVerdict { verdict: "flagged".into() }),
            TimGate::Flagged
        );
        assert_eq!(
            tim_gate_of(&TimVerdict { verdict: "deopt".into() }),
            TimGate::Deopt
        );
    }

    #[test]
    fn tim_gate_of_fails_safe_on_unknown_verdict() {
        // Anything unrecognized must escalate, not silently serve.
        assert_eq!(
            tim_gate_of(&TimVerdict { verdict: "quantum-maybe".into() }),
            TimGate::Deopt
        );
    }

    #[test]
    fn tim_consult_returns_none_when_unreachable() {
        // No server listening on this port — must fail open, not panic or hang
        // past its own timeout.
        assert!(tim_consult("http://127.0.0.1:1", "anything").is_none());
    }
}
