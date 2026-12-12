# Архитектура

## Принцип: GUI отделён от логики

```
┌─────────────────────────────────────────────┐
│                 ide (GPUI)                  │
│  EditorState ← провайдеры ← LspProviders    │
│        │                        │           │
│        └──────── статус/диагностика ◄───────┘
└───────────────────────┬─────────────────────┘
                        │ Arc
┌───────────────────────▼─────────────────────┐
│              ide-core (без GUI)             │
│  lsp::LspClient     ai::LanguageModel       │
│  project::Language  project::server_for     │
└───────────────────────┬─────────────────────┘
                        │ stdio / HTTP
                 gopls · phpactor · LLM API
```

`ide-core` не зависит от GPUI. Это даёт:
- сборку и юнит-тесты без X11/Wayland/GPU;
- возможность позже вынести в отдельный процесс/IPC;
- переиспользование в CLI/тестах.

## LSP-клиент

`LspClient` — синхронный фасад над долгоживущим процессом сервера:

- **writer thread** — пишет фреймы `Content-Length` в stdin;
- **reader thread** — читает stdout, различает:
  - *response* (`id`, без `method`) → будит ожидающий запрос;
  - *server request* (`id` + `method`) → отвечает заглушкой
    (`workspace/configuration` → `[{}...]`, остальное → `null`), иначе `gopls`
    может зависнуть;
  - *notification* → `publishDiagnostics` складывается в `HashMap<uri, Vec<Value>>`.
- `request_value()` блокирует вызывающий поток до ответа/таймаута (30 c).
  В UI его вызывают только через `smol::unblock` внутри `background_spawn`.

Почему std-потоки, а не async: клиент не привязан к конкретному runtime
(GPUI использует smol, а нам нужна тестируемость). Обмен — через `mpsc`.

## AI-абстракция

```rust
trait LanguageModel: Send + Sync {
    fn name(&self) -> String;
    fn chat(&self, messages: &[ChatMessage]) -> Result<String>;
    fn complete(&self, req: &CompletionRequest) -> Result<String> { /* FIM-prompt */ }
}
```

- `OpenAiCompatibleModel` — `POST {base}/chat/completions`.
- `OllamaModel` — `POST {base}/api/chat`.
- `build_model(&AiConfig)` — фабрика по `ProviderKind`.
- В редакторе inline-completion включён только если заданы `IDE_AI_*`.

Провайдеры не знают о GPUI; `LspProviders` (в `ide`) — единственное место
склейки, и оно гоняет блокирующие вызовы через `smol::unblock`.

## Поток данных в редакторе

1. `InputEvent` → `IdeApp::on_edit` → `textDocument/didChange` (полный текст).
2. Провайдер completion/hover/definition → `background_spawn` → LSP-запрос.
3. `render` сравнивает хэш диагностик и обновляет `EditorState::diagnostics_mut()`.

## Осознанные упрощения спайка

- Инициализация LSP синхронна на старте.
- Полная синхронизация документа (не инкрементальная).
- Один открытый файл, без файлового дерева/табов.
- Нет отладчика.

Каждое упрощение помечено в `docs/ROADMAP.md` как задача соответствующей фазы.
