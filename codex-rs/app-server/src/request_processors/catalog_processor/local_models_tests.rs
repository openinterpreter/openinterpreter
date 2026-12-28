use super::*;
use crate::config_manager::ConfigManager;
use crate::outgoing_message::OutgoingEnvelope;
use crate::outgoing_message::OutgoingMessage;
use crate::outgoing_message::OutgoingMessageSender;
use codex_app_server_protocol::RequestId;
use codex_config::CloudConfigBundleLoader;
use codex_config::LoaderOverrides;
use pretty_assertions::assert_eq;
use serde_json::json;
use std::fs;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;

const ID: &str = "feedface-0000-4000-a000-000000000001";

fn request() -> ClientRequest {
    serde_json::from_value(json!({"method":"interpreter/local/acquire","id":1,
        "params":{"model":catalog().unwrap()[0].id,"downloadId":ID}}))
    .unwrap()
}

fn admit(owner: &Downloads, disconnect: &CancellationToken) -> Download {
    owner
        .admit(
            &request(),
            ConnectionId(17),
            ConnectionOrigin::Stdio,
            Some("codex_ui"),
            disconnect,
        )
        .unwrap()
        .unwrap()
}

fn cancel(owner: &Downloads) -> bool {
    let reply = owner
        .cancel(ID)
        .unwrap()
        .unwrap()
        .into_jsonrpc_parts(RequestId::Integer(9))
        .unwrap()
        .1;
    reply["cancelled"].as_bool().unwrap()
}

#[test]
fn only_workstation_stdio_and_canonical_v4_ids() {
    for input in [
        "FEEDFACE-0000-4000-a000-000000000001",
        "feedface-0000-7000-a000-000000000001",
        "feedface-0000-4000-7000-000000000001",
        "feedface00004000a000000000000001",
        "{feedface-0000-4000-a000-000000000001}",
        "../fixture",
    ] {
        assert!(attempt_id(input).is_err());
    }
    let owner = Downloads::default();
    for (origin, client) in [
        (ConnectionOrigin::Stdio, "other"),
        (ConnectionOrigin::WebSocket, "codex_ui"),
        (ConnectionOrigin::RemoteControl, "codex_ui"),
        (ConnectionOrigin::InProcess, "codex_ui"),
    ] {
        assert!(
            owner
                .admit(
                    &request(),
                    ConnectionId(17),
                    origin,
                    Some(client),
                    &CancellationToken::new()
                )
                .is_err()
        );
    }
    assert!(!cancel(&owner));
}

#[test]
fn cancel_before_first_poll_and_after_retirement() {
    let owner = Downloads::default();
    let disconnect = CancellationToken::new();
    let job = admit(&owner, &disconnect);
    assert!(
        owner
            .admit(
                &request(),
                ConnectionId(17),
                ConnectionOrigin::Stdio,
                Some("codex_ui"),
                &disconnect
            )
            .is_err()
    );
    assert!(!cancel(&Downloads::default()));
    assert!(!job.token.is_cancelled());
    assert!(cancel(&owner));
    assert!(!cancel(&owner));
    assert!(job.finish(Ok(None)).is_err());
    assert!(!cancel(&owner));
    assert!(
        owner
            .admit(
                &request(),
                ConnectionId(17),
                ConnectionOrigin::Stdio,
                Some("codex_ui"),
                &disconnect
            )
            .is_err()
    );
    let other = Downloads::default();
    assert!(admit(&other, &disconnect).finish(Ok(None)).is_ok());
    assert!(!cancel(&other));
    let dropped = Downloads::default();
    drop(admit(&dropped, &disconnect));
    assert!(!cancel(&dropped));
}

#[tokio::test]
async fn targeted_progress_stops_on_disconnect_without_affecting_another_pipe() {
    let owner = Downloads::default();
    let disconnect = CancellationToken::new();
    let job = admit(&owner, &disconnect);
    let unrelated = Downloads::default();
    let another = admit(&unrelated, &CancellationToken::new());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let outgoing =
        OutgoingMessageSender::new(tx, codex_analytics::AnalyticsEventsClient::disabled());
    let total = job.model.gguf.as_ref().unwrap().expected_bytes;
    let mut last = None;
    for (downloaded, expected) in [
        (0, total),
        (1, total),
        (total + 1, total),
        (5, total + 1),
        (total, total),
        (total, total),
    ] {
        job.progress(
            &outgoing,
            &mut last,
            Progress {
                downloaded,
                total: expected,
            },
        );
    }
    for expected in [0, total] {
        let OutgoingEnvelope::ToConnection {
            connection_id,
            message: OutgoingMessage::AppServerNotification(event),
            ..
        } = rx.try_recv().unwrap()
        else {
            panic!("expected targeted progress");
        };
        assert_eq!(connection_id, ConnectionId(17));
        assert_eq!(
            serde_json::to_value(event.notification).unwrap(),
            json!({
                "method":"interpreter/local/progress", "params":{
                    "downloadId":ID,"model":job.model.id,"downloadedBytes":expected,"totalBytes":total
                }
            })
        );
    }
    disconnect.cancel();
    job.progress(
        &outgoing,
        &mut None,
        Progress {
            downloaded: 0,
            total,
        },
    );
    assert!(rx.try_recv().is_err());
    assert!(job.token.is_cancelled());
    assert!(!another.token.is_cancelled());
    assert!(!cancel(&owner));
    assert!(cancel(&unrelated));
}

