use super::*;
use crate::model_catalog::ModelCatalog;
use codex_config::ConfigPathContext;
use codex_core::config::permission_profile_catalog;
use codex_hooks::HookListEntryHandler;
use codex_utils_absolute_path::AbsolutePathBufGuard;
use codex_utils_path_uri::PathConvention;
use codex_utils_path_uri::PathUri;
use futures::StreamExt;

#[derive(Clone)]
pub(crate) struct CatalogRequestProcessor {
    pub(super) outgoing: Arc<OutgoingMessageSender>,
    pub(super) skills_watcher: Arc<SkillsWatcher>,
    pub(super) thread_manager: Arc<ThreadManager>,
    pub(super) auth_manager: Arc<AuthManager>,
    pub(super) config: Arc<Config>,
    pub(super) config_manager: ConfigManager,
    model_catalog: Arc<ModelCatalog>,
}

const SKILLS_LIST_CWD_CONCURRENCY: usize = 5;

fn skills_to_info(
    skills: &[codex_skills::SkillMetadata],
    disabled_paths: &HashSet<AbsolutePathBuf>,
) -> Vec<codex_app_server_protocol::SkillMetadata> {
    skills
        .iter()
        .map(|skill| {
            let enabled = !disabled_paths.contains(&skill.path_to_skills_md);
            codex_app_server_protocol::SkillMetadata {
                name: skill.name.clone(),
                description: skill.description.clone(),
                short_description: skill.short_description.clone(),
                interface: skill.interface.clone().map(|interface| {
                    codex_app_server_protocol::SkillInterface {
                        display_name: interface.display_name,
                        short_description: interface.short_description,
                        icon_small: interface.icon_small,
                        icon_large: interface.icon_large,
                        icon_small_url: None,
                        icon_large_url: None,
                        brand_color: interface.brand_color,
                        default_prompt: interface.default_prompt,
                    }
                }),
                dependencies: skill.dependencies.clone().map(|dependencies| {
                    codex_app_server_protocol::SkillDependencies {
                        tools: dependencies
                            .tools
                            .into_iter()
                            .map(|tool| codex_app_server_protocol::SkillToolDependency {
                                r#type: tool.r#type,
                                value: tool.value,
                                description: tool.description,
                                transport: tool.transport,
                                command: tool.command,
                                url: tool.url,
                            })
                            .collect(),
                    }
                }),
                path: skill.path_to_skills_md.clone(),
                scope: skill.scope.into(),
                enabled,
                plugin_id: skill.plugin_id.clone(),
            }
        })
        .collect()
}

fn hooks_to_info(hooks: &[codex_hooks::HookListEntry]) -> Vec<HookMetadata> {
    hooks
        .iter()
        .filter(|hook| !hook.builtin)
        .map(|hook| {
            let handler = match &hook.handler {
                HookListEntryHandler::Command { command, r#async } => {
                    HookHandlerMetadata::Command {
                        command: command.clone(),
                        r#async: *r#async,
                    }
                }
                HookListEntryHandler::McpTool { server, tool } => HookHandlerMetadata::McpTool {
                    server: server.clone(),
                    tool: tool.clone(),
                },
            };
            HookMetadata {
                key: hook.key.clone(),
                event_name: hook.event_name.into(),
                handler,
                matcher: hook.matcher.clone(),
                timeout_sec: hook.timeout_sec,
                status_message: hook.status_message.clone(),
                additional_context_limit: hook.additional_context_limit,
                source_path: hook.source_path.clone(),
                source: hook.source.into(),
                plugin_id: hook.plugin_id.clone(),
                display_order: hook.display_order,
                enabled: hook.enabled,
                is_managed: hook.is_managed,
                current_hash: hook.current_hash.clone(),
                trust_status: hook.trust_status.into(),
            }
        })
        .collect()
}

fn errors_to_info(
    errors: &[codex_skills::SkillError],
) -> Vec<codex_app_server_protocol::SkillErrorInfo> {
    errors
        .iter()
        .map(|err| codex_app_server_protocol::SkillErrorInfo {
            path: err.path.to_path_buf(),
            message: err.message.clone(),
        })
        .collect()
}

