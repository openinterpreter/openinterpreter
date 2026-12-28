//! Interpreter Code harness selection. Resolve on every step, since both model
//! switches and routed models can change the model without changing providers.
use codex_model_provider_info::ModelProviderInfo;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    #[default]
    Auto,
    Codex,
    Minimal,
    Terminus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HarnessMode {
    Codex,
    Minimal,
    Terminus,
}

/// The picker and discovery must enumerate only executable modes.
pub struct HarnessDefinition {
    pub selection: Harness,
    pub name: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

impl HarnessMode {
    pub fn definition(self) -> HarnessDefinition {
        match self {
            Self::Codex => HarnessDefinition {
                selection: Harness::Codex,
                name: "codex",
                label: "Codex",
                description: "Use the full upstream prompt and tools",
            },
            Self::Minimal => HarnessDefinition {
                selection: Harness::Minimal,
                name: "minimal",
                label: "Simple",
                description: "Use a short default prompt with shell and patch tools",
            },
            Self::Terminus => HarnessDefinition {
                selection: Harness::Terminus,
                name: "terminus",
                label: "Terminus",
                description: "Run one terminal action at a time and confirm completion",
            },
        }
    }
}

impl Harness {
    pub const MODES: [HarnessMode; 3] = [
        HarnessMode::Codex,
        HarnessMode::Minimal,
        HarnessMode::Terminus,
    ];

    pub fn resolve(self, model: &str, provider: Option<&ModelProviderInfo>) -> HarnessMode {
        if self == Self::Auto {
            let catalog_id = provider
                .and_then(ModelProviderInfo::bundled_compat_catalog)
                .map(|entry| entry.id.as_str());
            match (catalog_id, model) {
                // A gateway can reuse the id "local". Only the bundled route is Local.
                (Some("local"), _) => return HarnessMode::Minimal,
                // These catalog aliases do not start with the model family.
                (Some("nano-gpt"), "azure-gpt-4o" | "azure-gpt-4o-mini")
                | (Some("xpersona"), "xpersona-gpt-5.5") => return HarnessMode::Codex,
                _ => {}
            }
        }
        match self {
            Self::Auto if is_gpt_model(model) => HarnessMode::Codex,
            Self::Auto | Self::Minimal => HarnessMode::Minimal,
            Self::Codex => HarnessMode::Codex,
            Self::Terminus => HarnessMode::Terminus,
        }
    }
}

fn is_gpt_model(model: &str) -> bool {
    // Match the model family, never the endpoint, wire API or a substring in
    // the router's name. Catalogs use both path and Bedrock-style dotted IDs.
    let id = model.trim().to_ascii_lowercase();
    let leaf = id.rsplit('/').next().unwrap_or_default();
    let leaf = leaf.rsplit_once(".openai.").map_or(leaf, |(_, name)| name);
    let leaf = leaf
        .strip_prefix("openai.")
        .or_else(|| leaf.strip_prefix("openai-"))
        .unwrap_or(leaf);
    let family = leaf.split(['-', ':', '@']).next().unwrap_or_default();
    matches!(family, "gpt" | "chatgpt")
}

#[cfg(test)]
mod tests {
    use super::Harness;
    use super::HarnessMode;

    #[test]
    fn interpreter_harness_follows_the_active_model_across_routes_and_switches() {
        for (model, minimal) in [
            ("gpt-5.4", false),
            ("moonshotai/kimi-k3", true),
            ("openrouter/openai/o3-mini:high", true),
            ("openai/o1", true),
            ("openai/o4-mini", true),
            ("openai/whisper-1", true),
            ("openai-compatible/gpt-4.1", false),
            ("router/openai/chatgpt-4o-latest", false),
            ("OpenAI-GPT-5-Codex", false),
            ("gptish", true),
            ("openai-compatible/vendor/model", true),
            ("global.openai.gpt-6.1-sol", false),
            ("accounts/fireworks/models/gpt-oss-120b", false),
            ("Qwen/Qwen2.5-Coder-GGUF:Q4_K_M", true),
            ("OpenAI/future-model", true),
            ("not-gpt-5", true),
            ("notopenai.gpt-5", true),
            ("openai.gpt-5", false),
            ("openai/gpt-oss-20b", false),
            ("openrouter/anthropic/claude", true),
            ("o30", true),
            ("codex-mini-latest", true),
            ("", true),
        ] {
            let expected = if minimal {
                HarnessMode::Minimal
            } else {
                HarnessMode::Codex
            };
            assert_eq!(Harness::Auto.resolve(model, None), expected, "{model}");
            for mode in Harness::MODES {
                assert_eq!(mode.definition().selection.resolve(model, None), mode);
            }
        }
    }

