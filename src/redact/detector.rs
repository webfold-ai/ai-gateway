//! The terredactal detector, the Bearer-header rule and the URL-userinfo rule.
//!
//! terredactal (`pii_core::detect::scan`) is the detector the shared rule names first. It
//! reports PII as well as credentials, so only the credential classes are kept here - a URL
//! span is not a secret by itself and redacting every link would make the gateway useless.
//!
//! Two shapes are completed on top of it:
//!
//! * **Bearer headers** - `Authorization: Bearer <opaque>` has no intrinsic shape: the token
//!   can be any opaque string, so the *scheme* is the evidence. Any token of 8+ token
//!   characters after `Bearer` is redacted (40-char, 68-char and JWT-like opaques alike).
//! * **URL userinfo** - the detector reports a URL as one span and never reaches the `:`
//!   inside it, so `scheme://user:password@host` would keep the password once URL spans are
//!   filtered out. The userinfo is parsed from the authority: everything up to the LAST `@`
//!   before the path, because a raw `@` is legal inside a password and a URL parser splits
//!   there, not at the first one.

use std::sync::OnceLock;

use regex::Regex;

use super::Category;
use super::placeholder::is_real_secret_value;
use super::region::Region;

const CREDENTIAL_CLASSES: &[&str] = &["API_KEY", "JWT", "PRIVATE_KEY", "SECRET"];

pub(crate) fn detect(input: &str) -> Vec<Region> {
    let mut regions = Vec::new();
    for span in pii_core::detect::scan(input) {
        if span.entity_type == "URL" {
            if let Some(region) = url_userinfo(input, span.start, span.end) {
                regions.push(region);
            }
            continue;
        }
        if !CREDENTIAL_CLASSES.contains(&span.entity_type.as_ref()) {
            continue;
        }
        // The core's layers all decline a documentation placeholder; the detector has no
        // such gate of its own, so a value like `<password>` is filtered here rather than
        // turned into `[REDACTED]` (over-redaction is a failure too).
        if span.entity_type == "SECRET"
            && !is_real_secret_value(input.get(span.start..span.end).unwrap_or_default())
        {
            continue;
        }
        let mut start = span.start;
        if span.entity_type == "SECRET"
            && let Some((userinfo_start, _)) = userinfo_bounds(input, span.start)
        {
            start = userinfo_start;
        }
        regions.push(Region::new(start, span.end, Category::Detector));
    }
    regions.extend(bearer(input));
    regions
}

/// The authority's userinfo bounds for the URL that contains `offset`: `(start, at)`, where
/// `start` is the first byte after `://` and `at` is the offset of the last `@` before the
/// path/query/fragment.
fn userinfo_bounds(input: &str, offset: usize) -> Option<(usize, usize)> {
    let before = input.get(..offset)?;
    let scheme = before.rfind("://")?;
    let start = scheme + 3;
    let rest = input.get(start..)?;
    let authority_end = rest
        .find(['/', '?', '#', ' ', '\t', '\n', '\r'])
        .unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let at = authority.rfind('@')?;
    Some((start, start + at))
}

/// `scheme://user:secret@host` -> the userinfo span, when the userinfo carries a real password.
fn url_userinfo(input: &str, start: usize, end: usize) -> Option<Region> {
    let url = input.get(start..end)?;
    let scheme = url.find("://")?;
    let rest = &url[scheme + 3..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let at = authority.rfind('@')?;
    let userinfo = &authority[..at];
    let (_, password) = userinfo.split_once(':')?;
    if !is_real_secret_value(password) {
        return None;
    }
    Some(Region::new(
        start + scheme + 3,
        start + scheme + 3 + at,
        Category::Detector,
    ))
}

fn bearer_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\bBearer\s+([A-Za-z0-9._~+/=-]{8,})").expect("static pattern")
    })
}

fn bearer(input: &str) -> Vec<Region> {
    bearer_pattern()
        .captures_iter(input)
        .filter_map(|captures| captures.get(1))
        .map(|token| Region::new(token.start(), token.end(), Category::Bearer))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn redacted(input: &str) -> String {
        let regions = detect(input);
        super::super::region::apply(input, regions, super::super::MARKER).0
    }

    #[test]
    fn a_bearer_opaque_is_redacted_at_40_68_and_jwt_lengths() {
        for token in [
            "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0",
            "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0U1v2W3x4Y5z6A7b8C9d0E1f2G3h4",
            "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r_wW1gFWFOEjXk",
        ] {
            let out = redacted(&format!("authorization: Bearer {token}"));
            assert!(!out.contains(token), "{out}");
            assert!(out.contains(super::super::MARKER), "{out}");
        }
    }

    #[test]
    fn a_userinfo_with_one_or_two_raw_ats_is_consumed_to_the_last_one() {
        for url in [
            "https://user:sec@ret@host.example/path",
            "https://user:sec%40ret@host.example/path",
            "https://user:sec@host.example/path",
        ] {
            let out = redacted(url);
            assert!(out.contains("host.example"), "the host survives: {out}");
            assert!(!out.contains("sec"), "the secret tail survives: {out}");
            assert!(!out.contains("@ret@"), "the tail survives: {out}");
        }
    }

    #[test]
    fn a_passwordless_userinfo_is_left_alone() {
        assert_eq!(
            redacted("https://user@host.example/path"),
            "https://user@host.example/path"
        );
    }

    #[test]
    fn a_documented_placeholder_userinfo_is_left_alone() {
        let url = "postgres://user:<password>@localhost/db";
        assert_eq!(redacted(url), url);
    }
}
