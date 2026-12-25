//! Minimal terminal UI toolkit on top of crossterm: a cell buffer and a terminal guard.
use crossterm::{
    cursor,
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture},
    execute, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor},
    terminal::{self, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::io::{self, Write};

#[derive(Clone, Copy, PartialEq)]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
}

pub const fn st(fg: Color, bg: Color) -> Style {
    Style { fg, bg, bold: false }
}

pub fn bold(mut s: Style) -> Style {
    s.bold = true;
    s
}

const fn ansi(fg: u8, bg: u8) -> Style {
    st(Color::AnsiValue(fg), Color::AnsiValue(bg))
}

pub const NORMAL: Style = st(Color::Reset, Color::Reset);
pub const DIM: Style = st(Color::AnsiValue(244), Color::Reset);
pub const BAR: Style = ansi(252, 236);
pub const SEL: Style = ansi(255, 24);
pub const BOX: Style = ansi(252, 235);
pub const BOX_SEL: Style = ansi(16, 75);
pub const ERR: Style = ansi(255, 88);

pub struct Screen {
    pub w: usize,
    pub h: usize,
    cells: Vec<(char, Style)>,
}

impl Screen {
    pub fn new(w: usize, h: usize) -> Screen {
        Screen { w, h, cells: vec![(' ', NORMAL); w * h] }
    }

    pub fn put(&mut self, x: usize, y: usize, ch: char, s: Style) {
        if x < self.w && y < self.h {
            // names and values come from files: never let them send escape sequences
            self.cells[y * self.w + x] = (if ch.is_control() { ' ' } else { ch }, s);
        }
    }

    /// Draw text, returns the number of columns used (clipped to `maxw`).
    pub fn text(&mut self, x: usize, y: usize, t: &str, s: Style, maxw: usize) -> usize {
        let mut n = 0;
        for ch in t.chars() {
            if n >= maxw {
                break;
            }
            self.put(x + n, y, ch, s);
            n += 1;
        }
        n
    }

    pub fn fill(&mut self, x: usize, y: usize, w: usize, h: usize, s: Style) {
        for yy in y..y + h {
            for xx in x..x + w {
                self.put(xx, yy, ' ', s);
            }
        }
    }

    /// Draw a framed box with a title; returns the inner rectangle (x, y, w, h).
    pub fn boxed(&mut self, x: usize, y: usize, w: usize, h: usize, title: &str, s: Style) -> (usize, usize, usize, usize) {
        self.fill(x, y, w, h, s);
        for i in 0..w {
            self.put(x + i, y, '─', s);
            self.put(x + i, y + h - 1, '─', s);
        }
        for j in 0..h {
            self.put(x, y + j, '│', s);
            self.put(x + w - 1, y + j, '│', s);
        }
        self.put(x, y, '╭', s);
        self.put(x + w - 1, y, '╮', s);
        self.put(x, y + h - 1, '╰', s);
        self.put(x + w - 1, y + h - 1, '╯', s);
        if !title.is_empty() {
            self.text(x + 2, y, &format!(" {title} "), bold(s), w.saturating_sub(4));
        }
        (x + 1, y + 1, w.saturating_sub(2), h.saturating_sub(2))
    }

    pub fn flush(&self, out: &mut impl Write) -> io::Result<()> {
        // draw the whole frame at once to avoid flicker (ignored by terminals without support)
        queue!(out, terminal::BeginSynchronizedUpdate, cursor::Hide)?;
        for y in 0..self.h {
            queue!(out, cursor::MoveTo(0, y as u16))?;
            let mut cur: Option<Style> = None;
            let mut buf = String::new();
            for x in 0..self.w {
                let (ch, s) = self.cells[y * self.w + x];
                // a double-width character must not push the rest of the line sideways
                if x > 0 && !self.cells[y * self.w + x - 1].0.is_ascii() {
                    queue!(out, Print(&buf), cursor::MoveTo(x as u16, y as u16))?;
                    buf.clear();
                }
                if cur != Some(s) {
                    if !buf.is_empty() {
                        queue!(out, Print(&buf))?;
                        buf.clear();
                    }
                    queue!(
                        out,
                        SetForegroundColor(s.fg),
                        SetBackgroundColor(s.bg),
                        SetAttribute(if s.bold { Attribute::Bold } else { Attribute::NormalIntensity })
                    )?;
                    cur = Some(s);
                }
                buf.push(ch);
            }
            if !buf.is_empty() {
                queue!(out, Print(&buf))?;
            }
        }
        queue!(out, SetAttribute(Attribute::Reset), ResetColor, terminal::EndSynchronizedUpdate)?;
        out.flush()
    }
}

/// Puts the terminal in raw/alternate-screen mode and restores it on drop (even on panic).
pub struct Term;

impl Term {
    pub fn enter() -> io::Result<Term> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, cursor::Hide)?;
        Ok(Term)
    }
}

/// Give the terminal back to another program while `f` runs, then take it over again.
pub fn suspend<T>(f: impl FnOnce() -> T) -> io::Result<T> {
    execute!(io::stdout(), cursor::Show, DisableBracketedPaste, DisableMouseCapture, LeaveAlternateScreen)?;
    terminal::disable_raw_mode()?;
    let out = f();
    terminal::enable_raw_mode()?;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, EnableBracketedPaste, cursor::Hide)?;
    Ok(out)
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            cursor::Show,
            DisableBracketedPaste,
            DisableMouseCapture,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}