    #[test]
    fn interpreter_harness_config_is_typed_and_rejects_retired_modes() {
        use crate::config_toml::ConfigToml;
        for (value, expected) in [
            ("", None),
            ("harness = 'auto'", Some(Harness::Auto)),
            ("harness = 'minimal'", Some(Harness::Minimal)),
            ("harness = 'codex'", Some(Harness::Codex)),
            ("harness = 'terminus'", Some(Harness::Terminus)),
        ] {
            assert_eq!(
                toml::from_str::<ConfigToml>(value).unwrap().harness,
                expected
            );
        }
        assert_eq!(
            Harness::MODES.map(|m| m.definition().name),
            ["codex", "minimal", "terminus"]
        );
        for mode in Harness::MODES {
            let definition = mode.definition();
            assert_ne!(definition.selection, Harness::Auto);
            assert_eq!(
                serde_json::to_value(definition.selection).unwrap(),
                definition.name
            );
        }
        for name in ["native", "claude-code", "terminus-2", ""] {
            assert!(toml::from_str::<ConfigToml>(&format!("harness = '{name}'")).is_err());
        }
    }

    #[test]
    fn interpreter_harness_gpt_aliases_require_the_exact_catalog_route() {
        let providers = codex_model_provider_info::built_in_model_providers(None);
        for (id, alias) in [
            ("nano-gpt", "azure-gpt-4o"),
            ("nano-gpt", "azure-gpt-4o-mini"),
            ("xpersona", "xpersona-gpt-5.5"),
        ] {
            let provider = &providers[id];
            let catalog = provider.bundled_compat_catalog().unwrap();
            assert!(catalog.models.iter().any(|entry| entry.id == alias));
            assert_eq!(
                Harness::Auto.resolve(alias, Some(provider)),
                HarnessMode::Codex
            );
            for mode in Harness::MODES {
                assert_eq!(
                    mode.definition().selection.resolve(alias, Some(provider)),
                    mode
                );
            }
            let mut gateway = provider.clone();
            gateway.base_url = Some("https://gateway.example.test/v1".into());
            for other in [None, Some(&gateway), Some(&providers["local"])] {
                assert_eq!(Harness::Auto.resolve(alias, other), HarnessMode::Minimal);
            }
            for model in [format!("router/{alias}"), format!("{alias}-other")] {
                assert_eq!(
                    Harness::Auto.resolve(&model, Some(provider)),
                    HarnessMode::Minimal
                );
            }
        }
    }

    #[test]
    fn interpreter_harness_local_requires_the_bundled_endpoint() {
        let providers = codex_model_provider_info::built_in_model_providers(None);
        let local = &providers["local"];
        let catalog = local.bundled_compat_catalog().unwrap();
        assert!(!catalog.models.is_empty());
        for entry in &catalog.models {
            assert_eq!(
                Harness::Auto.resolve(&entry.id, Some(local)),
                HarnessMode::Minimal
            );
        }
        for model in ["", "openai/gpt-synthetic", "vendor/coder"] {
            assert_eq!(
                Harness::Auto.resolve(model, Some(local)),
                HarnessMode::Minimal
            );
            for mode in Harness::MODES {
                assert_eq!(
                    mode.definition().selection.resolve(model, Some(local)),
                    mode
                );
            }
        }
        let mut gateway = local.clone();
        gateway.base_url = Some("https://gateway.example.test/v1".into());
        assert_eq!(
            Harness::Auto.resolve("openai/gpt-synthetic", Some(&gateway)),
            HarnessMode::Codex
        );
    }
}
