//! Project winning invocation and profile choices before building thread request overrides.
//! Other layers can shadow launch choices but must never supply request defaults.

use super::ThreadParamsMode;
use super::web_search;
use codex_config::ConfigLayerSource;
use codex_config::ConfigLayerStack;
use codex_features::Features;

use std::collections::HashMap;

pub(super) fn is_launch_source(source: &ConfigLayerSource) -> bool {
    matches!(
        source,
        ConfigLayerSource::SessionFlags
            | ConfigLayerSource::User {
                profile: Some(_),
                ..
            }
    )
}

pub(crate) fn launch_value<'a>(layers: &'a ConfigLayerStack, key: &str) -> Option<&'a toml::Value> {
    let layer = layers
        .layers_high_to_low()
        .find(|layer| layer.config.get(key).is_some())?;
    is_launch_source(&layer.name).then(|| &layer.config[key])
}

pub(crate) struct LaunchOverrides {
    pub(super) service_tier: Option<Option<String>>,
    pub(super) model: Option<String>,
    pub(super) effort: Option<serde_json::Value>,
    overrides: HashMap<String, serde_json::Value>,
}

impl LaunchOverrides {
    pub(super) fn capture(
        layers: &ConfigLayerStack,
        features: &Features,
        thread_params_mode: ThreadParamsMode,
        bypass_hook_trust: bool,
    ) -> Self {
        let mut session_config = toml::Value::Table(toml::Table::new());
        for layer in layers.layers_low_to_high() {
            if matches!(&layer.name, ConfigLayerSource::SessionFlags) {
                codex_config::merge_toml_values(&mut session_config, &layer.config);
            }
        }
        let mut overrides: HashMap<_, _> = session_config
            .as_table()
            .into_iter()
            .flatten()
            .filter(|(key, _)| {
                matches!(
                    key.as_str(),
                    "allow_login_shell"
                        | "default_permissions"
                        | "features"
                        | "network"
                        | "permissions"
                        | "personality"
                        | "sandbox_workspace_write"
                        | "shell_environment_policy"
                        | "suppress_unstable_features_warning"
                )
            })
            .filter_map(|(key, value)| {
                serde_json::to_value(value)
                    .ok()
                    .map(|value| (key.clone(), value))
            })
            .collect();
        // Only winning launch choices may replace server defaults or saved thread settings.
        let origins = layers.origins();
        let effective = layers.effective_config();
        web_search::apply_launch_override(
            features,
            thread_params_mode,
            &effective,
            &origins,
            &mut overrides,
        );
        let is_launch = |key: &str| {
            origins
                .get(key)
                .is_some_and(|origin| is_launch_source(&origin.name))
        };
        for key in ["model_reasoning_summary", "model_verbosity"] {
            if is_launch(key) {
                overrides.insert(key.to_string(), serde_json::json!(effective[key]));
            }
        }
        if thread_params_mode == ThreadParamsMode::Embedded && is_launch("harness") {
            overrides.insert("harness".into(), serde_json::json!(effective["harness"]));
        }
        if is_launch("features.concurrent_reasoning_summaries") {
            overrides
                .entry("features".to_string())
                .or_insert_with(|| serde_json::json!({}))["concurrent_reasoning_summaries"] =
                serde_json::json!(effective["features"]["concurrent_reasoning_summaries"]);
        }
        if bypass_hook_trust {
            overrides.insert("bypass_hook_trust".into(), true.into());
        }
        Self {
            service_tier: None,
            model: None,
            effort: None,
            overrides,
        }
    }

    // Only fresh threads opt out. Resuming or forking must preserve existing goals.
    pub(super) fn disable_goals(&mut self) {
        // A new features table would replace unrelated server-side feature overrides.
        if let Some(features) = self.overrides.get_mut("features") {
            features["goals"] = false.into();
        } else {
            self.overrides.insert("features.goals".into(), false.into());
        }
    }

    pub(super) fn into_request(mut self) -> Option<HashMap<String, serde_json::Value>> {
        if let Some(effort) = self.effort {
            self.overrides
                .insert("model_reasoning_effort".into(), effort);
        }
        (!self.overrides.is_empty()).then_some(self.overrides)
    }

