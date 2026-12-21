use crate::config::lib::get_trace_content_enabled;
use crate::models::chat::{ChatCompletion, ChatCompletionChoice, ChatCompletionRequest};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::content::{ChatCompletionMessage, ChatMessageContent};
use crate::models::embeddings::{EmbeddingsInput, EmbeddingsRequest, EmbeddingsResponse};
use crate::models::streaming::ChatCompletionChunk;
use crate::models::usage::{EmbeddingUsage, Usage};
use opentelemetry::global::{BoxedSpan, ObjectSafeSpan};
use opentelemetry::trace::{SpanKind, Status, Tracer};
use opentelemetry::{KeyValue, global};
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::trace::TracerProvider;
use opentelemetry_semantic_conventions::attribute::GEN_AI_REQUEST_MODEL;
use opentelemetry_semantic_conventions::trace::*;
use std::collections::HashMap;

pub trait RecordSpan {
    fn record_span(&self, span: &mut BoxedSpan);
}

/// A serving span handed from the handler to the middleware that rates the response. The span
/// sits behind a shared lock because response extensions require `Clone`, and it is taken
/// exactly once - by the one meter that writes the cost attributes from the rated event.
#[derive(Clone, Default)]
pub struct SharedSpan(std::sync::Arc<std::sync::Mutex<Option<OtelTracer>>>);

impl SharedSpan {
    pub fn new(tracer: OtelTracer) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(Some(tracer))))
    }

    /// Take the span out, leaving the shared slot empty: a second reader gets `None`.
    pub fn take(&self) -> Option<OtelTracer> {
        self.0.lock().ok().and_then(|mut span| span.take())
    }
}

pub struct OtelTracer {
    span: BoxedSpan,
    accumulated_completion: Option<ChatCompletion>,
}

