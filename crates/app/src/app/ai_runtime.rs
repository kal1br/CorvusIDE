//! Runtime AI model lifecycle, latency metrics and the local metrics log.
//!
//! The UI keeps a single `Option<Arc<dyn LanguageModel>>`; switching provider
//! or model rebuilds it and reattaches every buffer's providers so inline
//! completions use the new model immediately and the stale completion cache is
//! dropped. Blocking requests stay on `smol::unblock` in the caller.
use super::{ClientSlot, IdeApp};
use corvus_core::ai::{AiConfig, LanguageModel, build_model};
use corvus_core::project::Language;
use gpui_kit::Context;
use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// Number of recent samples kept per metric.
pub(crate) const WINDOW: usize = 128;
/// Rotate `ai-metrics.log` once it reaches this size.
pub(crate) const LOG_MAX_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MetricKind {
    Ghost,
    Response,
}

impl MetricKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ghost => "ghost-text",
            Self::Response => "response",
        }
    }
}

/// Sliding window of recent durations (milliseconds for AI, microseconds for
/// input latency).
#[derive(Default, Clone)]
pub(crate) struct SampleWindow {
    samples: VecDeque<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Summary {
    pub last: u32,
    pub p50: u32,
    pub p95: u32,
    pub count: usize,
}

impl SampleWindow {
    pub(crate) fn push(&mut self, value: u32) {
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(value);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.samples.len()
    }

    pub(crate) fn summary(&self) -> Option<Summary> {
        let last = *self.samples.back()?;
        let mut sorted: Vec<u32> = self.samples.iter().copied().collect();
        sorted.sort_unstable();
        Some(Summary {
            last,
            p50: percentile(&sorted, 50),
            p95: percentile(&sorted, 95),
            count: sorted.len(),
        })
    }
}

/// Nearest-rank percentile over a sorted slice.
fn percentile(sorted: &[u32], p: usize) -> u32 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = p
        .saturating_mul(sorted.len())
        .div_ceil(100)
        .saturating_sub(1);
    sorted[rank.min(sorted.len() - 1)]
}

pub(crate) struct Runtime {
    pub ghost: SampleWindow,
    pub response: SampleWindow,
    pub last_ms: Option<u32>,
    pub last_kind: Option<MetricKind>,
    pub last_error: Option<String>,
    /// Write measurements to `ai-metrics.log`. Disabled by default so tests
    /// and temporary runtimes never touch the user's config directory.
    logging: bool,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            ghost: SampleWindow::default(),
            response: SampleWindow::default(),
            last_ms: None,
            last_kind: None,
            last_error: None,
            logging: false,
        }
    }
}

impl Runtime {
    pub(crate) fn record(&mut self, kind: MetricKind, ms: u32, result: Result<(), String>) {
        let (ok, error) = match result {
            Ok(()) => (true, None),
            Err(error) => (false, Some(error)),
        };
        let summary = {
            let window = match kind {
                MetricKind::Ghost => &mut self.ghost,
                MetricKind::Response => &mut self.response,
            };
            window.push(ms);
            window.summary()
        };
        self.last_ms = Some(ms);
        self.last_kind = Some(kind);
        self.last_error = error.clone();
        if self.logging
            && let Some(path) = metrics_log_path()
        {
            let _ = append_metric(&path, kind, ms, ok, error.as_deref(), summary);
        }
    }

    pub(crate) fn record_ghost(&mut self, ms: u32, result: Result<(), String>) {
        self.record(MetricKind::Ghost, ms, result);
    }

    pub(crate) fn record_response(&mut self, ms: u32, result: Result<(), String>) {
        self.record(MetricKind::Response, ms, result);
    }

    pub(crate) fn clear(&mut self) {
        self.ghost = SampleWindow::default();
        self.response = SampleWindow::default();
        self.last_ms = None;
        self.last_kind = None;
        self.last_error = None;
    }

    /// Short status-bar segment: provider/model, last latency and, if present,
    /// the last request error.
    pub(crate) fn status(&self, model: Option<&str>) -> String {
        let Some(model) = model else {
            return "AI: выкл".into();
        };
        let mut text = format!("AI: {}", short_text(model, 30, '…'));
        if let Some(ms) = self.last_ms {
            text.push_str(&format!(" · {ms} мс"));
        }
        if let Some(error) = &self.last_error {
            text.push_str(&format!(" · ошибка: {}", short_text(error, 36, '…')));
        }
        text
    }

    /// Human-readable moving-window summary for the palette / details.
    pub(crate) fn summary_text(&self) -> String {
        let ghost = match self.ghost.summary() {
            Some(s) => format!(
                "ghost-text p50 {} / p95 {} / посл. {} мс (n={})",
                s.p50, s.p95, s.last, s.count
            ),
            None => "ghost-text: нет замеров".into(),
        };
        let response = match self.response.summary() {
            Some(s) => format!(
                "ответ модели p50 {} / p95 {} / посл. {} мс (n={})",
                s.p50, s.p95, s.last, s.count
            ),
            None => "ответ модели: нет замеров".into(),
        };
        format!("{ghost}; {response}")
    }
}

