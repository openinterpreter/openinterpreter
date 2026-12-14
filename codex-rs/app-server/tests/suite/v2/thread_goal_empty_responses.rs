//! Exercises the goal extension's no-activity breaker through the public API.

use anyhow::Result;
use app_test_support::MockResponsesConfig;
use app_test_support::TestAppServer;
use app_test_support::create_mock_responses_server_repeating_assistant;
use app_test_support::create_mock_responses_server_sequence;
use codex_app_server_protocol::ConfigBatchWriteParams;
use codex_app_server_protocol::ConfigEdit;
use codex_app_server_protocol::ConfigWriteResponse;
use codex_app_server_protocol::HookEventName;
use codex_app_server_protocol::HookSource;
use codex_app_server_protocol::HooksListParams;
use codex_app_server_protocol::HooksListResponse;
use codex_app_server_protocol::ItemCompletedNotification;
use codex_app_server_protocol::MergeStrategy;
use codex_app_server_protocol::RequestId;
use codex_app_server_protocol::ThreadCompactStartParams;
use codex_app_server_protocol::ThreadCompactStartResponse;
use codex_app_server_protocol::ThreadGoalSetResponse;
use codex_app_server_protocol::ThreadGoalStatus;
use codex_app_server_protocol::ThreadGoalUpdatedNotification;
use codex_app_server_protocol::ThreadItemPayload;
use codex_app_server_protocol::ThreadResumeParams;
use codex_app_server_protocol::ThreadResumeResponse;
use codex_app_server_protocol::ThreadStartParams;
use codex_app_server_protocol::ThreadStartResponse;
use codex_app_server_protocol::TurnCompletedNotification;
use codex_app_server_protocol::TurnStartParams;
use codex_app_server_protocol::TurnStatus;
use codex_app_server_protocol::UserInput;
use codex_features::Feature;
use codex_utils_absolute_path::test_support::PathExt;
use core_test_support::responses;
use pretty_assertions::assert_eq;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::Duration;
use tokio::time::timeout;

#[tokio::test]
async fn goal_wire_reads_distinguish_absence_from_a_persisted_revision() -> Result<()> {
    let server = create_mock_responses_server_sequence(Vec::new()).await;
    let codex_home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .enable_feature(Feature::Goals)
        .write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .with_env_overrides(&[("INTERPRETER_HOME", None)])
        .without_managed_config()
        .build_initialized()
        .await?;
    let request = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams::default())
        .await?;
    let ThreadStartResponse { thread, .. } = mcp.read_response(request).await?;
    let params = json!({"threadId": thread.id});

    let request = mcp
        .send_raw_request("thread/goal/get", Some(params.clone()))
        .await?;
    let absent: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(json!({"goal": null, "revision": null}), absent);

    let request = mcp
        .send_raw_request("thread/goal/document/get", Some(params.clone()))
        .await?;
    let absent_doc: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(
        json!({"goal": null, "document": null, "content": null}),
        absent_doc
    );

    let request = mcp
        .send_raw_request(
            "thread/goal/set",
            Some(
                json!({"threadId": thread.id, "objective": "Completed work", "status": "complete"}),
            ),
        )
        .await?;
    let _: ThreadGoalSetResponse = mcp.read_response(request).await?;

    let request = mcp
        .send_raw_request("thread/goal/get", Some(params.clone()))
        .await?;
    let present: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(json!(thread.id), present["goal"]["threadId"]);
    let revision = &present["revision"];
    assert!(revision["goalId"].as_str().is_some_and(|id| !id.is_empty()));
    assert_eq!(present["goal"]["status"], revision["status"]);
    assert!(revision["missionRevision"].as_u64().is_some());
    assert!(revision["lifecycleRevision"].as_u64().is_some());

    let request = mcp
        .send_raw_request("thread/goal/document/get", Some(params.clone()))
        .await?;
    let ordinary_doc: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(
        json!({"goal": present["goal"], "document": null, "content": null}),
        ordinary_doc
    );
    let request = mcp
        .send_raw_request("thread/goal/get", Some(params.clone()))
        .await?;
    let reread: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(present, reread);

    let content = format!("{}\nretain exact final line\n", "naïve 🧪 ".repeat(1000));
    let write = json!({
        "threadId": thread.id,
        "objective": "Read the attached managed mission",
        "document": content,
        "expectedGoalId": revision["goalId"],
        "expectedStatus": revision["status"],
        "expectedMissionRevision": revision["missionRevision"],
        "expectedLifecycleRevision": revision["lifecycleRevision"],
    });
    let request = mcp
        .send_raw_request("thread/goal/document/set", Some(write.clone()))
        .await?;
    let updated: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(updated["revision"]["goalId"], revision["goalId"]);
    assert_eq!(updated["revision"]["status"], revision["status"]);
    for field in ["missionRevision", "lifecycleRevision"] {
        assert_eq!(
            updated["revision"][field].as_u64(),
            revision[field].as_u64().map(|value| value + 1)
        );
    }
    assert_eq!(
        updated["document"]["missionRevision"],
        updated["revision"]["missionRevision"]
    );
    assert_eq!(updated["document"]["byteLength"], json!(content.len()));
    let request = mcp
        .send_raw_request("thread/goal/document/get", Some(params.clone()))
        .await?;
    let managed_doc: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(
        managed_doc,
        json!({"goal": updated["goal"], "document": updated["document"], "content": content})
    );
    let mut malformed = write.clone();
    malformed["expectedMissionRevision"] = json!(-1);
    for (request_params, code) in [(write, -32009), (malformed, -32602)] {
        let request = mcp
            .send_raw_request("thread/goal/document/set", Some(request_params))
            .await?;
        let error = timeout(
            Duration::from_secs(10),
            mcp.read_stream_until_error_message(RequestId::Integer(request)),
        )
        .await??;
        assert_eq!(error.error.code, code);
    }
    let request = mcp
        .send_raw_request("thread/goal/get", Some(params.clone()))
        .await?;
    let reread: serde_json::Value = mcp.read_response(request).await?;
    assert_eq!(reread["revision"], updated["revision"]);
    let path = updated["document"]["path"].as_str().expect("document path");
    std::fs::write(codex_home.path().join(path), vec![b'x'; content.len()])?;
    let request = mcp
        .send_raw_request("thread/goal/document/get", Some(params))
        .await?;
    let error = timeout(
        Duration::from_secs(10),
        mcp.read_stream_until_error_message(RequestId::Integer(request)),
    )
    .await??;
    assert_eq!(error.error.code, -32603);
    server.verify().await;
    Ok(())
}

