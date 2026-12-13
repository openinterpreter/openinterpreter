/// Apply the same endpoint policy to configured and resolved Chat/Messages URLs.
/// Queries are not valid on a base URL to which the wire appends a request path.
pub fn validate_compat_base_url(value: &str) -> Result<(), String> {
    let url = codex_http_client::validate_endpoint_url(value, "base_url")?;
    if url.query().is_some() {
        return Err("base_url must not contain a query".to_string());
    }
    Ok(())
}