impl OtelTracer {
    pub fn init(endpoint: String, api_key: String) {
        // Clone endpoint for use in error messages
        let endpoint_for_error = endpoint.clone();

        // Try to get the current runtime handle
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            // Spawn the initialization task on the runtime
            handle.spawn(async move {
                // Use spawn_blocking for the potentially blocking OpenTelemetry initialization
                let result = tokio::task::spawn_blocking(move || {
                    global::set_text_map_propagator(TraceContextPropagator::new());
                    let mut headers = HashMap::new();
                    headers.insert("Authorization".to_string(), format!("Bearer {api_key}"));

                    let exporter_result = SpanExporter::builder()
                        .with_http()
                        .with_endpoint(endpoint.clone())
                        .with_headers(headers)
                        .build();

                    let exporter = match exporter_result {
                        Ok(exporter) => exporter,
                        Err(e) => {
                            tracing::error!("Failed to initialize OpenTelemetry exporter for endpoint {}: {}. Tracing will be disabled.", endpoint, e);
                            return Err(e);
                        }
                    };

                    let provider = TracerProvider::builder()
                        .with_batch_exporter(exporter, opentelemetry_sdk::runtime::Tokio)
                        .build();

                    global::set_tracer_provider(provider);
                    tracing::debug!("OpenTelemetry tracer initialized successfully for endpoint: {}", endpoint);
                    Ok(())
                }).await;

                match result {
                    Ok(Ok(())) => {
                        // Successfully initialized
                    }
                    Ok(Err(e)) => {
                        tracing::error!("OpenTelemetry initialization failed: {}. Tracing will be disabled.", e);
                    }
                    Err(e) => {
                        tracing::error!("OpenTelemetry initialization task failed: {}. Tracing will be disabled.", e);
                    }
                }
            });

            // Log that initialization was started asynchronously
            tracing::debug!(
                "OpenTelemetry initialization started asynchronously for endpoint: {}",
                endpoint_for_error
            );
        } else {
            tracing::error!(
                "No Tokio runtime available for OpenTelemetry initialization. Tracing will be disabled."
            );
        }
    }

    pub fn start<T: RecordSpan>(operation: &str, request: &T) -> Self {
        let tracer = global::tracer("traceloop_hub");
        let mut span = tracer
            .span_builder(format!("traceloop_hub.{operation}"))
            .with_kind(SpanKind::Client)
            .start(&tracer);

        request.record_span(&mut span);

        Self {
            span,
            accumulated_completion: None,
        }
    }

    pub fn log_chunk(&mut self, chunk: &ChatCompletionChunk) {
        if self.accumulated_completion.is_none() {
            self.accumulated_completion = Some(ChatCompletion {
                id: chunk.id.clone(),
                object: None,
                created: None,
                model: chunk.model.clone(),
                choices: vec![],
                usage: Usage::default(),
                system_fingerprint: chunk.system_fingerprint.clone(),
            });
        }

        if let Some(completion) = &mut self.accumulated_completion {
            for chunk_choice in &chunk.choices {
                if let Some(existing_choice) =
                    completion.choices.get_mut(chunk_choice.index as usize)
                {
                    if let Some(content) = &chunk_choice.delta.content
                        && let Some(ChatMessageContent::String(existing_content)) =
                            &mut existing_choice.message.content
                    {
                        existing_content.push_str(content);
                    }
                    if chunk_choice.finish_reason.is_some() {
                        existing_choice.finish_reason = chunk_choice.finish_reason.clone();
                    }
                    if let Some(tool_calls) = &chunk_choice.delta.tool_calls {
                        existing_choice.message.tool_calls = Some(tool_calls.clone());
                    }
                } else {
                    completion.choices.push(ChatCompletionChoice {
                        index: chunk_choice.index,
                        message: ChatCompletionMessage {
                            name: None,
                            role: chunk_choice
                                .delta
                                .role
                                .clone()
                                .unwrap_or_else(|| "assistant".to_string()),
                            content: Some(ChatMessageContent::String(
                                chunk_choice.delta.content.clone().unwrap_or_default(),
                            )),
                            tool_calls: chunk_choice.delta.tool_calls.clone(),
                            tool_call_id: None,
                            refusal: None,
                        },
                        finish_reason: chunk_choice.finish_reason.clone(),
                        logprobs: None,
                    });
                }
            }
        }
    }

    pub fn streaming_end(&mut self) {
        if let Some(completion) = self.accumulated_completion.take() {
            completion.record_span(&mut self.span);
            self.span.set_status(Status::Ok);
        }
    }

    /// Set the usage the streamed completion will record on its span. The spend meter owns
    /// the count (it sees the raw chunks, before the redactor windows them), so the span and
    /// the budget cannot disagree.
    pub fn set_usage(&mut self, usage: Usage) {
        if let Some(completion) = &mut self.accumulated_completion {
            completion.usage = usage;
        }
    }

    /// Apply one attribute list to the span.
    fn record_attributes(&mut self, attributes: Vec<StreamAttribute>) {
        for attribute in attributes {
            match attribute {
                StreamAttribute::Text(key, value) => {
                    self.span.set_attribute(KeyValue::new(key, value))
                }
                StreamAttribute::Int(key, value) => {
                    self.span.set_attribute(KeyValue::new(key, value))
                }
                StreamAttribute::Double(key, value) => {
                    self.span.set_attribute(KeyValue::new(key, value))
                }
                StreamAttribute::Bool(key, value) => {
                    self.span.set_attribute(KeyValue::new(key, value))
                }
            }
        }
    }

    /// The event's identity and labels, shared by the streamed and non-streamed paths so the
    /// two spans read the same record: the request id, the price version, the explicit
    /// estimate label and the cached-token count.
    fn record_event_identity(&mut self, event: &crate::pipelines::usage_events::RatedUsageEvent) {
        self.span.set_attribute(KeyValue::new(
            "webfold.request_id",
            event.request_id.clone(),
        ));
        self.span.set_attribute(KeyValue::new(
            "webfold.price_version",
            event.price_version.clone(),
        ));
        self.span
            .set_attribute(KeyValue::new("gen_ai.usage.estimated", event.estimated));
        self.span.set_attribute(KeyValue::new(
            "gen_ai.usage.cached_tokens",
            i64::from(event.tokens_cached),
        ));
    }

    /// Record the spend meter's attributes on the streamed span: the tenant and lane the spend
    /// is charged to, the cost estimate and the streamed marker. Together with
    /// [`RecordSpan for Usage`] (prompt/completion/total) and the response model this is the
    /// same span shape a non-streamed completion gets.
    pub fn record_stream_attributes(&mut self, tenant: &str, lane: Option<&str>, cost_cents: u64) {
        self.record_attributes(stream_attributes(tenant, lane, cost_cents));
    }

    /// Record the settled usage event on the streamed span: the same cost attributes as
    /// [`Self::record_stream_attributes`] (one number, carried as integer cents and as USD), plus
    /// the event's identity and its explicit estimate label. The ledger and the span therefore
    /// read the same record, never two independently computed numbers.
    pub fn record_usage_event(&mut self, event: &crate::pipelines::usage_events::RatedUsageEvent) {
        self.record_attributes(stream_attributes(
            &event.tenant,
            event.key.as_deref(),
            event.cost_cents,
        ));
        self.record_event_identity(event);
    }

    /// Record the settled usage event on a NON-streamed serving span: the same cost attributes
    /// as the streamed path (`usage_attributes` is what `stream_attributes` adds its marker to),
    /// from the same rated event and the same single conversion - only the streamed marker is
    /// absent, because this response was not streamed.
    pub fn record_completion_event(
        &mut self,
        event: &crate::pipelines::usage_events::RatedUsageEvent,
    ) {
        self.record_attributes(completion_attributes(
            &event.tenant,
            event.key.as_deref(),
            event.cost_cents,
        ));
        self.record_event_identity(event);
    }

    /// Record a span whose event was already recorded under the same request id: its identity
    /// and an explicit dedupe label, never a second cost. A retry is the same event, so its
    /// span must not read as a second charge.
    pub fn record_deduped_event(
        &mut self,
        event: &crate::pipelines::usage_events::RatedUsageEvent,
    ) {
        self.span
            .set_attribute(KeyValue::new("webfold.tenant", event.tenant.clone()));
        if let Some(lane) = &event.key {
            self.span
                .set_attribute(KeyValue::new("webfold.lane", lane.clone()));
        }
        self.record_event_identity(event);
        self.span
            .set_attribute(KeyValue::new("gen_ai.usage.deduped", true));
    }

    /// Record an event whose cost is an explicit UNKNOWN on the span: its identity and the
    /// estimate label, never a cost attribute. A ledger normaliser that reads `cost_usd`
    /// without checking the label must not see a charge that never happened.
    pub fn record_estimated_event(
        &mut self,
        event: &crate::pipelines::usage_events::RatedUsageEvent,
    ) {
        self.span
            .set_attribute(KeyValue::new("webfold.tenant", event.tenant.clone()));
        if let Some(lane) = &event.key {
            self.span
                .set_attribute(KeyValue::new("webfold.lane", lane.clone()));
        }
        self.span.set_attribute(KeyValue::new(
            "webfold.request_id",
            event.request_id.clone(),
        ));
        self.span.set_attribute(KeyValue::new(
            "webfold.price_version",
            event.price_version.clone(),
        ));
        // The label is this method's contract: an estimate is never presented as a charge.
        self.span
            .set_attribute(KeyValue::new("gen_ai.usage.estimated", true));
        self.span.set_attribute(KeyValue::new(
            "gen_ai.usage.cached_tokens",
            i64::from(event.tokens_cached),
        ));
    }

    pub fn log_success<T: RecordSpan>(&mut self, response: &T) {
        response.record_span(&mut self.span);
        self.span.set_status(Status::Ok);
    }

    pub fn log_error(&mut self, description: String) {
        self.span.set_status(Status::error(description));
    }

    pub fn set_vendor(&mut self, vendor: &str) {
        self.span
            .set_attribute(KeyValue::new(GEN_AI_SYSTEM, vendor.to_string()));
    }
}

