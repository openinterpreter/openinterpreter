//! The Local catalog and harness inspection must work without acquiring a GGUF.

use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::ClientRequest;
use codex_app_server_protocol::InterpreterHarnessArgumentsInspectParams;
use codex_app_server_protocol::InterpreterHarnessArgumentsInspectResponse;
use codex_app_server_protocol::InterpreterModelListParams;
use codex_app_server_protocol::InterpreterModelListResponse;
use codex_llamacpp::LOCAL_MODEL_SPECS;
use codex_model_provider_info::LOCAL_OSS_PROVIDER_ID;
use pretty_assertions::assert_eq;
use tempfile::TempDir;

#[tokio::test]
async fn selected_local_provider_lists_ggufs_and_inspects_harness_without_download() -> Result<()> {
    let home = TempDir::new()?;
    let model = &LOCAL_MODEL_SPECS[0];
    let config_path = home.path().join("config.toml");
    std::fs::write(
        &config_path,
        format!(
            "model_provider = '{LOCAL_OSS_PROVIDER_ID}'\nmodel = '{}'\n",
            model.id
        ),
    )?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let initial_config = std::fs::read(&config_path)?;

    let catalog: InterpreterModelListResponse = server
        .request(|request_id| ClientRequest::InterpreterModelList {
            request_id,
            params: InterpreterModelListParams::default(),
        })
        .await?;
    assert!(catalog.data.iter().any(|entry| entry.id == model.id));
    let downloads = catalog.local_downloads.expect("Local availability");
    assert_eq!(downloads.len(), LOCAL_MODEL_SPECS.len());
    assert!(downloads.iter().all(|entry| !entry.downloaded));

    let inspect: InterpreterHarnessArgumentsInspectResponse = server
        .request(
            |request_id| ClientRequest::InterpreterHarnessArgumentsInspect {
                request_id,
                params: InterpreterHarnessArgumentsInspectParams {
                    provider_id: LOCAL_OSS_PROVIDER_ID.to_string(),
                    model: model.id.to_string(),
                    harness: Some("local".to_string()),
                },
            },
        )
        .await?;
    assert_eq!(inspect.arguments["modelSha256"], model.sha256);
    assert_eq!(inspect.arguments["contextWindow"], model.context_window);
    assert_eq!(std::fs::read(&config_path)?, initial_config);
    Ok(())
}
