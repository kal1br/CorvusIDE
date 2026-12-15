//! Interactive terminal panel backed by a real pseudo-terminal.
//!
//! `portable-pty` starts the shell and connects it to a ConPTY (Windows) or a
//! Unix pty. `vt100` keeps the emulated screen buffer: escape sequences are
//! parsed into styled cells, and the UI paints those cells with the same
//! monospace font as the editor. Output is read on a dedicated thread and
//! applied on the UI thread; keystrokes are translated back into the byte
//! sequences a terminal expects.
//!
//! The terminal restarts with the project: a local project gets a shell whose
//! working directory is the project root, and a WSL project gets a shell inside
//! the distribution via `wsl.exe --cd <unix path>`.

use std::{
    io::{ErrorKind, Read, Write},
    num::NonZeroU16,
    ops::Range,
    path::{Path, PathBuf},
};

use gpui_kit::component::{ActiveTheme, label::Label, v_flex};
use gpui_kit::*;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::workspace::WslPathMap;

/// Optional diagnostics for the terminal. Set `CORVUS_TERMINAL_LOG` to a file
/// path to record process start-up and pty traffic there. The Windows release
/// build has no console, so a log file is the only way to see these errors.
fn debug_log(message: impl AsRef<str>) {
    let Some(path) = std::env::var_os("CORVUS_TERMINAL_LOG") else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "[corvus-terminal] {}", message.as_ref());
    }
}

/// Height of the small toolbar above the screen.
pub const HEADER_HEIGHT: f32 = 32.0;

/// Padding around the screen, in logical pixels.
const SCREEN_PADDING: f32 = 6.0;
const SCROLLBACK_ROWS: usize = 10_000;
const DEFAULT_ROWS: u16 = 24;
const DEFAULT_COLS: u16 = 100;

fn grid_size(width: f32, height: f32, font_size: f32, line_height: f32) -> (u16, u16) {
    let available_width = (width - 2. * SCREEN_PADDING).max(160.);
    let available_height = (height - HEADER_HEIGHT - 2. * SCREEN_PADDING).max(40.);
    let char_width = (font_size * 0.62).max(5.);
    let cols = (available_width / char_width).floor().clamp(20., 400.) as u16;
    let rows = (available_height / line_height).floor().clamp(3., 250.) as u16;
    (rows, cols)
}

/// The shell process to start for a project.
#[derive(Clone, Debug)]
pub struct TerminalLaunch {
    program: String,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    /// Human-readable shell name, shown in the panel header.
    pub label: String,
}

impl TerminalLaunch {
    pub fn installer(name: &str, distro: Option<String>, mut args: Vec<String>) -> Self {
        if let Some(distro) = distro {
            let label = format!("{name} · WSL · {distro}");
            let mut command = vec![
                "-d".into(),
                distro,
                "--cd".into(),
                "~".into(),
                "--exec".into(),
            ];
            command.extend(args);
            return Self {
                program: "wsl.exe".into(),
                args: command,
                cwd: Some(PathBuf::from(r"C:\")),
                label,
            };
        }
        let home =
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
        Self {
            program: args.remove(0),
            args,
            cwd: home,
            label: name.to_string(),
        }
    }

    pub fn task(root: &Path, map: Option<&WslPathMap>, mut args: Vec<String>) -> Self {
        let mut launch = Self::for_project(root, map);
        launch.label = args[0].clone();
        if let Some(map) = map {
            let path = crate::workspace::wsl_path(&map.unix_path(root).unwrap_or_default());
            // Keep only the distro and working directory. Tasks supply their own command.
            if let Some(exec) = launch.args.iter().position(|arg| arg == "--exec") {
                launch.args.truncate(exec);
            }
            launch.args.extend([
                "--exec".into(),
                "/usr/bin/env".into(),
                format!("PATH={path}"),
            ]);
            launch.args.extend(args)
        } else {
            launch.program = args.remove(0);
            launch.args = args;
        }
        launch
    }
    /// Pick the shell for the project. WSL projects get a shell inside the
    /// distribution so relative paths match the language server.
    pub fn for_project(root: &Path, map: Option<&WslPathMap>) -> Self {
        #[cfg(windows)]
        {
            if let Some(map) = map {
                let unix_root = map.unix_path(root).unwrap_or_else(|| "/".to_string());
                return Self {
                    program: "wsl.exe".to_string(),
                    args: vec!["-d".into(), map.distro.clone(), "--cd".into(), unix_root],
                    // `CreateProcess` rejects a UNC working directory; `wsl.exe`
                    // changes into the distribution directory itself.
                    cwd: Some(PathBuf::from(r"C:\")),
                    label: format!("WSL: {}", map.distro),
                };
            }

            let program = std::env::var("CORVUS_TERMINAL_SHELL")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "powershell.exe".to_string());
            let args = if program.to_ascii_lowercase().contains("powershell")
                || program.to_ascii_lowercase().contains("pwsh")
            {
                vec!["-NoLogo".to_string()]
            } else {
                Vec::new()
            };
            let label = Path::new(&program)
                .file_stem()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| program.clone());
            return Self {
                program,
                args,
                cwd: Some(root.to_path_buf()),
                label,
            };
        }

        #[cfg(not(windows))]
        {
            let _ = map;
            let program = std::env::var("CORVUS_TERMINAL_SHELL")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    std::env::var("SHELL")
                        .ok()
                        .filter(|value| !value.trim().is_empty())
                })
                .unwrap_or_else(|| "/bin/bash".to_string());
            let label = Path::new(&program)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| program.clone());
            Self {
                program,
                args: Vec::new(),
                cwd: Some(root.to_path_buf()),
                label,
            }
        }
    }
}

