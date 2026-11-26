//! Context compression via `headroom-core` (github.com/headroomlabs-ai/headroom) — a real Cargo
//! dependency, not a port (see `Cargo.toml`'s comment on why: it's already a mature Rust crate).
//! Compresses the LAST message's text in a chat request before the request reaches the model —
//! that's where tool output/log/diff content headroom targets actually lives in an OpenAI-shaped
//! conversation, regardless of whether the message role is `tool` or `user`.
//!
//! Applied as router-wide middleware, same shape as `telos_gate`, so it runs uniformly ahead of
//! whichever plugin (`ModelRouter`/`SwitchyardRouter`) ultimately serves the request. Unlike
//! `telos_gate` this rewrites the request body rather than just allow/denying, so a body that
//! doesn't parse as a chat completion request (e.g. `GET /tools`) passes through untouched
//! rather than erroring.

use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use headroom_core::ccr::InMemoryCcrStore;
use headroom_core::transforms::{
    CompressionContext, CompressionPipeline, ContentType, JsonMinifier, LogTemplate, PipelineConfig, detect,
};
use serde_json::Value;
use std::sync::Arc;

/// The largest request body this middleware will read. A bigger one is refused with 413, never read whole and never
/// forwarded cut short.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct HeadroomCompressConfig {
    /// Token-budget hint passed to the pipeline; `None` lets each transform apply its own
    /// default aggressiveness rather than targeting a specific budget.
    pub token_budget: Option<usize>,
}

/// Builds the pipeline from headroom's own embedded default TOML (`PipelineConfig::from_default_str`), with the
/// **lossless reformats** registered: JSON whitespace stripping and log templating.
///
/// A pipeline built with only `with_config` has no transforms and saves nothing: that is how this middleware ran
/// as a no-op until it was caught. Offloads (`JsonOffload`, `LogOffload`, `DiffOffload`, ...) are deliberately NOT
/// registered. An offload drops bytes from the wire and stashes the original in a CCR store so the model can fetch
/// it back with a tool call; this gateway builds a throwaway store per request and exposes no retrieval, so an
/// offload here would hand the model a marker that points at nothing. Add them together with a shared store and a
/// retrieval route, not before.
pub fn build_pipeline() -> CompressionPipeline {
    let config = PipelineConfig::from_default_str();
    CompressionPipeline::builder()
        .with_reformat(JsonMinifier)
        .with_reformat(LogTemplate::new(config.reformat.log_template.clone()))
        .with_config(config)
        .build()
}

/// The content type to hand the pipeline.
///
/// `headroom_core::transforms::detect` has two tiers: an ML one (Magika) and a unidiff one. This gateway builds
/// headroom with `default-features = false`, so the ML tier is compiled out and `detect` recognises diffs and
/// nothing else: valid JSON comes back as plain text and no JSON transform is ever dispatched. A parse is a
/// certain test for JSON, so it is made here, and only when `detect` found nothing more specific. Logs have no such
/// test and stay plain text until the ML tier is enabled or a detector of our own is written.
fn classify(text: &str) -> ContentType {
    let detected = detect(text);
    if detected != ContentType::PlainText {
        return detected;
    }
    let trimmed = text.trim_start();
    if (trimmed.starts_with('[') || trimmed.starts_with('{'))
        && serde_json::from_str::<Value>(text).is_ok()
    {
        return ContentType::JsonArray; // headroom's umbrella tag for any JSON, array or object
    }
    detected
}

/// The text of a message `content` value, when it is all text: a string, or an array whose every part is
/// `{"type": "text", "text": "..."}`. Anything else (an image part, a part with another type) is `None`, and the
/// message is left exactly as it came.
fn content_text(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => {
            let mut texts = Vec::with_capacity(parts.len());
            for part in parts {
                if part.get("type").and_then(Value::as_str) != Some("text") {
                    return None;
                }
                texts.push(part.get("text").and_then(Value::as_str)?);
            }
            Some(texts.join(" "))
        }
        _ => None,
    }
}

