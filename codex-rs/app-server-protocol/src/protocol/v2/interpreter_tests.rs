use super::InterpreterHarnessListResponse;
use super::InterpreterModelListResponse;
use super::InterpreterProviderListResponse;
use crate::ClientRequest;
use crate::ClientResponsePayload;
use crate::RequestId;
use pretty_assertions::assert_eq;
use serde_json::json;

#[test]
fn interpreter_list_requests_round_trip() -> anyhow::Result<()> {
    for wire in [
        json!({"method":"interpreter/harness/list","id":4,"params":{"providerId":"openrouter","model":"openai/o3-mini"}}),
        json!({"method":"interpreter/harness/list","id":5,"params":{"providerId":"anthropic","model":null}}),
        json!({"method":"interpreter/provider/list","id":1,"params":{"includeUnconfigured":true}}),
        json!({"method":"interpreter/model/list","id":2,"params":{"modelProvider":"deepseek","includeHidden":false}}),
        json!({"method":"interpreter/model/list","id":3,"params":{"modelProvider":null,"includeHidden":null}}),
    ] {
        let request: ClientRequest = serde_json::from_value(wire.clone())?;
        assert_eq!(serde_json::to_value(request)?, wire);
    }
    Ok(())
}

#[test]
fn interpreter_list_results_use_desktop_shapes() -> anyhow::Result<()> {
    let providers = json!({"data":[{
        "id":"fixture", "name":"Fixture", "description":"Synthetic",
        "isCurrent":true, "baseUrl":null, "wireApi":"chat",
        "envKey":null, "configured":true, "isDefault":true
    }]});
    let harnesses = json!({"data":[
        {"id":null,"configName":"codex","label":"Codex","description":"Full","isRecommended":true},
        {"id":"minimal","configName":"minimal","label":"Minimal","description":"Short","isRecommended":false},
        {"id":"terminus","configName":"terminus","label":"Terminus","description":"Terminal","isRecommended":false}
    ]});
    let harness_list: InterpreterHarnessListResponse = serde_json::from_value(harnesses.clone())?;
    let models = json!({"data":[]});
    let provider_list: InterpreterProviderListResponse = serde_json::from_value(providers.clone())?;
    let model_list: InterpreterModelListResponse = serde_json::from_value(models.clone())?;
    for (payload, wire) in [
        (ClientResponsePayload::from(harness_list), harnesses),
        (ClientResponsePayload::from(provider_list), providers),
        (ClientResponsePayload::from(model_list), models),
    ] {
        assert_eq!(
            payload.into_jsonrpc_parts(RequestId::Integer(7))?,
            (RequestId::Integer(7), wire)
        );
    }
    Ok(())
}

