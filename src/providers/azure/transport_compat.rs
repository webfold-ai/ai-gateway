//! Azure OpenAI HTTP client wrapper. Same pattern as `anthropic/transport_compat`:
//! defaults to reqwest; `--features transport` swaps to Ptyktos/transport.
//!
//! Azure URLs are parameterized per request (the deployment id, the api-version
//! query string are baked into the URL), so the wrapper takes a `url_for(path)`
//! closure rather than a `base_url` field. The provider passes one closure.

#[cfg(not(feature = "transport"))]
pub use self::reqwest_impl::AzureHttp;

#[cfg(feature = "transport")]
pub use self::transport_impl::AzureHttp;

#[derive(Debug)]
pub struct AzureReply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[cfg(not(feature = "transport"))]
mod reqwest_impl {
    use super::AzureReply;
    use reqwest::Client;

    #[derive(Clone)]
    pub struct AzureHttp {
        pub client: Client,
        pub api_key: String,
        pub url_for: std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>,
    }

    impl AzureHttp {
        pub fn new<F>(api_key: String, url_for: F) -> Self
        where
            F: Fn(&str) -> String + Send + Sync + 'static,
        {
            Self {
                client: Client::new(),
                api_key,
                url_for: std::sync::Arc::new(url_for),
            }
        }

        pub async fn post<T: serde::Serialize>(
            &self,
            path: &str,
            body: &T,
        ) -> Result<AzureReply, String> {
            let resp = self
                .client
                .post((self.url_for)(path))
                .header("api-key", &self.api_key)
                .json(body)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await.map_err(|e| e.to_string())?.to_vec();
            Ok(AzureReply { status, body })
        }
    }
}

#[cfg(feature = "transport")]
mod transport_impl {
    use super::AzureReply;
    use std::str::FromStr;
    use transport::http_types::{HeaderName, HeaderValue};

    #[derive(Clone)]
    pub struct AzureHttp {
        pub client: transport::http_client::Client,
        pub api_key: String,
        pub url_for: std::sync::Arc<dyn Fn(&str) -> String + Send + Sync>,
    }

    impl AzureHttp {
        pub fn new<F>(api_key: String, url_for: F) -> Self
        where
            F: Fn(&str) -> String + Send + Sync + 'static,
        {
            Self {
                client: transport::http_client::Client::new(),
                api_key,
                url_for: std::sync::Arc::new(url_for),
            }
        }

        pub async fn post<T: serde::Serialize>(
            &self,
            path: &str,
            body: &T,
        ) -> Result<AzureReply, String> {
            let bytes = serde_json::to_vec(body).expect("serialize request body");
            let req = self
                .client
                .post((self.url_for)(path))
                .header(
                    HeaderName::from_static("api-key"),
                    HeaderValue::from_str(&self.api_key).expect("ascii key"),
                )
                .header(
                    HeaderName::from_static("content-type"),
                    HeaderValue::from_static("application/json"),
                )
                .body(bytes);
            let resp = req.send().await.map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            let body = resp.bytes().await;
            Ok(AzureReply { status, body })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_client_carries_api_key() {
        let http = AzureHttp::new("test-key".into(), |path| {
            format!("https://example.com/{}", path)
        });
        assert_eq!(http.api_key, "test-key");
        assert_eq!(
            (http.url_for)("/chat/completions"),
            "https://example.com//chat/completions"
        );
    }
}