/// Compresses the content of the LAST message of a chat completion request body.
///
/// Returns the rewritten body, the bytes saved and the detected content type, or `None` when the body is not a chat
/// request with a text-only last message or when compression saved nothing. In every `None` case the caller forwards
/// the original bytes untouched. When it does rewrite, only that one message's `content` changes: every other field,
/// known to this gateway or not (`seed`, `metadata`, per-message extras), is carried through as it was.
pub fn compress_body(
    bytes: &[u8],
    pipeline: &CompressionPipeline,
    config: &HeadroomCompressConfig,
) -> Option<(Vec<u8>, usize, ContentType)> {
    let mut payload: Value = serde_json::from_slice(bytes).ok()?;
    let last = payload.get_mut("messages")?.as_array_mut()?.last_mut()?;
    let text = content_text(last.get("content")?)?;
    if text.is_empty() {
        return None;
    }

    let content_type = classify(&text);
    let ctx = CompressionContext {
        query: String::new(),
        token_budget: config.token_budget,
    };
    let store = InMemoryCcrStore::new();
    let result = pipeline.run(&text, content_type, &ctx, &store);
    if result.bytes_saved == 0 {
        return None;
    }
    last.as_object_mut()?
        .insert("content".to_string(), Value::String(result.output));
    let rewritten = serde_json::to_vec(&payload).ok()?;
    Some((rewritten, result.bytes_saved, content_type))
}

