//! Anthropic HTTP client wrapper. Defaults to reqwest (the production
//! path today); the `--features transport` Cargo feature gates a parallel
//! Ptyktos/transport-backed client. The two share the same surface so
//! callers can switch at compile time without touching the handler.
//!
//! The shared return type is [`AnthropicReply`], which carries the status
//! and the response body bytes. status-mapping and JSON parsing happen
//! at the call site on `Vec<u8>`, identical for both backends.

#[cfg(not(feature = "transport"))]
pub use self::reqwest_impl::AnthropicHttp;

#[cfg(feature = "transport")]
pub use self::transport_impl::AnthropicHttp;

/// One response, normalized across backends. `status` is the wire status
/// (200 = success); `body` is the response payload as bytes; the JSON parse
/// happens at the call site because both backends support `Vec<u8>`
/// directly without API differences.
#[derive(Debug)]
pub struct AnthropicReply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[cfg(not(feature = "transport"))]
mod reqwest_impl {
    use super::AnthropicReply;
    use reqwest::Client;

    #[derive(Clone)]
    pub struct AnthropicHttp {
        pub client: Client,
        pub api_key: String,
        pub version: String,
        pub base_url: String,
    }

    impl AnthropicHttp {
        pub fn new(api_key: String, base_url: String) -> Self {
            Self {
                client: Client::new(),
                api_key,
                version: "2023-06-01".into(),
                base_url,
            }
        }

        pub async fn post_messages<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<AnthropicReply, String> {
            let resp = self
                .client
                .post(format!("{}/messages", self.base_url))
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", &self.version)
                .json(body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            Ok(AnthropicReply { status, body })
        }
    }
}

#[cfg(feature = "transport")]
mod transport_impl {
    use super::AnthropicReply;
    use transport::http_types::{HeaderName, HeaderValue};

    #[derive(Clone)]
    pub struct AnthropicHttp {
        pub client: transport::http_client::Client,
        pub api_key: String,
        pub version: String,
        pub base_url: String,
    }

    impl AnthropicHttp {
        pub fn new(api_key: String, base_url: String) -> Self {
            Self {
                client: transport::http_client::Client::new(),
                api_key,
                version: "2023-06-01".into(),
                base_url,
            }
        }

        pub async fn post_messages<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<AnthropicReply, String> {
            let bytes = serde_json::to_vec(body).expect("serialize request body");
            let req = self
                .client
                .post(format!("{}/messages", self.base_url))
                .header(HeaderName::from_static("x-api-key"), self.api_key.as_str())
                .header(
                    HeaderName::from_static("anthropic-version"),
                    self.version.as_str(),
                )
                .header(
                    HeaderName::from_static("content-type"),
                    HeaderValue::from_static("application/json"),
                )
                .body(bytes);
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await;
            Ok(AnthropicReply { status, body })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_client_carries_api_key_and_version() {
        // Compile-time + runtime check: `AnthropicHttp` resolves through
        // the impl that the active feature picks, and the constructor
        // propagates the api key + Anthropic version.
        let http = AnthropicHttp::new("test-key".into(), "https://api.anthropic.com/v1".into());
        assert_eq!(http.version, "2023-06-01");
        assert_eq!(http.api_key, "test-key");
        assert_eq!(http.base_url, "https://api.anthropic.com/v1");
    }

    #[test]
    fn anthropic_reply_default_status_ok() {
        let reply = AnthropicReply {
            status: 200,
            body: b"{}".to_vec(),
        };
        assert_eq!(reply.status, 200);
        assert_eq!(reply.body, b"{}");
    }
}