pub(crate) type SharedRuntime = Arc<Mutex<Runtime>>;

pub(crate) fn shared() -> SharedRuntime {
    Arc::new(Mutex::new(Runtime {
        logging: true,
        ..Runtime::default()
    }))
}

/// Build the model for a config, or `None` when AI is disabled.
pub(crate) fn build_ai_model(config: Option<&AiConfig>) -> Option<Arc<dyn LanguageModel>> {
    config.map(|config| Arc::from(build_model(config)) as Arc<dyn LanguageModel>)
}

/// Apply the sensitive-file filter before exposing the model to a buffer.
pub(crate) fn model_for_path(
    model: &Option<Arc<dyn LanguageModel>>,
    path: &Path,
) -> Option<Arc<dyn LanguageModel>> {
    model.clone().filter(|_| !super::opencode::sensitive(path))
}

/// Hide the API key if a provider error ever echoes it, and collapse newlines
/// so the message fits the status bar and one log line.
pub(crate) fn redact_secret(text: &str, secret: Option<&str>) -> String {
    let mut clean = text.replace(['\r', '\n'], " ");
    if let Some(secret) = secret.map(str::trim).filter(|secret| !secret.is_empty()) {
        clean = clean.replace(secret, "***");
    }
    clean.trim().to_string()
}

fn short_text(text: &str, max_chars: usize, ellipsis: char) -> String {
    let mut iter = text.chars();
    let short: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        let mut out: String = short.chars().take(max_chars.saturating_sub(1)).collect();
        out.push(ellipsis);
        out
    } else {
        short
    }
}

pub(crate) fn metrics_log_path() -> Option<PathBuf> {
    super::session::config_path().map(|path| path.with_file_name("ai-metrics.log"))
}

fn unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default()
}

fn append_metric(
    path: &Path,
    kind: MetricKind,
    ms: u32,
    ok: bool,
    error: Option<&str>,
    summary: Option<Summary>,
) -> io::Result<()> {
    append_metric_limited(path, LOG_MAX_BYTES, kind, ms, ok, error, summary)
}

