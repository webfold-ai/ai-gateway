//! The decider arm: an `autofold::AutoUnit` behind the same OpenAI route as a model.
//!
//! No arithmetic of its own. Training is `AutoUnit::distill` over witnesses read from the path in
//! `DECIDER_EXAMPLES` (JSONL: `{"text": "...", "class": "label"}`); the decision is
//! `AutoUnit::decide`, which returns `Decision::FastPath { class, proba }` or `Decision::Deopt`.
//! `FastPath` answers with the class label and `finish_reason = "stop"`; `Deopt` answers with an
//! empty completion and `finish_reason = "escalate"`, so a caller (or the gateway's own metrics)
//! can see the arm declined **without the response shape changing**. That is the whole point of
//! putting a decider behind an OpenAI route: the client does not need to know which arm ran.
//!
//! Why `autofold` and not `verdict`: `verdict::Engine<T>` requires `T: verdict::Choice`, a
//! **compile-time** enum, so a label set discovered from a file can never be its `T`.
//! `AutoUnit` is non-generic over classes - `Witness { text, class: usize }` - which is what a
//! file-trained arm needs.
//!
//! Deliberately absent: hashing (`guardfold::Sketch`), admission (`guardfold::Guard`) - both are
//! inside `AutoUnit` already, via its `guard` - and any fold/solve (the core).

use std::sync::Arc;

use async_trait::async_trait;
use axum::http::StatusCode;

use crate::config::models::{ModelConfig, Provider as ProviderConfig};
use crate::models::chat::{
    ChatCompletion, ChatCompletionChoice, ChatCompletionRequest, ChatCompletionResponse,
};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::content::ChatCompletionMessage;
use crate::models::content::ChatMessageContent;
use crate::models::embeddings::{EmbeddingsRequest, EmbeddingsResponse};
use crate::models::usage::Usage;
use crate::providers::provider::Provider;
use crate::types::ProviderType;

/// Where the witnesses live. A path, so a stage is a file and not a rebuild.
pub const EXAMPLES_ENV: &str = "DECIDER_EXAMPLES";
/// Where an `escalate` goes. The full chat-completions URL of the arm that should serve what this
/// decider declines; absent, an escalate is returned to the caller rather than silently dropped.
pub const ESCALATE_ENV: &str = "DECIDER_ESCALATE_URL";
/// The feature budget the distilled unit is given. Small on purpose: a decider is an arm, not a
/// model, and this is the knob that says so.
pub const BUCKETS_ENV: &str = "DECIDER_BUCKETS";
const DEFAULT_BUCKETS: usize = 4096;

pub struct DeciderProvider {
    key: String,
    unit: Option<Arc<autofold::AutoUnit>>,
    labels: Vec<String>,
    witnesses: usize,
    holdout: Option<f64>,
    /// The escalate arm, when one is configured. `guardfold::switchyard` decides whether it can
    /// hold the request; this provider only forwards.
    escalator: Option<guardfold::switchyard::Switchyard>,
}

/// Read `{"text","class"}` lines into witnesses, assigning a class index per distinct label in
/// first-seen order. A malformed line is skipped; an absent file leaves the arm untrained, which
/// answers `escalate` for everything rather than pretending to decide.
fn load() -> (Option<autofold::AutoUnit>, Vec<String>, usize) {
    let Ok(path) = std::env::var(EXAMPLES_ENV) else {
        return (None, Vec::new(), 0);
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (None, Vec::new(), 0);
    };
    let mut labels: Vec<String> = Vec::new();
    let mut witnesses = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let (Some(t), Some(c)) = (
            v.get("text").and_then(|s| s.as_str()),
            v.get("class").and_then(|s| s.as_str()),
        ) else {
            continue;
        };
        let class = labels.iter().position(|l| l == c).unwrap_or_else(|| {
            labels.push(c.to_string());
            labels.len() - 1
        });
        witnesses.push(autofold::Witness {
            text: t.to_string(),
            class,
        });
    }
    let n = witnesses.len();
    let buckets = std::env::var(BUCKETS_ENV)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_BUCKETS);
    let cfg = autofold::DistillConfig {
        n_buckets: buckets,
        ..Default::default()
    };
    match autofold::AutoUnit::distill(&witnesses, &cfg) {
        Ok(unit) => (Some(unit), labels, n),
        Err(_) => (None, labels, 0),
    }
}