impl CatalogRequestProcessor {
    pub(crate) fn new(
        outgoing: Arc<OutgoingMessageSender>,
        skills_watcher: Arc<SkillsWatcher>,
        thread_manager: Arc<ThreadManager>,
        auth_manager: Arc<AuthManager>,
        config: Arc<Config>,
        config_manager: ConfigManager,
        model_catalog: Arc<ModelCatalog>,
    ) -> Self {
        Self {
            outgoing,
            skills_watcher,
            thread_manager,
            auth_manager,
            config,
            config_manager,
            model_catalog,
        }
    }

    pub(crate) async fn skills_list(
        &self,
        params: SkillsListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.skills_list_response(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn hooks_list(
        &self,
        params: HooksListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.hooks_list_response(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn skills_config_write(
        &self,
        params: SkillsConfigWriteParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.skills_config_write_response_inner(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn skills_extra_roots_set(
        &self,
        params: SkillsExtraRootsSetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.skills_extra_roots_set_response(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn model_list(
        &self,
        params: ModelListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.list_models(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn interpreter_provider_list(
        &self,
        params: InterpreterProviderListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let config = self.load_latest_config(/*fallback_cwd*/ None).await?;
        Ok(Some(
            crate::interpreter_catalog::provider_list(&config, params).into(),
        ))
    }

    pub(crate) async fn interpreter_provider_set(
        &self,
        params: InterpreterProviderSetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.write_interpreter_config_value(
            scoped_config_key(params.profile.as_deref(), "model_provider"),
            serde_json::json!(params.provider_id),
        )
        .await?;
        Ok(Some(InterpreterProviderSetResponse {}.into()))
    }

    pub(crate) async fn interpreter_model_list(
        &self,
        params: InterpreterModelListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let config = self.load_latest_config(/*fallback_cwd*/ None).await?;
        let inspect_local = params
            .model_provider
            .as_deref()
            .unwrap_or(&config.model_provider_id)
            == codex_model_provider_info::LOCAL_OSS_PROVIDER_ID;
        let response = self
            .list_models_using_config(
                ModelListParams {
                    cursor: None,
                    limit: None,
                    include_hidden: params.include_hidden,
                    model_provider: params.model_provider,
                },
                &config,
            )
            .await?;
        let mut local_downloads = Vec::new();
        if inspect_local {
            for spec in codex_llamacpp::LOCAL_MODEL_SPECS {
                local_downloads.push(InterpreterLocalModelDownload {
                    model: spec.id.to_string(),
                    size_label: spec.size_label.to_string(),
                    downloaded: codex_llamacpp::local_model_cached(spec.id)
                        .await
                        .map_err(internal_error)?,
                });
            }
        }
        Ok(Some(
            InterpreterModelListResponse {
                data: response.data,
                local_downloads: inspect_local.then_some(local_downloads),
            }
            .into(),
        ))
    }

    pub(crate) async fn interpreter_model_acquire(
        &self,
        params: InterpreterModelAcquireParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let spec = codex_llamacpp::local_model_spec(&params.model)
            .ok_or_else(|| invalid_params(format!("unsupported Local model `{}`", params.model)))?;
        codex_llamacpp::download_local_model(&params.model)
            .await
            .map_err(invalid_params)?;
        Ok(Some(
            InterpreterModelAcquireResponse {
                model: spec.id.to_string(),
                size_bytes: spec.expected_bytes,
            }
            .into(),
        ))
    }

    pub(crate) async fn interpreter_model_set(
        &self,
        params: InterpreterModelSetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        // The app-server does not run the TUI/exec OSS startup path. Prepare the
        // selected local engine before persisting its model so a failed launch
        // never leaves the active configuration pointing at an unreachable port.
        if params.profile.is_none() {
            let mut config = self.load_latest_config(/*fallback_cwd*/ None).await?;
            if config.model_provider_id == codex_model_provider_info::LOCAL_OSS_PROVIDER_ID {
                config.model = Some(params.model.clone());
                codex_llamacpp::ensure_oss_ready(&config)
                    .await
                    .map_err(invalid_params)?;
            }
        }
        let mut edits = vec![config_replace_edit(
            scoped_config_key(params.profile.as_deref(), "model"),
            serde_json::json!(params.model),
        )];
        if let Some(reasoning_effort) = params.reasoning_effort {
            edits.push(config_replace_edit(
                scoped_config_key(params.profile.as_deref(), "model_reasoning_effort"),
                serde_json::to_value(reasoning_effort).map_err(|err| {
                    internal_error(format!("failed to serialize reasoning effort: {err}"))
                })?,
            ));
        }
        self.write_interpreter_config_edits(edits).await?;
        Ok(Some(InterpreterModelSetResponse {}.into()))
    }

    pub(crate) async fn interpreter_harness_list(
        &self,
        params: InterpreterHarnessListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let config = self.load_latest_config(/*fallback_cwd*/ None).await?;
        Ok(Some(
            crate::interpreter_catalog::harness_list(&config, params).into(),
        ))
    }

    pub(crate) async fn interpreter_harness_arguments_inspect(
        &self,
        params: InterpreterHarnessArgumentsInspectParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let config = self.load_latest_config(/*fallback_cwd*/ None).await?;
        if !config.model_providers.contains_key(&params.provider_id) {
            return Err(invalid_params(format!(
                "unknown provider `{}`",
                params.provider_id
            )));
        }
        let selected = params
            .harness
            .as_deref()
            .unwrap_or(config.harness.as_deref().unwrap_or(""))
            .to_string();
        let available = crate::interpreter_catalog::harness_list(
            &config,
            InterpreterHarnessListParams {
                provider_id: params.provider_id.clone(),
                model: Some(params.model.clone()),
            },
        );
        if !available
            .data
            .iter()
            .any(|entry| entry.id.as_deref().unwrap_or("") == selected)
        {
            return Err(invalid_params(format!(
                "unsupported harness `{selected}` for this provider"
            )));
        }
        let mut arguments = serde_json::json!({"guidance": config.harness_guidance});
        if params.provider_id == codex_model_provider_info::LOCAL_OSS_PROVIDER_ID {
            let spec = codex_llamacpp::local_model_spec(&params.model).ok_or_else(|| {
                invalid_params(format!("unsupported Local model `{}`", params.model))
            })?;
            arguments["contextWindow"] = serde_json::json!(spec.context_window);
            arguments["serverPort"] =
                serde_json::json!(codex_model_provider_info::DEFAULT_LOCAL_PORT);
            arguments["modelBytes"] = serde_json::json!(spec.expected_bytes);
            arguments["modelSha256"] = serde_json::json!(spec.sha256);
        }
        Ok(Some(
            InterpreterHarnessArgumentsInspectResponse {
                provider_id: params.provider_id,
                model: params.model,
                harness: selected,
                arguments,
            }
            .into(),
        ))
    }

    pub(crate) async fn interpreter_harness_set(
        &self,
        params: InterpreterHarnessSetParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        let key = scoped_config_key(params.profile.as_deref(), "harness");
        let value = params
            .harness
            .map_or(serde_json::Value::Null, serde_json::Value::String);
        self.write_interpreter_config_value(key, value).await?;
        Ok(Some(InterpreterHarnessSetResponse {}.into()))
    }

    pub(crate) async fn experimental_feature_list(
        &self,
        params: ExperimentalFeatureListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.experimental_feature_list_response(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn permission_profile_list(
        &self,
        params: PermissionProfileListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.permission_profile_list_response(params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn collaboration_mode_list(
        &self,
        params: CollaborationModeListParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        Self::list_collaboration_modes(self.thread_manager.clone(), params)
            .await
            .map(|response| Some(response.into()))
    }

    pub(crate) async fn mock_experimental_method(
        &self,
        params: MockExperimentalMethodParams,
    ) -> Result<Option<ClientResponsePayload>, JSONRPCErrorError> {
        self.mock_experimental_method_inner(params)
            .await
            .map(|response| Some(response.into()))
    }

    async fn resolve_cwd_config(
        &self,
        cwd: &Path,
    ) -> Result<(AbsolutePathBuf, ConfigLayerStack), String> {
        let cwd_abs =
            AbsolutePathBuf::relative_to_current_dir(cwd).map_err(|err| err.to_string())?;
        let config_layer_stack = self
            .config_manager
            .load_config_layers_for_cwd(cwd_abs.clone())
            .await
            .map_err(|err| err.to_string())?;

        Ok((cwd_abs, config_layer_stack))
    }

    async fn load_latest_config(
        &self,
        fallback_cwd: Option<PathBuf>,
    ) -> Result<Config, JSONRPCErrorError> {
        self.config_manager
            .load_latest_config(fallback_cwd)
            .await
            .map_err(|err| internal_error(format!("failed to reload config: {err}")))
    }

    async fn list_models(
        &self,
        params: ModelListParams,
    ) -> Result<ModelListResponse, JSONRPCErrorError> {
        self.list_models_using_config(params, self.config.as_ref())
            .await
    }

    async fn list_models_using_config(
        &self,
        params: ModelListParams,
        config: &Config,
    ) -> Result<ModelListResponse, JSONRPCErrorError> {
        let ModelListParams {
            limit,
            cursor,
            include_hidden,
            model_provider,
        } = params;
        let include_hidden = include_hidden.unwrap_or(false);
        let models = match model_provider {
            Some(provider_id) => {
                crate::models::supported_models_for_provider(
                    config,
                    self.auth_manager.clone(),
                    provider_id.as_str(),
                    include_hidden,
                    config.http_client_factory(),
                )
                .await
            }
            None => {
                let presets = self
                    .model_catalog
                    .list_models(codex_models_manager::manager::RefreshStrategy::OnlineIfUncached)
                    .await
                    .map_err(|err| config_load_error(&err))?;
                supported_models(presets, include_hidden)
            }
        };
        let total = models.len();

        if total == 0 {
            return Ok(ModelListResponse {
                data: Vec::new(),
                next_cursor: None,
            });
        }

        let effective_limit = limit.unwrap_or(total as u32).max(1) as usize;
        let effective_limit = effective_limit.min(total);
        let start = match cursor {
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| invalid_request(format!("invalid cursor: {cursor}")))?,
            None => 0,
        };

        if start > total {
            return Err(invalid_request(format!(
                "cursor {start} exceeds total models {total}"
            )));
        }

        let end = start.saturating_add(effective_limit).min(total);
        let items = models[start..end].to_vec();
        let next_cursor = if end < total {
            Some(end.to_string())
        } else {
            None
        };
        Ok(ModelListResponse {
            data: items,
            next_cursor,
        })
    }

    async fn write_interpreter_config_value(
        &self,
        key_path: String,
        value: serde_json::Value,
    ) -> Result<(), JSONRPCErrorError> {
        self.write_interpreter_config_edits(vec![config_replace_edit(key_path, value)])
            .await
    }

    async fn write_interpreter_config_edits(
        &self,
        edits: Vec<codex_app_server_protocol::ConfigEdit>,
    ) -> Result<(), JSONRPCErrorError> {
        self.config_manager
            .batch_write(ConfigBatchWriteParams {
                edits,
                file_path: None,
                expected_version: None,
                reload_user_config: true,
            })
            .await
            .map_err(|err| internal_error(format!("failed to update interpreter config: {err}")))?;
        Ok(())
    }

    async fn list_collaboration_modes(
        thread_manager: Arc<ThreadManager>,
        params: CollaborationModeListParams,
    ) -> Result<CollaborationModeListResponse, JSONRPCErrorError> {
        let CollaborationModeListParams {} = params;
        let items = thread_manager
            .list_collaboration_modes()
            .into_iter()
            .map(Into::into)
            .collect();
        let response = CollaborationModeListResponse { data: items };
        Ok(response)
    }

    async fn experimental_feature_list_response(
        &self,
        params: ExperimentalFeatureListParams,
    ) -> Result<ExperimentalFeatureListResponse, JSONRPCErrorError> {
        let ExperimentalFeatureListParams {
            cursor,
            limit,
            thread_id,
        } = params;
        let config = match thread_id.as_deref() {
            Some(thread_id) => {
                let thread_id = ThreadId::from_string(thread_id)
                    .map_err(|err| invalid_request(format!("invalid thread id: {err}")))?;
                let thread = self
                    .thread_manager
                    .get_thread(thread_id)
                    .await
                    .map_err(|_| invalid_request(format!("thread not found: {thread_id}")))?;
                let thread_config = thread.config().await;
                self.config_manager
                    .load_latest_config_with_session_layers(
                        &thread_config.config_layer_stack,
                        &thread_config.cwd,
                    )
                    .await
                    .map_err(|err| internal_error(format!("failed to reload config: {err}")))?
            }
            None => self.load_latest_config(/*fallback_cwd*/ None).await?,
        };
        let data = FEATURES
            .iter()
            .map(|spec| {
                let (stage, display_name, description, announcement) = match spec.stage {
                    Stage::Experimental {
                        name,
                        menu_description,
                        announcement,
                    } => (
                        ApiExperimentalFeatureStage::Beta,
                        Some(name.to_string()),
                        Some(menu_description.to_string()),
                        Some(announcement.to_string()),
                    ),
                    Stage::UnderDevelopment => (
                        ApiExperimentalFeatureStage::UnderDevelopment,
                        None,
                        None,
                        None,
                    ),
                    Stage::Stable => (ApiExperimentalFeatureStage::Stable, None, None, None),
                    Stage::Deprecated => {
                        (ApiExperimentalFeatureStage::Deprecated, None, None, None)
                    }
                    Stage::Removed => (ApiExperimentalFeatureStage::Removed, None, None, None),
                };

                ApiExperimentalFeature {
                    name: spec.key.to_string(),
                    stage,
                    display_name,
                    description,
                    announcement,
                    enabled: config.features.enabled(spec.id),
                    default_enabled: spec.default_enabled,
                }
            })
            .collect::<Vec<_>>();

        let total = data.len();
        if total == 0 {
            return Ok(ExperimentalFeatureListResponse {
                data: Vec::new(),
                next_cursor: None,
            });
        }

        // Clamp to 1 so limit=0 cannot return a non-advancing page.
        let effective_limit = limit.unwrap_or(total as u32).max(1) as usize;
        let effective_limit = effective_limit.min(total);
        let start = match cursor {
            Some(cursor) => match cursor.parse::<usize>() {
                Ok(idx) => idx,
                Err(_) => return Err(invalid_request(format!("invalid cursor: {cursor}"))),
            },
            None => 0,
        };

        if start > total {
            return Err(invalid_request(format!(
                "cursor {start} exceeds total feature flags {total}"
            )));
        }

        let end = start.saturating_add(effective_limit).min(total);
        let data = data[start..end].to_vec();
        let next_cursor = if end < total {
            Some(end.to_string())
        } else {
            None
        };

        Ok(ExperimentalFeatureListResponse { data, next_cursor })
    }

    async fn permission_profile_list_response(
        &self,
        params: PermissionProfileListParams,
    ) -> Result<PermissionProfileListResponse, JSONRPCErrorError> {
        let PermissionProfileListParams { cursor, limit, cwd } = params;
        let (cwd, config_layer_stack) = match cwd {
            Some(cwd) => self
                .resolve_cwd_config(&PathBuf::from(cwd))
                .await
                .map_err(|err| internal_error(format!("failed to reload config: {err}")))?,
            None => (
                self.config.cwd.clone(),
                self.config_manager
                    .load_config_layers(/*cwd*/ None)
                    .await
                    .map_err(|err| internal_error(format!("failed to reload config: {err}")))?,
            ),
        };
        let context = ConfigPathContext::new(
            PathConvention::native(),
            Some(PathUri::from_abs_path(&cwd)),
            AbsolutePathBufGuard::home_directory()
                .and_then(|home| PathUri::from_host_native_path(home).ok()),
        );
        let profiles = permission_profile_catalog(&config_layer_stack, &context)
            .map_err(|err| internal_error(format!("failed to resolve permission profiles: {err}")))?
            .into_iter()
            .map(|profile| PermissionProfileSummary {
                id: profile.id,
                description: profile.description,
                allowed: profile.allowed,
            })
            .collect::<Vec<_>>();
        let total = profiles.len();
        let effective_limit = limit.unwrap_or(total as u32).max(1) as usize;
        let effective_limit = effective_limit.min(total);
        let start = match cursor {
            Some(cursor) => cursor
                .parse::<usize>()
                .map_err(|_| invalid_request(format!("invalid cursor: {cursor}")))?,
            None => 0,
        };

        if start > total {
            return Err(invalid_request(format!(
                "cursor {start} exceeds total permission profiles {total}"
            )));
        }

        let end = start.saturating_add(effective_limit).min(total);
        let data = profiles[start..end].to_vec();
        let next_cursor = (end < total).then_some(end.to_string());

        Ok(PermissionProfileListResponse { data, next_cursor })
    }

    async fn mock_experimental_method_inner(
        &self,
        params: MockExperimentalMethodParams,
    ) -> Result<MockExperimentalMethodResponse, JSONRPCErrorError> {
        let MockExperimentalMethodParams { value } = params;
        let response = MockExperimentalMethodResponse { echoed: value };
        Ok(response)
    }

    async fn skills_list_response(
        &self,
        params: SkillsListParams,
    ) -> Result<SkillsListResponse, JSONRPCErrorError> {
        let SkillsListParams { cwds, force_reload } = params;
        let cwds = if cwds.is_empty() {
            vec![self.config.cwd.to_path_buf()]
        } else {
            cwds
        };

        let skills_service = self.thread_manager.skills_service();
        let plugins_manager = self.thread_manager.plugins_manager();
        if force_reload {
            plugins_manager.clear_cache();
            skills_service.clear_cache();
        }
        let fs = self
            .thread_manager
            .environment_manager()
            .default_environment()
            .map(|environment| environment.get_filesystem());
        let skills_request = skills_service.for_request();
        let mut data = futures::stream::iter(cwds.into_iter().enumerate())
            .map(|(index, cwd)| {
                let fs = fs.clone();
                let skills_request = &skills_request;
                let plugins_manager = Arc::clone(&plugins_manager);
                async move {
                    let config = match self.load_latest_config(Some(cwd.clone())).await {
                        Ok(resolved) => resolved,
                        Err(error) => {
                            let error_path = cwd.clone();
                            return (
                                index,
                                codex_app_server_protocol::SkillsListEntry {
                                    cwd,
                                    skills: Vec::new(),
                                    errors: vec![codex_app_server_protocol::SkillErrorInfo {
                                        path: error_path,
                                        message: error.message,
                                    }],
                                },
                            );
                        }
                    };
                    let plugins_input = config.plugins_config_input();
                    let plugins = plugins_manager.plugins_for_config(&plugins_input).await;
                    let plugin_skill_snapshots =
                        plugins_manager.plugin_skill_snapshots_for_config(&plugins_input);
                    let skills_input = codex_skills_extension::HostSkillsLoadInput::new(
                        config.cwd.clone(),
                        plugins.effective_plugin_skill_roots(),
                        config.config_layer_stack,
                    )
                    .with_plugin_skill_snapshots(plugin_skill_snapshots);
                    let snapshot = skills_request
                        .snapshot_for_cwd(&skills_input, force_reload, fs)
                        .await;
                    let outcome = snapshot.outcome();
                    let errors = errors_to_info(&outcome.errors);
                    let skills = skills_to_info(&outcome.skills, &outcome.disabled_paths);
                    (
                        index,
                        codex_app_server_protocol::SkillsListEntry {
                            cwd,
                            skills,
                            errors,
                        },
                    )
                }
            })
            .buffer_unordered(SKILLS_LIST_CWD_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        data.sort_unstable_by_key(|(index, _)| *index);
        let data = data.into_iter().map(|(_, entry)| entry).collect();
        Ok(SkillsListResponse { data })
    }

    async fn skills_extra_roots_set_response(
        &self,
        params: SkillsExtraRootsSetParams,
    ) -> Result<SkillsExtraRootsSetResponse, JSONRPCErrorError> {
        let SkillsExtraRootsSetParams { extra_roots } = params;
        self.skills_watcher
            .register_runtime_extra_roots(&extra_roots);
        self.thread_manager
            .skills_service()
            .set_extra_roots(extra_roots);
        self.outgoing
            .send_server_notification(ServerNotification::SkillsChanged(
                codex_app_server_protocol::SkillsChangedNotification {},
            ))
            .await;
        Ok(SkillsExtraRootsSetResponse {})
    }

    /// Handle `hooks/list` by resolving hooks for each requested cwd.
    async fn hooks_list_response(
        &self,
        params: HooksListParams,
    ) -> Result<HooksListResponse, JSONRPCErrorError> {
        let HooksListParams { cwds } = params;
        let cwds = if cwds.is_empty() {
            vec![self.config.cwd.to_path_buf()]
        } else {
            cwds
        };

        let plugins_manager = self.thread_manager.plugins_manager();
        let mut data = Vec::new();
        for cwd in cwds {
            let config = match self
                .config_manager
                .load_for_cwd(
                    /*request_overrides*/ None,
                    ConfigOverrides::default(),
                    Some(cwd.clone()),
                )
                .await
            {
                Ok(config) => config,
                Err(err) => {
                    let error_path = cwd.clone();
                    data.push(codex_app_server_protocol::HooksListEntry {
                        cwd,
                        hooks: Vec::new(),
                        warnings: Vec::new(),
                        errors: vec![codex_app_server_protocol::HookErrorInfo {
                            path: error_path,
                            message: err.to_string(),
                        }],
                    });
                    continue;
                }
            };
            let hooks_enabled = config.features.enabled(Feature::CodexHooks);
            let plugin_hooks = if hooks_enabled && config.features.enabled(Feature::Plugins) {
                let plugins_input = config.plugins_config_input();
                let plugin_outcome = plugins_manager.plugins_for_config(&plugins_input).await;
                codex_core_plugins::PluginHookLoadOutcome {
                    hook_sources: plugin_outcome.effective_plugin_hook_sources(),
                    hook_load_warnings: plugin_outcome.effective_plugin_hook_warnings(),
                }
            } else {
                codex_core_plugins::PluginHookLoadOutcome::default()
            };
            let hooks = codex_hooks::list_hooks(codex_hooks::HooksConfig {
                feature_enabled: hooks_enabled,
                bypass_hook_trust: config.bypass_hook_trust,
                config_layer_stack: Some(config.config_layer_stack),
                plugin_hook_sources: plugin_hooks.hook_sources,
                plugin_hook_load_warnings: plugin_hooks.hook_load_warnings,
                ..Default::default()
            });
            data.push(codex_app_server_protocol::HooksListEntry {
                cwd,
                hooks: hooks_to_info(&hooks.hooks),
                warnings: hooks.warnings,
                errors: Vec::new(),
            });
        }
        Ok(HooksListResponse { data })
    }

    async fn skills_config_write_response_inner(
        &self,
        params: SkillsConfigWriteParams,
    ) -> Result<SkillsConfigWriteResponse, JSONRPCErrorError> {
        let SkillsConfigWriteParams {
            path,
            name,
            enabled,
        } = params;
        let edit = match (path, name) {
            (Some(path), None) => ConfigEdit::SetSkillConfig {
                path: path.into_path_buf(),
                enabled,
            },
            (None, Some(name)) if !name.trim().is_empty() => {
                ConfigEdit::SetSkillConfigByName { name, enabled }
            }
            _ => {
                return Err(invalid_params(
                    "skills/config/write requires exactly one of path or name",
                ));
            }
        };
        let edits = vec![edit];
        ConfigEditsBuilder::new(&self.config.codex_home)
            .with_edits(edits)
            .apply()
            .await
            .map(|()| {
                self.thread_manager.plugins_manager().clear_cache();
                self.thread_manager.skills_service().clear_cache();
                SkillsConfigWriteResponse {
                    effective_enabled: enabled,
                }
            })
            .map_err(|err| internal_error(format!("failed to update skill settings: {err}")))
    }
}

fn scoped_config_key(profile: Option<&str>, key: &str) -> String {
    match profile {
        Some(profile) => format!("profiles.{profile}.{key}"),
        None => key.to_string(),
    }
}

fn config_replace_edit(
    key_path: String,
    value: serde_json::Value,
) -> codex_app_server_protocol::ConfigEdit {
    codex_app_server_protocol::ConfigEdit {
        key_path,
        value,
        merge_strategy: MergeStrategy::Replace,
    }
}
