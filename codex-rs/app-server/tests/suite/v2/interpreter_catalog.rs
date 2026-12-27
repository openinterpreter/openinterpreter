//! Workstation uses these JSON-RPC requests before the user has selected a model.

use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::InterpreterModelListResponse;
use codex_app_server_protocol::InterpreterProviderListResponse;
use codex_app_server_protocol::RequestId;
use codex_models_manager::model_info::generic_model_info;
use codex_protocol::openai_models::ModelVisibility;
use codex_protocol::openai_models::ModelsResponse;
use pretty_assertions::assert_eq;
use serde_json::Value;
use serde_json::json;
use tempfile::TempDir;
use wiremock::MockServer;

async fn list(server: &mut TestAppServer, method: &str, params: Value) -> Result<Vec<Value>> {
    let id = server.send_request(method, Some(params)).await?;
    let response: Value = server.read_response(id).await?;
    assert!(!response.to_string().contains("fixture-private"));
    // Round-trip the actual wire result, including nonempty model rows.
    if method == PROVIDERS {
        let typed: InterpreterProviderListResponse = serde_json::from_value(response.clone())?;
        assert_eq!(serde_json::to_value(typed)?, response);
    } else if method == MODELS {
        let typed: InterpreterModelListResponse = serde_json::from_value(response.clone())?;
        assert_eq!(serde_json::to_value(typed)?, response);
        assert!(response.get("localDownloads").is_none());
    }
    Ok(serde_json::from_value(response["data"].clone())?)
}

const PROVIDERS: &str = "interpreter/provider/list";
const MODELS: &str = "interpreter/model/list";

#[tokio::test]
async fn discovery_is_scoped_and_does_not_change_the_default() -> Result<()> {
    let home = TempDir::new()?;
    let config = home.path().join("config.toml");
    std::fs::write(&config, "model_provider = 'deepseek'")?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let providers = list(&mut server, PROVIDERS, json!({"includeUnconfigured":true})).await?;
    assert_eq!(providers, list(&mut server, PROVIDERS, json!({})).await?);
    assert_eq!(providers[0]["id"], "deepseek");
    assert_eq!(providers[0]["isCurrent"], true);
    assert_eq!(providers[0]["isDefault"], true);
    assert!(!providers.iter().any(|row| row["id"] == "local"));
    let active = list(&mut server, MODELS, json!({})).await?;
    assert!(active.iter().all(|row| {
        row["id"]
            .as_str()
            .is_some_and(|id| id.starts_with("deepseek"))
    }));
    assert_eq!(active, list(&mut server, "model/list", json!({})).await?);
    for id in [
        "deepseek",
        "anthropic",
        "openrouter",
        "groq",
        "openai",
        "ollama",
        "lmstudio",
    ] {
        assert!(providers.iter().any(|row| row["id"] == id), "{id}");
        let models = list(&mut server, MODELS, json!({"modelProvider":id})).await?;
        assert_eq!(
            models.iter().filter(|row| row["isDefault"] == true).count(),
            1,
            "{id}"
        );
        assert!(
            models
                .iter()
                .all(|row| row["hidden"] == false && row["displayName"].is_string())
        );
        if id == "anthropic" {
            assert!(
                models
                    .iter()
                    .any(|row| row["id"].as_str().is_some_and(|id| id.contains("claude")))
            );
        }
    }
    for id in [
        "local",
        "missing",
        "Anthropic",
        " anthropic ",
        "builtin:hosted",
        "__app:hosted",
    ] {
        assert!(
            list(&mut server, MODELS, json!({"modelProvider":id}))
                .await?
                .is_empty(),
            "{id}"
        );
    }
    assert_eq!(active, list(&mut server, MODELS, json!({})).await?);
    assert_eq!(
        std::fs::read_to_string(config)?,
        "model_provider = 'deepseek'"
    );
    Ok(())
}

#[tokio::test]
async fn configured_overrides_are_private_and_listing_never_fetches_a_catalog() -> Result<()> {
    let endpoint = MockServer::start().await;
    let home = TempDir::new()?;
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            r#"
model_provider = "deepseek"
[model_providers.anthropic]
name = "Custom gateway"
base_url = "{0}/v1"
wire_api = "chat"
env_key = "FIXTURE_API_KEY"
[model_providers.fixture]
name = "Fixture"
base_url = "{0}/v1?token=fixture-private"
http_headers = {{ Authorization = "Bearer fixture-private" }}
query_params = {{ key = "fixture-private" }}
model_catalog_url = "{0}/models"
[model_providers.basic]
name = "Basic"
base_url = "https://user:fixture-private@example.test/v1"
"#,
            endpoint.uri()
        ),
    )?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .with_env_overrides(&[("FIXTURE_API_KEY", Some("fixture-private"))])
        .build_initialized()
        .await?;
    let providers = list(&mut server, PROVIDERS, json!({"includeUnconfigured":false})).await?;
    assert!(providers.iter().all(|row| row["configured"] == true));
    assert!(!providers.iter().any(|row| row["id"] == "groq"));
    let custom = providers
        .iter()
        .find(|row| row["id"] == "anthropic")
        .expect("configured provider");
    assert_eq!(custom["name"], "Custom gateway");
    assert_eq!(custom["baseUrl"], format!("{}/v1", endpoint.uri()));
    assert_eq!(custom["wireApi"], "chat");
    assert_eq!(custom["envKey"], "FIXTURE_API_KEY");
    for id in ["basic", "fixture"] {
        assert!(
            providers
                .iter()
                .any(|row| row["id"] == id && row["baseUrl"].is_null())
        );
    }
    assert!(
        list(&mut server, MODELS, json!({"modelProvider":"anthropic"}))
            .await?
            .is_empty()
    );
    list(&mut server, MODELS, json!({"modelProvider":"fixture"})).await?;
    assert!(
        endpoint
            .received_requests()
            .await
            .expect("request recording")
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn managed_catalog_retains_hidden_rows_and_rejects_disallowed_providers() -> Result<()> {
    let home = TempDir::new()?;
    let catalog = home.path().join("catalog.json");
    let mut visible = generic_model_info("visible");
    visible.visibility = ModelVisibility::List;
    let mut hidden = generic_model_info("hidden");
    hidden.visibility = ModelVisibility::Hide;
    std::fs::write(
        &catalog,
        serde_json::to_vec(&ModelsResponse {
            models: vec![visible, hidden],
        })?,
    )?;
    std::fs::write(
        home.path().join("config.toml"),
        format!(
            "model_provider = 'local'\nmodel_catalog_json = {}",
            serde_json::to_string(&catalog)?
        ),
    )?;
    std::fs::write(
        home.path().join("requirements.toml"),
        r#"
allowed_model_providers = ["local"]
[model_providers.local]
name = "Managed gateway"
base_url = "https://gateway.example.test/v1"
"#,
    )?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let providers = list(&mut server, PROVIDERS, json!({})).await?;
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["name"], "Managed gateway");
    let visible = list(&mut server, MODELS, json!({})).await?;
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["id"], "visible");
    let all = list(
        &mut server,
        MODELS,
        json!({"modelProvider":"local","includeHidden":true}),
    )
    .await?;
    assert_eq!(all.len(), 2);
    assert!(
        all.iter()
            .any(|row| row["id"] == "hidden" && row["hidden"] == true)
    );
    let id = server
        .send_request(MODELS, Some(json!({"modelProvider":"openai"})))
        .await?;
    let denied = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(denied.error.code, -32600);
    Ok(())
}