impl RecordSpan for ChatCompletionRequest {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new("llm.request.type", "chat"));
        span.set_attribute(KeyValue::new(GEN_AI_REQUEST_MODEL, self.model.clone()));

        if let Some(freq_penalty) = self.frequency_penalty {
            span.set_attribute(KeyValue::new(
                GEN_AI_REQUEST_FREQUENCY_PENALTY,
                freq_penalty as f64,
            ));
        }
        if let Some(pres_penalty) = self.presence_penalty {
            span.set_attribute(KeyValue::new(
                GEN_AI_REQUEST_PRESENCE_PENALTY,
                pres_penalty as f64,
            ));
        }
        if let Some(top_p) = self.top_p {
            span.set_attribute(KeyValue::new(GEN_AI_REQUEST_TOP_P, top_p as f64));
        }
        if let Some(temp) = self.temperature {
            span.set_attribute(KeyValue::new(GEN_AI_REQUEST_TEMPERATURE, temp as f64));
        }

        if get_trace_content_enabled() {
            for (i, message) in self.messages.iter().enumerate() {
                if let Some(content) = &message.content {
                    span.set_attribute(KeyValue::new(
                        format!("gen_ai.prompt.{i}.role"),
                        message.role.clone(),
                    ));
                    span.set_attribute(KeyValue::new(
                        format!("gen_ai.prompt.{i}.content"),
                        crate::redact::redact(&match &content {
                            ChatMessageContent::String(content) => content.clone(),
                            ChatMessageContent::Array(content) => {
                                serde_json::to_string(content).unwrap_or_default()
                            }
                        }),
                    ));
                }
            }
        }
    }
}

