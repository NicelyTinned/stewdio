//! Full-screen script editor with Luau syntax highlighting.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::Color;

use crate::luau::{self, Carry, Tok};
use crate::model::SERVICES;
use crate::tui::{self, st, Screen, Style};

pub enum EditorEvent {
    None,
    Exit,
    Save,
}

/// (line, column) in characters.
type Pos = (usize, usize);

struct Complete {
    items: Vec<String>,
    sel: usize,
    /// Characters already typed that the chosen item replaces.
    typed: usize,
    /// The arrows were used, so Enter accepts too.
    picked: bool,
}

enum Ask {
    Line,
    ReplaceWhat,
    ReplaceWith(String),
}

pub struct Editor {
    pub lines: Vec<String>,
    pub title: String,
    pub modified: bool,
    cy: usize,
    cx: usize,
    top: usize,
    left: usize,
    want_col: usize,
    undo: Vec<(Vec<String>, usize, usize)>,
    redo: Vec<(Vec<String>, usize, usize)>,
    /// Consecutive typing is undone in one step.
    typing: bool,
    anchor: Option<Pos>,
    clip: String,
    complete: Option<Complete>,
    ask: Option<(Ask, String)>,
    help: bool,
    /// Scroll to the cursor on the next draw (the mouse wheel moves the view without it).
    follow: bool,
    diags: Vec<luau::Diag>,
    find: Option<String>,
    last_find: String,
    crlf: bool,
    msg: String,
    view_h: usize,
    gutter: usize,
}

fn byte_idx(line: &str, ci: usize) -> usize {
    line.char_indices().nth(ci).map(|(b, _)| b).unwrap_or(line.len())
}

fn clen(line: &str) -> usize {
    line.chars().count()
}

const MEMBERS: &[(&str, &str)] = &[
    ("math", "abs acos asin atan atan2 ceil clamp cos deg exp floor fmod huge lerp log max min modf noise pi pow rad random randomseed round sign sin sqrt tan"),
    ("string", "byte char find format gmatch gsub len lower match rep reverse split sub upper pack unpack"),
    ("table", "clear clone concat create find freeze insert isfrozen maxn move pack remove sort unpack"),
    ("task", "spawn defer delay wait cancel synchronize desynchronize"),
    ("coroutine", "close create isyieldable resume running status wrap yield"),
    ("os", "clock date difftime time"),
    ("utf8", "char charpattern codepoint codes len offset graphemes"),
    ("bit32", "arshift band bnot bor bxor btest extract lrotate lshift replace rrotate rshift countlz countrz byteswap"),
    ("buffer", "create fromstring tostring len copy fill readi8 readu8 readi16 readu16 readi32 readu32 readf32 readf64 writei8 writeu8 writei16 writeu16 writei32 writeu32 writef32 writef64 readstring writestring"),
    ("vector", "create magnitude normalize cross dot angle floor ceil abs sign clamp max min zero one"),
    ("Vector3", "new zero one xAxis yAxis zAxis FromNormalId FromAxis"),
    ("Vector2", "new zero one xAxis yAxis"),
    ("CFrame", "new Angles lookAt lookAlong fromEulerAnglesXYZ fromEulerAnglesYXZ fromOrientation fromAxisAngle fromMatrix identity"),
    ("Color3", "new fromRGB fromHSV fromHex"),
    ("UDim2", "new fromScale fromOffset"),
    ("Instance", "new fromExisting"),
    ("game", "GetService Workspace PlaceId GameId JobId IsLoaded Loaded BindToClose FindService"),
    ("script", "Parent Name"),
    ("workspace", "CurrentCamera Gravity Raycast Blockcast Spherecast GetPartBoundsInBox GetPartsInPart GetServerTimeNow"),
];

const METHODS: &str = "Connect Once Wait Disconnect Fire FireServer FireClient FireAllClients Invoke InvokeServer InvokeClient \
GetService FindFirstChild FindFirstChildOfClass FindFirstChildWhichIsA FindFirstAncestor WaitForChild GetChildren \
GetDescendants IsA Clone Destroy GetAttribute SetAttribute GetAttributeChangedSignal GetPropertyChangedSignal PivotTo \
GetPivot AddTag HasTag RemoveTag";

