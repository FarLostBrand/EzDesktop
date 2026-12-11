use ez_theme::{EzTheme, ThemeMode};
use gpui::{
    div, prelude::*, px, rgb, Context, CursorStyle, FocusHandle, Focusable, Hsla, KeyDownEvent,
    MouseButton, MouseDownEvent, Pixels, Render, ScrollHandle, Window,
};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vte::{Params, Parser, Perform};

const MAX_SCROLLBACK: usize = 500;
const TERM_COLS: usize = 120;

/// Terminal color specification parsed from ANSI SGR escape sequences.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TermColor {
    Default,
    Ansi(u8),
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Single character cell with foreground/background color and bold state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TermCell {
    ch: char,
    fg: TermColor,
    bg: TermColor,
    bold: bool,
    inverse: bool,
}

impl Default for TermCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: TermColor::Default,
            bg: TermColor::Default,
            bold: false,
            inverse: false,
        }
    }
}

/// Styled contiguous text segment ready for rendering.
#[derive(Debug, Clone)]
struct StyledSpan {
    text: String,
    fg: TermColor,
    bg: TermColor,
    bold: bool,
    inverse: bool,
}

/// Resolves a `TermColor` to an `Hsla` value harmonized with Atom One Dark / Light.
fn resolve_term_color(color: TermColor, is_fg: bool, theme: &EzTheme) -> Option<Hsla> {
    let is_dark = matches!(theme.mode, ThemeMode::Dark);
    match color {
        TermColor::Default => None,
        TermColor::Ansi(code) => {
            let hex = match (code, is_dark) {
                // Standard 8 colors (0..=7).
                (0, true) => 0x282c34,
                (0, false) => 0x383a42,
                (1, true) => 0xe06c75,
                (1, false) => 0xe45649,
                (2, true) => 0x98c379,
                (2, false) => 0x50a14f,
                (3, true) => 0xe5c07b,
                (3, false) => 0xc18401,
                (4, true) => 0x61afef,
                (4, false) => 0x4078f2,
                (5, true) => 0xc678dd,
                (5, false) => 0xa626a4,
                (6, true) => 0x56b6c2,
                (6, false) => 0x0184bc,
                (7, true) => 0xabb2bf,
                (7, false) => 0xa0a1a7,
                // Bright 8 colors (8..=15).
                (8, true) => 0x5c6370,
                (8, false) => 0x696c77,
                (9, true) => 0xbe5046,
                (9, false) => 0xca1243,
                (10, true) => 0x98c379,
                (10, false) => 0x50a14f,
                (11, true) => 0xd19a66,
                (11, false) => 0x986801,
                (12, true) => 0x61afef,
                (12, false) => 0x4078f2,
                (13, true) => 0xc678dd,
                (13, false) => 0xa626a4,
                (14, true) => 0x56b6c2,
                (14, false) => 0x0184bc,
                (15, true) => 0xffffff,
                (15, false) => 0x1e1e1e,
                _ => {
                    if is_fg {
                        return Some(theme.text_primary);
                    } else {
                        return None;
                    }
                }
            };
            Some(rgb(hex).into())
        }
        TermColor::Indexed(idx) => {
            if idx < 16 {
                resolve_term_color(TermColor::Ansi(idx), is_fg, theme)
            } else if idx < 232 {
                // 6x6x6 xterm color cube.
                let n = idx - 16;
                let r = n / 36;
                let g = (n % 36) / 6;
                let b = n % 6;
                let to_u8 = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                let hex = ((to_u8(r) as u32) << 16)
                    | ((to_u8(g) as u32) << 8)
                    | (to_u8(b) as u32);
                Some(rgb(hex).into())
            } else {
                // 24-step grayscale ramp (232..=255).
                let level = 8 + (idx - 232) * 10;
                let hex = ((level as u32) << 16) | ((level as u32) << 8) | (level as u32);
                Some(rgb(hex).into())
            }
        }
        TermColor::Rgb(r, g, b) => {
            let hex = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
            Some(rgb(hex).into())
        }
    }
}

