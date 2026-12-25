//! Primary **Translation Engine**: Bilibili `Index-Translate-9B`.

use super::{Direction, TranslateError};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

const ENDPOINT: &str = "https://index-translate.bilibili.com/v1/chat/completions";
const MODEL: &str = "Index-Translate-9B";

/// Scales the per-request timeout by input length so short lookups fail over
/// fast while giving `Index-Translate-9B` enough headroom under load.
pub(crate) fn request_timeout(char_count: usize) -> Duration {
    match char_count {
        0..=120 => Duration::from_millis(4500),
        121..=500 => Duration::from_secs(6),
        501..=1500 => Duration::from_secs(8),
        _ => Duration::from_secs(12),
    }
}

#[derive(Debug, Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 1],
    temperature: f32,
    stream: bool,
    chat_template_kwargs: ChatTemplateKwargs,
}

#[derive(Debug, Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: String,
}

#[derive(Debug, Serialize)]
struct ChatTemplateKwargs {
    enable_thinking: bool,
}

#[derive(Debug, Deserialize)]
struct ChatResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Debug, Deserialize)]
struct ChatChoiceMessage {
    content: Option<String>,
}

/// Builds the upstream direct-translation prompt for `Index-Translate-9B`.
pub(crate) fn build_prompt(text: &str, direction: Direction) -> String {
    match direction {
        Direction::ToSimplifiedChinese => {
            format!("请将以下文本翻译为简体中文，直接输出翻译结果，不要进行任何解释：\n{text}")
        }
        Direction::ToEnglish => {
            format!("Translate the following text into English. Output the translation directly, without any explanation:\n{text}")
        }
    }
}

/// Strips any `<think>...</think>` (or unclosed `<think>...`) reasoning tags
/// defensively in case upstream leaks thinking tokens despite `enable_thinking: false`.
fn strip_think(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let after_open = &rest[start + "<think>".len()..];
        if let Some(end) = after_open.find("</think>") {
            rest = &after_open[end + "</think>".len()..];
        } else {
            return out.trim().to_owned();
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// Parses an OpenAI-compatible chat completion JSON response.
pub(crate) fn parse_response(body: &str) -> Result<String, TranslateError> {
    let parsed: ChatResponse =
        serde_json::from_str(body).map_err(|err| TranslateError::Parse(format!("Index: {err}")))?;
    let content = parsed
        .choices
        .into_iter()
        .find_map(|choice| choice.message.content)
        .map(|s| strip_think(&s))
        .filter(|s| !s.is_empty())
        .ok_or(TranslateError::EmptyResponse("Index"))?;
    Ok(content)
}

/// Executes a non-streaming translation request against Bilibili `Index-Translate`.
pub(crate) async fn translate(
    client: &Client,
    text: &str,
    direction: Direction,
) -> Result<String, TranslateError> {
    let payload = ChatRequest {
        model: MODEL,
        messages: [ChatMessage {
            role: "user",
            content: build_prompt(text, direction),
        }],
        temperature: 0.0,
        stream: false,
        chat_template_kwargs: ChatTemplateKwargs {
            enable_thinking: false,
        },
    };

    let response = client
        .post(ENDPOINT)
        .timeout(request_timeout(text.chars().count()))
        .json(&payload)
        .send()
        .await
        .map_err(|err| TranslateError::Network(format!("Index: {err}")))?;

    let status = response.status();
    if !status.is_success() {
        return Err(TranslateError::HttpStatus {
            engine: "Index",
            status: status.as_u16(),
        });
    }

    let body = response
        .text()
        .await
        .map_err(|err| TranslateError::Network(format!("Index body: {err}")))?;
    parse_response(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_chat_completion() {
        let json =
            r#"{"choices":[{"message":{"role":"assistant","content":"  能量严格守恒。 \n"}}]}"#;
        assert_eq!(parse_response(json).unwrap(), "能量严格守恒。");
    }

    #[test]
    fn scales_timeout_by_input_length() {
        assert_eq!(request_timeout(20), Duration::from_millis(4500));
        assert_eq!(request_timeout(120), Duration::from_millis(4500));
        assert_eq!(request_timeout(250), Duration::from_secs(6));
        assert_eq!(request_timeout(1000), Duration::from_secs(8));
        assert_eq!(request_timeout(2500), Duration::from_secs(12));
    }

    #[test]
    fn strips_leaked_think_blocks_and_rejects_think_only_responses() {
        let with_think = r#"{"choices":[{"message":{"content":"<think>\nchecking idiom\n</think>\n能量严格守恒。"}}]}"#;
        assert_eq!(parse_response(with_think).unwrap(), "能量严格守恒。");

        let multi_think =
            r#"{"choices":[{"message":{"content":"<think>a</think>你好<think>b</think>世界"}}]}"#;
        assert_eq!(parse_response(multi_think).unwrap(), "你好世界");

        let think_only =
            r#"{"choices":[{"message":{"content":"<think>only thinking</think>   "}}]}"#;
        assert!(parse_response(think_only).is_err());

        let unclosed_think =
            r#"{"choices":[{"message":{"content":"<think>truncated reasoning"}}]}"#;
        assert!(parse_response(unclosed_think).is_err());
    }

    #[test]
    fn rejects_empty_choices_or_blank_content() {
        assert!(parse_response(r#"{"choices":[]}"#).is_err());
        assert!(parse_response(r#"{"choices":[{"message":{"content":"   "}}]}"#).is_err());
    }
}
