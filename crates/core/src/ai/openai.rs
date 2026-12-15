//! OpenAI-compatible chat completions client.

use std::time::Duration;

use reqwest::blocking::Client;
use serde_json::{Value, json};

use crate::error::{Error, Result};

use super::provider::{ChatMessage, LanguageModel};

pub struct OpenAiCompatibleModel {
    http: Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
    max_tokens: u32,
    temperature: f32,
}

impl OpenAiCompatibleModel {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
        max_tokens: u32,
        temperature: f32,
    ) -> Self {
        Self {
            http: Client::new(),
            base_url: base_url.into(),
            model: model.into(),
            api_key,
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
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    /// Build the JSON request body. Exposed for tests and for providers that
    /// need to tweak the payload.
    pub fn build_body(&self, messages: &[ChatMessage]) -> Value {
        json!({
            "model": &self.model,
            "messages": messages,
            "temperature": self.temperature,
            "max_tokens": self.max_tokens,
            "stream": false
        })
    }
}

impl LanguageModel for OpenAiCompatibleModel {
    fn name(&self) -> String {
        format!("openai-compatible/{}", self.model)
    }

    fn chat(&self, messages: &[ChatMessage]) -> Result<String> {
        let mut request = self
            .http
            .post(self.endpoint())
            .json(&self.build_body(messages));

        if let Some(key) = self.api_key.as_deref().filter(|key| !key.is_empty()) {
            request = request.bearer_auth(key);
        }

        let response = request.send()?.error_for_status()?;
        let value: Value = response.json()?;
        extract_content(&value)
            .ok_or_else(|| Error::Protocol(format!("unexpected completion response: {value}")))
    }
}

/// Pull `choices[0].message.content` out of an OpenAI-style response.
pub fn extract_content(value: &Value) -> Option<String> {
    value
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?
        .as_str()
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> OpenAiCompatibleModel {
        OpenAiCompatibleModel::new(
            "http://localhost:1234/v1/",
            "test-model",
            Some("secret".into()),
            128,
            0.1,
        )
    }

    #[test]
    fn endpoint_has_no_double_slash() {
        assert_eq!(
            model().endpoint(),
            "http://localhost:1234/v1/chat/completions"
        );
    }

    #[test]
    fn builds_expected_body() {
        let body = model().build_body(&[ChatMessage::user("hi")]);
        assert_eq!(body["model"], "test-model");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hi");
        assert_eq!(body["max_tokens"], 128);
        assert_eq!(body["stream"], false);
    }

    #[test]
    fn extracts_content() {
        let value = json!({
            "choices": [ { "message": { "role": "assistant", "content": "hello" } } ]
        });
        assert_eq!(extract_content(&value).as_deref(), Some("hello"));
    }

    #[test]
    fn missing_content_returns_none() {
        assert!(extract_content(&json!({ "choices": [] })).is_none());
    }
}
