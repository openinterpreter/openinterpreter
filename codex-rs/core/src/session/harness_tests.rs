use crate::harness::MINIMAL_INSTRUCTIONS;
use crate::session::tests::make_session_and_context;
use crate::session::turn::build_prompt;
use codex_config::harness::Harness;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::BaseInstructionsProvenance;
use codex_protocol::openai_models::ConfigShellToolType;
use codex_protocol::openai_models::ToolMode;
use codex_tools::ToolName;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn model_base() -> BaseInstructions {
    BaseInstructions {
        text: "Original model instructions".into(),
        provenance: Some(BaseInstructionsProvenance::Model {
            model: "gpt-5".into(),
        }),
    }
}

#[tokio::test]
async fn interpreter_harness_changes_real_prompts_and_registered_tools_on_switch() {
    for selection in [Harness::Auto, Harness::Minimal, Harness::Codex] {
        let (session, mut turn) = make_session_and_context().await;
        let config = Arc::make_mut(&mut turn.config);
        config.harness = selection;
        config
            .features
            .enable(codex_features::Feature::ViewImage)
            .unwrap();
        let session = Arc::new(session);
        let turn = Arc::new(turn);
        for (slug, auto_minimal) in [
            ("openai/gpt-5", false),
            ("vendor/coder", true),
            ("openrouter/openai/o3-mini", false),
        ] {
            // Switch the live step only. Reading the frozen turn model here is a bug.
            let mut settings = turn.initial_settings.as_ref().clone();
            let model = Arc::make_mut(&mut settings.model_info);
            model.slug = slug.into();
            model.apply_patch_tool_type = None;
            model.shell_type = ConfigShellToolType::UnifiedExec;
            model.tool_mode = Some(if selection == Harness::Minimal {
                ToolMode::CodeModeOnly
            } else {
                ToolMode::Direct
            });
            turn.next_step_settings.store(Arc::new(settings));
            let step = session
                .capture_step_context(Arc::clone(&turn), &CancellationToken::new())
                .await
                .unwrap();
            let prompt = build_prompt(Vec::new(), &step, model_base(), false);
            let names: Vec<_> = prompt.tools.iter().map(|tool| tool.name()).collect();
            if selection == Harness::Minimal || (selection == Harness::Auto && auto_minimal) {
                assert_eq!(prompt.base_instructions.text, MINIMAL_INSTRUCTIONS);
                assert_eq!(names, ["exec_command", "write_stdin", "apply_patch"]);
                let registered = step.tool_router.registered_tool_names_for_test();
                assert_eq!(registered.len(), names.len());
                for name in names {
                    assert!(
                        step.tool_router
                            .registered_tool(&ToolName::plain(name))
                            .is_some(),
                        "missing runtime for {name}"
                    );
                }
            } else {
                assert_eq!(prompt.base_instructions, model_base());
                assert!(!names.contains(&"apply_patch"));
                assert!(names.contains(&"view_image"));
            }
        }
    }
}

#[tokio::test]
async fn interpreter_harness_preserves_custom_instructions_and_host_tool_ceiling() {
    let (mut session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config).harness = Harness::Minimal;
    Arc::make_mut(&mut session.tool_policy).allowed_tools = Some(Vec::new());
    let step = Arc::new(session)
        .capture_step_context(Arc::new(turn), &CancellationToken::new())
        .await
        .unwrap();
    let custom = BaseInstructions {
        text: "Custom instructions".into(),
        provenance: Some(BaseInstructionsProvenance::Custom),
    };
    let prompt = build_prompt(Vec::new(), &step, custom.clone(), false);
    assert_eq!(prompt.base_instructions, custom);
    assert!(prompt.tools.is_empty());
    assert!(step.tool_router.registered_tool_names_for_test().is_empty());
}

#[tokio::test]
async fn interpreter_harness_incremental_window_uses_minimal_instructions() {
    let (session, mut turn) = make_session_and_context().await;
    Arc::make_mut(&mut turn.config)
        .features
        .enable(codex_features::Feature::IncrementalTools)
        .unwrap();
    super::update_turn_settings_for_test(&mut turn, |settings| {
        let model = Arc::make_mut(&mut settings.model_info);
        model.slug = "vendor/coder".into();
        model.use_responses_lite = true;
        model.model_messages.as_mut().unwrap().instructions_template = Some("Long template".into());
    });
    session.state.lock().await.base_instructions_provenance = model_base().provenance;
    let items = super::build_initial_context(&session, &Arc::new(turn)).await;
    let text = super::developer_input_texts(&items).join("\n");
    assert!(text.contains(MINIMAL_INSTRUCTIONS));
    assert!(!text.contains("Long template"));
}