const WORDS: &str = "and break const continue do else elseif end export false for function if in local nil not or repeat \
return then true type typeof until while print warn error assert pairs ipairs next select tostring tonumber require pcall \
xpcall game workspace script Instance Vector3 Vector2 CFrame Color3 UDim2 UDim Enum math string table os coroutine bit32 \
utf8 debug buffer vector task setmetatable getmetatable rawget rawset rawequal unpack shared tick time Random TweenInfo \
BrickColor NumberSequence ColorSequence NumberRange RaycastParams OverlapParams DateTime";

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn indent_of(line: &str) -> String {
    line.chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

fn closer(c: char) -> Option<char> {
    match c {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

/// Every identifier in the file.
fn file_words(lines: &[String], skip: Pos) -> Vec<String> {
    let mut out = Vec::new();
    for (y, line) in lines.iter().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if !is_word(chars[i]) {
                i += 1;
                continue;
            }
            let start = i;
            while i < chars.len() && is_word(chars[i]) {
                i += 1;
            }
            let typing = y == skip.0 && i == skip.1;
            if !typing && !chars[start].is_ascii_digit() && i - start > 1 {
                out.push(chars[start..i].iter().collect());
            }
        }
    }
    out
}

pub fn tok_style(t: Tok) -> Style {
    let fg = |n| st(Color::AnsiValue(n), Color::Reset);
    match t {
        Tok::Plain => tui::NORMAL,
        Tok::Keyword => fg(176),
        Tok::Builtin => fg(80),
        Tok::Str => fg(114),
        Tok::Number => fg(215),
        Tok::Comment => fg(243),
        Tok::Op => fg(110),
    }
}

impl Editor {
    pub fn new(title: &str, src: &str) -> Editor {
        let crlf = src.contains("\r\n");
        let norm = src.replace("\r\n", "\n");
        let mut lines: Vec<String> = norm.split('\n').map(|l| l.to_string()).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        let diags = luau::diagnostics(&lines);
        Editor {
            lines,
            title: title.to_string(),
            modified: false,
            cy: 0,
            cx: 0,
            top: 0,
            left: 0,
            want_col: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            anchor: None,
            clip: String::new(),
            complete: None,
            ask: None,
            help: false,
            follow: true,
            diags,
            find: None,
            last_find: String::new(),
            crlf,
            msg: String::new(),
            view_h: 10,
            gutter: 5,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join(if self.crlf { "\r\n" } else { "\n" })
    }

    pub fn mark_saved(&mut self) {
        self.modified = false;
        self.msg = "Applied to the instance (Ctrl+S in the explorer writes it to disk)".to_string();
    }

    fn snapshot(&mut self) {
        self.redo.clear();
        self.undo.push((self.lines.clone(), self.cy, self.cx));
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
    }

    fn changed(&mut self) {
        self.modified = true;
        self.diags = luau::diagnostics(&self.lines);
    }

    fn clamp(&mut self) {
        if self.cy >= self.lines.len() {
            self.cy = self.lines.len() - 1;
        }
        let l = clen(&self.lines[self.cy]);
        if self.cx > l {
            self.cx = l;
        }
    }

    fn insert_str(&mut self, s: &str) {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        for ch in s.chars() {
            if ch == '\n' {
                let b = byte_idx(&self.lines[self.cy], self.cx);
                let rest = self.lines[self.cy].split_off(b);
                self.lines.insert(self.cy + 1, rest);
                self.cy += 1;
                self.cx = 0;
            } else {
                let b = byte_idx(&self.lines[self.cy], self.cx);
                self.lines[self.cy].insert(b, ch);
                self.cx += 1;
            }
        }
        self.want_col = self.cx;
    }

    /// The token kind of every character on line `y`.
    fn tokens(&self, y: usize) -> Vec<Tok> {
        let mut carry = Carry::None;
        let mut toks = Vec::new();
        for line in &self.lines[..=y] {
            let chars: Vec<char> = line.chars().collect();
            (toks, carry) = luau::lex_line(&chars, carry);
        }
        toks
    }

    /// Enter: indent, and close the block or bracket that was just opened.
    fn newline(&mut self) {
        let toks = self.tokens(self.cy);
        let line: Vec<char> = self.lines[self.cy].chars().collect();
        let before: String = line[..self.cx].iter().collect();
        let rest: String = line[self.cx..].iter().collect();
        // the code before the cursor, without comments
        let code: String = line[..self.cx].iter().zip(&toks).filter(|(_, t)| **t != Tok::Comment).map(|(c, _)| *c).collect();
        let code = code.trim_end();
        let indent = indent_of(&before);
        let inner = format!("{indent}\t");

        let opened = luau::analyze(&[code.to_string()]).0;
        let finished = match opened.last().map(|b| b.0) {
            Some("function") => code.ends_with(')') || code.contains("):"),
            Some("if") => code.ends_with("then"),
            Some("do") => code.ends_with("do"),
            Some("repeat") => code.ends_with("repeat"),
            _ => false,
        };
        let last = code.chars().last();
        let deeper = finished
            || ["then", "else", "do", "repeat"].iter().any(|w| code.ends_with(w))
            || last.and_then(closer).is_some();

        let tail = rest.trim();
        let only_closers = tail.chars().all(|c| ")]},;".contains(c));
        let split_pair = last.and_then(closer).is_some_and(|c| tail.starts_with(c));
        let mut close = None;
        if split_pair {
            close = Some(format!("{indent}{tail}"));
        } else if finished && only_closers && !luau::analyze(&self.lines).0.is_empty() {
            let word = if opened.last().is_some_and(|b| b.0 == "repeat") { "until " } else { "end" };
            let mut suffix = tail.to_string();
            if suffix.is_empty() {
                // brackets still open on this line, such as `Connect(function()`
                let mut stack = Vec::new();
                for (c, t) in line[..self.cx].iter().zip(&toks) {
                    if *t == Tok::Str || *t == Tok::Comment {
                        continue;
                    }
                    if let Some(end) = closer(*c) {
                        stack.push(end);
                    } else if ")]}".contains(*c) {
                        stack.pop();
                    }
                }
                suffix = stack.into_iter().rev().collect();
            }
            close = Some(format!("{indent}{word}{suffix}"));
        }

        let next_indent = if deeper { inner } else { indent };
        let col = clen(&next_indent);
        self.lines[self.cy] = before;
        match close {
            Some(end) => {
                self.lines.insert(self.cy + 1, next_indent);
                self.lines.insert(self.cy + 2, end);
            }
            None => self.lines.insert(self.cy + 1, format!("{next_indent}{}", rest.trim_start())),
        }
        self.cy += 1;
        self.cx = col;
        self.want_col = col;
    }

    /// Type one character, pairing brackets and quotes and lining up `end`, `else` and `until`.
    fn type_char(&mut self, c: char) {
        let toks = self.tokens(self.cy);
        let line: Vec<char> = self.lines[self.cy].chars().collect();
        let next = line.get(self.cx).copied();
        let prev = self.cx.checked_sub(1).and_then(|i| line.get(i).copied());
        let in_text = self.cx > 0 && matches!(toks.get(self.cx - 1), Some(Tok::Str | Tok::Comment));
        if next == Some(c) && ")]}\"'`".contains(c) {
            self.cx += 1;
            self.want_col = self.cx;
            return;
        }
        let free = next.map_or(true, |n| n.is_whitespace() || ")]},;".contains(n));
        let pair = match c {
            '"' | '\'' | '`' => (!prev.is_some_and(is_word)).then_some(c),
            _ => closer(c),
        };
        self.insert_str(&c.to_string());
        if let Some(end) = pair.filter(|_| free && !in_text) {
            self.insert_str(&end.to_string());
            self.cx -= 1;
            self.want_col = self.cx;
        }
        let word = self.lines[self.cy].trim().to_string();
        if matches!(word.as_str(), "end" | "else" | "elseif" | "until") && self.cx == clen(&self.lines[self.cy]) {
            if let Some(&(_, at)) = luau::analyze(&self.lines[..self.cy]).0.last() {
                let indent = indent_of(&self.lines[at]);
                self.cx = clen(&indent) + word.len();
                self.lines[self.cy] = format!("{indent}{word}");
                self.want_col = self.cx;
            }
        }
    }

    fn backspace(&mut self) {
        if self.cx > 0 {
            let line: Vec<char> = self.lines[self.cy].chars().collect();
            let prev = line[self.cx - 1];
            let next = line.get(self.cx).copied();
            let empty_pair = next.is_some() && (closer(prev) == next || "\"'`".contains(prev) && next == Some(prev));
            let b = byte_idx(&self.lines[self.cy], self.cx - 1);
            self.lines[self.cy].remove(b);
            if empty_pair {
                self.lines[self.cy].remove(b);
            }
            self.cx -= 1;
        } else if self.cy > 0 {
            let cur = self.lines.remove(self.cy);
            self.cy -= 1;
            self.cx = clen(&self.lines[self.cy]);
            self.lines[self.cy].push_str(&cur);
        }
        self.want_col = self.cx;
    }

    // ------------------------------------------------------------ selection

    fn selection(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor?;
        let b = (self.cy, self.cx);
        (a != b).then(|| if a < b { (a, b) } else { (b, a) })
    }

    fn selected_text(&self) -> Option<String> {
        let ((ay, ax), (by, bx)) = self.selection()?;
        let mut out = String::new();
        for y in ay..=by {
            let line = &self.lines[y];
            let from = if y == ay { byte_idx(line, ax) } else { 0 };
            let to = if y == by { byte_idx(line, bx) } else { line.len() };
            out.push_str(&line[from..to]);
            if y != by {
                out.push('\n');
            }
        }
        Some(out)
    }

    fn delete_selection(&mut self) -> bool {
        let Some(((ay, ax), (by, bx))) = self.selection() else {
            self.anchor = None;
            return false;
        };
        let tail = self.lines[by][byte_idx(&self.lines[by], bx)..].to_string();
        let keep = byte_idx(&self.lines[ay], ax);
        self.lines[ay].truncate(keep);
        self.lines[ay].push_str(&tail);
        self.lines.drain(ay + 1..=by);
        self.cy = ay;
        self.cx = ax;
        self.want_col = ax;
        self.anchor = None;
        true
    }

    /// The lines touched by the selection, or just the current one.
    fn line_range(&self) -> (usize, usize) {
        match self.selection() {
            Some(((a, _), (b, bx))) => (a, if bx == 0 && b > a { b - 1 } else { b }),
            None => (self.cy, self.cy),
        }
    }

    fn indent_lines(&mut self, out: bool) {
        let (a, b) = self.line_range();
        for y in a..=b {
            if !out {
                self.lines[y].insert(0, '\t');
            } else if self.lines[y].starts_with('\t') {
                self.lines[y].remove(0);
            } else {
                let n = self.lines[y].chars().take(4).take_while(|c| *c == ' ').count();
                self.lines[y].drain(..n);
            }
        }
        self.cx = if out { self.cx.saturating_sub(1) } else { self.cx + 1 };
        if let Some((ay, ax)) = self.anchor {
            self.anchor = Some((ay, ax.min(clen(&self.lines[ay]))));
        }
        self.clamp();
    }

    fn toggle_comment(&mut self) {
        let (a, b) = self.line_range();
        let all = self.lines[a..=b].iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with("--"));
        for y in a..=b {
            let at = indent_of(&self.lines[y]).len();
            if all {
                if self.lines[y][at..].starts_with("--") {
                    let n = if self.lines[y][at..].starts_with("-- ") { 3 } else { 2 };
                    self.lines[y].drain(at..at + n);
                }
            } else if !self.lines[y].trim().is_empty() {
                self.lines[y].insert_str(at, "-- ");
            }
        }
        self.anchor = None;
        self.clamp();
    }

    fn move_lines(&mut self, down: bool) {
        let (a, b) = self.line_range();
        if (down && b + 1 >= self.lines.len()) || (!down && a == 0) {
            return;
        }
        if down {
            let l = self.lines.remove(b + 1);
            self.lines.insert(a, l);
            self.cy += 1;
            self.anchor = self.anchor.map(|(y, x)| (y + 1, x));
        } else {
            let l = self.lines.remove(a - 1);
            self.lines.insert(b, l);
            self.cy -= 1;
            self.anchor = self.anchor.map(|(y, x)| (y.saturating_sub(1), x));
        }
    }

    // ------------------------------------------------------------ autocomplete

    /// Work out what could be typed next; `forced` also offers a list with nothing typed.
    fn suggest(&mut self, forced: bool) {
        self.complete = None;
        let toks = self.tokens(self.cy);
        let line: Vec<char> = self.lines[self.cy].chars().collect();
        let mut start = self.cx;
        while start > 0 && is_word(line[start - 1]) {
            start -= 1;
        }
        let prefix: String = line[start..self.cx].iter().collect();
        let before: String = line[..start].iter().collect();
        let service = before.ends_with("GetService(\"") || before.ends_with("GetService('");
        if !service {
            if self.cx > 0 && matches!(toks.get(self.cx - 1), Some(Tok::Str | Tok::Comment)) {
                return;
            }
            if prefix.starts_with(|c: char| c.is_ascii_digit()) {
                return;
            }
        }
        let method = before.ends_with(':') && !before.ends_with("::");
        let member = before.ends_with('.') && !before.ends_with("..");
        if prefix.is_empty() && !forced && !service && !method && !member {
            return;
        }
        // finished keywords must leave Enter alone
        if !forced && ["do", "then", "end", "else", "in", "or", "if"].contains(&prefix.as_str()) {
            return;
        }
        let mut pool: Vec<String> = Vec::new();
        if service {
            pool.extend(SERVICES.iter().map(|s| s.to_string()));
        } else if method {
            pool.extend(METHODS.split_whitespace().map(str::to_string));
            pool.extend(file_words(&self.lines, (self.cy, self.cx)));
        } else if member {
            let head = &before[..before.len() - 1];
            let base = head.rsplit(|c: char| !is_word(c)).next().unwrap_or("");
            match MEMBERS.iter().find(|m| m.0 == base) {
                Some(m) => pool.extend(m.1.split_whitespace().map(str::to_string)),
                None => pool.extend(file_words(&self.lines, (self.cy, self.cx))),
            }
        } else {
            pool.extend(file_words(&self.lines, (self.cy, self.cx)));
            pool.extend(WORDS.split_whitespace().map(str::to_string));
        }
        let low = prefix.to_lowercase();
        pool.retain(|w| w.to_lowercase().starts_with(&low) && *w != prefix);
        pool.sort_by_key(|w| (!w.starts_with(&prefix), w.len(), w.clone()));
        pool.dedup();
        pool.truncate(50);
        if !pool.is_empty() {
            self.complete = Some(Complete { items: pool, sel: 0, typed: prefix.chars().count(), picked: false });
        }
    }

    fn accept(&mut self, c: Complete) {
        let Some(item) = c.items.get(c.sel) else { return };
        self.snapshot();
        let from = byte_idx(&self.lines[self.cy], self.cx - c.typed);
        let to = byte_idx(&self.lines[self.cy], self.cx);
        self.lines[self.cy].replace_range(from..to, item);
        self.cx = self.cx - c.typed + clen(item);
        self.want_col = self.cx;
        self.changed();
    }

    // ------------------------------------------------------------ prompts

    fn answer(&mut self, ask: Ask, text: String) {
        match ask {
            Ask::Line => match text.trim().parse::<usize>() {
                Ok(n) => {
                    self.cy = n.saturating_sub(1).min(self.lines.len() - 1);
                    self.cx = 0;
                    self.want_col = 0;
                    self.anchor = None;
                }
                Err(_) => self.msg = "Not a line number".to_string(),
            },
            Ask::ReplaceWhat => {
                if !text.is_empty() {
                    self.ask = Some((Ask::ReplaceWith(text), String::new()));
                }
            }
            Ask::ReplaceWith(what) => {
                let count: usize = self.lines.iter().map(|l| l.matches(&what).count()).sum();
                if count > 0 {
                    self.snapshot();
                    for line in &mut self.lines {
                        *line = line.replace(&what, &text);
                    }
                    self.anchor = None;
                    self.clamp();
                    self.changed();
                }
                self.msg = format!("Replaced {count} occurrence(s)");
            }
        }
    }

    fn move_vert(&mut self, d: isize) {
        let ny = (self.cy as isize + d).clamp(0, self.lines.len() as isize - 1) as usize;
        self.cy = ny;
        self.cx = self.want_col.min(clen(&self.lines[ny]));
    }

    fn word_left(&mut self) {
        if self.cx == 0 {
            if self.cy > 0 {
                self.cy -= 1;
                self.cx = clen(&self.lines[self.cy]);
            }
            return;
        }
        let chars: Vec<char> = self.lines[self.cy].chars().collect();
        let mut i = self.cx;
        while i > 0 && !chars[i - 1].is_alphanumeric() && chars[i - 1] != '_' {
            i -= 1;
        }
        while i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_') {
            i -= 1;
        }
        self.cx = i;
    }

    fn word_right(&mut self) {
        let chars: Vec<char> = self.lines[self.cy].chars().collect();
        if self.cx >= chars.len() {
            if self.cy + 1 < self.lines.len() {
                self.cy += 1;
                self.cx = 0;
            }
            return;
        }
        let mut i = self.cx;
        while i < chars.len() && !(chars[i].is_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
            i += 1;
        }
        self.cx = i;
    }

    fn find_next(&mut self) {
        if self.last_find.is_empty() {
            return;
        }
        let needle = self.last_find.clone();
        let total = self.lines.len();
        for off in 0..=total {
            let y = (self.cy + off) % total;
            let line = &self.lines[y];
            let start_c = if off == 0 { self.cx + 1 } else { 0 };
            let sb = byte_idx(line, start_c.min(clen(line)));
            if let Some(pos) = line[sb..].find(&needle) {
                let cb = sb + pos;
                self.cy = y;
                self.cx = line[..cb].chars().count();
                self.want_col = self.cx;
                self.msg = format!("Found '{needle}'");
                return;
            }
        }
        self.msg = format!("'{needle}' not found");
    }

    pub fn on_paste(&mut self, s: &str) {
        if let Some(f) = &mut self.find {
            f.push_str(&s.replace('\n', ""));
            return;
        }
        if let Some((_, text)) = &mut self.ask {
            text.extend(s.chars().filter(|c| !c.is_control()));
            return;
        }
        self.typing = false;
        self.complete = None;
        self.follow = true;
        self.snapshot();
        self.delete_selection();
        self.insert_str(s);
        self.changed();
    }

    pub fn on_key(&mut self, k: KeyEvent) -> EditorEvent {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.find.is_some() {
            match k.code {
                KeyCode::Esc => self.find = None,
                KeyCode::Enter => {
                    if let Some(f) = self.find.take() {
                        if !f.is_empty() {
                            self.last_find = f;
                        }
                    }
                    self.find_next();
                }
                KeyCode::Backspace => {
                    if let Some(f) = &mut self.find {
                        f.pop();
                    }
                }
                KeyCode::Char(c) if !ctrl => {
                    if let Some(f) = &mut self.find {
                        f.push(c);
                    }
                }
                _ => {}
            }
            return EditorEvent::None;
        }
        self.follow = true;
        if self.help {
            self.help = false;
            return EditorEvent::None;
        }
        if let Some((ask, mut text)) = self.ask.take() {
            match k.code {
                KeyCode::Esc => return EditorEvent::None,
                KeyCode::Enter => {
                    self.answer(ask, text);
                    return EditorEvent::None;
                }
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(c) if !ctrl => text.push(c),
                _ => {}
            }
            self.ask = Some((ask, text));
            return EditorEvent::None;
        }
        self.msg.clear();
        // a click leaves an empty selection behind; typing must not grow it
        if self.anchor == Some((self.cy, self.cx)) {
            self.anchor = None;
        }
        let shift = k.modifiers.contains(KeyModifiers::SHIFT);
        let alt = k.modifiers.contains(KeyModifiers::ALT);

        // the suggestion list takes the keys that drive it
        let mut had_list = false;
        if let Some(mut c) = self.complete.take() {
            had_list = true;
            let n = c.items.len();
            match k.code {
                KeyCode::Esc => return EditorEvent::None,
                KeyCode::Up | KeyCode::Down => {
                    c.sel = (c.sel + if k.code == KeyCode::Up { n - 1 } else { 1 }) % n;
                    c.picked = true;
                    self.complete = Some(c);
                    return EditorEvent::None;
                }
                KeyCode::Tab => {
                    self.accept(c);
                    return EditorEvent::None;
                }
                KeyCode::Enter if c.picked => {
                    self.accept(c);
                    return EditorEvent::None;
                }
                _ => {}
            }
        }

        let typed = matches!(k.code, KeyCode::Char(_)) && !ctrl && !alt;
        if !typed {
            self.typing = false;
        }
        // Shift + a movement key extends the selection; a plain one drops it.
        if matches!(k.code, KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown) && !alt {
            if !shift {
                self.anchor = None;
            } else if self.anchor.is_none() {
                self.anchor = Some((self.cy, self.cx));
            }
        }

        match (k.code, ctrl) {
            (KeyCode::Char('x'), true) => return EditorEvent::Exit,
            (KeyCode::Char('s'), true) => return EditorEvent::Save,
            (KeyCode::Char('z'), true) => {
                if let Some((l, y, x)) = self.undo.pop() {
                    self.redo.push((std::mem::replace(&mut self.lines, l), self.cy, self.cx));
                    self.cy = y;
                    self.cx = x;
                    self.anchor = None;
                    self.changed();
                }
            }
            (KeyCode::Char('y'), true) => {
                if let Some((l, y, x)) = self.redo.pop() {
                    self.undo.push((std::mem::replace(&mut self.lines, l), self.cy, self.cx));
                    self.cy = y;
                    self.cx = x;
                    self.anchor = None;
                    self.changed();
                }
            }
            (KeyCode::Char('a'), true) => {
                self.anchor = Some((0, 0));
                self.cy = self.lines.len() - 1;
                self.cx = clen(&self.lines[self.cy]);
            }
            (KeyCode::Char('c'), true) => {
                self.clip = self.selected_text().unwrap_or_else(|| format!("{}\n", self.lines[self.cy]));
                self.msg = "Copied".to_string();
            }
            (KeyCode::Char('u'), true) => {
                self.snapshot();
                match self.selected_text() {
                    Some(t) => {
                        self.clip = t;
                        self.delete_selection();
                    }
                    None => {
                        self.clip = format!("{}\n", self.lines.remove(self.cy));
                        if self.lines.is_empty() {
                            self.lines.push(String::new());
                        }
                        self.clamp();
                    }
                }
                self.changed();
            }
            (KeyCode::Char('v'), true) => {
                if !self.clip.is_empty() {
                    self.snapshot();
                    self.delete_selection();
                    let clip = self.clip.clone();
                    self.insert_str(&clip);
                    self.changed();
                }
            }
            (KeyCode::Char('f'), true) => self.find = Some(String::new()),
            (KeyCode::Char('r'), true) => self.ask = Some((Ask::ReplaceWhat, String::new())),
            (KeyCode::Char('g'), true) => self.ask = Some((Ask::Line, String::new())),
            (KeyCode::F(3), _) => {
                self.anchor = None;
                self.find_next();
            }
            (KeyCode::F(1), _) => self.help = true,
            // terminals send Ctrl+/ as Ctrl+_ or Ctrl+7
            (KeyCode::Char('/' | '_' | '7'), true) => {
                self.snapshot();
                self.toggle_comment();
                self.changed();
            }
            (KeyCode::Char(' '), true) | (KeyCode::Null, _) => self.suggest(true),
            (KeyCode::Char('k'), true) => {
                self.snapshot();
                self.anchor = None;
                if self.lines.len() > 1 {
                    self.lines.remove(self.cy);
                } else {
                    self.lines[0].clear();
                }
                self.clamp();
                self.changed();
            }
            (KeyCode::Char('d'), true) => {
                self.snapshot();
                self.anchor = None;
                let l = self.lines[self.cy].clone();
                self.lines.insert(self.cy + 1, l);
                self.cy += 1;
                self.changed();
            }
            (KeyCode::Up | KeyCode::Down, _) if alt => {
                self.snapshot();
                self.move_lines(k.code == KeyCode::Down);
                self.changed();
            }
            (KeyCode::Left, true) => self.word_left(),
            (KeyCode::Right, true) => self.word_right(),
            (KeyCode::Up, _) => self.move_vert(-1),
            (KeyCode::Down, _) => self.move_vert(1),
            (KeyCode::PageUp, _) => self.move_vert(-(self.view_h as isize)),
            (KeyCode::PageDown, _) => self.move_vert(self.view_h as isize),
            (KeyCode::Left, _) => {
                if self.cx > 0 {
                    self.cx -= 1;
                } else if self.cy > 0 {
                    self.cy -= 1;
                    self.cx = clen(&self.lines[self.cy]);
                }
                self.want_col = self.cx;
            }
            (KeyCode::Right, _) => {
                if self.cx < clen(&self.lines[self.cy]) {
                    self.cx += 1;
                } else if self.cy + 1 < self.lines.len() {
                    self.cy += 1;
                    self.cx = 0;
                }
                self.want_col = self.cx;
            }
            (KeyCode::Home, _) => {
                let first = self.lines[self.cy].chars().take_while(|c| c.is_whitespace()).count();
                self.cx = if self.cx == first { 0 } else { first };
                self.want_col = self.cx;
            }
            (KeyCode::End, _) => {
                self.cx = clen(&self.lines[self.cy]);
                self.want_col = self.cx;
            }
            (KeyCode::Enter, _) => {
                self.snapshot();
                self.delete_selection();
                self.newline();
                self.changed();
            }
            (KeyCode::BackTab, _) => {
                self.snapshot();
                self.indent_lines(true);
                self.changed();
            }
            (KeyCode::Tab, _) => {
                self.snapshot();
                if self.selection().is_some() {
                    self.indent_lines(false);
                } else {
                    self.insert_str("\t");
                }
                self.changed();
            }
            (KeyCode::Backspace, _) => {
                self.snapshot();
                if !self.delete_selection() {
                    self.backspace();
                }
                self.changed();
                if had_list {
                    self.suggest(false);
                }
            }
            (KeyCode::Delete, _) => {
                self.snapshot();
                if self.delete_selection() {
                } else if self.cx < clen(&self.lines[self.cy]) {
                    let b = byte_idx(&self.lines[self.cy], self.cx);
                    self.lines[self.cy].remove(b);
                } else if self.cy + 1 < self.lines.len() {
                    let next = self.lines.remove(self.cy + 1);
                    self.lines[self.cy].push_str(&next);
                }
                self.changed();
            }
            (KeyCode::Char(c), false) => {
                if !self.typing || c == ' ' || self.selection().is_some() {
                    self.snapshot();
                } else {
                    self.redo.clear();
                }
                self.typing = true;
                self.delete_selection();
                self.type_char(c);
                self.changed();
                self.suggest(false);
            }
            _ => {}
        }
        EditorEvent::None
    }

    fn display_starts(line: &str) -> (Vec<usize>, usize) {
        let mut starts = Vec::new();
        let mut col = 0;
        for ch in line.chars() {
            starts.push(col);
            if ch == '\t' {
                col += 4 - col % 4;
            } else {
                col += 1;
            }
        }
        (starts, col)
    }

    /// The text position under a screen cell, if it is inside the text area.
    fn pos_at(&self, x: usize, y: usize) -> Option<Pos> {
        if y < 1 || y > self.view_h || x < self.gutter {
            return None;
        }
        let ly = (self.top + y - 1).min(self.lines.len() - 1);
        let dcol = x - self.gutter + self.left;
        let (starts, _) = Self::display_starts(&self.lines[ly]);
        let ci = starts.iter().position(|s| *s >= dcol).unwrap_or(starts.len());
        Some((ly, ci))
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        match m.kind {
            MouseEventKind::ScrollUp => {
                self.follow = false;
                self.top = self.top.saturating_sub(3);
            }
            MouseEventKind::ScrollDown => {
                self.follow = false;
                self.top = (self.top + 3).min(self.lines.len().saturating_sub(1));
            }
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((y, x)) = self.pos_at(m.column as usize, m.row as usize) {
                    if matches!(m.kind, MouseEventKind::Down(_)) {
                        self.anchor = Some((y, x));
                    }
                    self.cy = y;
                    self.cx = x;
                    self.want_col = x;
                    self.follow = true;
                    self.typing = false;
                    self.complete = None;
                }
            }
            _ => {}
        }
    }

    pub fn draw(&mut self, scr: &mut Screen) {
        let (w, h) = (scr.w, scr.h);
        if w < 20 || h < 6 {
            scr.text(0, 0, "Terminal too small", tui::NORMAL, w);
            return;
        }
        self.view_h = h - 3;
        self.gutter = (self.lines.len().to_string().len() + 2).max(4);
        let text_w = w.saturating_sub(self.gutter);
        // keep cursor in view
        if self.follow && self.cy < self.top {
            self.top = self.cy;
        }
        if self.follow && self.cy >= self.top + self.view_h {
            self.top = self.cy + 1 - self.view_h;
        }
        let (starts, _) = Self::display_starts(&self.lines[self.cy]);
        let cursor_col = starts.get(self.cx).copied().unwrap_or_else(|| Self::display_starts(&self.lines[self.cy]).1);
        if cursor_col < self.left {
            self.left = cursor_col;
        }
        if cursor_col >= self.left + text_w {
            self.left = cursor_col + 1 - text_w;
        }

        scr.fill(0, 0, w, 1, tui::BAR);
        let x = scr.text(0, 0, " ƒ Script ", tui::bold(tui::BOX_SEL), w);
        let x = x + 1 + scr.text(x + 1, 0, &self.title, tui::bold(tui::BAR), w.saturating_sub(x + 1));
        if self.modified {
            scr.text(x, 0, " ● modified", st(Color::AnsiValue(221), tui::BAR.bg), w.saturating_sub(x));
        }

        let mut carry = Carry::None;
        let end = (self.top + self.view_h).min(self.lines.len());
        let selection = self.selection();
        for ly in 0..end {
            let chars: Vec<char> = self.lines[ly].chars().collect();
            let (toks, next) = luau::lex_line(&chars, carry);
            carry = next;
            if ly < self.top {
                continue;
            }
            let y = 1 + ly - self.top;
            let line_bg = if ly == self.cy { Color::AnsiValue(236) } else { Color::Reset };
            scr.fill(0, y, w, 1, st(Color::Reset, line_bg));
            let num_style = st(Color::AnsiValue(if ly == self.cy { 221 } else { 240 }), line_bg);
            let has_diag = self.diags.iter().any(|d| d.line == ly);
            let num = format!("{:>w$} ", ly + 1, w = self.gutter - 1);
            scr.text(0, y, &num, num_style, self.gutter);
            if has_diag {
                scr.put(0, y, '!', st(Color::Red, Color::Reset));
            }
            let mut col = 0usize;
            for (i, ch) in chars.iter().enumerate() {
                let picked = selection.is_some_and(|(a, b)| (ly, i) >= a && (ly, i) < b);
                let bg = if picked { Color::AnsiValue(24) } else { line_bg };
                let s = Style { bg, ..tok_style(toks[i]) };
                let width = if *ch == '\t' { 4 - col % 4 } else { 1 };
                for k in 0..width {
                    let dc = col + k;
                    if dc >= self.left && dc - self.left < text_w {
                        let c = if *ch == '\t' { ' ' } else { *ch };
                        scr.put(self.gutter + dc - self.left, y, c, s);
                    }
                }
                col += width;
            }
        }
        // cursor
        let cy_screen = (1 + self.cy).saturating_sub(self.top);
        let cx_screen = self.gutter + cursor_col - self.left;
        let under = self.lines[self.cy].chars().nth(self.cx).filter(|c| *c != '\t').unwrap_or(' ');
        let visible = self.cy >= self.top && self.cy < self.top + self.view_h;
        if visible {
            scr.put(cx_screen, cy_screen, under, st(Color::Black, Color::White));
        }
        if let Some(c) = self.complete.as_ref().filter(|_| visible) {
            let wide = c.items.iter().map(|i| clen(i)).max().unwrap_or(0).max(10) + 2;
            let below = self.view_h.saturating_sub(cy_screen);
            let above = cy_screen - 1;
            let rows = c.items.len().min(8).min(below.max(above));
            let y0 = if rows <= below { cy_screen + 1 } else { cy_screen - rows };
            let x0 = cx_screen.saturating_sub(c.typed).min(w.saturating_sub(wide));
            let first = (c.sel + 1).saturating_sub(rows);
            for (row, item) in c.items.iter().skip(first).take(rows).enumerate() {
                let s = if first + row == c.sel { tui::BOX_SEL } else { tui::BOX };
                scr.fill(x0, y0 + row, wide.min(w), 1, s);
                scr.text(x0 + 1, y0 + row, item, s, wide.saturating_sub(1));
            }
        }

        // diagnostics + status
        let diag = match self.diags.first() {
            Some(d) => format!(" ! line {}: {}", d.line + 1, d.msg),
            None => " No problems found".to_string(),
        };
        let dstyle = if self.diags.is_empty() { tui::DIM } else { st(Color::Yellow, Color::Reset) };
        scr.fill(0, h - 2, w, 1, dstyle);
        scr.text(0, h - 2, &diag, dstyle, w);
        scr.fill(0, h - 1, w, 1, tui::BAR);
        let help = if let Some((ask, text)) = &self.ask {
            let label = match ask {
                Ask::Line => "Go to line",
                Ask::ReplaceWhat => "Replace",
                Ask::ReplaceWith(_) => "With",
            };
            format!(" {label}: {text}_   (Enter = ok, Esc = cancel)")
        } else if let Some(f) = &self.find {
            format!(" Find: {f}_   (Enter = search, Esc = cancel)")
        } else if !self.msg.is_empty() {
            format!(" {}", self.msg)
        } else {
            " F1 help  Ctrl+X exit  Ctrl+S apply  Ctrl+Z undo  Ctrl+F find".to_string()
        };
        scr.text(0, h - 1, &help, tui::BAR, w);
        let pos = format!("Ln {}, Col {} ", self.cy + 1, self.cx + 1);
        if w > pos.len() + help.chars().count() {
            scr.text(w - pos.len(), h - 1, &pos, tui::BAR, pos.len());
        }
        if self.help {
            const KEYS: &[&str] = &[
                "Tab          accept suggestion / indent",
                "Ctrl+Space   show suggestions",
                "Shift+arrows select (or drag)",
                "Ctrl+A C U V select all, copy, cut, paste",
                "Ctrl+Z / Y   undo, redo",
                "Ctrl+/       comment lines",
                "Shift+Tab    outdent",
                "Alt+Up/Down  move lines",
                "Ctrl+D / K   duplicate / delete line",
                "Ctrl+F, F3   find, find next",
                "Ctrl+R       replace all",
                "Ctrl+G       go to line",
                "Ctrl+S / X   apply / exit",
            ];
            let bw = 46.min(w);
            let bh = (KEYS.len() + 2).min(h);
            let (ix, iy, iw, ih) = scr.boxed((w - bw) / 2, (h - bh) / 2, bw, bh, "Keys · any key closes", tui::BOX);
            for (i, line) in KEYS.iter().take(ih).enumerate() {
                scr.text(ix + 1, iy + i, line, tui::BOX, iw.saturating_sub(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Editor {
        let mut e = Editor::new("t", "");
        for c in text.chars() {
            if c == '\n' {
                e.newline();
            } else {
                e.type_char(c);
            }
        }
        e
    }

    #[test]
    fn enter_closes_blocks() {
        assert_eq!(typed("if x then\n").lines, ["if x then", "\t", "end"]);
        assert_eq!(typed("a:Connect(function()\n").lines, ["a:Connect(function()", "\t", "end)"]);
        assert_eq!(typed("repeat\n").lines, ["repeat", "\t", "until "]);
        assert_eq!(typed("local t = {\n").lines, ["local t = {", "\t", "}"]);
    }

    #[test]
    fn end_lines_up_with_its_block() {
        let mut e = Editor::new("t", "do\n\t");
        e.cy = 1;
        e.cx = 1;
        for c in "end".chars() {
            e.type_char(c);
        }
        assert_eq!(e.lines, ["do", "end"]);
    }

    #[test]
    fn suggests_members() {
        let mut e = typed("math.fl");
        e.suggest(false);
        assert_eq!(e.complete.map(|c| c.items), Some(vec!["floor".to_string()]));
    }
}
