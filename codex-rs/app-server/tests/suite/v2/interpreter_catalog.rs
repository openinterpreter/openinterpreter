//! Workstation uses these JSON-RPC requests before the user has selected a model.

use anyhow::Result;
use app_test_support::TestAppServer;
use codex_app_server_protocol::InterpreterHarnessListResponse;
use codex_app_server_protocol::InterpreterModelListResponse;
use codex_app_server_protocol::InterpreterProviderListResponse;
use codex_app_server_protocol::RequestId;
use codex_config::harness::Harness;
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
    } else if method == HARNESSES {
        let typed: InterpreterHarnessListResponse = serde_json::from_value(response.clone())?;
        assert_eq!(serde_json::to_value(typed)?, response);
    } else if method == MODELS {
        let typed: InterpreterModelListResponse = serde_json::from_value(response.clone())?;
        assert_eq!(serde_json::to_value(typed)?, response);
        assert!(response.get("localDownloads").is_none());
    }
    Ok(serde_json::from_value(response["data"].clone())?)
}

const PROVIDERS: &str = "interpreter/provider/list";
const HARNESSES: &str = "interpreter/harness/list";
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
        if id != "local" {
            assert!(
                list(
                    &mut server,
                    HARNESSES,
                    json!({"providerId":id,"model":"gpt-test"})
                )
                .await?
                .is_empty(),
                "{id}"
            );
        }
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
async fn harnesses_follow_model_family_without_mutating_the_active_catalog() -> Result<()> {
    let home = TempDir::new()?;
    let path = home.path().join("config.toml");
    let config = "model_provider = 'deepseek'\nmodel = 'openai/o3-mini'";
    std::fs::write(&path, config)?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let before = list(&mut server, "model/list", json!({})).await?;
    for (params, expected) in [
        (
            json!({"providerId":"local","model":"openai/gpt-synthetic"}),
            json!("minimal"),
        ),
        (json!({"providerId":"local"}), json!("minimal")),
        (json!({"providerId":"deepseek"}), json!("minimal")),
        (
            json!({"providerId":"deepseek","model":"vendor/coder"}),
            json!("minimal"),
        ),
        (
            json!({"providerId":"openrouter","model":"openai/gpt-test"}),
            Value::Null,
        ),
        (
            json!({"providerId":"openrouter","model":"vendor/coder"}),
            json!("minimal"),
        ),
        (
            json!({"providerId":"anthropic","model":null}),
            json!("minimal"),
        ),
        (json!({"providerId":"openai"}), Value::Null),
    ] {
        let choices = list(&mut server, HARNESSES, params.clone()).await?;
        assert_eq!(choices.len(), Harness::MODES.len());
        assert_eq!(choices[0].get("id"), Some(&Value::Null));
        assert_eq!(choices[1]["id"], "minimal");
        assert_eq!(choices[1]["label"], "Simple");
        assert_eq!(
            choices
                .iter()
                .filter(|row| row["isRecommended"] == true)
                .count(),
            1
        );
        for (choice, mode) in choices.into_iter().zip(Harness::MODES) {
            assert_eq!(choice["configName"], mode.definition().name);
            if choice["configName"] != "codex" {
                assert_eq!(choice["id"], choice["configName"]);
            }
            assert_eq!(
                choice["isRecommended"],
                choice["id"] == expected,
                "{params}"
            );
            for field in ["label", "description"] {
                assert!(choice[field].as_str().is_some_and(|text| !text.is_empty()));
            }
        }
    }
    assert_eq!(before, list(&mut server, "model/list", json!({})).await?);
    assert_eq!(std::fs::read_to_string(path)?, config);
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
    let choices = list(
        &mut server,
        HARNESSES,
        json!({"providerId":"fixture","model":"vendor/coder"}),
    )
    .await?;
    assert_eq!(choices.len(), Harness::MODES.len());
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
    assert_eq!(
        list(&mut server, HARNESSES, json!({"providerId":"local"}))
            .await?
            .len(),
        Harness::MODES.len()
    );
    let gateway = list(
        &mut server,
        HARNESSES,
        json!({"providerId":"local","model":"openai/gpt-5"}),
    )
    .await?;
    assert_eq!(gateway[0]["configName"], "codex");
    assert_eq!(gateway[0]["isRecommended"], true);
    let id = server
        .send_request(
            HARNESSES,
            Some(json!({"providerId":"openai","model":"gpt-test"})),
        )
        .await?;
    let denied = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(denied.error.code, -32600);
    let id = server
        .send_request(MODELS, Some(json!({"modelProvider":"openai"})))
        .await?;
    let denied = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(denied.error.code, -32600);
    Ok(())
}

