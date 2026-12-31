//! Popup forms for the explorer: text, toggle, list and colour fields, with a searchable list and a colour picker.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::Color;

use crate::tui::{self, st, Screen, Style};

#[derive(Clone)]
pub enum Kind {
    Text,
    Toggle,
    Choice(Vec<String>),
    /// `#rrggbb`
    Color,
}

#[derive(Clone)]
pub struct Field {
    pub label: String,
    pub kind: Kind,
    pub value: String,
}

impl Field {
    pub fn text(label: &str, value: impl Into<String>) -> Field {
        Field { label: label.into(), kind: Kind::Text, value: value.into() }
    }
    pub fn toggle(label: &str, on: bool) -> Field {
        Field { label: label.into(), kind: Kind::Toggle, value: on.to_string() }
    }
    pub fn choice(label: &str, items: Vec<String>, value: impl Into<String>) -> Field {
        Field { label: label.into(), kind: Kind::Choice(items), value: value.into() }
    }
    pub fn color(label: &str, hex: impl Into<String>) -> Field {
        Field { label: label.into(), kind: Kind::Color, value: hex.into() }
    }
}

pub fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.is_ascii() {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    Some([p(0)?, p(2)?, p(4)?])
}

pub fn hex(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

/// h in 0..360, s and v in 0..1
fn hsv_rgb(h: f32, s: f32, v: f32) -> [u8; 3] {
    let f = |n: f32| {
        let k = (n + h / 60.0) % 6.0;
        ((v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)) * 255.0).round() as u8
    };
    [f(5.0), f(3.0), f(1.0)]
}

fn rgb_hsv(c: [u8; 3]) -> (f32, f32, f32) {
    let [r, g, b] = c.map(|x| x as f32 / 255.0);
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if max == 0.0 { 0.0 } else { d / max }, max)
}

const GW: usize = 32;
const GH: usize = 8;

enum Sub {
    None,
    List { query: String, sel: usize },
    /// focus: 0 shade grid, 1 hue bar, 2 hex box
    Picker { h: f32, s: f32, v: f32, focus: u8, typed: String },
}

pub enum Outcome {
    Stay,
    Cancel,
    Submit,
}

pub struct Form {
    pub title: String,
    pub note: String,
    pub ok: String,
    pub fields: Vec<Field>,
    pub error: String,
    sel: usize,
    cur: usize,
    sub: Sub,
}

#[derive(Clone, Copy)]
struct Area {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

fn centered(sw: usize, sh: usize, w: usize, h: usize) -> Area {
    let w = w.min(sw.saturating_sub(2));
    let h = h.min(sh.saturating_sub(2));
    Area { x: (sw - w) / 2, y: (sh - h) / 2, w, h }
}

impl Form {
    pub fn new(title: impl Into<String>, note: impl Into<String>, ok: &str, fields: Vec<Field>) -> Form {
        let mut f = Form {
            title: title.into(),
            note: note.into(),
            ok: ok.into(),
            fields,
            error: String::new(),
            sel: 0,
            cur: 0,
            sub: Sub::None,
        };
        f.focus(0);
        f
    }

    /// A form that is only one colour goes straight to the picker.
    pub fn open_picker_if_single(&mut self) {
        if self.fields.len() == 1 && matches!(self.fields[0].kind, Kind::Color) {
            self.open_sub();
        }
    }

    pub fn get(&self, i: usize) -> &str {
        self.fields.get(i).map(|f| f.value.as_str()).unwrap_or("")
    }

    pub fn on(&self, i: usize) -> bool {
        self.get(i) == "true"
    }

    fn focus(&mut self, i: usize) {
        self.sel = i;
        self.cur = self.fields.get(i).map(|f| f.value.chars().count()).unwrap_or(0);
    }

