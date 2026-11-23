//! The gateway's HTTP stack, measured: axum today, servelet (the house stack) tomorrow.
//!
//! One handler shape, both stacks: a JSON body in, a JSON body out, a request header read, a
//! path parameter read and a shared state read. That is the shape of the gateway's chat route
//! (a `Json<ChatCompletionRequest>` in, a `Json<ChatCompletionResponse>` out, the API key from a
//! header, the model registry from the state).
//!
//! The measurement is in process - no socket, no TLS, no client - so it isolates the ROUTER AND
//! HANDLER PATH, which is what a stack swap actually changes. The wire (h1 framing, TLS,
//! keep-alive) is measured separately by the gateway's own harness.
//!
//! ```sh
//! cargo run --release
//! ```

use std::time::Instant;
use tower::ServiceExt;

const REQUESTS: usize = 20_000;
const ROUNDS: usize = 3;

#[derive(serde::Serialize, serde::Deserialize)]
struct In {
    model: String,
    messages: Vec<String>,
}

#[derive(serde::Serialize)]
struct Out {
    object: String,
    model: String,
    text: String,
}

fn body() -> Vec<u8> {
    serde_json::to_vec(&In {
        model: "gpt-4o".into(),
        messages: vec!["hello".into(), "world".into()],
    })
    .expect("body")
}

fn report(name: &str, samples: &mut [f64]) {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mean = samples.iter().sum::<f64>() / samples.len() as f64;
    let p50 = samples[samples.len() / 2];
    let p95 = samples[(samples.len() * 95 / 100).min(samples.len() - 1)];
    let p99 = samples[(samples.len() * 99 / 100).min(samples.len() - 1)];
    println!(
        "| {name} | {mean:.3} | {p50:.3} | {p95:.3} | {p99:.3} | {rps:.0} |",
        name = name,
        mean = mean,
        p50 = p50,
        p95 = p95,
        p99 = p99,
        rps = 1e6 / mean
    );
}

#[tokio::main]
async fn main() {
    let payload = body();

    // ---- axum: the gateway's stack today ----
    let shared = SharedState {
        registry: "model-registry".into(),
    };
    let axum_app = axum::Router::new()
        .route("/v1/chat/completions", axum::routing::post(chat))
        .route("/v1/models/{model}", axum::routing::get(models))
        .layer(axum::Extension(shared));
    let axum_req = || {
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-type", "application/json")
            .header("authorization", "Bearer sk-test")
            .body(axum::body::Body::from(payload.clone()))
            .expect("request")
    };

    // ---- servelet: the house stack ----
    let servelet_app = servelet_router::Router::new()
        .post("/v1/chat/completions", chat_servelet)
        .get("/v1/models/{model}", models_servelet)
        .with_state(SharedState {
            registry: "model-registry".into(),
        });

    println!("| stack | mean_us | p50_us | p95_us | p99_us | rps |");
    println!("|---|---|---|---|---|---|");

    for round in 0..ROUNDS {
        let mut axum_samples = Vec::with_capacity(REQUESTS);
        for _ in 0..REQUESTS {
            let req = axum_req();
            let t = Instant::now();
            let response = axum_app.clone().oneshot(req).await.expect("axum answers");
            let _ = response;
            axum_samples.push(t.elapsed().as_secs_f64() * 1e6);
        }
        report(&format!("axum round {round}"), &mut axum_samples);

        let mut servelet_samples = Vec::with_capacity(REQUESTS);
        for _ in 0..REQUESTS {
            let t = Instant::now();
            let response = servelet_app.handle(servelet_request(&payload)).await;
            let _ = response;
            servelet_samples.push(t.elapsed().as_secs_f64() * 1e6);
        }
        report(&format!("servelet round {round}"), &mut servelet_samples);
    }
}

#[derive(Clone)]
struct SharedState {
    registry: String,
}

async fn chat(
    axum::Extension(state): axum::Extension<SharedState>,
    headers: axum::http::HeaderMap,
    axum::Json(input): axum::Json<In>,
) -> axum::Json<Out> {
    let _ = headers.get("authorization");
    axum::Json(Out {
        object: "chat.completion".into(),
        model: input.model,
        text: state.registry.clone(),
    })
}

async fn models(axum::extract::Path(model): axum::extract::Path<String>) -> axum::Json<Out> {
    axum::Json(Out {
        object: "model".into(),
        model,
        text: String::new(),
    })
}

fn servelet_request(payload: &[u8]) -> servelet_core::Request {
    use servelet_core::{Method, Request, Uri};
    let mut req = Request::new(
        Method::POST,
        "/v1/chat/completions".parse::<Uri>().expect("uri"),
    );
    req.headers_mut().insert(
        "content-type",
        servelet_core::HeaderValue::from_static("application/json"),
    );
    req.headers_mut().insert(
        "authorization",
        servelet_core::HeaderValue::from_static("Bearer sk-test"),
    );
    req = req.with_body(payload.to_vec());
    req
}

async fn chat_servelet(req: servelet_core::Request) -> servelet_core::Response {
    use servelet_core::Response;
    let registry = req
        .extensions()
        .get::<SharedState>()
        .map(|s| s.registry.clone())
        .unwrap_or_default();
    let in_body: In = serde_json::from_slice(req.body()).unwrap_or(In {
        model: String::new(),
        messages: Vec::new(),
    });
    let out = Out {
        object: "chat.completion".into(),
        model: in_body.model,
        text: registry,
    };
    Response::new(
        servelet_core::StatusCode::OK,
        serde_json::to_vec(&out).unwrap_or_default(),
    )
}

async fn models_servelet(req: servelet_core::Request) -> servelet_core::Response {
    use servelet_core::Response;
    Response::new(
        servelet_core::StatusCode::OK,
        serde_json::to_vec(&Out {
            object: "model".into(),
            model: req.uri().path().to_string(),
            text: String::new(),
        })
        .unwrap_or_default(),
    )
}
