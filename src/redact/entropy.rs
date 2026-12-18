//! Layer 1 — Shannon entropy over long alphanumeric-ish tokens.
//!
//! This is the only layer that catches a key format nobody has written a rule
//! for yet, which is why it runs first and unconditionally. It is also the
//! bluntest, so its threshold is the single most consequential number in the
//! crate: too low and every git SHA and base64 asset in a transcript is
//! destroyed, too high and real keys walk through.
//!
//! One rule here depends on the clock - the upper bound of the ULID window - and
//! the clock is a parameter, never a read: [`detect`] is handed `now_ms` by its
//! caller and passes it down. Nothing in this module calls `SystemTime`, because
//! on `wasm32-unknown-unknown` that panics (see `lib.rs`).

use std::sync::OnceLock;

use regex::Regex;

use crate::region::Region;
use crate::Category;

/// Minimum Shannon entropy (bits/byte) for a token to read as a secret.
///
/// 4.5 is an empirical threshold, and a well-established one for this job:
/// above common English words and identifiers, below the ~5.0+ that real API
/// keys and tokens sit at. The negative test cases in `tests/negatives.rs` are
/// what hold this number honest — changing it without running them is how a
/// transcript corpus quietly turns into `[REDACTED]` soup.
pub(crate) const ENTROPY_THRESHOLD: f64 = 4.5;

/// Candidate token shape. `/` is deliberately excluded so a long file path is
/// not swallowed as one token; base64 and JWTs still surface as high-entropy
/// segments between the slashes and dots.
fn token_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[A-Za-z0-9+_=-]{10,}").expect("static pattern"))
}

/// Every token of `input` that reads as a secret, judged against a clock of
/// `now_ms` milliseconds since the Unix epoch (used only for the upper bound of
/// the ULID window, see [`is_ulid`]).
pub(crate) fn detect(input: &str, now_ms: u64) -> Vec<Region> {
    let mut regions = Vec::new();
    for found in token_pattern().find_iter(input) {
        let (mut start, end) = (found.start(), found.end());

        // Don't eat the letter of a JSON escape sequence. In `"a.go\nmodel_id"`
        // the token regex can start at the `n` of `\n`; replacing from there
        // leaves a dangling `\` in front of the placeholder and produces invalid
        // JSON. Only the known escape letters are skipped, so a real secret that
        // merely follows a literal backslash still gets caught.
        if start > 0 && input.as_bytes()[start - 1] == b'\\' {
            let first = input.as_bytes()[start];
            if matches!(
                first,
                b'n' | b't' | b'r' | b'b' | b'f' | b'u' | b'"' | b'\\' | b'/'
            ) {
                start += 1;
                if end - start < 10 {
                    continue;
                }
            }
        }

        if is_digest(input, start, end, &input[start..end], now_ms) {
            continue;
        }
        if shannon_entropy(&input[start..end]) > ENTROPY_THRESHOLD {
            regions.push(Region::new(start, end, Category::Entropy));
        }
    }
    regions
}

/// Is this token a content digest rather than a credential?
///
/// A hash is high-entropy by construction, so the layer above flags every one -
/// and a tool result is full of them: `sha256sum` output, a git commit, a Docker
/// image digest, an npm lockfile's `sha512-` integrity. Redacting those destroys
/// the very identifiers a transcript exists to record. The shapes are narrow and
/// format-anchored (hex of a digest length, an SRI algorithm prefix, an
/// algorithm label immediately before the value), so a key that merely happens to
/// be hex is still caught unless it is exactly a digest's length.
///
/// The cost is deliberate: a hex-encoded secret of exactly 32/40/64/128
/// characters passes this layer. The vendor corpus and the provider prefixes
/// still see it, and a digest is the far more common thing in a tool result.
fn is_digest(input: &str, start: usize, end: usize, token: &str, now_ms: u64) -> bool {
    if matches!(token.len(), 32 | 40 | 64 | 128) && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    let lower = token.to_ascii_lowercase();
    if ["sha1-", "sha256-", "sha384-", "sha512-", "md5-", "blake3-"]
        .iter()
        .any(|algo| lower.starts_with(algo))
    {
        return true;
    }
    // The token is one segment of a digest, split by `/` or `+` in its base64:
    // judge the whole word, not the segment, so every segment of
    // `sha256:47DEQpj8HBSa+/TImW+...` is exempt, not only the first.
    let word_char =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, ':' | '+' | '/' | '_' | '=' | '-');
    let word_start = input[..start]
        .char_indices()
        .rev()
        .find(|(_, c)| !word_char(*c))
        .map_or(0, |(i, c)| i + c.len_utf8());
    let word_end = input[end..]
        .find(|c: char| !word_char(c))
        .map_or(input.len(), |i| end + i);
    let raw_word = &input[word_start..word_end];
    // The id rules read the token's own segment of a compound identifier, never
    // the word glued across `:` and `/` the digest rules need (see
    // [`compound_segment`]).
    let segment = compound_segment(raw_word, start - word_start);
    if is_ksuid(segment) || is_ulid(segment, now_ms) {
        return true;
    }
    let word = raw_word.to_ascii_lowercase();
    if is_base64_digest(&word) {
        return true;
    }
    [
        "sha1:", "sha256:", "sha384:", "sha512:", "md5:", "blake3:", "crc32:", "etag:", "sha1-",
        "sha256-", "sha384-", "sha512-", "md5-", "blake3-",
    ]
    .iter()
    .any(|label| word.starts_with(label))
}

/// The separators a compound identifier is joined with. The LangWatch fork
/// writes its event-sourcing keys as `custom_role_changed:<event>:<org>:<holder>`
/// and its aggregate ids as `<org>:billing-source`; a path joins on `/`, a
/// dotted name on `.`, a row on `,` `;` or `|`; and the JSON punctuation is what
/// a fragment quoted in prose carries around each value.
const COMPOUND_SEPARATORS: &[char] = &[':', '.', ',', ';', '|', '/', '"', '\'', '{', '}', '[', ']'];

