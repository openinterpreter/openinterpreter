//! Output token limit for Messages requests.
//!
//! Carried from the previous fork's Messages harnesses: 64,000 tokens for the
//! Z.AI ZCode endpoint and for Claude Opus 4.6 or newer, 32,000 otherwise.

const DEFAULT_MAX_TOKENS: u32 = 32_000;
const LARGE_MAX_TOKENS: u32 = 64_000;
const ZCODE_BASE_URL: &str = "https://api.z.ai/api/anthropic";

/// Returns the `max_tokens` value for a Messages request to `base_url` for `model`.
pub fn messages_max_tokens(base_url: &str, model: &str) -> u32 {
    if base_url
        .trim_end_matches('/')
        .eq_ignore_ascii_case(ZCODE_BASE_URL)
        || is_claude_opus_4_6_or_newer(model)
    {
        LARGE_MAX_TOKENS
    } else {
        DEFAULT_MAX_TOKENS
    }
}

fn is_claude_opus_4_6_or_newer(model: &str) -> bool {
    let model = canonical_claude_model_slug(model).to_ascii_lowercase();
    [
        "claude-opus-4-",
        "claude-opus-4.",
        "claude-opus4-",
        "claude-opus4.",
    ]
    .into_iter()
    .find_map(|prefix| {
        model
            .strip_prefix(prefix)
            .and_then(parse_leading_minor_version)
    })
    .is_some_and(|minor| minor >= 6)
}

fn canonical_claude_model_slug(model: &str) -> &str {
    let model = model.split(':').next().unwrap_or(model);
    model.rsplit('/').next().unwrap_or(model)
}

fn parse_leading_minor_version(suffix: &str) -> Option<u32> {
    let digits = suffix
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    digits.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::messages_max_tokens;
    use pretty_assertions::assert_eq;

    #[test]
    fn matches_the_previous_fork_limits() {
        let anthropic = "https://api.anthropic.com";
        for (base_url, model, expected) in [
            (anthropic, "claude-sonnet-4-5", 32_000),
            (anthropic, "claude-sonnet-4-6", 32_000),
            (anthropic, "claude-opus-4-5-20251101", 32_000),
            (anthropic, "claude-opus-4-6", 64_000),
            (anthropic, "claude-opus-4.7", 64_000),
            (anthropic, "anthropic/claude-opus-4-6:thinking", 64_000),
            (anthropic, "claude-opus-4-10", 64_000),
            ("https://api.z.ai/api/anthropic/", "glm-4.6", 64_000),
            ("https://api.minimax.io/anthropic/v1", "MiniMax-M2", 32_000),
            ("http://vllm:8000/v1", "some-model", 32_000),
        ] {
            assert_eq!(messages_max_tokens(base_url, model), expected, "{model}");
        }
    }
}