#[tokio::test]
async fn native_local_is_offline_strict_and_preserves_generic_discovery() -> Result<()> {
    let home = TempDir::new()?;
    let endpoint = MockServer::start().await;
    let config = format!(
        "model_provider = 'fixture'\n[model_providers.fixture]\nname = 'Fixture'\nbase_url = '{}/v1'\n",
        endpoint.uri()
    );
    std::fs::write(home.path().join("config.toml"), &config)?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .build()
        .await?;
    server
        .initialize_with_client_info(codex_app_server_protocol::ClientInfo {
            name: "codex_ui".to_string(),
            title: None,
            version: "0.1.0".to_string(),
        })
        .await?;
    let before = list(&mut server, PROVIDERS, json!({})).await?;
    let id = server
        .send_request("interpreter/local/list", Some(json!({})))
        .await?;
    let rows: Value = server.read_response(id).await?;
    let typed: codex_app_server_protocol::InterpreterLocalListResponse =
        serde_json::from_value(rows.clone())?;
    assert_eq!(serde_json::to_value(&typed)?, rows);
    assert!(!typed.engine_available);
    let expected = &codex_provider_catalog::bundled_provider_catalog_entry("local")
        .unwrap()
        .models;
    assert_eq!(typed.models.len(), expected.len());
    for (actual, entry) in typed.models.iter().zip(expected) {
        assert_eq!(actual.id, entry.id);
        assert_eq!(actual.display_name, entry.display_name);
        assert_eq!(
            actual.size_bytes,
            entry.gguf.as_ref().unwrap().expected_bytes
        );
        assert!(!actual.downloaded);
    }
    let id = server
        .send_request(
            "interpreter/local/list",
            Some(json!({"model":expected[1].id})),
        )
        .await?;
    let selected: Value = server.read_response(id).await?;
    assert_eq!(
        selected,
        json!({"engineAvailable":false,"models":[typed.models[1]]})
    );
    for params in [
        json!({"model":expected[0].id}),
        json!({"model":"unlisted"}),
        json!({"model":null}),
    ] {
        let id = server
            .send_request("interpreter/local/prepare", Some(params))
            .await?;
        assert_eq!(
            server.read_response::<Value>(id).await?,
            json!({"ready":false})
        );
    }
    let attempt = "facade00-1000-4000-8000-000000000001";
    for (method, params, code) in [
        ("list", json!({"fixture-private":"ignored"}), -32602),
        ("list", json!([]), -32602),
        ("list", json!({"model":null}), -32602),
        ("list", json!({"model":"unlisted"}), -32602),
        ("list", json!({"model":""}), -32602),
        ("prepare", json!({"prompt":"fixture-private"}), -32602),
        (
            "acquire",
            json!({"model":"../fixture-private","downloadId":attempt}),
            -32602,
        ),
        (
            "acquire",
            json!({"model":expected[0].id,"downloadId":attempt,"url":"fixture-private"}),
            -32602,
        ),
        (
            "acquire",
            json!({"model":expected[0].id,"downloadId":attempt}),
            -32600,
        ),
        ("cancel", json!({"downloadId":"fixture-private"}), -32602),
    ] {
        let id = server
            .send_request(&format!("interpreter/local/{method}"), Some(params))
            .await?;
        let failure = server
            .read_stream_until_error_message(RequestId::Integer(id))
            .await?;
        assert_eq!(failure.error.code, code);
        assert!(failure.error.data.is_none());
        assert!(!failure.error.message.contains("fixture-private"));
    }
    let id = server
        .send_request(
            "interpreter/local/cancel",
            Some(json!({"downloadId":attempt})),
        )
        .await?;
    assert_eq!(
        server.read_response::<Value>(id).await?,
        json!({"cancelled":false})
    );
    assert_eq!(before, list(&mut server, PROVIDERS, json!({})).await?);
    assert_eq!(
        std::fs::read_to_string(home.path().join("config.toml"))?,
        config
    );
    assert!(!home.path().join("models").exists());
    assert!(endpoint.received_requests().await.unwrap().is_empty());
    Ok(())
}

#[tokio::test]
async fn harness_local_launch_pins_are_separate_from_recommendations() -> Result<()> {
    for mode in Harness::MODES {
        let home = TempDir::new()?;
        let name = mode.definition().name;
        let config = format!(
            "model_provider = 'local'\nmodel = 'openai/gpt-synthetic'\nharness = '{name}'\n"
        );
        std::fs::write(home.path().join("config.toml"), config)?;
        let mut server = TestAppServer::builder()
            .with_codex_home(home.path())
            .without_auto_env()
            .build_initialized()
            .await?;
        let id = server
            .send_request("config/read", Some(json!({"includeLayers":false})))
            .await?;
        let effective: Value = server.read_response(id).await?;
        assert_eq!(effective["config"]["harness"], name);
        let choices = list(&mut server, HARNESSES, json!({"providerId":"local"})).await?;
        assert_eq!(choices.len(), Harness::MODES.len());
        assert!(choices.iter().any(|row| row["configName"] == name));
        let recommended: Vec<_> = choices
            .iter()
            .filter(|row| row["isRecommended"] == true)
            .collect();
        assert_eq!(recommended.len(), 1);
        assert_eq!(recommended[0]["configName"], "minimal");
    }
    Ok(())
}

#[tokio::test]
async fn harnesses_recheck_policy_for_warm_local_even_with_an_explicit_model() -> Result<()> {
    let home = TempDir::new()?;
    std::fs::write(home.path().join("config.toml"), "model_provider = 'local'")?;
    let mut server = TestAppServer::builder()
        .with_codex_home(home.path())
        .without_auto_env()
        .build_initialized()
        .await?;
    let params = json!({"providerId":"local","model":"openai/gpt-synthetic"});
    let choices = list(&mut server, HARNESSES, params.clone()).await?;
    assert_eq!(choices[1]["isRecommended"], true);

    std::fs::write(
        home.path().join("requirements.toml"),
        "allowed_model_providers = ['openai']",
    )?;
    let id = server.send_request(HARNESSES, Some(params)).await?;
    let denied = server
        .read_stream_until_error_message(RequestId::Integer(id))
        .await?;
    assert_eq!(denied.error.code, -32600);
    Ok(())
}