fn is_compound_separator(c: char) -> bool {
    COMPOUND_SEPARATORS.contains(&c)
}

/// The segment of `word` that holds the byte at `offset`: `word` cut at every
/// compound separator, and the piece the offset lands in returned.
///
/// An id inside a compound identifier is still an id. `local_organization_<29>`
/// followed by `:fixture` is one aggregate id, and before this cut the id rules
/// were handed the whole glued word. The digest rules glue across `:` and `/`
/// on purpose, to judge `sha256:<base64>` and a base64 digest split by `/` as
/// one, so the KSUID in `local_organization_<29>:fixture` was never recognised
/// and the token was left to the entropy threshold. Every removed substring in
/// the staging event log the LangWatch chat classified (45 rows, 24 flagged; 27
/// segments in the idempotency keys, 14 aggregate ids) had this shape: a
/// `local_` id followed by a separator.
///
/// The token regex shares no character with the separators, so a compound is
/// already cut into one token per segment; what the token's own segment adds is
/// that the cut survives the glue: the segment tested is the one the token is
/// in, never a neighbour's. A high-entropy token next to an id is still a key.
fn compound_segment(word: &str, offset: usize) -> &str {
    let mut start = 0;
    let mut end = word.len();
    for (i, c) in word.char_indices() {
        if !is_compound_separator(c) {
            continue;
        }
        if i < offset {
            // Every separator is ASCII, so the next char starts one byte on.
            start = i + 1;
        } else {
            end = i;
            break;
        }
    }
    &word[start..end]
}

/// Is this word a bare base64 digest - `47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=` or
/// its unpadded form `47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU`?
///
/// The shape is narrow on purpose: standard base64, padding only at the end,
/// and the decoded length exactly one a hash produces (MD5 16, SHA-1 20,
/// SHA-224 28, SHA-256 32, SHA-384 48, SHA-512 64). Padding is optional because
/// a digest printed by `openssl dgst -binary | base64 | tr -d '='`, or by an
/// `ETag`, has none - and the decoded length arithmetic is the same either way.
/// A random 40-character token decodes to 30 bytes and stays flagged, so the
/// entropy layer still catches an unknown key format - this only stops it
/// eating the identifiers a transcript exists to record.
fn is_base64_digest(word: &str) -> bool {
    let len = word.len();
    if len < 22 {
        return false;
    }
    let pad = word.bytes().rev().take_while(|b| *b == b'=').count();
    if pad > 2 {
        return false;
    }
    let body = &word[..len - pad];
    if body.is_empty()
        || !body
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return false;
    }
    // Padding is only valid where the last group is short: 2 leftover chars
    // take `==`, 3 take `=`.
    if pad > 0 && !matches!((body.len() % 4, pad), (2, 2) | (3, 1)) {
        return false;
    }
    let decoded = match body.len() % 4 {
        0 => body.len() / 4 * 3,
        // A single leftover character encodes nothing: not a base64 length.
        1 => return false,
        2 => body.len() / 4 * 3 + 1,
        _ => body.len() / 4 * 3 + 2,
    };
    // A 27-character unpadded run is both a sha1-width base64 digest and a
    // KSUID; the KSUID shape (a leading timestamp) decides it in is_ksuid, so
    // the generic rule does not swallow every 27-character word here.
    if pad == 0 && decoded == 20 {
        return false;
    }
    matches!(decoded, 16 | 20 | 28 | 32 | 48 | 64)
}

/// The base62 alphabet a KSUID is written in.
const KSUID_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Is this word a KSUID - a base62 id whose leading timestamp is plausible?
///
/// Two forms, because two generators exist and only one of them is ours:
///
/// * the standard KSUID, 27 base62 characters encoding 20 bytes, its 4-byte
///   timestamp first (`conduit/redact/tests/ksuid_ids.rs`'s first control);
/// * the LangWatch fork's own id, `[env_]resource_` followed by 29 base62
///   characters encoding 21 bytes, its 48-bit timestamp in bytes 2..8, its
///   resource from the fork's own resource allowlist ([`LANGWATCH_RESOURCES`])
///   and its environment of the fork's shape
///   (`packages/ksuid` `validation.ts` `DECODED_LEN = 21`, `ENCODED_LEN = 29`,
///   `KSUID_REGEX`; `tests/compound_ids.rs` reads the `local_` form).
///
/// The fork's `TenantId`, `EventId` and `IdempotencyKey` are the second form,
/// and a rule that flags "any high-entropy base62 word" eats 41 of 200 of them.
/// A timestamp in the window a KSUID's epoch lands in (2015..2100) is structure
/// no secret has, so it is what separates an id from a key.
///
/// The residual is stated rather than hidden: a base62 secret whose leading
/// timestamp bytes happen to fall in that window is exempted. No token class
/// this crate names has either length, and the labelled and URL-userinfo rules
/// run before any of this - a credential in a context that names it is still
/// redacted, the credential layer's bare-colon rule included: a value of an
/// id's shape behind a lone credential word (`token:<id>`) is a labelled
/// credential, not prose (`credential.rs` `is_id_shaped`).
///
/// No clock is read: both KSUID windows are fixed constants (2015..2100), which
/// is why the 600 KSUID controls never trapped on `wasm32-unknown-unknown`.
fn is_ksuid(word: &str) -> bool {
    if is_langwatch_ksuid(word) {
        return true;
    }
    // The standard KSUID: 27 base62 chars, 20 bytes, a 32-bit timestamp first.
    if word.len() == 27 {
        if let Some(value) = decode_base62::<20>(word) {
            let timestamp = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
            return (1_420_070_400..=4_102_444_800).contains(&timestamp);
        }
    }
    false
}

