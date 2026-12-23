//! Primary **Translation Engine**: Bilibili `Index-Translate-35B-A3B`.

use super::{Direction, TranslateError};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

const ENDPOINT: &str = "https://index-translate.bilibili.com/v1/chat/completions";
const MODEL: &str = "Index-Translate-35B-A3B";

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

/// Builds the upstream direct-translation prompt for `Index-Translate-35B-A3B`.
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

/// Parses an OpenAI-compatible chat completion JSON response.
pub(crate) fn parse_response(body: &str) -> Result<String, TranslateError> {
    let parsed: ChatResponse =
        serde_json::from_str(body).map_err(|err| TranslateError::Parse(format!("Index: {err}")))?;
    let content = parsed
        .choices
        .into_iter()
        .find_map(|choice| choice.message.content)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or(TranslateError::EmptyResponse("Index"))?;
    Ok(content)
}

/// Executes a non-streaming translation request against Bilibili `Index-Translate`.
pub(crate) fn translate(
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
        .json(&payload)
        .send()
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
    fn rejects_empty_choices_or_blank_content() {
        assert!(parse_response(r#"{"choices":[]}"#).is_err());
        assert!(parse_response(r#"{"choices":[{"message":{"content":"   "}}]}"#).is_err());
    }
}
