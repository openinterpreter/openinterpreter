use super::*;
use crate::create_model_provider;
use codex_model_provider_info::ModelProviderCapabilities;
use pretty_assertions::assert_eq;

#[test]
fn capability_overrides_preserve_unspecified_provider_defaults() {
    for info in [
        ModelProviderInfo::default(),
        ModelProviderInfo::create_openai_provider(/*base_url*/ None),
        ModelProviderInfo {
            name: "Azure".to_string(),
            ..Default::default()
        },
    ] {
        let defaults = create_model_provider(info.clone(), /*auth_manager*/ None).capabilities();
        let provider = create_model_provider(
            ModelProviderInfo {
                capabilities: Some(ModelProviderCapabilities {
                    external_web_access: Some(false),
                    ..Default::default()
                }),
                ..info
            },
            /*auth_manager*/ None,
        );
        assert_eq!(
            provider.capabilities(),
            ProviderCapabilities {
                external_web_access: false,
                ..defaults
            },
        );
    }
}

#[test]
fn compatibility_wires_do_not_offer_hosted_tools() {
    for wire_api in [WireApi::Chat, WireApi::Messages] {
        let provider = create_model_provider(
            ModelProviderInfo {
                name: "Compat".to_string(),
                base_url: Some("http://vllm:8000/v1".to_string()),
                wire_api,
                ..Default::default()
            },
            /*auth_manager*/ None,
        );
        let capabilities = provider.capabilities();
        assert!(!capabilities.web_search, "{wire_api}");
        assert!(!capabilities.image_generation, "{wire_api}");
    }
    let responses = create_model_provider(ModelProviderInfo::default(), /*auth_manager*/ None);
    assert!(responses.capabilities().web_search);
    assert!(responses.capabilities().image_generation);
}
