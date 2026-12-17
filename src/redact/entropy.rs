//! Layer 1 — Shannon entropy over long alphanumeric-ish tokens.
//!
//! This is the only layer that catches a key format nobody has written a rule
//! for yet, which is why it runs first and unconditionally. It is also the
//! bluntest, so its threshold is the single most consequential number in the
//! crate: too low and every git SHA and base64 asset in a transcript is
//! destroyed, too high and real keys walk through.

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

pub(crate) fn detect(input: &str) -> Vec<Region> {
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

        if is_digest(input, start, end, &input[start..end]) {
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
fn is_digest(input: &str, start: usize, end: usize, token: &str) -> bool {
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
    if is_ksuid(raw_word) {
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
///   characters encoding 21 bytes, its 48-bit timestamp in bytes 2..8 and its
///   prefix from the fork's own resource and environment lists
///   (`packages/ksuid` `validation.ts` `DECODED_LEN = 21`, `ENCODED_LEN = 29`,
///   `KSUID_REGEX`).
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
/// redacted.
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

/// The resource prefixes the LangWatch fork mints, verbatim from
/// `packages/ksuid/src/resources.ts` (`KSUID_RESOURCES`).
const LANGWATCH_RESOURCES: &[&str] = &[
    "agent",
    "ait",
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
    "invite",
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
];

/// The environment prefixes the fork writes. `prod` is never written: it is the
/// default and `splitPrefixId` refuses an explicit `prod_` ("Production
/// environment is implied"). The fork has no enum - `node.environment` is any
/// `checkPrefix`-valid string - so this is the set its README, examples and
/// tests name plus the deployment names in use; an unlisted name costs one
/// redacted id, never a leaked token.
const LANGWATCH_ENVIRONMENTS: &[&str] = &["dev", "staging", "test", "preview", "local", "sandbox"];

/// The fork's id: `[env_]resource_` plus 29 base62 chars, the prefix from the
/// fork's own allowlists rather than any credential-looking word.
///
/// The prefix is what a leaked token would hide behind (`token_<a KSUID-shaped
/// suffix>`), so it is named exactly: a resource the fork mints, optionally
/// behind an environment it writes. Anything else is not an id.
fn is_langwatch_ksuid(word: &str) -> bool {
    let Some((prefix, encoded)) = word.rsplit_once('_') else {
        return false;
    };
    if encoded.len() != 29 {
        return false;
    }
    let resource = match prefix.rsplit_once('_') {
        Some((environment, resource)) => {
            if !LANGWATCH_ENVIRONMENTS.contains(&environment) {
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
            assert!(detect(value).is_empty(), "redacted a digest: {value}");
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
            assert!(detect(value).is_empty(), "redacted a digest: {value}");
        }
    }

    #[test]
    fn an_unpadded_forty_char_token_is_still_a_candidate() {
        // 40 chars is a whole number of base64 groups but decodes to 30 bytes,
        // which is no digest width - the shape stays a secret candidate.
        let token = format!("{}{}", "xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA", "Q7wE9rT2");
        assert_eq!(token.len(), 40);
        assert!(
            !detect(&token).is_empty(),
            "an opaque 40-char token was exempted"
        );
    }

    /// The 29-character part of the first committed LangWatch fixture id
    /// (`project_000000DSl7KYOs2ASeEz4Z9ws6YaG`): plausible timestamp, fixed.
    const LANGWATCH_SUFFIX: &str = "000000DSl7KYOs2ASeEz4Z9ws6YaG";

    #[test]
    fn every_resource_the_fork_mints_is_an_id() {
        for resource in LANGWATCH_RESOURCES {
            let id = format!("{resource}_{LANGWATCH_SUFFIX}");
            assert!(is_ksuid(&id), "not recognised as an id: {id}");
        }
        for environment in LANGWATCH_ENVIRONMENTS {
            let id = format!("{environment}_project_{LANGWATCH_SUFFIX}");
            assert!(is_ksuid(&id), "not recognised as an id: {id}");
        }
    }

    #[test]
    fn a_credential_word_is_not_a_resource_prefix() {
        // The adversary: a KSUID-shaped suffix behind a word that reads like a
        // credential. The allowlist, not the character class, is the answer.
        for prefix in [
            "token",
            "apikey",
            "secret",
            "bearer",
            "key",
            "token_project",
            "staging_token",
            "invoice",
        ] {
            let id = format!("{prefix}_{LANGWATCH_SUFFIX}");
            assert!(!is_ksuid(&id), "exempted a non-resource prefix: {id}");
        }
    }

    #[test]
    fn a_json_escape_letter_is_not_consumed() {
        // The token regex would otherwise start at the `n` of `\n`.
        let input = r"controller.go\nxJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA";
        let regions = detect(input);
        assert_eq!(regions.len(), 1);
        assert_eq!(
            &input[regions[0].start..regions[0].end],
            "xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA"
        );
    }
}