    fn open_sub(&mut self) {
        let Some(f) = self.fields.get(self.sel) else { return };
        match &f.kind {
            Kind::Choice(items) => {
                let sel = items.iter().position(|x| *x == f.value).unwrap_or(0);
                self.sub = Sub::List { query: String::new(), sel };
            }
            Kind::Color => {
                let c = parse_hex(&f.value).unwrap_or([255, 255, 255]);
                let (h, s, v) = rgb_hsv(c);
                self.sub = Sub::Picker { h, s, v, focus: 0, typed: hex(c) };
            }
            _ => {}
        }
    }

    fn matching(&self, query: &str) -> Vec<String> {
        let q = query.to_lowercase();
        match self.fields.get(self.sel).map(|f| &f.kind) {
            Some(Kind::Choice(items)) => items.iter().filter(|x| x.to_lowercase().contains(&q)).cloned().collect(),
            _ => Vec::new(),
        }
    }

    pub fn paste(&mut self, s: &str) {
        let clean: String = s.chars().filter(|c| !c.is_control()).collect();
        match &mut self.sub {
            Sub::List { query, sel } => {
                query.push_str(&clean);
                *sel = 0;
            }
            Sub::Picker { typed, h, s, v, .. } => {
                if let Some(c) = parse_hex(&clean) {
                    *typed = hex(c);
                    (*h, *s, *v) = rgb_hsv(c);
                }
            }
            Sub::None => {
                if let Some(f) = self.fields.get_mut(self.sel) {
                    if matches!(f.kind, Kind::Text | Kind::Color) {
                        let at = f.value.char_indices().nth(self.cur).map(|x| x.0).unwrap_or(f.value.len());
                        f.value.insert_str(at, &clean);
                        self.cur += clean.chars().count();
                    }
                }
            }
        }
    }

    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match std::mem::replace(&mut self.sub, Sub::None) {
            Sub::List { mut query, mut sel } => {
                let len = self.matching(&query).len();
                match k.code {
                    KeyCode::Esc => return Outcome::Stay,
                    KeyCode::Enter => {
                        if let Some(v) = self.matching(&query).get(sel) {
                            self.fields[self.sel].value = v.clone();
                            return Outcome::Stay;
                        }
                    }
                    KeyCode::Up => sel = sel.saturating_sub(1),
                    KeyCode::Down => sel = (sel + 1).min(len.saturating_sub(1)),
                    KeyCode::PageUp => sel = sel.saturating_sub(10),
                    KeyCode::PageDown => sel = (sel + 10).min(len.saturating_sub(1)),
                    KeyCode::Backspace => {
                        query.pop();
                        sel = 0;
                    }
                    KeyCode::Char(c) if !ctrl => {
                        query.push(c);
                        sel = 0;
                    }
                    _ => {}
                }
                self.sub = Sub::List { query, sel };
                Outcome::Stay
            }
            Sub::Picker { mut h, mut s, mut v, mut focus, mut typed } => {
                let (ds, dv) = (1.0 / (GW - 1) as f32, 1.0 / (GH - 1) as f32);
                let mut moved = false;
                match k.code {
                    KeyCode::Esc => {
                        // a form that is only the picker closes with it
                        return if self.fields.len() == 1 { Outcome::Cancel } else { Outcome::Stay };
                    }
                    KeyCode::Enter => {
                        let Some(c) = parse_hex(&typed) else {
                            self.sub = Sub::Picker { h, s, v, focus, typed };
                            return Outcome::Stay;
                        };
                        self.fields[self.sel].value = hex(c);
                        return if self.fields.len() == 1 { Outcome::Submit } else { Outcome::Stay };
                    }
                    KeyCode::Tab => focus = (focus + 1) % 3,
                    KeyCode::BackTab => focus = (focus + 2) % 3,
                    KeyCode::Left if focus == 0 => (s, moved) = ((s - ds).max(0.0), true),
                    KeyCode::Right if focus == 0 => (s, moved) = ((s + ds).min(1.0), true),
                    KeyCode::Up if focus == 0 => (v, moved) = ((v + dv).min(1.0), true),
                    KeyCode::Down if focus == 0 => (v, moved) = ((v - dv).max(0.0), true),
                    KeyCode::Left if focus == 1 => (h, moved) = ((h - 360.0 / GW as f32).rem_euclid(360.0), true),
                    KeyCode::Right if focus == 1 => (h, moved) = ((h + 360.0 / GW as f32) % 360.0, true),
                    KeyCode::Backspace => {
                        focus = 2;
                        typed.pop();
                    }
                    KeyCode::Char(c) if !ctrl && (c.is_ascii_hexdigit() || c == '#') => {
                        // typing over a complete code starts a new one
                        if focus != 2 || parse_hex(&typed).is_some() {
                            typed.clear();
                        }
                        focus = 2;
                        if typed.len() < 7 {
                            typed.push(c);
                        }
                        if let Some(rgb) = parse_hex(&typed) {
                            (h, s, v) = rgb_hsv(rgb);
                        }
                    }
                    _ => {}
                }
                if moved {
                    typed = hex(hsv_rgb(h, s, v));
                }
                self.sub = Sub::Picker { h, s, v, focus, typed };
                Outcome::Stay
            }
            Sub::None => self.key_fields(k, ctrl),
        }
    }

