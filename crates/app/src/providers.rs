//! Bridges the synchronous `corvus-core` LSP client and AI model into the GPUI
//! editor provider traits.
//!
//! Provider methods return `Task`, so every blocking call is pushed onto
//! `smol::unblock` — the UI thread never blocks on the language server.

use std::sync::Arc;

use corvus_core::ai::{CompletionRequest, LanguageModel};
use corvus_core::lsp::LspClient;
use gpui_kit::component::input::{
    CompletionProvider, DefinitionProvider, HoverProvider, Position, Rope, RopeExt,
};
use gpui_kit::*;
use lsp_types::{
    CompletionContext, CompletionResponse, GotoDefinitionResponse, InlineCompletionContext,
    InlineCompletionItem, InlineCompletionResponse, InsertTextFormat, LocationLink,
};

use crate::workspace::WslPathMap;

#[derive(Clone)]
pub struct LspProviders {
    pub client: Arc<LspClient>,
    pub uri: String,
    pub language_id: String,
    /// `None` when AI is disabled/unconfigured; inline completion then returns
    /// an empty result instead of hitting a network endpoint.
    pub model: Option<Arc<dyn LanguageModel>>,
    /// Set for WSL projects: maps Linux URIs returned by the server back to the
    /// Windows UNC paths the UI understands.
    pub path_map: Option<WslPathMap>,
}

impl LspProviders {
    /// LSP positions are UTF-16 code units by default, not characters.
    fn position(rope: &Rope, offset: usize) -> Position {
        let point = rope.offset_to_point(offset);
        let line = rope.slice_line(point.row);
        Position::new(
            point.row as u32,
            line.byte_to_utf16_idx(point.column) as u32,
        )
    }
}

impl CompletionProvider for LspProviders {
    fn completions(
        &self,
        rope: &Rope,
        offset: usize,
        _trigger: CompletionContext,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let position = Self::position(rope, offset);
        let client = self.client.clone();
        let uri = self.uri.clone();

        cx.background_spawn(async move {
            let value =
                smol::unblock(move || client.completion(&uri, position.line, position.character))
                    .await?;
            let response: CompletionResponse = serde_json::from_value(value)?;
            Ok(response)
        })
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
        let prefix = full.get(..offset).unwrap_or(&full).to_string();
        let suffix = full.get(offset..).unwrap_or("").to_string();
        let request = CompletionRequest {
            language: self.language_id.clone(),
            path: Some(self.uri.clone()),
            prefix,
            suffix,
        };

        cx.background_spawn(async move {
            let text = smol::unblock(move || model.complete(&request)).await?;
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
        let client = self.client.clone();
        let uri = self.uri.clone();

        cx.background_spawn(async move {
            let value =
                smol::unblock(move || client.hover(&uri, position.line, position.character))
                    .await?;
            let hover: Option<lsp_types::Hover> = serde_json::from_value(value)?;
            Ok(hover)
        })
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
        let client = self.client.clone();
        let uri = self.uri.clone();
        let path_map = self.path_map.clone();

        cx.background_spawn(async move {
            let value =
                smol::unblock(move || client.definition(&uri, position.line, position.character))
                    .await?;
            let response: Option<GotoDefinitionResponse> = serde_json::from_value(value)?;

            let links = match response {
                None => Vec::new(),
                Some(GotoDefinitionResponse::Scalar(location)) => {
                    vec![LocationLink {
                        target_uri: windows_uri(&path_map, location.uri),
                        target_range: location.range,
                        target_selection_range: location.range,
                        origin_selection_range: None,
                    }]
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

/// Map a Linux `file://` URI from the server to the Windows UNC URI.
fn windows_uri(path_map: &Option<WslPathMap>, uri: lsp_types::Uri) -> lsp_types::Uri {
    let Some(map) = path_map else {
        return uri;
    };
    map.windows_uri(uri.as_str())
        .and_then(|uri| uri.parse().ok())
        .unwrap_or(uri)
}