/// The resource prefixes the LangWatch fork mints **as ids**.
///
/// The rule is *the resources the fork mints*, read from its source - and
/// `packages/ksuid/src/resources.ts` (`KSUID_RESOURCES`) is one file that names
/// them, not the boundary. `Node.generate(resource)` checks only that the name
/// is non-empty (`packages/ksuid/src/node.ts`), so a resource is wherever the
/// fork calls `generate("<name>")`. 66 of the 68 names of `resources.ts` come
/// first, verbatim and in file order; then the ones its source mints without
/// listing them there, each with the call site it is read from.
///
/// Two names of `resources.ts` are deliberately absent, because what the fork
/// mints under them is not an id but a **capability token** - the token class,
/// which `credential.rs` `capability_tokens` names instead: `ait`, the
/// connected agent's session token, and `invite`, the invite code carried as
/// the capability in the accept link. They sat in this list since #30, and a
/// bare `local_ait_<29>` - a live session token - was kept on every seam for
/// it (review R2-3).
///
/// * `authzcmd` - the authorization command id:
///   `modules/authz/process/src/services/authz-billing-role.service.ts:86`,
///   `commandId: commandId ?? generate("authzcmd").toString()`, absent from
///   `resources.ts`. The staging event log the LangWatch chat classified carried
///   3 of its 27 removed idempotency-key segments as `local_authzcmd_<29>`;
///   `tests/compound_ids.rs` reads 200 of them, bare and in the staging shapes.
const LANGWATCH_RESOURCES: &[&str] = &[
    "agent",
    "agenttesttrace",
    "agenttestworkflow",
    "annotationscore",
    "automationclaim",
    "batchresult",
    "bulkfile",
    "call",
    "cost",
    "eval",
    "event",
    "experiment",
    "exprunresult",
    "mdcfg",
    "mdcs",
    "provider",
    "mpscope",
    "monitor",
    "organization",
    "pod",
    "presignedupload",
    "project",
    "record",
    "scenario",
    "scenariobatch",
    "scenariorun",
    "suite",
    "span",
    "storedobject",
    "team",
    "thread",
    "trigger",
    "logrecord",
    "tracesummary",
    "trackedevent",
    "user",
    "promptthread",
    "datasetrecord",
    "group",
    "insight",
    "insightreader",
    "insightrun",
    "rolebinding",
    "apikeyrole",
    "bugreport",
    "dataset",
    "langyconv",
    "langymsg",
    "langyturn",
    "langycall",
    "langywait",
    "langyctlreq",
    "langyinst",
    "langyaction",
    "topicrun",
    "topicrunhist",
    "topicmodel",
    "pminstance",
    "pminbox",
    "pmoutbox",
    "webhookendpoint",
    "export",
    "traceedit",
    "workflow",
    "workflowtrace",
    "workflowversion",
    // Minted by the fork's source, not listed in `resources.ts`.
    "authzcmd",
];