#[test_case::test_case(false, false; "cold_reopen")]
#[test_case::test_case(true, false; "after_compaction")]
#[test_case::test_case(false, true; "ordinary_replacement_cold_reopen")]
#[test_case::test_case(true, true; "ordinary_replacement_after_compaction")]
#[tokio::test]
async fn managed_goal_continuation_reads_the_current_revision(
    compact: bool,
    replace: bool,
) -> Result<()> {
    let server = create_mock_responses_server_repeating_assistant("Fixture response").await;
    let home = TempDir::new()?;
    MockResponsesConfig::new(&server.uri())
        .enable_feature(Feature::Goals)
        .write(home.path())?;
    let builder = || {
        TestAppServer::builder()
            .with_codex_home(home.path())
            .with_env_overrides(&[("INTERPRETER_HOME", None)])
            .without_managed_config()
    };
    let mut writer = builder().build_initialized().await?;
    let request = writer
        .send_thread_start_request_with_auto_env(ThreadStartParams::default())
        .await?;
    let ThreadStartResponse { thread, .. } = writer.read_response(request).await?;
    let user_turn = |text: &str| TurnStartParams {
        thread_id: thread.id.clone(),
        input: vec![UserInput::Text {
            text: text.to_owned(),
            text_elements: Vec::new(),
        }],
        ..Default::default()
    };
    timeout(
        Duration::from_secs(30),
        writer.start_turn_and_wait_for_completion(user_turn("Seed durable history")),
    )
    .await??;
    assert!(writer.shutdown_gracefully().await?.success());

    // Neither create nor edit is allowed to depend on a live thread.
    let mut reader = builder().build_initialized().await?;
    let objective = "managed Goal document: test pointer";
    let create = json!({
        "threadId": thread.id, "creationId": "managed-continuation-create",
        "objective": objective, "document": "Original mission only",
        "status": "active", "precondition": {"kind": "absent", "admissionState": "noGoal"}
    });
    let request = reader
        .send_raw_request("thread/goal/document/create", Some(create.clone()))
        .await?;
    let created: serde_json::Value = reader.read_response(request).await?;
    assert_eq!(created["creationId"], create["creationId"]);
    assert_eq!(
        created.get("previousRevision"),
        Some(&serde_json::Value::Null)
    );
    assert_eq!(created["revision"]["status"], "active");
    assert_eq!(created["revision"]["missionRevision"], 1);
    assert_eq!(created["replayed"], false);
    let request = reader
        .send_raw_request("thread/goal/document/create", Some(create))
        .await?;
    let replay: serde_json::Value = reader.read_response(request).await?;
    let mut expected = created.clone();
    expected["replayed"] = json!(true);
    assert_eq!(replay, expected);
    let revision = &created["revision"];
    let (expected_revision, content) = if replace {
        let request = reader
            .send_raw_request(
                "thread/goal/set",
                Some(json!({"threadId": thread.id, "status": "complete"})),
            )
            .await?;
        let completed: ThreadGoalSetResponse = reader.read_response(request).await?;
        assert_eq!(completed.goal.status, ThreadGoalStatus::Complete);
        assert!(reader.shutdown_gracefully().await?.success());
        // Use the ordinary create_goal tool's storage operation. The new Goal
        // starts at the same mission number as the superseded managed one.
        let state = codex_state::StateRuntime::init(
            codex_state::SqliteConfig::new_for_testing(home.path().abs()),
            "mock_provider".to_string(),
        )
        .await?;
        let ordinary = state
            .thread_goals()
            .insert_thread_goal(
                codex_protocol::ThreadId::from_string(&thread.id)?,
                "Ordinary replacement mission",
                if compact {
                    codex_state::ThreadGoalStatus::Paused
                } else {
                    codex_state::ThreadGoalStatus::Active
                },
                None,
            )
            .await?
            .expect("replace completed managed Goal");
        assert_ne!(ordinary.goal_id, revision["goalId"]);
        assert_eq!(ordinary.mission_revision, 1);
        (
            json!({
                "goalId": ordinary.goal_id, "status": ordinary.status.as_str(),
                "missionRevision": ordinary.mission_revision, "lifecycleRevision": ordinary.lifecycle_revision,
            }),
            ordinary.objective,
        )
    } else {
        let content = format!("{}\nEdited mission tail\n", "naïve 🧪 ".repeat(750));
        let request = reader
            .send_raw_request(
                "thread/goal/document/set",
                Some(json!({
                    "threadId": thread.id, "objective": objective, "document": content,
                    // A resumed active Goal can launch immediately. Keep the compaction
                    // fixture paused until its compact turn has actually completed.
                    "status": if compact { "paused" } else { "active" },
                    "expectedGoalId": revision["goalId"], "expectedStatus": revision["status"],
                    "expectedMissionRevision": revision["missionRevision"],
                    "expectedLifecycleRevision": revision["lifecycleRevision"],
                })),
            )
            .await?;
        let edited: serde_json::Value = reader.read_response(request).await?;
        assert_eq!(edited["revision"]["goalId"], revision["goalId"]);
        assert_eq!(edited["revision"]["missionRevision"], 2);
        assert_eq!(
            edited["revision"]["lifecycleRevision"].as_i64(),
            revision["lifecycleRevision"]
                .as_i64()
                .map(|value| value + 1)
        );
        // A budget change advances lifecycle, not the mission. Both cold resume
        // and post-compaction continuation must still load the edited bytes.
        let request = reader
            .send_raw_request(
                "thread/goal/set",
                Some(json!({"threadId": thread.id, "tokenBudget": 1_000_000})),
            )
            .await?;
        let budgeted: ThreadGoalSetResponse = reader.read_response(request).await?;
        assert_eq!(budgeted.goal.token_budget, Some(1_000_000));
        let mut expected = edited["revision"].clone();
        expected["lifecycleRevision"] = json!(
            expected["lifecycleRevision"]
                .as_i64()
                .expect("lifecycle revision")
                + 1
        );
        assert!(reader.shutdown_gracefully().await?.success());
        (expected, content)
    };

    let mut reopened = builder().build_initialized().await?;
    let id = reopened
        .send_thread_resume_request(ThreadResumeParams {
            thread_id: thread.id.clone(),
            exclude_turns: true,
            ..Default::default()
        })
        .await?;
    let _: ThreadResumeResponse = reopened.read_response(id).await?;
    let id = reopened
        .send_raw_request("thread/goal/get", Some(json!({"threadId": thread.id})))
        .await?;
    let goal: serde_json::Value = reopened.read_response(id).await?;
    assert_eq!(goal["revision"], expected_revision);
    if replace {
        let id = reopened
            .send_raw_request(
                "thread/goal/document/get",
                Some(json!({"threadId": thread.id})),
            )
            .await?;
        let doc: serde_json::Value = reopened.read_response(id).await?;
        assert_eq!(doc["goal"]["objective"], content);
        assert_eq!(doc.get("document"), Some(&serde_json::Value::Null));
        assert_eq!(doc.get("content"), Some(&serde_json::Value::Null));
    }
    let compacted_turn = if compact {
        let id = reopened
            .send_thread_compact_start_request(ThreadCompactStartParams {
                thread_id: thread.id.clone(),
            })
            .await?;
        let _: ThreadCompactStartResponse = reopened.read_response(id).await?;
        let compacted = timeout(Duration::from_secs(30), async {
            loop {
                let item: ItemCompletedNotification =
                    reopened.read_notification("item/completed").await?;
                if matches!(
                    item.item.payload,
                    ThreadItemPayload::ContextCompaction { .. }
                ) {
                    return Ok::<_, anyhow::Error>(item);
                }
            }
        })
        .await??;
        let completed = timeout(
            Duration::from_secs(30),
            reopened.read_stream_until_matching_notification("compact turn completed", |event| {
                event.method == "turn/completed"
                    && event.params.as_ref().is_some_and(|params| {
                        params["threadId"] == thread.id && params["turn"]["id"] == compacted.turn_id
                    })
            }),
        )
        .await??;
        let completed: TurnCompletedNotification =
            serde_json::from_value(completed.params.expect("compaction completion parameters"))?;
        assert_eq!(completed.turn.status, TurnStatus::Completed);

        // Status-only activation preserves the exact edited mission revision.
        let request = reopened
            .send_raw_request(
                "thread/goal/set",
                Some(json!({"threadId": thread.id, "status": "active"})),
            )
            .await?;
        let activated: ThreadGoalSetResponse = reopened.read_response(request).await?;
        assert_eq!(activated.goal.status, ThreadGoalStatus::Active);
        let request = reopened
            .send_raw_request("thread/goal/get", Some(json!({"threadId": thread.id})))
            .await?;
        let active: serde_json::Value = reopened.read_response(request).await?;
        let mut expected = expected_revision;
        expected["status"] = json!("active");
        expected["lifecycleRevision"] = json!(
            expected["lifecycleRevision"]
                .as_i64()
                .expect("lifecycle revision")
                + 1
        );
        assert_eq!(active["revision"], expected);
        Some(completed.turn.id)
    } else {
        None
    };
    let continued: TurnCompletedNotification = timeout(
        Duration::from_secs(30),
        reopened.read_notification("turn/completed"),
    )
    .await??;
    assert_eq!(continued.thread_id, thread.id);
    assert_ne!(Some(continued.turn.id.as_str()), compacted_turn.as_deref());
    assert_eq!(continued.turn.status, TurnStatus::Completed);
    let requests = server
        .received_requests()
        .await
        .expect("mock wire requests");
    let request: serde_json::Value = requests
        .iter()
        .filter_map(|request| request.body_json::<serde_json::Value>().ok())
        .find(|body| body["client_metadata"]["turn_id"] == continued.turn.id)
        .expect("first native continuation reached the model");
    let input = request["input"].as_array().expect("continuation input");
    assert!(input.iter().any(|item| {
        item["name"] == "goal_objective" && item["output"] == content
            || item["content"].as_array().is_some_and(|parts| {
                let tagged =
                    format!("<external_goal_objective>{content}</external_goal_objective>");
                parts.iter().any(|part| part["text"] == tagged)
            })
    }));
    assert!(!request.to_string().contains("Original mission only"));
    assert!(!request.to_string().contains(objective));
    Ok(())
}

