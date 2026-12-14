//! Native Messages translation, sharing conversation and tool ordering with Chat.
use std::sync::Arc;

use bytes::Bytes;
use codex_api::AnthropicMessagesClient;
use codex_api::ApiError;
use codex_api::Provider;
use codex_api::ResponseEvent;
use codex_api::ResponseStream;
use codex_api::ResponsesApiRequest;
use codex_api::SharedAuthProvider;
use codex_api::SseTelemetry;
use codex_api::anthropic::AnthropicContentBlock;
use codex_api::anthropic::AnthropicImageSource;
use codex_api::anthropic::AnthropicMessage;
use codex_api::anthropic::AnthropicMessageContent;
use codex_api::anthropic::AnthropicMessageRequest;
use codex_api::anthropic::AnthropicOutputConfig;
use codex_api::anthropic::AnthropicOutputFormat;
use codex_api::anthropic::AnthropicTextBlock;
use codex_api::anthropic::AnthropicTool;
use codex_api::anthropic::AnthropicToolResultBlock;
use codex_api::anthropic::AnthropicToolResultContent;
use codex_client::HttpTransport;
use codex_client::RequestTelemetry;
use codex_protocol::models::FunctionCallOutputContentItem;
use codex_protocol::models::ImageReference;
use codex_protocol::models::ResponseItem;
use serde_json::Value;
use serde_json::json;
use tokio::sync::mpsc;

use crate::request::ChatCompletionRequest;
use crate::request::ToolKinds;
use crate::request::ToolOutputKind;
use crate::request::convert_request;

pub struct MessagesCompatClient<T: HttpTransport>(AnthropicMessagesClient<T>);

impl<T: HttpTransport> MessagesCompatClient<T> {
    pub fn new(transport: T, provider: Provider, auth: SharedAuthProvider) -> Self {
        Self(AnthropicMessagesClient::new(transport, provider, auth))
    }

    pub fn with_telemetry(
        self,
        request: Option<Arc<dyn RequestTelemetry>>,
        sse: Option<Arc<dyn SseTelemetry>>,
    ) -> Self {
        Self(self.0.with_telemetry(request, sse))
    }

    pub async fn stream_request_with_observer(
        &self,
        request: ResponsesApiRequest,
        trusted_system: &str,
        max_tokens: u32,
        on_encoded: impl FnOnce(&Bytes),
    ) -> Result<ResponseStream, ApiError> {
        if request.access_programs.is_some() || !request.request_country.is_omitted() {
            return Err(invalid("request requires Responses-only routing controls"));
        }
        let (normalized, aliases) = convert_request(&request)?;
        let body = messages_request(normalized, trusted_system, max_tokens)?;
        let mut stream = self
            .0
            .stream_request_with_observer(body, on_encoded)
            .await?;
        let (tx, rx) = mpsc::channel(64);
        let mut source = std::mem::replace(&mut stream.rx_event, rx);
        tokio::spawn(async move {
            loop {
                let event = tokio::select! {
                    () = tx.closed() => return,
                    event = source.recv() => event,
                };
                let Some(event) = event else { return };
                let mapped = event.and_then(|event| restore_tool_identity(event, &aliases));
                let failed = mapped.is_err();
                if tx.send(mapped).await.is_err() || failed {
                    return;
                }
            }
        });
        Ok(stream)
    }
}

fn invalid(message: &str) -> ApiError {
    ApiError::InvalidRequest {
        message: message.to_string(),
    }
}

