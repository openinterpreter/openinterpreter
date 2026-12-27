//! Workstation discovery reads catalog snapshots without starting a provider or refreshing auth.

use super::CatalogRequestProcessor;
use super::invalid_request;
use super::supported_models;
use crate::config_manager_service::valid_endpoint;
use codex_app_server_protocol::ClientResponsePayload;
use codex_app_server_protocol::InterpreterModelListParams;
use codex_app_server_protocol::InterpreterModelListResponse;
use codex_app_server_protocol::InterpreterProvider;
use codex_app_server_protocol::InterpreterProviderListParams;
use codex_app_server_protocol::InterpreterProviderListResponse;
use codex_app_server_protocol::JSONRPCErrorError;
use codex_app_server_protocol::ModelProviderError;
use codex_app_server_protocol::WireApiDto;
use codex_model_provider_info::LMSTUDIO_OSS_PROVIDER_ID;
use codex_model_provider_info::ModelProviderInfo;
use codex_model_provider_info::OLLAMA_OSS_PROVIDER_ID;
use codex_model_provider_info::OPENAI_PROVIDER_ID;
use codex_model_provider_info::WireApi;
use codex_models_manager::manager::RefreshStrategy;

// The bundled Local entry preserves old selections. It has no acquisition or startup
// path here. An explicitly configured gateway using the same id is still usable.
fn is_bundled_local(provider: &ModelProviderInfo) -> bool {
    provider
        .bundled_compat_catalog()
        .is_some_and(|entry| entry.id == "local")
}

impl CatalogRequestProcessor {
    pub(crate) async fn interpreter_provider_list(
        &self,
        params: InterpreterProviderListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        // Use the policy-filtered, merged provider map. Never serialize the config
        // itself (or a loader diagnostic, which may contain the offending value).
        let config = self
            .config_manager
            .load_non_project_config()
            .await
            .map_err(|_| invalid_request("Could not load provider configuration"))?;
        let layers = &config.config_layer_stack;
        let effective = layers.effective_config();
        let definitions = effective.get("model_providers");
        let mut data = Vec::new();
        for (id, provider) in &config.model_providers {
            if layers
                .required_model_provider()
                .is_some_and(|required| required != id)
                || is_bundled_local(provider)
            {
                continue;
            }
            let current = id == &config.model_provider_id;
            let configured = current
                || id == OPENAI_PROVIDER_ID
                || definitions.is_some_and(|table| table.get(id.as_str()).is_some());
            if !configured && !params.include_unconfigured.unwrap_or(true) {
                continue;
            }
            let (wire_api, description) = match provider.wire_api {
                WireApi::Responses => (WireApiDto::Responses, "Responses API"),
                WireApi::Chat => (WireApiDto::Chat, "Chat Completions"),
                WireApi::Messages => (WireApiDto::Messages, "Messages API"),
            };
            let name = match id.as_str() {
                OLLAMA_OSS_PROVIDER_ID => "Ollama",
                LMSTUDIO_OSS_PROVIDER_ID => "LM Studio",
                _ if provider.name.is_empty() => id,
                _ => &provider.name,
            };
            data.push(InterpreterProvider {
                id: id.clone(),
                name: name.to_owned(),
                description: description.to_owned(),
                is_current: current,
                is_default: current,
                configured,
                base_url: provider
                    .base_url
                    .as_deref()
                    .filter(|url| valid_endpoint(url))
                    .map(str::to_owned),
                wire_api: Some(wire_api),
                env_key: provider
                    .env_key
                    .as_ref()
                    .filter(|key| {
                        key.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic())
                            && key.bytes().all(|c| c == b'_' || c.is_ascii_alphanumeric())
                    })
                    .cloned(),
            });
        }
        data.sort_by(|a, b| {
            b.is_current
                .cmp(&a.is_current)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(Some(InterpreterProviderListResponse { data }.into()))
    }

    pub(crate) async fn interpreter_model_list(
        &self,
        params: InterpreterModelListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let source = self
            .model_list_source(params.model_provider.as_deref())
            .await;
        let (config, manager) = match source {
            Ok(source) => source,
            Err(error) => {
                // Legacy clients expect an empty list for unknown provider IDs. Policy
                // refusals and configuration failures must remain errors.
                let reason = error
                    .get_ref()
                    .and_then(|source| source.downcast_ref::<ModelProviderError>());
                if matches!(
                    reason,
                    Some(ModelProviderError::ModelProviderNotConfigured { .. })
                ) && params.model_provider.is_some()
                {
                    return Ok(Some(
                        InterpreterModelListResponse { data: Vec::new() }.into(),
                    ));
                }
                return Err(invalid_request("Could not resolve model provider"));
            }
        };
        let data = if is_bundled_local(&config.model_provider) {
            Vec::new()
        } else {
            // Even offline cache refresh can resolve credentials. Only use the
            // current in-memory snapshot and the same visibility rules as model/list.
            let presets = self
                .model_catalog
                .list_models_from_snapshot(config, manager, RefreshStrategy::InMemory)
                .await
                .map_err(|_| invalid_request("Model catalog unavailable under current policy"))?;
            supported_models(presets, params.include_hidden.unwrap_or_default())
        };
        Ok(Some(InterpreterModelListResponse { data }.into()))
    }
}
