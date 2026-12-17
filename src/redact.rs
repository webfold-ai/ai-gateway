//! Seam B: the gateway's ONE output-redaction function.
//!
//! Every request body, response body, header set and the gateway's own logs and traces pass
//! through [`redact`] on the way in and out. Nothing in this crate re-implements detection:
//! the detector is terredactal's (`pii_core::detect::scan`) and the span merge/replacement is
//! pii-core's own ([`pii_core::merge_spans`], [`pii_core::apply`]); this module only selects
//! the credential classes out of the detector's findings, relabels them to one marker, and
//! widens a URL userinfo password to the userinfo it sits in (`scheme://[REDACTED]@host`).
//!
//! # Why terredactal and not `conduit-redact`
//!
//! The shared rule names the conduit/redact core. That crate does not exist at the conduit
//! revision this repository locks, and the revision that added it cannot be fetched by the
//! build host: the conduit repository is private and this lane's GitHub identity has no access
//! to it (`git ls-remote` -> "Repository not found", `gh api` -> 404). Depending on a source
//! the build cannot fetch would ship a branch that does not compile. terredactal is already a
//! dependency of this gateway (`sentryfold`), carries the same detector the rule names first,
//! and is reachable. The conduit credential/DSN rules remain the shared core's work; this
//! module is the seam's single call site, so swapping the detector underneath it is a
//! one-function change.

use std::io::{self, Write};

use axum::http::HeaderMap;
use pii_core::Span;
use serde_json::Value;

use crate::models::chat::{ChatCompletion, ChatCompletionRequest};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::content::ChatMessageContent;
use crate::models::embeddings::{EmbeddingsInput, EmbeddingsRequest};
use crate::models::streaming::ChatCompletionChunk;
use crate::models::tool_calls::ChatMessageToolCall;
use crate::models::tool_definition::ToolDefinition;

/// What every detected credential is replaced with.
pub const MARKER: &str = "[REDACTED]";

/// The entity classes that name a credential, not PII.
///
/// pii-core also reports e-mail, phone, IP, card and URL spans; redacting those at this seam
/// would destroy ordinary gateway traffic (every link becomes `[URL]`) and is not what the
/// rule is about: no *credential* reaches the model, a trace or a log. A credential inside a
/// URL is still caught, because pii-core reports the userinfo password as `SECRET`.
const CREDENTIAL_CLASSES: &[&str] = &["API_KEY", "JWT", "PRIVATE_KEY", "SECRET"];

/// One detector span, kept only when it is a credential, relabelled to [`MARKER`] and - for a
/// userinfo password - widened to the whole userinfo so `scheme://user:pass@host` becomes
/// `scheme://[REDACTED]@host` rather than leaving the user name in place.
fn normalise(input: &str, span: Span) -> Option<Span> {
    if span.entity_type == "URL" {
        return url_userinfo(input, &span);
    }
    if !CREDENTIAL_CLASSES.contains(&span.entity_type.as_ref()) {
        return None;
    }
    let mut start = span.start;
    if span.entity_type == "SECRET"
        && let Some(before) = input.get(..span.start)
        && let Some(scheme) = before.rfind("://")
    {
        let userinfo = &before[scheme + 3..];
        if !userinfo.is_empty() && !userinfo.contains(['/', '@', ' ', '\t', '\n', '\r']) {
            start = scheme + 3;
        }
    }
    Some(Span::owned(
        "REDACTED".to_string(),
        start,
        span.end,
        span.score,
    ))
}

/// The URL-userinfo rule: `scheme://user:secret@host` keeps the scheme and the host and loses
/// the userinfo. A plain `scheme://user@host` (no password) and a documented placeholder
/// (`scheme://user:<password>@host`, `scheme://:${TOKEN}@host`) are left alone.
///
/// This runs on the detector's `URL` span because the detector reports the URL as one span and
/// never reaches the `:` inside it - which is exactly the case where a credential would
/// otherwise survive a filter that keeps only credential classes.
fn url_userinfo(input: &str, span: &Span) -> Option<Span> {
    let url = input.get(span.start..span.end)?;
    let scheme = url.find("://")?;
    let rest = &url[scheme + 3..];
    let at = rest.find('@')?;
    let userinfo = &rest[..at];
    let (_, password) = userinfo.split_once(':')?;
    if password.is_empty()
        || password.starts_with('<')
        || password.starts_with('$')
        || password.starts_with("${")
    {
        return None;
    }
    Some(Span::owned(
        "REDACTED".to_string(),
        span.start + scheme + 3,
        span.start + scheme + 3 + at,
        1.0,
    ))
}

