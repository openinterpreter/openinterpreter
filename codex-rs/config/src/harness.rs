//! Interpreter Code harness selection. Resolve on every step, since both model
//! switches and routed models can change the model without changing providers.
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
}

impl Harness {
    pub fn uses_minimal(self, model: &str) -> bool {
        match self {
            Self::Auto => !is_openai_model(model),
            Self::Codex => false,
            Self::Minimal => true,
        }
    }
}

fn is_openai_model(model: &str) -> bool {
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
    matches!(family, "gpt" | "chatgpt" | "codex" | "o1" | "o3" | "o4")
        || (!leaf.is_empty() && id.rsplit('/').nth(1) == Some("openai"))
}

#[cfg(test)]
mod tests {
    use super::Harness;

    #[test]
    fn interpreter_harness_follows_the_active_model_across_routes_and_switches() {
        for (model, minimal) in [
            ("gpt-5.4", false),
            ("moonshotai/kimi-k3", true),
            ("openrouter/openai/o3-mini:high", false),
            ("openai-compatible/vendor/model", true),
            ("global.openai.gpt-6.1-sol", false),
            ("accounts/fireworks/models/gpt-oss-120b", false),
            ("Qwen/Qwen2.5-Coder-GGUF:Q4_K_M", true),
            ("OpenAI/future-model", false),
            ("not-gpt-5", true),
            ("notopenai.gpt-5", true),
            ("openai.gpt-5", false),
            ("openai/gpt-oss-20b", false),
            ("openrouter/anthropic/claude", true),
            ("o30", true),
            ("codex-mini-latest", false),
            ("", true),
        ] {
            assert_eq!(Harness::Auto.uses_minimal(model), minimal, "{model}");
            assert!(!Harness::Codex.uses_minimal(model));
            assert!(Harness::Minimal.uses_minimal(model));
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
        ] {
            assert_eq!(
                toml::from_str::<ConfigToml>(value).unwrap().harness,
                expected
            );
        }
        assert!(toml::from_str::<ConfigToml>("harness = 'native'").is_err());
    }
}