struct ShellSession {
    writer: Box<dyn Write + Send>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    output: smol::channel::Receiver<Vec<u8>>,
}

fn spawn_shell(launch: &TerminalLaunch, rows: u16, cols: u16) -> Result<ShellSession, String> {
    debug_log(format!(
        "spawn program={:?} args_count={} cwd={:?} size={}x{}",
        launch.program,
        launch.args.len(),
        launch.cwd,
        cols,
        rows
    ));
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| {
            debug_log(format!("openpty failed: {err}"));
            err.to_string()
        })?;

    let mut command = CommandBuilder::new(&launch.program);
    command.args(&launch.args);
    if let Some(cwd) = &launch.cwd {
        command.cwd(cwd);
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");

    let child = pair.slave.spawn_command(command).map_err(|err| {
        debug_log(format!("spawn_command failed: {err}"));
        err.to_string()
    })?;
    // The slave handle must be closed, otherwise the reader never sees EOF.
    drop(pair.slave);

    let mut reader = pair.master.try_clone_reader().map_err(|err| {
        debug_log(format!("try_clone_reader failed: {err}"));
        err.to_string()
    })?;
    let writer = pair.master.take_writer().map_err(|err| {
        debug_log(format!("take_writer failed: {err}"));
        err.to_string()
    })?;

    // A blocking read loop is the simplest reliable option on both ConPTY and
    // Unix ptys; the UI awaits the channel from an executor task.
    let (sender, receiver) = smol::channel::unbounded();
    std::thread::Builder::new()
        .name("corvus-terminal".to_string())
        .spawn(move || {
            let mut buffer = [0u8; 8192];
            let mut total = 0usize;
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => {
                        debug_log(format!("reader EOF after {total} bytes"));
                        break;
                    }
                    Ok(read) => {
                        total += read;
                        if sender.send_blocking(buffer[..read].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                    Err(err) => {
                        debug_log(format!("reader error: {err}"));
                        break;
                    }
                }
            }
        })
        .map_err(|err| {
            debug_log(format!("reader thread spawn failed: {err}"));
            err.to_string()
        })?;
    Ok(ShellSession {
        writer,
        master: pair.master,
        child,
        output: receiver,
    })
}

/// Responses to terminal queries that applications send on start-up.
///
/// Windows PowerShell (PSReadLine) asks for the cursor position with `ESC[6n`
/// and waits for an answer before drawing the prompt. Without a reply the
/// terminal looks blank. Device-attributes queries are answered too, since
/// some programs probe the terminal before enabling colours.
#[derive(Default)]
struct TerminalCallbacks {
    responses: Vec<u8>,
}

