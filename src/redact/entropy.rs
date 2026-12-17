//! Layer 1 — Shannon entropy over long alphanumeric-ish tokens.
//!
//! This is the only layer that catches a key format nobody has written a rule
//! for yet, which is why it runs first and unconditionally. It is also the
//! bluntest, so its threshold is the single most consequential number in the
//! crate: too low and every git SHA and base64 asset in a transcript is
//! destroyed, too high and real keys walk through.

use std::sync::OnceLock;

use regex::Regex;

use super::Category;
use super::region::Region;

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
    let word = input[word_start..word_end].to_ascii_lowercase();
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

/// Is this word a bare base64 digest - `47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=`?
///
/// The shape is narrow on purpose: standard base64, a whole multiple of four,
/// padding only at the end, and the decoded length exactly one a hash produces
/// (MD5 16, SHA-1 20, SHA-224 28, SHA-256 32, SHA-384 48, SHA-512 64). A random
/// 40-character token with no padding decodes to 30 bytes and stays flagged, so
/// the entropy layer still catches an unknown key format - this only stops it
/// eating the identifiers a transcript exists to record.
fn is_base64_digest(word: &str) -> bool {
    let len = word.len();
    if len < 24 || !len.is_multiple_of(4) {
        return false;
    }
    let pad = word.bytes().rev().take_while(|b| *b == b'=').count();
    if pad > 2 {
        return false;
    }
    let body = &word[..len - pad];
    if !body
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
    {
        return false;
    }
    matches!(len / 4 * 3 - pad, 16 | 20 | 28 | 32 | 48 | 64)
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
