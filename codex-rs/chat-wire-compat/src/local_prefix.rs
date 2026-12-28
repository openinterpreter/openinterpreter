//! Private, bounded Local prefill. Never enter the event stream, tool loop,
//! history, usage handling or authenticated provider transport.
use super::LocalPrefix;
use super::stock_instructions;
use crate::request::convert_request;
use codex_api::ResponsesApiRequest;
use codex_protocol::models::ContentItem;
use codex_protocol::models::ResponseItem;
use serde_json::Value;
use serde_json::json;

const RESPONSE_LIMIT: usize = 64 * 1024;

pub(super) fn supports(id: &str, digest: &str) -> bool {
    // Only these reviewed GGUF templates lead with the system text, both
    // with and without tools. Bind each catalog ID to its verified bytes.
    matches!(
        (id, digest),
        (
            "unsloth/Qwen3-1.7B-GGUF:Q4_K_M",
            "b139949c5bd74937ad8ed8c8cf3d9ffb1e99c866c823204dc42c0d91fa181897"
        ) | (
            "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M",
            "1d9614638d18024d0fbb36575a15f1302a3adf044df10345688ec4f6e1c4ff32"
        )
    )
}

fn request(model: &str, version: LocalPrefix) -> ResponsesApiRequest {
    ResponsesApiRequest {
        model: model.to_owned(),
        input: vec![ResponseItem::Message {
            id: None,
            encrypted_content: None,
            status: None,
            role: "system".into(),
            content: vec![ContentItem::InputText {
                text: stock_instructions(version).to_owned(),
            }],
            phase: None,
            internal_chat_message_metadata_passthrough: None,
        }],
        stream: false,
        tools: None,
        tool_choice: "auto".into(),
        parallel_tool_calls: false,
        store: false,
        reasoning: None,
        stream_options: None,
        include: Vec::new(),
        service_tier: None,
        prompt_cache_key: None,
        prompt_cache_options: None,
        client_metadata: None,
        access_programs: None,
        request_country: Default::default(),
        text: None,
    }
}

fn body(model: &str, version: LocalPrefix) -> Option<Value> {
    let (mut chat, _) = convert_request(&request(model, version)).ok()?;
    chat.tool_choice = None;
    chat.parallel_tool_calls = None;
    let mut value = serde_json::to_value(chat).ok()?;
    value["cache_prompt"] = json!(true);
    value["max_tokens"] = json!(1);
    value["n"] = json!(1);
    Some(value)
}

pub(super) async fn send(url: &str, id: &str, version: LocalPrefix) -> bool {
    // The runtime validates this exact catalog URL against the owned listener
    // before polling us. No retries, redirects, proxy or caller headers.
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
    else {
        return false;
    };
    let Some(bytes) = body(id, version).and_then(|body| serde_json::to_vec(&body).ok()) else {
        return false;
    };
    let Ok(response) = client
        .post(format!("{url}/chat/completions"))
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(bytes)
        .send()
        .await
    else {
        return false;
    };
    discard(response).await
}

// Never parse, concatenate, log or forward generated content or usage.
async fn discard(mut response: reqwest::Response) -> bool {
    if response.status() != http::StatusCode::OK {
        return false;
    }
    let mut remaining = RESPONSE_LIMIT;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= remaining => remaining -= chunk.len(),
            Ok(None) => return remaining < RESPONSE_LIMIT,
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reviewed_catalog_pairs_are_eligible() {
        let provider = codex_model_provider_info::built_in_model_providers(None)
            .remove("local")
            .unwrap();
        let catalog = provider.bundled_compat_catalog().unwrap();
        let mut eligible = 0;
        for entry in &catalog.models {
            let Some(artifact) = &entry.gguf else {
                continue;
            };
            let reviewed = matches!(
                entry.id.as_str(),
                "unsloth/Qwen3-1.7B-GGUF:Q4_K_M" | "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M"
            );
            assert_eq!(supports(&entry.id, &artifact.sha256), reviewed);
            assert!(!supports(&entry.id, "different-artifact"));
            assert!(!supports("unreviewed-template", &artifact.sha256));
            if reviewed {
                eligible += 1;
            }
        }
        assert_eq!(eligible, 2);
    }

    #[test]
    fn one_token_with_only_the_same_leading_system_message() {
        for (version, bytes, lines) in [
            (LocalPrefix::SimpleV1, 4421, 18),
            (LocalPrefix::AdvancedV1, 11895, 88),
        ] {
            let literal = stock_instructions(version);
            assert_eq!(literal.len(), bytes);
            assert_eq!(literal.matches('\n').count(), lines);
            assert!(!literal.ends_with('\n'));
            for model in [
                "unsloth/Qwen3-1.7B-GGUF:Q4_K_M",
                "Qwen/Qwen2.5-Coder-0.5B-Instruct-GGUF:Q4_K_M",
            ] {
                let warm = body(model, version).unwrap();
                let mut real = request(model, version);
                real.stream = true;
                real.tools = Some(crate::request::responses_api_tools(vec![json!({
                    "type": "function", "name": "inert_fixture",
                    "description": "synthetic", "parameters": {"type": "object"}
                })]));
                real.input.push(ResponseItem::Message {
                    id: None,
                    encrypted_content: None,
                    status: None,
                    role: "user".into(),
                    content: vec![ContentItem::InputText {
                        text: "synthetic variable".into(),
                    }],
                    phase: None,
                    internal_chat_message_metadata_passthrough: None,
                });
                let (real, _) = convert_request(&real).unwrap();
                assert_eq!(real.messages.len(), 2);
                assert!(real.tools.is_some());
                let expected = json!({
                    "model": model, "messages": [&real.messages[0]], "store": false,
                    "stream": false, "cache_prompt": true, "max_tokens": 1, "n": 1
                });
                // Do not include the prompt in assertion diagnostics.
                assert!(warm == expected);
                assert!(warm["messages"][0]["role"] == "system");
                assert!(warm["messages"][0]["content"].as_str() == Some(literal));
            }
        }
    }

    #[tokio::test]
    async fn discard_has_only_a_bounded_transport_result() {
        let reply = |status: u16, body: Vec<u8>| {
            reqwest::Response::from(http::Response::builder().status(status).body(body).unwrap())
        };
        let data = br#"{"choices":[{"message":{"content":"synthetic"}}],"usage":{}}"#;
        assert!(discard(reply(200, data.to_vec())).await);
        assert!(!discard(reply(500, data.to_vec())).await);
        assert!(!discard(reply(200, Vec::new())).await);
        assert!(!discard(reply(200, vec![0; RESPONSE_LIMIT + 1])).await);
    }
}
