//! Exa adapter: `POST https://api.exa.ai/search` with a bearer key.

use serde_json::{json, Value};

use super::{normalize_search_results, SearchConfig, SearchError, SearchResult};
use crate::transport::HttpRequest;

pub const LABEL: &str = "Exa";
const ENDPOINT: &str = "https://api.exa.ai/search";

fn api_key(config: &SearchConfig) -> Result<&str, SearchError> {
    config
        .exa_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            SearchError::new("Exa API key is missing. Add it in Settings > AI > Web Search.")
        })
}

pub fn build_request(config: &SearchConfig, query: &str) -> Result<HttpRequest, SearchError> {
    let api_key = api_key(config)?;
    let body = json!({
        "query": query,
        "type": "lite",
        "numResults": 6,
        "contents": { "text": { "maxCharacters": 1200 } }
    });
    Ok(HttpRequest::post_json(ENDPOINT, &body)
        .with_header("Accept", "application/json")
        .with_header("Authorization", format!("Bearer {api_key}"))
        .with_header("User-Agent", &config.user_agent)
        .with_timeout_ms(Some(config.timeout_ms)))
}

pub fn parse_payload(payload: &Value) -> Vec<SearchResult> {
    normalize_search_results(Some(payload), &["text"], &["publishedDate"])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> SearchConfig {
        let mut config = SearchConfig::default();
        config.exa_api_key = Some("exa-key".into());
        config
    }

    #[test]
    fn builds_the_documented_body_and_auth_header() {
        let request = build_request(&config(), "rust").expect("request");
        assert_eq!(request.url, ENDPOINT);
        assert_eq!(request.header("Authorization"), Some("Bearer exa-key"));
        let body = request.json_body().expect("body");
        assert_eq!(body["query"], "rust");
        assert_eq!(body["type"], "lite");
        assert_eq!(body["numResults"], 6);
        assert_eq!(body["contents"]["text"]["maxCharacters"], 1200);
    }

    #[test]
    fn missing_key_is_actionable() {
        let error = build_request(&SearchConfig::default(), "q").expect_err("missing key");
        assert_eq!(
            error.message(),
            "Exa API key is missing. Add it in Settings > AI > Web Search."
        );
    }

    #[test]
    fn parses_text_and_published_date() {
        let payload = json!({
            "results": [
                { "url": "https://a.test", "title": "A", "text": "body", "publishedDate": "2026-03-03" }
            ]
        });
        let results = parse_payload(&payload);
        assert_eq!(results[0].snippet, "body");
        assert_eq!(results[0].published_at.as_deref(), Some("2026-03-03"));
    }
}
