//! Runs a stewdio command inside the TUI: live output, an input line for its questions, and Stop.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::Color;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::Instant;

use crate::tui::{self, st, Screen};

const MAX_LINES: usize = 5000;

pub struct Console {
    pub args: Vec<String>,
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Vec<u8>>,
    lines: Vec<String>,
    /// Output after the last newline; usually a question waiting for an answer.
    partial: Vec<u8>,
    carriage: bool,
    input: String,
    /// Lines scrolled up from the bottom.
    back: usize,
    page: usize,
    /// Set once the command has ended: did it succeed?
    pub done: Option<bool>,
    exited: Option<(bool, Instant)>,
    stopped: bool,
}

fn pump(mut from: impl Read + Send + 'static, tx: Sender<Vec<u8>>) {
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
}

/// Text without terminal escape sequences or tabs.
fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for d in chars.by_ref() {
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c == '\t' {
            out.push_str("    ");
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

impl Console {
    pub fn start(args: Vec<String>, dir: &Path) -> io::Result<Console> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(&args)
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let (tx, rx) = mpsc::channel();
        if let Some(o) = child.stdout.take() {
            pump(o, tx.clone());
        }
        if let Some(e) = child.stderr.take() {
            pump(e, tx);
        }
        let stdin = child.stdin.take();
        Ok(Console {
            args,
            child,
            stdin,
            rx,
            lines: Vec::new(),
            partial: Vec::new(),
            carriage: false,
            input: String::new(),
            back: 0,
            page: 10,
            done: None,
            exited: None,
            stopped: false,
        })
    }

    fn push_line(&mut self, line: String) {
        self.lines.push(line);
        if self.lines.len() > MAX_LINES {
            self.lines.remove(0);
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match b {
                b'\n' => {
                    let line = clean(&self.partial);
                    self.partial.clear();
                    self.carriage = false;
                    self.push_line(line);
                }
                b'\r' => self.carriage = true,
                _ => {
                    if self.carriage {
                        self.partial.clear();
                        self.carriage = false;
                    }
                    self.partial.push(b);
                }
            }
        }
    }

    /// Collect new output and notice when the command ends. True if the screen changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        let mut closed = false;
        loop {
            match self.rx.try_recv() {
                Ok(bytes) => {
                    self.feed(&bytes);
                    changed = true;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }
        if self.done.is_some() {
            return changed;
        }
        if self.exited.is_none() {
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exited = Some((status.success(), Instant::now()));
            }
        }
        // A program it started (such as Studio) can keep the pipes open, so do not wait for ever.
        if let Some((ok, at)) = self.exited {
            if closed || at.elapsed().as_millis() > 300 {
                self.done = Some(ok && !self.stopped);
                self.stdin = None;
                changed = true;
            }
        }
        changed
    }

    fn asks_yes_no(&self) -> bool {
        clean(&self.partial).to_lowercase().trim_end().ends_with("[y/n]")
    }

    fn secret(&self) -> bool {
        self.args.first().is_some_and(|a| a == "auth") && clean(&self.partial).to_lowercase().contains("key")
    }

    fn send(&mut self) {
        let shown = if self.secret() { "*".repeat(self.input.chars().count()) } else { self.input.clone() };
        let line = format!("{}{}", clean(&self.partial), shown);
        self.partial.clear();
        self.push_line(line);
        if let Some(pipe) = &mut self.stdin {
            let _ = writeln!(pipe, "{}", self.input);
            let _ = pipe.flush();
        }
        self.input.clear();
        self.back = 0;
    }

    fn stop(&mut self) {
        if self.done.is_none() {
            self.stopped = true;
            let _ = self.child.kill();
            self.push_line("(stopped)".to_string());
        }
    }

    pub fn on_paste(&mut self, s: &str) {
        self.input.extend(s.chars().filter(|c| !c.is_control()));
    }

    /// True when the window should close.
    pub fn on_key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Up => self.back += 1,
            KeyCode::Down => self.back = self.back.saturating_sub(1),
            KeyCode::PageUp => self.back += self.page,
            KeyCode::PageDown => self.back = self.back.saturating_sub(self.page),
            _ if self.done.is_some() => return matches!(k.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')),
            KeyCode::Char('c') if ctrl => self.stop(),
            KeyCode::Enter => self.send(),
            KeyCode::Backspace => {
                self.input.pop();
            }
            KeyCode::Char(c) if !ctrl => {
                if self.input.is_empty() && self.asks_yes_no() && matches!(c, 'y' | 'n') {
                    self.input.push(c);
                    self.send();
                } else {
                    self.input.push(c);
                }
            }
            _ => {}
        }
        false
    }

    /// The popup window: (x, y, width, height).
    fn window(sw: usize, sh: usize) -> (usize, usize, usize, usize) {
        let w = sw.saturating_sub(4).min(90).max(20.min(sw));
        let h = sh.saturating_sub(4).min(24).max(8.min(sh));
        ((sw - w) / 2, (sh - h) / 2, w, h)
    }

    fn press(&mut self, c: char) {
        self.input = c.to_string();
        self.send();
    }

    pub fn on_mouse(&mut self, m: MouseEvent, sw: usize, sh: usize) -> bool {
        let (wx, wy, _, wh) = Self::window(sw, sh);
        let (x, y) = (m.column as usize, m.row as usize);
        match m.kind {
            MouseEventKind::ScrollUp => self.back += 3,
            MouseEventKind::ScrollDown => self.back = self.back.saturating_sub(3),
            MouseEventKind::Down(MouseButton::Left) if y + 2 == wy + wh && x >= wx + 2 => {
                let at = x - wx - 2;
                if self.done.is_some() {
                    return at < 9;
                } else if self.asks_yes_no() {
                    match at {
                        0..=6 => self.press('y'),
                        8..=13 => self.press('n'),
                        15..=22 => self.stop(),
                        _ => {}
                    }
                } else if at < 8 {
                    self.stop();
                }
            }
            _ => {}
        }
        false
    }

    /// A popup window over the explorer: status, output, any question, and buttons.
    pub fn draw(&mut self, scr: &mut Screen) {
        let (sw, sh) = (scr.w, scr.h);
        if sw < 20 || sh < 8 {
            scr.text(0, 0, "Terminal too small", tui::NORMAL, sw);
            return;
        }
        let (wx, wy, w, h) = Self::window(sw, sh);
        let title = format!("stewdio {}", self.args.join(" "));
        let (ix, iy, iw, _) = scr.boxed(wx, wy, w, h, &title, tui::BOX);
        let (label, color) = match self.done {
            None => ("● Running…", 221),
            Some(true) => ("✓ Finished", 114),
            Some(false) => ("✗ Failed", 203),
        };
        scr.text(ix + 1, iy, label, tui::bold(st(Color::AnsiValue(color), tui::BOX.bg)), iw);

        let width = iw.saturating_sub(2).max(1);
        let mut rows: Vec<String> = Vec::new();
        let tail = clean(&self.partial);
        for line in self.lines.iter().chain(std::iter::once(&tail)) {
            let chars: Vec<char> = line.chars().collect();
            if chars.is_empty() {
                rows.push(String::new());
            }
            for part in chars.chunks(width) {
                rows.push(part.iter().collect());
            }
        }
        if tail.is_empty() {
            rows.pop();
        }
        // status, gap, output, gap, input, buttons
        let view = h.saturating_sub(7);
        self.page = view;
        self.back = self.back.min(rows.len().saturating_sub(view));
        let top = rows.len().saturating_sub(view + self.back);
        for (i, row) in rows.iter().skip(top).take(view).enumerate() {
            scr.text(ix + 1, iy + 2 + i, row, tui::BOX, width);
        }

        let asking = self.done.is_none() && self.asks_yes_no();
        if self.done.is_none() && !asking {
            let shown = if self.secret() { "*".repeat(self.input.chars().count()) } else { self.input.clone() };
            let skip = shown.chars().count().saturating_sub(width.saturating_sub(4));
            let visible: String = shown.chars().skip(skip).collect();
            let field = st(Color::AnsiValue(255), Color::AnsiValue(238));
            scr.fill(ix + 1, wy + h - 3, width, 1, field);
            let used = scr.text(ix + 1, wy + h - 3, &format!(" > {visible}"), field, width.saturating_sub(1));
            scr.put(ix + 1 + used, wy + h - 3, ' ', tui::BOX_SEL);
        }
        let y = wy + h - 2;
        let other = st(Color::AnsiValue(252), Color::AnsiValue(238));
        if self.done.is_some() {
            scr.text(wx + 2, y, "  Close  ", tui::BOX_SEL, 9);
        } else if asking {
            scr.text(wx + 2, y, "  Yes  ", tui::BOX_SEL, 7);
            scr.text(wx + 10, y, "  No  ", other, 6);
            scr.text(wx + 17, y, "  Stop  ", other, 8);
        } else {
            scr.text(wx + 2, y, "  Stop  ", other, 8);
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        if self.done.is_none() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}
