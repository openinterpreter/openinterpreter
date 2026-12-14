use crate::request::ToolKinds;
use crate::request::ToolOutputKind;
use codex_api::ApiError;
use codex_api::ResponseEvent;
use codex_api::ResponseStream;
use codex_api::SseTelemetry;
use codex_client::ByteStream;
use codex_protocol::ResponseItemId;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ReasoningItemContent;
use codex_protocol::models::ResponseItem;
use codex_protocol::protocol::TokenUsage;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio::time::timeout;

const MAX_TOOL_CALLS_PER_RESPONSE: usize = 1024;

#[derive(Debug, Deserialize, Default)]
pub(crate) struct ChatCompletionChunk {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<ChatUsage>,
}

#[derive(Debug, Deserialize, Default)]
struct Choice {
    #[serde(default)]
    delta: Option<Delta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct Delta {
    #[serde(default)]
    content: Option<Value>,
    #[serde(default)]
    reasoning_content: Option<String>,
    // Ollama, OpenRouter and Groq stream reasoning as `reasoning`.
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
struct ToolCallDelta {
    // Some OpenAI-compatible providers (e.g. Groq's gpt-oss) omit `index` on
    // tool-call deltas, where the OpenAI spec always includes it. Treat a
    // missing index as a continuation of the most recent tool call rather than
    // failing to parse the whole stream chunk.
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionCallDelta>,
}

#[derive(Debug, Deserialize)]
struct FunctionCallDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize, Default, Clone, Copy)]
struct ChatUsage {
    #[serde(default)]
    prompt_tokens: Option<i64>,
    #[serde(default)]
    completion_tokens: Option<i64>,
    #[serde(default)]
    total_tokens: Option<i64>,
}

#[derive(Debug, Default, Clone)]
struct PartialToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
}

#[derive(Debug)]
struct StreamState {
    response_id: String,
    message_item_id: String,
    reasoning_item_id: String,
    created_sent: bool,
    saw_finish: bool,
    assistant_item_started: bool,
    assistant_text: String,
    reasoning_item_started: bool,
    reasoning_content: String,
    tool_calls: Vec<PartialToolCall>,
    usage: Option<ChatUsage>,
    server_model: Option<String>,
}

impl StreamState {
    fn new() -> Self {
        Self {
            response_id: "chatcmpl-compat".to_string(),
            message_item_id: "chat-message-1".to_string(),
            reasoning_item_id: "chat-reasoning-1".to_string(),
            created_sent: false,
            saw_finish: false,
            assistant_item_started: false,
            assistant_text: String::new(),
            reasoning_item_started: false,
            reasoning_content: String::new(),
            tool_calls: Vec::new(),
            usage: None,
            server_model: None,
        }
    }
}

pub(crate) fn spawn_chat_stream(
    stream: ByteStream,
    idle_timeout: Duration,
    telemetry: Option<Arc<dyn SseTelemetry>>,
    tool_kinds: ToolKinds,
) -> ResponseStream {
    let (tx_event, rx_event) = mpsc::channel::<Result<ResponseEvent, ApiError>>(1600);
    tokio::spawn(process_chat_sse(
        stream,
        tx_event,
        idle_timeout,
        telemetry,
        tool_kinds,
    ));
    ResponseStream {
        routing_affinity: None,
        rx_event,
        upstream_request_id: None,
        interrupt: None,
    }
}

