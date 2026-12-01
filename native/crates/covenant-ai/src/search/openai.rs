//! OpenAI web-search adapter: a non-streaming Responses call with the native
//! `web_search` tool, `max_output_tokens: 300` and `reasoning.effort: low`.

use serde_json::{json, Value};

use super::{SearchConfig, SearchError, SearchResult};
use crate::transport::HttpRequest;

pub const LABEL: &str = "OpenAI";
pub const SEARCH_MODEL: &str = "gpt-6-luna";
pub const MAX_OUTPUT_TOKENS: u64 = 300;
pub const MIN_SEARCH_TIMEOUT_MS: u64 = 3_000;
pub const NO_SUMMARY: &str = "No web search summary returned.";

fn api_key(config: &SearchConfig) -> Result<&str, SearchError> {
    config
        .openai_api_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            SearchError::new(
                "OpenAI API key is missing. Add it in Settings > AI > Providers & Keys to use OpenAI web search.",
            )
        })
}

pub fn build_request(config: &SearchConfig, query: &str) -> Result<HttpRequest, SearchError> {
    let api_key = api_key(config)?;
    let body = json!({
        "model": SEARCH_MODEL,
        "tools": [{ "type": "web_search" }],
        "max_output_tokens": MAX_OUTPUT_TOKENS,
        "reasoning": { "effort": "low" },
        "input": [{
            "role": "user",
            "content": [{
                "type": "input_text",
                "text": format!(
                    "Search the web for: {query}\n\nReturn a concise, factual summary of the most relevant results. Include source links. Do not answer from memory."
                )
            }]
        }]
    });

    let base = config.openai_base_url.trim_end_matches('/');
    Ok(HttpRequest::post_json(format!("{base}/responses"), &body)
        .with_header("Authorization", format!("Bearer {api_key}"))
        .with_header("User-Agent", &config.user_agent)
        .with_timeout_ms(Some(config.timeout_ms.max(MIN_SEARCH_TIMEOUT_MS))))
}

fn source_snippet(source: &Value) -> String {
    ["snippet", "description"]
        .iter()
        .find_map(|key| source.get(*key).and_then(Value::as_str))
        .unwrap_or_default()
        .to_string()
}

fn extract_sources(output: Option<&Value>) -> Vec<SearchResult> {
    let Some(Value::Array(items)) = output else {
        return Vec::new();
    };
    let mut sources = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("web_search_call") {
            continue;
        }
        let Some(action) = item.get("action") else {
            continue;
        };
        let mut raw: Vec<&Value> = Vec::new();
        if let Some(Value::Array(entries)) = action.get("sources") {
            raw.extend(entries);
        }
        if let Some(Value::Array(entries)) = action.get("results") {
            for entry in entries {
                if let Some(Value::Array(nested)) = entry.get("results") {
                    raw.extend(nested);
                }
            }
        }
        for source in raw {
            let url = ["url", "link", "href"]
                .iter()
                .find_map(|key| source.get(*key).and_then(Value::as_str))
                .unwrap_or_default();
            if url.is_empty() || seen.iter().any(|seen_url| seen_url == url) {
                continue;
            }
            seen.push(url.to_string());
            let title = ["title", "name"]
                .iter()
                .find_map(|key| source.get(*key).and_then(Value::as_str))
                .unwrap_or(url)
                .to_string();
            sources.push(SearchResult {
                title,
                url: url.to_string(),
                snippet: source_snippet(source),
                published_at: None,
            });
        }
    }
    sources
}

/// Returns `(summary, sources)`.
pub fn parse_payload(payload: &Value) -> (String, Vec<SearchResult>) {
    let summary = payload
        .get("output_text")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(NO_SUMMARY)
        .to_string();
    (summary, extract_sources(payload.get("output")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn config() -> SearchConfig {
        let mut config = SearchConfig::default();
        config.openai_api_key = Some("sk-test".into());
        config
    }

    #[test]
    fn builds_the_responses_body() {
        let request = build_request(&config(), "rust").expect("request");
        assert_eq!(request.url, "https://api.openai.com/v1/responses");
        assert_eq!(request.header("Authorization"), Some("Bearer sk-test"));
        let body = request.json_body().expect("body");
        assert_eq!(body["model"], "gpt-6-luna");
        assert_eq!(body["tools"][0], json!({ "type": "web_search" }));
        assert_eq!(body["max_output_tokens"], 300);
        assert_eq!(body["reasoning"]["effort"], "low");
        let text = body["input"][0]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(text.starts_with("Search the web for: rust"));
        assert!(text.ends_with("Do not answer from memory."));
    }

    #[test]
    fn missing_key_is_actionable() {
        let error = build_request(&SearchConfig::default(), "q").expect_err("missing key");
        assert_eq!(
            error.message(),
            "OpenAI API key is missing. Add it in Settings > AI > Providers & Keys to use OpenAI web search."
        );
    }

    #[test]
    fn parses_summary_and_deduped_sources() {
        let payload = json!({
            "output_text": "  summary  ",
            "output": [{
                "type": "web_search_call",
                "action": {
                    "sources": [
                        { "title": "A", "url": "https://a.test", "snippet": "snip" },
                        { "url": "https://b.test" }
                    ],
                    "results": [{ "results": [
                        { "name": "A again", "link": "https://a.test" }
                    ] }]
                }
            }]
        });
        let (summary, sources) = parse_payload(&payload);
        assert_eq!(summary, "summary");
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].title, "A");
        assert_eq!(sources[0].snippet, "snip");
        assert_eq!(sources[1].title, "https://b.test");
    }

    #[test]
    fn falls_back_when_no_summary_is_returned() {
        let (summary, sources) = parse_payload(&json!({}));
        assert_eq!(summary, NO_SUMMARY);
        assert!(sources.is_empty());
    }
}