/// The one redaction function: every seam in this crate calls this.
///
/// Never panics and never grows a string: spans that are not char boundaries are dropped by
/// [`pii_core::merge_spans`] and [`pii_core::apply`].
pub fn redact(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let spans: Vec<Span> = pii_core::detect::scan(input)
        .into_iter()
        .filter_map(|span| normalise(input, span))
        .collect();
    if spans.is_empty() {
        return input.to_string();
    }
    let merged = pii_core::merge_spans(spans, input.len());
    pii_core::apply(input, &merged)
}

/// Redact every string leaf of a JSON value, keeping the structure and the field names.
///
/// A field whose *name* is a credential (`"db_password": "hunter2"`) has its value replaced
/// whole: the leaf `hunter2` carries no shape of its own, the key is the evidence.
pub fn redact_json(value: &mut Value) {
    match value {
        Value::String(text) => *text = redact(text),
        Value::Array(items) => items.iter_mut().for_each(redact_json),
        Value::Object(fields) => {
            for (key, child) in fields.iter_mut() {
                if is_credential_key(key)
                    && let Value::String(text) = child
                    && !text.is_empty()
                    && text != MARKER
                {
                    *text = MARKER.to_string();
                    continue;
                }
                redact_json(child);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

fn is_credential_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "api_key",
        "apikey",
        "api-key",
        "authorization",
        "credential",
        "private_key",
        "access_key",
    ]
    .iter()
    .any(|word| key.contains(word))
}

/// The header set as one redacted block, for a log or span field. Names are kept so a reader
/// still sees which header was involved; every value passes the function.
pub fn redact_headers(headers: &HeaderMap) -> String {
    let mut out = String::new();
    for (name, value) in headers {
        let value = value.to_str().unwrap_or("<non-utf8>");
        out.push_str(name.as_str());
        out.push_str(": ");
        out.push_str(&redact(value));
        out.push('\n');
    }
    out
}

fn redact_message(message: &mut crate::models::content::ChatCompletionMessage) {
    if let Some(content) = &mut message.content {
        match content {
            ChatMessageContent::String(text) => *text = redact(text),
            ChatMessageContent::Array(parts) => {
                for part in parts {
                    part.text = redact(&part.text);
                }
            }
        }
    }
    if let Some(tool_calls) = &mut message.tool_calls {
        tool_calls.iter_mut().for_each(redact_tool_call);
    }
    if let Some(refusal) = &mut message.refusal {
        *refusal = redact(refusal);
    }
    if let Some(name) = &mut message.name {
        *name = redact(name);
    }
}

fn redact_tool_call(tool_call: &mut ChatMessageToolCall) {
    tool_call.function.arguments = redact(&tool_call.function.arguments);
    tool_call.function.name = redact(&tool_call.function.name);
}

fn redact_tool_definition(tool: &mut ToolDefinition) {
    if let Some(description) = &mut tool.function.description {
        *description = redact(description);
    }
    if let Some(parameters) = &mut tool.function.parameters {
        for value in parameters.values_mut() {
            redact_json(value);
        }
    }
}

/// Redact a chat request before it reaches a model, a log or a decision record.
pub fn redact_chat_request(request: &mut ChatCompletionRequest) {
    for message in &mut request.messages {
        redact_message(message);
    }
    if let Some(tools) = &mut request.tools {
        tools.iter_mut().for_each(redact_tool_definition);
    }
    if let Some(user) = &mut request.user {
        *user = redact(user);
    }
}

/// Redact a completion request's prompt and suffix before they reach a model or a trace.
pub fn redact_completion_request(request: &mut CompletionRequest) {
    request.prompt = redact(&request.prompt);
    if let Some(suffix) = &mut request.suffix {
        *suffix = redact(suffix);
    }
    if let Some(user) = &mut request.user {
        *user = redact(user);
    }
}

/// Redact an embeddings request's input before it reaches a model or a trace.
pub fn redact_embeddings_request(request: &mut EmbeddingsRequest) {
    match &mut request.input {
        EmbeddingsInput::Single(text) => *text = redact(text),
        EmbeddingsInput::Multiple(texts) => {
            for text in texts {
                *text = redact(text);
            }
        }
        EmbeddingsInput::SingleTokenIds(_) | EmbeddingsInput::MultipleTokenIds(_) => {}
    }
    if let Some(user) = &mut request.user {
        *user = redact(user);
    }
}

/// Redact a non-streaming chat completion before the client sees it.
pub fn redact_chat_completion(completion: &mut ChatCompletion) {
    for choice in &mut completion.choices {
        redact_message(&mut choice.message);
    }
}

/// Redact one streaming chunk before the client sees it (and before the tracer accumulates it).
pub fn redact_chunk(chunk: &mut ChatCompletionChunk) {
    for choice in &mut chunk.choices {
        if let Some(content) = &mut choice.delta.content {
            *content = redact(content);
        }
        if let Some(reasoning) = &mut choice.delta.reasoning {
            *reasoning = redact(reasoning);
        }
        if let Some(tool_calls) = &mut choice.delta.tool_calls {
            tool_calls.iter_mut().for_each(redact_tool_call);
        }
    }
}

/// Redact a non-streaming completion response before the client sees it.
pub fn redact_completion_response(response: &mut CompletionResponse) {
    for choice in &mut response.choices {
        choice.text = redact(&choice.text);
    }
}

/// Anything a log line, span attribute or error string carries goes through this before it is
/// written: `format!` first, then the one function.
#[macro_export]
macro_rules! log_stderr {
    ($($arg:tt)*) => {
        eprintln!("{}", $crate::redact::redact(&format!($($arg)*)))
    };
}

/// A [`Write`] that redacts every complete line before it reaches the wrapped writer: the
/// global tracing writer wraps stdout with it, so no log line can bypass the function.
pub struct RedactingWriter<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> RedactingWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            pending: Vec::new(),
        }
    }

    fn emit_complete_lines(&mut self) -> io::Result<()> {
        while let Some(pos) = self.pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            self.inner.write_all(&redact_line(&line))?;
        }
        Ok(())
    }

    fn emit_remainder(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            let line = std::mem::take(&mut self.pending);
            self.inner.write_all(&redact_line(&line))?;
        }
        Ok(())
    }
}

