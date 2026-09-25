//! OpenAI HTTP client wrapper. Same pattern as the Anthropic transport_compat:
//! defaults to reqwest; `--features transport` swaps to Ptyktos/transport.
//!
//! Mirrors `super::provider::OpenAIProvider`'s chat completion POST shape — the
//! provider's call site consumes `OpenAIReply { status, body }` and parses the
//! JSON itself.

#[cfg(not(feature = "transport"))]
pub use self::reqwest_impl::OpenAIHttp;

#[cfg(feature = "transport")]
pub use self::transport_impl::OpenAIHttp;

#[derive(Debug)]
pub struct OpenAIReply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[cfg(not(feature = "transport"))]
mod reqwest_impl {
    use super::OpenAIReply;
    use reqwest::Client;

    #[derive(Clone)]
    pub struct OpenAIHttp {
        pub client: Client,
        pub api_key: String,
        pub base_url: String,
    }

    impl OpenAIHttp {
        pub fn new(api_key: String, base_url: String) -> Self {
            Self {
                client: Client::new(),
                api_key,
                base_url,
            }
        }

        pub async fn post_chat_completions<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            self.post_endpoint("/chat/completions", body).await
        }

        pub async fn post_embeddings<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            self.post_endpoint("/embeddings", body).await
        }

        pub async fn post_completions<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            self.post_endpoint("/completions", body).await
        }

        async fn post_endpoint<T: serde::Serialize>(
            &self,
            path: &str,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            let resp = self
                .client
                .post(format!("{}{path}", self.base_url))
                .header("Authorization", format!("Bearer {}", self.api_key))
                .json(body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            Ok(OpenAIReply { status, body })
        }
    }
}

#[cfg(feature = "transport")]
mod transport_impl {
    use super::OpenAIReply;
    use std::str::FromStr;
    use transport::http_types::{HeaderName, HeaderValue};

    #[derive(Clone)]
    pub struct OpenAIHttp {
        pub client: transport::http_client::Client,
        pub api_key: String,
        pub base_url: String,
    }

    impl OpenAIHttp {
        pub fn new(api_key: String, base_url: String) -> Self {
            Self {
                client: transport::http_client::Client::new(),
                api_key,
                base_url,
            }
        }

        pub async fn post_chat_completions<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            self.post_endpoint("/chat/completions", body).await
        }

        pub async fn post_embeddings<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            self.post_endpoint("/embeddings", body).await
        }

        pub async fn post_completions<T: serde::Serialize>(
            &self,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            self.post_endpoint("/completions", body).await
        }

        async fn post_endpoint<T: serde::Serialize>(
            &self,
            path: &str,
            body: &T,
        ) -> Result<OpenAIReply, String> {
            let bearer = format!("Bearer {}", self.api_key);
            let bytes = serde_json::to_vec(body).expect("serialize request body");
            let req = self
                .client
                .post(format!("{}{path}", self.base_url))
                .header(
                    HeaderName::from_static("authorization"),
                    HeaderValue::from_str(&bearer).expect("ascii bearer"),
                )
                .header(
                    HeaderName::from_static("content-type"),
                    HeaderValue::from_static("application/json"),
                )
                .body(bytes);
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await;
            Ok(OpenAIReply { status, body })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_client_carries_api_key_and_base_url() {
        let http = OpenAIHttp::new("test-key".into(), "https://api.openai.com/v1".into());
        assert_eq!(http.api_key, "test-key");
        assert_eq!(http.base_url, "https://api.openai.com/v1");
    }
}