/// Axum middleware: compresses the last message of a chat completion request and forwards. A body that is not a chat
/// request, or that compression cannot shrink, is forwarded with its original bytes. A body that cannot be read is
/// answered with an error (400 unreadable, 413 over [`MAX_BODY_BYTES`]) and never forwarded as an empty request.
pub async fn headroom_compress_middleware(
    pipeline: Arc<CompressionPipeline>,
    config: Arc<HeadroomCompressConfig>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes: Bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(e) => {
            let too_large = std::error::Error::source(&e)
                .is_some_and(|s| s.to_string().contains("length limit"));
            let status = if too_large {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            };
            tracing::warn!(error = %e, "headroom: request body could not be read");
            return (status, "request body could not be read").into_response();
        }
    };

    let forwarded = match compress_body(&bytes, &pipeline, &config) {
        Some((rewritten, bytes_saved, content_type)) => {
            tracing::info!(
                bytes_saved,
                content_type = content_type.as_str(),
                "headroom compressed request"
            );
            Bytes::from(rewritten)
        }
        None => bytes,
    };

    let request = Request::from_parts(parts, Body::from(forwarded));
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use serde_json::json;
    use tower::ServiceExt;

    fn config() -> HeadroomCompressConfig {
        HeadroomCompressConfig { token_budget: None }
    }

    /// Tool-output-shaped text that headroom shrinks losslessly: pretty-printed JSON (whitespace is the saving).
    fn compressible() -> String {
        let rows: Vec<Value> = (0..400)
            .map(|i| json!({"id": i, "status": "ok", "region": "ap-southeast-2", "message": "request served", "latency_ms": 12}))
            .collect();
        serde_json::to_string_pretty(&rows).unwrap()
    }

    fn body_with(last_content: Value, extra: Value) -> Vec<u8> {
        let mut v = json!({
            "model": "gpt-x",
            "messages": [
                {"role": "system", "content": "be brief", "cache_control": {"type": "ephemeral"}},
                {"role": "user", "content": last_content, "x_extra": 7}
            ],
            "seed": 42,
            "metadata": {"trace": "abc"}
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        serde_json::to_vec(&v).unwrap()
    }

    #[test]
    fn compression_changes_only_the_last_messages_content() {
        let original = body_with(json!(compressible()), json!({"service_tier": "flex"}));
        let (out, saved, _) = compress_body(&original, &build_pipeline(), &config())
            .expect("a long JSON array must compress; if headroom changes this, the test input is stale");
        assert!(saved > 0 && out.len() < original.len());
        let before: Value = serde_json::from_slice(&original).unwrap();
        let after: Value = serde_json::from_slice(&out).unwrap();
        // every unknown field survives: top level, on the system message, on the last message
        for path in ["/seed", "/metadata/trace", "/service_tier", "/messages/0/cache_control/type", "/messages/1/x_extra"] {
            assert_eq!(before.pointer(path), after.pointer(path), "{path} must be carried through");
            assert!(after.pointer(path).is_some(), "{path}");
        }
        assert_eq!(before["messages"][0], after["messages"][0], "earlier messages are untouched");
        assert_ne!(before["messages"][1]["content"], after["messages"][1]["content"]);
        assert!(after["messages"][1]["content"].is_string());
    }

    #[test]
    fn json_is_classified_as_json_and_everything_else_is_not() {
        assert_eq!(classify(&compressible()), ContentType::JsonArray);
        assert_eq!(classify(r#"{"a": 1}"#), ContentType::JsonArray, "an object is JSON too");
        assert_eq!(classify("[1, 2"), ContentType::PlainText, "broken JSON is not JSON");
        assert_eq!(classify("[note] this starts with a bracket"), ContentType::PlainText);
        assert_eq!(classify("hello world"), ContentType::PlainText);
        // a diff is still a diff: classify defers to detect first
        let diff = "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1,3 +1,3 @@\n a\n-b\n+c\n d\n";
        assert_eq!(classify(diff), detect(diff));
    }

    #[test]
    fn a_pipeline_with_no_transforms_saves_nothing_which_is_why_this_one_registers_the_reformats() {
        let empty = CompressionPipeline::builder().with_config(PipelineConfig::from_default_str()).build();
        let text = compressible();
        let ctx = CompressionContext { query: String::new(), token_budget: None };
        let store = InMemoryCcrStore::new();
        assert_eq!(empty.run(&text, ContentType::JsonArray, &ctx, &store).bytes_saved, 0);
        assert!(build_pipeline().run(&text, ContentType::JsonArray, &ctx, &store).bytes_saved > 0);
    }

    #[test]
    fn a_body_that_does_not_compress_is_not_rewritten_at_all() {
        let original = body_with(json!("hello"), json!({"service_tier": "flex"}));
        assert!(compress_body(&original, &build_pipeline(), &config()).is_none());
        // and not a chat request, not JSON, an empty message list, an empty message
        for body in [b"not json".to_vec(), b"{}".to_vec(), br#"{"messages": []}"#.to_vec(), body_with(json!(""), json!({}))] {
            assert!(compress_body(&body, &build_pipeline(), &config()).is_none());
        }
    }

    #[test]
    fn a_message_with_a_non_text_part_is_left_alone() {
        let content = json!([
            {"type": "text", "text": compressible()},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ]);
        assert!(compress_body(&body_with(content, json!({})), &build_pipeline(), &config()).is_none());
        // a part of another type is left alone even when it carries a `text` field
        let other = json!([{"type": "refusal", "text": compressible()}]);
        assert!(compress_body(&body_with(other, json!({})), &build_pipeline(), &config()).is_none());
        // an all-text array is compressed
        let all_text = json!([{"type": "text", "text": compressible()}]);
        assert!(compress_body(&body_with(all_text, json!({})), &build_pipeline(), &config()).is_some());
    }

    fn app() -> Router {
        let pipeline = Arc::new(build_pipeline());
        let cfg = Arc::new(config());
        Router::new()
            .route("/v1/chat/completions", post(|body: Bytes| async move { body }))
            .layer(axum::middleware::from_fn(move |req: Request<Body>, next: Next| {
                headroom_compress_middleware(pipeline.clone(), cfg.clone(), req, next)
            }))
    }

    async fn send(body: Vec<u8>) -> (StatusCode, Vec<u8>) {
        let req = Request::builder().method("POST").uri("/v1/chat/completions").body(Body::from(body)).unwrap();
        let res = app().oneshot(req).await.unwrap();
        let status = res.status();
        (status, axum::body::to_bytes(res.into_body(), usize::MAX).await.unwrap().to_vec())
    }

    #[tokio::test]
    async fn the_middleware_forwards_original_bytes_unless_it_compressed() {
        let plain = body_with(json!("hello"), json!({"service_tier": "flex"}));
        let (status, seen) = send(plain.clone()).await;
        assert_eq!((status, seen), (StatusCode::OK, plain), "byte-for-byte");
        let (_, seen) = send(b"this is not json".to_vec()).await;
        assert_eq!(seen, b"this is not json");

        let big = body_with(json!(compressible()), json!({"service_tier": "flex"}));
        let (status, seen) = send(big.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(seen.len() < big.len(), "the handler saw the compressed body");
        assert_eq!(serde_json::from_slice::<Value>(&seen).unwrap()["service_tier"], "flex");
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_a_413_and_is_not_forwarded() {
        let huge = vec![b'x'; MAX_BODY_BYTES + 1];
        let (status, seen) = send(huge).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(seen, b"request body could not be read", "the handler never ran");
    }
}