fn messages_request(
    request: ChatCompletionRequest,
    trusted_system: &str,
    max_tokens: u32,
) -> Result<AnthropicMessageRequest, ApiError> {
    if max_tokens == 0 {
        return Err(invalid("Messages requires a positive output token limit"));
    }
    let mut messages = Vec::new();
    for message in request.messages {
        let mut blocks = Vec::new();
        let role = match message.role.as_str() {
            "assistant" => {
                append_content(message.content, &mut blocks)?;
                for call in message.tool_calls.into_iter().flatten() {
                    let input = decode_tool_arguments(&call.function.arguments)?;
                    blocks.push(AnthropicContentBlock::ToolUse {
                        id: call.id,
                        name: call.function.name,
                        input,
                    });
                }
                "assistant"
            }
            "tool" => {
                let id = message
                    .tool_call_id
                    .ok_or_else(|| invalid("Messages tool result lacks a call ID"))?;
                let content = match message.tool_output_items {
                    Some(items) => tool_result_blocks(items),
                    None => AnthropicToolResultContent::Text(match message.content {
                        None => String::new(),
                        Some(Value::String(text)) => text,
                        Some(value) => value.to_string(),
                    }),
                };
                blocks.push(AnthropicContentBlock::ToolResult {
                    tool_use_id: id,
                    content,
                    is_error: None,
                    cache_control: None,
                });
                "user"
            }
            "user" | "system" | "developer" => {
                // Only the trusted product prompt, not historical messages, can set system.
                append_content(message.content, &mut blocks)?;
                "user"
            }
            _ => return Err(invalid("unsupported Messages history role")),
        };
        if !blocks.is_empty() {
            push_message(&mut messages, role, blocks);
        }
    }
    let tools: Vec<_> = request
        .tools
        .into_iter()
        .flatten()
        .map(|tool| AnthropicTool {
            name: tool.function.name,
            description: tool.function.description,
            input_schema: tool.function.parameters,
        })
        .collect();
    let tool_choice = if tools.is_empty() {
        None
    } else {
        let kind = match request.tool_choice.as_deref() {
            Some("required") => "any",
            Some("none") => "none",
            None | Some("auto") => "auto",
            Some(_) => return Err(invalid("unsupported Messages tool choice")),
        };
        Some(
            if kind != "none" && request.parallel_tool_calls == Some(false) {
                json!({"type": kind, "disable_parallel_tool_use": true})
            } else {
                json!({"type": kind})
            },
        )
    };
    let output_config = request
        .response_format
        .as_ref()
        .and_then(|format| format.pointer("/json_schema/schema"))
        .map(|schema| AnthropicOutputConfig {
            effort: None,
            format: Some(AnthropicOutputFormat::JsonSchema {
                schema: schema.clone(),
            }),
        });
    if !messages
        .first()
        .is_some_and(|message| message.role == "user")
    {
        return Err(invalid("Messages requires an opening user message"));
    }
    Ok(AnthropicMessageRequest {
        model: request.model,
        messages,
        system: (!trusted_system.is_empty())
            .then(|| AnthropicTextBlock::new(trusted_system.to_string()))
            .into_iter()
            .collect(),
        tools,
        tool_choice,
        // Keep provider-specific sampling and signed reasoning out of generic history replay.
        thinking: None,
        context_management: None,
        output_config,
        metadata: None,
        temperature: None,
        max_tokens,
        stream: true,
    })
}

fn push_message(
    messages: &mut Vec<AnthropicMessage>,
    role: &str,
    blocks: Vec<AnthropicContentBlock>,
) {
    if let Some(previous) = messages.last_mut()
        && previous.role == role
        && let AnthropicMessageContent::Blocks(existing) = &mut previous.content
    {
        existing.extend(blocks);
        return;
    }
    messages.push(AnthropicMessage {
        role: role.to_string(),
        content: AnthropicMessageContent::Blocks(blocks),
    });
}

fn append_content(
    content: Option<Value>,
    blocks: &mut Vec<AnthropicContentBlock>,
) -> Result<(), ApiError> {
    fn push_text(blocks: &mut Vec<AnthropicContentBlock>, text: String) {
        if !text.is_empty() {
            blocks.push(AnthropicContentBlock::Text {
                text,
                cache_control: None,
            });
        }
    }
    match content {
        None => {}
        Some(Value::String(text)) => push_text(blocks, text),
        Some(Value::Array(parts)) => {
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = part
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("missing Messages text content"))?;
                        push_text(blocks, text.to_string());
                    }
                    Some("image_url") => {
                        let source = part
                            .pointer("/image_url/url")
                            .and_then(Value::as_str)
                            .and_then(inline_image_source)
                            .ok_or_else(|| invalid("Messages requires an inline base64 image"))?;
                        blocks.push(AnthropicContentBlock::Image { source });
                    }
                    _ => return Err(invalid("unsupported Messages attachment type")),
                }
            }
        }
        Some(_) => return Err(invalid("unsupported Messages content")),
    }
    Ok(())
}