fn completion(key: &str, text: String, finish: &str, prompt_tokens: u32) -> ChatCompletionResponse {
    let completion_tokens = (text.split_whitespace().count() as u32).max(1);
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    ChatCompletionResponse::NonStream(ChatCompletion {
        id: format!("decider-{now_ms}"),
        object: Some("chat.completion".to_string()),
        created: Some((now_ms / 1000) as u64),
        model: key.to_string(),
        choices: vec![ChatCompletionChoice {
            index: 0,
            message: ChatCompletionMessage {
                role: "assistant".to_string(),
                content: Some(ChatMessageContent::String(text)),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                refusal: None,
            },
            finish_reason: Some(finish.to_string()),
            logprobs: None,
        }],
        usage: Usage {
            prompt_tokens,
            completion_tokens,
            total_tokens: prompt_tokens + completion_tokens,
            completion_tokens_details: None,
            prompt_tokens_details: None,
        },
        system_fingerprint: Some("decider".to_string()),
    })
}

impl DeciderProvider {
    /// Where an escalated request should go, per `switchyard`. `None` means "no arm can hold it",
    /// with the reason attached so the caller is not told a bland "escalate" when the truth is
    /// "refused".
    fn escalate_to(&self, prompt: &str, tokens: u32) -> Option<String> {
        let yard = self.escalator.as_ref()?;
        let need = guardfold::switchyard::Need::new(prompt, tokens);
        match yard.route(&need) {
            guardfold::switchyard::Destination::Model { endpoint, why } => {
                tracing::info!(target: "decider", arm = %endpoint.name, why, "escalating");
                Some(endpoint.url.clone())
            }
            guardfold::switchyard::Destination::Refused { reason } => {
                tracing::warn!(target: "decider", %reason, "escalate refused by the switchyard");
                None
            }
        }
    }

    fn decide_text(&self, prompt: &str) -> (String, &'static str) {
        let Some(unit) = self.unit.as_ref() else {
            return (String::new(), "escalate");
        };
        match unit.decide(prompt) {
            autofold::Decision::FastPath { class, .. } => {
                (self.labels.get(class).cloned().unwrap_or_default(), "stop")
            }
            autofold::Decision::Deopt => (String::new(), "escalate"),
            // autofold 0.1.1 widened `Decision` with TypeSafe's Score and Noul reads, which only
            // `decide_score`/`decide_noul` produce; `decide` above yields the two arms above.
            // Should one ever arrive here, escalate: the decider never guesses (same as `Deopt`).
            autofold::Decision::Score { .. } | autofold::Decision::Noul { .. } => {
                tracing::debug!(target: "decider", "Score/Noul from decide(); escalating");
                (String::new(), "escalate")
            }
        }
    }
}

#[async_trait]
impl Provider for DeciderProvider {
    fn new(config: &ProviderConfig) -> Self
    where
        Self: Sized,
    {
        let (unit, labels, witnesses) = load();
        let holdout = unit.as_ref().and_then(|u| u.holdout_accuracy());
        let escalate_url = std::env::var(ESCALATE_ENV).ok().filter(|u| !u.is_empty());
        let escalator = escalate_url.as_ref().map(|url| {
            guardfold::switchyard::Switchyard::new(vec![guardfold::switchyard::Endpoint::new(
                "escalate",
                url,
                guardfold::switchyard::Tier::Frontier,
                32_768,
                true,
            )])
        });
        // A decider with no holdout number is one nobody has checked; say so at startup rather than
        // discover it from a bad answer in production.
        match holdout {
            Some(h) => tracing::info!(
                target: "decider",
                arm = %config.key,
                witnesses,
                classes = labels.len(),
                holdout = format_args!("{:.4}", h),
                escalate = escalate_url.is_some(),
                "decider arm ready"
            ),
            None => tracing::warn!(
                target: "decider",
                arm = %config.key,
                witnesses,
                classes = labels.len(),
                escalate = escalate_url.is_some(),
                "decider arm has no holdout accuracy - it is untrained or too small to split; \
                 every request will escalate"
            ),
        }
        Self {
            key: config.key.clone(),
            unit: unit.map(Arc::new),
            labels,
            witnesses,
            holdout,
            escalator,
        }
    }

