//! Bundled provider metadata. This crate neither registers a runtime transport
//! nor looks up credentials; consumers choose how to enable catalogue entries.

use codex_protocol::openai_models::InputModality;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CatalogWireApi {
    Chat,
    Messages,
    Responses,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct BundledProviderCatalogEntry {
    pub id: String,
    pub name: String,
    pub env_key: Option<String>,
    pub base_url: String,
    pub wire_api: CatalogWireApi,
    pub env_http_headers: Option<HashMap<String, String>>,
    pub models: Vec<BundledProviderModelEntry>,
    pub sort_priority: u16,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct BundledProviderModelEntry {
    pub id: String,
    pub gguf: Option<GgufArtifact>,
    pub display_name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub thinking_toggle: bool,
    #[serde(default)]
    pub input_modalities: Vec<InputModality>,
    pub context_window: Option<i64>,
    pub priority: i32,
}

/// Pinned public file metadata. Missing values stay unusable without
/// preventing the rest of the bundled catalogue from loading.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct GgufArtifact {
    pub revision: String,
    pub filename: String,
    pub expected_bytes: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
struct Catalog {
    providers: Vec<BundledProviderCatalogEntry>,
}

pub fn bundled_provider_catalog() -> &'static [BundledProviderCatalogEntry] {
    static CATALOG: OnceLock<Catalog> = OnceLock::new();
    &CATALOG
        .get_or_init(|| {
            serde_json::from_str(include_str!("../provider_catalog.json"))
                .expect("bundled provider catalogue must parse")
        })
        .providers
}

pub fn bundled_provider_catalog_entry(id: &str) -> Option<&'static BundledProviderCatalogEntry> {
    static INDEX: OnceLock<HashMap<&'static str, &'static BundledProviderCatalogEntry>> =
        OnceLock::new();
    INDEX
        .get_or_init(|| {
            bundled_provider_catalog()
                .iter()
                .map(|provider| (provider.id.as_str(), provider))
                .collect()
        })
        .get(id)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn providers_and_models_are_unique_within_their_own_namespace() {
        let mut provider_ids = HashSet::new();
        for provider in bundled_provider_catalog() {
            assert!(provider_ids.insert(provider.id.as_str()), "{}", provider.id);
            assert_eq!(bundled_provider_catalog_entry(&provider.id), Some(provider));
            assert!(!provider.models.is_empty(), "{}", provider.id);
            let mut model_ids = HashSet::new();
            for model in &provider.models {
                assert!(
                    model_ids.insert(model.id.as_str()),
                    "{} duplicates {}",
                    provider.id,
                    model.id
                );
            }
        }
        assert!(!provider_ids.is_empty());
        assert!(bundled_provider_catalog_entry("unknown-provider").is_none());
    }

    #[test]
    fn preserves_wire_protocol_and_provider_identity() {
        for (id, wire_api) in [
            ("anthropic", CatalogWireApi::Messages),
            ("zai-zcode", CatalogWireApi::Messages),
            ("minimax", CatalogWireApi::Messages),
            ("deepseek", CatalogWireApi::Chat),
            ("github-copilot", CatalogWireApi::Chat),
        ] {
            let provider = bundled_provider_catalog_entry(id).expect("bundled provider");
            assert_eq!(provider.wire_api, wire_api, "{id}");
        }
    }
}
