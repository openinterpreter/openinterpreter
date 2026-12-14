use crate::common::ResponseEvent;
use crate::common::ResponseStream;
use crate::error::ApiError;
use crate::telemetry::SseTelemetry;
use codex_client::ByteStream;
use codex_client::StreamResponse;
use codex_http_client::CodexHeaderMap;
use codex_protocol::ResponseItemId;
use codex_protocol::error::ResponseIncompleteError;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ReasoningItemContent;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio::time::timeout;
use tracing::debug;
use tracing::trace;

pub fn spawn_anthropic_response_stream(
    stream_response: StreamResponse,
    idle_timeout: Duration,
    telemetry: Option<Arc<dyn SseTelemetry>>,
) -> ResponseStream {
    let (tx_event, rx_event) = mpsc::channel::<Result<ResponseEvent, ApiError>>(1600);
    let upstream_request_id = CodexHeaderMap::from_http(&stream_response.headers)
        .preferred_request_id()
        .map(str::to_string);
    tokio::spawn(process_sse(
        stream_response.bytes,
        tx_event,
        idle_timeout,
        telemetry,
    ));
    ResponseStream {
        rx_event,
        upstream_request_id,
        routing_affinity: None,
        interrupt: None,
    }
}

#[derive(Debug, Default)]
struct AnthropicStreamState {
    message_id: Option<String>,
    server_model: Option<String>,
    input_tokens: i64,
    cache_creation_input_tokens: i64,
    cache_read_input_tokens: i64,
    output_tokens: i64,
    pending_blocks: BTreeMap<i64, PendingBlock>,
    // Keep stopped blocks in wire form until emitted. A missing argument can
    // be either a zero-argument call or a cut before the first input delta.
    completed_blocks: BTreeMap<i64, PendingBlock>,
    next_completed_block_index: i64,
}

#[derive(Debug)]
enum PendingBlock {
    Text {
        text: String,
    },
    Thinking {
        id: String,
        text: String,
        signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input_json: String,
    },
}

#[derive(Debug, Deserialize)]
struct AnthropicStreamEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    message: Option<AnthropicMessageEnvelope>,
    #[serde(default)]
    index: Option<i64>,
    #[serde(default)]
    content_block: Option<AnthropicContentBlockStart>,
    #[serde(default)]
    delta: Option<AnthropicDelta>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
    #[serde(default)]
    error: Option<AnthropicError>,
}