#[test_case::test_case(None; "empty")]
#[test_case::test_case(Some("final_answer"); "draft")]
#[test_case::test_case(Some("commentary"); "commentary")]
#[test_case::test_case(Some("tool"); "tool")]
#[test_case::test_case(Some("interrupt"); "interrupt")]
#[tokio::test]
async fn empty_goal_continuations_block_after_three_without_activity(
    recovery: Option<&str>,
) -> Result<()> {
    let turns = match recovery {
        Some("interrupt") => 4,
        Some(_) => 6,
        None => 3,
    };
    let mut scripts = Vec::new();
    for turn in 1..=turns {
        let mut id = format!("response-{turn}");
        let mut events = vec![responses::ev_response_created(&id)];
        if recovery == Some("interrupt") {
            events.push(responses::ev_assistant_message(
                "progress",
                "Ready for the next step",
            ));
            events.push(responses::ev_completed_with_tokens(
                &id, /*total_tokens*/ 330_000,
            ));
            scripts.push(responses::sse(events));
            break;
        }
        if turn == 3
            && let Some(recovery) = recovery
        {
            if recovery == "tool" {
                events.push(responses::ev_function_call_with_namespace(
                    "get-goal", "goals", "get_goal", "{}",
                ));
                events.push(responses::ev_completed(&id));
                scripts.push(responses::sse(events));
                id.push_str("-after-tool");
                events = vec![responses::ev_response_created(&id)];
            } else {
                let mut added = responses::ev_assistant_message("progress", "");
                added["type"] = json!("response.output_item.added");
                events.push(added);
                events.push(responses::ev_output_text_delta("Useful progress"));
                let mut event = responses::ev_assistant_message("progress", "Useful progress");
                event["item"]["phase"] = json!(recovery);
                events.push(event);
            }
        }
        let mut empty_final = responses::ev_assistant_message(&format!("empty-final-{turn}"), "");
        empty_final["item"]["phase"] = json!("final_answer");
        events.push(empty_final);
        events.push(responses::ev_completed(&id));
        scripts.push(responses::sse(events));
    }
    let server = create_mock_responses_server_sequence(scripts).await;
    let codex_home = TempDir::new()?;
    let mut config = MockResponsesConfig::new(&server.uri())
        .with_model("gpt-5.4")
        .enable_feature(Feature::Goals);
    if recovery == Some("interrupt") {
        config = config
            .enable_feature(Feature::CodexHooks)
            .with_root_config(
                "model_auto_compact_token_limit = 200000\nmodel_post_turn_compact_threshold_percent = 0",
            )
            .with_extra_config(
                r#"
[[hooks.PreCompact]]
matcher = "auto"
[[hooks.PreCompact.hooks]]
type = "command"
command = """printf '%s' '{"continue":false}'"""
command_windows = """Write-Output '{"continue":false}'"""
"#,
            );
    }
    config.write(codex_home.path())?;
    let mut mcp = TestAppServer::builder()
        .with_codex_home(codex_home.path())
        .without_managed_config()
        .build_initialized()
        .await?;
    if recovery == Some("interrupt") {
        let list = mcp
            .send_hooks_list_request(HooksListParams {
                cwds: vec![codex_home.path().to_path_buf()],
                ..Default::default()
            })
            .await?;
        let HooksListResponse { data } = mcp.read_response(list).await?;
        let hook = data[0]
            .hooks
            .iter()
            .find(|hook| {
                hook.source == HookSource::User && hook.event_name == HookEventName::PreCompact
            })
            .expect("user config should register the pre-compact hook");
        let trust = mcp
            .send_config_batch_write_request(ConfigBatchWriteParams {
                edits: vec![ConfigEdit {
                    key_path: "hooks.state".to_string(),
                    value: json!({hook.key.clone(): {"trusted_hash": hook.current_hash}}),
                    merge_strategy: MergeStrategy::Upsert,
                }],
                file_path: None,
                expected_version: None,
                reload_user_config: true,
            })
            .await?;
        let _: ConfigWriteResponse = mcp.read_response(trust).await?;
    }
    let request = mcp
        .send_thread_start_request_with_auto_env(ThreadStartParams::default())
        .await?;
    let ThreadStartResponse { thread, .. } = mcp.read_response(request).await?;
    let request = mcp
        .send_raw_request(
            "thread/goal/set",
            Some(json!({"threadId": thread.id, "objective": "Finish the work"})),
        )
        .await?;
    let _: ThreadGoalSetResponse = mcp.read_response(request).await?;

    for turn in 1..=turns {
        if turn == 3 && matches!(recovery, Some("final_answer" | "commentary")) {
            let delta: serde_json::Value = timeout(
                Duration::from_secs(30),
                mcp.read_notification("item/agentMessage/delta"),
            )
            .await??;
            assert_eq!(json!("Useful progress"), delta["delta"]);
        }
        let completed: TurnCompletedNotification = timeout(
            Duration::from_secs(30),
            mcp.read_notification("turn/completed"),
        )
        .await??;
        let expected = if recovery == Some("interrupt") && turn > 1 {
            TurnStatus::Interrupted
        } else {
            TurnStatus::Completed
        };
        assert_eq!(expected, completed.turn.status);
        assert_eq!(None, completed.turn.error);
    }
    timeout(Duration::from_secs(30), async {
        loop {
            let notification: ThreadGoalUpdatedNotification =
                mcp.read_notification("thread/goal/updated").await?;
            if notification.goal.status == ThreadGoalStatus::Blocked {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;
    server.verify().await;
    Ok(())
}
