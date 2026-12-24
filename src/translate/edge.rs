//! Fallback **Translation Engine**: Microsoft Edge direct endpoint.

use super::{Direction, TranslateError};
use reqwest::Client;
use serde::Deserialize;

const ENDPOINT: &str = "https://edge.microsoft.com/translate/translatetext";

#[derive(Debug, Deserialize)]
struct EdgeItem {
    translations: Vec<EdgeTranslation>,
}

#[derive(Debug, Deserialize)]
struct EdgeTranslation {
    text: String,
}

/// Parses the JSON array returned by `edge.microsoft.com/translate/translatetext`.
pub(crate) fn parse_response(body: &str) -> Result<String, TranslateError> {
    let items: Vec<EdgeItem> =
        serde_json::from_str(body).map_err(|err| TranslateError::Parse(format!("Edge: {err}")))?;
    let text = items
        .into_iter()
        .flat_map(|item| item.translations)
        .map(|entry| entry.text)
        .collect::<Vec<_>>()
        .join("\n");
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(TranslateError::EmptyResponse("Edge"));
    }
    Ok(trimmed.to_owned())
}

/// Executes a direct zero-auth translation request against Microsoft Edge.
pub(crate) async fn translate(
    client: &Client,
    text: &str,
    direction: Direction,
) -> Result<String, TranslateError> {
    let target = match direction {
        Direction::ToSimplifiedChinese => "zh-Hans",
        Direction::ToEnglish => "en",
    };

    let response = client
        .post(ENDPOINT)
        .query(&[("from", ""), ("to", target)])
        .json(&[text])
        .send()
        .await
        .map_err(|err| TranslateError::Network(format!("Edge: {err}")))?;

    let status = response.status();
    if !status.is_success() {
        return Err(TranslateError::HttpStatus {
            engine: "Edge",
            status: status.as_u16(),
        });
    }

    let body = response
        .text()
        .await
        .map_err(|err| TranslateError::Network(format!("Edge body: {err}")))?;
    parse_response(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_edge_array() {
        let json = r#"[{"detectedLanguage":{"language":"en","score":1.0},"translations":[{"text":"能量是严格守恒的。","to":"zh-Hans"}]}]"#;
        assert_eq!(parse_response(json).unwrap(), "能量是严格守恒的。");
    }

    #[test]
    fn rejects_empty_edge_response() {
        assert!(parse_response("[]").is_err());
        assert!(parse_response(r#"[{"translations":[{"text":"   "}]}]"#).is_err());
    }
}
