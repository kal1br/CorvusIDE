# CorvusIDE

CorvusIDE — быстрый, лёгкий, AI-native редактор кода для **PHP** и **Go** на Rust + [GPUI Kit](https://gpui-kit.com).

> Статус: **технический спайк (Фаза 0)**. Ядро (`corvus-core`) собирается и покрыто тестами.
> GPUI-шелл собирается, запускается под WSLg и работает с реальными `gopls` и `phpactor`.
> Добавлены выбор проекта (Windows / WSL), дерево файлов и LSP для WSL-проектов
> (сервер запускается внутри дистрибутива через `wsl.exe`).
> Цель спайка — доказать жизнеспособность связки «GPUI-редактор + реальный language server + AI-провайдер».

![Скриншот редактора](docs/screenshot.png)

## Что внутри

```
CorvusIDE
├── crates/
│   ├── core/          # corvus-core: LSP-клиент, AI-абстракция, детект языков (без GUI)
│   └── app/           # corvus-ide: GPUI-приложение (редактор, провайдеры, статус-бар)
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
- Windows: toolchain `x86_64-pc-windows-msvc` и Visual Studio Build Tools
  («Desktop development with C++», включая Windows SDK — нужен `rc.exe`).
- Для WSL-проектов на Windows: WSL 2 и хотя бы один дистрибутив.
- Для языка:
  - Go: `gopls` (`go install golang.org/x/tools/gopls@latest`)
  - PHP: `phpactor` (`composer global require phpactor/phpactor`) — MIT-лицензия.

## Быстрый старт

```bash
bash scripts/setup.sh          # один раз: системные пакеты + rustup + подсказки по LSP
cargo test -p corvus-core         # тесты ядра (без GUI)
bash scripts/run.sh            # запуск на examples/sample-go
```

`run.sh` принимает произвольный проект:

```bash
bash scripts/run.sh /path/to/project /path/to/project/main.go
```

### Windows и проекты в WSL

Сборка под Windows возможна на той же GPUI-базе (DirectX). Собирайте в
Windows-нативной директории, а не через `\\wsl$\...`, иначе `target/` будет
жить на медленной 9P-файловой системе:

```powershell
# в PowerShell / cmd
cd C:\src\CorvusIDE
cargo run -p corvus-ide
```

Без аргументов открывается экран приветствия (окно сразу развёрнуто):

- **Файл → Открыть проект…** (или `Ctrl+O`) — нативный диалог. Можно выбрать
  обычную папку `C:\...` или проект внутри WSL
  (`\\wsl.localhost\Ubuntu\home\<user>\project`).
- **Открыть папку…** — та же команда на панели инструментов.
- **WSL…** — перечисляет установленные дистрибутивы (`wsl.exe -l -q`) и
  открывает домашний каталог выбранного (через `\\wsl.localhost\...`).

Release-сборка — GUI-приложение с иконкой, отдельного консольного окна нет.
Дочерние консольные процессы (`wsl.exe`, `gopls`, `phpactor`) запускаются
скрыто (`CREATE_NO_WINDOW`), так что терминал при открытии WSL-проекта не
появляется. В debug-сборке консоль остаётся для логов:

```powershell
cargo build -p corvus-ide --release
# target\release\corvus-ide.exe
```

Готовый `.exe` не подписан: при первом запуске Windows SmartScreen может
показать предупреждение — «Подробнее» → «Выполнить всё равно».

Дерево файлов ленивое: содержимое папки читается только после её раскрытия.
Клик по папке раскрывает/сворачивает её (корень проекта при этом не меняется),
клик по файлу открывает вкладку. Полоса вкладок идёт во всю ширину окна под
панелью инструментов (как в браузере/редакторе): каждый открытый файл остаётся
в своей вкладке, вкладки переключаются кликом или `Ctrl+Tab`, закрываются
крестиком или `Ctrl+W`; несохранённые изменения помечаются точкой и
сохраняются по `Ctrl+S` (или кнопкой «Сохранить»). Переход к определению из LSP
открывает вкладку целевого файла.

Встроенный терминал открывается по ``Ctrl+` `` (в русской раскладке — `Ctrl+Ё`)
или через меню **Вид → Терминал**. Оболочка стартует в корне проекта: локально
это `powershell.exe` на Windows или `$SHELL` на Linux, а для WSL-проекта —
шелл внутри дистрибутива (`wsl.exe -d <distro> --cd <путь>`). Поддерживаются
ANSI-цвета, стрелки/Home/End/PageUp, `Ctrl+C`, вставка из буфера (`Ctrl+V`,
`Ctrl+Shift+V`, `Shift+Insert`), очистка экрана и перезапуск оболочки. При смене
проекта терминал перезапускается в новом каталоге.

Подсветка синтаксиса работает для Go, PHP, HTML, JavaScript/JSX и Markdown.
Файлы `.env` и `.env.*` видны в дереве проекта и подсвечиваются как
shell-подобные присваивания (`KEY=value` и комментарии).

> Ограничение текущего шага: дерево и файловые операции для WSL-проектов пока
> идут через UNC (медленнее, чем ext4). Это снимет workspace-агент; LSP уже
> работает: `gopls`/`phpactor` запускаются внутри дистрибутива, а пути и
> `file://` URI транслируются между Windows и Linux.

## AI-провайдеры

Абстракция `corvus_core::ai::LanguageModel` поддерживает два бэкенда через env-переменные:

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

- `corvus-core`: LSP-фрейминг (Content-Length), клиент на stdio с автоответом на
  server→client запросы, диагностика, completion/hover/definition; AI-провайдеры
  (OpenAI-compatible + Ollama) с тестами.
- `CorvusIDE`/`corvus-ide`: окно GPUI с редактором и подсветкой Go/PHP,
  провайдеры редактора, статус-бар, синхронизация документа, отрисовка
  диагностики.
- Буферы на файл и вкладки: несохранённые правки не теряются при переключении,
  `Ctrl+S` пишет файл на диск и отправляет `didSave`, `Ctrl+Tab` переключает
  вкладки, `Ctrl+W` закрывает.
- Один языковой сервер на язык в проекте: `didOpen`/`didClose` по вкладкам,
  переключение файлов не перезапускает `gopls`/`phpactor`.
- Встроенный терминал на реальном PTY/ConPTY: ANSI-цвета, ввод с клавиатуры,
  вставка, очистка и перезапуск; WSL-проекты получают оболочку внутри дистрибутива.
- Подсветка Go, PHP, HTML, JavaScript/JSX и Markdown; `.env`/`.env.*` видны в
  дереве и подсвечиваются как переменные окружения.
- LSP стартует в фоне, перезапускается после падения (до двух раз) и получает
  инкрементальный `didChange` с диапазоном (для серверов с incremental sync).
- Переход к определению (`Ctrl+Click` / `F12`) открывает вкладку целевого файла
  и ставит курсор на символ.
- Выбор проекта: нативный диалог, быстрый список WSL-дистрибутивов, ленивое
  дерево файлов, открытие файла кликом (Windows и WSL-проекты).
- LSP в WSL: `gopls`/`phpactor` запускаются внутри дистрибутива, работают
  диагностика, completion, hover и переходы; пути и URI переводятся.
- Тёмная тема по умолчанию, иконки папок и типов файлов, шевроны раскрытия,
  выделение выбранного файла.
- Иконка приложения в exe/заголовке/панели задач, старт в развёрнутом окне,
  меню **Файл → Открыть проект…** и кнопки **Открыть папку…** / **WSL…**.
- Папки в дереве раскрываются по клику, без перехода внутрь.

### Проверено на реальных серверах

```bash
# ядро: unit-тесты + полный LSP-цикл против мок-сервера
cargo test -p corvus-core
# все тесты, включая сохранение/атомарную запись в GUI-крейте
cargo test

# реальный gopls: initialize → hover → definition → completion
cargo run -p corvus-core --example lsp_smoke -- \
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

- Нет отладки (Delve/Xdebug) — это Фаза 4.
- Нет UI для `rename`/code actions, форматирования и поиска/замены.
- Перезапуск LSP простой: до двух попыток, без backoff.

См. `docs/SPIKE.md` (критерии приёмки) и `docs/ROADMAP.md` (план).