    fn key_fields(&mut self, k: KeyEvent, ctrl: bool) -> Outcome {
        let n = self.fields.len();
        // rows: fields, then OK, then Cancel
        let total = n + 2;
        match k.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Up | KeyCode::BackTab => self.focus((self.sel + total - 1) % total),
            KeyCode::Down | KeyCode::Tab => self.focus((self.sel + 1) % total),
            KeyCode::Char('s') if ctrl => return Outcome::Submit,
            _ if self.sel == n => {
                if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ')) {
                    return Outcome::Submit;
                }
                if k.code == KeyCode::Right {
                    self.sel += 1;
                }
            }
            _ if self.sel > n => {
                if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ')) {
                    return Outcome::Cancel;
                }
                if k.code == KeyCode::Left {
                    self.sel -= 1;
                }
            }
            _ => {
                let cur = self.cur;
                match self.fields[self.sel].kind.clone() {
                    Kind::Toggle => {
                        if matches!(k.code, KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right) {
                            let v = self.fields[self.sel].value != "true";
                            self.fields[self.sel].value = v.to_string();
                        }
                    }
                    Kind::Choice(items) => match k.code {
                        KeyCode::Enter | KeyCode::Char(' ') => self.open_sub(),
                        KeyCode::Left | KeyCode::Right if !items.is_empty() => {
                            let at = items.iter().position(|x| *x == self.fields[self.sel].value).unwrap_or(0);
                            let step = if k.code == KeyCode::Right { 1 } else { items.len() - 1 };
                            self.fields[self.sel].value = items[(at + step) % items.len()].clone();
                        }
                        _ => {}
                    },
                    Kind::Color if k.code == KeyCode::Enter || k.code == KeyCode::Char(' ') => self.open_sub(),
                    Kind::Text | Kind::Color => {
                        let mut chars: Vec<char> = self.fields[self.sel].value.chars().collect();
                        match k.code {
                            KeyCode::Enter => return Outcome::Submit,
                            KeyCode::Left => self.cur = cur.saturating_sub(1),
                            KeyCode::Right => self.cur = (cur + 1).min(chars.len()),
                            KeyCode::Home => self.cur = 0,
                            KeyCode::End => self.cur = chars.len(),
                            KeyCode::Backspace if cur > 0 => {
                                chars.remove(cur - 1);
                                self.cur -= 1;
                            }
                            KeyCode::Delete if cur < chars.len() => {
                                chars.remove(cur);
                            }
                            KeyCode::Char('u') if ctrl => {
                                chars.clear();
                                self.cur = 0;
                            }
                            KeyCode::Char(c) if !ctrl => {
                                chars.insert(cur.min(chars.len()), c);
                                self.cur += 1;
                            }
                            _ => {}
                        }
                        self.fields[self.sel].value = chars.into_iter().collect();
                    }
                }
            }
        }
        Outcome::Stay
    }

    fn note_lines(&self, width: usize) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for para in self.note.lines() {
            let mut line = String::new();
            for word in para.split(' ') {
                if !line.is_empty() && line.chars().count() + word.chars().count() + 1 > width {
                    out.push(std::mem::take(&mut line));
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                line.push_str(word);
            }
            out.push(line);
        }
        out
    }

    /// The box, the number of note lines, visible field rows and the first visible field.
    fn geometry(&self, sw: usize, sh: usize) -> (Area, usize, usize, usize) {
        let w = 66.min(sw.saturating_sub(2));
        let notes = self.note_lines(w.saturating_sub(4)).len().min(4);
        let a = centered(sw, sh, w, self.fields.len() + notes + 6);
        let rows = a.h.saturating_sub(notes + 6).max(1);
        let at = self.sel.min(self.fields.len().saturating_sub(1));
        (a, notes, rows, (at + 1).saturating_sub(rows))
    }

    fn picker_geometry(sw: usize, sh: usize) -> Area {
        centered(sw, sh, GW + 4, GH + 9)
    }

    pub fn mouse(&mut self, m: MouseEvent, sw: usize, sh: usize) -> Outcome {
        let (x, y) = (m.column as usize, m.row as usize);
        let down = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        let drag = matches!(m.kind, MouseEventKind::Drag(MouseButton::Left));
        let wheel = match m.kind {
            MouseEventKind::ScrollUp => Some(KeyCode::Up),
            MouseEventKind::ScrollDown => Some(KeyCode::Down),
            _ => None,
        };
        if let Some(code) = wheel {
            if !matches!(self.sub, Sub::Picker { .. }) {
                return self.key(KeyEvent::new(code, KeyModifiers::NONE));
            }
        }
        if !down && !drag {
            return Outcome::Stay;
        }
        match &mut self.sub {
            Sub::Picker { h, s, v, focus, typed } => {
                let a = Self::picker_geometry(sw, sh);
                let (gx, gy) = (a.x + 2, a.y + 1);
                if x >= gx && x < gx + GW && y >= gy && y < gy + GH {
                    *s = (x - gx) as f32 / (GW - 1) as f32;
                    *v = 1.0 - (y - gy) as f32 / (GH - 1) as f32;
                    *focus = 0;
                    *typed = hex(hsv_rgb(*h, *s, *v));
                } else if x >= gx && x < gx + GW && y == gy + GH + 1 {
                    *h = (x - gx) as f32 * 360.0 / GW as f32;
                    *focus = 1;
                    *typed = hex(hsv_rgb(*h, *s, *v));
                } else if down && y == gy + GH + 5 && x >= gx && x < gx + GW {
                    let code = if x < gx + 8 { KeyCode::Enter } else { KeyCode::Esc };
                    return self.key(KeyEvent::new(code, KeyModifiers::NONE));
                }
                Outcome::Stay
            }
            Sub::List { query, sel } => {
                let q = query.clone();
                let selected = *sel;
                let len = self.matching(&q).len();
                let a = centered(sw, sh, 56, len.min(12) + 4);
                let view = a.h.saturating_sub(4);
                if down && x > a.x && x + 1 < a.x + a.w && y >= a.y + 3 && y < a.y + 3 + view {
                    let i = (selected + 1).saturating_sub(view) + y - a.y - 3;
                    if let Some(v) = self.matching(&q).get(i) {
                        self.fields[self.sel].value = v.clone();
                        self.sub = Sub::None;
                    }
                } else if down {
                    self.sub = Sub::None;
                }
                Outcome::Stay
            }
            Sub::None => {
                if !down {
                    return Outcome::Stay;
                }
                let (a, notes, rows, top) = self.geometry(sw, sh);
                let first = a.y + 1 + notes + usize::from(notes > 0);
                if y >= first && y < first + rows && x > a.x && x + 1 < a.x + a.w {
                    let i = top + y - first;
                    if i < self.fields.len() {
                        self.focus(i);
                        if !matches!(self.fields[i].kind, Kind::Text) {
                            return self.key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
                        }
                    }
                } else if y + 2 == a.y + a.h && x > a.x {
                    let ok_end = a.x + 2 + self.ok.chars().count() + 4;
                    if x < ok_end {
                        return Outcome::Submit;
                    } else if x < ok_end + 12 {
                        return Outcome::Cancel;
                    }
                }
                Outcome::Stay
            }
        }
    }

    pub fn draw(&self, scr: &mut Screen) {
        let (a, notes, rows, top) = self.geometry(scr.w, scr.h);
        let dim = st(Color::AnsiValue(246), tui::BOX.bg);
        let (ix, iy, iw, _) = scr.boxed(a.x, a.y, a.w, a.h, &self.title, tui::BOX);
        for (i, l) in self.note_lines(iw.saturating_sub(2)).iter().take(notes).enumerate() {
            scr.text(ix + 1, iy + i, l, dim, iw.saturating_sub(2));
        }
        let first = iy + notes + usize::from(notes > 0);
        let label_w = self.fields.iter().map(|f| f.label.chars().count()).max().unwrap_or(0).min(iw * 2 / 5);
        for (row, f) in self.fields.iter().enumerate().skip(top).take(rows) {
            let y = first + row - top;
            let active = row == self.sel;
            let ls = if active { tui::bold(st(Color::AnsiValue(117), tui::BOX.bg)) } else { tui::BOX };
            scr.text(ix + 1, y, &f.label, ls, label_w);
            let vx = ix + label_w + 3;
            let vw = (ix + iw).saturating_sub(vx + 1);
            let vs: Style = if active { st(Color::AnsiValue(255), Color::AnsiValue(24)) } else { st(Color::AnsiValue(252), Color::AnsiValue(238)) };
            scr.fill(vx, y, vw, 1, vs);
            match &f.kind {
                Kind::Toggle => {
                    scr.text(vx + 1, y, if f.value == "true" { "[x] yes" } else { "[ ] no" }, vs, vw);
                }
                Kind::Choice(_) => {
                    scr.text(vx + 1, y, &f.value, vs, vw.saturating_sub(3));
                    scr.put(vx + vw.saturating_sub(2), y, '▾', vs);
                }
                Kind::Text | Kind::Color => {
                    let mut x = vx + 1;
                    if matches!(f.kind, Kind::Color) {
                        if let Some([r, g, b]) = parse_hex(&f.value) {
                            scr.fill(x, y, 3, 1, st(Color::Reset, Color::Rgb { r, g, b }));
                        }
                        x += 4;
                    }
                    let room = (vx + vw).saturating_sub(x + 1);
                    let from = if active { self.cur.saturating_sub(room.saturating_sub(1)) } else { 0 };
                    let shown: String = f.value.chars().skip(from).collect();
                    scr.text(x, y, &shown, vs, room);
                    if active {
                        let under = f.value.chars().nth(self.cur).unwrap_or(' ');
                        scr.put(x + self.cur - from, y, under, st(Color::AnsiValue(16), Color::AnsiValue(117)));
                    }
                }
            }
        }
        if !self.error.is_empty() {
            scr.text(ix + 1, a.y + a.h - 3, &self.error, st(Color::AnsiValue(203), tui::BOX.bg), iw.saturating_sub(2));
        }
        let by = a.y + a.h - 2;
        let n = self.fields.len();
        let button = |on: bool| if on { tui::BOX_SEL } else { st(Color::AnsiValue(252), Color::AnsiValue(238)) };
        let used = scr.text(ix + 1, by, &format!("  {}  ", self.ok), button(self.sel == n), iw);
        scr.text(ix + used + 3, by, "  Cancel  ", button(self.sel == n + 1), 10);

        match &self.sub {
            Sub::None => {}
            Sub::List { query, sel } => {
                let found = self.matching(query);
                let a = centered(scr.w, scr.h, 56, found.len().min(12) + 4);
                let (ix, iy, iw, _) = scr.boxed(a.x, a.y, a.w, a.h, "Choose (type to search)", tui::BOX);
                scr.text(ix + 1, iy, &format!("> {query}_"), tui::bold(tui::BOX), iw.saturating_sub(2));
                let view = a.h.saturating_sub(4);
                let top = (sel + 1).saturating_sub(view);
                for (row, item) in found.iter().enumerate().skip(top).take(view) {
                    let s = if row == *sel { tui::BOX_SEL } else { tui::BOX };
                    scr.fill(ix, iy + 2 + row - top, iw, 1, s);
                    scr.text(ix + 1, iy + 2 + row - top, item, s, iw.saturating_sub(2));
                }
            }
            Sub::Picker { h, s, v, focus, typed } => {
                let a = Self::picker_geometry(scr.w, scr.h);
                let (bx, iy, _, _) = scr.boxed(a.x, a.y, a.w, a.h, "Colour", tui::BOX);
                let gx = bx + 1;
                let at_s = (s * (GW - 1) as f32).round() as usize;
                let at_v = ((1.0 - v) * (GH - 1) as f32).round() as usize;
                for row in 0..GH {
                    for col in 0..GW {
                        let [r, g, b] = hsv_rgb(*h, col as f32 / (GW - 1) as f32, 1.0 - row as f32 / (GH - 1) as f32);
                        let mark = col == at_s && row == at_v;
                        let ink = if row < GH / 2 { Color::Black } else { Color::White };
                        scr.put(gx + col, iy + row, if mark { '+' } else { ' ' }, st(ink, Color::Rgb { r, g, b }));
                    }
                }
                let at_h = (h / 360.0 * GW as f32) as usize % GW;
                for col in 0..GW {
                    let [r, g, b] = hsv_rgb(col as f32 * 360.0 / GW as f32, 1.0, 1.0);
                    scr.put(gx + col, iy + GH + 1, if col == at_h { '|' } else { ' ' }, st(Color::Black, Color::Rgb { r, g, b }));
                }
                if let Some([r, g, b]) = parse_hex(typed) {
                    scr.fill(gx, iy + GH + 3, 8, 1, st(Color::Reset, Color::Rgb { r, g, b }));
                    scr.text(gx + 19, iy + GH + 3, &format!("{r} {g} {b}"), dim, 13);
                }
                let hs = if *focus == 2 { tui::BOX_SEL } else { tui::BOX };
                scr.text(gx + 9, iy + GH + 3, &format!(" {typed:<7} "), hs, 9);
                let help = ["arrows: shade · Tab: next", "←→: hue · Tab: next", "type a hex code · Tab: next"];
                scr.text(gx, iy + GH + 4, help[*focus as usize % 3], dim, GW);
                scr.text(gx, iy + GH + 5, "  OK  ", tui::BOX_SEL, 6);
                scr.text(gx + 8, iy + GH + 5, " Cancel ", st(Color::AnsiValue(252), Color::AnsiValue(238)), 8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_round_trip() {
        for c in [[0, 0, 0], [255, 255, 255], [12, 200, 99], [255, 0, 128]] {
            let (h, s, v) = rgb_hsv(c);
            assert_eq!(hsv_rgb(h, s, v), c);
            assert_eq!(parse_hex(&hex(c)), Some(c));
        }
        assert!(parse_hex("#12345").is_none());
    }
}
