//! Read-only Workstation picker requests. Keep provider credentials out of the wire types.

use super::Model;
use crate::JsonSchema;
use crate::TS;
use serde::Deserialize;
use serde::Serialize;

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterProviderListParams {
    /// Include bundled presets as well as configured providers. Defaults to true.
    #[ts(optional = nullable)]
    pub include_unconfigured: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterProviderListResponse {
    pub data: Vec<InterpreterProvider>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterProvider {
    pub id: String,
    pub name: String,
    pub description: String,
    pub is_current: bool,
    #[ts(optional)]
    pub base_url: Option<String>,
    #[ts(optional)]
    pub wire_api: Option<WireApiDto>,
    /// Environment variable name only.
    #[ts(optional)]
    pub env_key: Option<String>,
    /// Configuration state only. No authentication or connectivity check is performed.
    pub configured: bool,
    pub is_default: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export_to = "v2/")]
pub enum WireApiDto {
    Responses,
    Chat,
    Messages,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterModelListParams {
    /// Omit to use the active provider.
    #[ts(optional = nullable)]
    pub model_provider: Option<String>,
    #[ts(optional = nullable)]
    pub include_hidden: Option<bool>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterModelListResponse {
    pub data: Vec<Model>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalListParams {
    /// Omit for discovery. When present, only this exact catalog ID is checked.
    #[serde(
        default,
        deserialize_with = "list_model",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "String", skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub model: Option<String>,
}

fn list_model<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalListResponse {
    pub engine_available: bool,
    pub models: Vec<InterpreterLocalModel>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalModel {
    pub id: String,
    pub display_name: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
    pub downloaded: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalAcquireParams {
    pub model: String,
    pub download_id: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalAcquireResponse {
    pub model: String,
    #[ts(type = "number")]
    pub size_bytes: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalCancelParams {
    pub download_id: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalCancelResponse {
    pub cancelled: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalPrepareParams {
    // Explicit built-in selection. Null withdraws the hint.
    #[serde(deserialize_with = "Option::deserialize")]
    #[schemars(
        required,
        schema_with = "crate::protocol::serde_helpers::nullable_string_schema"
    )]
    #[ts(type = "string | null")]
    pub model: Option<String>,
    // Opt in only for a matching fresh chat. Never accept prompt text.
    #[serde(
        default,
        deserialize_with = "prepare_prefix",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(
        with = "InterpreterLocalPrefix",
        skip_serializing_if = "Option::is_none"
    )]
    #[ts(optional)]
    pub prefix: Option<InterpreterLocalPrefix>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, JsonSchema, TS)]
#[ts(export_to = "v2/")]
pub enum InterpreterLocalPrefix {
    #[serde(rename = "simple-v1")]
    #[ts(rename = "simple-v1")]
    SimpleV1,
    #[serde(rename = "advanced-v1")]
    #[ts(rename = "advanced-v1")]
    AdvancedV1,
}

// Accept only the string representation, never an externally tagged object.
fn prepare_prefix<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<InterpreterLocalPrefix>, D::Error> {
    match String::deserialize(d)?.as_str() {
        "advanced-v1" => Ok(Some(InterpreterLocalPrefix::AdvancedV1)),
        "simple-v1" => Ok(Some(InterpreterLocalPrefix::SimpleV1)),
        _ => Err(serde::de::Error::custom("unknown Local prefix")),
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalPrepareResponse {
    // Point-in-time engine readiness only. This never attests to a cache hit.
    pub ready: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterLocalProgressNotification {
    pub download_id: String,
    pub model: String,
    #[ts(type = "number")]
    pub downloaded_bytes: u64,
    #[ts(type = "number")]
    pub total_bytes: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterHarnessListParams {
    pub provider_id: String,
    #[ts(optional = nullable)]
    pub model: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterHarnessListResponse {
    pub data: Vec<InterpreterHarness>,
}

/// Config value for an explicit selection. Auto is a policy, never a row.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export_to = "v2/")]
pub enum InterpreterHarnessConfigName {
    Codex,
    Minimal,
    Terminus,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, JsonSchema, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export_to = "v2/")]
pub struct InterpreterHarness {
    #[ts(optional = nullable)]
    pub id: Option<String>,
    /// Present on rebuilt servers. Older discovery responses only carried id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub config_name: Option<InterpreterHarnessConfigName>,
    pub label: String,
    pub description: String,
    pub is_recommended: bool,
}

#[cfg(test)]
#[path = "interpreter_tests.rs"]
mod tests;