/// The shape of an environment the fork writes: `[a-z][a-z0-9]{0,15}`, then `_`.
///
/// The fork has no environment enum. `node.environment` is whatever string
/// `checkPrefix` accepts (`validation.ts` `PREFIX_REGEX = /^[a-z\d]+$/`), set per
/// deployment (`setEnvironment`), and `prod` is the implied default that is never
/// written (`splitPrefixId` refuses an explicit `prod_`). The first rule here
/// listed six names, and the staging log the LangWatch chat classified ran on
/// `local` - which the list happened to carry - while the #30 review had already
/// named the gap: an unlisted real environment is redacted. So the environment
/// is a shape now, bounded the way a deployment name is bounded, and the next
/// `e2e` or `preview2` costs no core change.
///
/// The shape is not what stops a credential: that is the resource allowlist the
/// segment must sit before ([`LANGWATCH_RESOURCES`]), so `token_<suffix>` stays
/// a word, and the credential layer's precedence over `token_project_<suffix>`
/// is its own rule (`credential.rs` `prefixed_credential`).
fn is_environment_shape(environment: &str) -> bool {
    let bytes = environment.as_bytes();
    (1..=16).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// The fork's id: `[env_]resource_` plus 29 base62 chars, the prefix from the
/// fork's own resource allowlist behind an environment of the fork's shape,
/// rather than any credential-looking word.
///
/// The prefix is what a leaked token would hide behind (`token_<a KSUID-shaped
/// suffix>`), so the resource is named exactly: one the fork mints, optionally
/// behind an environment-shaped word. Anything else is not an id.
fn is_langwatch_ksuid(word: &str) -> bool {
    let Some((prefix, encoded)) = word.rsplit_once('_') else {
        return false;
    };
    if encoded.len() != 29 {
        return false;
    }
    let resource = match prefix.rsplit_once('_') {
        Some((environment, resource)) => {
            if !is_environment_shape(environment) {
                return false;
            }
            resource
        }
        None => prefix,
    };
    if !LANGWATCH_RESOURCES.contains(&resource) {
        return false;
    }
    let Some(value) = decode_base62::<21>(encoded) else {
        return false;
    };
    let timestamp = value[2..8]
        .iter()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    (1_420_070_400..=4_102_444_800).contains(&timestamp)
}

/// The Crockford base32 alphabet a ULID is written in (`ulid` 1.2.1,
/// `src/base32.rs` `ALPHABET`). Decoding accepts either case, as that crate's
/// `LOOKUP` does: the canonical form is upper case, and a lower-case id parses
/// to the same value.
const ULID_ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// The earliest timestamp a caretaker ULID can carry: 2020-01-01T00:00:00Z in
/// milliseconds. Caretaker mints nothing older, and a 26-character base32 word
/// whose leading timestamp lands before it is a word, not one of its ids.
const ULID_EARLIEST_MS: u64 = 1_577_836_800_000;

/// How far ahead of the clock an id may be minted: one day, for a host whose
/// clock runs a little fast. The bound only ever moves forward, so an id that
/// survives the seam today survives it tomorrow.
const ULID_CLOCK_SKEW_MS: u64 = 86_400_000;

/// Is this word a ULID - 26 Crockford base32 characters whose leading 48 bits
/// are a plausible millisecond timestamp - bare, or behind a prefix caretaker
/// mints?
///
/// Caretaker's identifiers are ULIDs: `caretaker-domain/src/identifier.rs`
/// `typed_id!` writes `format!("{prefix}{ulid}")` over `::ulid::Ulid::new()`,
/// and its events and receipts carry them as plain strings - `chg_` for a
/// change, `evi_` for evidence, `polrec_` for a policy receipt. A ULID is 128
/// bits in 26 characters: a 48-bit millisecond timestamp first, then 80 random
/// bits. The entropy of a 26-character word over a 32-symbol alphabet sits
/// just under the threshold on average, so most ULIDs were never flagged - but
/// the tail above it is real (measured on the core before this rule: 416 of
/// 3200 prefixed caretaker ids, 6615 of 32000 minted live), and a signed
/// evidence line whose id is replaced is a corrupted receipt.
///
/// The same two shapes as [`is_ksuid`], for the same reason:
///
/// * the bare ULID, accepted in either case;
/// * `[resource]_<ulid>`, only where the resource is one caretaker's own id
///   module names ([`CARETAKER_RESOURCES`]). An unknown prefix is not an id:
///   the token could be `token_<a ULID-shaped suffix>`.
///
/// The timestamp window is what separates an id from a key: not before 2020,
/// not after `now_ms` plus a day. The residual is stated rather than hidden - a
/// 26-character base32 secret whose leading timestamp lands in that window is
/// exempted, and only that: a word with no timestamp, or a prefix caretaker
/// does not mint, is judged by its entropy exactly as before.
///
/// `now_ms` is the caller's clock, in milliseconds since the Unix epoch. It is
/// a parameter because it must be: `SystemTime::now()` panics on
/// `wasm32-unknown-unknown`, the target the LangWatch wasm binding builds for,
/// and the first bare ULID reached this rule and trapped there.
fn is_ulid(word: &str, now_ms: u64) -> bool {
    if is_timestamped_ulid(word, now_ms) {
        return true;
    }
    let Some((prefix, encoded)) = word.rsplit_once('_') else {
        return false;
    };
    CARETAKER_RESOURCES.contains(&prefix) && is_timestamped_ulid(encoded, now_ms)
}

/// The resource prefixes caretaker mints, verbatim from the `typed_id!`
/// invocations in `caretaker-domain/src/identifier.rs` (the one place its
/// prefixes are named; every other crate imports the newtypes): lines 72-86 at
/// main `01944d7e`, plus `PolicyReceiptId` (line 87) on the policy-artefact
/// branch that carries the signed apply path (`5b7033a9`). Written `prefix_`:
/// `chg_01JCNQ9XTYQY3VR1R3M4TTAB5S`.
const CARETAKER_RESOURCES: &[&str] = &[
    "chg", "plan", "evt", "evi", "art", "tenant", "repo", "camp", "patch", "review", "finding",
    "bsl", "snap", "qarun", "qafind", "polrec",
];

/// Is this word 26 Crockford base32 characters carrying a timestamp in the
/// window a caretaker id is minted in, given the caller's clock?
fn is_timestamped_ulid(word: &str, now_ms: u64) -> bool {
    ulid_timestamp_ms(word).is_some_and(|ms| {
        (ULID_EARLIEST_MS..=now_ms.saturating_add(ULID_CLOCK_SKEW_MS)).contains(&ms)
    })
}

/// Is this word the *shape* of a ULID - 26 Crockford base32 characters in
/// either case - whatever its timestamp? The credential layer asks this of the
/// value behind a credential word: `token_<ULID>` is redacted on the prefix,
/// so the suffix need not be plausible.
pub(crate) fn is_ulid_shaped(word: &str) -> bool {
    word.len() == 26 && word.bytes().all(|b| crockford_digit(b).is_some())
}

/// Is this word the *shape* of a KSUID, whatever its timestamp and whatever
/// its resource: 27 base62 characters, or the fork's `[env_]resource_` followed
/// by 29 (`validation.ts` `KSUID_REGEX`, minus the allowlists)? The credential
/// layer asks this of the value behind a lone credential word joined by a bare
/// colon - the one place its prose guard would otherwise let a labelled id
/// through, because the id rules keep an id on its own (`token:<ksuid>` is a
/// labelled credential, and a standard KSUID's shape is reachable by 62 per
/// cent of random 27-character base62 secrets).
pub(crate) fn is_ksuid_shaped(word: &str) -> bool {
    let base62 = |s: &str| s.bytes().all(|b| KSUID_ALPHABET.contains(&b));
    if word.len() == 27 {
        return base62(word);
    }
    // `(?:([a-z\d]+)_)?([a-z\d]+)_([a-zA-Z\d]{29})`: one or two lowercase
    // segments, each non-empty, before the 29.
    let Some((prefix, encoded)) = word.rsplit_once('_') else {
        return false;
    };
    encoded.len() == 29
        && base62(encoded)
        && (1..=2).contains(&prefix.split('_').count())
        && prefix.split('_').all(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

/// Is this word the shape of a caretaker id - a resource caretaker mints, `_`,
/// then 26 Crockford base32 characters - whatever its timestamp? For the same
/// caller as [`is_ksuid_shaped`]: `token:chg_<ULID>` is the labelled form of
/// an id the id rules keep.
pub(crate) fn is_prefixed_ulid_shaped(word: &str) -> bool {
    word.rsplit_once('_').is_some_and(|(prefix, encoded)| {
        CARETAKER_RESOURCES.contains(&prefix) && is_ulid_shaped(encoded)
    })
}

/// The 48-bit millisecond timestamp a ULID-shaped word leads with, or `None`
/// when the word is not ULID-shaped or its first character is above `7`: the
/// 26 characters hold 130 bits and a ULID's top two are zero, so anything else
/// overflows the 128-bit value.
fn ulid_timestamp_ms(word: &str) -> Option<u64> {
    if !is_ulid_shaped(word) {
        return None;
    }
    let mut value = 0u64;
    for &byte in &word.as_bytes()[..10] {
        value = (value << 5) | crockford_digit(byte)?;
    }
    (value < (1 << 48)).then_some(value)
}

/// The value of one Crockford base32 character, in either case.
fn crockford_digit(byte: u8) -> Option<u64> {
    ULID_ALPHABET
        .iter()
        .position(|a| a.eq_ignore_ascii_case(&byte))
        .map(|digit| digit as u64)
}

/// Decode a base62 word into exactly `N` big-endian bytes, or `None` when a
/// character is outside the alphabet or the value needs more than `N` bytes.
fn decode_base62<const N: usize>(word: &str) -> Option<[u8; N]> {
    let mut value = [0u8; N];
    for c in word.bytes() {
        let mut carry = KSUID_ALPHABET.iter().position(|a| *a == c)? as u32;
        for byte in value.iter_mut().rev() {
            let current = u32::from(*byte) * 62 + carry;
            *byte = (current & 0xff) as u8;
            carry = current >> 8;
        }
        if carry != 0 {
            return None;
        }
    }
    Some(value)
}

/// Shannon entropy in bits per byte. Byte-wise rather than char-wise: the input
/// is a credential candidate restricted to ASCII by `token_pattern`, and bytes
/// keep this allocation-free on the hot path.
pub(crate) fn shannon_entropy(value: &str) -> f64 {
    if value.is_empty() {
        return 0.0;
    }
    let mut freq = [0u32; 256];
    for &byte in value.as_bytes() {
        freq[byte as usize] += 1;
    }
    let len = value.len() as f64;
    freq.iter()
        .filter(|&&count| count > 0)
        .map(|&count| {
            let p = f64::from(count) / len;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test's clock, fixed: 2026-06-01T00:00:00Z. The rules take it as a
    /// parameter, so every window assertion below is exact - no live read can
    /// move the edge between two lines.
    const NOW_MS: u64 = 1_780_272_000_000;

    #[test]
    fn entropy_of_a_uniform_string_is_zero() {
        assert_eq!(shannon_entropy("aaaaaaaa"), 0.0);
    }

    #[test]
    fn entropy_of_an_empty_string_is_zero() {
        assert_eq!(shannon_entropy(""), 0.0);
    }

    #[test]
    fn a_random_looking_key_clears_the_threshold() {
        assert!(shannon_entropy("xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA") > ENTROPY_THRESHOLD);
    }

    #[test]
    fn ordinary_prose_and_identifiers_do_not_clear_the_threshold() {
        for value in ["session_manager", "getUserByIdentifier", "documentation"] {
            assert!(
                shannon_entropy(value) <= ENTROPY_THRESHOLD,
                "{value} would be redacted"
            );
        }
    }

    #[test]
    fn digest_shapes_are_not_credentials() {
        for value in [
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            "da069f1e47761ea0d882a9da21e60aa900e4ea2a",
            "9e107d9d372bb6826bd81d3542a419d6",
            "sha512-YnB0bU5vDm9vZ2Z1bmN0aW9uIGlzIG5vdCBhIHNlY3JldCBidXQgaXQgaXMgYmFzZTY0IGFuZCBoYXMgZW5vdWdoIGxlbmd0aCB0byBjbGVhciB0aGUgdGhyZXNob2xk",
            "image sha256:47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            // A bare base64 digest with no label at all (review finding 3).
            "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
            "XUFAKrxLKna5cZ2REBfFkg==",
        ] {
            assert!(
                detect(value, NOW_MS).is_empty(),
                "redacted a digest: {value}"
            );
        }
    }

    #[test]
    fn unpadded_base64_digests_are_not_credentials() {
        // The padding is optional in the wild (`openssl dgst -binary | base64 |
        // tr -d '='`, an ETag, a digest pasted from a log), and the decoded
        // length is what makes it a digest. sha384 needs no padding at all.
        for value in [
            "CzBVep/E6Q4zWH2ix+wRNluApcrvFDleg6jN8hc8YYY",
            "CzBVep/E6Q4zWH2ix+wRNluApcrvFDleg6jN8hc8YYar0PUaP2SJrtP4HUJnjLHW",
            "CzBVep/E6Q4zWH2ix+wRNluApcrvFDleg6jN8hc8YYar0PUaP2SJrtP4HUJnjLHW+yBFao+02f4jSG2St9wBJg",
        ] {
            assert!(
                detect(value, NOW_MS).is_empty(),
                "redacted a digest: {value}"
            );
        }
    }

    #[test]
    fn an_unpadded_forty_char_token_is_still_a_candidate() {
        // 40 chars is a whole number of base64 groups but decodes to 30 bytes,
        // which is no digest width - the shape stays a secret candidate.
        let token = format!("{}{}", "xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA", "Q7wE9rT2");
        assert_eq!(token.len(), 40);
        assert!(
            !detect(&token, NOW_MS).is_empty(),
            "an opaque 40-char token was exempted"
        );
    }

    /// The 29-character part of the first committed LangWatch fixture id
    /// (`project_000000DSl7KYOs2ASeEz4Z9ws6YaG`): plausible timestamp, fixed.
    const LANGWATCH_SUFFIX: &str = "000000DSl7KYOs2ASeEz4Z9ws6YaG";

    /// Environments of the fork's shape: the names its README, examples and
    /// tests use, the one the staging log ran on, and shapes no list would
    /// have carried - bounded at both ends.
    const ENVIRONMENTS: &[&str] = &[
        "dev",
        "staging",
        "test",
        "preview",
        "local",
        "sandbox",
        "e2e",
        "preview2",
        "euwest1",
        "abcdefghijklmnop",
    ];

    #[test]
    fn every_resource_the_fork_mints_is_an_id() {
        // 66 of the 68 names of `resources.ts` (the other two are capability
        // tokens, `credential.rs` `capability_tokens`), plus `authzcmd` from its
        // call site.
        assert_eq!(LANGWATCH_RESOURCES.len(), 67);
        assert!(!LANGWATCH_RESOURCES.contains(&"ait"));
        assert!(!LANGWATCH_RESOURCES.contains(&"invite"));
        for resource in LANGWATCH_RESOURCES {
            let id = format!("{resource}_{LANGWATCH_SUFFIX}");
            assert!(is_ksuid(&id), "not recognised as an id: {id}");
            for environment in ENVIRONMENTS {
                let id = format!("{environment}_{resource}_{LANGWATCH_SUFFIX}");
                assert!(is_ksuid(&id), "not recognised as an id: {id}");
            }
        }
        println!(
            "LANGWATCH_IDS_RECOGNISED={} bare + {} prefixed",
            LANGWATCH_RESOURCES.len(),
            LANGWATCH_RESOURCES.len() * ENVIRONMENTS.len()
        );
    }

    #[test]
    fn the_environment_is_a_shape_not_a_list() {
        // The fork's `checkPrefix` accepts `[a-z\d]+`; a deployment name starts
        // with a letter and is bounded, so these are environments and these are
        // not. An explicit `prod_` is shape-valid too: the fork's parser refuses
        // it, and keeping it costs nothing - it is still a resource id.
        for environment in ["a", "prod", "z9", "a1b2c3", "abcdefghijklmnop"] {
            assert!(is_environment_shape(environment), "{environment}");
            assert!(is_ksuid(&format!(
                "{environment}_project_{LANGWATCH_SUFFIX}"
            )));
        }
        for not in [
            "",
            "1abc",
            "Local",
            "LOCAL",
            "local-west",
            "local.west",
            "local_",
            "staging_",
            "abcdefghijklmnopq",
        ] {
            assert!(!is_environment_shape(not), "{not:?} read as an environment");
        }
        // Two environments in a row is not the fork's form: the last segment
        // before the resource must be the whole environment.
        assert!(!is_ksuid(&format!(
            "dev_staging_project_{LANGWATCH_SUFFIX}"
        )));
    }

    #[test]
    fn a_credential_word_is_not_a_resource_prefix() {
        // The adversary: a KSUID-shaped suffix behind a word that reads like a
        // credential. The resource allowlist, not the character class, is the
        // answer - and it is the resource segment that must be minted, whatever
        // sits before it.
        for prefix in [
            "token",
            "apikey",
            "secret",
            "bearer",
            "key",
            "staging_token",
            "local_apikey",
            "e2e_secret",
            "invoice",
            "local_invoice",
            // The two token-by-role resources: `ait` is the connected agent's
            // session token, `invite` the invite code (review R2-3). Not ids,
            // whatever sits before them - the credential layer names them.
            "ait",
            "local_ait",
            "e2e_ait",
            "invite",
            "local_invite",
            "prod_invite",
        ] {
            let id = format!("{prefix}_{LANGWATCH_SUFFIX}");
            assert!(!is_ksuid(&id), "exempted a non-resource prefix: {id}");
        }
        // The resources the fork mints outside `resources.ts` are ids too, with
        // the call site that mints them named above the list.
        assert!(is_ksuid(&format!("authzcmd_{LANGWATCH_SUFFIX}")));
        assert!(is_ksuid(&format!("local_authzcmd_{LANGWATCH_SUFFIX}")));
        // A credential word before a *minted* resource reads as an environment
        // of the fork's shape - the shape cannot tell `token` from `local` - so
        // the id rule accepts the word and the credential layer keeps
        // precedence over it. That precedence is measured through the seam in
        // `tests/compound_ids.rs`; here it is only stated, so the rule's own
        // behaviour is not mistaken for a leak.
        assert!(is_ksuid(&format!("token_project_{LANGWATCH_SUFFIX}")));
        assert!(!is_ksuid(&format!("local_token_{LANGWATCH_SUFFIX}")));
    }

    #[test]
    fn a_compound_identifier_is_cut_at_every_separator() {
        let word = "a:b.c,d;e|f/g\"h{i}'j[k]l";
        let offsets: Vec<usize> = word
            .char_indices()
            .filter(|(_, c)| c.is_ascii_alphabetic())
            .map(|(i, _)| i)
            .collect();
        let segments: Vec<&str> = offsets.iter().map(|&i| compound_segment(word, i)).collect();
        assert_eq!(
            segments,
            ["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"]
        );
        // A segment is the run between separators, whole: the offset may sit
        // anywhere inside it.
        assert_eq!(
            compound_segment("local_organization_abc:def", 0),
            "local_organization_abc"
        );
        assert_eq!(
            compound_segment("local_organization_abc:def", 18),
            "local_organization_abc"
        );
        assert_eq!(compound_segment("/orgs/abc/billing", 6), "abc");
        assert_eq!(compound_segment("bare", 0), "bare");
        // Nothing in the token alphabet is a separator, so every token the
        // entropy layer examines is exactly one segment - which is why the id
        // rules can be handed the token's segment without loss.
        for c in COMPOUND_SEPARATORS {
            assert!(
                !token_pattern().is_match(&c.to_string()),
                "{c:?} would be part of a token"
            );
        }
    }

    #[test]
    fn an_id_inside_a_compound_identifier_is_recognised_per_segment() {
        // The staging shapes: an aggregate id, an idempotency key, a path and a
        // JSON fragment. The id rules read the token's own segment, so each id
        // is recognised and its low-entropy neighbours are not tokens at all.
        let org = format!("local_organization_{LANGWATCH_SUFFIX}");
        let event = format!("local_event_{LANGWATCH_SUFFIX}");
        let ulid = ulid(INSIDE_MS, SOME_RANDOM);
        for word in [
            format!("{org}:fixture"),
            format!("{org}:billing-source"),
            format!("custom_role_changed:{event}:{org}:holder-id"),
            format!("/orgs/{org}/billing"),
            format!("{org}.json"),
            format!("{org},{event};{org}|x"),
            format!("\"{org}\""),
            format!("{{\"id\":\"{org}\"}}"),
            format!("a/{ulid}/b"),
            format!("x:chg_{ulid}:y"),
        ] {
            assert!(
                detect(&word, NOW_MS).is_empty(),
                "a compound was redacted: {word}"
            );
        }
        // A high-entropy token beside an id is a key: the segment is what
        // decides, not the neighbour.
        let key = "xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA";
        for word in [
            format!("{key}:{org}"),
            format!("{org}:{key}"),
            format!("/orgs/{org}/{key}"),
            format!("{key}/{org}"),
        ] {
            let regions = detect(&word, NOW_MS);
            assert_eq!(regions.len(), 1, "{word}: {regions:?}");
            assert_eq!(&word[regions[0].start..regions[0].end], key, "{word}");
        }
    }

    #[test]
    fn a_json_escape_letter_is_not_consumed() {
        // The token regex would otherwise start at the `n` of `\n`.
        let input = r"controller.go\nxJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA";
        let regions = detect(input, NOW_MS);
        assert_eq!(regions.len(), 1);
        assert_eq!(
            &input[regions[0].start..regions[0].end],
            "xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA"
        );
    }

    /// Encode a 128-bit value the way `ulid` 1.2.1 `base32::encode_to_array`
    /// does: 26 Crockford base32 characters, most significant first.
    fn encode_ulid(mut value: u128) -> String {
        let mut out = [b'0'; 26];
        for slot in out.iter_mut().rev() {
            *slot = ULID_ALPHABET[(value & 0x1f) as usize];
            value >>= 5;
        }
        String::from_utf8(out.to_vec()).expect("base32 is ASCII")
    }

    /// `Ulid::from_parts(ms, random)`: the 48-bit timestamp above the 80 random
    /// bits, printed in the crate's upper case.
    fn ulid(ms: u64, random: u128) -> String {
        encode_ulid((u128::from(ms) << 80) | (random & ((1u128 << 80) - 1)))
    }

    /// A timestamp every test can agree is inside the window: 2026-01-01T00:00:00Z,
    /// five months before the fixed clock.
    const INSIDE_MS: u64 = 1_767_225_600_000;
    const SOME_RANDOM: u128 = 0x0123_4567_89ab_cdef_0123;

    #[test]
    fn a_bare_ulid_is_an_id_in_either_case() {
        let id = ulid(INSIDE_MS, SOME_RANDOM);
        assert_eq!(id.len(), 26);
        assert!(is_ulid(&id, NOW_MS), "not recognised as an id: {id}");
        assert!(is_ulid(&id.to_ascii_lowercase(), NOW_MS), "{id}");
        // The decoder is case-insensitive per character, like the crate's LOOKUP.
        let mixed: String = id
            .chars()
            .enumerate()
            .map(|(i, c)| {
                if i % 2 == 0 {
                    c.to_ascii_lowercase()
                } else {
                    c
                }
            })
            .collect();
        assert!(is_ulid(&mixed, NOW_MS), "{mixed}");
    }

    #[test]
    fn every_prefix_caretaker_mints_is_an_id() {
        assert_eq!(CARETAKER_RESOURCES.len(), 16);
        for resource in CARETAKER_RESOURCES {
            let id = format!("{resource}_{}", ulid(INSIDE_MS, SOME_RANDOM));
            assert!(is_ulid(&id, NOW_MS), "not recognised as an id: {id}");
        }
    }

    #[test]
    fn a_credential_word_is_not_a_resource_prefix_for_a_ulid() {
        // The adversary, the same as for the KSUID: a ULID-shaped suffix behind a
        // word that reads like a credential. The allowlist is the answer.
        let suffix = ulid(INSIDE_MS, SOME_RANDOM);
        for prefix in [
            "token",
            "apikey",
            "secret",
            "bearer",
            "key",
            "token_chg",
            "staging_chg",
            "invoice",
            "Chg",
        ] {
            let id = format!("{prefix}_{suffix}");
            assert!(
                !is_ulid(&id, NOW_MS),
                "exempted a non-resource prefix: {id}"
            );
        }
    }

    #[test]
    fn a_ulid_outside_the_timestamp_window_is_not_an_id() {
        // Before 2020: the last millisecond of 2019 is a word, the first of 2020
        // is the earliest id. Exact, because the clock is a parameter.
        let early = ulid(ULID_EARLIEST_MS - 1, SOME_RANDOM);
        assert!(!is_ulid(&early, NOW_MS), "{early}");
        assert!(!is_ulid(&format!("chg_{early}"), NOW_MS), "{early}");
        assert!(is_ulid(&ulid(ULID_EARLIEST_MS, SOME_RANDOM), NOW_MS));
        // After now + 1 day. The bound is inclusive at exactly one day ahead.
        let edge = ulid(NOW_MS + ULID_CLOCK_SKEW_MS, SOME_RANDOM);
        assert!(is_ulid(&edge, NOW_MS), "edge of the window refused");
        assert!(
            is_ulid(&format!("polrec_{edge}"), NOW_MS),
            "edge of the window refused behind a prefix"
        );
        // One millisecond past the edge is not an id.
        let late = ulid(NOW_MS + ULID_CLOCK_SKEW_MS + 1, SOME_RANDOM);
        assert!(!is_ulid(&late, NOW_MS), "{late}");
        assert!(!is_ulid(&format!("chg_{late}"), NOW_MS), "{late}");
        // The same word is an id again once the clock has caught up with it.
        assert!(is_ulid(&late, NOW_MS + 1));
    }

    #[test]
    fn a_word_that_is_not_a_ulid_shape_is_not_an_id() {
        // I, L, O and U are not Crockford digits; 25 and 27 characters are not
        // a ULID; a first character above 7 overflows the 128-bit value.
        let id = ulid(INSIDE_MS, SOME_RANDOM);
        assert!(!is_ulid(&id[..25], NOW_MS));
        assert!(!is_ulid(&format!("{id}0"), NOW_MS));
        for letter in ["I", "L", "O", "U"] {
            let word = format!("{}{letter}", &id[..25]);
            assert!(!is_ulid_shaped(&word), "{word}");
            assert!(!is_ulid(&format!("chg_{word}"), NOW_MS), "{word}");
        }
        let overflowing = format!("8{}", &id[1..]);
        assert!(is_ulid_shaped(&overflowing), "still a ULID's shape");
        assert!(!is_ulid(&overflowing, NOW_MS), "{overflowing}");
    }

    #[test]
    fn the_shape_rule_reads_either_case_and_the_timestamp_once() {
        let id = ulid(INSIDE_MS, SOME_RANDOM);
        assert!(is_ulid_shaped(&id));
        assert!(is_ulid_shaped(&id.to_ascii_lowercase()));
        assert_eq!(
            ulid_timestamp_ms(&id.to_ascii_lowercase()),
            ulid_timestamp_ms(&id)
        );
        assert_eq!(ulid_timestamp_ms(&id), Some(INSIDE_MS));
        assert!(!is_ulid_shaped("0".repeat(27).as_str()));
        assert!(!is_ulid_shaped(""));
    }

    #[test]
    fn the_ksuid_and_caretaker_shapes_are_clock_free() {
        // The shape the credential layer honours behind a lone credential word
        // and a bare colon: whatever the timestamp and, for the fork's form,
        // whatever the resource - the label is the evidence, the shape only
        // says the value is an id the id rules would keep.
        let encoded = LANGWATCH_SUFFIX;
        for word in [
            "0zZ9xQ7wE2rT4yU6iO8pA1sD3fG".to_string(),
            format!("project_{encoded}"),
            format!("local_project_{encoded}"),
            format!("e2e_{encoded}"),
            format!("token_project_{encoded}"),
            format!("0abc_{encoded}"),
        ] {
            assert!(is_ksuid_shaped(&word), "{word}");
        }
        for word in [
            encoded.to_string(),
            format!("a_b_c_{encoded}"),
            format!("Project_{encoded}"),
            format!("local-west_{encoded}"),
            format!("local__{encoded}"),
            format!("project_{encoded}x"),
            format!("project_{}", &encoded[..28]),
            "0zZ9xQ7wE2rT4yU6iO8pA1sD3f".to_string(),
            "0zZ9xQ7wE2rT4yU6iO8pA1sD3fGx".to_string(),
            "0zZ9xQ7wE2rT4yU6iO8pA1sD3f-".to_string(),
            String::new(),
        ] {
            assert!(!is_ksuid_shaped(&word), "{word}");
        }
        // A shape with no plausible timestamp is still a shape: the id rules
        // decline it, the credential layer honours it behind a label.
        assert!(!is_ksuid("0zZ9xQ7wE2rT4yU6iO8pA1sD3fG"));
        let id = ulid(INSIDE_MS, SOME_RANDOM);
        assert!(is_prefixed_ulid_shaped(&format!("chg_{id}")));
        assert!(is_prefixed_ulid_shaped(&format!(
            "polrec_{}",
            id.to_ascii_lowercase()
        )));
        assert!(!is_prefixed_ulid_shaped(&format!("invoice_{id}")));
        assert!(!is_prefixed_ulid_shaped(&id));
        assert!(!is_prefixed_ulid_shaped(&format!("chg_{}", &id[..25])));
    }

    #[test]
    fn a_bare_and_a_prefixed_ulid_are_not_entropy_flagged() {
        let bare = ulid(INSIDE_MS, SOME_RANDOM);
        for word in [
            bare.clone(),
            format!("chg_{bare}"),
            format!("the change chg_{bare} is unreviewed"),
            format!("polrec_{bare}"),
        ] {
            assert!(detect(&word, NOW_MS).is_empty(), "redacted an id: {word}");
        }
    }

    /// A bare ULID minted at or after `ms` whose word clears the entropy
    /// threshold - the only kind of ULID this layer ever flags - with the time it
    /// was minted. The 16 random characters are 16 symbols the timestamp does not
    /// use, so the word is the loudest that stamp can produce; the stamp moves
    /// until that is enough.
    fn loudest_bare(ms: u64) -> (u64, String) {
        (0..10_000u64)
            .find_map(|k| {
                let stamp = ulid(ms + k, 0);
                let used = &stamp.as_bytes()[..10];
                let mut random = 0u128;
                let mut chosen = 0;
                for (digit, symbol) in ULID_ALPHABET.iter().enumerate() {
                    if used.contains(symbol) {
                        continue;
                    }
                    random = (random << 5) | digit as u128;
                    chosen += 1;
                    if chosen == 16 {
                        break;
                    }
                }
                assert_eq!(chosen, 16, "a 32-symbol alphabet always has 16 spare");
                let id = ulid(ms + k, random);
                (shannon_entropy(&id) > ENTROPY_THRESHOLD).then_some((ms + k, id))
            })
            .unwrap_or_else(|| panic!("no ULID at or after {ms} clears the threshold"))
    }

    #[test]
    fn a_high_entropy_ulid_is_a_word_against_a_clock_it_is_ahead_of() {
        // The same word, three clocks: the id rule is the window, and the window
        // is the caller's. With the clock a parameter every edge is exact.
        let (minted, id) = loudest_bare(INSIDE_MS);
        assert!(
            detect(&id, minted).is_empty(),
            "replaced an id on its own clock: {id}"
        );
        assert!(
            detect(&id, minted - ULID_CLOCK_SKEW_MS).is_empty(),
            "replaced an id exactly one day old by the window's measure: {id}"
        );
        assert!(
            !detect(&id, minted - ULID_CLOCK_SKEW_MS - 1).is_empty(),
            "kept a word one millisecond past the edge: {id}"
        );
    }
}
