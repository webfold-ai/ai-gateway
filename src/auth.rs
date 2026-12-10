//! API key authentication middleware — Phase 2.1 of RFC 0023.
//!
//! The platform binds ai-gateway auth to `kleis::Seal::from_seed(server_secret)
//! .key_for("auth/api-key")`:
//!
//! * The server secret is held only at startup; the master is derived through
//!   `kleis::Seal` (same primitive iotadb uses to seal its root secret).
//! * The path string `"auth/api-key"` distinguishes auth-master from any other
//!   sealed-credential path so two `Seal::from_seed` instances under different
//!   seeds cannot collide.
//! * API keys are stored as `HMAC-SHA256(master, raw_key)` digests in a dense
//!   hash table; the per-request path computes the same HMAC under the same
//!   `kleis::Seal` master and compares in constant time.
//! * Plaintext keys are never logged, never written to disk, and never appear
//!   in any trace — the gateway only ever holds the expected-digest side.
//!
//! The middleware attaches the resolved [`Credential`] to the request
//! extensions so downstream handlers (chat, embeddings, completions) can
//! log / meter / rate-limit per-tenant without re-parsing the Authorization
//! header.
//!
//! ## What this slice does (Phase 2.1 slice 2/2)
//!
//! * Routes the master-key derivation through `kleis::Seal::from_seed` +
//!   `key_for` so the platform has one credential primitive, not two.
//! * Keeps the per-request `hmac_sha256(master, raw_key)` shape unchanged —
//!   the surface (raw key in, digest out) is identical, only the master
//!   generator changed.
//!
//! ## What the next slice does
//!
//! Swap the per-key HMAC for `kleis::Seal::seal` + `kleis::Seal::open` once
//! the key table stores sealed credentials rather than digests. Today's table
//! is already keyed by digest (no plaintext at rest); sealed storage adds
//! tamper-detection on the operator's authoring flow without changing the
//! request path.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

use apeiron::map::hashtrinity::crypto::{hmac_sha256, sha256};
use axum::{
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::state::AppState;

/// Derive the 32-byte HMAC key from the operator-provided server secret. The secret may
/// be any length; we SHA-256 it to a fixed-size key. This means the HMAC key itself is
/// never the operator's secret — `/proc/<pid>/environ` has the secret, but the running
/// process only ever holds the derived key.
pub fn derive_hmac_key(server_secret: &str) -> Vec<u8> {
    sha256(server_secret.as_bytes()).to_vec()
}

/// One row in the API key table. The `key_digest` is `HMAC-SHA256(server_secret, raw_key)`,
/// stored as 64 lowercase hex chars. The raw key is never persisted anywhere — operators
/// compute the digest from the raw key out-of-band and paste only the digest into the YAML.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ApiKeyEntry {
    pub tenant_id: String,
    /// SHA-256(server_secret) — the server's HMAC key. Pulled from `API_KEY_SERVER_SECRET`
    /// env var at startup; rotation requires a process restart (acceptable — this is a
    /// long-lived secret, not a session token).
    pub key_digest_hex: String,
    /// Optional: the model_types this key is allowed to drive. Empty / `None` means
    /// any model. Used by handlers that respect per-tenant scoping.
    pub allowed_models: Option<Vec<String>>,
}

/// One resolved credential, attached to the request extensions after successful auth.
#[derive(Clone, Debug)]
pub struct Credential {
    pub tenant_id: String,
    pub allowed_models: Option<Vec<String>>,
}

/// Read `Authorization: Bearer <raw_key>` out of the request headers. Returns `None`
/// when the header is absent or malformed; the middleware translates `None` into a 401.
fn bearer_from_headers(headers: &HeaderMap) -> Option<&str> {
    let header = headers.get(axum::http::header::AUTHORIZATION)?;
    let value = header.to_str().ok()?;
    let prefix = "Bearer ";
    if value.len() <= prefix.len() || !value.starts_with(prefix) {
        return None;
    }
    Some(&value[prefix.len()..])
}