#[tokio::test]
async fn device_layers_recheck_local_settings_without_refetching_cloud() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let loader = CloudConfigBundleLoader::from_getter(move || {
        observed.fetch_add(1, Ordering::SeqCst);
        async { Ok(None) }
    });
    let requirements = home.path().join("requirements.toml");
    let manager = ConfigManager::new_for_tests(
        home.path().to_owned(),
        Vec::new(),
        LoaderOverrides {
            system_requirements_path: Some(requirements.clone()),
            ..LoaderOverrides::without_managed_config_for_tests()
        },
        loader,
    );
    assert!(manager.offline_device_layers().await.is_err());
    let _load = manager.refresh_application_network_policy().await?;
    assert!(check_local(&manager.offline_device_layers().await?).is_ok());
    fs::write(&requirements, "allowed_model_providers = ['openai']")?;
    assert!(check_local(&manager.offline_device_layers().await?).is_err());
    fs::write(
        &requirements,
        "[permissions.network]\nenabled = true\nallow_local_binding = false",
    )?;
    let restricted = manager.offline_device_layers().await?;
    assert!(restricted.requirements().network.is_some());
    assert!(check_local(&restricted).is_err());
    fs::write(&requirements, "")?;
    assert!(check_local(&manager.offline_device_layers().await?).is_ok());
    let provider = bundled_provider_catalog_entry("local").unwrap();
    fs::write(
        home.path().join("config.toml"),
        format!(
            "[model_providers.local]\nname='Local'\nwire_api='chat'\nbase_url='{}'\n",
            provider.base_url
        ),
    )?;
    assert!(check_local(&manager.offline_device_layers().await?).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg(unix)]
#[test]
fn inspection_never_creates_or_follows_model_home() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let outside = tempfile::tempdir()?;
    let root = model_home(home.path(), false).unwrap();
    assert_eq!(root, home.path().join("models"));
    assert!(!root.exists());
    std::os::unix::fs::symlink(outside.path(), &root)?;
    assert!(model_home(home.path(), false).is_err());
    assert!(model_home(home.path(), true).is_err());
    assert_eq!(fs::read_dir(outside.path())?.count(), 0);
    Ok(())
}

fn prepare_request(model: Option<&str>) -> ClientRequest {
    serde_json::from_value(json!({
        "method": "interpreter/local/prepare", "id": 7, "params": {"model": model}
    }))
    .unwrap()
}

#[test]
fn coalesce_only_matching_prefix_hints_and_cancel_on_downgrade() {
    let jobs = Preparations::default();
    let disconnect = CancellationToken::new();
    let id = &catalog().unwrap()[0].id;
    let warm = serde_json::from_value(json!({
        "method": "interpreter/local/prepare", "id": 8,
        "params": {"model": id, "prefix": "simple-v1"}
    }))
    .unwrap();
    let first = jobs.admit(&warm, &disconnect).unwrap();
    let repeated = jobs.admit(&warm, &disconnect).unwrap();
    assert!(Arc::ptr_eq(&first, &repeated));
    let advanced = serde_json::from_value(json!({
        "method": "interpreter/local/prepare", "id": 9,
        "params": {"model": id, "prefix": "advanced-v1"}
    }))
    .unwrap();
    let changed = jobs.admit(&advanced, &disconnect).unwrap();
    assert!(first.cancel.is_cancelled());
    assert!(Arc::ptr_eq(
        &changed,
        &jobs.admit(&advanced, &disconnect).unwrap()
    ));
    let legacy = jobs.admit(&prepare_request(Some(id)), &disconnect).unwrap();
    assert!(changed.cancel.is_cancelled());
    assert!(legacy.prefix.is_none());
    let next = jobs.admit(&warm, &disconnect).unwrap();
    assert!(legacy.cancel.is_cancelled());
    assert!(jobs.admit(&prepare_request(None), &disconnect).is_none());
    assert!(next.cancel.is_cancelled());
}