#[derive(Debug, Deserialize)]
struct AnthropicMessageEnvelope {
    id: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Debug, Deserialize)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: Option<i64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<i64>,
    #[serde(default)]
    cache_read_input_tokens: Option<i64>,
    #[serde(default)]
    output_tokens: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct AnthropicContentBlockStart {
    #[serde(rename = "type")]
    block_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct AnthropicDelta {
    // `message_delta` carries a delta without a type (only the stop reason).
    #[serde(default, rename = "type")]
    delta_type: String,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AnthropicError {
    #[serde(default)]
    message: Option<String>,
}

pub async fn process_sse(
    stream: ByteStream,
    tx_event: mpsc::Sender<Result<ResponseEvent, ApiError>>,
    idle_timeout: Duration,
    telemetry: Option<Arc<dyn SseTelemetry>>,
) {
    let mut stream = stream.eventsource();
    let mut state = AnthropicStreamState::default();

    loop {
        let start = Instant::now();
        let response = timeout(idle_timeout, stream.next()).await;
        if let Some(t) = telemetry.as_ref() {
            t.on_sse_poll(&response, start.elapsed());
        }
        let sse = match response {
            Ok(Some(Ok(sse))) => sse,
            Ok(Some(Err(err))) => {
                debug!("Anthropic SSE error: {err:#}");
                let _ = tx_event.send(Err(ApiError::Stream(err.to_string()))).await;
                return;
            }
            Ok(None) => {
                let _ = tx_event
                    .send(Err(ApiError::Stream(
                        "stream closed before message_stop".to_string(),
                    )))
                    .await;
                return;
            }
            Err(_) => {
                let _ = tx_event
                    .send(Err(ApiError::Stream(
                        "idle timeout waiting for Anthropic SSE".to_string(),
                    )))
                    .await;
                return;
            }
        };

        if sse.data.is_empty() {
            continue;
        }
        let event: AnthropicStreamEvent = match serde_json::from_str(&sse.data) {
            Ok(event) => event,
            Err(err) => {
                debug!(
                    "Failed to parse Anthropic SSE event at line {}, column {}",
                    err.line(),
                    err.column()
                );
                let _ = tx_event
                    .send(Err(ApiError::Stream("invalid Messages event".to_string())))
                    .await;
                return;
            }
        };

        match process_anthropic_event(event, &mut state, &tx_event).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(err) => {
                let _ = tx_event.send(Err(err)).await;
                return;
            }
        }
    }
}

async fn process_anthropic_event(
    event: AnthropicStreamEvent,
    state: &mut AnthropicStreamState,
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
) -> Result<bool, ApiError> {
    match event.kind.as_str() {
        "message_start" => {
            if let Some(message) = event.message {
                state.pending_blocks.clear();
                state.completed_blocks.clear();
                state.next_completed_block_index = 0;
                state.message_id = Some(message.id.clone());
                state.server_model = message.model.clone();
                update_usage(state, message.usage.as_ref());
                if let Some(model) = message.model
                    && tx_event
                        .send(Ok(ResponseEvent::ServerModel(model)))
                        .await
                        .is_err()
                {
                    return Ok(true);
                }
                if tx_event
                    .send(Ok(ResponseEvent::Created {
                        response_id: state.message_id.clone(),
                    }))
                    .await
                    .is_err()
                {
                    return Ok(true);
                }
            }
        }
        "content_block_start" => {
            let Some(index) = event.index else {
                return Ok(false);
            };
            let Some(block) = event.content_block else {
                return Ok(false);
            };
            match block.block_type.as_str() {
                "text" => {
                    state.pending_blocks.insert(
                        index,
                        PendingBlock::Text {
                            text: block.text.unwrap_or_default(),
                        },
                    );
                    if tx_event
                        .send(Ok(ResponseEvent::OutputItemAdded(ResponseItem::Message {
                            encrypted_content: None,
                            status: None,
                            id: None,
                            role: "assistant".to_string(),
                            content: vec![ContentItem::OutputText {
                                text: String::new(),
                                annotations: None,
                                logprobs: None,
                            }],
                            phase: None,
                            internal_chat_message_metadata_passthrough: None,
                        })))
                        .await
                        .is_err()
                    {
                        return Ok(true);
                    }
                }
                "thinking" => {
                    state.pending_blocks.insert(
                        index,
                        PendingBlock::Thinking {
                            id: format!("anthropic-thinking-{index}"),
                            text: block.thinking.unwrap_or_default(),
                            signature: block.signature,
                        },
                    );
                    if tx_event
                        .send(Ok(ResponseEvent::OutputItemAdded(
                            ResponseItem::Reasoning {
                                id: Some(ResponseItemId::from_server(format!(
                                    "anthropic-thinking-{index}"
                                ))),
                                summary: vec![],
                                content: Some(vec![ReasoningItemContent::ReasoningText {
                                    text: String::new(),
                                }]),
                                encrypted_content: None,
                                internal_chat_message_metadata_passthrough: None,
                            },
                        )))
                        .await
                        .is_err()
                    {
                        return Ok(true);
                    }
                }
                "tool_use" => {
                    let input_json = match block.input {
                        Some(Value::Object(ref input)) if input.is_empty() => String::new(),
                        Some(input) => serde_json::to_string(&input).map_err(|err| {
                            ApiError::Stream(format!("serialize tool input: {err}"))
                        })?,
                        None => String::new(),
                    };
                    state.pending_blocks.insert(
                        index,
                        PendingBlock::ToolUse {
                            id: block.id.unwrap_or_else(|| format!("toolu_{index}")),
                            name: block.name.unwrap_or_default(),
                            input_json,
                        },
                    );
                }
                _ => {}
            }
        }
        "content_block_delta" => {
            let Some(index) = event.index else {
                return Ok(false);
            };
            let Some(delta) = event.delta else {
                return Ok(false);
            };
            match state.pending_blocks.get_mut(&index) {
                Some(PendingBlock::Text { text }) if delta.delta_type == "text_delta" => {
                    let delta_text = delta.text.unwrap_or_default();
                    text.push_str(&delta_text);
                    if tx_event
                        .send(Ok(ResponseEvent::OutputTextDelta(delta_text)))
                        .await
                        .is_err()
                    {
                        return Ok(true);
                    }
                }
                Some(PendingBlock::Thinking {
                    text, signature, ..
                }) => match delta.delta_type.as_str() {
                    "thinking_delta" => {
                        let delta_text = delta.thinking.unwrap_or_default();
                        text.push_str(&delta_text);
                        if tx_event
                            .send(Ok(ResponseEvent::ReasoningContentDelta {
                                delta: delta_text,
                                content_index: 0,
                            }))
                            .await
                            .is_err()
                        {
                            return Ok(true);
                        }
                    }
                    "signature_delta" => {
                        *signature = delta.signature;
                    }
                    _ => {}
                },
                Some(PendingBlock::ToolUse { input_json, .. })
                    if delta.delta_type == "input_json_delta" =>
                {
                    input_json.push_str(delta.partial_json.as_deref().unwrap_or_default());
                }
                Some(PendingBlock::Text { .. } | PendingBlock::ToolUse { .. }) => {}
                None => {}
            }
        }
        "content_block_stop" => {
            let Some(index) = event.index else {
                return Ok(false);
            };
            let Some(block) = state.pending_blocks.remove(&index) else {
                return Ok(false);
            };
            state.completed_blocks.insert(index, block);
            if index == state.next_completed_block_index
                && flush_completed_blocks(state, tx_event, /*message_finished*/ false).await?
            {
                return Ok(true);
            }
        }
        "message_delta" => {
            update_usage(state, event.usage.as_ref());
            match event
                .delta
                .as_ref()
                .and_then(|delta| delta.stop_reason.as_deref())
            {
                Some("max_tokens") => return Err(output_limit_reached(state)),
                Some("model_context_window_exceeded") => {
                    return Err(ApiError::ContextWindowExceeded);
                }
                _ => {}
            }
        }
        "message_stop" => {
            if state.message_id.is_none()
                || !state.pending_blocks.is_empty()
                || state
                    .completed_blocks
                    .keys()
                    .copied()
                    .zip(state.next_completed_block_index..)
                    .any(|(actual, expected)| actual != expected)
            {
                return Err(ApiError::Stream(
                    "Messages stream ended with incomplete output".to_string(),
                ));
            }
            // Validate the entire deferred batch before sending any executable
            // call. A later malformed block must not release an earlier one.
            for block in state.completed_blocks.values() {
                if let PendingBlock::ToolUse { input_json, .. } = block
                    && !input_json.trim().is_empty()
                {
                    normalize_tool_arguments(input_json)?;
                }
            }
            if flush_completed_blocks(state, tx_event, /*message_finished*/ true).await? {
                return Ok(true);
            }
            let token_usage = build_token_usage(state);
            let response_id = state.message_id.clone().unwrap_or_default();
            let completed = ResponseEvent::Completed {
                response_id,
                token_usage,
                usage_metadata: None,
                engine_timing: None,
                reasoning_removals: None,
                end_turn: None,
            };
            let _ = tx_event.send(Ok(completed)).await;
            return Ok(true);
        }
        "error" => {
            let message = event
                .error
                .and_then(|error| error.message)
                .unwrap_or_else(|| "Anthropic stream error".to_string());
            if is_anthropic_context_window_error(&message) {
                return Err(ApiError::ContextWindowExceeded);
            }
            return Err(ApiError::Stream(message));
        }
        "ping" => {}
        _ => {
            trace!("unhandled Messages event");
        }
    }

    Ok(false)
}

async fn flush_completed_blocks(
    state: &mut AnthropicStreamState,
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
    message_finished: bool,
) -> Result<bool, ApiError> {
    while let Some(block) = state
        .completed_blocks
        .remove(&state.next_completed_block_index)
    {
        let item = match block {
            PendingBlock::Text { text } => ResponseItem::Message {
                encrypted_content: None,
                status: None,
                id: None,
                role: "assistant".to_string(),
                content: vec![ContentItem::OutputText {
                    text,
                    annotations: None,
                    logprobs: None,
                }],
                phase: None,
                internal_chat_message_metadata_passthrough: None,
            },
            PendingBlock::Thinking {
                id,
                text,
                signature,
            } => ResponseItem::Reasoning {
                id: Some(ResponseItemId::from_server(id)),
                summary: vec![],
                content: Some(vec![ReasoningItemContent::ReasoningText { text }]),
                encrypted_content: signature,
                internal_chat_message_metadata_passthrough: None,
            },
            PendingBlock::ToolUse {
                id,
                name,
                input_json,
            } => {
                let arguments = match normalize_tool_arguments(&input_json) {
                    Ok(arguments) => arguments,
                    Err(_) if !message_finished => {
                        // The later stop reason distinguishes a truncated response
                        // from invalid JSON. Keep this and all following blocks.
                        state.completed_blocks.insert(
                            state.next_completed_block_index,
                            PendingBlock::ToolUse {
                                id,
                                name,
                                input_json,
                            },
                        );
                        break;
                    }
                    Err(_) if input_json.trim().is_empty() => "{}".to_string(),
                    Err(err) => return Err(err),
                };
                tool_call(id, name, arguments)
            }
        };
        state.next_completed_block_index += 1;
        if tx_event
            .send(Ok(ResponseEvent::OutputItemDone(item)))
            .await
            .is_err()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The provider stopped at the request's output token limit. Surface it like a
/// Responses `response.incomplete` with reason `max_output_tokens`: a terminal
/// incomplete turn, never a normal completion and never a retried stream error.
fn output_limit_reached(state: &mut AnthropicStreamState) -> ApiError {
    // Already emitted items are absent from both maps. Never replay them.
    let mut unflushed = std::mem::take(&mut state.completed_blocks);
    unflushed.append(&mut state.pending_blocks);
    let partial_output = unflushed
        .into_values()
        .map(|block| match block {
            PendingBlock::Text { text } => {
                serde_json::json!({"type": "text", "status": "incomplete", "text": text})
            }
            PendingBlock::Thinking { text, .. } => {
                serde_json::json!({"type": "thinking", "status": "incomplete", "thinking": text})
            }
            PendingBlock::ToolUse {
                id,
                name,
                input_json,
            } => serde_json::json!({
                "type": "tool_use",
                "status": "incomplete",
                "id": id,
                "name": name,
                "partial_input": input_json,
            }),
        })
        .collect();
    ApiError::ResponseIncomplete(Box::new(ResponseIncompleteError {
        partial_output,
        reason: "max_output_tokens".to_string(),
        response_id: state.message_id.clone(),
        token_usage: build_token_usage(state),
    }))
}

fn is_anthropic_context_window_error(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("prompt is too long")
        || message.contains("context window")
        || message.contains("context length")
}

fn update_usage(state: &mut AnthropicStreamState, usage: Option<&AnthropicUsage>) {
    let Some(usage) = usage else {
        return;
    };
    if let Some(input_tokens) = usage.input_tokens {
        state.input_tokens = input_tokens;
    }
    if let Some(cache_creation_input_tokens) = usage.cache_creation_input_tokens {
        state.cache_creation_input_tokens = cache_creation_input_tokens;
    }
    if let Some(cache_read_input_tokens) = usage.cache_read_input_tokens {
        state.cache_read_input_tokens = cache_read_input_tokens;
    }
    if let Some(output_tokens) = usage.output_tokens {
        state.output_tokens = output_tokens;
    }
}

fn build_token_usage(state: &AnthropicStreamState) -> Option<TokenUsage> {
    let total_tokens = state
        .input_tokens
        .saturating_add(state.cache_creation_input_tokens)
        .saturating_add(state.cache_read_input_tokens)
        .saturating_add(state.output_tokens);

    if total_tokens == 0 {
        return None;
    }
    Some(TokenUsage {
        input_tokens: state.input_tokens,
        cached_input_tokens: state.cache_read_input_tokens,
        cache_write_input_tokens: state.cache_creation_input_tokens,
        output_tokens: state.output_tokens,
        reasoning_output_tokens: 0,
        total_tokens,
        codex_rollout_budget_units: None,
    })
}

fn tool_call(call_id: String, name: String, arguments: String) -> ResponseItem {
    ResponseItem::FunctionCall {
        encrypted_content: None,
        status: None,
        id: None,
        name,
        namespace: None,
        arguments,
        call_id,
        encrypted_function_args: None,
        internal_chat_message_metadata_passthrough: None,
    }
}

fn normalize_tool_arguments(input_json: &str) -> Result<String, ApiError> {
    let parsed: Value = serde_json::from_str(input_json)
        .map_err(|err| ApiError::Stream(format!("parse tool_use input: {err}")))?;
    serde_json::to_string(&parsed)
        .map_err(|err| ApiError::Stream(format!("serialize tool_use input: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use futures::stream;
    use http::HeaderMap;
    use pretty_assertions::assert_eq;

    async fn collect_events(
        chunks: &'static [&'static str],
    ) -> Vec<Result<ResponseEvent, ApiError>> {
        let stream = stream::iter(
            chunks
                .iter()
                .map(|chunk| Bytes::from((*chunk).to_string()))
                .map(Ok::<_, codex_client::TransportError>),
        );
        let (tx, mut rx) = mpsc::channel::<Result<ResponseEvent, ApiError>>(32);
        tokio::spawn(process_sse(
            Box::pin(stream),
            tx,
            Duration::from_secs(5),
            /*telemetry*/ None,
        ));
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            let done = matches!(event, Ok(ResponseEvent::Completed { .. }) | Err(_));
            events.push(event);
            if done {
                break;
            }
        }
        events
    }

    #[tokio::test]
    async fn prompt_too_long_error_maps_to_context_window() {
        let events = collect_events(&[
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long: 2067654 tokens > 1000000 maximum\"}}\n\n",
        ])
        .await;

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Err(ApiError::ContextWindowExceeded)));
    }

    #[tokio::test]
    async fn parses_text_stream_to_added_delta_done() {
        let events = collect_events(&[
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-sonnet\",\"usage\":{\"input_tokens\":12}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"READY\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":3}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;

        assert_eq!(events.len(), 6);
        match events[0].as_ref().expect("server model") {
            ResponseEvent::ServerModel(model) => assert_eq!(model, "claude-sonnet"),
            other => panic!("expected server model event, got {other:?}"),
        }
        assert!(matches!(
            events[1].as_ref().expect("created"),
            ResponseEvent::Created { .. }
        ));
        match events[2].as_ref().expect("added") {
            ResponseEvent::OutputItemAdded(ResponseItem::Message { content, .. }) => {
                assert_eq!(
                    content,
                    &vec![ContentItem::OutputText {
                        text: String::new(),
                        annotations: None,
                        logprobs: None,
                    }]
                );
            }
            other => panic!("expected output item added event, got {other:?}"),
        }
        match events[3].as_ref().expect("delta") {
            ResponseEvent::OutputTextDelta(delta) => assert_eq!(delta, "READY"),
            other => panic!("expected output text delta event, got {other:?}"),
        }
        match events[4].as_ref().expect("done") {
            ResponseEvent::OutputItemDone(ResponseItem::Message { content, .. }) => {
                assert_eq!(
                    content,
                    &vec![ContentItem::OutputText {
                        text: "READY".to_string(),
                        annotations: None,
                        logprobs: None,
                    }]
                );
            }
            other => panic!("expected output item done event, got {other:?}"),
        }
        match events[5].as_ref().expect("completed") {
            ResponseEvent::Completed {
                response_id,
                token_usage,
                engine_timing,
                ..
            } => {
                assert_eq!(response_id, "msg_1");
                assert_eq!(engine_timing, &None);
                assert_eq!(
                    token_usage,
                    &Some(TokenUsage {
                        input_tokens: 12,
                        cached_input_tokens: 0,
                        cache_write_input_tokens: 0,
                        output_tokens: 3,
                        reasoning_output_tokens: 0,
                        total_tokens: 15,
                        codex_rollout_budget_units: None,
                    })
                );
            }
            other => panic!("expected completed event, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn parses_tool_use_and_completion_usage() {
        let events = collect_events(&[
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_2\",\"usage\":{\"input_tokens\":20}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Read\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"file_path\\\":\\\"/tmp/a.txt\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":7}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;

        assert!(matches!(
            events[0].as_ref().expect("created"),
            ResponseEvent::Created { .. }
        ));
        match events[1].as_ref().expect("done") {
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                id,
                name,
                namespace,
                arguments,
                call_id,
                ..
            }) => {
                assert_eq!(id, &None);
                assert_eq!(name, "Read");
                assert_eq!(namespace, &None);
                assert_eq!(arguments, "{\"file_path\":\"/tmp/a.txt\"}");
                assert_eq!(call_id, "toolu_1");
            }
            other => panic!("expected function call output item done event, got {other:?}"),
        }
        match events[2].as_ref().expect("completed") {
            ResponseEvent::Completed {
                response_id,
                token_usage,
                ..
            } => {
                assert_eq!(response_id, "msg_2");
                assert_eq!(
                    token_usage,
                    &Some(TokenUsage {
                        input_tokens: 20,
                        cached_input_tokens: 0,
                        cache_write_input_tokens: 0,
                        output_tokens: 7,
                        reasoning_output_tokens: 0,
                        total_tokens: 27,
                        codex_rollout_budget_units: None,
                    })
                );
            }
            other => panic!("expected completed event, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn parses_tool_use_when_start_block_has_empty_input_object() {
        let events = collect_events(&[
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_3\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"Bash\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\":\\\"printf \\\\\\\"ok\\\\\\\"\\\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\",\\\"description\\\":\\\"write output.txt\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;

        assert!(matches!(
            events[0].as_ref().expect("created"),
            ResponseEvent::Created { .. }
        ));
        match events[1].as_ref().expect("done") {
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                id,
                name,
                namespace,
                arguments,
                call_id,
                ..
            }) => {
                assert_eq!(id, &None);
                assert_eq!(name, "Bash");
                assert_eq!(namespace, &None);
                assert_eq!(
                    arguments,
                    "{\"command\":\"printf \\\"ok\\\"\",\"description\":\"write output.txt\"}"
                );
                assert_eq!(call_id, "toolu_1");
            }
            other => panic!("expected function call output item done event, got {other:?}"),
        }
        assert!(matches!(
            events[2].as_ref().expect("completed"),
            ResponseEvent::Completed { response_id, token_usage, .. }
            if response_id == "msg_3" && token_usage.is_none()
        ));
    }

    #[tokio::test]
    async fn emits_completed_tool_blocks_in_content_index_order() {
        let events = collect_events(&[
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_4\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"Checking.\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_first\",\"name\":\"Bash\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"first\\\"}\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_second\",\"name\":\"Bash\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"second\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;

        let done_items = events
            .iter()
            .filter_map(|event| match event.as_ref().expect("event") {
                ResponseEvent::OutputItemDone(item) => Some(item),
                _ => None,
            })
            .collect::<Vec<_>>();

        assert_eq!(done_items.len(), 3);
        assert!(matches!(
            done_items[0],
            ResponseItem::Message { content, .. }
                if content == &vec![ContentItem::OutputText {
                    text: "Checking.".to_string(),
                    annotations: None,
                    logprobs: None,
                }]
        ));
        assert!(matches!(
            done_items[1],
            ResponseItem::FunctionCall { call_id, arguments, .. }
                if call_id == "toolu_first" && arguments == "{\"command\":\"first\"}"
        ));
        assert!(matches!(
            done_items[2],
            ResponseItem::FunctionCall { call_id, arguments, .. }
                if call_id == "toolu_second" && arguments == "{\"command\":\"second\"}"
        ));
    }

    #[tokio::test]
    async fn message_stop_with_open_block_is_not_completion() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(events.last(), Some(Err(ApiError::Stream(_)))));
    }

    fn assert_output_limit_reached(
        event: Option<&Result<ResponseEvent, ApiError>>,
        response_id: &str,
    ) -> Vec<Value> {
        match event {
            Some(Err(ApiError::ResponseIncomplete(incomplete))) => {
                assert_eq!(incomplete.reason, "max_output_tokens");
                assert_eq!(incomplete.response_id.as_deref(), Some(response_id));
                assert_eq!(
                    incomplete
                        .token_usage
                        .as_ref()
                        .map(|usage| usage.output_tokens),
                    Some(32_000)
                );
                incomplete.partial_output.clone()
            }
            other => panic!("expected an incomplete response, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn max_tokens_stop_after_text_is_an_incomplete_turn_not_completion() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_text\",\"usage\":{\"input_tokens\":10}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"The answer is cut\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":32000}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(ResponseEvent::Completed { .. })))
        );
        assert!(events.iter().any(|event| matches!(
            event,
            Ok(ResponseEvent::OutputItemDone(ResponseItem::Message { .. }))
        )));
        let partial = assert_output_limit_reached(events.last(), "msg_text");
        assert!(partial.is_empty(), "{partial:?}");
    }

    #[tokio::test]
    async fn max_tokens_stop_inside_tool_use_is_incomplete_and_emits_no_call() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_tool\",\"usage\":{\"input_tokens\":10}}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_cut\",\"name\":\"apply_patch\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"input\\\":\\\"*** Begin Patch\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":32000}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(!events.iter().any(|event| matches!(
            event,
            Ok(ResponseEvent::OutputItemDone(
                ResponseItem::FunctionCall { .. }
            ))
        )));
        let partial = assert_output_limit_reached(events.last(), "msg_tool");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0]["id"], "toolu_cut");
        assert_eq!(partial[0]["status"], "incomplete");
        assert_eq!(partial[0]["partial_input"], "{\"input\":\"*** Begin Patch");
    }

    #[tokio::test]
    async fn max_tokens_before_first_argument_never_emits_an_empty_call() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_cut\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"missing\",\"name\":\"Read\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"placeholder\",\"name\":\"Read\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":32000}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(
            events.as_slice(),
            [
                Ok(ResponseEvent::Created { .. }),
                Err(ApiError::ResponseIncomplete(_))
            ]
        ));
        let partial = assert_output_limit_reached(events.last(), "msg_cut");
        assert_eq!(partial.len(), 2);
        assert_eq!(partial[0]["id"], "missing");
        assert_eq!(partial[1]["id"], "placeholder");
        for item in partial {
            assert_eq!(item["status"], "incomplete");
            assert_eq!(item["partial_input"], "");
        }
    }

    #[tokio::test]
    async fn max_tokens_preserves_unflushed_blocks_in_order_without_replaying_calls() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_mixed\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"sent\",\"name\":\"Read\",\"input\":{\"path\":\"a\"}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"empty\",\"name\":\"Clock\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"buffered\",\"name\":\"Read\",\"input\":{\"path\":\"b\"}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":3,\"content_block\":{\"type\":\"tool_use\",\"id\":\"cut\",\"name\":\"Read\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\"},\"usage\":{\"output_tokens\":32000}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(
            events.as_slice(),
            [
                Ok(ResponseEvent::Created { .. }),
                Ok(ResponseEvent::OutputItemDone(ResponseItem::FunctionCall { call_id, .. })),
                Err(ApiError::ResponseIncomplete(_))
            ] if call_id == "sent"
        ));
        let partial = assert_output_limit_reached(events.last(), "msg_mixed");
        assert_eq!(partial.len(), 3);
        assert_eq!(partial[0]["id"], "empty");
        assert_eq!(partial[1]["id"], "buffered");
        assert_eq!(partial[1]["partial_input"], "{\"path\":\"b\"}");
        assert_eq!(partial[2]["id"], "cut");
        assert_eq!(partial[2]["partial_input"], "{");
        assert!(partial.iter().all(|item| item["status"] == "incomplete"));
    }

    #[tokio::test]
    async fn malformed_later_input_rejects_entire_deferred_batch() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_bad_batch\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"empty\",\"name\":\"Clock\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"bad\",\"name\":\"Read\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(
            events.as_slice(),
            [Ok(ResponseEvent::Created { .. }), Err(ApiError::Stream(_))]
        ));
    }

    #[tokio::test]
    async fn zero_argument_tool_completes_once_before_later_tool() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_tools\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"empty\",\"name\":\"Clock\",\"input\":{}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"full\",\"name\":\"Read\",\"input\":{\"path\":\"a\"}}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(
            events.as_slice(),
            [
                Ok(ResponseEvent::Created { .. }),
                Ok(ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                    call_id: first, arguments: empty, ..
                })),
                Ok(ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                    call_id: second, arguments: full, ..
                })),
                Ok(ResponseEvent::Completed { .. })
            ] if first == "empty" && empty == "{}" && second == "full" && full == "{\"path\":\"a\"}"
        ));
    }

    #[tokio::test]
    async fn unparseable_tool_input_without_max_tokens_stays_a_stream_error() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_bad\"}}\n\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_bad\",\"name\":\"Bash\"}}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\"}}\n\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(events.last(), Some(Err(ApiError::Stream(_)))));
    }

    #[tokio::test]
    async fn end_turn_stop_reason_completes_normally() {
        let events = collect_events(&[
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_ok\"}}\n\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        ])
        .await;
        assert!(matches!(
            events.last(),
            Some(Ok(ResponseEvent::Completed { response_id, .. })) if response_id == "msg_ok"
        ));
    }

    #[tokio::test]
    async fn spawn_anthropic_stream_preserves_headers_independently() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-request-id",
            http::HeaderValue::from_static("req_messages"),
        );
        let stream = StreamResponse {
            status: http::StatusCode::OK,
            headers,
            bytes: Box::pin(stream::empty()),
        };
        let response_stream = spawn_anthropic_response_stream(
            stream,
            Duration::from_secs(5),
            /*telemetry*/ None,
        );
        assert_eq!(response_stream.rx_event.capacity(), 1600);
        assert_eq!(
            response_stream.upstream_request_id.as_deref(),
            Some("req_messages")
        );
    }
}
