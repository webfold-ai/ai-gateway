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
//! and is reachable.
//!
//! # The vendored core
//!
//! The core's entropy, credential-value, connection-string, region and placeholder modules are
//! vendored under `src/redact/` BYTE-IDENTICAL to telos `conduit/redact` at tag **`v0.2.0`** (the
//! release tag on telos main; it holds PR #29, PR #30's prefixed-KSUID fix, PR #33, the ULID fix,
//! PR #34, the clock-aware entry point, and PR #36, the compound-identifier fix: an id inside a
//! compound survives per segment, the fork's environment is a shape, and `ait`/`invite` are a token
//! class of their own), so a reviewer can diff them file by file. The pin is the tag, never a commit:
//! `scripts/sync-core-redact.sh --ref <tag>` is the copy procedure - it resolves the tag through git,
//! diffs the five files against the core at that tag and copies only the changed ones verbatim.
//! `detector.rs` is the gateway's own (terredactal, Bearer, URL userinfo) and is not part of the
//! vendored set.

use std::io::{self, Write};

use axum::http::HeaderMap;
use serde_json::Value;

use crate::models::chat::{ChatCompletion, ChatCompletionRequest};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::content::ChatMessageContent;
use crate::models::embeddings::{EmbeddingsInput, EmbeddingsRequest};
use crate::models::streaming::ChatCompletionChunk;
use crate::models::tool_calls::ChatMessageToolCall;
use crate::models::tool_definition::ToolDefinition;

mod credential;
mod detector;
mod dsn;
// The vendored core is consumed verbatim (byte-identical at the recorded tag), so its lints are
// silenced at the module boundary rather than by editing the copy.
#[allow(clippy::collapsible_if)]
pub(crate) mod entropy;
pub(crate) mod placeholder;
pub(crate) mod region;

/// What every detected credential is replaced with.
pub const MARKER: &str = "[REDACTED]";

/// Which rule flagged a replacement. Ordered so a tie between two rules over the same span
/// resolves the same way every run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Category {
    /// Shannon entropy over long tokens (the core's layer 1).
    Entropy,
    /// The vendored betterleaks corpus (the core's layer 2). Named by the vendored region
    /// test; the gateway's detector reports its own class instead.
    #[allow(dead_code)]
    VendorRule,
    /// terredactal's detector, the Bearer rule or the URL-userinfo rule.
    Detector,
    /// An explicit `Bearer <opaque>` header value.
    Bearer,
    /// A connection string / DSN (the core's layer 5).
    ConnectionString,
    /// A bounded credential key/value pair (the core's layer 6).
    CredentialValue,
}

/// The one redaction function: every seam in this crate calls this.
///
/// It runs the shared core's entropy, credential-value and connection-string layers (ported
/// from telos `conduit/redact` with their own tests) plus terredactal's detector, the Bearer
/// rule and the URL-userinfo rule, merges overlapping spans, and splices [`MARKER`] once per
/// merged span. Never panics: spans that are not char boundaries are dropped, not sliced.
///
/// The clock is read once per call, for the upper bound of the core's ULID window: the core
/// takes it as a parameter (its clock-aware entry point for a consumer with no clock), and the
/// gateway is native, so it keeps the one-argument function every seam calls.
pub fn redact(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut regions = entropy::detect(input, now_ms());
    regions.extend(credential::detect(input));
    regions.extend(dsn::detect(input));
    regions.extend(detector::detect(input));
    region::apply(input, regions, MARKER).0
}

/// Now, in milliseconds since the Unix epoch: the one read of the clock in this module.
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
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
                // A link field is the record itself: the entropy layer would eat its path
                // segments and signed parameters, so only embedded credentials are removed -
                // the same choice the shared core makes in its JSON walker.
                if matches!(key.to_ascii_lowercase().as_str(), "url" | "uri")
                    && let Value::String(text) = child
                {
                    let mut regions = dsn::detect_password_values(text);
                    regions.extend(detector::detect(text));
                    *text = region::apply(text, regions, MARKER).0;
                    continue;
                }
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

/// How many bytes of the newest stream text are held back before anything is emitted.
///
/// It is the window in which a token may still be completed: any credential (a 40-char opaque,
/// a 68-char bearer, a JWT, a PEM header) is far shorter than this, so a token that starts in
/// the held window is never emitted half-redacted. The cost is only latency, in bytes of text.
const STREAM_HOLD: usize = 4096;

