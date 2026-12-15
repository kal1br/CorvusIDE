//! Bridges the synchronous `corvus-core` engines (LSP client and the embedded
//! PHP engine) and AI model into the GPUI editor provider traits.
//!
//! Provider methods return `Task`, so every blocking call is pushed onto
//! `smol::unblock` — the UI thread never blocks on a language server or the
//! PHP engine.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use corvus_core::ai::{CompletionRequest, LanguageModel};
use corvus_core::lsp::LspClient;
use corvus_core::php::PhpEngine;
use gpui_kit::component::input::{
    CompletionProvider, DefinitionProvider, HoverProvider, Position, Rope, RopeExt,
};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionItem, CompletionResponse, GotoDefinitionResponse,
    InlineCompletionContext, InlineCompletionItem, InlineCompletionResponse, InsertTextFormat,
    Location, LocationLink,
};

use crate::workspace::WslPathMap;

/// Language intelligence backend for one buffer.
#[derive(Clone)]
pub enum Backend {
    /// External language server (Go, TypeScript, ...).
    Lsp(Arc<LspClient>),
    /// Embedded PHP engine working on the buffer path.
    Php {
        engine: Arc<PhpEngine>,
        path: PathBuf,
    },
}

impl Backend {
    pub fn client(&self) -> Option<&Arc<LspClient>> {
        match self {
            Self::Lsp(client) => Some(client),
            Self::Php { .. } => None,
        }
    }
}

#[derive(Clone)]
pub struct LspProviders {
    pub laravel: crate::laravel::Laravel,
    pub cache: Arc<std::sync::Mutex<Option<(String, String, String)>>>,
    pub backend: Backend,
    pub uri: String,
    pub language_id: String,
    /// `None` when AI is disabled/unconfigured; inline completion then returns
    /// an empty result instead of hitting a network endpoint.
    pub model: Option<Arc<dyn LanguageModel>>,
    /// Shared runtime metrics / last error and the secret used to redact any
    /// accidental echo in provider errors.
    pub runtime: crate::app::ai_runtime::SharedRuntime,
    pub secret: Option<String>,
    /// Refreshes the status bar after a ghost-text measurement.
    pub owner: Option<WeakEntity<crate::app::IdeApp>>,
    /// Set for WSL projects: maps Linux URIs returned by the server back to the
    /// Windows UNC paths the UI understands.
    pub path_map: Option<WslPathMap>,
}

impl LspProviders {
    /// LSP positions are UTF-16 code units by default, not characters.
    pub(crate) fn position(rope: &Rope, offset: usize) -> Position {
        let point = rope.offset_to_point(offset);
        let line = rope.slice_line(point.row);
        Position::new(
            point.row as u32,
            line.byte_to_utf16_idx(point.column) as u32,
        )
    }
}

/// Add engine items after Laravel hints, keeping the first item per label.
pub(crate) fn merge_completion_items(
    mut laravel: Vec<CompletionItem>,
    engine: Vec<CompletionItem>,
) -> Vec<CompletionItem> {
    for item in engine {
        if !laravel.iter().any(|existing| existing.label == item.label) {
            laravel.push(item);
        }
    }
    laravel
}

/// Convert an optional engine location into the editor's `LocationLink` list.
pub(crate) fn definition_links(
    map: &Option<WslPathMap>,
    location: Option<Location>,
) -> Vec<LocationLink> {
    location
        .into_iter()
        .map(|location| crate::app::php_backend::definition_link(map, location))
        .collect()
}

impl CompletionProvider for LspProviders {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let position = Self::position(rope, offset);
        let laravel = if self.language_id == "php" {
            let point = rope.offset_to_point(offset);
            let line = rope.slice_line(point.row).to_string();
            line.get(..point.column)
                .map(|prefix| self.laravel.completions(prefix, position))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let trigger_character = trigger.trigger_character;
        match self.backend.clone() {
            Backend::Php { engine, path } => cx.background_spawn(async move {
                let items = smol::unblock(move || {
                    let items = engine.completion(&path, position, trigger_character.as_deref());
                    merge_completion_items(laravel, items)
                })
                .await;
                Ok(CompletionResponse::Array(items))
            }),
            Backend::Lsp(client) => {
                let uri = self.uri.clone();
                cx.background_spawn(async move {
                    let value = smol::unblock(move || {
                        client.completion(&uri, position.line, position.character)
                    })
                    .await?;
                    let response: CompletionResponse = serde_json::from_value(value)?;
                    Ok(response)
                })
            }
        }
    }