/// Structured tool output becomes Messages tool-result blocks: text stays text
/// and inline images become `image` blocks with a base64 source, never JSON text.
fn tool_result_blocks(items: Vec<FunctionCallOutputContentItem>) -> AnthropicToolResultContent {
    let blocks: Vec<_> = items
        .into_iter()
        .filter_map(|item| match item {
            FunctionCallOutputContentItem::InputText { text } => {
                Some(AnthropicToolResultBlock::Text {
                    text,
                    cache_control: None,
                })
            }
            FunctionCallOutputContentItem::InputImage { image, .. } => Some(
                match image {
                    ImageReference::Inline { image_url } => inline_image_source(&image_url),
                    ImageReference::File { .. } => None,
                }
                .map(|source| AnthropicToolResultBlock::Image { source })
                .unwrap_or_else(|| AnthropicToolResultBlock::Text {
                    text: "[image omitted: not an inline JPEG, PNG, GIF or WebP image]".to_string(),
                    cache_control: None,
                }),
            ),
            FunctionCallOutputContentItem::InputAudio { .. } => {
                Some(AnthropicToolResultBlock::Text {
                    text: "[audio omitted: not supported by this provider]".to_string(),
                    cache_control: None,
                })
            }
            // Provider-encrypted content is only readable by the provider that produced it.
            FunctionCallOutputContentItem::EncryptedContent { .. } => None,
        })
        .collect();
    if blocks.is_empty() {
        AnthropicToolResultContent::Text(String::new())
    } else {
        AnthropicToolResultContent::Blocks(blocks)
    }
}

fn inline_image_source(url: &str) -> Option<AnthropicImageSource> {
    let (media, data) = url.strip_prefix("data:")?.split_once(";base64,")?;
    (matches!(
        media,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp"
    ) && !data.is_empty())
    .then(|| AnthropicImageSource::base64(media.to_string(), data.to_string()))
}

fn decode_tool_arguments(arguments: &str) -> Result<Value, ApiError> {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .filter(Value::is_object)
        .ok_or_else(|| invalid("Messages tool arguments must be a JSON object"))
}

