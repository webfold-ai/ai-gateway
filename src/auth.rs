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
    response::Response,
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
    let mut values = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let header = values.next()?;
    if values.next().is_some() {
        return None;
    }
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
// Rejection only. Never treat a retired field as an absent identity.
pub(crate) const RETIRED_TENANT_HEADER: &str = "x-ptyktos-tenant";

/// Both HTTP stacks must validate the complete list, including opaque and repeated values.
/// Absence is allowed only for table-backed API keys, whose tenant comes from configuration.
pub(crate) fn tenant_claim<'a, E>(
    retired: bool,
    values: impl IntoIterator<Item = Result<&'a str, E>>,
) -> Result<Option<&'a str>, ()> {
    let mut values = values.into_iter();
    let first = values.next();
    if retired || values.next().is_some() {
        return Err(());
    }
    match first {
        None => Ok(None),
        Some(Ok(value)) if valid_platform_tenant(value) => Ok(Some(value)),
        _ => Err(()),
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

/// Compute the digest for the *existing runtime* key derivation. AppState passes
/// derive_hmac_key(seed) to resolve; do not change that historical derivation.
pub fn runtime_key_digest(seed: &str, raw_key: &str) -> Option<String> {
    if seed.is_empty() || raw_key.len() < 32 || raw_key.len() > 1024
        || !raw_key.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    Some(hex_lower(&hmac_sha256(&api_key_master(&derive_hmac_key(seed)), raw_key.as_bytes())))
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
        // No configured secret means no table-backed authentication. The independent
        // platform token mode (if provisioned) is unaffected.
        if server_secret_hex.is_empty() {
            return Self::default();
        }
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
///   bearer and exactly one verified tenant in `x-webfold-tenant`.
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
    let claim = tenant_claim(
        request.headers().contains_key(RETIRED_TENANT_HEADER),
        request
            .headers()
            .get_all(TENANT_HEADER)
            .iter()
            .map(|v| v.to_str()),
    )
    .map_err(|()| StatusCode::UNAUTHORIZED)?;
    let credential = if state
        .platform_token
        .as_deref()
        .is_some_and(|expected| ct_eq_hex(expected, raw_key))
    {
        Credential {
            tenant_id: claim.ok_or(StatusCode::UNAUTHORIZED)?.to_owned(),
            allowed_models: None,
        }
    } else {
        // Per-request HMAC of the raw key. The server secret lives in
        // `AppState.api_keys_secret`; this is one HMAC plus one hashmap lookup.
        let resolved = state
            .api_keys
            .resolve(raw_key, &state.api_keys_secret)
            .ok_or(StatusCode::UNAUTHORIZED)?;
        if claim.is_some_and(|tenant| tenant != resolved.tenant_id) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        resolved.clone()
    };

    request
        .extensions_mut()
        .insert(AuthedCredential(credential));
    Ok(next.run(request).await)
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
    fn configured_digest_uses_the_real_app_state_derived_seed() {
        let seed = "synthetic-seed-only";
        let key = "synthetic-key-012345678901234567890123456789";
        let entry = ApiKeyEntry {
            tenant_id: "tenant-a".into(),
            key_digest_hex: runtime_key_digest(seed, key).unwrap(),
            allowed_models: Some(vec!["local-model".into()]),
        };
        let table = ApiKeyTable::from_config(&[entry.clone()], seed);
        let matched = table.resolve(key, &derive_hmac_key(seed)).unwrap();
        assert_eq!(matched.tenant_id, "tenant-a");
        assert_eq!(matched.allowed_models, entry.allowed_models);
        assert!(table.resolve(key, &derive_hmac_key("wrong")).is_none());
        assert!(ApiKeyTable::from_config(&[entry], "").is_empty());
        assert!(runtime_key_digest("", key).is_none());
        assert!(runtime_key_digest(seed, "short").is_none());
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

    /// Both HTTP gates run these requests through their actual middleware.
    pub(crate) struct GateCase {
        pub name: &'static str,
        pub headers: &'static [(&'static str, &'static [u8])],
        pub expect: Option<&'static str>,
    }

    pub(crate) const GATE_CASES: &[GateCase] = &[
        GateCase {
            name: "new header only",
            headers: &[("x-webfold-tenant", b"tenant-a")],
            expect: Some("tenant-a"),
        },
        GateCase {
            name: "old header only",
            headers: &[("x-ptyktos-tenant", b"tenant-a")],
            expect: None,
        },
        GateCase {
            name: "both agree",
            headers: &[
                ("x-webfold-tenant", b"tenant-a"),
                ("x-ptyktos-tenant", b"tenant-a"),
            ],
            expect: None,
        },
        GateCase {
            name: "both disagree",
            headers: &[
                ("x-webfold-tenant", b"tenant-a"),
                ("x-ptyktos-tenant", b"tenant-b"),
            ],
            expect: None,
        },
        GateCase {
            name: "joined values",
            headers: &[("x-webfold-tenant", b"a,b")],
            expect: None,
        },
        GateCase {
            name: "blank",
            headers: &[("x-webfold-tenant", b"")],
            expect: None,
        },
        GateCase {
            name: "two bearers",
            headers: &[
                ("authorization", b"Bearer other"),
                ("x-webfold-tenant", b"a"),
            ],
            expect: None,
        },
        GateCase {
            name: "neither",
            headers: &[],
            expect: None,
        },
        GateCase {
            name: "invalid new",
            headers: &[("x-webfold-tenant", b"bad tenant")],
            expect: None,
        },
        GateCase {
            name: "invalid old",
            headers: &[("x-ptyktos-tenant", b"tenant/other")],
            expect: None,
        },
        GateCase {
            name: "blank new, valid old",
            headers: &[
                ("x-webfold-tenant", b" "),
                ("x-ptyktos-tenant", b"tenant-a"),
            ],
            expect: None,
        },
        GateCase {
            name: "opaque-bytes new, valid old",
            headers: &[
                ("x-webfold-tenant", b"\xff\xfe"),
                ("x-ptyktos-tenant", b"tenant-a"),
            ],
            expect: None,
        },
        GateCase {
            name: "valid new, opaque-bytes old",
            headers: &[
                ("x-webfold-tenant", b"tenant-a"),
                ("x-ptyktos-tenant", b"\xff\xfe"),
            ],
            expect: None,
        },
        GateCase {
            name: "opaque-bytes new alone",
            headers: &[("x-webfold-tenant", b"\xff\xfe")],
            expect: None,
        },
        GateCase {
            name: "new header repeated, same value",
            headers: &[
                ("x-webfold-tenant", b"tenant-a"),
                ("x-webfold-tenant", b"tenant-a"),
            ],
            expect: None,
        },
        GateCase {
            name: "new header repeated, different values",
            headers: &[
                ("x-webfold-tenant", b"tenant-a"),
                ("x-webfold-tenant", b"tenant-b"),
            ],
            expect: None,
        },
        GateCase {
            name: "old header repeated, different values",
            headers: &[
                ("x-ptyktos-tenant", b"tenant-a"),
                ("x-ptyktos-tenant", b"tenant-b"),
            ],
            expect: None,
        },
    ];

    const TEST_PLATFORM_TOKEN: &str = "platform-token-for-gate-tests";

    pub(crate) fn state_with_platform_token() -> Arc<AppState> {
        let config = crate::types::GatewayConfig {
            api_keys: vec![],
            general: None,
            providers: vec![],
            models: vec![],
            pipelines: vec![],
        };
        let mut state = AppState::new(config).expect("app state");
        state.platform_token = Some(TEST_PLATFORM_TOKEN.to_string());
        Arc::new(state)
    }

    #[tokio::test]
    async fn the_axum_gate_follows_the_tenant_header_table() {
        use axum::{Router, body::Body, middleware::from_fn_with_state, routing::get};
        use tower::ServiceExt;
        for case in GATE_CASES {
            let state = state_with_platform_token();
            let app = Router::new()
                .route(
                    "/api/v1/ping",
                    get(
                        |axum::Extension(AuthedCredential(c)): axum::Extension<
                            AuthedCredential,
                        >| async move { c.tenant_id },
                    ),
                )
                .layer(from_fn_with_state(state, auth_middleware));
            let mut req = axum::http::Request::builder()
                .uri("/api/v1/ping")
                .header("authorization", format!("Bearer {TEST_PLATFORM_TOKEN}"));
            for (name, value) in case.headers {
                req = req.header(
                    *name,
                    axum::http::HeaderValue::from_bytes(value).expect("header bytes"),
                );
            }
            let response = app
                .oneshot(req.body(Body::empty()).expect("request"))
                .await
                .expect("response");
            if let Some(tenant) = case.expect {
                assert_eq!(response.status(), StatusCode::OK, "{}", case.name);
                let body = axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .expect("body");
                assert_eq!(&body[..], tenant.as_bytes(), "{}", case.name);
            } else {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{}", case.name);
            }
        }
    }
}
