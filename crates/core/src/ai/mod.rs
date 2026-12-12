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
    match config.kind {
        ProviderKind::OpenAiCompatible => Box::new(OpenAiCompatibleModel::new(
            config.base_url.clone(),
            config.model.clone(),
            config.api_key.clone(),
            config.max_tokens,
            config.temperature,
        )),
        ProviderKind::Ollama => Box::new(OllamaModel::new(
            config.base_url.clone(),
            config.model.clone(),
            config.max_tokens,
            config.temperature,
        )),
    }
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