impl vt100::Callbacks for TerminalCallbacks {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        _i2: Option<u8>,
        params: &[&[u16]],
        c: char,
    ) {
        match c {
            // DSR: report the cursor position (1-based).
            'n' if params.first().and_then(|param| param.first()).copied() == Some(6) => {
                let (row, col) = screen.cursor_position();
                self.responses
                    .extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            // Primary DA.
            'c' if i1.is_none() => {
                self.responses.extend_from_slice(b"\x1b[?1;2c");
            }
            // Secondary DA.
            'c' if i1 == Some(b'>') => {
                self.responses.extend_from_slice(b"\x1b[>0;276;0c");
            }
            _ => {}
        }
    }
}

/// Routes platform text input (keyboard characters, IME commits, system paste)
/// into the pty. Without a registered input handler GPUI keeps sending text to
/// the last focused input (the code editor), even when the terminal has focus.
struct TerminalInputHandler {
    terminal: WeakEntity<TerminalState>,
}

impl InputHandler for TerminalInputHandler {
    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<UTF16Selection> {
        None
    }

    fn marked_text_range(&mut self, _window: &mut Window, _cx: &mut App) -> Option<Range<usize>> {
        None
    }

    fn text_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<String> {
        None
    }

    fn replace_text_in_range(
        &mut self,
        _replacement_range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.terminal
            .update(cx, |terminal, cx| terminal.send_text(text, cx))
            .ok();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range_utf16: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut App,
    ) {
        self.terminal
            .update(cx, |terminal, cx| terminal.send_text(new_text, cx))
            .ok();
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut App) {}

    fn bounds_for_range(
        &mut self,
        _range_utf16: Range<usize>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        None
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<usize> {
        None
    }
}

/// The terminal view. Owns the pty, the emulated screen and the keyboard focus
/// handle; the toolbar around it lives in `IdeApp`.
pub struct TerminalState {
    pub(crate) panel_size: Size<Pixels>,
    scroll_remainder: f32,
    focus_handle: FocusHandle,
    parser: vt100::Parser<TerminalCallbacks>,
    writer: Option<Box<dyn Write + Send>>,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
    rows: u16,
    cols: u16,
    generation: u64,
    launch: TerminalLaunch,
    ended: Option<String>,
}

impl TerminalState {
    pub fn new(launch: TerminalLaunch, cx: &mut Context<Self>) -> Self {
        let mut terminal = Self {
            panel_size: Size::default(),
            scroll_remainder: 0.,
            focus_handle: cx.focus_handle(),
            parser: parser_for(DEFAULT_ROWS, DEFAULT_COLS),
            writer: None,
            master: None,
            child: None,
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            generation: 0,
            launch,
            ended: None,
        };
        terminal.start(cx);
        terminal
    }

    /// Start the shell, replacing any previous process. Output from an older
    /// session is ignored through the generation counter.
    fn start(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.ended = None;
        self.writer = None;
        self.master = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
        }