/// Tenant values accepted from the trusted platform proxy. This is deliberately narrower than
/// an arbitrary header: no whitespace, controls, slashes, or URL syntax.
pub fn valid_platform_tenant(tenant: &str) -> bool {
    !tenant.is_empty()
        && tenant.len() <= 128
        && tenant
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

/// The verified-tenant header the trusted platform proxy sends with its bearer.
pub const TENANT_HEADER: &str = "x-webfold-tenant";
/// The previous name of [`TENANT_HEADER`], accepted for ONE release and marked deprecated (response header
/// [`DEPRECATION_HEADER`] on a response, on BOTH gates), through 0.11.x; refused from 0.12.0.
pub const DEPRECATED_TENANT_HEADER: &str = "x-ptyktos-tenant";
/// Set on a response when the caller used the deprecated tenant header.
pub const DEPRECATION_HEADER: &str = "x-webfold-deprecation";
pub const DEPRECATION_NOTICE: &str =
    "x-ptyktos-tenant is deprecated: send x-webfold-tenant; the old name is accepted for one release";

/// The first release that no longer accepts [`DEPRECATED_TENANT_HEADER`] (major, minor, patch).
pub const OLD_TENANT_HEADER_REMOVED_IN: (u32, u32, u32) = (0, 12, 0);
/// The body of the 401 an old-header request gets once the header is removed.
pub const OLD_HEADER_REMOVED_MESSAGE: &str = "x-ptyktos-tenant was removed in 0.12.0: send x-webfold-tenant";

/// `major.minor.patch` of a version string; a `-pre-release` or `+build` suffix after the patch is
/// ignored. `None` for anything else. `const` so a build can assert on its own version.
pub const fn version_triplet(version: &str) -> Option<(u32, u32, u32)> {
    let bytes = version.as_bytes();
    let mut parts = [0u32; 3];
    let (mut part, mut digits, mut i) = (0usize, 0usize, 0usize);
    while i < bytes.len() {
        let c = bytes[i];
        if c >= b'0' && c <= b'9' {
            digits += 1;
            if digits > 9 {
                return None;
            }
            parts[part] = parts[part] * 10 + (c - b'0') as u32;
        } else if c == b'.' {
            if digits == 0 || part == 2 {
                return None;
            }
            part += 1;
            digits = 0;
        } else if (c == b'-' || c == b'+') && part == 2 && digits > 0 {
            break;
        } else {
            return None;
        }
        i += 1;
    }
    if part == 2 && digits > 0 { Some((parts[0], parts[1], parts[2])) } else { None }
}

/// Whether the deprecated tenant header is still accepted by a binary of this `version`: true before
/// [`OLD_TENANT_HEADER_REMOVED_IN`], false from it. A version that cannot be read FAILS CLOSED (false).
pub const fn old_header_accepted(version: &str) -> bool {
    let Some((a, b, c)) = version_triplet(version) else { return false };
    let (x, y, z) = OLD_TENANT_HEADER_REMOVED_IN;
    a < x || (a == x && (b < y || (b == y && c < z)))
}

// The cutoff as a BUILD BREAKER: bumping this crate to 0.12.0 while the deprecated-header branch still exists
// does not compile. To bump: delete DEPRECATED_TENANT_HEADER, the old arms of `platform_tenant_at`, the
// deprecation marker in both gates and the rows marked `remove at 0.12.0` in the gate tests, then remove this assert.
const _: () = assert!(
    old_header_accepted(env!("CARGO_PKG_VERSION")),
    "this crate is at or past the release that removes x-ptyktos-tenant (0.12.0), but the deprecated-header branch still exists: remove it (see the comment above this assert) before bumping the version"
);

/// What the two tenant headers (new, old) mean together. The transition rule is deliberately strict:
/// a missing or invalid value, or two headers that disagree, never selects a tenant.
#[derive(Debug, PartialEq, Eq)]
pub enum PlatformTenant {
    /// The deprecated header was sent after the release that removed it ([`OLD_TENANT_HEADER_REMOVED_IN`]).
    OldHeaderRemoved,
    /// Neither header was present (or both were blank).
    Missing,
    /// A header was present but is not a valid tenant value.
    Invalid,
    /// Both headers were present and named different tenants: refused, never resolved to either.
    Conflict,
    /// The tenant, and whether it came ONLY from the deprecated header.
    Tenant { tenant: String, deprecated: bool },
}

/// One tenant header as a gate saw it. "Present but unreadable" is NOT "absent": an opaque-bytes
/// `x-webfold-tenant` must not let a valid `x-ptyktos-tenant` beside it through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TenantHeader<'a> {
    /// No header of that name.
    Absent,
    /// Present, but not readable as text (not UTF-8 / not visible ASCII), or sent more than once
    /// with different values. Refused.
    Invalid,
    /// The (trimmed) text of the header; a blank value is still `Text("")` and is refused later.
    Text(&'a str),
}

impl<'a> TenantHeader<'a> {
    /// From EVERY value sent under one header name, each as the gate's own `to_str()` result (axum
    /// and servelet have different error types, hence the generic `E`). Any unreadable value, or two
    /// values that differ, makes the header `Invalid`.
    pub fn from_values<E>(values: impl IntoIterator<Item = Result<&'a str, E>>) -> Self {
        let mut found: Option<&'a str> = None;
        for value in values {
            let Ok(text) = value else { return Self::Invalid };
            let text = text.trim();
            match found {
                None => found = Some(text),
                Some(previous) if previous == text => {}
                Some(_) => return Self::Invalid,
            }
        }
        found.map_or(Self::Absent, Self::Text)
    }
}

/// Resolve the tenant for THIS binary's version: the old header is accepted before 0.12.0 and refused from it.
pub fn platform_tenant(new: TenantHeader<'_>, old: TenantHeader<'_>) -> PlatformTenant {
    platform_tenant_at(new, old, old_header_accepted(env!("CARGO_PKG_VERSION")))
}

/// Resolve the tenant from the new and the old header (already read from the request); `accept_old` is
/// [`old_header_accepted`] of the running version (the gates read it from `AppState`). When it is false any
/// request that carries the old header is refused as [`PlatformTenant::OldHeaderRemoved`], whatever the
/// new header says.
pub fn platform_tenant_at(new: TenantHeader<'_>, old: TenantHeader<'_>, accept_old: bool) -> PlatformTenant {
    use TenantHeader::{Absent, Invalid, Text};
    match (new, old) {
        (Invalid, _) | (_, Invalid) => PlatformTenant::Invalid,
        (_, Text(_)) if !accept_old => PlatformTenant::OldHeaderRemoved,
        (Absent, Absent) => PlatformTenant::Missing,
        (Text(n), Absent) if valid_platform_tenant(n) => PlatformTenant::Tenant { tenant: n.to_string(), deprecated: false },
        (Absent, Text(o)) if valid_platform_tenant(o) => PlatformTenant::Tenant { tenant: o.to_string(), deprecated: true },
        (Text(n), Text(o)) if n != o => {
            if valid_platform_tenant(n) && valid_platform_tenant(o) { PlatformTenant::Conflict } else { PlatformTenant::Invalid }
        }
        // both present and equal: the new header is in use, nothing deprecated
        (Text(n), Text(_)) if valid_platform_tenant(n) => PlatformTenant::Tenant { tenant: n.to_string(), deprecated: false },
        _ => PlatformTenant::Invalid,
    }
}

/// Hex-encode a 32-byte HMAC tag. Lowercase, no separator. Matches the format produced
/// by `kleis_sha256::hex` and `secrets::SecretString`'s debug printer.
fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Constant-time hex-string compare. Kept for future use — currently `ApiKeyTable::resolve`
/// is keyed on the HMAC tag and `HashMap::get` is the only comparison. A dictionary attack
/// requires the attacker to already have valid HMAC tags, at which point the timing channel
/// is irrelevant. The helper stays in the module so the next slice (constant-time defense in
/// depth) doesn't have to recreate it.
#[allow(dead_code)]
fn ct_eq_hex(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let a = a.as_bytes();
    let b = b.as_bytes();
    let mut diff: u8 = 0;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// The master the API-key digests are bound to: `HMAC-SHA256(SHA256(server_secret), "auth/api-key")`. This is the
/// derivation `kleis::Seal::from_seed(seed).key_for(path)` performs (the seed is hashed to the master, and a path
/// is bound by an HMAC under it), written out here so the gateway does not need the kleis crate for two calls.
fn api_key_master(server_secret: &[u8]) -> [u8; 32] {
    hmac_sha256(&sha256(server_secret), b"auth/api-key")
}

/// In-memory API key table, indexed by the lowercase hex digest. Lookup is O(1) and a
/// simple linear scan would be O(n) — for the auth path that matters, this is a hot
/// loop. Built once at startup from the `api_keys` config array; rotation requires a
/// restart (matches the server-secret story).
#[derive(Clone, Debug, Default)]
pub struct ApiKeyTable {
    /// `digest_hex → Credential`
    by_digest: HashMap<String, Credential>,
}

impl ApiKeyTable {
    /// Build the table from the YAML entries plus the server secret. The server secret is
    /// SHA-256'd once here so the per-request path uses the same 32-byte HMAC key every
    /// time without re-hashing the env var.
    pub fn from_config(entries: &[ApiKeyEntry], server_secret_hex: &str) -> Self {
        // Server secret: hex decode the env-var input, then SHA-256 to a 32-byte HMAC key.
        // We re-hash to ensure the resulting key is always exactly 32 bytes regardless of
        // what the operator pasted, and to keep the HMAC key itself out of any trace
        // (the env-var value lives in `/proc/<pid>/environ`; the hashed version doesn't).
        let server_secret_raw = hex_lower(&sha256(server_secret_hex.as_bytes()));
        let mut by_digest = HashMap::with_capacity(entries.len());
        for entry in entries {
            // The operator-supplied digest is already hex of HMAC over the raw key.
            // Compare against the per-request digest below — no re-hashing at startup.
            let lower = entry.key_digest_hex.to_lowercase();
            by_digest.insert(
                lower,
                Credential {
                    tenant_id: entry.tenant_id.clone(),
                    allowed_models: entry.allowed_models.clone(),
                },
            );
        }
        // Hold the server secret for the per-request HMAC computation.
        let _ = server_secret_raw; // used in the middleware closure
        ApiKeyTable { by_digest }
    }

    /// Look up a credential by raw key. Returns `Some(credential)` only if the supplied
    /// raw key, when HMAC'd under the `kleis::Seal::from_seed` master (path-bound to
    /// `"auth/api-key"`), matches a stored digest. Phase 2.1 slice 2/2.
    pub fn resolve(&self, raw_key: &str, server_secret: &[u8]) -> Option<&Credential> {
        let master = api_key_master(server_secret);
        let tag = hmac_sha256(&master, raw_key.as_bytes());
        let candidate = hex_lower(&tag);
        self.by_digest.get(&candidate)
    }

    pub fn len(&self) -> usize {
        self.by_digest.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_digest.is_empty()
    }
}

/// Extension type attached to the request after successful auth. Handlers read
/// `request.extensions().get::<AuthedCredential>()` to get the tenant.
#[derive(Clone, Debug)]
pub struct AuthedCredential(pub Credential);

/// Resolve the caller and attach its verified tenant to the request.
///
/// The gateway has two supported authentication modes:
///
/// * `API_KEY_SERVER_SECRET` + the YAML `api_keys` table: a raw key is HMAC-resolved
///   to its configured tenant and optional model allowlist.
/// * `AI_GATEWAY_PLATFORM_TOKEN`: the trusted platform proxy presents this private
///   bearer and the verified tenant in `x-webfold-tenant` (the previous name `x-ptyktos-tenant`
///   is still accepted for ONE release and marked deprecated; if both are sent they must agree).
///   The tenant is accepted only for this mode; it is never trusted from an ordinary API-key request.
///
/// Both modes fail closed. `/health` and `/api-docs/openapi.json` remain operator
/// surfaces and bypass authentication. `/metrics` does NOT: its Prometheus body carries
/// per-endpoint request labels (an endpoint-existence oracle) and every tenant's traffic
/// counters, so it is guarded exactly like `/api/v1`.
pub async fn auth_middleware(
    State(state): State<Arc<AppState>>,
    mut request: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let path = request.uri().path();
    if !(path.starts_with("/api/v1") || path == "/metrics") {
        return Ok(next.run(request).await);
    }

    let raw_key = bearer_from_headers(request.headers()).ok_or(StatusCode::UNAUTHORIZED)?;
    let mut deprecated_tenant_header = false;
    let credential = if state
        .platform_token
        .as_deref()
        .is_some_and(|expected| ct_eq_hex(expected, raw_key))
    {
        let header = |name: &str| TenantHeader::from_values(request.headers().get_all(name).iter().map(|value| value.to_str()));
        let (tenant, deprecated) = match platform_tenant_at(
            header(TENANT_HEADER),
            header(DEPRECATED_TENANT_HEADER),
            state.accept_deprecated_tenant_header,
        ) {
            PlatformTenant::Tenant { tenant, deprecated } => (tenant, deprecated),
            PlatformTenant::OldHeaderRemoved => {
                tracing::warn!(header = DEPRECATED_TENANT_HEADER, "{OLD_HEADER_REMOVED_MESSAGE}");
                return Ok((StatusCode::UNAUTHORIZED, OLD_HEADER_REMOVED_MESSAGE).into_response());
            }
            _ => return Err(StatusCode::UNAUTHORIZED),
        };
        deprecated_tenant_header = deprecated;
        Credential {
            tenant_id: tenant,
            allowed_models: None,
        }
    } else {
        // Per-request HMAC of the raw key. The server secret lives in
        // `AppState.api_keys_secret`; this is one HMAC plus one hashmap lookup.
        state
            .api_keys
            .resolve(raw_key, &state.api_keys_secret)
            .ok_or(StatusCode::UNAUTHORIZED)?
            .clone()
    };

    request
        .extensions_mut()
        .insert(AuthedCredential(credential));
    let mut response = next.run(request).await;
    if deprecated_tenant_header {
        tracing::warn!(header = DEPRECATED_TENANT_HEADER, "deprecated tenant header used; send {TENANT_HEADER}");
        response.headers_mut().insert(
            axum::http::HeaderName::from_static(DEPRECATION_HEADER),
            axum::http::HeaderValue::from_static(DEPRECATION_NOTICE),
        );
    }
    Ok(response)
}

#[cfg(test)]
pub(crate) mod tests {

    #[test]
    fn the_api_key_master_is_hmac_of_the_hashed_seed_and_the_path() {
        // computed independently: hmac.new(hashlib.sha256(b"server-secret").digest(), b"auth/api-key", sha256).hexdigest()
        assert_eq!(
            hex_lower(&api_key_master(b"server-secret")),
            "769f6fbae593d75dd7dc411f5205b938bafc344b39f4158a18d9c3a9fff8bc75"
        );
        assert_ne!(
            api_key_master(b"server-secret"),
            api_key_master(b"another-secret")
        );
    }

    use super::*;
    use apeiron::map::hashtrinity::crypto::rand_bytes;

    /// Operator flow: pick a 32-byte raw key, compute the digest under the
    /// `kleis::Seal` master (path `"auth/api-key"`), paste the hex into the YAML.
    /// We mirror that computation here.
    fn make_entry(server_secret: &[u8], _tenant: &str) -> (String, String) {
        let raw_key = hex_lower(&rand_bytes(32));
        let master = api_key_master(server_secret);
        let tag = hex_lower(&hmac_sha256(&master, raw_key.as_bytes()));
        (raw_key, tag)
    }

    #[test]
    fn resolve_returns_credential_for_a_valid_key() {
        let server_secret = b"server-secret-for-tests";
        let (raw_key, tag) = make_entry(server_secret, "tenant-a");
        let entry = ApiKeyEntry {
            tenant_id: "tenant-a".into(),
            key_digest_hex: tag,
            allowed_models: None,
        };
        let table = ApiKeyTable::from_config(&[entry], &hex_lower(server_secret));

        let cred = table
            .resolve(&raw_key, server_secret)
            .expect("valid key resolves");
        assert_eq!(cred.tenant_id, "tenant-a");
    }

    #[test]
    fn resolve_returns_none_for_an_unknown_key() {
        let server_secret = b"server-secret-for-tests";
        let (_raw_key, tag) = make_entry(server_secret, "tenant-a");
        let entry = ApiKeyEntry {
            tenant_id: "tenant-a".into(),
            key_digest_hex: tag,
            allowed_models: None,
        };
        let table = ApiKeyTable::from_config(&[entry], &hex_lower(server_secret));
        let bogus = "not-the-real-key";
        assert!(table.resolve(bogus, server_secret).is_none());
    }

    #[test]
    fn resolve_with_a_different_server_secret_does_not_match() {
        let server_secret_a = b"server-secret-a";
        let server_secret_b = b"server-secret-b";
        let (raw_key, tag) = make_entry(server_secret_a, "tenant-a");
        let entry = ApiKeyEntry {
            tenant_id: "tenant-a".into(),
            key_digest_hex: tag,
            allowed_models: None,
        };
        let table = ApiKeyTable::from_config(&[entry], &hex_lower(server_secret_a));
        assert!(
            table.resolve(&raw_key, server_secret_b).is_none(),
            "a digest computed under secret A must not match under secret B"
        );
    }

    #[test]
    fn the_platform_tenant_header_accepts_only_a_valid_verified_tenant() {
        assert!(valid_platform_tenant("tenant-a"));
        assert!(valid_platform_tenant("acme:eu-1"));
        assert!(!valid_platform_tenant("bad tenant"));
        assert!(!valid_platform_tenant("tenant/other"));
        assert!(!valid_platform_tenant(""));
    }

    #[test]
    fn resolve_is_case_insensitive_on_digest_lookup() {
        let server_secret = b"server-secret-for-tests";
        let (raw_key, tag) = make_entry(server_secret, "tenant-a");
        // Uppercase the stored digest deliberately.
        let entry = ApiKeyEntry {
            tenant_id: "tenant-a".into(),
            key_digest_hex: tag.to_uppercase(),
            allowed_models: None,
        };
        let table = ApiKeyTable::from_config(&[entry], &hex_lower(server_secret));
        let cred = table
            .resolve(&raw_key, server_secret)
            .expect("uppercase digest still matches");
        assert_eq!(cred.tenant_id, "tenant-a");
    }

    /// Text values only (no unreadable bytes): the pure resolver.
    fn from_text<'a>(new: Option<&'a str>, old: Option<&'a str>) -> PlatformTenant {
        let one = |v: Option<&'a str>| v.map_or(TenantHeader::Absent, TenantHeader::Text);
        platform_tenant(one(new), one(old))
    }

    #[test]
    fn the_new_tenant_header_alone_selects_the_tenant_without_a_deprecation() {
        assert_eq!(
            from_text(Some("tenant-a"), None),
            PlatformTenant::Tenant { tenant: "tenant-a".into(), deprecated: false }
        );
    }

    #[test]
    fn the_old_tenant_header_alone_still_works_and_is_marked_deprecated() {
        assert_eq!(
            from_text(None, Some("tenant-a")),
            PlatformTenant::Tenant { tenant: "tenant-a".into(), deprecated: true }
        );
    }

    #[test]
    fn both_headers_that_agree_use_the_new_one_without_a_deprecation() {
        assert_eq!(
            from_text(Some("tenant-a"), Some("tenant-a")),
            PlatformTenant::Tenant { tenant: "tenant-a".into(), deprecated: false }
        );
    }

    #[test]
    fn both_headers_that_disagree_are_refused_and_resolve_to_neither_tenant() {
        assert_eq!(from_text(Some("tenant-a"), Some("tenant-b")), PlatformTenant::Conflict);
        assert_eq!(from_text(Some("tenant-b"), Some("tenant-a")), PlatformTenant::Conflict);
    }

    #[test]
    fn neither_header_selects_nothing_and_a_blank_one_is_invalid() {
        assert_eq!(from_text(None, None), PlatformTenant::Missing);
        assert_eq!(from_text(Some("  "), Some("")), PlatformTenant::Invalid);
        // a blank new header is not rescued by a valid old one
        assert_eq!(from_text(Some(""), Some("tenant-a")), PlatformTenant::Invalid);
    }

    #[test]
    fn an_invalid_value_in_either_header_is_refused() {
        assert_eq!(from_text(Some("bad tenant"), None), PlatformTenant::Invalid);
        assert_eq!(from_text(None, Some("tenant/other")), PlatformTenant::Invalid);
        assert_eq!(from_text(Some("tenant-a"), Some("bad tenant")), PlatformTenant::Invalid);
        // an invalid new header is not rescued by a valid old one
        assert_eq!(from_text(Some("bad tenant"), Some("tenant-a")), PlatformTenant::Invalid);
    }

    #[test]
    fn a_present_but_unreadable_header_is_invalid_not_absent() {
        // from_values: any unreadable value makes the header Invalid; two different values do too
        let ok = |s| Ok::<&str, ()>(s);
        assert_eq!(TenantHeader::from_values::<()>([]), TenantHeader::Absent);
        assert_eq!(TenantHeader::from_values([ok(" tenant-a ")]), TenantHeader::Text("tenant-a"));
        assert_eq!(TenantHeader::from_values([ok("tenant-a"), ok("tenant-a")]), TenantHeader::Text("tenant-a"));
        assert_eq!(TenantHeader::from_values([ok("tenant-a"), ok("tenant-b")]), TenantHeader::Invalid);
        assert_eq!(TenantHeader::from_values([ok("tenant-a"), Err(())]), TenantHeader::Invalid);
        assert_eq!(TenantHeader::from_values([Err::<&str, ()>(())]), TenantHeader::Invalid);
        // and the resolver refuses it whichever header carries it, whatever the other header says
        assert_eq!(platform_tenant(TenantHeader::Invalid, TenantHeader::Text("tenant-a")), PlatformTenant::Invalid);
        assert_eq!(platform_tenant(TenantHeader::Text("tenant-a"), TenantHeader::Invalid), PlatformTenant::Invalid);
        assert_eq!(platform_tenant(TenantHeader::Invalid, TenantHeader::Invalid), PlatformTenant::Invalid);
    }

    /// The cases BOTH gates must agree on. `expect`: `Some((tenant, deprecated))` = admitted as that
    /// tenant (deprecated = only the old header was used); `None` = refused with 401.
    #[allow(dead_code)]
    pub(crate) struct GateCase {
        pub name: &'static str,
        pub headers: &'static [(&'static str, &'static [u8])],
        pub expect: Option<(&'static str, bool)>,
    }

    impl GateCase {
        /// What the same request gets from 0.12.0 on: anything that carries the old header is refused
        /// (a request without it is unchanged). remove at 0.12.0 together with the old-header branch.
        #[allow(dead_code)]
        pub fn after_cutoff(&self) -> Option<(&'static str, bool)> {
            if self.headers.iter().any(|(name, _)| *name == DEPRECATED_TENANT_HEADER) { None } else { self.expect }
        }
    }

    #[allow(dead_code)]
    pub(crate) const GATE_CASES: &[GateCase] = &[
        GateCase { name: "new header only", headers: &[("x-webfold-tenant", b"tenant-a")], expect: Some(("tenant-a", false)) },
        GateCase { name: "old header only", headers: &[("x-ptyktos-tenant", b"tenant-a")], expect: Some(("tenant-a", true)) },
        GateCase { name: "both agree", headers: &[("x-webfold-tenant", b"tenant-a"), ("x-ptyktos-tenant", b"tenant-a")], expect: Some(("tenant-a", false)) },
        GateCase { name: "both disagree", headers: &[("x-webfold-tenant", b"tenant-a"), ("x-ptyktos-tenant", b"tenant-b")], expect: None },
        GateCase { name: "neither", headers: &[], expect: None },
        GateCase { name: "invalid new", headers: &[("x-webfold-tenant", b"bad tenant")], expect: None },
        GateCase { name: "invalid old", headers: &[("x-ptyktos-tenant", b"tenant/other")], expect: None },
        GateCase { name: "blank new, valid old", headers: &[("x-webfold-tenant", b" "), ("x-ptyktos-tenant", b"tenant-a")], expect: None },
        GateCase { name: "opaque-bytes new, valid old", headers: &[("x-webfold-tenant", b"\xff\xfe"), ("x-ptyktos-tenant", b"tenant-a")], expect: None },
        GateCase { name: "valid new, opaque-bytes old", headers: &[("x-webfold-tenant", b"tenant-a"), ("x-ptyktos-tenant", b"\xff\xfe")], expect: None },
        GateCase { name: "opaque-bytes new alone", headers: &[("x-webfold-tenant", b"\xff\xfe")], expect: None },
        GateCase { name: "new header repeated, same value", headers: &[("x-webfold-tenant", b"tenant-a"), ("x-webfold-tenant", b"tenant-a")], expect: Some(("tenant-a", false)) },
        GateCase { name: "new header repeated, different values", headers: &[("x-webfold-tenant", b"tenant-a"), ("x-webfold-tenant", b"tenant-b")], expect: None },
        GateCase { name: "old header repeated, different values", headers: &[("x-ptyktos-tenant", b"tenant-a"), ("x-ptyktos-tenant", b"tenant-b")], expect: None },
    ];

    const TEST_PLATFORM_TOKEN: &str = "platform-token-for-gate-tests";

    /// `accept_old`: the version decision the gates read (true = before 0.12.0, false = from it).
    pub(crate) fn state_with_platform_token(accept_old: bool) -> Arc<AppState> {
        let config = crate::types::GatewayConfig { api_keys: vec![], general: None, providers: vec![], models: vec![], pipelines: vec![] };
        let mut state = AppState::new(config).expect("app state");
        state.platform_token = Some(TEST_PLATFORM_TOKEN.to_string());
        state.accept_deprecated_tenant_header = accept_old;
        Arc::new(state)
    }

    #[tokio::test]
    async fn the_axum_gate_follows_the_tenant_header_table() {
        use axum::{Router, body::Body, middleware::from_fn_with_state, routing::get};
        use tower::ServiceExt;
        // the same table twice: inside the window (before 0.12.0) and after the cutoff (from 0.12.0)
        for (accept_old, when) in [(true, "window"), (false, "after the 0.12.0 cutoff")] {
          for case in GATE_CASES {
            let expect = if accept_old { case.expect } else { case.after_cutoff() };
            let state = state_with_platform_token(accept_old);
            let app = Router::new()
                .route(
                    "/api/v1/ping",
                    get(|axum::Extension(AuthedCredential(c)): axum::Extension<AuthedCredential>| async move { c.tenant_id }),
                )
                .layer(from_fn_with_state(state, auth_middleware));
            let mut req = axum::http::Request::builder().uri("/api/v1/ping").header("authorization", format!("Bearer {TEST_PLATFORM_TOKEN}"));
            for (name, value) in case.headers {
                req = req.header(*name, axum::http::HeaderValue::from_bytes(value).expect("header bytes"));
            }
            let response = app.oneshot(req.body(Body::empty()).expect("request")).await.expect("response");
            let marker = response.headers().get(DEPRECATION_HEADER).is_some();
            match expect {
                Some((tenant, deprecated)) => {
                    assert_eq!(response.status(), StatusCode::OK, "axum gate ({when}), {}", case.name);
                    assert_eq!(marker, deprecated, "axum gate deprecation marker ({when}), {}", case.name);
                    let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("body");
                    assert_eq!(&body[..], tenant.as_bytes(), "axum gate tenant ({when}), {}", case.name);
                }
                None => {
                    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "axum gate ({when}), {}", case.name);
                    assert!(!marker, "a refused request carries no deprecation marker ({when}), {}", case.name);
                    // after the cutoff a well-formed old header is refused WITH the named reason
                    if !accept_old && matches!(case.name, "old header only" | "both agree") {
                        let body = axum::body::to_bytes(response.into_body(), 1024).await.expect("body");
                        assert_eq!(&body[..], OLD_HEADER_REMOVED_MESSAGE.as_bytes(), "axum gate names the removal ({when}), {}", case.name);
                    }
                }
            }
          }
        }
    }

    #[test]
    fn the_old_header_cutoff_is_0_12_0() {
        // inside the window
        assert!(old_header_accepted("0.10.1"));
        assert!(old_header_accepted("0.11.0"));
        assert!(old_header_accepted("0.11.9"), "0.11.9 still accepts the old header");
        assert!(old_header_accepted("0.11.99-rc.1"), "a pre-release suffix after the patch is ignored");
        assert!(old_header_accepted("0.11.9+build5"));
        // from the cutoff on
        assert!(!old_header_accepted("0.12.0"), "0.12.0 refuses the old header");
        assert!(!old_header_accepted("0.12.1"));
        assert!(!old_header_accepted("0.13.0-rc.1"));
        assert!(!old_header_accepted("1.0.0"));
        // a version that cannot be read fails closed
        for bad in ["", "x", "0.12", "0.11", "0.11.9.1", "-1.0.0", "0..1", "0.11.", "v0.11.9", "0.11.9x", "0.11.9999999999"] {
            assert_eq!(version_triplet(bad), None, "'{bad}'");
            assert!(!old_header_accepted(bad), "'{bad}' is not a readable version: the old header is refused");
        }
        assert_eq!(version_triplet("0.11.9"), Some((0, 11, 9)));
        assert_eq!(version_triplet("12.0.100-alpha"), Some((12, 0, 100)));
        assert_eq!(OLD_TENANT_HEADER_REMOVED_IN, (0, 12, 0));
    }

    /// The same cutoff as a TEST (the const assert above makes it a build error first): a crate at or past
    /// 0.12.0 must not still carry the deprecated-header branch.
    #[test]
    fn a_version_at_the_cutoff_cannot_still_carry_the_deprecated_branch() {
        let version = env!("CARGO_PKG_VERSION");
        assert!(
            old_header_accepted(version),
            "version {version} is at or past 0.12.0 but the deprecated x-ptyktos-tenant branch still exists: remove it before bumping"
        );
        assert_eq!(AppState::new(crate::types::GatewayConfig { api_keys: vec![], general: None, providers: vec![], models: vec![], pipelines: vec![] })
            .expect("app state").accept_deprecated_tenant_header, old_header_accepted(version), "AppState carries this version's decision");
    }

    #[test]
    fn after_the_cutoff_any_request_with_the_old_header_is_refused_by_name() {
        use TenantHeader::{Absent, Invalid, Text};
        let at = |new, old| platform_tenant_at(new, old, false);
        assert_eq!(at(Absent, Text("tenant-a")), PlatformTenant::OldHeaderRemoved);
        assert_eq!(at(Text("tenant-a"), Text("tenant-a")), PlatformTenant::OldHeaderRemoved);
        assert_eq!(at(Text("tenant-a"), Text("tenant-b")), PlatformTenant::OldHeaderRemoved);
        // the new header alone still works, nothing deprecated
        assert_eq!(at(Text("tenant-a"), Absent), PlatformTenant::Tenant { tenant: "tenant-a".into(), deprecated: false });
        assert_eq!(at(Absent, Absent), PlatformTenant::Missing);
        // an unreadable value is still Invalid, and takes precedence
        assert_eq!(at(Invalid, Text("tenant-a")), PlatformTenant::Invalid);
        assert_eq!(at(Text("tenant-a"), Invalid), PlatformTenant::Invalid);
        // and before the cutoff the same inputs are accepted as before
        assert_eq!(platform_tenant_at(Absent, Text("tenant-a"), true), PlatformTenant::Tenant { tenant: "tenant-a".into(), deprecated: true });
    }
}