impl RecordSpan for ChatCompletion {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new(GEN_AI_RESPONSE_MODEL, self.model.clone()));
        span.set_attribute(KeyValue::new(GEN_AI_RESPONSE_ID, self.id.clone()));

        self.usage.record_span(span);

        if get_trace_content_enabled() {
            for choice in &self.choices {
                if let Some(content) = &choice.message.content {
                    span.set_attribute(KeyValue::new(
                        format!("gen_ai.completion.{}.role", choice.index),
                        choice.message.role.clone(),
                    ));
                    span.set_attribute(KeyValue::new(
                        format!("gen_ai.completion.{}.content", choice.index),
                        crate::redact::redact(&match &content {
                            ChatMessageContent::String(content) => content.clone(),
                            ChatMessageContent::Array(content) => {
                                serde_json::to_string(content).unwrap_or_default()
                            }
                        }),
                    ));
                }
                span.set_attribute(KeyValue::new(
                    format!("gen_ai.completion.{}.finish_reason", choice.index),
                    choice.finish_reason.clone().unwrap_or_default(),
                ));
            }
        }
    }
}

impl RecordSpan for CompletionRequest {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new("llm.request.type", "completion"));
        span.set_attribute(KeyValue::new(GEN_AI_REQUEST_MODEL, self.model.clone()));
        span.set_attribute(KeyValue::new(
            "gen_ai.prompt",
            crate::redact::redact(&self.prompt),
        ));

        if let Some(freq_penalty) = self.frequency_penalty {
            span.set_attribute(KeyValue::new(
                GEN_AI_REQUEST_FREQUENCY_PENALTY,
                freq_penalty as f64,
            ));
        }
        if let Some(pres_penalty) = self.presence_penalty {
            span.set_attribute(KeyValue::new(
                GEN_AI_REQUEST_PRESENCE_PENALTY,
                pres_penalty as f64,
            ));
        }
        if let Some(top_p) = self.top_p {
            span.set_attribute(KeyValue::new(GEN_AI_REQUEST_TOP_P, top_p as f64));
        }
        if let Some(temp) = self.temperature {
            span.set_attribute(KeyValue::new(GEN_AI_REQUEST_TEMPERATURE, temp as f64));
        }
    }
}

impl RecordSpan for CompletionResponse {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new(GEN_AI_RESPONSE_MODEL, self.model.clone()));
        span.set_attribute(KeyValue::new(GEN_AI_RESPONSE_ID, self.id.clone()));

        self.usage.record_span(span);

        for choice in &self.choices {
            span.set_attribute(KeyValue::new(
                format!("gen_ai.completion.{}.role", choice.index),
                "assistant".to_string(),
            ));
            span.set_attribute(KeyValue::new(
                format!("gen_ai.completion.{}.content", choice.index),
                crate::redact::redact(&choice.text),
            ));
            span.set_attribute(KeyValue::new(
                format!("gen_ai.completion.{}.finish_reason", choice.index),
                choice.finish_reason.clone().unwrap_or_default(),
            ));
        }
    }
}

impl RecordSpan for EmbeddingsRequest {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new("llm.request.type", "embeddings"));
        span.set_attribute(KeyValue::new(GEN_AI_REQUEST_MODEL, self.model.clone()));

        if get_trace_content_enabled() {
            match &self.input {
                EmbeddingsInput::Single(text) => {
                    span.set_attribute(KeyValue::new(
                        "llm.prompt.0.content",
                        crate::redact::redact(text),
                    ));
                }
                EmbeddingsInput::Multiple(texts) => {
                    for (i, text) in texts.iter().enumerate() {
                        span.set_attribute(KeyValue::new(
                            format!("llm.prompt.{i}.role"),
                            "user".to_string(),
                        ));
                        span.set_attribute(KeyValue::new(
                            format!("llm.prompt.{i}.content"),
                            crate::redact::redact(text),
                        ));
                    }
                }
                EmbeddingsInput::SingleTokenIds(token_ids) => {
                    span.set_attribute(KeyValue::new(
                        "llm.prompt.0.content",
                        format!("{token_ids:?}"),
                    ));
                }
                EmbeddingsInput::MultipleTokenIds(token_ids) => {
                    for (i, token_ids) in token_ids.iter().enumerate() {
                        span.set_attribute(KeyValue::new(
                            format!("llm.prompt.{i}.role"),
                            "user".to_string(),
                        ));
                        span.set_attribute(KeyValue::new(
                            format!("llm.prompt.{i}.content"),
                            format!("{token_ids:?}"),
                        ));
                    }
                }
            }
        }
    }
}
impl RecordSpan for EmbeddingsResponse {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new(GEN_AI_RESPONSE_MODEL, self.model.clone()));

        self.usage.record_span(span);
    }
}

