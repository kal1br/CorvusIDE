//! Native Ollama `/api/chat` client.
//!
//! Ollama also exposes an OpenAI-compatible endpoint under `/v1`; this native
//! implementation exists so the provider abstraction is demonstrably not tied
//! to the OpenAI shape.

use std::time::Duration;

use reqwest::blocking::Client;
use serde_json::{Value, json};

use crate::error::{Error, Result};

use super::provider::{ChatMessage, LanguageModel};

pub struct OllamaModel {
    http: Client,
    base_url: String,
    model: String,
    max_tokens: u32,
    temperature: f32,
}

impl OllamaModel {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        max_tokens: u32,
        temperature: f32,
    ) -> Self {
        Self {
            http: Client::new(),
            base_url: base_url.into(),
            model: model.into(),
            max_tokens,
            temperature,
        }
    }

    /// Replace the HTTP client with one that times out after `timeout`.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.http = Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| Client::new());
        self
    }

    fn endpoint(&self) -> String {
        format!("{}/api/chat", self.base_url.trim_end_matches('/'))
    }

    pub fn build_body(&self, messages: &[ChatMessage]) -> Value {
        json!({
            "model": &self.model,
            "messages": messages,
            "stream": false,
            "options": {
                "temperature": self.temperature,
                "num_predict": self.max_tokens
            }
        })
    }
}

impl LanguageModel for OllamaModel {
    fn name(&self) -> String {
        format!("ollama/{}", self.model)
    }

    fn chat(&self, messages: &[ChatMessage]) -> Result<String> {
        let response = self
            .http
            .post(self.endpoint())
            .json(&self.build_body(messages))
            .send()?
            .error_for_status()?;

        let value: Value = response.json()?;
        extract_content(&value)
            .ok_or_else(|| Error::Protocol(format!("unexpected ollama response: {value}")))
    }
}

/// Pull `message.content` out of an Ollama `/api/chat` response.
pub fn extract_content(value: &Value) -> Option<String> {
    value
        .get("message")?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_body() {
        let model = OllamaModel::new("http://localhost:11434", "qwen2.5-coder", 64, 0.2);
        let body = model.build_body(&[ChatMessage::system("s"), ChatMessage::user("u")]);
        assert_eq!(body["model"], "qwen2.5-coder");
        assert_eq!(body["stream"], false);
        assert_eq!(body["options"]["num_predict"], 64);
        assert_eq!(body["messages"][1]["content"], "u");
    }

    #[test]
    fn extracts_content() {
        let value = json!({ "message": { "role": "assistant", "content": "ok" } });
        assert_eq!(extract_content(&value).as_deref(), Some("ok"));
    }
}