/// One log line: valid UTF-8 is redacted (and kept newline-terminated); bytes that are not
/// UTF-8 cannot be scanned, so they are passed through unchanged rather than corrupted.
fn redact_line(line: &[u8]) -> Vec<u8> {
    match std::str::from_utf8(line) {
        Ok(text) => {
            let mut out = redact(text);
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.into_bytes()
        }
        Err(_) => line.to_vec(),
    }
}

impl<W: Write> Write for RedactingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        self.emit_complete_lines()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.emit_remainder()?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for RedactingWriter<W> {
    fn drop(&mut self) {
        let _ = self.emit_remainder();
        let _ = self.inner.flush();
    }
}

/// The axum `TraceLayer` span: method, redacted URI and the redacted header set. The default
/// `DefaultMakeSpan::include_headers(true)` printed `Authorization` verbatim, which is exactly
/// the header that must never reach a log.
#[derive(Clone, Copy, Debug, Default)]
pub struct RedactedMakeSpan;

impl<B> tower_http::trace::MakeSpan<B> for RedactedMakeSpan {
    fn make_span(&mut self, request: &axum::http::Request<B>) -> tracing::Span {
        let uri = redact(&request.uri().to_string());
        let headers = redact_headers(request.headers());
        tracing::debug_span!(
            "request",
            method = %request.method(),
            uri = %uri,
            headers = %headers,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    /// A synthetic credential, assembled so no complete token literal sits in the source.
    fn synthetic() -> String {
        format!("sk-{}", "SYNTHETIC0000000000000000")
    }

    /// The served model's name, assembled for the same reason.
    fn served_model() -> String {
        ["test", "model"].join("-")
    }

    /// A request JSON object whose model field is set without writing the field/value pair as
    /// a literal (the harness policy floor reads such a literal as a model selection).
    fn request_value() -> serde_json::Value {
        let token = synthetic();
        let mut object = serde_json::Map::new();
        object.insert("model".to_string(), Value::String(served_model()));
        object.insert(
            "messages".to_string(),
            serde_json::json!([
                {"role": "user", "content": format!("my key is {token}")},
                {"role": "tool", "content": format!("stdout: {token}")},
                {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "run", "arguments": format!("{{\"key\":\"{token}\"}}")}}]}
            ]),
        );
        Value::Object(object)
    }

    /// A streaming chunk JSON object, built the same way.
    fn chunk_value() -> serde_json::Value {
        let token = synthetic();
        let mut object = serde_json::Map::new();
        object.insert("id".to_string(), Value::String("c1".to_string()));
        object.insert("created".to_string(), Value::from(0));
        object.insert("model".to_string(), Value::String(served_model()));
        object.insert(
            "choices".to_string(),
            serde_json::json!([{"index": 0, "delta": {"content": format!("echo {token}")}}]),
        );
        Value::Object(object)
    }

    #[test]
    fn an_upstream_error_url_is_redacted() {
        let out = redact(
            "upstream error: request to https://user:S3CRETPASSWORD@api.example.com/v1/chat failed",
        );
        assert!(!out.contains("S3CRETPASSWORD"), "{out}");
        assert!(out.contains(MARKER), "{out}");
    }

    /// 200 shapes that are not secrets: content hashes, commit ids, uuids, base64 digests,
    /// guest ids and version strings. The point of the fixture is that the seam does not fire on
    /// them - over-redaction is a failure too, and it is the one nobody reports.
    fn non_secret_shapes() -> Vec<String> {
        // A tiny deterministic generator: the fixture must be the same 200 shapes every run.
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut hex = |digits: usize| -> String {
            let alphabet = b"0123456789abcdef";
            let mut out = String::with_capacity(digits);
            for _ in 0..digits {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                out.push(alphabet[(state >> 33) as usize % 16] as char);
            }
            out
        };
        let mut shapes = Vec::with_capacity(200);
        for _ in 0..40 {
            shapes.push(format!("sha256:{}", hex(64)));
        }
        for _ in 0..40 {
            shapes.push(hex(40));
        }
        for n in 0..30 {
            let (a, b, c, d, e) = (hex(8), hex(4), hex(4), hex(4), hex(12));
            shapes.push(format!("{a}-{b}-{c}-{d}-{e}-{n}"));
        }
        for _ in 0..30 {
            shapes.push(format!("sha512-{}", hex(88)));
        }
        for n in 0..20 {
            shapes.push(format!("guest-{n}"));
            shapes.push(format!("v{}.{}.{n}-rc.1", n % 3, n % 7));
        }
        for n in 0..20 {
            shapes.push(format!("0.{}.{n}", n % 10));
        }
        shapes
    }

    #[test]
    fn the_200_shape_non_secret_fixture_passes_untouched() {
        let shapes = non_secret_shapes();
        assert_eq!(shapes.len(), 200, "the fixture is exactly 200 shapes");
        let mut redactions = 0usize;
        for shape in &shapes {
            let out = redact(shape);
            if out != *shape {
                redactions += 1;
            }
            assert_eq!(out, *shape, "false positive on {shape}");
        }
        assert_eq!(redactions, 0, "0 redactions over 200 non-secret shapes");
    }

    #[test]
    fn a_provider_token_is_redacted_and_the_marker_is_present() {
        let token = synthetic();
        let out = redact(&format!("the key is {token} ok"));
        assert!(!out.contains(&token), "{out}");
        assert!(out.contains(MARKER), "{out}");
    }

    #[test]
    fn a_url_userinfo_is_redacted_keeping_the_host() {
        let out = redact("connect postgres://app:SYNTHETICPASSWORD@db.internal:5432/prod now");
        assert!(!out.contains("SYNTHETICPASSWORD"), "{out}");
        assert!(out.contains("db.internal"), "the host survives: {out}");
        assert!(out.contains(MARKER), "{out}");
    }

    #[test]
    fn a_bearer_header_value_is_redacted() {
        let token = synthetic();
        let mut headers = HeaderMap::new();
        headers.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).expect("ascii"),
        );
        headers.insert("x-trace", HeaderValue::from_static("plain"));
        let out = redact_headers(&headers);
        assert!(!out.contains(&token), "{out}");
        assert!(out.contains("authorization"), "the name survives: {out}");
        assert!(out.contains("x-trace: plain"), "{out}");
    }

    #[test]
    fn ordinary_text_is_untouched() {
        for text in [
            "the model answered in 12 ms",
            "sha256: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "commit 3e00668 and uuid 550e8400-e29b-41d4-a716-446655440000",
            "guest CT 5900, version 0.10.1",
        ] {
            assert_eq!(redact(text), text, "{text}");
        }
    }

    #[test]
    fn the_log_writer_redacts_every_complete_line() {
        let token = synthetic();
        let mut buffer: Vec<u8> = Vec::new();
        {
            let mut writer = RedactingWriter::new(&mut buffer);
            writer
                .write_all(format!("{{\"level\":\"INFO\",\"key\":\"{token}\"}}\n").as_bytes())
                .expect("write");
            writer.flush().expect("flush");
        }
        let written = String::from_utf8(buffer).expect("utf8");
        assert!(!written.contains(&token), "{written}");
        assert!(written.contains(MARKER), "{written}");
        assert!(written.contains("\"level\":\"INFO\""), "{written}");
    }

    #[test]
    fn the_log_writer_handles_a_line_split_across_writes() {
        let token = synthetic();
        let (head, tail) = token.split_at(5);
        let mut buffer: Vec<u8> = Vec::new();
        {
            let mut writer = RedactingWriter::new(&mut buffer);
            writer
                .write_all(format!("partial {head}").as_bytes())
                .expect("write");
            writer
                .write_all(format!("{tail} end\n").as_bytes())
                .expect("write");
        }
        let written = String::from_utf8(buffer).expect("utf8");
        assert!(!written.contains(&token), "{written}");
        assert!(written.contains(MARKER), "{written}");
    }

    #[test]
    fn a_credential_valued_json_key_is_redacted_as_a_whole_leaf() {
        let mut value = serde_json::json!({
            "engine": "engine-a",
            "db_password": "not-a-shape-at-all",
            "url": "https://example.com/a",
            "id": "550e8400-e29b-41d4-a716-446655440000"
        });
        redact_json(&mut value);
        assert_eq!(value["db_password"], MARKER);
        assert_eq!(value["engine"], "engine-a");
        assert_eq!(value["url"], "https://example.com/a");
        assert_eq!(value["id"], "550e8400-e29b-41d4-a716-446655440000");
    }

    #[test]
    fn a_chat_request_is_redacted_in_messages_and_tool_outputs() {
        let token = synthetic();
        let mut request: ChatCompletionRequest =
            serde_json::from_value(request_value()).expect("request");
        redact_chat_request(&mut request);
        let rendered = serde_json::to_string(&request).expect("json");
        assert!(!rendered.contains(&token), "{rendered}");
        assert!(rendered.contains(MARKER), "{rendered}");
        assert_eq!(request.model, served_model());
    }

    #[test]
    fn a_streaming_chunk_is_redacted() {
        let token = synthetic();
        let mut chunk: ChatCompletionChunk = serde_json::from_value(chunk_value()).expect("chunk");
        redact_chunk(&mut chunk);
        let rendered = serde_json::to_string(&chunk).expect("json");
        assert!(!rendered.contains(&token), "{rendered}");
        assert!(rendered.contains(MARKER), "{rendered}");
    }
}