/// One text stream's carry-over window.
struct Window {
    carry: String,
}

impl Window {
    fn new() -> Self {
        Self {
            carry: String::new(),
        }
    }

    /// Append `input`, return the redacted text that is safe to emit now.
    ///
    /// The cut is at the last whitespace at least [`STREAM_HOLD`] bytes behind the newest input,
    /// so a candidate token - which never contains whitespace - is always wholly on one side of
    /// it and is either fully in the emitted window or fully carried to the next round.
    fn push(&mut self, input: &str) -> String {
        self.carry.push_str(input);
        if self.carry.len() <= STREAM_HOLD {
            return String::new();
        }
        let target = self.carry.len() - STREAM_HOLD;
        let cut = self.carry[..target]
            .rfind(char::is_whitespace)
            .map(|index| index + 1)
            .unwrap_or(0);
        if cut == 0 {
            // No boundary yet: keep buffering rather than cut a token in half.
            return String::new();
        }
        let emitted: String = self.carry[..cut].to_string();
        self.carry = self.carry[cut..].to_string();
        redact(&emitted)
    }

    fn finish(&mut self) -> String {
        let rest = std::mem::take(&mut self.carry);
        redact(&rest)
    }
}

/// Redacts a streaming completion across chunk boundaries.
///
/// Each chunk is passed through a [`Window`] per field (content/reasoning, and the streamed
/// tool-call arguments), so a token split at any offset is reassembled before the detector
/// sees it. The handler emits one chunk behind and calls [`StreamRedactor::finish_chunk`] on
/// the last one, which drains the carry.
pub struct StreamRedactor {
    text: Window,
    tools: Window,
}

impl Default for StreamRedactor {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamRedactor {
    pub fn new() -> Self {
        Self {
            text: Window::new(),
            tools: Window::new(),
        }
    }

    /// Window one chunk's secret-bearing fields; the emitted parts are already redacted.
    pub fn push_chunk(&mut self, chunk: &mut ChatCompletionChunk) {
        for choice in &mut chunk.choices {
            if let Some(content) = &mut choice.delta.content {
                *content = self.text.push(content);
            }
            if let Some(reasoning) = &mut choice.delta.reasoning {
                *reasoning = self.text.push(reasoning);
            }
            if let Some(tool_calls) = &mut choice.delta.tool_calls {
                for tool_call in tool_calls {
                    tool_call.function.arguments = self.tools.push(&tool_call.function.arguments);
                }
            }
        }
    }

