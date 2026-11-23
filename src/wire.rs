//! The gateway's wire: one boundary, and wirefold's codec on it.
//!
//! Every byte the gateway reads from a client and every byte it writes back goes through this
//! module, and the codec that reads and writes them is wirefold's - the crate that owns the
//! wire in this house - rather than a JSON library picked per call site.
//!
//! The request and response TYPES stay serde-derived (they are OpenAPI-schema-derived, and the
//! OpenAPI document is generated from them), but the codec is wirefold's: a payload is parsed
//! from the JSON surface into a Term and back out of it, and a value is rendered onto the same
//! surface.
//!
//! # The equivalence anchor for this boundary
//!
//! It is SEMANTIC, not byte-for-byte. wirefold's JSON surface and a JSON library agree on the
//! VALUE and not necessarily on the bytes: field order, number formatting and escaping differ.
//! So the anchor is: for the same payload, the two codecs produce documents that parse to the
//! SAME Term. `wire::tests` measures that agreement, and the gateway's own route tests compare
//! the stacks on the bytes where the bytes are the contract (the operator surface) and on the
//! value where the value is (the refusals).
//!
//! This is the one place in the gateway that reads or writes the wire, so a second codec cannot
//! creep in beside it.

use serde::Serialize;
use serde::de::DeserializeOwned;
use wirefold::codec::syntax::Surface;
use wirefold::serde_bridge;

/// A wire failure: the bytes are not the surface, or the value cannot be written.
#[derive(Debug)]
pub enum WireError {
    /// The bytes could not be read as the surface.
    Parse(String),
    /// The value could not be written onto the surface.
    Render(String),
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::Parse(reason) => write!(f, "wire parse failed: {reason}"),
            WireError::Render(reason) => write!(f, "wire render failed: {reason}"),
        }
    }
}

impl std::error::Error for WireError {}

/// Read a payload from the wire.
pub fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, WireError> {
    let text = std::str::from_utf8(bytes).map_err(|error| WireError::Parse(error.to_string()))?;
    serde_bridge::from_surface(Surface::Json, text)
        .map_err(|error| WireError::Parse(error.to_string()))
}

/// Write a payload onto the wire.
pub fn render<T: Serialize>(value: &T) -> Result<Vec<u8>, WireError> {
    serde_bridge::to_surface(value, Surface::Json)
        .map(String::into_bytes)
        .map_err(|error| WireError::Render(error.to_string()))
}

/// Read a payload as the surface's Term, without a target type.
///
/// This is the anchor's own tool: two codecs' outputs can be compared as Terms when their bytes
/// differ.
pub fn parse_term(bytes: &[u8]) -> Result<wirefold::codec::syntax::SyntaxTerm, WireError> {
    let text = std::str::from_utf8(bytes).map_err(|error| WireError::Parse(error.to_string()))?;
    wirefold::codec::syntax::parse_surface(Surface::Json, text)
        .map_err(|error| WireError::Parse(format!("{error:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The anchor: wirefold's codec and a JSON library agree on the VALUE.
    ///
    /// The payloads are the shapes the gateway actually carries: a chat request, an embeddings
    /// request, a model list, an error. The comparison is Term equality, because the bytes are
    /// allowed to differ (field order, escaping) and the value is not.
    #[test]
    fn the_wirefold_codec_and_the_json_library_agree_on_the_value() {
        let payloads = [
            r#"{"model":"gpt-4","messages":[{"role":"user","content":"hi"}],"stream":false}"#,
            r#"{"model":"text-embedding-3-small","input":"hello"}"#,
            r#"{"object":"list","data":[{"id":"m1","object":"model","owned_by":"openai"}]}"#,
            r#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#,
        ];
        for payload in payloads {
            let wirefold_term = parse_term(payload.as_bytes()).expect("wirefold reads the payload");
            let library_value: serde_json::Value =
                serde_json::from_str(payload).expect("the json library reads it");
            let library_term = serde_bridge::to_term(&library_value).expect("the value is a term");
            assert_eq!(
                format!("{wirefold_term:?}"),
                format!("{library_term:?}"),
                "the two codecs disagree about {payload}"
            );
        }
    }

    /// A value rendered by wirefold reads back as the same value.
    #[test]
    fn a_value_written_by_wirefold_reads_back_as_itself() {
        let value = serde_json::json!({
            "id": "chatcmpl-1",
            "object": "chat.completion",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "hello"}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
        });
        let bytes = render(&value).expect("wirefold writes the value");
        let back: serde_json::Value = parse(&bytes).expect("wirefold reads it back");
        assert_eq!(back, value);
    }

    /// A body that is not JSON is refused, not guessed at.
    #[test]
    fn a_body_that_is_not_json_is_refused() {
        assert!(parse::<serde_json::Value>(b"{not json").is_err());
        assert!(parse::<serde_json::Value>(b"").is_err());
    }
}
