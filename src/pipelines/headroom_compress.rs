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

use crate::models::chat::ChatCompletionRequest;
use crate::models::content::ChatMessageContent;
use axum::{
    body::{Body, Bytes},
    extract::Request,
    middleware::Next,
    response::Response,
};
use headroom_core::ccr::InMemoryCcrStore;
use headroom_core::transforms::{
    CompressionContext, CompressionPipeline, ContentType, PipelineConfig, detect,
};
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct HeadroomCompressConfig {
    /// Token-budget hint passed to the pipeline; `None` lets each transform apply its own
    /// default aggressiveness rather than targeting a specific budget.
    pub token_budget: Option<usize>,
}

/// Builds the pipeline from headroom's own embedded default TOML (`PipelineConfig::from_default_str`)
/// — no external config file needed for a working default.
pub fn build_pipeline() -> CompressionPipeline {
    CompressionPipeline::builder()
        .with_config(PipelineConfig::from_default_str())
        .build()
}

fn content_to_text(content: &ChatMessageContent) -> String {
    match content {
        ChatMessageContent::String(text) => text.clone(),
        ChatMessageContent::Array(parts) => parts
            .iter()
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Compresses the last message's content in place. Content types other than the ones headroom
/// specifically targets (`ContentType::PlainText`) still run through the pipeline — reformats
/// and offloads are gated per-type internally, so a type with nothing configured for it is a
/// correctly-applied no-op, not a skipped call.
fn compress_last_message(
    payload: &mut ChatCompletionRequest,
    pipeline: &CompressionPipeline,
    config: &HeadroomCompressConfig,
) -> Option<(usize, ContentType)> {
    let message = payload.messages.last_mut()?;
    let content = message.content.as_ref()?;
    let text = content_to_text(content);
    if text.is_empty() {
        return None;
    }

    let content_type = detect(&text);
    let ctx = match config.token_budget {
        Some(budget) => CompressionContext {
            query: String::new(),
            token_budget: Some(budget),
        },
        None => CompressionContext {
            query: String::new(),
            token_budget: None,
        },
    };
    let store = InMemoryCcrStore::new();
    let result = pipeline.run(&text, content_type, &ctx, &store);

    if result.bytes_saved == 0 {
        return None;
    }
    message.content = Some(ChatMessageContent::String(result.output));
    Some((result.bytes_saved, content_type))
}

/// Axum middleware: parses the body as a chat completion request, compresses the last message
/// in place, re-serializes, and forwards. Anything that isn't a parseable chat request (a
/// different route entirely, a malformed body left for the real handler to reject) passes
/// through with its original bytes unchanged.
pub async fn headroom_compress_middleware(
    pipeline: Arc<CompressionPipeline>,
    config: Arc<HeadroomCompressConfig>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(_) => Bytes::new(),
    };

    let rewritten = match serde_json::from_slice::<ChatCompletionRequest>(&bytes) {
        Ok(mut payload) => {
            if let Some((bytes_saved, content_type)) =
                compress_last_message(&mut payload, &pipeline, &config)
            {
                tracing::info!(
                    bytes_saved,
                    content_type = content_type.as_str(),
                    "headroom compressed request"
                );
            }
            match serde_json::to_vec(&payload) {
                Ok(rewritten_bytes) => Bytes::from(rewritten_bytes),
                Err(_) => bytes,
            }
        }
        Err(_) => bytes,
    };

    let request = Request::from_parts(parts, Body::from(rewritten));
    next.run(request).await
}