        match spawn_shell(&self.launch, self.rows, self.cols) {
            Ok(session) => {
                self.writer = Some(session.writer);
                self.master = Some(session.master);
                self.child = Some(session.child);
                let output = session.output;
                cx.spawn(async move |this, cx| {
                    while let Ok(chunk) = output.recv().await {
                        let updated = this.update(cx, |this, cx| {
                            if this.generation != generation {
                                return;
                            }
                            this.parser.process(&chunk);

                            // Answer queries the application is waiting on
                            // (notably PSReadLine's cursor-position request).
                            let responses =
                                std::mem::take(&mut this.parser.callbacks_mut().responses);
                            if !responses.is_empty()
                                && let Some(writer) = this.writer.as_mut()
                            {
                                let _ = writer.write_all(&responses);
                                let _ = writer.flush();
                            }

                            cx.notify();
                        });
                        if updated.is_err() {
                            return;
                        }
                    }
                    this.update(cx, |this, cx| {
                        if this.generation == generation {
                            this.ended = Some("Процесс завершён".to_string());
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Err(err) => {
                debug_log(format!("spawn_shell failed: {err}"));
                self.ended = Some(format!("Терминал: {err}"));
            }
        }
        cx.notify();
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_handle.focus(window, cx);
    }

    /// Shell description shown in the panel header (`bash`, `WSL: Ubuntu`, ...).
    pub fn running(&self) -> bool {
        self.ended.is_none()
    }
    pub fn shell_label(&self) -> &str {
        &self.launch.label
    }

    /// Clear the emulated screen without touching the running shell.
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.scroll_remainder = 0.;
        self.parser = parser_for(self.rows, self.cols);
        cx.notify();
    }

    /// Kill the shell and start a fresh one in the same project.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        self.scroll_remainder = 0.;
        self.parser = parser_for(self.rows, self.cols);
        self.start(cx);
    }

    fn send(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let Some(writer) = self.writer.as_mut() else {
            return;
        };
        self.parser.screen_mut().set_scrollback(0);
        self.scroll_remainder = 0.;
        if writer
            .write_all(bytes)
            .and_then(|()| writer.flush())
            .is_err()
        {
            self.ended = Some("Терминал: не удалось отправить ввод".to_string());
            self.writer = None;
        }
        cx.notify();
    }

    /// Send text produced by the platform text-input path (keyboard text, IME,
    /// paste from system menus).
    fn send_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !text.is_empty() {
            self.send(text.as_bytes(), cx);
        }
    }

    fn paste(&mut self, text: &str, cx: &mut Context<Self>) {
        let mut payload = String::new();
        if self.parser.screen().bracketed_paste() {
            payload.push_str("\x1b[200~");
            payload.push_str(&text.replace("\r\n", "\n"));
            payload.push_str("\x1b[201~");
        } else {
            payload.push_str(&text.replace("\r\n", "\r"));
        }
        self.send(payload.as_bytes(), cx);
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;

        // Ctrl+V, Ctrl+Shift+V and Shift+Insert paste; the shell itself never
        // sees the chord.
        let paste_chord = (keystroke.modifiers.control && keystroke.key.eq_ignore_ascii_case("v"))
            || (keystroke.modifiers.shift && keystroke.key.eq_ignore_ascii_case("insert"));
        if paste_chord {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.paste(&text, cx);
            }
            cx.stop_propagation();
            return;
        }

        let application_cursor = self.parser.screen().application_cursor();
        if let Some(bytes) = encode_keystroke(keystroke, application_cursor) {
            self.send(&bytes, cx);
            cx.stop_propagation();
        }
    }

    /// Resize the emulated screen and the pty to the space the UI gives us.
    fn fit(&mut self, font_size: Pixels, line_height: f32) -> (u16, u16) {
        let (rows, cols) = grid_size(
            self.panel_size.width.as_f32(),
            self.panel_size.height.as_f32(),
            font_size.as_f32(),
            line_height,
        );

        if rows != self.rows || cols != self.cols {
            self.rows = rows;
            self.cols = cols;
            resize_screen(&mut self.parser, rows, cols);
            if let Some(master) = &self.master {
                let _ = master.resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
        }
        (rows, cols)
    }

    fn screen_text(
        &self,
        rows: u16,
        cols: u16,
        cursor_visible: bool,
        theme_foreground: Hsla,
        theme_background: Hsla,
        mono: SharedString,
    ) -> (String, Vec<TextRun>) {
        screen_contents(
            self.parser.screen(),
            rows,
            cols,
            cursor_visible,
            theme_foreground,
            theme_background,
            mono,
        )
    }
}

/// Paint the visible part of the emulated screen into styled text. Runs are
/// merged per style so the text system lays out a handful of runs instead of
/// one per character.
fn screen_contents(
    screen: &vt100::Screen,
    rows: u16,
    cols: u16,
    cursor_visible: bool,
    theme_foreground: Hsla,
    theme_background: Hsla,
    mono: SharedString,
) -> (String, Vec<TextRun>) {
    let cursor_visible = cursor_visible && screen.scrollback() == 0;
    let (cursor_row, cursor_col) = screen.cursor_position();
    let palette = Palette {
        foreground: theme_foreground,
        background: theme_background,
    };
    let default_style = RunStyle {
        foreground: theme_foreground,
        background: None,
        bold: false,
        italic: false,
    };

    let mut builder = ScreenBuilder::new(mono, theme_foreground);
    for row in 0..rows {
        let mut row_style = default_style;
        for col in 0..cols {
            let mut style = default_style;
            let mut content: &str = " ";

            if let Some(cell) = screen.cell(row, col) {
                style = palette.cell_style(cell);
                if cell.is_wide_continuation() {
                    // The wide glyph in the previous cell already covers
                    // this column; a space here would shift the whole row.
                    content = "";
                } else if cell.has_contents() {
                    content = cell.contents();
                }
            }

            if cursor_visible && row == cursor_row && col == cursor_col {
                let original_foreground = style.foreground;
                style.foreground = style.background.unwrap_or(theme_background);
                style.background = Some(original_foreground);
            }

            row_style = style;
            builder.push(content, style);
        }
        if row + 1 < rows {
            builder.push("\n", row_style);
        }
    }

    builder.finish()
}

impl Drop for TerminalState {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
        }
    }
}

impl Render for TerminalState {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Register this view as the platform text-input target while focused.
        window.handle_input(
            &self.focus_handle,
            TerminalInputHandler {
                terminal: cx.weak_entity(),
            },
            cx,
        );