async fn process_chat_sse(
    stream: ByteStream,
    tx_event: mpsc::Sender<Result<ResponseEvent, ApiError>>,
    idle_timeout: Duration,
    telemetry: Option<Arc<dyn SseTelemetry>>,
    tool_kinds: ToolKinds,
) {
    let mut stream = stream.eventsource();
    let mut state = StreamState::new();

    loop {
        let start = Instant::now();
        let response = timeout(idle_timeout, stream.next()).await;
        if let Some(telemetry) = telemetry.as_ref() {
            telemetry.on_sse_poll(&response, start.elapsed());
        }

        let sse = match response {
            Ok(Some(Ok(sse))) => sse,
            Ok(Some(Err(error))) => {
                let _ = tx_event
                    .send(Err(ApiError::Stream(error.to_string())))
                    .await;
                return;
            }
            Ok(None) => {
                if state.saw_finish {
                    finish_stream(&tx_event, &mut state, &tool_kinds).await;
                } else {
                    let _ = tx_event
                        .send(Err(ApiError::Stream(
                            "chat stream closed before a terminal signal".to_string(),
                        )))
                        .await;
                }
                return;
            }
            Err(_) => {
                let _ = tx_event
                    .send(Err(ApiError::Stream(
                        "idle timeout waiting for chat completions SSE".to_string(),
                    )))
                    .await;
                return;
            }
        };

        if sse.data.trim() == "[DONE]" {
            finish_stream(&tx_event, &mut state, &tool_kinds).await;
            return;
        }

        let chunk: ChatCompletionChunk = match serde_json::from_str(&sse.data) {
            Ok(chunk) => chunk,
            Err(error) => {
                let _ = tx_event
                    .send(Err(ApiError::Stream(format!(
                        "failed to parse chat completions chunk: {error}"
                    ))))
                    .await;
                return;
            }
        };

        if let Some(id) = chunk.id.clone() {
            state.response_id = id;
        }
        if let Some(model) = chunk.model.clone()
            && state.server_model.as_deref() != Some(model.as_str())
        {
            state.server_model = Some(model.clone());
            if tx_event
                .send(Ok(ResponseEvent::ServerModel(model)))
                .await
                .is_err()
            {
                return;
            }
        }
        if !state.created_sent {
            state.created_sent = true;
            if tx_event
                .send(Ok(ResponseEvent::Created {
                    response_id: Some(state.response_id.clone()),
                }))
                .await
                .is_err()
            {
                return;
            }
        }
        if let Some(usage) = chunk.usage {
            state.usage = Some(usage);
        }

        for choice in chunk.choices {
            if let Some(delta) = choice.delta {
                if let Some(reasoning_content) = delta
                    .reasoning_content
                    .filter(|text| !text.is_empty())
                    .or(delta.reasoning)
                    && !reasoning_content.is_empty()
                {
                    if !state.reasoning_item_started {
                        state.reasoning_item_started = true;
                        if tx_event
                            .send(Ok(ResponseEvent::OutputItemAdded(
                                ResponseItem::Reasoning {
                                    id: Some(ResponseItemId::from_server(
                                        state.reasoning_item_id.clone(),
                                    )),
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
                            return;
                        }
                    }
                    state.reasoning_content.push_str(&reasoning_content);
                    if tx_event
                        .send(Ok(ResponseEvent::ReasoningContentDelta {
                            delta: reasoning_content,
                            content_index: 0,
                        }))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }

                if let Some(content) = delta.content {
                    let deltas = extract_text_deltas(&content);
                    if !deltas.is_empty() {
                        if !state.assistant_item_started {
                            state.assistant_item_started = true;
                            if tx_event
                                .send(Ok(ResponseEvent::OutputItemAdded(ResponseItem::Message {
                                    encrypted_content: None,
                                    status: None,
                                    id: Some(ResponseItemId::from_server(
                                        state.message_item_id.clone(),
                                    )),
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
                                return;
                            }
                        }
                        for delta in deltas {
                            state.assistant_text.push_str(&delta);
                            if tx_event
                                .send(Ok(ResponseEvent::OutputTextDelta(delta)))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                }

                if let Some(tool_calls) = delta.tool_calls {
                    for tool_call in tool_calls {
                        // Providers that omit `index` (e.g. Groq's gpt-oss) are
                        // streaming a continuation of the call carrying the same id,
                        // or else of the most recent tool call, unless the delta
                        // carries a new call id.
                        let index = tool_call.index.unwrap_or_else(|| {
                            let latest = state.tool_calls.len().saturating_sub(1);
                            let Some(id) = tool_call.id.as_deref().filter(|id| !id.is_empty())
                            else {
                                return latest;
                            };
                            match state
                                .tool_calls
                                .iter()
                                .position(|call| call.id.as_deref() == Some(id))
                            {
                                Some(position) => position,
                                None if state
                                    .tool_calls
                                    .last()
                                    .is_some_and(|call| call.id.is_some()) =>
                                {
                                    state.tool_calls.len()
                                }
                                None => latest,
                            }
                        });
                        if index >= MAX_TOOL_CALLS_PER_RESPONSE {
                            let _ = tx_event
                                .send(Err(ApiError::Stream(
                                    "chat stream exceeded the tool call limit".to_string(),
                                )))
                                .await;
                            return;
                        }
                        let partial = ensure_partial_tool_call(&mut state.tool_calls, index);
                        if let Some(id) = tool_call.id.filter(|id| !id.is_empty()) {
                            partial.id = Some(id);
                        }
                        if let Some(function) = tool_call.function {
                            if let Some(name) = function.name.filter(|name| !name.is_empty()) {
                                partial.name = Some(name);
                            }
                            if let Some(arguments) = function.arguments {
                                partial.arguments.push_str(&arguments);
                            }
                        }
                    }
                }
            }

            if let Some(finish_reason) = choice.finish_reason.as_deref() {
                if finish_reason == "content_filter" {
                    let _ = tx_event.send(Err(ApiError::ContentFilter)).await;
                    return;
                }
                // Do not finalize a tool when its neighbor starts. Parallel deltas
                // can still append fragments to earlier calls until stream completion.
                state.saw_finish |= matches!(finish_reason, "stop" | "tool_calls" | "length");
            }
        }
    }
}

fn extract_text_deltas(content: &Value) -> Vec<String> {
    match content {
        Value::String(text) => vec![text.clone()],
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str).map(str::to_string))
            .collect(),
        Value::Object(object) => object
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .into_iter()
            .collect(),
        Value::Bool(_) | Value::Null | Value::Number(_) => Vec::new(),
    }
}

fn ensure_partial_tool_call(
    tool_calls: &mut Vec<PartialToolCall>,
    index: usize,
) -> &mut PartialToolCall {
    while tool_calls.len() <= index {
        tool_calls.push(PartialToolCall::default());
    }
    &mut tool_calls[index]
}

async fn finalize_and_complete(
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
    state: &mut StreamState,
    tool_kinds: &ToolKinds,
) -> Result<(), ApiError> {
    if !state.created_sent {
        return Err(ApiError::Stream(
            "chat stream returned no response".to_string(),
        ));
    }
    // Validate the whole tool group before publishing any completed call.
    for call in &mut state.tool_calls {
        if call.arguments.is_empty() {
            call.arguments.push_str("{}");
        }
        if call.name.is_none()
            || !serde_json::from_str::<Value>(&call.arguments).is_ok_and(|value| value.is_object())
        {
            return Err(ApiError::Stream(
                "chat stream returned an incomplete tool call".to_string(),
            ));
        }
    }
    finalize_reasoning(tx_event, state).await?;

    finalize_assistant_message(tx_event, state).await?;

    finalize_tool_calls(tx_event, state, tool_kinds).await?;

    tx_event
        .send(Ok(ResponseEvent::Completed {
            response_id: state.response_id.clone(),
            token_usage: state.usage.map(|usage| TokenUsage {
                input_tokens: usage.prompt_tokens.unwrap_or(0),
                cached_input_tokens: 0,
                cache_write_input_tokens: 0,
                output_tokens: usage.completion_tokens.unwrap_or(0),
                reasoning_output_tokens: 0,
                total_tokens: usage.total_tokens.unwrap_or_else(|| {
                    usage
                        .prompt_tokens
                        .unwrap_or(0)
                        .saturating_add(usage.completion_tokens.unwrap_or(0))
                }),
                codex_rollout_budget_units: None,
            }),
            usage_metadata: None,
            engine_timing: None,
            reasoning_removals: None,
            end_turn: None,
        }))
        .await
        .map_err(|_| ApiError::Stream("chat stream channel closed".to_string()))?;
    Ok(())
}

async fn finish_stream(
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
    state: &mut StreamState,
    tool_kinds: &ToolKinds,
) {
    if let Err(error) = finalize_and_complete(tx_event, state, tool_kinds).await {
        let _ = tx_event.send(Err(error)).await;
    }
}

async fn finalize_assistant_message(
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
    state: &mut StreamState,
) -> Result<(), ApiError> {
    if !state.assistant_item_started {
        return Ok(());
    }
    tx_event
        .send(Ok(ResponseEvent::OutputItemDone(ResponseItem::Message {
            encrypted_content: None,
            status: None,
            id: Some(ResponseItemId::from_server(state.message_item_id.clone())),
            role: "assistant".to_string(),
            content: vec![ContentItem::OutputText {
                text: state.assistant_text.clone(),
                annotations: None,
                logprobs: None,
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        })))
        .await
        .map_err(|_| ApiError::Stream("chat stream channel closed".to_string()))?;
    state.assistant_item_started = false;
    Ok(())
}

async fn finalize_reasoning(
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
    state: &mut StreamState,
) -> Result<(), ApiError> {
    if !state.reasoning_item_started {
        return Ok(());
    }

    tx_event
        .send(Ok(ResponseEvent::OutputItemDone(ResponseItem::Reasoning {
            id: Some(ResponseItemId::from_server(state.reasoning_item_id.clone())),
            summary: vec![],
            content: Some(vec![ReasoningItemContent::ReasoningText {
                text: std::mem::take(&mut state.reasoning_content),
            }]),
            encrypted_content: None,
            internal_chat_message_metadata_passthrough: None,
        })))
        .await
        .map_err(|_| ApiError::Stream("chat stream channel closed".to_string()))?;
    state.reasoning_item_started = false;
    Ok(())
}

async fn finalize_tool_calls(
    tx_event: &mpsc::Sender<Result<ResponseEvent, ApiError>>,
    state: &mut StreamState,
    tool_kinds: &ToolKinds,
) -> Result<(), ApiError> {
    for tool_call in state.tool_calls.drain(..) {
        let name = tool_call
            .name
            .ok_or_else(|| ApiError::Stream("tool call missing name".to_string()))?;
        let call_id = tool_call
            .id
            .unwrap_or_else(|| format!("call_{}", name.replace('.', "_")));
        let item = match tool_kinds.get(&name) {
            Some(ToolOutputKind::Function) => ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name,
                namespace: None,
                arguments: tool_call.arguments,
                call_id,
                encrypted_function_args: None,
                internal_chat_message_metadata_passthrough: None,
            },
            Some(ToolOutputKind::NamespacedFunction {
                name: output_name,
                namespace,
            }) => ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name: output_name.clone(),
                namespace: Some(namespace.clone()),
                arguments: tool_call.arguments,
                call_id,
                encrypted_function_args: None,
                internal_chat_message_metadata_passthrough: None,
            },
            Some(ToolOutputKind::Custom) => {
                let input = match serde_json::from_str::<Value>(&tool_call.arguments) {
                    Ok(value) => value
                        .get("input")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_else(|| tool_call.arguments.clone()),
                    Err(_) => tool_call.arguments.clone(),
                };
                ResponseItem::CustomToolCall {
                    encrypted_content: None,
                    id: None,
                    status: None,
                    call_id,
                    name,
                    namespace: None,
                    input,
                    internal_chat_message_metadata_passthrough: None,
                }
            }
            None => ResponseItem::FunctionCall {
                encrypted_content: None,
                status: None,
                id: None,
                name,
                namespace: None,
                arguments: tool_call.arguments,
                call_id,
                encrypted_function_args: None,
                internal_chat_message_metadata_passthrough: None,
            },
        };
        tx_event
            .send(Ok(ResponseEvent::OutputItemDone(item)))
            .await
            .map_err(|_| ApiError::Stream("chat stream channel closed".to_string()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use pretty_assertions::assert_eq;
    use serde_json::json;
    use std::collections::HashMap;

    #[test]
    fn extract_text_deltas_supports_string_and_array_shapes() {
        assert_eq!(
            extract_text_deltas(&Value::String("hello".to_string())),
            vec!["hello".to_string()]
        );
        assert_eq!(
            extract_text_deltas(&serde_json::json!([
                { "text": "a" },
                { "text": "b" }
            ])),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[tokio::test]
    async fn spawn_chat_stream_reconstructs_fragmented_tool_calls() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-tool-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-5.2-codex\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
            "\"id\":\"call-shell-1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":[\\\"/bin/echo\\\"\"}}]},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-tool-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-5.2-codex\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
            "\"function\":{\"arguments\":\",\\\"chat wire\\\"],\\\"timeout_ms\\\":1000}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-tool-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-5.2-codex\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut tool_kinds = HashMap::new();
        tool_kinds.insert("shell".to_string(), ToolOutputKind::Function);

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            tool_kinds,
        );

        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("chat stream event"));
        }

        assert!(matches!(
            &events[0],
            ResponseEvent::ServerModel(model) if model == "gpt-5.2-codex"
        ));
        assert!(matches!(&events[1], ResponseEvent::Created { .. }));
        assert!(matches!(
            &events[2],
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                id: None,
                name,
                namespace: None,
                arguments,
                call_id,
                ..
            }) if name == "shell"
                && call_id == "call-shell-1"
                && arguments
                    == &json!({
                        "command": ["/bin/echo", "chat wire"],
                        "timeout_ms": 1_000,
                    })
                    .to_string()
        ));
        assert!(matches!(
            events[3],
            ResponseEvent::Completed {
                response_id: _,
                token_usage: None,
                engine_timing: None,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn spawn_chat_stream_reconstructs_tool_calls_without_index() {
        // Regression for Groq's gpt-oss models, which omit `index` on tool-call
        // deltas. Before the fix this failed the whole stream with
        // "failed to parse chat completions chunk: missing field `index`".
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-groq-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"id\":\"call-shell-1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":[\\\"/bin/echo\\\"\"}}]},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"function\":{\"arguments\":\",\\\"groq\\\"],\\\"timeout_ms\\\":1000}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut tool_kinds = HashMap::new();
        tool_kinds.insert("shell".to_string(), ToolOutputKind::Function);

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            tool_kinds,
        );

        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("chat stream event (must not error on missing index)"));
        }

        assert!(
            events.iter().any(|event| matches!(
                event,
                ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                    name,
                    arguments,
                    call_id,
                    ..
                }) if name == "shell"
                    && call_id == "call-shell-1"
                    && arguments
                        == &json!({
                            "command": ["/bin/echo", "groq"],
                            "timeout_ms": 1_000,
                        })
                        .to_string()
            )),
            "expected a reconstructed shell tool call, got: {events:?}"
        );
    }

    #[tokio::test]
    async fn spawn_chat_stream_keeps_parallel_tool_calls_without_index_apart() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-groq-2\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"id\":\"call-ls\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-2\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"function\":{\"arguments\":\"[\\\"ls\\\"]}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-2\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"id\":\"call-pwd\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":[\\\"pwd\\\"]}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-2\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut tool_kinds = HashMap::new();
        tool_kinds.insert("shell".to_string(), ToolOutputKind::Function);

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            tool_kinds,
        );

        let mut calls = Vec::new();
        while let Some(event) = stream.next().await {
            if let ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                call_id,
                arguments,
                ..
            }) = event.expect("chat stream event")
            {
                calls.push((call_id, arguments));
            }
        }

        assert_eq!(
            calls,
            vec![
                (
                    "call-ls".to_string(),
                    json!({"command": ["ls"]}).to_string()
                ),
                (
                    "call-pwd".to_string(),
                    json!({"command": ["pwd"]}).to_string()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn spawn_chat_stream_continues_interleaved_tool_calls_without_index_by_id() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-groq-3\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"id\":\"call-ls\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-3\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"id\":\"call-pwd\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":[\\\"pwd\\\"]}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-3\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{",
            "\"id\":\"call-ls\",\"function\":{\"arguments\":\"[\\\"ls\\\"]}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-groq-3\",\"model\":\"openai/gpt-oss-120b\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut tool_kinds = HashMap::new();
        tool_kinds.insert("shell".to_string(), ToolOutputKind::Function);

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            tool_kinds,
        );

        let mut calls = Vec::new();
        while let Some(event) = stream.next().await {
            if let ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                call_id,
                arguments,
                ..
            }) = event.expect("chat stream event")
            {
                calls.push((call_id, arguments));
            }
        }

        assert_eq!(
            calls,
            vec![
                (
                    "call-ls".to_string(),
                    json!({"command": ["ls"]}).to_string()
                ),
                (
                    "call-pwd".to_string(),
                    json!({"command": ["pwd"]}).to_string()
                ),
            ]
        );
    }

    #[tokio::test]
    async fn spawn_chat_stream_maps_flat_namespace_tool_name_back_to_response_namespace() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-tool-namespace\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-5.2-codex\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
            "\"id\":\"call-lookup-1\",\"function\":{\"name\":\"mcp__demo__lookup_order\",",
            "\"arguments\":\"{\\\"order_id\\\":\\\"ord_123\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-tool-namespace\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-5.2-codex\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut tool_kinds = HashMap::new();
        tool_kinds.insert(
            "mcp__demo__lookup_order".to_string(),
            ToolOutputKind::NamespacedFunction {
                name: "lookup_order".to_string(),
                namespace: "mcp__demo__".to_string(),
            },
        );

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            tool_kinds,
        );

        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("chat stream event"));
        }

        assert!(matches!(
            &events[2],
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                name,
                namespace: Some(namespace),
                arguments,
                call_id,
                ..
            }) if name == "lookup_order"
                && namespace == "mcp__demo__"
                && arguments == "{\"order_id\":\"ord_123\"}"
                && call_id == "call-lookup-1"
        ));
    }

    #[tokio::test]
    async fn spawn_chat_stream_waits_for_interleaved_parallel_tool_arguments() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-tool-2\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"kimi-k2.5\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,",
            "\"id\":\"call-shell-1\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":[\\\"/bin/echo\\\"\"}}]},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-tool-2\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"kimi-k2.5\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":1,",
            "\"id\":\"call-shell-2\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":[\\\"/bin/echo\\\",\\\"two\\\"]}\"}}]},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
            "\"function\":{\"arguments\":\",\\\"one\\\"]}\"}}]}}]}\n\n",
            "data: {\"id\":\"chatcmpl-tool-2\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"kimi-k2.5\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let mut tool_kinds = HashMap::new();
        tool_kinds.insert("shell".to_string(), ToolOutputKind::Function);

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            tool_kinds,
        );

        assert!(matches!(
            stream.next().await.expect("server model").expect("event"),
            ResponseEvent::ServerModel(_)
        ));
        assert!(matches!(
            stream.next().await.expect("created").expect("event"),
            ResponseEvent::Created { .. }
        ));
        assert!(matches!(
            stream
                .next()
                .await
                .expect("first tool finalized")
                .expect("event"),
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall { call_id, arguments, .. })
                if call_id == "call-shell-1" && arguments == r#"{"command":["/bin/echo","one"]}"#
        ));
        assert!(matches!(
            stream
                .next()
                .await
                .expect("second tool finalized")
                .expect("event"),
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall { call_id, .. })
                if call_id == "call-shell-2"
        ));
    }

    #[tokio::test]
    async fn chat_stream_eof_without_terminal_signal_is_not_completion() {
        let sse =
            "data: {\"id\":\"partial\",\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n";
        let events = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            None,
            ToolKinds::new(),
        )
        .collect::<Vec<_>>()
        .await;
        assert!(matches!(events.last(), Some(Err(ApiError::Stream(_)))));
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, Ok(ResponseEvent::Completed { .. })))
        );
    }

    #[tokio::test]
    async fn spawn_chat_stream_preserves_reasoning_content() {
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-reasoning-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"deepseek-v4-pro\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think \"},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-reasoning-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"deepseek-v4-pro\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"again\"},",
            "\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-reasoning-1\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"deepseek-v4-pro\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},",
            "\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            HashMap::new(),
        );

        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("chat stream event"));
        }

        assert!(matches!(
            &events[2],
            ResponseEvent::OutputItemAdded(ResponseItem::Reasoning { .. })
        ));
        assert!(matches!(
            &events[3],
            ResponseEvent::ReasoningContentDelta { delta, .. } if delta == "think "
        ));
        assert!(matches!(
            &events[4],
            ResponseEvent::ReasoningContentDelta { delta, .. } if delta == "again"
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            ResponseEvent::OutputItemDone(ResponseItem::Reasoning {
                content: Some(content),
                ..
            }) if content == &vec![ReasoningItemContent::ReasoningText {
                text: "think again".to_string(),
            }]
        )));
    }

    #[tokio::test]
    async fn spawn_chat_stream_preserves_reasoning_field() {
        // Ollama streams thinking as `reasoning`, not `reasoning_content`.
        let sse = concat!(
            "data: {\"id\":\"chatcmpl-42\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-oss:20b\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",",
            "\"content\":\"\",\"reasoning\":\"think \"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-42\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-oss:20b\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"\",",
            "\"reasoning\":\"again\"},\"finish_reason\":null}]}\n\n",
            "data: {\"id\":\"chatcmpl-42\",\"object\":\"chat.completion.chunk\",\"created\":0,",
            "\"model\":\"gpt-oss:20b\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},",
            "\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );

        let mut stream = spawn_chat_stream(
            Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
            Duration::from_secs(1),
            /*telemetry*/ None,
            HashMap::new(),
        );

        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event.expect("chat stream event"));
        }

        let reasoning_deltas: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                ResponseEvent::ReasoningContentDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(reasoning_deltas, vec!["think ", "again"]);
        assert!(events.iter().any(|event| matches!(
            event,
            ResponseEvent::OutputItemDone(ResponseItem::Reasoning {
                content: Some(content),
                ..
            }) if content == &vec![ReasoningItemContent::ReasoningText {
                text: "think again".to_string(),
            }]
        )));
    }

    #[tokio::test]
    async fn spawn_chat_stream_accepts_reasoning_fields_without_duplicates() {
        // `reasoning_content` wins when it has text; null or empty falls back to `reasoning`.
        for (delta, expected) in [
            (serde_json::json!({"reasoning": "think"}), "think"),
            (serde_json::json!({"reasoning_content": "think"}), "think"),
            (
                serde_json::json!({"reasoning_content": "preferred", "reasoning": "fallback"}),
                "preferred",
            ),
            (
                serde_json::json!({"reasoning_content": null, "reasoning": "fallback"}),
                "fallback",
            ),
            (
                serde_json::json!({"reasoning_content": "", "reasoning": "fallback"}),
                "fallback",
            ),
            (
                serde_json::json!({"reasoning_content": "", "reasoning": ""}),
                "",
            ),
        ] {
            let chunk = serde_json::json!({
                "id": "chatcmpl-reasoning",
                "choices": [{"index": 0, "delta": delta, "finish_reason": "stop"}]
            });
            let sse = format!(
                "data: {chunk}

data: [DONE]

"
            );
            let mut stream = spawn_chat_stream(
                Box::pin(futures::stream::once(async move { Ok(sse.into()) })),
                Duration::from_secs(1),
                /*telemetry*/ None,
                HashMap::new(),
            );
            let mut deltas = Vec::new();
            let mut completed = Vec::new();
            while let Some(event) = stream.next().await {
                match event.expect("chat stream event") {
                    ResponseEvent::ReasoningContentDelta { delta, .. } => deltas.push(delta),
                    ResponseEvent::OutputItemDone(ResponseItem::Reasoning {
                        content: Some(content),
                        ..
                    }) => completed.extend(content),
                    _ => {}
                }
            }
            let expected_deltas = if expected.is_empty() {
                vec![]
            } else {
                vec![expected.to_string()]
            };
            assert_eq!(deltas, expected_deltas);
            let expected_content = if expected.is_empty() {
                vec![]
            } else {
                vec![ReasoningItemContent::ReasoningText {
                    text: expected.to_string(),
                }]
            };
            assert_eq!(completed, expected_content);
        }
    }
}