    fn inline_completion(
        &self,
        rope: &Rope,
        offset: usize,
        _trigger: InlineCompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<InlineCompletionResponse>> {
        let Some(model) = self.model.clone() else {
            return Task::ready(Ok(InlineCompletionResponse::Array(vec![])));
        };

        let full = rope.to_string();
        let prefix = full[full.ceil_char_boundary(offset.saturating_sub(6000))..offset].to_owned();
        let suffix =
            full[offset..full.floor_char_boundary((offset + 2000).min(full.len()))].to_owned();
        let cache = self.cache.clone();
        let runtime = self.runtime.clone();
        let secret = self.secret.clone();
        let owner = self.owner.clone();
        let request = CompletionRequest {
            language: self.language_id.clone(),
            path: Some(self.uri.clone()),
            prefix,
            suffix,
        };
        let started = Instant::now();

        cx.spawn(async move |cx| {
            let outcome = smol::unblock(move || {
                if let Ok(guard) = cache.lock()
                    && let Some((before, after, result)) = &*guard
                    && *before == request.prefix
                    && *after == request.suffix
                {
                    return Ok::<_, corvus_core::error::Error>(result.clone());
                }
                let result = model.complete(&request)?;
                if let Ok(mut guard) = cache.lock() {
                    *guard = Some((request.prefix, request.suffix, result.clone()));
                }
                Ok(result)
            })
            .await;
            let elapsed = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
            let text = match outcome {
                Ok(text) => {
                    if let Ok(mut runtime) = runtime.lock() {
                        runtime.record_ghost(elapsed, Ok(()));
                    }
                    text
                }
                Err(err) => {
                    let message =
                        crate::app::ai_runtime::redact_secret(&err.to_string(), secret.as_deref());
                    if let Ok(mut runtime) = runtime.lock() {
                        runtime.record_ghost(elapsed, Err(message));
                    }
                    return Err(err.into());
                }
            };
            if let Some(owner) = owner
                && owner
                    .update(cx, |app, cx| {
                        app.refresh_status();
                        cx.notify();
                    })
                    .is_err()
            {}
            if text.trim().is_empty() {
                return Ok(InlineCompletionResponse::Array(vec![]));
            }
            Ok(InlineCompletionResponse::Array(vec![
                InlineCompletionItem {
                    insert_text: text,
                    filter_text: None,
                    range: None,
                    command: None,
                    insert_text_format: Some(InsertTextFormat::PLAIN_TEXT),
                },
            ]))
        })
    }

    fn is_completion_trigger(&self, _offset: usize, _new_text: &str, _cx: &mut App) -> bool {
        true
    }
}

impl HoverProvider for LspProviders {
    fn hover(
        &self,
        rope: &Rope,
        offset: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Option<lsp_types::Hover>>> {
        let position = Self::position(rope, offset);
        match self.backend.clone() {
            Backend::Php { engine, path } => cx.background_spawn(async move {
                Ok(smol::unblock(move || engine.hover(&path, position)).await)
            }),
            Backend::Lsp(client) => {
                let uri = self.uri.clone();
                cx.background_spawn(async move {
                    let value = smol::unblock(move || {
                        client.hover(&uri, position.line, position.character)
                    })
                    .await?;
                    let hover: Option<lsp_types::Hover> = serde_json::from_value(value)?;
                    Ok(hover)
                })
            }
        }
    }
}

impl DefinitionProvider for LspProviders {
    fn definitions(
        &self,
        rope: &Rope,
        offset: usize,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Vec<LocationLink>>> {
        let position = Self::position(rope, offset);
        match self.backend.clone() {
            Backend::Php { engine, path } => {
                let path_map = self.path_map.clone();
                cx.background_spawn(async move {
                    let location = smol::unblock(move || engine.definition(&path, position)).await;
                    Ok(definition_links(&path_map, location))
                })
            }
            Backend::Lsp(client) => {
                let uri = self.uri.clone();
                let path_map = self.path_map.clone();
                cx.background_spawn(async move {
                    let value = smol::unblock(move || {
                        client.definition(&uri, position.line, position.character)
                    })
                    .await?;
                    let response: Option<GotoDefinitionResponse> = serde_json::from_value(value)?;

                    let links = match response {
                        None => Vec::new(),
                        Some(GotoDefinitionResponse::Scalar(location)) => {
                            definition_links(&path_map, Some(location))
                        }
                        Some(GotoDefinitionResponse::Array(locations)) => locations
                            .into_iter()
                            .map(|location| LocationLink {
                                target_uri: windows_uri(&path_map, location.uri),
                                target_range: location.range,
                                target_selection_range: location.range,
                                origin_selection_range: None,
                            })
                            .collect(),
                        Some(GotoDefinitionResponse::Link(links)) => links
                            .into_iter()
                            .map(|mut link| {
                                link.target_uri = windows_uri(&path_map, link.target_uri);
                                link
                            })
                            .collect(),
                    };

                    Ok(links)
                })
            }
        }
    }
}

/// Map a URI from the server/engine to the URI the UI understands.
fn windows_uri(path_map: &Option<WslPathMap>, uri: lsp_types::Uri) -> lsp_types::Uri {
    crate::app::php_backend::ui_uri(path_map, uri)
}

impl gpui_kit::component::input::InlayHintProvider for LspProviders {
    fn inlay_hints(
        &self,
        text: &Rope,
        range: std::ops::Range<usize>,
        _: &mut Window,
        c: &mut App,
    ) -> Task<Result<Vec<lsp_types::InlayHint>>> {
        let start = Self::position(text, range.start);
        let end = Self::position(text, range.end);
        let Some(client) = self.backend.client().cloned() else {
            return Task::ready(Ok(Vec::new()));
        };
        let uri = self.uri.clone();
        c.background_spawn(async move {
            let params =
                serde_json::json!({"textDocument":{"uri":uri},"range":{"start":start,"end":end}});
            let reply =
                smol::unblock(move || client.request_value("textDocument/inlayHint", params))
                    .await?;
            Ok(
                serde_json::from_value::<Option<Vec<lsp_types::InlayHint>>>(reply)?
                    .unwrap_or_default(),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{definition_links, merge_completion_items};
    use crate::workspace::WslPathMap;
    use lsp_types::{
        CompletionItem, CompletionItemKind, CompletionResponse, Location, Position, Range,
    };
    use std::path::Path;

    #[test]
    fn engine_results_convert_to_provider_shapes_and_wsl_uris() {
        let items = merge_completion_items(
            vec![CompletionItem {
                label: "greet".into(),
                ..Default::default()
            }],
            vec![
                CompletionItem {
                    label: "greet".into(),
                    kind: Some(CompletionItemKind::METHOD),
                    ..Default::default()
                },
                CompletionItem {
                    label: "save".into(),
                    kind: Some(CompletionItemKind::METHOD),
                    ..Default::default()
                },
            ],
        );
        let response = CompletionResponse::Array(items);
        let CompletionResponse::Array(items) = response else {
            panic!("expected array")
        };
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].kind, None);
        assert_eq!(items[1].label, "save");

        let root = Path::new(r"\\wsl.localhost\Ubuntu\home\vova\project");
        let map = WslPathMap::from_unc(root);
        let location = Location::new(
            "file:///home/vova/project/src/User.php".parse().unwrap(),
            Range::new(Position::new(2, 4), Position::new(2, 8)),
        );
        let links = definition_links(&map, Some(location));
        assert_eq!(links.len(), 1);
        assert_eq!(
            links[0].target_uri.as_str(),
            "file://wsl.localhost/Ubuntu/home/vova/project/src/User.php"
        );
        assert_eq!(links[0].target_selection_range.start.line, 2);
        assert!(definition_links(&map, None).is_empty());
    }
}