        let theme = cx.theme();
        let font_size = theme.mono_font_size;
        let line_height = (font_size.as_f32() * 1.35).max(12.0);
        let mono = theme.mono_font_family.clone();
        let foreground = theme.foreground;
        let background = theme.background;

        let (rows, cols) = self.fit(font_size, line_height);
        let cursor_visible =
            self.focus_handle.is_focused(window) && !self.parser.screen().hide_cursor();
        let (text, runs) = self.screen_text(
            rows,
            cols,
            cursor_visible,
            foreground,
            background,
            mono.clone(),
        );

        let screen = StyledText::new(text).with_runs(runs);

        let mut panel = v_flex()
            .id("terminal-screen")
            .size_full()
            .px(px(SCREEN_PADDING))
            .py(px(SCREEN_PADDING))
            .bg(background)
            .font_family(mono)
            .text_size(font_size)
            .line_height(px(line_height))
            .text_color(foreground)
            .track_focus(&self.focus_handle)
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let delta = event.delta.pixel_delta(px(line_height)).y.as_f32();
                if delta != 0. {
                    if scroll_history(
                        this.parser.screen_mut(),
                        &mut this.scroll_remainder,
                        delta / line_height,
                    ) {
                        cx.notify();
                    }
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                this.on_key_down(event, window, cx);
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus(window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .child(screen),
            );

        if let Some(ended) = &self.ended {
            panel = panel.child(
                div().flex_shrink_0().pt_1().child(
                    Label::new(ended.clone())
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                ),
            );
        }

        panel
    }
}

/// Encode a keystroke the way a terminal expects it.
///
/// `application_cursor` selects the SS3 form (`ESC O A`) for arrow and Home/End
/// keys, which full-screen programs such as `vim` request through the terminal.
fn encode_keystroke(keystroke: &Keystroke, application_cursor: bool) -> Option<Vec<u8>> {
    let key = keystroke.key.as_str();
    let modifiers = keystroke.modifiers;

    if key == "tab" && modifiers.shift {
        return Some(b"\x1b[Z".to_vec());
    }

    let sequence: Option<&'static str> = match key {
        "enter" => Some("\r"),
        "tab" => Some("\t"),
        "backspace" => Some("\x7f"),
        "escape" => Some("\x1b"),
        "delete" => Some("\x1b[3~"),
        "insert" => Some("\x1b[2~"),
        "pageup" => Some("\x1b[5~"),
        "pagedown" => Some("\x1b[6~"),
        "up" => Some(if application_cursor {
            "\x1bOA"
        } else {
            "\x1b[A"
        }),
        "down" => Some(if application_cursor {
            "\x1bOB"
        } else {
            "\x1b[B"
        }),
        "right" => Some(if application_cursor {
            "\x1bOC"
        } else {
            "\x1b[C"
        }),
        "left" => Some(if application_cursor {
            "\x1bOD"
        } else {
            "\x1b[D"
        }),
        "home" => Some(if application_cursor {
            "\x1bOH"
        } else {
            "\x1b[H"
        }),
        "end" => Some(if application_cursor {
            "\x1bOF"
        } else {
            "\x1b[F"
        }),
        "f1" => Some("\x1bOP"),
        "f2" => Some("\x1bOQ"),
        "f3" => Some("\x1bOR"),
        "f4" => Some("\x1bOS"),
        "f5" => Some("\x1b[15~"),
        "f6" => Some("\x1b[17~"),
        "f7" => Some("\x1b[18~"),
        "f8" => Some("\x1b[19~"),
        "f9" => Some("\x1b[20~"),
        "f10" => Some("\x1b[21~"),
        "f11" => Some("\x1b[23~"),
        "f12" => Some("\x1b[24~"),
        _ => None,
    };