fn append_metric_limited(
    path: &Path,
    limit: u64,
    kind: MetricKind,
    ms: u32,
    ok: bool,
    error: Option<&str>,
    summary: Option<Summary>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(metadata) = fs::metadata(path)
        && metadata.len() >= limit
    {
        let rotated = path.with_file_name(format!(
            "{}.1",
            path.file_name().unwrap_or_default().to_string_lossy()
        ));
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(path, &rotated);
    }
    let mut line = format!(
        "ts={} kind={} ms={} ok={}",
        unix_ms(),
        kind.as_str(),
        ms,
        ok
    );
    if let Some(summary) = summary {
        line.push_str(&format!(
            " p50={} p95={} n={}",
            summary.p50, summary.p95, summary.count
        ));
    }
    if let Some(error) = error {
        line.push_str(&format!(" error={:?}", short_text(error, 200, '…')));
    }
    line.push('\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())
}

impl IdeApp {
    /// Rebuild the model from the current preferences (UI settings or the
    /// legacy `IDE_AI_*` fallback) without restarting the application.
    pub(super) fn apply_ai_config(&mut self, cx: &mut Context<Self>) {
        let config = super::session::current_ai_config(&self.preferences.ai);
        self.set_ai_model(config, cx);
    }

    pub(super) fn set_ai_model(&mut self, config: Option<AiConfig>, cx: &mut Context<Self>) {
        let secret = config.as_ref().and_then(|config| config.api_key.clone());
        self.model = build_ai_model(config.as_ref());
        self.ai_secret = secret;
        if let Ok(mut runtime) = self.ai_runtime.lock() {
            runtime.clear();
        }

        // Recreate providers for every open buffer: the model is replaced and
        // the per-buffer inline-completion cache is reset so old suggestions
        // cannot stick around. `attach_providers` keeps the sensitive filter.
        for index in 0..self.buffers.len() {
            let language = self.buffers[index].language;
            if language == Language::Php {
                if let Some(php) = &self.php {
                    let engine = php.engine.clone();
                    let buffer = &self.buffers[index];
                    self.attach_php_providers(buffer, engine, cx);
                }
                continue;
            }
            let Some(ClientSlot::Ready { client, .. }) = self.clients.get(&language) else {
                continue;
            };
            let client = client.clone();
            let buffer = &self.buffers[index];
            self.attach_providers(buffer, client, cx);
        }

        self.refresh_status();
        cx.notify();
    }

    pub(super) fn ai_status(&self) -> String {
        let model = self.model.as_ref().map(|model| model.name());
        self.ai_runtime
            .lock()
            .map(|runtime| runtime.status(model.as_deref()))
            .unwrap_or_else(|_| "AI: ошибка состояния".into())
    }

    pub(super) fn ai_status_detail(&self) -> String {
        let source = if self.preferences.ai.configured {
            "настройки окна"
        } else if self.model.is_some() {
            "переменные IDE_AI_*"
        } else {
            "не настроен"
        };
        format!("{} · источник: {source}", self.ai_status())
    }

    pub(super) fn ai_summary(&self) -> String {
        self.ai_runtime
            .lock()
            .map(|runtime| runtime.summary_text())
            .unwrap_or_else(|_| "AI: нет данных".into())
    }

    pub(super) fn record_ai_response(&self, ms: u32, result: Result<(), String>) {
        let result = result.map_err(|error| redact_secret(&error, self.ai_secret.as_deref()));
        if let Ok(mut runtime) = self.ai_runtime.lock() {
            runtime.record_response(ms, result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corvus_core::ai::{AiConfig, ProviderKind};
    use std::fs;

    fn temp_file(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "corvus-ai-metrics-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.join("ai-metrics.log")
    }

    #[test]
    fn percentiles_and_window_keep_the_last_samples() {
        let mut window = SampleWindow::default();
        for value in 1..=200u32 {
            window.push(value);
        }
        assert_eq!(window.len(), WINDOW);
        let summary = window.summary().unwrap();
        assert_eq!(summary.last, 200);
        // Window holds 73..=200 (128 samples); nearest-rank p50=index 63,
        // p95=index 121.
        assert_eq!(summary.p50, 136);
        assert_eq!(summary.p95, 194);
        assert_eq!(summary.count, WINDOW);
    }

    #[test]
    fn percentiles_simple_sequence() {
        let mut window = SampleWindow::default();
        for value in 1..=100u32 {
            window.push(value);
        }
        let summary = window.summary().unwrap();
        assert_eq!(summary.p50, 50);
        assert_eq!(summary.p95, 95);
        assert_eq!(summary.last, 100);
    }

    #[test]
    fn runtime_records_separate_windows_and_status_has_no_secret() {
        let mut runtime = Runtime::default();
        runtime.record_ghost(420, Ok(()));
        let error = redact_secret("boom https://host sk-secret", Some("sk-secret"));
        runtime.record_response(1200, Err(error));
        assert_eq!(runtime.ghost.summary().unwrap().last, 420);
        assert_eq!(runtime.response.summary().unwrap().last, 1200);
        assert_eq!(runtime.last_ms, Some(1200));
        let status = runtime.status(Some("openai-compatible/model-with-a-very-long-name-123456"));
        assert!(status.contains("AI: openai-compatible/"));
        assert!(status.contains("1200 мс"));
        assert!(status.contains("ошибка:"));
        assert!(!status.contains("sk-secret"));
        assert!(runtime.status(None) == "AI: выкл");
    }

    #[test]
    fn redact_secret_hides_key_and_newlines() {
        let clean = redact_secret(
            "failed Bearer sk-supersecret\nline2",
            Some("sk-supersecret"),
        );
        assert!(!clean.contains("sk-supersecret"));
        assert!(clean.contains("***"));
        assert!(!clean.contains('\n'));
    }

    #[test]
    fn metric_log_is_appended_rotated_and_has_no_secret() {
        let path = temp_file("log");
        let error = redact_secret("bad sk-secret", Some("sk-secret"));
        append_metric_limited(
            &path,
            120,
            MetricKind::Ghost,
            420,
            false,
            Some(&error),
            Some(Summary {
                last: 420,
                p50: 400,
                p95: 420,
                count: 2,
            }),
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("kind=ghost-text"));
        assert!(text.contains("ms=420"));
        assert!(text.contains("p50=400"));
        assert!(!text.contains("sk-secret"));
        assert!(text.contains("***"));

        // Force one more append past the small test limit -> rotate to .1.
        for _ in 0..10 {
            append_metric_limited(&path, 120, MetricKind::Ghost, 1, true, None, None).unwrap();
        }
        let rotated = path.with_file_name("ai-metrics.log.1");
        assert!(rotated.is_file());
        // Pre-write rotation keeps the file bounded to one line above the limit.
        assert!(fs::metadata(&path).unwrap().len() < 240);
        fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn rebuilding_model_switches_provider_and_respects_sensitive_files() {
        let first = AiConfig {
            kind: ProviderKind::OpenAiCompatible,
            base_url: "http://localhost:1234/v1".into(),
            model: "alpha".into(),
            api_key: Some("sk-secret".into()),
            max_tokens: 64,
            temperature: 0.1,
        };
        let second = AiConfig {
            kind: ProviderKind::Ollama,
            base_url: "http://localhost:11434".into(),
            model: "qwen2.5-coder".into(),
            api_key: None,
            max_tokens: 128,
            temperature: 0.2,
        };
        let model = build_ai_model(Some(&first)).unwrap();
        assert_eq!(model.name(), "openai-compatible/alpha");
        let model = build_ai_model(Some(&second)).unwrap();
        assert_eq!(model.name(), "ollama/qwen2.5-coder");
        assert!(build_ai_model(None).is_none());

        let slot = Some(model);
        assert!(model_for_path(&slot, Path::new("src/main.go")).is_some());
        assert!(model_for_path(&slot, Path::new(".env")).is_none());
        assert!(model_for_path(&slot, Path::new("keys/server.key")).is_none());
        assert!(model_for_path(&None, Path::new("src/main.go")).is_none());
    }
}
