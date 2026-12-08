//! Help and usage text that names the product, built from `codex-brand`.

use codex_brand::COMMAND;
use codex_brand::PRODUCT_NAME;
use codex_brand::SHORT_NAME;

pub(crate) fn about() -> String {
    PRODUCT_NAME.to_string()
}

pub(crate) fn long_about() -> String {
    format!(
        "{PRODUCT_NAME}\n\nIf no subcommand is specified, options will be forwarded to the interactive CLI."
    )
}

pub(crate) fn usage() -> String {
    format!("{COMMAND} [OPTIONS] [PROMPT]\n       {COMMAND} [OPTIONS] <COMMAND> [ARGS]")
}

pub(crate) fn exec_about() -> String {
    format!("Run {SHORT_NAME} non-interactively")
}

pub(crate) fn doctor_about() -> String {
    format!("Diagnose local {SHORT_NAME} installation, config, auth, and runtime health")
}

pub(crate) fn strict_config_help() -> String {
    format!(
        "Error out when config.toml contains fields that are not recognized by this version of {SHORT_NAME}"
    )
}

pub(crate) fn login_with_api_key_help() -> String {
    format!(
        "Read the API key from stdin (e.g. `printenv OPENAI_API_KEY | {COMMAND} login --with-api-key`)"
    )
}

pub(crate) fn login_with_access_token_help() -> String {
    format!(
        "Read the access token from stdin (e.g. `printenv CODEX_ACCESS_TOKEN | {COMMAND} login --with-access-token`)"
    )
}
