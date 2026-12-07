use crate::anthropic::AnthropicMessageRequest;
use crate::auth::SharedAuthProvider;
use crate::common::ResponseStream;
use crate::endpoint::session::EndpointSession;
use crate::error::ApiError;
use crate::provider::Provider;
use crate::sse::anthropic::spawn_anthropic_response_stream;
use crate::telemetry::SseTelemetry;
use codex_client::EncodedJsonBody;
use codex_client::HttpTransport;
use codex_client::RequestCompression;
use codex_client::RequestTelemetry;
use http::HeaderMap;
use http::HeaderValue;
use http::Method;
use std::sync::Arc;
use url::Url;

pub struct AnthropicMessagesClient<T: HttpTransport> {
    session: EndpointSession<T>,
    sse_telemetry: Option<Arc<dyn SseTelemetry>>,
}

impl<T: HttpTransport> AnthropicMessagesClient<T> {
    pub fn new(transport: T, provider: Provider, auth: SharedAuthProvider) -> Self {
        Self {
            session: EndpointSession::new(transport, provider, auth),
            sse_telemetry: None,
        }
    }

    pub fn with_telemetry(
        self,
        request: Option<Arc<dyn RequestTelemetry>>,
        sse: Option<Arc<dyn SseTelemetry>>,
    ) -> Self {
        Self {
            session: self.session.with_request_telemetry(request),
            sse_telemetry: sse,
        }
    }

    pub async fn stream_request_with_observer(
        &self,
        request: AnthropicMessageRequest,
        on_encoded: impl FnOnce(&bytes::Bytes),
    ) -> Result<ResponseStream, ApiError> {
        let path = messages_request_path(&self.session.provider().base_url)?;
        let body = EncodedJsonBody::encode(&request)
            .map_err(|err| ApiError::Stream(format!("failed to encode Messages request: {err}")))?;
        on_encoded(body.shared_bytes());
        let stream = self
            .session
            .stream_encoded_json_with(Method::POST, path, HeaderMap::new(), Some(body), |req| {
                req.headers.remove("originator");
                req.headers.insert(
                    http::header::ACCEPT,
                    HeaderValue::from_static("text/event-stream"),
                );
                req.headers
                    .entry("anthropic-version")
                    .or_insert(HeaderValue::from_static("2023-06-01"));
                req.compression = RequestCompression::None;
            })
            .await?;
        Ok(spawn_anthropic_response_stream(
            stream,
            self.session.provider().stream_idle_timeout,
            self.sse_telemetry.clone(),
        ))
    }
}

pub fn messages_request_path(base_url: &str) -> Result<&'static str, ApiError> {
    let url = Url::parse(base_url)
        .map_err(|_| ApiError::Stream("invalid Messages base URL".to_string()))?;
    let path = url.path().trim_end_matches('/');
    if path.ends_with("/v1/messages") {
        return Ok("");
    }
    if path.ends_with("/v1") {
        return Ok("messages");
    }
    Ok("v1/messages")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_endpoint_respects_existing_version_and_gateway_prefix() {
        for (url, expected_path) in [
            ("https://api.example.test", "v1/messages"),
            ("https://api.example.test/anthropic", "v1/messages"),
            ("https://api.example.test/anthropic/v1/", "messages"),
            ("https://api.example.test/anthropic/v1/messages", ""),
        ] {
            assert_eq!(
                messages_request_path(url).expect("valid base URL"),
                expected_path
            );
        }
        assert!(messages_request_path("invalid").is_err());
    }
}