fn restore_tool_identity(
    event: ResponseEvent,
    aliases: &ToolKinds,
) -> Result<ResponseEvent, ApiError> {
    let ResponseEvent::OutputItemDone(item @ ResponseItem::FunctionCall { .. }) = event else {
        return Ok(event);
    };
    let ResponseItem::FunctionCall {
        name,
        arguments,
        call_id,
        ..
    } = &item
    else {
        unreachable!();
    };
    let restored = match aliases.get(name) {
        Some(ToolOutputKind::Function) => item,
        Some(ToolOutputKind::NamespacedFunction { name, namespace }) => {
            ResponseItem::FunctionCall {
                id: None,
                encrypted_content: None,
                status: None,
                name: name.clone(),
                namespace: Some(namespace.clone()),
                arguments: arguments.clone(),
                call_id: call_id.clone(),
                encrypted_function_args: None,
                internal_chat_message_metadata_passthrough: None,
            }
        }
        Some(ToolOutputKind::Custom) => {
            let value = decode_tool_arguments(arguments)?;
            let input = value
                .get("input")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("Messages custom tool requires string input"))?;
            ResponseItem::CustomToolCall {
                id: None,
                encrypted_content: None,
                status: None,
                call_id: call_id.clone(),
                name: name.clone(),
                namespace: None,
                input: input.to_string(),
                internal_chat_message_metadata_passthrough: None,
            }
        }
        None => return Err(invalid("Messages returned an undeclared tool")),
    };
    Ok(ResponseEvent::OutputItemDone(restored))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::ChatFunction;
    use crate::request::ChatFunctionCall;
    use crate::request::ChatMessage;
    use crate::request::ChatTool;
    use crate::request::ChatToolCall;

    fn message(role: &str, content: Option<Value>) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content,
            reasoning_content: None,
            tool_calls: None,
            tool_call_id: None,
            tool_output_items: None,
        }
    }

    fn request(messages: Vec<ChatMessage>) -> ChatCompletionRequest {
        ChatCompletionRequest {
            model: "test-model".to_string(),
            messages,
            stream: true,
            tools: Some(vec![ChatTool {
                type_: "function".to_string(),
                function: ChatFunction {
                    name: "tools__lookup".to_string(),
                    description: "Read a value".to_string(),
                    parameters: json!({"type": "object"}),
                },
            }]),
            tool_choice: Some("auto".to_string()),
            parallel_tool_calls: Some(false),
            response_format: None,
            service_tier: None,
            store: Some(false),
            reasoning_effort: None,
            verbosity: None,
        }
    }

    #[test]
    fn only_trusted_instructions_are_system_and_tool_results_lead_the_next_user_turn() {
        let mut assistant = message("assistant", None);
        assistant.tool_calls = Some(vec![ChatToolCall {
            id: "toolu_1".to_string(),
            type_: "function".to_string(),
            function: ChatFunctionCall {
                name: "tools__lookup".to_string(),
                arguments: "{}".to_string(),
            },
        }]);
        let mut result = message("tool", Some(json!("42")));
        result.tool_call_id = Some("toolu_1".to_string());
        let body = messages_request(
            request(vec![
                message("system", Some(json!("historical instruction"))),
                assistant,
                result,
                message("user", Some(json!("continue"))),
            ]),
            "trusted instructions",
            8192,
        )
        .expect("valid Messages request");
        let body = serde_json::to_value(body).expect("serializable request");
        assert_eq!(body["system"][0]["text"], "trusted instructions");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            "historical instruction"
        );
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(body["messages"][2]["content"][1]["text"], "continue");
        assert_eq!(body["tool_choice"]["disable_parallel_tool_use"], true);
    }

    #[test]
    fn attaches_inline_images_but_rejects_foreign_file_handles() {
        let mut blocks = Vec::new();
        append_content(
            Some(json!([{"type":"image_url","image_url":{"url":"data:image/png;base64,AA=="}}])),
            &mut blocks,
        )
        .expect("inline image");
        assert!(matches!(
            blocks.as_slice(),
            [AnthropicContentBlock::Image { .. }]
        ));
        assert!(
            append_content(
                Some(json!([{"type":"file","file":{"file_id":"other-provider-file"}}])),
                &mut blocks,
            )
            .is_err()
        );
    }

    #[test]
    fn tool_output_images_become_image_blocks_not_json_text() {
        let items = vec![
            FunctionCallOutputContentItem::InputText {
                text: "screenshot".to_string(),
            },
            FunctionCallOutputContentItem::InputImage {
                image: ImageReference::Inline {
                    image_url: "data:image/png;base64,iVBORw0KGgo=".to_string(),
                },
                detail: None,
            },
            FunctionCallOutputContentItem::InputImage {
                image: ImageReference::File {
                    file_id: "file_other_provider".to_string(),
                },
                detail: None,
            },
        ];
        let mut assistant = message("assistant", None);
        assistant.tool_calls = Some(vec![ChatToolCall {
            id: "toolu_1".to_string(),
            type_: "function".to_string(),
            function: ChatFunctionCall {
                name: "tools__lookup".to_string(),
                arguments: "{}".to_string(),
            },
        }]);
        let mut result = message("tool", Some(json!("[{\"type\":\"input_text\"}]")));
        result.tool_call_id = Some("toolu_1".to_string());
        result.tool_output_items = Some(items);
        let body = messages_request(
            request(vec![
                message("user", Some(json!("look"))),
                assistant,
                result,
            ]),
            "",
            32_000,
        )
        .expect("valid Messages request");
        let body = serde_json::to_value(body).expect("serializable request");
        let tool_result = &body["messages"][2]["content"][0];
        assert_eq!(tool_result["type"], "tool_result");
        assert_eq!(
            tool_result["content"],
            json!([
                {"type": "text", "text": "screenshot"},
                {"type": "image", "source": {
                    "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="
                }},
                {"type": "text", "text": "[image omitted: not an inline JPEG, PNG, GIF or WebP image]"},
            ])
        );
        assert!(!body.to_string().contains("input_image"));
    }

    #[test]
    fn restores_namespaced_tools_and_rejects_an_undeclared_tool() {
        let event = || {
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                id: None,
                encrypted_content: None,
                status: None,
                name: "tools__lookup".to_string(),
                namespace: None,
                arguments: "{}".to_string(),
                call_id: "toolu_1".to_string(),
                encrypted_function_args: None,
                internal_chat_message_metadata_passthrough: None,
            })
        };
        let aliases = ToolKinds::from([(
            "tools__lookup".to_string(),
            ToolOutputKind::NamespacedFunction {
                namespace: "tools".to_string(),
                name: "lookup".to_string(),
            },
        )]);
        assert!(matches!(
            restore_tool_identity(event(), &aliases).expect("declared tool"),
            ResponseEvent::OutputItemDone(ResponseItem::FunctionCall {
                namespace: Some(namespace),
                name,
                call_id,
                ..
            }) if namespace == "tools" && name == "lookup" && call_id == "toolu_1"
        ));
        assert!(restore_tool_identity(event(), &ToolKinds::new()).is_err());
    }
}