#[test]
fn preparation_is_desktop_only_and_never_reserves_a_download() {
    let owner = Downloads::default();
    let disconnect = CancellationToken::new();
    let request = prepare_request(Some(&catalog().unwrap()[0].id));
    for (origin, name) in [
        (ConnectionOrigin::WebSocket, "codex_ui"),
        (ConnectionOrigin::RemoteControl, "codex_ui"),
        (ConnectionOrigin::InProcess, "codex_ui"),
        (ConnectionOrigin::Stdio, "other"),
    ] {
        assert!(
            owner
                .admit(&request, ConnectionId(1), origin, Some(name), &disconnect)
                .is_err()
        );
    }
    assert!(
        owner
            .admit(
                &request,
                ConnectionId(1),
                ConnectionOrigin::Stdio,
                Some("codex_ui"),
                &disconnect,
            )
            .unwrap()
            .is_none()
    );
    assert!(owner.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn cold_opens_share_startup_and_retry_after_failure() {
    let jobs = Preparations::default();
    let disconnect = CancellationToken::new();
    let request = prepare_request(Some(&catalog().unwrap()[0].id));
    let open = || jobs.admit(&request, &disconnect).unwrap();
    let first = open();
    let second = open();
    let calls = AtomicUsize::new(0);
    let start = || async {
        calls.fetch_add(1, Ordering::SeqCst);
        tokio::task::yield_now().await;
        true
    };
    let results = tokio::join!(first.run(start()), second.run(start()));
    assert_eq!(results, (true, true));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // A previously ready engine may have idled out or lost its verified file.
    assert!(!open().run(async { false }).await);
    assert!(open().run(start()).await);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn newer_selection_project_withdrawal_and_disconnect_win_in_wire_order() {
    let jobs = Preparations::default();
    let disconnect = CancellationToken::new();
    let models = catalog().unwrap();
    let select = |id: Option<&str>| jobs.admit(&prepare_request(id), &disconnect);
    let stale = select(Some(&models[0].id)).unwrap();
    let switched = select(Some(&models[1].id)).unwrap();
    assert!(!stale.run(async { panic!("stale start") }).await);
    // A project/profile change withdraws even a same-model selection.
    let (ready, ()) = tokio::join!(
        switched.run(async {
            switched.cancel.cancelled().await;
            true
        }),
        async {
            assert!(select(None).is_none());
        }
    );
    assert!(!ready);
    let fresh = select(Some(&models[1].id)).unwrap();
    assert!(!fresh.cancel.is_cancelled());
    assert!(select(Some("unlisted")).is_none());
    assert!(fresh.cancel.is_cancelled());
    let last = select(Some(&models[0].id)).unwrap();
    disconnect.cancel();
    assert!(!last.run(async { panic!("disconnected start") }).await);
}

#[tokio::test]
async fn send_preempts_queued_preparation_before_the_first_poll() {
    let jobs = Preparations::default();
    let disconnect = CancellationToken::new();
    let request = prepare_request(Some(&catalog().unwrap()[0].id));
    let job = jobs.admit(&request, &disconnect).unwrap();
    let send = serde_json::from_value(json!({
        "method": "turn/start", "id": 8, "params": {"threadId":"synthetic","input":[]}
    }))
    .unwrap();
    assert!(jobs.admit(&send, &disconnect).is_none());
    assert!(!job.run(async { panic!("preempted") }).await);
    assert!(!disconnect.is_cancelled());
}

#[test]
fn targeted_list_never_falls_back_to_discovery() {
    let all = list_entries(None).unwrap();
    assert_eq!(all.len(), 5);
    for model in all {
        let selected = list_entries(Some(&model.id)).unwrap();
        assert_eq!(selected.len(), 1);
        assert!(std::ptr::eq(&selected[0], model));
    }
    for id in ["", "unlisted", "../model", &format!("{} ", all[0].id)] {
        assert_eq!(list_entries(Some(id)).unwrap_err().code, -32602);
    }
}

#[tokio::test]
async fn send_keeps_ready_selection_until_withdrawal() {
    let jobs = Preparations::default();
    let disconnect = CancellationToken::new();
    let request = prepare_request(Some(&catalog().unwrap()[0].id));
    let first = jobs.admit(&request, &disconnect).unwrap();
    assert!(first.run(async { true }).await);
    let repeat = jobs.admit(&request, &disconnect).unwrap();
    assert!(!Arc::ptr_eq(&first, &repeat));
    assert!(repeat.run(async { true }).await);
    let send = serde_json::from_value(json!({
        "method":"turn/start", "id":8, "params":{"threadId":"synthetic","input":[]}
    }))
    .unwrap();
    assert!(jobs.admit(&send, &disconnect).is_none());
    assert!(!first.cancel.is_cancelled());
    jobs.admit(&prepare_request(None), &disconnect);
    assert!(first.cancel.is_cancelled());
    assert!(repeat.cancel.is_cancelled());
}