/// ANSI screen buffer updated by the VTE state machine on the PTY reader thread.
struct TerminalBuffer {
    scrollback: VecDeque<Vec<TermCell>>,
    lines: Vec<Vec<TermCell>>,
    cursor_row: usize,
    cursor_col: usize,
    max_rows: usize,
    max_cols: usize,
    cur_fg: TermColor,
    cur_bg: TermColor,
    cur_bold: bool,
    cur_inverse: bool,
    reported_cwd: Option<PathBuf>,
}

impl TerminalBuffer {
    fn new(rows: usize, cols: usize) -> Self {
        Self {
            scrollback: VecDeque::with_capacity(MAX_SCROLLBACK),
            lines: vec![vec![TermCell::default(); cols]; rows],
            cursor_row: 0,
            cursor_col: 0,
            max_rows: rows,
            max_cols: cols,
            cur_fg: TermColor::Default,
            cur_bg: TermColor::Default,
            cur_bold: false,
            cur_inverse: false,
            reported_cwd: None,
        }
    }

    fn blank_cell(&self) -> TermCell {
        TermCell {
            ch: ' ',
            fg: TermColor::Default,
            bg: self.cur_bg,
            bold: false,
            inverse: false,
        }
    }

    fn push_char(&mut self, ch: char) {
        if self.cursor_col >= self.max_cols {
            self.newline();
        }
        let cell = TermCell {
            ch,
            fg: self.cur_fg,
            bg: self.cur_bg,
            bold: self.cur_bold,
            inverse: self.cur_inverse,
        };
        if let Some(row) = self.lines.get_mut(self.cursor_row) {
            if self.cursor_col < row.len() {
                row[self.cursor_col] = cell;
            }
        }
        self.cursor_col += 1;
    }

    fn newline(&mut self) {
        self.cursor_col = 0;
        if self.cursor_row + 1 < self.max_rows {
            self.cursor_row += 1;
        } else {
            let mut evicted = self.lines.remove(0);
            Self::trim_trailing_cells(&mut evicted);
            if self.scrollback.len() >= MAX_SCROLLBACK {
                self.scrollback.pop_front();
            }
            self.scrollback.push_back(evicted);
            self.lines.push(vec![TermCell::default(); self.max_cols]);
        }
    }

    fn trim_trailing_cells(row: &mut Vec<TermCell>) {
        while let Some(last) = row.last() {
            if last.ch == ' ' && last.bg == TermColor::Default && !last.inverse {
                row.pop();
            } else {
                break;
            }
        }
    }

    fn clear_screen(&mut self) {
        self.lines = vec![vec![TermCell::default(); self.max_cols]; self.max_rows];
        self.cursor_row = 0;
        self.cursor_col = 0;
    }

    /// Groups contiguous cells with matching attributes into renderable spans.
    fn row_to_spans(cells: &[TermCell]) -> Vec<StyledSpan> {
        let mut end = cells.len();
        while end > 0 {
            let c = &cells[end - 1];
            if c.ch == ' ' && c.bg == TermColor::Default && !c.inverse {
                end -= 1;
            } else {
                break;
            }
        }

        let mut spans: Vec<StyledSpan> = Vec::new();
        for cell in &cells[..end] {
            if let Some(last) = spans.last_mut() {
                if last.fg == cell.fg
                    && last.bg == cell.bg
                    && last.bold == cell.bold
                    && last.inverse == cell.inverse
                {
                    last.text.push(cell.ch);
                    continue;
                }
            }
            spans.push(StyledSpan {
                text: cell.ch.to_string(),
                fg: cell.fg,
                bg: cell.bg,
                bold: cell.bold,
                inverse: cell.inverse,
            });
        }
        spans
    }

    /// Returns visible lines (scrollback + active viewport up to cursor) grouped into styled spans.
    fn snapshot_lines(&self) -> Vec<Vec<StyledSpan>> {
        let mut out: Vec<Vec<StyledSpan>> = self
            .scrollback
            .iter()
            .map(|row| Self::row_to_spans(row))
            .collect();

        for (idx, row) in self.lines.iter().enumerate() {
            let spans = Self::row_to_spans(row);
            if idx <= self.cursor_row || !spans.is_empty() {
                out.push(spans);
            }
        }
        out
    }

