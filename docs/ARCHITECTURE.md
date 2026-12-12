# Архитектура

## Принцип: GUI отделён от логики

```
┌─────────────────────────────────────────────┐
│              corvus-ide (GPUI)              │
│  EditorState ← провайдеры ← LspProviders    │
│        │                        │           │
│        └──────── статус/диагностика ◄───────┘
└───────────────────────┬─────────────────────┘
                        │ Arc
┌───────────────────────▼─────────────────────┐
│              corvus-core (без GUI)          │
│  lsp::LspClient     ai::LanguageModel       │
│  project::Language  project::server_for     │
└───────────────────────┬─────────────────────┘
                        │ stdio / HTTP
                 gopls · phpactor · LLM API
```

`corvus-core` не зависит от GPUI. Это даёт:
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

Провайдеры не знают о GPUI; `LspProviders` (в `corvus-ide`) — единственное место
склейки, и оно гоняет блокирующие вызовы через `smol::unblock`.

## Поток данных в редакторе

1. `InputEvent` → `IdeApp::on_edit` → `textDocument/didChange` (полный текст).
2. Провайдер completion/hover/definition → `background_spawn` → LSP-запрос.
3. `render` сравнивает хэш диагностик и обновляет `EditorState::diagnostics_mut()`.

## WSL: текущее состояние и цель

Windows-сборка работает с WSL-проектом напрямую через UNC
(`\\wsl.localhost\<distro>\...`): дерево и открытие файлов идут через
`std::fs`.

LSP для WSL уже подключён без отдельного агента: приложение запускает

```
wsl.exe -d <distro> --cd <linux-root> -- /usr/bin/env PATH=... <gopls|phpactor>
```

и общается с сервером по stdio. `WslPathMap` переводит пути
(`\\wsl.localhost\Ubuntu\home\...` ↔ `/home/...`) и `file://` URI в обе
стороны; диагностика и ответы сервера приходят с Linux-URI, а переходы
отдаются UI как UNC-URI. Сервер ищется по кандидатным путям
(`~/go/bin`, `~/.config/composer/vendor/bin`, `/usr/local/bin`, ...) через
UNC-проверку `is_file`.

Целевая схема — вынести и файловые операции в агент внутри дистрибутива,
чтобы не ходить в 9P по горячим путям:

```
Windows: GPUI + буферы          WSL: corvus-agent
        │  JSON-RPC (stdio)           │  FS, watcher, git, rg
        └────────────────────────────►│  gopls, phpactor, shell
```

UI остаётся нативным, ввод и отрисовка не пересекают границу. Через RPC идут
только изменения документа (debounce), диагностика и ответы LSP. Для этого в
`corvus-core` появятся `Transport` (local/remote) и расширенный `PathMap`.

## Осознанные упрощения спайка

- Инициализация LSP синхронна на старте.
- Полная синхронизация документа (не инкрементальная).
- Один открытый файл, без файлового дерева/табов.
- Нет отладчика.

Каждое упрощение помечено в `docs/ROADMAP.md` как задача соответствующей фазы.