#[test]
fn interpreter_local_desktop_wire_round_trips() -> anyhow::Result<()> {
    use super::InterpreterLocalAcquireResponse;
    use super::InterpreterLocalCancelResponse;
    use super::InterpreterLocalListResponse;
    use super::InterpreterLocalPrepareResponse;
    use crate::ServerNotification;

    let attempt = "decaf000-0000-4000-8000-000000000001";
    let size = 7_381_381_664_u64;
    for wire in [
        json!({"method":"interpreter/local/list","id":1,"params":{}}),
        json!({"method":"interpreter/local/list","id":12,"params":{"model":"fixture"}}),
        json!({"method":"interpreter/local/prepare","id":7,"params":{"model":"fixture"}}),
        json!({"method":"interpreter/local/prepare","id":8,"params":{"model":null}}),
        json!({"method":"interpreter/local/prepare","id":21,"params":{"model":"fixture","prefix":"advanced-v1"}}),
        json!({"method":"interpreter/local/prepare","id":16,"params":{"model":"fixture","prefix":"simple-v1"}}),
        json!({"method":"interpreter/local/acquire","id":2,"params":{"model":"fixture","downloadId":attempt}}),
        json!({"method":"interpreter/local/cancel","id":3,"params":{"downloadId":attempt}}),
    ] {
        let request: ClientRequest = serde_json::from_value(wire.clone())?;
        assert!(request.serialization_scope().is_none());
        assert_eq!(serde_json::to_value(request)?, wire);
    }
    for wire in [
        json!({"method":"interpreter/local/list","id":4,"params":{"path":"fixture"}}),
        json!({"method":"interpreter/local/list","id":13,"params":{"model":null}}),
        json!({"method":"interpreter/local/list","id":14,"params":{"model":42}}),
        json!({"method":"interpreter/local/prepare","id":15,"params":{}}),
        json!({"method":"interpreter/local/prepare","id":22,"params":{"model":"fixture","prefix":null}}),
        json!({"method":"interpreter/local/prepare","id":23,"params":{"model":"fixture","prefix":"AdvancedV1"}}),
        json!({"method":"interpreter/local/prepare","id":24,"params":{"model":"fixture","prefix":["advanced-v1"]}}),
        json!({"method":"interpreter/local/prepare","id":17,"params":{"model":"fixture","prefix":"custom"}}),
        json!({"method":"interpreter/local/prepare","id":18,"params":{"model":"fixture","prefix":"simple-v1","messages":[]}}),
        json!({"method":"interpreter/local/prepare","id":19,"params":{"model":"fixture","prefix":{"text":"fixture"}}}),
        json!({"method":"interpreter/local/prepare","id":20,"params":{"model":"fixture","prefix":{"simple-v1":null}}}),
        json!({"method":"interpreter/local/prepare","id":9,"params":{"model":1}}),
        json!({"method":"interpreter/local/prepare","id":10,"params":{"prompt":"fixture"}}),
        json!({"method":"interpreter/local/prepare","id":11,"params":{"url":"fixture"}}),
        json!({"method":"interpreter/local/acquire","id":5,"params":{"model":"fixture","downloadId":attempt,"url":"fixture"}}),
        json!({"method":"interpreter/local/cancel","id":6,"params":{"download_id":attempt}}),
    ] {
        assert!(serde_json::from_value::<ClientRequest>(wire).is_err());
    }
    let list = json!({"engineAvailable":false,"models":[{"id":"fixture","displayName":"Synthetic","sizeBytes":size,"downloaded":false}]});
    let acquired = json!({"model":"fixture","sizeBytes":size});
    let cancel = json!({"cancelled":true});
    let prepared = InterpreterLocalPrepareResponse { ready: true };
    let listed: InterpreterLocalListResponse = serde_json::from_value(list.clone())?;
    let done: InterpreterLocalAcquireResponse = serde_json::from_value(acquired.clone())?;
    let accepted: InterpreterLocalCancelResponse = serde_json::from_value(cancel.clone())?;
    for (payload, wire) in [
        (ClientResponsePayload::from(listed), list),
        (ClientResponsePayload::from(done), acquired),
        (ClientResponsePayload::from(accepted), cancel),
        (ClientResponsePayload::from(prepared), json!({"ready":true})),
    ] {
        assert_eq!(
            payload.into_jsonrpc_parts(RequestId::Integer(7))?,
            (RequestId::Integer(7), wire)
        );
    }
    let wire = json!({"method":"interpreter/local/progress","params":{"model":"fixture","downloadId":attempt,"downloadedBytes":32,"totalBytes":size}});
    let event: ServerNotification = serde_json::from_value(wire.clone())?;
    assert_eq!(serde_json::to_value(event)?, wire);
    Ok(())
}

#[test]
fn interpreter_harness_name_is_typed_and_legacy_native_keeps_null_id() -> anyhow::Result<()> {
    let mut legacy =
        json!({"data":[{"id":null,"label":"Native","description":"Legacy","isRecommended":true}]});
    let decoded: InterpreterHarnessListResponse = serde_json::from_value(legacy.clone())?;
    assert_eq!(serde_json::to_value(decoded)?, legacy);
    for retired in ["auto", "native", "claude-code", "terminus-2"] {
        legacy["data"][0]["configName"] = json!(retired);
        assert!(serde_json::from_value::<InterpreterHarnessListResponse>(legacy.clone()).is_err());
    }
    Ok(())
}