    /// Applies SGR (`CSI ... m`) color and style attributes.
    fn handle_sgr(&mut self, params: &Params) {
        let flat: Vec<u16> = params
            .iter()
            .map(|sub| sub.first().copied().unwrap_or(0))
            .collect();

        if flat.is_empty() {
            self.cur_fg = TermColor::Default;
            self.cur_bg = TermColor::Default;
            self.cur_bold = false;
            self.cur_inverse = false;
            return;
        }

        let mut i = 0;
        while i < flat.len() {
            match flat[i] {
                0 => {
                    self.cur_fg = TermColor::Default;
                    self.cur_bg = TermColor::Default;
                    self.cur_bold = false;
                    self.cur_inverse = false;
                }
                1 => self.cur_bold = true,
                7 => self.cur_inverse = true,
                22 => self.cur_bold = false,
                27 => self.cur_inverse = false,
                30..=37 => self.cur_fg = TermColor::Ansi((flat[i] - 30) as u8),
                38 => {
                    if i + 2 < flat.len() && flat[i + 1] == 5 {
                        self.cur_fg = TermColor::Indexed(flat[i + 2] as u8);
                        i += 2;
                    } else if i + 4 < flat.len() && flat[i + 1] == 2 {
                        self.cur_fg =
                            TermColor::Rgb(flat[i + 2] as u8, flat[i + 3] as u8, flat[i + 4] as u8);
                        i += 4;
                    }
                }
                39 => self.cur_fg = TermColor::Default,
                40..=47 => self.cur_bg = TermColor::Ansi((flat[i] - 40) as u8),
                48 => {
                    if i + 2 < flat.len() && flat[i + 1] == 5 {
                        self.cur_bg = TermColor::Indexed(flat[i + 2] as u8);
                        i += 2;
                    } else if i + 4 < flat.len() && flat[i + 1] == 2 {
                        self.cur_bg =
                            TermColor::Rgb(flat[i + 2] as u8, flat[i + 3] as u8, flat[i + 4] as u8);
                        i += 4;
                    }
                }
                49 => self.cur_bg = TermColor::Default,
                90..=97 => self.cur_fg = TermColor::Ansi((flat[i] - 90 + 8) as u8),
                100..=107 => self.cur_bg = TermColor::Ansi((flat[i] - 100 + 8) as u8),
                _ => {}
            }
            i += 1;
        }
    }
}