    fn key(&self) -> String {
        self.key.clone()
    }

    fn r#type(&self) -> ProviderType {
        ProviderType::Decider
    }

    async fn chat_completions(
        &self,
        payload: ChatCompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<ChatCompletionResponse, StatusCode> {
        let prompt = payload
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "user")
            .and_then(|m| match &m.content {
                Some(ChatMessageContent::String(t)) => Some(t.clone()),
                Some(ChatMessageContent::Array(parts)) => Some(
                    parts
                        .iter()
                        .map(|p| p.text.clone())
                        .collect::<Vec<_>>()
                        .join(" "),
                ),
                None => None,
            })
            .ok_or(StatusCode::BAD_REQUEST)?;
        let prompt_tokens = (prompt.split_whitespace().count() as u32).max(1);
        let (text, finish) = self.decide_text(&prompt);
        if finish != "escalate" {
            return Ok(completion(&self.key, text, finish, prompt_tokens));
        }
        // Escalate: the switchyard picks the arm, this provider forwards the request unchanged so
        // the client sees one OpenAI response whichever arm answered.
        if let Some(target) = self.escalate_to(&prompt, prompt_tokens) {
            let body = serde_json::json!({
                "model": _model_config.r#type,
                "messages": payload.messages,
            });
            match reqwest::Client::new()
                .post(&target)
                .json(&body)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(parsed) = resp.json::<ChatCompletion>().await {
                        return Ok(ChatCompletionResponse::NonStream(parsed));
                    }
                }
                Ok(resp) => {
                    tracing::warn!(target: "decider", status = %resp.status(), "escalate arm refused")
                }
                Err(e) => tracing::warn!(target: "decider", error = %e, "escalate arm unreachable"),
            }
        }
        Ok(completion(&self.key, text, "escalate", prompt_tokens))
    }

    async fn completions(
        &self,
        _payload: CompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<CompletionResponse, StatusCode> {
        // A decider answers a classification, not a continuation.
        Err(StatusCode::NOT_IMPLEMENTED)
    }

    async fn embeddings(
        &self,
        _payload: EmbeddingsRequest,
        _model_config: &ModelConfig,
    ) -> Result<EmbeddingsResponse, StatusCode> {
        Err(StatusCode::NOT_IMPLEMENTED)
    }

    fn training_status(&self) -> Option<(usize, Option<f64>)> {
        Some(self.trained())
    }
}

impl DeciderProvider {
    /// Witnesses the unit was distilled from, and its holdout accuracy if it has one. For the
    /// operator: a decider with no holdout number is a decider nobody has checked.
    pub fn trained(&self) -> (usize, Option<f64>) {
        (self.witnesses, self.holdout)
    }
}

#[cfg(test)]
mod tests {
    use crate::state::AppState;
    use crate::types::{GatewayConfig, Provider, ProviderType};
    use std::collections::HashMap;

    #[test]
    fn app_state_publishes_decider_trained_metrics() {
        let config = GatewayConfig {
            api_keys: vec![],
            general: None,
            providers: vec![Provider {
                key: "decider-arm".to_string(),
                r#type: ProviderType::Decider,
                api_key: String::new(),
                params: HashMap::new(),
            }],
            models: vec![],
            pipelines: vec![],
        };
        let state = AppState::new(config).expect("app state");
        let rendered = state.app_metrics.render();
        assert!(
            rendered.contains("ptyktos_decider_witnesses{provider=\"decider-arm\"} "),
            "expected witnesses gauge in /metrics registry; got:\n{rendered}"
        );
        assert!(
            rendered.contains("ptyktos_decider_trained{provider=\"decider-arm\"} "),
            "expected trained gauge in /metrics registry; got:\n{rendered}"
        );
    }
}