    if let Some(sequence) = sequence {
        let mut bytes = Vec::new();
        if modifiers.alt {
            bytes.push(0x1b);
        }
        bytes.extend_from_slice(sequence.as_bytes());
        return Some(bytes);
    }

    if modifiers.control {
        if let Some(byte) = control_byte(key) {
            let mut bytes = vec![byte];
            if modifiers.alt {
                bytes.insert(0, 0x1b);
            }
            return Some(bytes);
        }
    }

    // Printable text without Ctrl is delivered through the platform input
    // handler (see `TerminalInputHandler`), not as a raw key event. Sending it
    // here as well would duplicate every character. Alt-modified characters
    // are the exception: they are terminal escape sequences (Alt+B etc.).
    if !modifiers.alt {
        return None;
    }
    let text = match keystroke.key_char.clone() {
        Some(text) => text,
        None if key.chars().count() == 1 => {
            if modifiers.shift {
                key.to_uppercase()
            } else {
                key.to_string()
            }
        }
        None => return None,
    };

    let mut bytes = vec![0x1b];
    bytes.extend_from_slice(text.as_bytes());
    Some(bytes)
}

fn control_byte(key: &str) -> Option<u8> {
    if key == "space" {
        return Some(0);
    }

    let mut chars = key.chars();
    let ch = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    if ch.is_ascii_alphabetic() {
        return Some(ch.to_ascii_lowercase() as u8 & 0x1f);
    }
    match ch {
        '@' | ' ' => Some(0),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' | '-' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

// Trackpads can send many small deltas before moving a whole row.
fn scroll_history(screen: &mut vt100::Screen, remainder: &mut f32, delta: f32) -> bool {
    let current = screen.scrollback();
    let offset = (*remainder + delta).clamp(
        -(current as f32),
        (screen.scrollback_len() - current) as f32,
    );
    *remainder = offset.fract();
    let next = current.saturating_add_signed(offset as isize);
    if next == current {
        return false;
    }
    screen.set_scrollback(next);
    true
}

fn resize_screen(parser: &mut vt100::Parser<TerminalCallbacks>, rows: u16, cols: u16) {
    let offset = parser.screen().scrollback();
    let old_rows = parser.screen().size().0.get();
    parser.set_size(pty_axis(rows), pty_axis(cols));
    if offset > 0 {
        parser
            .screen_mut()
            .set_scrollback(offset.saturating_add_signed(old_rows as isize - rows as isize));
    }
}

fn parser_for(rows: u16, cols: u16) -> vt100::Parser<TerminalCallbacks> {
    vt100::Parser::new_with_callbacks(
        pty_axis(rows),
        pty_axis(cols),
        SCROLLBACK_ROWS,
        TerminalCallbacks::default(),
    )
}

fn pty_axis(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).unwrap_or(NonZeroU16::MIN)
}

#[derive(Clone, Copy, PartialEq)]
struct RunStyle {
    foreground: Hsla,
    background: Option<Hsla>,
    bold: bool,
    italic: bool,
}

/// Build the styled text for one terminal frame, merging neighbouring cells
/// that share a style into a single run.
struct ScreenBuilder {
    text: String,
    runs: Vec<TextRun>,
    style: Option<RunStyle>,
    mono: SharedString,
    fallback: Hsla,
}

impl ScreenBuilder {
    fn new(mono: SharedString, fallback: Hsla) -> Self {
        Self {
            text: String::new(),
            runs: Vec::new(),
            style: None,
            mono,
            fallback,
        }
    }

    fn push(&mut self, piece: &str, style: RunStyle) {
        if piece.is_empty() {
            return;
        }

        self.text.push_str(piece);
        if self.style == Some(style)
            && let Some(run) = self.runs.last_mut()
        {
            run.len += piece.len();
            return;
        }

        let mut font = font(self.mono.clone());
        if style.bold {
            font.weight = FontWeight::BOLD;
        }
        if style.italic {
            font.style = FontStyle::Italic;
        }

        self.runs.push(TextRun {
            len: piece.len(),
            font,
            color: style.foreground,
            background_color: style.background,
            underline: None,
            strikethrough: None,
        });
        self.style = Some(style);
    }

    fn finish(mut self) -> (String, Vec<TextRun>) {
        if self.runs.is_empty() {
            let font = font(self.mono.clone());
            self.runs.push(TextRun {
                len: 0,
                font,
                color: self.fallback,
                background_color: None,
                underline: None,
                strikethrough: None,
            });
        }
        (self.text, self.runs)
    }
}

/// Terminal colour handling: default colours come from the theme, indexed
/// colours use the standard xterm palette, and RGB colours pass through.
struct Palette {
    foreground: Hsla,
    background: Hsla,
}

impl Palette {
    fn cell_style(&self, cell: &vt100::Cell) -> RunStyle {
        let mut foreground = self.color(cell.fgcolor()).unwrap_or(self.foreground);
        let mut background = self.color(cell.bgcolor());

        if cell.inverse() {
            let inverted_foreground = background.unwrap_or(self.background);
            background = Some(foreground);
            foreground = inverted_foreground;
        }

        RunStyle {
            foreground,
            background,
            bold: cell.bold(),
            italic: cell.italic(),
        }
    }

    fn color(&self, color: vt100::Color) -> Option<Hsla> {
        match color {
            vt100::Color::Default => None,
            vt100::Color::Idx(index) => Some(ansi_color(index)),
            vt100::Color::Rgb(red, green, blue) => Some(Hsla::from(rgb((u32::from(red) << 16)
                | (u32::from(green) << 8)
                | u32::from(blue)))),
        }
    }
}

fn ansi_color(index: u8) -> Hsla {
    const BASE: [u32; 16] = [
        0x000000, 0xcd0000, 0x00cd00, 0xcdcd00, 0x0000ee, 0xcd00cd, 0x00cdcd, 0xe5e5e5, 0x7f7f7f,
        0xff0000, 0x00ff00, 0xffff00, 0x5c5cff, 0xff00ff, 0x00ffff, 0xffffff,
    ];

    let value = match index {
        0..=15 => BASE[index as usize],
        16..=231 => {
            let index = index - 16;
            let steps = [0u32, 95, 135, 175, 215, 255];
            let red = steps[(index / 36) as usize % 6];
            let green = steps[(index / 6) as usize % 6];
            let blue = steps[index as usize % 6];
            (red << 16) | (green << 8) | blue
        }
        _ => {
            let level = 8 + (u32::from(index) - 232) * 10;
            (level << 16) | (level << 8) | level
        }
    };

    Hsla::from(rgb(value))
}

#[cfg(test)]
mod tests {
    use super::{TerminalCallbacks, control_byte, encode_keystroke, pty_axis, screen_contents};
    use gpui_kit::{Hsla, Keystroke, rgb};
    use std::num::NonZeroU16;

    #[test]
    fn changing_terminal_height_resizes_rows_without_changing_columns() {
        let (rows, cols) = super::grid_size(1000., 320., 14., 18.);
        assert_eq!(rows, 15);
        assert_eq!(super::grid_size(1000., 500., 14., 18.), (rows + 10, cols));
        assert_eq!(super::grid_size(1000., 100., 14., 18.), (3, cols));
    }

    #[test]
    fn scrolls_through_output_in_fractional_steps_and_stops_at_both_ends() {
        let mut parser = super::parser_for(2, 10);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour");
        let screen = parser.screen_mut();
        let mut remainder = 0.;
        assert!(!super::scroll_history(screen, &mut remainder, 0.5));
        assert!(super::scroll_history(screen, &mut remainder, 0.5));
        assert_eq!(screen.contents(), "two\nthree");
        assert!(super::scroll_history(screen, &mut remainder, 100.));
        assert_eq!(screen.contents(), "one\ntwo");
        assert!(super::scroll_history(screen, &mut remainder, -100.));
        assert_eq!(screen.contents(), "three\nfour");
    }

    #[test]
    fn resize_keeps_history_visible() {
        let mut parser = super::parser_for(2, 10);
        parser.process(b"one\r\ntwo\r\nthree\r\nfour");
        parser.screen_mut().set_scrollback(2);
        super::resize_screen(&mut parser, 2, 20);
        assert_eq!(parser.screen().contents(), "one\ntwo");
        super::resize_screen(&mut parser, 3, 20);
        assert_eq!(parser.screen().contents(), "one\ntwo\nthree");
    }

    fn keystroke(source: &'static str) -> Keystroke {
        Keystroke::parse(source).expect("valid keystroke")
    }

    fn axis(value: u16) -> NonZeroU16 {
        NonZeroU16::new(value).expect("non-zero terminal axis")
    }

    fn parser(rows: u16, cols: u16) -> vt100::Parser {
        vt100::Parser::new(axis(rows), axis(cols), 0)
    }

    #[test]
    fn encodes_special_keys_and_leaves_printable_text_to_the_input_handler() {
        assert_eq!(encode_keystroke(&keystroke("a"), false), None);
        assert_eq!(encode_keystroke(&keystroke("space"), false), None);
        assert_eq!(
            encode_keystroke(&keystroke("up"), false),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_keystroke(&keystroke("up"), true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_keystroke(&keystroke("shift-tab"), false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_keystroke(&keystroke("enter"), false),
            Some(b"\r".to_vec())
        );
    }

    #[test]
    fn encodes_control_and_alt_chords() {
        assert_eq!(
            encode_keystroke(&keystroke("ctrl-c"), false),
            Some(vec![0x03])
        );
        assert_eq!(
            encode_keystroke(&keystroke("ctrl-space"), false),
            Some(vec![0])
        );
        assert_eq!(
            encode_keystroke(&keystroke("alt-b"), false),
            Some(b"\x1bb".to_vec())
        );
        assert_eq!(control_byte("["), Some(0x1b));
        assert_eq!(control_byte("?"), Some(0x7f));
    }

    #[test]
    fn terminal_axis_is_never_zero() {
        assert_eq!(pty_axis(0), NonZeroU16::MIN);
        assert_eq!(pty_axis(24), NonZeroU16::new(24).unwrap());
    }

    #[test]
    fn answers_cursor_position_and_device_attribute_queries() {
        let mut parser =
            vt100::Parser::new_with_callbacks(axis(4), axis(10), 0, TerminalCallbacks::default());

        parser.process(b"ab\x1b[6n");
        assert_eq!(parser.callbacks().responses, b"\x1b[1;3R");

        parser.process(b"\x1b[c");
        assert_eq!(parser.callbacks().responses, b"\x1b[1;3R\x1b[?1;2c");
    }

    #[test]
    fn screen_text_matches_screen_and_keeps_runs_consistent() {
        let mut parser = parser(4, 10);
        parser.process(b"hello\x1b[31m!\x1b[0m");

        let foreground = Hsla::from(rgb(0xffffff));
        let background = Hsla::from(rgb(0x000000));
        let (text, runs) = screen_contents(
            parser.screen(),
            4,
            10,
            false,
            foreground,
            background,
            "mono".into(),
        );

        assert!(text.starts_with("hello!"));
        assert!(!runs.is_empty());
        let covered: usize = runs.iter().map(|run| run.len).sum();
        assert_eq!(covered, text.len(), "runs must cover every byte");
        assert_eq!(text.matches('\n').count(), 3);
    }

    #[test]
    fn screen_text_handles_wide_characters_and_cursor() {
        let mut parser = parser(3, 8);
        parser.process("界x".as_bytes());

        let foreground = Hsla::from(rgb(0xffffff));
        let background = Hsla::from(rgb(0x000000));
        let (text, runs) = screen_contents(
            parser.screen(),
            3,
            8,
            true,
            foreground,
            background,
            "mono".into(),
        );

        assert!(text.starts_with("界x"));
        let covered: usize = runs.iter().map(|run| run.len).sum();
        assert_eq!(covered, text.len(), "runs must cover every byte");
    }
}
