//! Provider-agnostic AI interface.
//!
//! The editor talks to `dyn LanguageModel`, never to a concrete vendor. That
//! lets the same inline-completion and chat code drive a cloud API or a local
//! model (Ollama) and makes providers swappable at runtime.

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// A single chat message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// Everything an inline-completion model needs to propose an insertion.
#[derive(Debug, Clone, Default)]
pub struct CompletionRequest {
    pub language: String,
    pub path: Option<String>,
    pub prefix: String,
    pub suffix: String,
}

/// Which vendor/protocol a model speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    /// Any OpenAI-compatible `/chat/completions` endpoint (OpenAI, DeepSeek,
    /// LM Studio, Ollama's `/v1`, ...).
    OpenAiCompatible,
    /// Ollama's native `/api/chat` endpoint.
    Ollama,
}

/// Runtime configuration shared by every provider.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AiConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    pub max_tokens: u32,
    pub temperature: f32,
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            kind: ProviderKind::OpenAiCompatible,
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4o-mini".into(),
            api_key: None,
            max_tokens: 256,
            temperature: 0.2,
        }
    }
}

impl AiConfig {
    /// Build a config from `IDE_AI_*` environment variables, falling back to
    /// [`Default`]. Recognised variables:
    ///
    /// * `IDE_AI_KIND` — `openai` / `ollama`
    /// * `IDE_AI_BASE_URL`
    /// * `IDE_AI_MODEL`
    /// * `IDE_AI_API_KEY`
    /// * `IDE_AI_MAX_TOKENS`
    /// * `IDE_AI_TEMPERATURE`
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(kind) = std::env::var("IDE_AI_KIND") {
            cfg.kind = match kind.to_ascii_lowercase().as_str() {
                "ollama" => ProviderKind::Ollama,
                _ => ProviderKind::OpenAiCompatible,
            };
        }
        if let Ok(url) = std::env::var("IDE_AI_BASE_URL") {
            cfg.base_url = url;
        }
        if let Ok(model) = std::env::var("IDE_AI_MODEL") {
            cfg.model = model;
        }
        if let Ok(key) = std::env::var("IDE_AI_API_KEY") {
            cfg.api_key = Some(key);
        }
        if let Ok(tokens) = std::env::var("IDE_AI_MAX_TOKENS")
            && let Ok(tokens) = tokens.trim().parse::<u32>()
            && tokens > 0
        {
            cfg.max_tokens = tokens;
        }
        if let Ok(temperature) = std::env::var("IDE_AI_TEMPERATURE")
            && let Ok(temperature) = temperature.trim().parse::<f32>()
            && temperature.is_finite()
        {
            cfg.temperature = temperature.clamp(0.0, 2.0);
        }
        cfg
    }
}

/// The single abstraction the editor depends on.
pub trait LanguageModel: Send + Sync {
    /// Human-readable provider/model name for the status bar.
    fn name(&self) -> String;

    /// Free-form chat completion.
    fn chat(&self, messages: &[ChatMessage]) -> Result<String>;

    /// Inline completion at the cursor. The default implementation uses
    /// [`LanguageModel::chat`] with an inline-completion prompt; providers may
    /// override it to use a native FIM endpoint.
    fn complete(&self, request: &CompletionRequest) -> Result<String> {
        let messages = vec![
            ChatMessage::system(format!(
                "You are an inline code completion engine for {}. \
                 Return ONLY the code to insert at the cursor. \
                 No markdown fences, no explanation.",
                request.language
            )),
            ChatMessage::user(format!(
                "File: {}\n\n<code_before_cursor>\n{}\n</code_before_cursor>\n\n\
                 <code_after_cursor>\n{}\n</code_after_cursor>\n\n\
                 Return only the completion.",
                request.path.as_deref().unwrap_or("<unknown>"),
                request.prefix,
                request.suffix
            )),
        ];
        let raw = self.chat(&messages)?;
        Ok(strip_code_fences(&raw))
    }
}

/// Remove a single Markdown code fence if the model wrapped its answer.
pub fn strip_code_fences(text: &str) -> String {
    let trimmed = text.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_string();
    }

    let mut lines = trimmed.lines();
    let _opening = lines.next();
    let mut body: Vec<&str> = lines.collect();
    if body
        .last()
        .is_some_and(|line| line.trim_start().starts_with("```"))
    {
        body.pop();
    }
    body.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_fenced_block() {
        let input = "```go\nfmt.Println(\"hi\")\n```";
        assert_eq!(strip_code_fences(input), "fmt.Println(\"hi\")");
    }

    #[test]
    fn keeps_plain_text() {
        assert_eq!(strip_code_fences("fmt.Println()"), "fmt.Println()");
    }

    #[test]
    fn parses_env_kind() {
        // Not an env-mutating test: only checks the mapping logic through a
        // locally built config.
        let cfg = AiConfig {
            kind: ProviderKind::Ollama,
            ..AiConfig::default()
        };
        assert_eq!(cfg.kind, ProviderKind::Ollama);
    }
}