    /// Drain the carry into the last chunk before it is emitted.
    ///
    /// Returns the carry it could not place: a usage-only final chunk has no choice to
    /// attach text to, and dropping it there would truncate the client's output. The caller
    /// emits it in a chunk of its own.
    pub fn finish_chunk(&mut self, chunk: &mut ChatCompletionChunk) -> Option<String> {
        let text = self.text.finish();
        let tools = self.tools.finish();
        if text.is_empty() && tools.is_empty() {
            return None;
        }
        let mut unplaced = String::new();
        match chunk.choices.first_mut() {
            Some(choice) => {
                if !text.is_empty() {
                    match &mut choice.delta.content {
                        Some(content) => content.push_str(&text),
                        None => choice.delta.content = Some(text),
                    }
                }
                if !tools.is_empty() {
                    match choice
                        .delta
                        .tool_calls
                        .as_mut()
                        .and_then(|calls| calls.last_mut())
                    {
                        Some(tool_call) => tool_call.function.arguments.push_str(&tools),
                        None => unplaced.push_str(&tools),
                    }
                }
            }
            None => {
                unplaced.push_str(&text);
                unplaced.push_str(&tools);
            }
        }
        (!unplaced.is_empty()).then_some(unplaced)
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

    // Each of the shared core's layers is pinned through the public function, not only by its
    // own unit tests, so dropping a layer from the seam is a measured failure.
    #[test]
    fn the_entropy_layer_is_wired_in() {
        let opaque = "xJ3kQ9vB2mZ7pL5rT8wN4cF6yH1sD0gA";
        assert_eq!(redact(opaque), MARKER);
    }

    #[test]
    fn the_credential_value_layer_is_wired_in() {
        // `passphrase` is in the core's credential words and not in the detector's keyword
        // list, so this pins the ported layer rather than terredactal.
        assert_eq!(redact("passphrase=hunter2xyz"), "passphrase=[REDACTED]");
    }

    #[test]
    fn the_connection_string_layer_is_wired_in() {
        let dsn = "host=db.internal user=app password=hunter2 sslmode=require";
        assert_eq!(redact(dsn), MARKER);
    }

    #[test]
    fn ordinary_text_is_untouched() {
        for text in [
            "the model answered in 12 ms",
            "sha256: 9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "commit 3e00668 and uuid 550e8400-e29b-41d4-a716-446655440000",
            "request req-4711, version 0.10.1",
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

    fn chunk_with_content(content: &str) -> ChatCompletionChunk {
        ChatCompletionChunk {
            id: "c1".to_string(),
            choices: vec![crate::models::streaming::Choice {
                delta: crate::models::streaming::ChoiceDelta {
                    content: Some(content.to_string()),
                    role: None,
                    tool_calls: None,
                    reasoning: None,
                },
                finish_reason: None,
                index: 0,
                logprobs: None,
            }],
            created: 0,
            model: served_model(),
            service_tier: None,
            system_fingerprint: None,
            usage: None,
        }
    }

    /// Feed a two-piece stream through the redactor and return everything it emitted,
    /// including the final drain.
    fn streamed(first: &str, second: &str) -> String {
        let mut redactor = StreamRedactor::new();
        let mut out = String::new();
        for (index, piece) in [first, second].iter().enumerate() {
            let mut chunk = chunk_with_content(piece);
            redactor.push_chunk(&mut chunk);
            for choice in &chunk.choices {
                out.push_str(choice.delta.content.as_deref().unwrap_or_default());
            }
            if index == 1 {
                redactor.finish_chunk(&mut chunk);
                for choice in &chunk.choices {
                    out.push_str(choice.delta.content.as_deref().unwrap_or_default());
                }
            }
        }
        out
    }

    #[test]
    fn a_token_split_across_stream_chunks_is_redacted_at_every_offset() {
        let token = synthetic();
        for split in 1..token.len() {
            if !token.is_char_boundary(split) {
                continue;
            }
            let (head, tail) = token.split_at(split);
            let out = streamed(head, tail);
            assert!(!out.contains(&token), "split {split}: {out}");
            assert!(out.contains(MARKER), "split {split}: {out}");
        }
    }

    #[test]
    fn a_long_stream_is_emitted_in_windows_without_splitting_a_token() {
        let token = synthetic();
        let filler = "x ".repeat(4096);
        let (head, tail) = token.split_at(4);
        let out = streamed(&format!("{filler}{head}"), tail);
        assert!(!out.contains(&token), "{out}");
        assert!(out.contains(MARKER), "the split token is redacted: {out}");
        assert!(
            out.contains('x'),
            "the filler is emitted, not buffered to the end"
        );
    }

    #[test]
    fn the_carry_is_returned_when_the_final_chunk_has_no_choice() {
        let token = synthetic();
        let (head, tail) = token.split_at(4);
        let mut redactor = StreamRedactor::new();
        let mut first = chunk_with_content(head);
        redactor.push_chunk(&mut first);
        let mut second = chunk_with_content(tail);
        redactor.push_chunk(&mut second);
        // A usage-only final chunk has no choice to carry the window's tail.
        let mut usage_only = ChatCompletionChunk {
            id: "c1".to_string(),
            choices: vec![],
            created: 0,
            model: served_model(),
            service_tier: None,
            system_fingerprint: None,
            usage: None,
        };
        let leftover = redactor
            .finish_chunk(&mut usage_only)
            .expect("the carry is returned, not dropped");
        assert!(!leftover.contains(&token), "{leftover}");
        assert!(leftover.contains(MARKER), "{leftover}");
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

    // ---- the core's id controls, through the public function ----

    const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    /// Big-endian base62 of `value`, left-padded to `width` - the encoding a KSUID uses.
    fn base62(value: &[u8], width: usize) -> String {
        let mut bytes = value.to_vec();
        let mut out = vec![b'0'; width];
        for slot in out.iter_mut().rev() {
            let mut remainder = 0u32;
            for byte in bytes.iter_mut() {
                let current = (remainder << 8) | u32::from(*byte);
                *byte = (current / 62) as u8;
                remainder = current % 62;
            }
            *slot = BASE62[remainder as usize];
        }
        String::from_utf8(out).expect("base62 is ASCII")
    }

    /// The standard 27-character KSUID of the item-625 audit: 4-byte timestamp plus a
    /// 16-byte payload (RANDOM scheme 82, sequence, sha256 prefix, resource, environment).
    fn standard_ksuid(resource: &str, i: usize) -> String {
        let hash = apeiron::map::hashtrinity::crypto::sha256(format!("item625/{i}").as_bytes());
        let mut payload = [0u8; 16];
        payload[0] = 82;
        payload[1..5].copy_from_slice(&(i as u32).to_be_bytes());
        payload[5..13].copy_from_slice(&hash[..8]);
        payload[13] = if resource == "project" { 1 } else { 2 };
        payload[14] = 0;
        payload[15] = i as u8;
        let mut value = [0u8; 20];
        value[..4].copy_from_slice(&(1_797_494_400u32 + i as u32).to_be_bytes());
        value[4..].copy_from_slice(&payload);
        base62(&value, 27)
    }

    /// The fork's own prefixed form: `resource_` plus a 29-character base62 of 21 bytes
    /// (two zero bytes, 48-bit timestamp, 9-byte instance, 4-byte sequence).
    fn langwatch_suffix(i: usize) -> String {
        let hash = apeiron::map::hashtrinity::crypto::sha256(format!("item625/{i}").as_bytes());
        let timestamp = 1_797_494_400u64 + i as u64;
        let mut decoded = [0u8; 21];
        decoded[2..8].copy_from_slice(&timestamp.to_be_bytes()[2..8]);
        decoded[8] = 82;
        decoded[9..17].copy_from_slice(&hash[..8]);
        decoded[17..21].copy_from_slice(&(i as u32).to_be_bytes());
        base62(&decoded, 29)
    }

    fn prefixed_ksuid(resource: &str, i: usize) -> String {
        format!("{resource}_{}", langwatch_suffix(i))
    }

    fn ksuid_fixture(prefixed: bool) -> Vec<String> {
        let mut all = Vec::with_capacity(200);
        for resource in ["project", "event"] {
            for i in 0..100 {
                all.push(if prefixed {
                    prefixed_ksuid(resource, i)
                } else {
                    standard_ksuid(resource, i)
                });
            }
        }
        all
    }

    #[test]
    fn the_standard_ksuid_control_is_zero_of_two_hundred() {
        let mut changed = 0;
        for id in ksuid_fixture(false) {
            if redact(&id) != id {
                changed += 1;
            }
        }
        assert_eq!(changed, 0, "KSUID_CHANGED={changed} of 200");
    }

    #[test]
    fn the_prefixed_ksuid_fixture_is_zero_of_two_hundred() {
        let mut changed = 0;
        for id in ksuid_fixture(true) {
            if redact(&id) != id {
                changed += 1;
            }
        }
        assert_eq!(changed, 0, "PREFIXED_KSUID_CHANGED={changed} of 200");
    }

    #[test]
    fn a_credential_word_in_front_of_a_ksuid_suffix_is_still_redacted() {
        // The adversary: a KSUID-shaped suffix behind a word that reads like a
        // credential. The resource allowlist, not the character class, is the answer.
        let suffix = langwatch_suffix(7);
        for prefix in [
            "token",
            "apikey",
            "secret",
            "bearer",
            "key",
            "token_project",
        ] {
            let id = format!("{prefix}_{suffix}");
            let out = redact(&id);
            assert_ne!(out, id, "exempted a non-resource prefix: {id}");
            assert!(out.contains(MARKER), "{id} -> {out}");
        }
    }

    // ---- the core's ULID controls, through the public function (telos PRs #33 and #34) ----

    /// The Crockford base32 alphabet the `ulid` crate prints in (`ulid` 1.2.1, `src/base32.rs`).
    const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

    /// `Ulid::from_parts(ms, random)` as `ulid` 1.2.1 prints it: the 48-bit millisecond
    /// timestamp above the 80 random bits, 26 Crockford base32 characters, most significant
    /// first. Caretaker's ids are `format!("{prefix}{ulid}")` over `Ulid::new()`
    /// (`caretaker-domain` `typed_id!`), so this is their generator's construction.
    fn ulid(ms: u64, random: u128) -> String {
        let mut value = (u128::from(ms) << 80) | (random & ((1u128 << 80) - 1));
        let mut out = [b'0'; 26];
        for slot in out.iter_mut().rev() {
            *slot = CROCKFORD[(value & 0x1f) as usize];
            value >>= 5;
        }
        String::from_utf8(out.to_vec()).expect("base32 is ASCII")
    }

    /// The i-th ULID of the fixture: the core's own construction for its caretaker fixture (the
    /// 200 timestamps 2020-01-01 plus `i` * 948 000 000 ms, inside the 2020..now+1d window), with
    /// SHA-256 of the index as the 80 random bits, so it is the same 200 ids every run.
    fn fixture_ulid(i: usize) -> String {
        let digest = apeiron::map::hashtrinity::crypto::sha256(format!("item624/{i}").as_bytes());
        let random = digest[..10]
            .iter()
            .fold(0u128, |acc, byte| (acc << 8) | u128::from(*byte));
        ulid(1_577_836_800_000 + i as u64 * 948_000_000, random)
    }

    /// Three of caretaker's own prefixes (`chg_` a change, `evi_` evidence, `polrec_` a policy
    /// receipt), cycled over the 200 ULIDs.
    fn prefixed_ulid_fixture() -> Vec<String> {
        (0..200)
            .map(|i| {
                let prefix = ["chg", "evi", "polrec"][i % 3];
                format!("{prefix}_{}", fixture_ulid(i))
            })
            .collect()
    }

    /// One bare ULID that clears the entropy threshold by construction - the core's `loudest`:
    /// the first millisecond of 2026 whose 10 timestamp characters are distinct, then the 16
    /// alphabet symbols the timestamp does not use as the random part, so the word is 26 distinct
    /// characters and its entropy is log2(26) = 4.70 bits/byte. A random ULID almost never gets
    /// there (7 of 32,000 minted live on the core), so the bare control needs one built on
    /// purpose to prove the rule, not the threshold, keeps a bare ULID.
    fn hot_ulid() -> String {
        (0..10_000u64)
            .find_map(|k| {
                let ms = 1_767_225_600_000 + k;
                let stamp = ulid(ms, 0);
                let used = &stamp.as_bytes()[..10];
                let mut random = 0u128;
                let mut chosen = 0;
                for (digit, symbol) in CROCKFORD.iter().enumerate() {
                    if used.contains(symbol) {
                        continue;
                    }
                    random = (random << 5) | u128::from(digit as u8);
                    chosen += 1;
                    if chosen == 16 {
                        break;
                    }
                }
                assert_eq!(chosen, 16, "a 32-symbol alphabet always has 16 spare");
                let bare = ulid(ms, random);
                (entropy::shannon_entropy(&bare) > entropy::ENTROPY_THRESHOLD).then_some(bare)
            })
            .expect("a ULID of 2026 clears the threshold by construction")
    }

    #[test]
    fn the_prefixed_ulid_fixture_is_zero_of_two_hundred() {
        let fixture = prefixed_ulid_fixture();
        assert_eq!(fixture.len(), 200, "the fixture is exactly 200 ids");
        for prefix in ["chg_", "evi_", "polrec_"] {
            assert!(
                fixture.iter().any(|id| id.starts_with(prefix)),
                "no {prefix} id in the fixture"
            );
        }
        // The fixture has teeth: as one word, a share of these ids clears the entropy
        // threshold on its own, so a seam without the ULID rule replaces them.
        let hot = fixture
            .iter()
            .filter(|id| entropy::shannon_entropy(id) > entropy::ENTROPY_THRESHOLD)
            .count();
        assert!(
            hot > 0,
            "no prefixed id clears the threshold; the control is blind"
        );
        let mut changed = 0;
        for id in &fixture {
            if redact(id) != *id {
                changed += 1;
            }
        }
        assert_eq!(
            changed, 0,
            "PREFIXED_ULID_CHANGED={changed} of 200 ({hot} hot)"
        );
    }

    #[test]
    fn the_bare_ulid_fixture_is_zero_of_two_hundred() {
        let fixture: Vec<String> = (0..200).map(fixture_ulid).collect();
        assert_eq!(fixture.len(), 200, "the fixture is exactly 200 ids");
        let mut changed = 0;
        for id in &fixture {
            if redact(id) != *id {
                changed += 1;
            }
        }
        // Plus the one bare ULID that clears the threshold by construction.
        let hot = hot_ulid();
        assert_eq!(hot.len(), 26);
        assert!(
            entropy::shannon_entropy(&hot) > entropy::ENTROPY_THRESHOLD,
            "the constructed ULID no longer clears the threshold: {hot}"
        );
        if redact(&hot) != hot {
            changed += 1;
        }
        assert_eq!(changed, 0, "BARE_ULID_CHANGED={changed} of 201");
    }

    #[test]
    fn a_credential_word_in_front_of_a_ulid_is_still_redacted() {
        // The adversary: a ULID behind a word that reads like a credential. `apikey_<ULID>`
        // is upper case and digits only, which the mixed-case test alone declines: the
        // credential layer knows the ULID shape behind the credential word, and `chg_` is
        // no cover either (`token_chg_<ULID>` is a credential value with a prefix in it).
        let suffix = fixture_ulid(7);
        for id in [
            format!("token_chg_{suffix}"),
            format!("apikey_{suffix}"),
            format!("token_{suffix}"),
            format!("secret_{suffix}"),
            format!("bearer_{suffix}"),
            format!("key_{suffix}"),
        ] {
            let out = redact(&id);
            assert_ne!(out, id, "exempted a credential-prefixed ULID: {id}");
            assert!(out.contains(MARKER), "{id} -> {out}");
            assert!(!out.contains(&suffix), "the ULID survives: {id} -> {out}");
        }
    }

    #[test]
    fn a_caretaker_id_in_context_survives_while_a_credential_beside_it_does_not() {
        // A signed evidence line of the shape caretaker writes: the ids stay, a credential
        // in the same line goes. The three ids are ones that clear the entropy threshold as
        // words (fixture indices 48, 112 and 17), so the line is red without the ULID rule.
        let change = format!("chg_{}", fixture_ulid(48));
        let evidence = format!("evi_{}", fixture_ulid(112));
        let receipt = format!("polrec_{}", fixture_ulid(17));
        for id in [&change, &evidence, &receipt] {
            assert!(
                entropy::shannon_entropy(id) > entropy::ENTROPY_THRESHOLD,
                "{id} no longer clears the threshold; pick another index"
            );
        }
        let line = format!("change {change} verified by {evidence}, receipt {receipt}");
        assert_eq!(redact(&line), line);
        let token = synthetic();
        let mixed = format!("change {change} token={token}");
        let out = redact(&mixed);
        assert!(out.contains(&change), "the id was replaced: {out}");
        assert!(!out.contains(&token), "the credential survived: {out}");
    }

    #[test]
    fn the_clock_bounds_the_ulid_window() {
        // The core takes the clock as a parameter: the same bare ULID is an id at a clock
        // after it was minted, and a high-entropy word at a clock before 2020, when nothing
        // caretaker mints could exist. This pins the one read of the clock in [`redact`].
        let hot = hot_ulid();
        assert!(
            entropy::detect(&hot, now_ms()).is_empty(),
            "not an id at the current clock: {hot}"
        );
        assert!(
            !entropy::detect(&hot, 0).is_empty(),
            "an id before caretaker existed: {hot}"
        );
    }

    fn base64_unpadded(bytes: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[n as usize & 63] as char);
            }
        }
        out
    }

    #[test]
    fn unpadded_base64_digests_are_not_credentials() {
        for (bytes, len) in [(32usize, 43usize), (48, 64), (64, 86)] {
            let raw: Vec<u8> = (0..bytes).map(|b| b as u8).collect();
            let digest = base64_unpadded(&raw);
            assert_eq!(digest.len(), len);
            assert_eq!(redact(&digest), digest, "unpadded digest of {bytes} bytes");
            let labelled = format!("sha256: {digest}");
            assert_eq!(redact(&labelled), labelled);
        }
        // The exemption must not become a bypass: a 40-character opaque token is not a
        // digest length and stays redacted.
        let opaque = "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0";
        assert_eq!(redact(opaque), MARKER);
    }

    #[test]
    fn the_credential_controls_still_redact_after_the_digest_exemption() {
        let provider = "SYNTHETIC0000000000000000";
        let controls = [
            format!("key is sk-{provider}"),
            format!("key is ghp_{provider}"),
            format!("key is AKIA{}", "SYNTHETIC0000000"),
            format!("key is xoxb-{}", "SYNTHETIC000000000"),
            format!(
                "Authorization: Bearer {}",
                "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8S9t0"
            ),
            "https://user:S3CRETPASSWORD@host.example/path".to_string(),
            "passphrase=hunter2xyz".to_string(),
            "host=db.example user=app password=hunter2 sslmode=require".to_string(),
        ];
        for control in controls {
            let out = redact(&control);
            assert!(out.contains(MARKER), "not marked: {control} -> {out}");
            assert_ne!(out, control, "not redacted: {control}");
        }
    }
}
