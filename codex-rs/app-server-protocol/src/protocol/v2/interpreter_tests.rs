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
    let models = json!({"data":[]});
    let provider_list: InterpreterProviderListResponse = serde_json::from_value(providers.clone())?;
    let model_list: InterpreterModelListResponse = serde_json::from_value(models.clone())?;
    for (payload, wire) in [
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
