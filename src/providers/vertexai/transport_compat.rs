//! VertexAI HTTP client wrapper. Same pattern as the other provider
//! transport_compat modules: defaults to reqwest; `--features transport` swaps
//! to Ptyktos/transport.
//!
//! ## Auth boundary
//!
//! VertexAI has three auth modes:
//!
//! 1. **Test mode** (`use_test_auth: true`) — bearer = literal
//!    `test-token-for-vertex-ai`. Static.
//! 2. **Gemini Developer API** (`use_api_key: true`) — `x-goog-api-key` header
//!    with the operator's API key. Static.
//! 3. **Service account** (the default) — `Bearer` token minted by
//!    `yup_oauth2` from the service-account JSON. Tokens are short-lived (typ.
//!    1 hour), so the wrapper takes a `token_mint` closure that the provider
//!    calls per request. The closure stays sync (yup_oauth2 mints inside it),
//!    matching the provider's existing pattern.
//!
//! `yup_oauth2` already has its own internal reqwest client — that's not under
//! ai-gateway's control. The phase 2.2-2.4 transport migration moves the
//! **inference** HTTP path (this wrapper) and leaves the OAuth token-mint path
//! untouched (a separate, isolated chat with Google's STS-like endpoint).
//!
//! ## What this slice ships
//!
//! Non-streaming chat (Gemini Developer API + Vertex AI service account) +
//! embeddings. Test mode uses the same wrapper. Streaming chat stays on
//! reqwest + `reqwest_streams::JsonArrayStream` — that's the next slice.

#[cfg(not(feature = "transport"))]
pub use self::reqwest_impl::VertexAIHttp;

#[cfg(feature = "transport")]
pub use self::transport_impl::VertexAIHttp;

#[derive(Debug)]
pub struct VertexAIReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Bearer-token strategy the wrapper applies per request. Pulled out so the
/// provider passes one enum rather than three optional fields.
#[derive(Clone)]
pub enum VertexAuth {
    /// `use_test_auth: true` → bearer is the literal test token.
    TestToken,
    /// `use_api_key: true` → `x-goog-api-key` header with the API key.
    ApiKey(String),
    /// Service account → mint via `yup_oauth2` (sync closure).
    OAuth(std::sync::Arc<dyn Fn() -> Result<String, String> + Send + Sync>),
}

#[cfg(not(feature = "transport"))]
mod reqwest_impl {
    use super::{VertexAIReply, VertexAuth};
    use reqwest::Client;

    #[derive(Clone)]
    pub struct VertexAIHttp {
        pub client: Client,
        pub auth: VertexAuth,
    }

    impl VertexAIHttp {
        pub fn new(auth: VertexAuth) -> Self {
            Self::new_with_client(Client::new(), auth)
        }

        pub fn new_with_client(client: Client, auth: VertexAuth) -> Self {
            Self { client, auth }
        }

        pub async fn post<T: serde::Serialize>(
            &self,
            url: &str,
            body: &T,
        ) -> Result<VertexAIReply, String> {
            let mut req = self.client.post(url);
            req = match &self.auth {
                VertexAuth::TestToken => req.bearer_auth("test-token-for-vertex-ai"),
                VertexAuth::ApiKey(k) => req.header("x-goog-api-key", k),
                VertexAuth::OAuth(mint) => {
                    let token = mint().map_err(|e| e)?;
                    req.bearer_auth(token)
                }
            };
            let resp = req.json(body).send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            Ok(VertexAIReply { status, body })
        }

        /// Streaming path stays on reqwest so `reqwest_streams::JsonArrayStream`
        /// continues to work. Used by the chat_completions SSE branch.
        pub fn streaming_client(&self) -> Client {
            self.client.clone()
        }

        pub fn client(&self) -> Client {
            self.client.clone()
        }
    }
}

#[cfg(feature = "transport")]
mod transport_impl {
    use super::{VertexAIReply, VertexAuth};
    use std::str::FromStr;
    use transport::http_types::{HeaderName, HeaderValue};

    #[derive(Clone)]
    pub struct VertexAIHttp {
        pub client: transport::http_client::Client,
        pub auth: VertexAuth,
        /// Streaming chat keeps a separate reqwest client because
        /// `reqwest_streams::JsonArrayStream` is reqwest-specific.
        /// Phase 4.2 slice 4/2 will move SSE → transport's `StreamingResponse`.
        stream_client: reqwest::Client,
    }

    impl VertexAIHttp {
        pub fn new(auth: VertexAuth) -> Self {
            Self::new_with_client(transport::http_client::Client::new(), auth)
        }

        pub fn new_with_client(client: transport::http_client::Client, auth: VertexAuth) -> Self {
            Self {
                client,
                auth,
                stream_client: reqwest::Client::new(),
            }
        }

        pub async fn post<T: serde::Serialize>(
            &self,
            url: &str,
            body: &T,
        ) -> Result<VertexAIReply, String> {
            // Resolve the bearer/header per request — same `match` shape as reqwest path.
            let bearer = match &self.auth {
                VertexAuth::TestToken => {
                    Some(("authorization", "test-token-for-vertex-ai".to_string()))
                }
                VertexAuth::ApiKey(_) => None, // header attached below
                VertexAuth::OAuth(mint) => {
                    let token = mint().map_err(|e| e)?;
                    Some(("authorization", format!("Bearer {}", token)))
                }
            };
            let bytes = serde_json::to_vec(body).expect("serialize request body");
            let mut builder = self.client.post(url);
            // Headers can't be attached by-value on transport's RequestBuilder
            // after a redirect, so build the request through a series of
            // `.header(name, value)` calls — same shape as the reqwest branch.
            use transport::http_client::RequestBuilder;
            let mut req = self.client.post(url);
            if let Some((name, value)) = &bearer {
                req = req.header(
                    HeaderName::from_static(name),
                    HeaderValue::from_str(value).expect("ascii value"),
                );
            }
            if let VertexAuth::ApiKey(api_key) = &self.auth {
                req = req.header(
                    HeaderName::from_static("x-goog-api-key"),
                    HeaderValue::from_str(api_key).expect("ascii api key"),
                );
            }
            req = req.header(
                HeaderName::from_static("content-type"),
                HeaderValue::from_static("application/json"),
            );
            let req: RequestBuilder = req.body(bytes);
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await;
            Ok(VertexAIReply { status, body })
        }

        pub fn streaming_client(&self) -> reqwest::Client {
            self.stream_client.clone()
        }

        pub fn client(&self) -> transport::http_client::Client {
            self.client.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_client_carries_test_auth() {
        let http = VertexAIHttp::new(VertexAuth::TestToken);
        match http.auth {
            VertexAuth::TestToken => {}
            _ => panic!("expected TestToken"),
        }
    }

    #[test]
    fn http_client_carries_api_key() {
        let http = VertexAIHttp::new(VertexAuth::ApiKey("k".into()));
        match http.auth {
            VertexAuth::ApiKey(s) if s == "k" => {}
            _ => panic!("expected ApiKey(k)"),
        }
    }

    #[test]
    fn http_client_carries_oauth_closure() {
        let http = VertexAIHttp::new(VertexAuth::OAuth(std::sync::Arc::new(
            || Ok("token".into()),
        )));
        match http.auth {
            VertexAuth::OAuth(m) => assert_eq!(m().unwrap(), "token"),
            _ => panic!("expected OAuth closure"),
        }
    }
}
