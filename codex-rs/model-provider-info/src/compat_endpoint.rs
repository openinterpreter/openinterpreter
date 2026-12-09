//! Endpoint rule for the Chat and Messages compatibility wires.
//!
//! These wires talk to third-party and self-hosted servers. Like the previous
//! fork, they accept plain HTTP on any host so LAN servers (vLLM, Ollama, a
//! Docker service name) keep working. Responses providers keep upstream's
//! rules. Userinfo, fragments and queries are still rejected so credentials
//! never ride in the URL and request paths stay well formed.

use url::Url;

/// Validates a Chat or Messages provider `base_url` without echoing it.
pub fn validate_compat_base_url(value: &str) -> Result<Url, String> {
    let url = Url::parse(value).map_err(|_| "invalid base_url URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "base_url must use HTTP or HTTPS with a host, without userinfo or a fragment"
                .to_string(),
        );
    }
    if url.query().is_some() {
        return Err("base_url must not contain a query".to_string());
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::validate_compat_base_url;

    #[test]
    fn accepts_lan_and_service_name_http() {
        for url in [
            "http://192.168.1.20:8000/v1",
            "http://vllm:8000/v1",
            "http://ollama.lan:11434/v1",
            "http://127.0.0.1:8080/v1",
            "https://api.example.com/v1",
        ] {
            validate_compat_base_url(url).unwrap_or_else(|err| panic!("{url}: {err}"));
        }
    }

    #[test]
    fn rejects_credentials_fragments_queries_and_other_schemes() {
        for url in [
            "http://user:secret@vllm:8000/v1",
            "http://vllm:8000/v1#frag",
            "http://vllm:8000/v1?key=1",
            "ftp://vllm/v1",
            "not a url",
        ] {
            let err = validate_compat_base_url(url).expect_err(url);
            assert!(!err.contains("secret"), "{err}");
        }
    }
}