impl Perform for TerminalBuffer {
    fn print(&mut self, c: char) {
        self.push_char(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' => self.newline(),
            b'\r' => self.cursor_col = 0,
            0x08 => {
                self.cursor_col = self.cursor_col.saturating_sub(1);
            }
            b'\t' => {
                let next_tab = ((self.cursor_col / 8) + 1) * 8;
                while self.cursor_col < next_tab.min(self.max_cols) {
                    self.push_char(' ');
                }
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, _intermediates: &[u8], _ignore: bool, action: char) {
        let first_param = params
            .iter()
            .next()
            .and_then(|p| p.first().copied())
            .unwrap_or(0);

        match action {
            // Select Graphic Rendition (`CSI ... m`).
            'm' => self.handle_sgr(params),
            // Erase in Display (`CSI 2 J` / `CSI J`).
            'J' => {
                let blank = self.blank_cell();
                if first_param == 2 {
                    self.clear_screen();
                } else if let Some(row) = self.lines.get_mut(self.cursor_row) {
                    for cell in row.iter_mut().skip(self.cursor_col) {
                        *cell = blank;
                    }
                    for r in (self.cursor_row + 1)..self.max_rows {
                        self.lines[r].fill(blank);
                    }
                }
            }
            // Erase in Line (`CSI K`).
            'K' => {
                let blank = self.blank_cell();
                if let Some(row) = self.lines.get_mut(self.cursor_row) {
                    match first_param {
                        2 => row.fill(blank),
                        1 => {
                            for cell in row.iter_mut().take(self.cursor_col + 1) {
                                *cell = blank;
                            }
                        }
                        _ => {
                            for cell in row.iter_mut().skip(self.cursor_col) {
                                *cell = blank;
                            }
                        }
                    }
                }
            }
            // Cursor Position (`CSI row ; col H`).
            'H' | 'f' => {
                let mut iter = params.iter();
                let r = iter
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(1)
                    .saturating_sub(1) as usize;
                let c = iter
                    .next()
                    .and_then(|p| p.first().copied())
                    .unwrap_or(1)
                    .saturating_sub(1) as usize;
                self.cursor_row = r.min(self.max_rows - 1);
                self.cursor_col = c.min(self.max_cols - 1);
            }
            // Cursor Up / Down / Forward / Back.
            'A' => {
                let n = first_param.max(1) as usize;
                self.cursor_row = self.cursor_row.saturating_sub(n);
            }
            'B' => {
                let n = first_param.max(1) as usize;
                self.cursor_row = (self.cursor_row + n).min(self.max_rows - 1);
            }
            'C' => {
                let n = first_param.max(1) as usize;
                self.cursor_col = (self.cursor_col + n).min(self.max_cols - 1);
            }
            'D' => {
                let n = first_param.max(1) as usize;
                self.cursor_col = self.cursor_col.saturating_sub(n);
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        // Parses OSC 7 (`file://hostname/path`) emitted when the shell changes directories.
        if params.len() >= 2 && params[0] == b"7" {
            if let Ok(uri) = std::str::from_utf8(params[1]) {
                if let Some(rest) = uri.strip_prefix("file://") {
                    if let Some(slash_idx) = rest.find('/') {
                        let raw_path = &rest[slash_idx..];
                        let decoded = percent_decode_path(raw_path);
                        let path = PathBuf::from(decoded);
                        if path.is_dir() {
                            self.reported_cwd = Some(path);
                        }
                    }
                }
            }
        }
    }

    fn hook(&mut self, _params: &Params, _intermediates: &[u8], _ignore: bool, _action: char) {}
    fn put(&mut self, _byte: u8) {}
    fn unhook(&mut self) {}
    fn esc_dispatch(&mut self, _intermediates: &[u8], _ignore: bool, _byte: u8) {}
}

/// Decodes `%XX` sequences in `OSC 7` file URIs (such as `%20` spaces).
fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Interactive PTY terminal view docked at the bottom of a Files tab.
pub struct TerminalDockView {
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    buffer: Arc<Mutex<TerminalBuffer>>,
    writer: Option<Box<dyn Write + Send>>,
    _master: Option<Box<dyn MasterPty + Send>>,
    child_pid: Option<u32>,
    cwd: PathBuf,
    auto_sync: bool,
    collapsed: bool,
    height_px: f32,
    resizing: bool,
    resize_start_y: Pixels,
    resize_start_height: f32,
    shell_error: Option<String>,
    on_cwd_changed: Option<Arc<dyn Fn(PathBuf, &mut gpui::App) + Send + Sync>>,
}

impl Focusable for TerminalDockView {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl TerminalDockView {
    /// Spawns a live shell inside a PTY rooted at `initial_cwd`.
    pub fn new(initial_cwd: PathBuf, cx: &mut Context<Self>) -> Self {
        let buffer = Arc::new(Mutex::new(TerminalBuffer::new(14, TERM_COLS)));
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows: 14,
            cols: TERM_COLS as u16,
            pixel_width: 0,
            pixel_height: 0,
        });

        match pair {
            Ok(pair) => {
                let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".to_string());
                let mut cmd = CommandBuilder::new(&shell);
                cmd.cwd(&initial_cwd);
                cmd.env("TERM", "xterm-256color");
                cmd.env("COLORTERM", "truecolor");

                let spawn_res = pair.slave.spawn_command(cmd);
                drop(pair.slave);

                match spawn_res {
                    Ok(child) => {
                        let child_pid = child.process_id();
                        let reader = pair.master.try_clone_reader().ok();
                        let writer = pair.master.take_writer().ok();

                        if let Some(mut reader) = reader {
                            let buf_clone = buffer.clone();
                            std::thread::spawn(move || {
                                let mut parser = Parser::new();
                                let mut chunk = [0u8; 4096];
                                loop {
                                    match reader.read(&mut chunk) {
                                        Ok(0) | Err(_) => break,
                                        Ok(n) => {
                                            if let Ok(mut guard) = buf_clone.lock() {
                                                for &byte in &chunk[..n] {
                                                    parser.advance(&mut *guard, byte);
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                        }

                        // Polls for PTY output and shell directory changes (`OSC 7` or `/proc/<pid>/cwd`).
                        cx.spawn(async move |this, cx| loop {
                            gpui::Timer::after(Duration::from_millis(32)).await;
                            let alive = this.update(cx, |view, cx| {
                                view.poll_shell_cwd(cx);
                                view.scroll_handle.scroll_to_bottom();
                                cx.notify();
                            });
                            if alive.is_err() {
                                break;
                            }
                        })
                        .detach();

                        Self {
                            focus_handle: cx.focus_handle(),
                            scroll_handle: ScrollHandle::new(),
                            buffer,
                            writer,
                            _master: Some(pair.master),
                            child_pid,
                            cwd: initial_cwd,
                            auto_sync: true,
                            collapsed: false,
                            height_px: 200.0,
                            resizing: false,
                            resize_start_y: px(0.0),
                            resize_start_height: 200.0,
                            shell_error: None,
                            on_cwd_changed: None,
                        }
                    }
                    Err(err) => Self {
                        focus_handle: cx.focus_handle(),
                        scroll_handle: ScrollHandle::new(),
                        buffer,
                        writer: None,
                        _master: None,
                        child_pid: None,
                        cwd: initial_cwd,
                        auto_sync: true,
                        collapsed: false,
                        height_px: 200.0,
                        resizing: false,
                        resize_start_y: px(0.0),
                        resize_start_height: 200.0,
                        shell_error: Some(format!("Failed to spawn shell: {err}")),
                        on_cwd_changed: None,
                    },
                }
            }
            Err(err) => Self {
                focus_handle: cx.focus_handle(),
                scroll_handle: ScrollHandle::new(),
                buffer,
                writer: None,
                _master: None,
                child_pid: None,
                cwd: initial_cwd,
                auto_sync: true,
                collapsed: false,
                height_px: 200.0,
                resizing: false,
                resize_start_y: px(0.0),
                resize_start_height: 200.0,
                shell_error: Some(format!("PTY initialization failed: {err}")),
                on_cwd_changed: None,
            },
        }
    }

    /// Registers a callback fired whenever the user runs `cd` inside the terminal shell.
    pub fn on_shell_cwd_changed<F>(&mut self, callback: F)
    where
        F: Fn(PathBuf, &mut gpui::App) + Send + Sync + 'static,
    {
        self.on_cwd_changed = Some(Arc::new(callback));
    }

    /// Checks if the shell's working directory changed and notifies the parent file browser.
    fn poll_shell_cwd(&mut self, cx: &mut Context<Self>) {
        if !self.auto_sync {
            return;
        }

        let osc_cwd = self
            .buffer
            .lock()
            .ok()
            .and_then(|mut b| b.reported_cwd.take());

        let proc_cwd = self
            .child_pid
            .and_then(|pid| std::fs::read_link(format!("/proc/{pid}/cwd")).ok());

        let detected = osc_cwd.or(proc_cwd);
        if let Some(new_dir) = detected {
            if new_dir != self.cwd && new_dir.is_dir() {
                self.cwd = new_dir.clone();
                if let Some(cb) = self.on_cwd_changed.clone() {
                    cb(new_dir, cx);
                }
            }
        }
    }

    /// Automatically changes the shell's working directory when the user navigates folders in the UI.
    pub fn on_browser_dir_changed(&mut self, dir: &Path, cx: &mut Context<Self>) {
        if dir == self.cwd {
            return;
        }
        self.cwd = dir.to_path_buf();
        if self.auto_sync {
            self.send_cd_command(dir);
        }
        cx.notify();
    }

    /// Toggles `auto_sync` and immediately syncs the shell if turned on.
    pub fn toggle_auto_sync(&mut self, cx: &mut Context<Self>) {
        self.auto_sync = !self.auto_sync;
        if self.auto_sync {
            let dir = self.cwd.clone();
            self.send_cd_command(&dir);
        }
        cx.notify();
    }

    /// Returns whether the terminal dock currently holds keyboard focus.
    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Focuses the terminal and ensures it is expanded.
    pub fn focus_and_expand(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.collapsed = false;
        window.focus(&self.focus_handle);
        cx.notify();
    }

    /// Toggles collapsed/expanded height of the terminal dock.
    pub fn toggle_collapsed(&mut self, cx: &mut Context<Self>) {
        self.collapsed = !self.collapsed;
        cx.notify();
    }

    pub fn is_resizing(&self) -> bool {
        self.resizing
    }

    pub fn resize_from_mouse_y(
        &mut self,
        mouse_y: Pixels,
        viewport_height: Pixels,
        cx: &mut Context<Self>,
    ) {
        if !self.resizing {
            return;
        }
        let delta = f32::from(self.resize_start_y - mouse_y);
        let max_h = (f32::from(viewport_height) - 180.0).max(160.0);
        self.height_px = (self.resize_start_height + delta).clamp(110.0, max_h);
        cx.notify();
    }

    pub fn stop_resizing(&mut self, cx: &mut Context<Self>) {
        if self.resizing {
            self.resizing = false;
            cx.notify();
        }
    }

    /// Sends raw bytes directly to the PTY stdin.
    fn send_bytes(&mut self, bytes: &[u8]) {
        if let Some(writer) = &mut self.writer {
            let _ = writer.write_all(bytes);
            let _ = writer.flush();
        }
    }

    /// Injects a `cd` command into the shell (prefixed with a space to keep shell history clean).
    fn send_cd_command(&mut self, dir: &Path) {
        let escaped = dir.display().to_string().replace('\'', "'\\''");
        let cmd = format!(" cd '{escaped}'\r");
        self.send_bytes(cmd.as_bytes());
    }

    /// Translates GPUI keystrokes into VT100/ANSI byte sequences for the PTY.
    fn handle_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;

        // Lets global window, tab, terminal-focus, and auto-sync shortcuts bubble up.
        if key == "f11"
            || (alt && key == "enter")
            || (ctrl && matches!(key, "b" | "t" | "w" | "m" | "j" | "`" | "grave" | "tab"))
            || (ctrl && shift && matches!(key, "l" | "s" | "tab"))
        {
            return;
        }

        cx.stop_propagation();

        if ctrl {
            if key.len() == 1 {
                let ch = key.as_bytes()[0].to_ascii_lowercase();
                if ch.is_ascii_lowercase() {
                    let ctrl_byte = ch - b'a' + 1;
                    self.send_bytes(&[ctrl_byte]);
                }
            }
            return;
        }

        match key {
            "enter" => self.send_bytes(b"\r"),
            "backspace" => self.send_bytes(b"\x7f"),
            "tab" => self.send_bytes(b"\t"),
            "escape" => self.send_bytes(b"\x1b"),
            "up" => self.send_bytes(b"\x1b[A"),
            "down" => self.send_bytes(b"\x1b[B"),
            "right" => self.send_bytes(b"\x1b[C"),
            "left" => self.send_bytes(b"\x1b[D"),
            "home" => self.send_bytes(b"\x1b[H"),
            "end" => self.send_bytes(b"\x1b[F"),
            "delete" => self.send_bytes(b"\x1b[3~"),
            _ => {
                if let Some(ch) = &event.keystroke.key_char {
                    self.send_bytes(ch.as_bytes());
                }
            }
        }
    }
}

impl Render for TerminalDockView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<EzTheme>().clone();
        let is_focused = self.focus_handle.is_focused(window);
        let current_dir = self.cwd.clone();

        let (lines, cursor_row, cursor_col) = self
            .buffer
            .lock()
            .map(|b| (b.snapshot_lines(), b.cursor_row, b.cursor_col))
            .unwrap_or_default();

        div()
            .id("terminal-dock-root")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .w_full()
            .h(if self.collapsed {
                px(30.0)
            } else {
                px(self.height_px)
            })
            .bg(theme.bg_panel)
            .border_t_1()
            .border_color(if is_focused {
                theme.accent
            } else {
                theme.border
            })
            .flex()
            .flex_col()
            // *===== Top Resize Splitter =====*
            .when(!self.collapsed, |el| {
                el.child(
                    div()
                        .id("terminal-top-resizer")
                        .w_full()
                        .h(px(4.0))
                        .cursor(CursorStyle::ResizeUpDown)
                        .hover(|s| s.bg(theme.accent))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.resizing = true;
                                this.resize_start_y = event.position.y;
                                this.resize_start_height = this.height_px;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ),
                )
            })
            // *===== Terminal Header Bar =====*
            .child(
                div()
                    .w_full()
                    .h(px(28.0))
                    .px_3()
                    .bg(theme.bg_panel)
                    .border_b_1()
                    .border_color(theme.border_subtle)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(if is_focused {
                                        theme.accent
                                    } else {
                                        theme.text_primary
                                    })
                                    .child("Terminal"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .truncate()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .child(self.cwd.display().to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("term-auto-sync-btn")
                                    .px_2()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .bg(if self.auto_sync {
                                        theme.bg_active
                                    } else {
                                        theme.bg_elevated
                                    })
                                    .border_1()
                                    .border_color(if self.auto_sync {
                                        theme.accent
                                    } else {
                                        theme.border
                                    })
                                    .hover(|s| s.bg(theme.bg_hover))
                                    .text_xs()
                                    .text_color(if self.auto_sync {
                                        theme.accent
                                    } else {
                                        theme.text_muted
                                    })
                                    .child(if self.auto_sync {
                                        "⇄ Auto Sync"
                                    } else {
                                        "⇄ Sync Off"
                                    })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        window.focus(&this.focus_handle);
                                        this.auto_sync = !this.auto_sync;
                                        if this.auto_sync {
                                            this.send_cd_command(&current_dir);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("term-collapse-btn")
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(theme.text_muted)
                                    .hover(|s| s.bg(theme.bg_hover).text_color(theme.text_primary))
                                    .child(if self.collapsed { "▲" } else { "▼" })
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                        cx.stop_propagation();
                                    })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.toggle_collapsed(cx);
                                    })),
                            ),
                    ),
            )
            // *===== Terminal Viewport =====*
            .when(!self.collapsed, |el| {
                el.child(if let Some(err) = &self.shell_error {
                    div()
                        .flex_1()
                        .p_3()
                        .text_xs()
                        .text_color(theme.danger)
                        .child(err.clone())
                        .into_any_element()
                } else {
                    div()
                        .id("terminal-output-scroll")
                        .track_scroll(&self.scroll_handle)
                        .flex_1()
                        .w_full()
                        .bg(theme.bg_base)
                        .px_3()
                        .py_1p5()
                        .overflow_y_scroll()
                        .font_family("monospace")
                        .text_xs()
                        .text_color(theme.text_primary)
                        .flex()
                        .flex_col()
                        .children({
                            let last_line_idx = lines.len().saturating_sub(1);
                            lines.into_iter().enumerate().map(move |(idx, spans)| {
                                let is_cursor_line = idx == last_line_idx;
                                let is_empty = spans.is_empty();
                                div()
                                    .w_full()
                                    .min_h(px(16.0))
                                    .whitespace_nowrap()
                                    .flex()
                                    .items_center()
                                    .when(is_empty, |row| row.child(" "))
                                    .children(spans.into_iter().map(|span| {
                                        let mut fg = resolve_term_color(span.fg, true, &theme)
                                            .unwrap_or(theme.text_primary);
                                        let mut bg = resolve_term_color(span.bg, false, &theme);

                                        if span.bold && matches!(span.fg, TermColor::Default) {
                                            fg = theme.accent;
                                        }

                                        if span.inverse {
                                            let prev_fg = fg;
                                            fg = bg.unwrap_or(theme.bg_base);
                                            bg = Some(prev_fg);
                                        }

                                        let mut el = div()
                                            .whitespace_nowrap()
                                            .text_color(fg)
                                            .child(span.text);

                                        if span.bold {
                                            el = el.font_weight(gpui::FontWeight::BOLD);
                                        }
                                        if let Some(bg_color) = bg {
                                            el = el.bg(bg_color);
                                        }
                                        el
                                    }))
                                    .when(is_cursor_line && is_focused, |row| {
                                        let _ = (cursor_row, cursor_col);
                                        row.child(
                                            div()
                                                .ml_0p5()
                                                .w(px(7.0))
                                                .h(px(13.0))
                                                .bg(theme.accent),
                                        )
                                    })
                            })
                        })
                        .into_any_element()
                })
            })
    }
}