impl RecordSpan for Usage {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new(
            "gen_ai.usage.prompt_tokens",
            self.prompt_tokens as i64,
        ));
        span.set_attribute(KeyValue::new(
            "gen_ai.usage.completion_tokens",
            self.completion_tokens as i64,
        ));
        span.set_attribute(KeyValue::new(
            "gen_ai.usage.total_tokens",
            self.total_tokens as i64,
        ));
    }
}

/// One attribute of a streamed span, typed so the span gets an integer where it should (a
/// stringified number is not queryable in a trace backend).
#[derive(Debug, Clone, PartialEq)]
pub enum StreamAttribute {
    Text(&'static str, String),
    Int(&'static str, i64),
    Double(&'static str, f64),
    Bool(&'static str, bool),
}

/// The spend meter counts whole cents; the trace ledger reads USD. One conversion, here,
/// from the same number the span records as cents: `usd = cents / 100`, exact for every
/// cents value below 2^53, and documented to 8 decimal places (0.00000001 USD) so a reader
/// does not infer more precision than the meter has.
pub fn cents_to_usd(cost_cents: u64) -> f64 {
    cost_cents as f64 / 100.0
}

/// The cost attributes every serving span carries, streamed or not: the tenant and lane the
/// spend is charged to, and the cost carried twice from one number - the meter's integer
/// `cost_estimate_cents` and the `cost_usd` the trace ledger normaliser reads. The ledger is a
/// reader of what was emitted, so the conversion lives here and nowhere else.
pub fn usage_attributes(tenant: &str, lane: Option<&str>, cost_cents: u64) -> Vec<StreamAttribute> {
    let mut attributes = vec![StreamAttribute::Text("webfold.tenant", tenant.to_string())];
    if let Some(lane) = lane {
        attributes.push(StreamAttribute::Text("webfold.lane", lane.to_string()));
    }
    attributes.push(StreamAttribute::Int(
        "gen_ai.usage.cost_estimate_cents",
        cost_cents as i64,
    ));
    attributes.push(StreamAttribute::Double(
        "gen_ai.usage.cost_usd",
        cents_to_usd(cost_cents),
    ));
    attributes
}

/// The attributes the streamed spend path adds to the span: the shared cost attributes plus
/// the streamed marker.
pub fn stream_attributes(
    tenant: &str,
    lane: Option<&str>,
    cost_cents: u64,
) -> Vec<StreamAttribute> {
    let mut attributes = usage_attributes(tenant, lane, cost_cents);
    attributes.push(StreamAttribute::Bool("gen_ai.usage.streamed", true));
    attributes
}

/// The attributes a non-streamed serving span carries: the same cost attributes as the
/// streamed path, from the same rated event, without the streamed marker.
pub fn completion_attributes(
    tenant: &str,
    lane: Option<&str>,
    cost_cents: u64,
) -> Vec<StreamAttribute> {
    usage_attributes(tenant, lane, cost_cents)
}

impl RecordSpan for EmbeddingUsage {
    fn record_span(&self, span: &mut BoxedSpan) {
        span.set_attribute(KeyValue::new(
            "gen_ai.usage.prompt_tokens",
            self.prompt_tokens.unwrap_or(0) as i64,
        ));
        span.set_attribute(KeyValue::new(
            "gen_ai.usage.total_tokens",
            self.total_tokens.unwrap_or(0) as i64,
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::provider::get_vendor_name;
    use crate::types::ProviderType;

    #[test]
    fn test_get_vendor_name_mappings() {
        // Test all provider type mappings to standardized vendor names
        assert_eq!(get_vendor_name(&ProviderType::OpenAI), "openai");
        assert_eq!(get_vendor_name(&ProviderType::Azure), "Azure");
        assert_eq!(get_vendor_name(&ProviderType::Anthropic), "Anthropic");
        assert_eq!(get_vendor_name(&ProviderType::Bedrock), "AWS");
        assert_eq!(get_vendor_name(&ProviderType::VertexAI), "Google");
    }

    #[test]
    fn test_set_vendor_method_exists() {
        // Test that set_vendor method compiles and can be called
        // This ensures the method signature is correct
        let mut tracer = OtelTracer {
            span: opentelemetry::global::tracer("test").start("test"),
            accumulated_completion: None,
        };

        // Call set_vendor with different vendor names - this tests the method exists and accepts strings
        tracer.set_vendor("OpenAI");
        tracer.set_vendor("Anthropic");
        tracer.set_vendor("Azure");
    }

    fn tracer() -> OtelTracer {
        OtelTracer {
            span: opentelemetry::global::tracer("test").start("test"),
            accumulated_completion: None,
        }
    }

    #[test]
    fn setting_the_usage_reaches_the_span_completion() {
        let mut tracer = tracer();
        // No accumulated completion yet: setting usage is a no-op, not a panic.
        tracer.set_usage(Usage::default());
        let chunk = ChatCompletionChunk {
            id: "c1".into(),
            choices: vec![],
            created: 0,
            model: String::new(),
            service_tier: None,
            system_fingerprint: None,
            usage: None,
        };
        tracer.log_chunk(&chunk);
        tracer.set_usage(Usage {
            prompt_tokens: 7,
            completion_tokens: 3,
            total_tokens: 10,
            ..Default::default()
        });
        assert_eq!(
            tracer
                .accumulated_completion
                .as_ref()
                .unwrap()
                .usage
                .total_tokens,
            10
        );
    }

    #[test]
    fn streamed_span_attributes_name_the_tenant_lane_and_cost() {
        assert_eq!(
            stream_attributes("acme", Some("eu-1"), 7),
            vec![
                StreamAttribute::Text("webfold.tenant", "acme".into()),
                StreamAttribute::Text("webfold.lane", "eu-1".into()),
                StreamAttribute::Int("gen_ai.usage.cost_estimate_cents", 7),
                StreamAttribute::Double("gen_ai.usage.cost_usd", 0.07),
                StreamAttribute::Bool("gen_ai.usage.streamed", true),
            ]
        );
        let no_lane = stream_attributes("acme", None, 0);
        assert!(
            !no_lane
                .iter()
                .any(|attribute| matches!(attribute, StreamAttribute::Text("webfold.lane", _))),
            "a request with no lane must not invent one: {no_lane:?}"
        );
    }

    /// The ledger normaliser reads `gen_ai.usage.cost_usd`; the meter writes cents. The span
    /// must carry both, and the USD value must be the cents value converted once - never an
    /// independent number that could disagree with the meter.
    #[test]
    fn streamed_span_carries_cost_usd_derived_from_the_same_cents() {
        for cents in [0u64, 1, 7, 100, 12_345] {
            let attributes = stream_attributes("acme", None, cents);
            let recorded_cents = attributes.iter().find_map(|attribute| match attribute {
                StreamAttribute::Int("gen_ai.usage.cost_estimate_cents", value) => Some(*value),
                _ => None,
            });
            let recorded_usd = attributes.iter().find_map(|attribute| match attribute {
                StreamAttribute::Double("gen_ai.usage.cost_usd", value) => Some(*value),
                _ => None,
            });
            assert_eq!(
                recorded_cents,
                Some(cents as i64),
                "cents missing at {cents}"
            );
            assert_eq!(
                recorded_usd,
                Some(cents as f64 / 100.0),
                "USD must be the one conversion of the same cents at {cents}"
            );
        }
        assert_eq!(cents_to_usd(123), 1.23);
    }

    /// The non-streamed span carries the same cost attributes as the streamed one - the same
    /// cents value and the same one conversion to USD - and only lacks the streamed marker.
    #[test]
    fn non_streamed_span_attributes_carry_the_same_cost_without_the_streamed_marker() {
        for cents in [0u64, 1, 7, 100, 12_345] {
            let streamed = stream_attributes("acme", Some("eu-1"), cents);
            let served = completion_attributes("acme", Some("eu-1"), cents);
            assert_eq!(
                served,
                streamed
                    .iter()
                    .filter(|attribute| !matches!(
                        attribute,
                        StreamAttribute::Bool("gen_ai.usage.streamed", _)
                    ))
                    .cloned()
                    .collect::<Vec<_>>(),
                "the non-streamed attributes are the streamed ones minus the marker at {cents}"
            );
            assert!(
                !served
                    .iter()
                    .any(|attribute| matches!(attribute, StreamAttribute::Bool(_, _))),
                "a non-streamed span must not claim to be streamed: {served:?}"
            );
        }
    }
}