    pub(super) fn for_launch(
        layers: &ConfigLayerStack,
        features: &Features,
        mode: ThreadParamsMode,
        bypass_hook_trust: bool,
        choices: &super::StartupLaunchChoices,
    ) -> Self {
        let mut launch = Self::capture(layers, features, mode, bypass_hook_trust);
        if mode == ThreadParamsMode::Embedded
            && let Some(harness) = choices.harness
        {
            launch
                .overrides
                .insert("harness".into(), serde_json::json!(harness));
        }
        Self {
            model: choices.model.clone(),
            effort: choices.effort.clone(),
            service_tier: choices.service_tier.clone(),
            ..launch
        }
    }

    // Lifecycle adapter for directory-specific launch layers and deliberate session settings.
    // Fresh starts and cold resumes select model and effort independently before serialization.
    pub(crate) fn for_session(
        config: &crate::legacy_core::config::Config,
        mode: ThreadParamsMode,
    ) -> Self {
        let mut launch = Self::capture(
            &config.config_layer_stack,
            config.features.get(),
            mode,
            config.bypass_hook_trust,
        );
        launch.service_tier = config.service_tier.clone().map(Some);
        if mode.settings_owner() == super::ThreadSettingsOwner::Client {
            launch.model = config.model.clone();
        }
        launch.effort = config
            .model_reasoning_effort
            .as_ref()
            .map(|effort| serde_json::json!(effort));
        launch
    }
}

pub(crate) fn launch_tier(layers: &ConfigLayerStack) -> Option<String> {
    launch_value(layers, "service_tier")?
        .as_str()
        .map(crate::service_tier_resolution::normalize_tier)
}

#[cfg(test)]
mod harness_tests {
    use super::*;

    #[test]
    fn interpreter_harness_override_is_local_to_the_selected_launch() {
        let layers = ConfigLayerStack::default()
            .with_session_config(toml::from_str("harness = 'codex'").unwrap())
            .unwrap();
        let mut choices = super::super::StartupLaunchChoices::default();
        let original = LaunchOverrides::for_launch(
            &layers,
            &Features::default(),
            ThreadParamsMode::Embedded,
            false,
            &choices,
        )
        .into_request()
        .unwrap();
        assert_eq!(original["harness"], "codex");
        choices.harness = Some(codex_config::harness::Harness::Minimal);
        for mode in [
            ThreadParamsMode::Embedded,
            ThreadParamsMode::Remote,
            ThreadParamsMode::Cloud,
        ] {
            let overrides =
                LaunchOverrides::for_launch(&layers, &Features::default(), mode, false, &choices)
                    .into_request()
                    .unwrap_or_default();
            assert_eq!(
                overrides.get("harness"),
                (mode == ThreadParamsMode::Embedded).then_some(&serde_json::json!("minimal"))
            );
        }
    }

    #[tokio::test]
    async fn interpreter_harness_fresh_launch_and_resume_preserve_their_own_selection() {
        use super::super::ResumeModelSettings;
        use super::super::StartupLaunchChoices;
        use super::super::thread_resume_params_from_config;
        use super::super::thread_start_params_from_config;
        use crate::legacy_core::config::ConfigBuilder;
        use crate::resume_permissions::ResumePermissions;
        use codex_config::harness::Harness;
        use codex_protocol::ThreadId;

        let home = tempfile::tempdir().unwrap();
        let config = ConfigBuilder::default()
            .codex_home(home.path().to_path_buf())
            .cli_overrides(vec![("harness".into(), "minimal".into())])
            .build()
            .await
            .unwrap();
        let mode = ThreadParamsMode::Embedded;
        let mut choices = StartupLaunchChoices::default();
        choices.harness = Some(Harness::Terminus);
        let fresh = |choices: &StartupLaunchChoices| {
            let launch = LaunchOverrides::for_launch(
                &config.config_layer_stack,
                config.features.get(),
                mode,
                false,
                choices,
            );
            thread_start_params_from_config(launch, &config, mode, None, None)
        };
        assert_eq!(fresh(&choices).config.unwrap()["harness"], "terminus");
        assert_eq!(
            fresh(&StartupLaunchChoices::default()).config.unwrap()["harness"],
            "minimal"
        );
        let resume = |settings| {
            thread_resume_params_from_config(
                LaunchOverrides::for_session(&config, mode),
                config.clone(),
                ThreadId::new(),
                mode,
                None,
                settings,
                ResumePermissions::CURRENT_CONFIG,
            )
        };
        assert_eq!(
            resume(ResumeModelSettings::RestoreFromThread)
                .config
                .unwrap()["harness"],
            "minimal"
        );
        assert!(
            resume(ResumeModelSettings::PreserveExistingThread)
                .config
                .is_none()
        );
    }
}
