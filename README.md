# ide

Быстрый, лёгкий, AI-native редактор кода для **PHP** и **Go** на Rust + [GPUI Kit](https://gpui-kit.com).

> Статус: **технический спайк (Фаза 0)**. Ядро (`ide-core`) собирается и покрыто тестами.
> GPUI-шелл собирается, запускается под WSLg и работает с реальными `gopls` и `phpactor`.
> Цель спайка — доказать жизнеспособность связки «GPUI-редактор + реальный language server + AI-провайдер».

![Скриншот редактора](docs/screenshot.png)

## Что внутри

```
projects/ide
├── crates/
│   ├── core/          # ide-core: LSP-клиент, AI-абстракция, детект языков (без GUI)
│   └── app/           # ide: GPUI-приложение (редактор, провайдеры, статус-бар)
├── examples/
│   ├── sample-go/     # тестовый Go-проект (go.mod)
│   └── sample-php/    # тестовый PHP-проект (composer.json)
├── docs/
│   ├── ARCHITECTURE.md
│   ├── SPIKE.md       # критерии go/no-go
│   └── ROADMAP.md
└── scripts/
    ├── setup.sh
    └── run.sh
```

## Требования

- Rust (stable, edition 2024) — ставится через `rustup`.
- Системные библиотеки для GPUI (см. `scripts/setup.sh`).
- Для языка:
  - Go: `gopls` (`go install golang.org/x/tools/gopls@latest`)
  - PHP: `phpactor` (`composer global require phpactor/phpactor`) — MIT-лицензия.

## Быстрый старт

```bash
bash scripts/setup.sh          # один раз: системные пакеты + rustup + подсказки по LSP
cargo test -p ide-core         # тесты ядра (без GUI)
bash scripts/run.sh            # запуск на examples/sample-go
```

`run.sh` принимает произвольный проект:

```bash
bash scripts/run.sh /path/to/project /path/to/project/main.go
```

## AI-провайдеры

Абстракция `ide_core::ai::LanguageModel` поддерживает два бэкенда через env-переменные:

```bash
# OpenAI-совместимый API (OpenAI, DeepSeek, LM Studio, Ollama /v1)
export IDE_AI_KIND=openai
export IDE_AI_BASE_URL=https://api.openai.com/v1
export IDE_AI_MODEL=gpt-4o-mini
export IDE_AI_API_KEY=sk-...

# Или локальный Ollama (нативный /api/chat)
export IDE_AI_KIND=ollama
export IDE_AI_BASE_URL=http://localhost:11434
export IDE_AI_MODEL=qwen2.5-coder:7b
```

Если ни одна `IDE_AI_*` не задана, AI выключен, а inline-completion возвращает пустой
результат (сеть не дёргается).

## Что уже работает

- `ide-core`: LSP-фрейминг (Content-Length), клиент на stdio с автоответом на
  server→client запросы, диагностика, completion/hover/definition; AI-провайдеры
  (OpenAI-compatible + Ollama) с тестами.
- `ide`: окно GPUI с редактором и подсветкой Go/PHP, провайдеры редактора,
  статус-бар, инкрементальная синхронизация документа, отрисовка диагностики.

### Проверено на реальных серверах

```bash
# 19 тестов: 18 unit + полный LSP-цикл против мок-сервера
cargo test -p ide-core

# реальный gopls: initialize → hover → definition → completion
cargo run -p ide-core --example lsp_smoke -- \
  examples/sample-go examples/sample-go/main.go
```

Результат на `examples/sample-go`: `initialize ok`, hover вернул документацию
`Greet`, definition перешёл в `greeter.go`, completion вернул `CompletionList`.

На `examples/sample-php`: `phpactor` инициализируется, hover отвечает,
completion вернул 88 элементов. `phpactor` 0.18 под PHP 8.5 печатает много
deprecation-варнингов в stderr (не влияет на работу; кандидат на замену —
`intelephense`, но он с коммерческой лицензией).

Запуск GUI (WSLg, есть `DISPLAY`/`WAYLAND_DISPLAY`):

```bash
bash scripts/run.sh examples/sample-go examples/sample-go/main.go
```

## Ограничения спайка

- LSP-сервер поднимается синхронно на старте (в проде — в фоне).
- Нет отладки (Delve/Xdebug) — это Фаза 4.
- Полноценные рефакторинги не входят в цель; доступен `rename`/code actions из LSP.

См. `docs/SPIKE.md` (критерии приёмки) и `docs/ROADMAP.md` (план).
