//! AI provider factory and re-exports.

mod ollama;
mod openai;
pub mod provider;

pub use ollama::OllamaModel;
pub use openai::OpenAiCompatibleModel;
pub use provider::{
    AiConfig, ChatMessage, CompletionRequest, LanguageModel, ProviderKind, strip_code_fences,
};

/// Build the configured model behind the shared trait object.
pub fn build_model(config: &AiConfig) -> Box<dyn LanguageModel> {
    build_model_with_timeout(config, None)
}

/// Build a model with an explicit HTTP timeout. Used for connection checks so
/// a dead endpoint cannot hang the background task forever.
pub fn build_model_with_timeout(
    config: &AiConfig,
    timeout: Option<std::time::Duration>,
) -> Box<dyn LanguageModel> {
    match config.kind {
        ProviderKind::OpenAiCompatible => {
            let mut model = OpenAiCompatibleModel::new(
                config.base_url.clone(),
                config.model.clone(),
                config.api_key.clone(),
                config.max_tokens,
                config.temperature,
            );
            if let Some(timeout) = timeout {
                model = model.with_timeout(timeout);
            }
            Box::new(model)
        }
        ProviderKind::Ollama => {
            let mut model = OllamaModel::new(
                config.base_url.clone(),
                config.model.clone(),
                config.max_tokens,
                config.temperature,
            );
            if let Some(timeout) = timeout {
                model = model.with_timeout(timeout);
            }
            Box::new(model)
        }
    }
}

/// Lightweight chat request used by the settings window to check a provider.
/// Returns the model reply on success; the caller measures the latency.
pub fn test_connection(
    config: &AiConfig,
    timeout: std::time::Duration,
) -> crate::error::Result<String> {
    let model = build_model_with_timeout(config, Some(timeout));
    model.chat(&[ChatMessage::user("ping")])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_builds_both_backends() {
        let openai = build_model(&AiConfig::default());
        assert!(openai.name().starts_with("openai-compatible/"));

        let ollama = build_model(&AiConfig {
            kind: ProviderKind::Ollama,
            base_url: "http://localhost:11434".into(),
            model: "qwen2.5-coder".into(),
            ..AiConfig::default()
        });
        assert!(ollama.name().starts_with("ollama/"));
    }
}
