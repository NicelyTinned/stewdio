//! Explorer rendering, layout, mouse, live filter and command palette.
use super::*;
use super::tools::Tool;
use crate::luau::{self, Carry};

/// A screen rectangle, including its border.
#[derive(Clone, Copy, Default)]
pub struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    fn inner_h(&self) -> usize {
        self.h.saturating_sub(2)
    }
    fn contains(&self, x: usize, y: usize) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

pub struct Layout {
    tree: Rect,
    props: Rect,
    preview: Rect,
}

/// Side by side on wide terminals, stacked on narrow ones; scripts get a source preview.
pub fn layout(w: usize, h: usize, script: bool) -> Layout {
    // title, menu bar, panels, footer
    let body = h.saturating_sub(3);
    let (tree, mut right) = if w >= 90 {
        let tw = (w * 42 / 100).clamp(36, 64);
        (Rect { x: 0, y: 2, w: tw, h: body }, Rect { x: tw, y: 2, w: w - tw, h: body })
    } else {
        let th = body * 55 / 100;
        (Rect { x: 0, y: 2, w, h: th }, Rect { x: 0, y: 2 + th, w, h: body - th })
    };
    let mut preview = Rect::default();
    if script && right.h >= 18 {
        let ph = right.h * 45 / 100;
        preview = Rect { x: right.x, y: right.y + right.h - ph, w: right.w, h: ph };
        right.h -= ph;
    }
    Layout { tree, props: right, preview }
}

/// Case-insensitive subsequence match; returns the matched character positions.
pub fn fuzzy(needle: &str, hay: &str) -> Option<Vec<usize>> {
    let mut want = needle.chars().map(|c| c.to_ascii_lowercase()).peekable();
    let mut hits = Vec::new();
    for (i, c) in hay.chars().enumerate() {
        if want.peek() == Some(&c.to_ascii_lowercase()) {
            want.next();
            hits.push(i);
        }
    }
    want.peek().is_none().then_some(hits)
}

/// `text` matches names; `:Part` matches class names.
fn matches(query: &str, name: &str, class: &str) -> bool {
    match query.strip_prefix(':') {
        Some(c) => fuzzy(c, class).is_some(),
        None => fuzzy(query, name).is_some(),
    }
}

/// Rows for matching instances plus the ancestors needed to show where they are.
pub fn filtered_rows(list: &[Instance], query: &str, path: &mut Vec<usize>, depth: usize, rows: &mut Vec<Row>) -> bool {
    let mut any = false;
    for (i, inst) in list.iter().enumerate() {
        path.push(i);
        let at = rows.len();
        rows.push(Row {
            path: path.clone(),
            depth,
            has_children: !inst.children.is_empty(),
            open: true,
            id: inst.id.clone(),
            name: inst.name.clone(),
            class: inst.class.clone(),
        });
        let below = filtered_rows(&inst.children, query, path, depth + 1, rows);
        if below || matches(query, &inst.name, &inst.class) {
            any = true;
        } else {
            rows.truncate(at);
        }
        path.pop();
    }
    any
}

// ----------------------------------------------------------------- palette

#[derive(Clone, Copy)]
pub enum Cmd {
    Act(Action),
    Save,
    Undo,
    Redo,
    Filter,
    ExpandAll,
    CollapseAll,
    Reload,
    Help,
    Quit,
    FindNext,
    Palette,
    Menu,
    /// Ask for any stewdio command line.
    Prompt,
    Tool(Tool),
}

const COMMANDS: &[(&str, &str, Cmd)] = &[
    ("Save project", "Ctrl+S", Cmd::Save),
    ("Edit script / properties", "e", Cmd::Act(Action::Edit)),
    ("Rename", "r", Cmd::Act(Action::Rename)),
    ("Insert child", "i", Cmd::Act(Action::Insert)),
    ("Add sibling below", "a", Cmd::Act(Action::Add)),
    ("Duplicate", "Ctrl+D", Cmd::Act(Action::Duplicate)),
    ("Copy", "c", Cmd::Act(Action::Copy)),
    ("Cut", "x", Cmd::Act(Action::Cut)),
    ("Paste", "Ctrl+P", Cmd::Act(Action::Paste)),
    ("Delete", "d", Cmd::Act(Action::Delete)),
    ("Undo", "Ctrl+Z", Cmd::Undo),
    ("Redo", "Ctrl+Y", Cmd::Redo),
    ("Filter instances", "/", Cmd::Filter),
    ("Expand all", "*", Cmd::ExpandAll),
    ("Collapse all", "-", Cmd::CollapseAll),
    ("Reload from disk", "F5", Cmd::Reload),
    ("Keyboard help", "?", Cmd::Help),
    ("Open menu bar", "m", Cmd::Menu),
    ("Run a stewdio command", "", Cmd::Prompt),
    ("Add package", "", Cmd::Tool(Tool::AddPackage)),
    ("Import model (.rbxm / 3D)", "", Cmd::Tool(Tool::ImportModel)),
    ("Add ingredient from file", "", Cmd::Tool(Tool::AddIngredient)),
    ("Quit", "q", Cmd::Quit),
];

fn palette_matches(query: &str) -> Vec<&'static (&'static str, &'static str, Cmd)> {
    COMMANDS.iter().filter(|c| fuzzy(query, c.0).is_some()).collect()
}

type Entry = (&'static str, &'static str, Cmd);

/// The top bar. Titles must fit in 40 columns.
const BAR_MENUS: &[(&str, &[Entry])] = &[
    ("File", &[
        ("Save", "Ctrl+S", Cmd::Save),
        ("Reload from disk", "F5", Cmd::Reload),
        ("Project settings", "", Cmd::Tool(Tool::Settings)),
        ("Quit", "q", Cmd::Quit),
    ]),
    ("Edit", &[
        ("Undo", "Ctrl+Z", Cmd::Undo),
        ("Redo", "Ctrl+Y", Cmd::Redo),
        ("Cut", "x", Cmd::Act(Action::Cut)),
        ("Copy", "c", Cmd::Act(Action::Copy)),
        ("Paste", "Ctrl+P", Cmd::Act(Action::Paste)),
        ("Duplicate", "Ctrl+D", Cmd::Act(Action::Duplicate)),
        ("Delete", "d", Cmd::Act(Action::Delete)),
        ("Rename", "r", Cmd::Act(Action::Rename)),
        ("Insert child", "i", Cmd::Act(Action::Insert)),
        ("Add sibling below", "a", Cmd::Act(Action::Add)),
        ("Open script / props", "e", Cmd::Act(Action::Edit)),
    ]),
    ("View", &[
        ("Filter", "/", Cmd::Filter),
        ("Find next", "n", Cmd::FindNext),
        ("Expand all", "*", Cmd::ExpandAll),
        ("Collapse all", "-", Cmd::CollapseAll),
        ("Command palette", "Ctrl+K", Cmd::Palette),
    ]),
    ("Project", &[
        ("Compile", "", Cmd::Tool(Tool::Compile)),
        ("Validate", "", Cmd::Tool(Tool::Validate)),
        ("Open in Studio", "", Cmd::Tool(Tool::Open)),
        ("Upload (save only)", "", Cmd::Tool(Tool::Upload)),
        ("Upload and publish", "", Cmd::Tool(Tool::Publish)),
        ("Pull from Roblox", "", Cmd::Tool(Tool::Pull)),
        ("Diff with live place", "", Cmd::Tool(Tool::Diff)),
        ("Project info", "", Cmd::Tool(Tool::Info)),
    ]),
    ("Tools", &[
        ("Run command…", "", Cmd::Prompt),
        ("Add package…", "", Cmd::Tool(Tool::AddPackage)),
        ("Import model…", "", Cmd::Tool(Tool::ImportModel)),
        ("Add ingredient…", "", Cmd::Tool(Tool::AddIngredient)),
        ("Install packages", "", Cmd::Tool(Tool::Install)),
        ("Update packages", "", Cmd::Tool(Tool::Update)),
        ("Update API data", "", Cmd::Tool(Tool::ApiUpdate)),
        ("Log in (API key)", "", Cmd::Tool(Tool::Login)),
        ("Doctor", "", Cmd::Tool(Tool::Doctor)),
    ]),
    ("Help", &[("Keyboard help", "?", Cmd::Help)]),
];

/// (start column, width) of each title in the top bar.
fn bar_spans() -> Vec<(usize, usize)> {
    let mut x = 0;
    BAR_MENUS
        .iter()
        .map(|(name, _)| {
            let span = (x, name.chars().count() + 2);
            x += span.1;
            span
        })
        .collect()
}

/// Where the open menu is drawn, border included.
fn dropdown(menu: usize, sw: usize, sh: usize) -> (usize, usize, usize, usize) {
    let items = BAR_MENUS[menu].1;
    let w = items.iter().map(|e| e.0.chars().count() + e.1.chars().count()).max().unwrap_or(0) + 6;
    let h = items.len().min(sh.saturating_sub(5)) + 2;
    (bar_spans()[menu].0.min(sw.saturating_sub(w)), 2, w, h)
}

/// First visible entry when the menu is taller than the screen.
fn dropdown_top(sel: usize, box_h: usize) -> usize {
    (sel + 1).saturating_sub(box_h.saturating_sub(2))
}

const HELP: &[(&str, &str)] = &[
    ("m  F10", "top bar menus"),
    ("↑ ↓  j k", "move"),
    ("← →  h l", "collapse / expand"),
    ("Enter", "open script, or expand"),
    ("Space / right-click", "actions menu"),
    ("Tab", "switch between tree and properties"),
    ("/", "live filter (:Part filters by class)"),
    ("n", "next match of the last filter"),
    ("Ctrl+K  :", "command palette"),
    ("e r i a", "edit, rename, insert, add"),
    ("c x Ctrl+P", "copy, cut, paste"),
    ("d  Ctrl+D", "delete, duplicate"),
    ("Ctrl+Z  Ctrl+Y", "undo, redo"),
    ("in popups", "Tab moves, Ctrl+S accepts, Esc cancels"),
    ("Ctrl+S  F5", "save, reload from disk"),
    ("q", "quit"),
];

// ------------------------------------------------------------------- style

const fn fg(n: u8) -> Style {
    st(Color::AnsiValue(n), Color::Reset)
}

/// (icon, colour) for a class.
fn icon(class: &str) -> (char, u8) {
    match class {
        "Script" => ('ƒ', 114),
        "LocalScript" => ('ƒ', 75),
        "ModuleScript" => ('ƒ', 176),
        "Folder" => ('▪', 179),
        "Model" => ('◇', 179),
        "RemoteEvent" | "RemoteFunction" | "BindableEvent" | "BindableFunction" => ('⇄', 209),
        "Part" | "MeshPart" | "UnionOperation" | "SpawnLocation" | "WedgePart" => ('■', 110),
        "ScreenGui" | "Frame" | "TextLabel" | "TextButton" | "ImageLabel" | "ImageButton" | "ScrollingFrame" => ('▢', 80),
        c if SERVICES.contains(&c) => ('◆', 80),
        _ => ('•', 244),
    }
}

fn panel(scr: &mut Screen, r: Rect, title: &str, focused: bool) {
    let border = if focused { fg(75) } else { fg(240) };
    scr.boxed(r.x, r.y, r.w, r.h, "", border);
    let t = if focused { tui::bold(st(Color::AnsiValue(16), Color::AnsiValue(75))) } else { tui::bold(fg(248)) };
    scr.text(r.x + 2, r.y, &format!(" {title} "), t, r.w.saturating_sub(4));
}

fn scrollbar(scr: &mut Screen, r: Rect, total: usize, top: usize) {
    let view = r.inner_h();
    if total <= view || view == 0 {
        return;
    }
    let size = (view * view / total).max(1);
    let at = (top * (view - size) + (total - view) / 2) / (total - view);
    for i in 0..size {
        scr.put(r.x + r.w - 1, r.y + 1 + at.min(view - size) + i, '┃', fg(75));
    }
}

/// `key label` pairs, dropping whole pairs that do not fit.
fn hints(scr: &mut Screen, y: usize, list: &[(&str, &str)]) {
    let mut x = 1;
    for (key, label) in list {
        let need = key.chars().count() + label.chars().count() + 5;
        if x + need > scr.w {
            break;
        }
        x += scr.text(x, y, &format!(" {key} "), tui::bold(st(Color::AnsiValue(117), Color::AnsiValue(238))), need);
        x += scr.text(x, y, &format!(" {label}  "), fg(246), need);
    }
}

/// Centered popup; returns its inner origin and width.
fn popup(scr: &mut Screen, w: usize, h: usize, title: &str, s: Style) -> (usize, usize, usize) {
    let w = w.min(scr.w.saturating_sub(2));
    let h = h.min(scr.h.saturating_sub(2));
    let (ix, iy, iw, _) = scr.boxed((scr.w - w) / 2, (scr.h - h) / 2, w, h, title, s);
    (ix, iy, iw)
}

fn popup_geom(sw: usize, sh: usize, w: usize, h: usize) -> (usize, usize, usize, usize) {
    let w = w.min(sw.saturating_sub(2));
    let h = h.min(sh.saturating_sub(2));
    ((sw - w) / 2, (sh - h) / 2, w, h)
}

/// Break at spaces where possible.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let last = lines.last_mut().expect("never empty");
        if !last.is_empty() && last.chars().count() + 1 + word.chars().count() > width {
            lines.push(word.to_string());
        } else {
            if !last.is_empty() {
                last.push(' ');
            }
            last.push_str(word);
        }
    }
    lines
}

fn text_field(scr: &mut Screen, x: usize, y: usize, w: usize, buf: &[char], cur: usize) {
    scr.fill(x, y, w, 1, st(Color::AnsiValue(255), Color::AnsiValue(238)));
    let from = cur.saturating_sub(w.saturating_sub(2));
    let text: String = buf.iter().skip(from).collect();
    scr.text(x + 1, y, &text, st(Color::AnsiValue(255), Color::AnsiValue(238)), w.saturating_sub(2));
    let under = buf.get(cur).copied().unwrap_or(' ');
    scr.put(x + 1 + cur - from, y, under, st(Color::AnsiValue(16), Color::AnsiValue(117)));
}

const PALETTE_W: usize = 52;
const PALETTE_ROWS: usize = 10;

impl App {
    pub fn run_command(&mut self, c: Cmd) -> bool {
        match c {
            Cmd::Act(Action::Insert) if self.rows.is_empty() => self.open_menu(),
            Cmd::Act(Action::Paste) => self.paste(),
            Cmd::Act(a) => self.do_action(a),
            Cmd::Save => self.save_checked(),
            Cmd::Undo => self.undo(),
            Cmd::Redo => self.redo(),
            Cmd::Filter => self.start_filter(),
            Cmd::ExpandAll => {
                self.open = all_ids(&self.roots);
                self.rebuild();
            }
            Cmd::CollapseAll => {
                self.open.clear();
                self.sel = 0;
                self.rebuild();
            }
            Cmd::Reload => {
                if self.dirty {
                    self.mode = Mode::Confirm("Discard unsaved changes and reload from disk?".into(), ConfirmKind::Reload);
                } else {
                    self.reload();
                }
            }
            Cmd::Help => self.mode = Mode::Help,
            Cmd::Quit => return self.try_quit(),
            Cmd::FindNext => self.search_next(),
            Cmd::Palette => self.mode = Mode::Palette(String::new(), 0),
            Cmd::Menu => self.mode = Mode::Bar(0, 0),
            Cmd::Prompt => self.prompt("Run: stewdio …", "", Purpose::Run),
            Cmd::Tool(t) => self.open_tool(t),
        }
        false
    }

    pub fn key_bar(&mut self, mut menu: usize, mut sel: usize, k: KeyEvent) -> bool {
        let n = BAR_MENUS.len();
        let len = BAR_MENUS[menu].1.len();
        match k.code {
            KeyCode::Esc | KeyCode::F(10) | KeyCode::Char('m') => return false,
            KeyCode::Enter | KeyCode::Char(' ') => return self.run_command(BAR_MENUS[menu].1[sel].2),
            KeyCode::Left | KeyCode::Char('h') => (menu, sel) = ((menu + n - 1) % n, 0),
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Tab => (menu, sel) = ((menu + 1) % n, 0),
            KeyCode::Up | KeyCode::Char('k') => sel = (sel + len - 1) % len,
            KeyCode::Down | KeyCode::Char('j') => sel = (sel + 1) % len,
            _ => {}
        }
        self.mode = Mode::Bar(menu, sel);
        false
    }

    pub fn start_filter(&mut self) {
        let back = self.selected_id().unwrap_or_default();
        self.focus = Focus::Explorer;
        self.filter = Some(String::new());
        self.mode = Mode::Filter(back);
    }

    pub fn key_filter(&mut self, back: String, k: KeyEvent) {
        let mut q = self.filter.clone().unwrap_or_default();
        match k.code {
            KeyCode::Esc => {
                self.filter = None;
                self.rebuild();
                self.select_id(&back);
                return;
            }
            KeyCode::Enter => {
                let chosen = self.selected_id();
                self.filter = None;
                if !q.is_empty() {
                    self.search = q;
                }
                if let Some(id) = chosen {
                    self.reveal(&id);
                } else {
                    self.rebuild();
                    self.select_id(&back);
                }
                return;
            }
            KeyCode::Up => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down => self.sel = (self.sel + 1).min(self.rows.len().saturating_sub(1)),
            KeyCode::Backspace => {
                q.pop();
                self.set_filter(q);
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                q.push(c);
                self.set_filter(q);
            }
            _ => {}
        }
        self.mode = Mode::Filter(back);
    }

    pub fn set_filter(&mut self, q: String) {
        self.filter = Some(q.clone());
        self.rebuild();
        // land on the first real match rather than on an ancestor of one
        self.sel = self.rows.iter().position(|r| matches(&q, &r.name, &r.class)).unwrap_or(0);
    }

    /// Open the ancestors of `id` and select it.
    pub fn reveal(&mut self, id: &str) {
        if let Some(path) = find_path(&self.roots, id) {
            for n in 1..path.len() {
                if let Some(i) = get(&self.roots, &path[..n]) {
                    self.open.insert(i.id.clone());
                }
            }
        }
        self.rebuild();
        self.select_id(id);
    }

    pub fn key_palette(&mut self, mut q: String, mut sel: usize, k: KeyEvent) -> bool {
        match k.code {
            KeyCode::Esc => return false,
            KeyCode::Enter => {
                return match palette_matches(&q).get(sel) {
                    Some(c) => self.run_command(c.2),
                    None => false,
                }
            }
            KeyCode::Up => sel = sel.saturating_sub(1),
            KeyCode::Down => sel = (sel + 1).min(palette_matches(&q).len().saturating_sub(1)),
            KeyCode::Backspace => {
                q.pop();
                sel = 0;
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                q.push(c);
                sel = 0;
            }
            _ => {}
        }
        self.mode = Mode::Palette(q, sel);
        false
    }

    fn selected_is_script(&self) -> bool {
        self.selected().is_some_and(|i| is_script_class(&i.class))
    }

    fn ensure_visible(&mut self, l: &Layout) {
        let keep = |sel: usize, top: &mut usize, view: usize, total: usize| {
            *top = (*top).min(total.saturating_sub(view));
            if sel < *top {
                *top = sel;
            }
            if view > 0 && sel >= *top + view {
                *top = sel + 1 - view;
            }
        };
        keep(self.sel, &mut self.scroll, l.tree.inner_h(), self.rows.len());
        let total = self.selected().map(|i| prop_rows(i, self.api.as_ref()).len()).unwrap_or(0);
        keep(self.psel, &mut self.pscroll, l.props.inner_h(), total);
    }

    pub fn on_mouse(&mut self, m: MouseEvent, w: usize, h: usize) {
        if let Mode::Editor(ed, _) = &mut self.mode {
            ed.on_mouse(m);
            return;
        }
        if matches!(self.mode, Mode::Console(_)) {
            if let Mode::Console(mut c) = std::mem::replace(&mut self.mode, Mode::Normal) {
                if c.on_mouse(m, w, h) {
                    self.close_console(c);
                } else {
                    self.mode = Mode::Console(c);
                }
            }
            return;
        }
        if matches!(self.mode, Mode::Form(..)) {
            if let Mode::Form(mut f, what) = std::mem::replace(&mut self.mode, Mode::Normal) {
                let outcome = f.mouse(m, w, h);
                self.finish_form(f, what, outcome);
            }
            return;
        }
        let (x, y) = (m.column as usize, m.row as usize);
        if let (Mode::Confirm(..), MouseEventKind::Down(MouseButton::Left)) = (&self.mode, m.kind) {
            // the Yes / No buttons
            let (bx, by, _, _) = popup_geom(w, h, 72, 6);
            if y == by + 4 && x >= bx + 2 && x < bx + 25 {
                let key = if x < bx + 14 { 'y' } else { 'n' };
                if self.on_key(KeyEvent::new(KeyCode::Char(key), KeyModifiers::NONE)) {
                    self.quit = true;
                }
            }
            return;
        }
        let left = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        let right = matches!(m.kind, MouseEventKind::Down(MouseButton::Right));
        let wheel: isize = match m.kind {
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::ScrollDown => 3,
            _ => 0,
        };
        let title = (y == 1).then(|| bar_spans().iter().position(|&(at, len)| x >= at && x < at + len)).flatten();
        if let Mode::Bar(menu, sel) = self.mode {
            let (bx, by, bw, bh) = dropdown(menu, w, h);
            let inside = x > bx && x < bx + bw - 1 && y > by && y < by + bh - 1;
            if wheel != 0 {
                let last = BAR_MENUS[menu].1.len() - 1;
                self.mode = Mode::Bar(menu, (sel as isize + wheel.signum()).clamp(0, last as isize) as usize);
            } else if left || right {
                self.mode = Mode::Normal;
                if let Some(t) = title {
                    if t != menu {
                        self.mode = Mode::Bar(t, 0);
                    }
                } else if inside {
                    let i = dropdown_top(sel, bh) + y - by - 1;
                    if let Some(e) = BAR_MENUS[menu].1.get(i) {
                        if self.run_command(e.2) {
                            self.quit = true;
                        }
                    }
                }
            }
            return;
        }
        if let (true, true, Some(t)) = (left, matches!(self.mode, Mode::Normal), title) {
            self.mode = Mode::Bar(t, 0);
            return;
        }
        if let Mode::Menu(menu) = &self.mode {
            if left || right {
                let (bx, by, bw, bh) = popup_geom(w, h, 30, menu.items.len() + 2);
                let hit = (x > bx && x < bx + bw - 1 && y > by && y < by + bh - 1).then(|| y - by - 1);
                let action = hit.and_then(|i| menu.items.get(i)).map(|i| i.0);
                self.mode = Mode::Normal;
                if let Some(a) = action {
                    self.do_action(a);
                }
            }
            return;
        }
        if !matches!(self.mode, Mode::Normal) {
            return;
        }
        let l = layout(w, h, self.selected_is_script());
        if l.tree.contains(x, y) {
            if wheel != 0 {
                self.focus = Focus::Explorer;
                self.sel = (self.sel as isize + wheel).clamp(0, self.rows.len().saturating_sub(1) as isize) as usize;
                self.psel = 0;
            } else if (left || right) && y > l.tree.y && y < l.tree.y + l.tree.h - 1 {
                let idx = self.scroll + y - l.tree.y - 1;
                let Some(r) = self.rows.get(idx) else { return };
                let (id, arrow_x, parent) = (r.id.clone(), l.tree.x + 2 + r.depth * 2, r.has_children);
                let double = self.last_click.is_some_and(|(i, t)| i == idx && t.elapsed().as_millis() < 450);
                self.last_click = Some((idx, std::time::Instant::now()));
                self.focus = Focus::Explorer;
                self.sel = idx;
                self.psel = 0;
                if right {
                    self.open_menu();
                } else if parent && (x == arrow_x || x + 1 == arrow_x) {
                    if !self.open.remove(&id) {
                        self.open.insert(id);
                    }
                    self.rebuild();
                } else if double {
                    self.last_click = None;
                    self.activate_row();
                }
            }
        } else if l.props.contains(x, y) {
            let rows = self.selected().map(|i| prop_rows(i, self.api.as_ref())).unwrap_or_default();
            if wheel != 0 {
                self.focus = Focus::Props;
                self.psel = (self.psel as isize + wheel).clamp(0, rows.len().saturating_sub(1) as isize) as usize;
            } else if left && y > l.props.y && y < l.props.y + l.props.h - 1 {
                let idx = self.pscroll + y - l.props.y - 1;
                if rows.get(idx).is_some_and(|r| !matches!(r.kind, PKind::Header)) {
                    let again = self.psel == idx && self.focus == Focus::Props;
                    self.focus = Focus::Props;
                    self.psel = idx;
                    if again {
                        self.activate_prop();
                    }
                }
            }
        } else if left && l.preview.contains(x, y) {
            self.do_action(Action::Edit);
        }
    }

    /// Enter / double-click: open a script, expand a container, or go to the properties.
    pub fn activate_row(&mut self) {
        let Some(r) = self.rows.get(self.sel) else {
            self.open_menu();
            return;
        };
        let (id, script, parent) = (r.id.clone(), is_script_class(&r.class), r.has_children);
        if script {
            self.do_action(Action::Edit);
        } else if parent {
            if !self.open.remove(&id) {
                self.open.insert(id);
            }
            self.rebuild();
        } else {
            self.do_action(Action::Edit);
        }
    }

    fn draw_tree(&mut self, scr: &mut Screen, r: Rect) {
        let focused = self.focus == Focus::Explorer;
        panel(scr, r, "Explorer", focused);
        let width = r.w.saturating_sub(2);
        for line in 0..r.inner_h() {
            let idx = self.scroll + line;
            let Some(row) = self.rows.get(idx) else { break };
            let y = r.y + 1 + line;
            let selected = idx == self.sel;
            let bg = match (selected, focused) {
                (true, true) => Color::AnsiValue(24),
                (true, false) => Color::AnsiValue(237),
                _ => Color::Reset,
            };
            let on = |n: u8| st(Color::AnsiValue(n), bg);
            if selected {
                scr.fill(r.x + 1, y, width, 1, on(255));
            }
            let end = r.x + 1 + width;
            let room = |x: usize| end.saturating_sub(x);
            for d in 0..row.depth {
                let gx = r.x + 2 + d * 2;
                if gx < end {
                    scr.put(gx, y, '│', on(238));
                }
            }
            let x0 = r.x + 2 + row.depth * 2;
            if row.has_children && x0 < end {
                scr.put(x0, y, if row.open { '▾' } else { '▸' }, on(246));
            }
            let (glyph, color) = icon(&row.class);
            if x0 + 2 < end {
                scr.put(x0 + 2, y, glyph, on(color));
            }
            let base = if selected { tui::bold(on(255)) } else { tui::NORMAL };
            let used = scr.text(x0 + 4, y, &row.name, base, room(x0 + 4));
            if let Some(q) = self.filter.as_deref().filter(|q| !q.starts_with(':')) {
                for i in fuzzy(q, &row.name).unwrap_or_default() {
                    if let Some(c) = row.name.chars().nth(i).filter(|_| i < used) {
                        scr.put(x0 + 4 + i, y, c, tui::bold(on(221)));
                    }
                }
            }
            // the class is only worth showing when the name does not already say it
            if row.class != row.name {
                let cx = x0 + 5 + used;
                scr.text(cx, y, &row.class, on(if selected { 250 } else { 242 }), room(cx));
            }
        }
        if self.rows.is_empty() {
            let msg = if self.filter.is_some() { "No matches" } else { "Empty project: press Enter to insert" };
            scr.text(r.x + 2, r.y + 1, msg, fg(244), width.saturating_sub(1));
        }
        scrollbar(scr, r, self.rows.len(), self.scroll);
    }

    fn draw_props(&mut self, scr: &mut Screen, r: Rect) {
        let focused = self.focus == Focus::Props;
        panel(scr, r, "Properties", focused);
        let Some(inst) = self.selected() else { return };
        let rows = prop_rows(inst, self.api.as_ref());
        let width = r.w.saturating_sub(2);
        let key_w = rows.iter().map(|r| r.key.chars().count()).max().unwrap_or(8).clamp(8, (width / 3).clamp(8, 26));
        for line in 0..r.inner_h() {
            let idx = self.pscroll + line;
            let Some(p) = rows.get(idx) else { break };
            let y = r.y + 1 + line;
            if matches!(p.kind, PKind::Header) {
                let used = scr.text(r.x + 2, y, &p.key.to_uppercase(), tui::bold(fg(179)), width.saturating_sub(2));
                for x in r.x + 3 + used..r.x + width {
                    scr.put(x, y, '╌', fg(238));
                }
                continue;
            }
            let selected = focused && idx == self.psel;
            let (ks, vs) = if selected {
                (tui::SEL, tui::bold(tui::SEL))
            } else if p.default {
                (fg(244), fg(242))
            } else {
                (fg(110), tui::NORMAL)
            };
            if selected {
                scr.fill(r.x + 1, y, width, 1, tui::SEL);
            }
            scr.text(r.x + 2, y, &p.key, ks, key_w);
            let vx = r.x + key_w + 4;
            let room = (r.x + 1 + width).saturating_sub(vx);
            scr.text(vx, y, &p.val, vs, room);
            if p.val.chars().count() > room && room > 0 {
                scr.put(vx + room - 1, y, '…', vs);
            }
        }
        scrollbar(scr, r, rows.len(), self.pscroll);
    }

    fn draw_preview(&self, scr: &mut Screen, r: Rect) {
        let Some(inst) = self.selected() else { return };
        let source = inst.source.as_deref().unwrap_or("");
        let lines = source.lines().count();
        panel(scr, r, &format!("Source · {lines} line{}", if lines == 1 { "" } else { "s" }), false);
        let mut carry = Carry::None;
        for (n, line) in source.lines().take(r.inner_h()).enumerate() {
            let chars: Vec<char> = line.replace('\t', "    ").chars().collect();
            let (toks, next) = luau::lex_line(&chars, carry);
            carry = next;
            let y = r.y + 1 + n;
            scr.text(r.x + 2, y, &format!("{:>3}", n + 1), fg(240), 3);
            for (i, c) in chars.iter().enumerate().take(r.w.saturating_sub(8)) {
                scr.put(r.x + 6 + i, y, *c, crate::editor::tok_style(toks[i]));
            }
        }
    }

    pub fn draw(&mut self, scr: &mut Screen) {
        if let Mode::Editor(ed, _) = &mut self.mode {
            ed.draw(scr);
            return;
        }
        let (w, h) = (scr.w, scr.h);
        if w < 40 || h < 12 {
            scr.text(0, 0, "Terminal too small (need 40x12)", tui::NORMAL, w);
            return;
        }
        let l = layout(w, h, self.selected_is_script());
        self.ensure_visible(&l);

        // header: project, state, where you are
        scr.fill(0, 0, w, 1, tui::BAR);
        let mut x = scr.text(0, 0, " ◆ Stewdio ", tui::bold(st(Color::AnsiValue(16), Color::AnsiValue(75))), w);
        x += scr.text(x + 1, 0, &self.project.file.project.name, tui::bold(tui::BAR), w.saturating_sub(x + 1)) + 1;
        if self.dirty {
            x += scr.text(x, 0, " ● unsaved", st(Color::AnsiValue(221), tui::BAR.bg), w.saturating_sub(x));
        }
        if let Some(r) = self.rows.get(self.sel) {
            let crumbs: Vec<&str> = (1..=r.path.len()).filter_map(|n| get(&self.roots, &r.path[..n])).map(|i| i.name.as_str()).collect();
            let text = crumbs.join(" › ");
            let room = w.saturating_sub(x + 4);
            let len = text.chars().count();
            let shown: String = if len > room {
                std::iter::once('…').chain(text.chars().skip(len + 1 - room.max(1))).collect()
            } else {
                text
            };
            scr.text(x + 3, 0, &shown, st(Color::AnsiValue(246), tui::BAR.bg), room);
        }

        scr.fill(0, 1, w, 1, tui::BOX);
        for (i, (&(at, len), (name, _))) in bar_spans().iter().zip(BAR_MENUS).enumerate() {
            let s = if matches!(self.mode, Mode::Bar(m, _) if m == i) { tui::BOX_SEL } else { tui::BOX };
            scr.text(at, 1, &format!(" {name} "), s, len);
        }

        self.draw_tree(scr, l.tree);
        self.draw_props(scr, l.props);
        if l.preview.h > 0 {
            self.draw_preview(scr, l.preview);
        }

        // footer: the filter box, a message, or the keys that apply here
        let y = h - 1;
        if let (Mode::Filter(_), Some(q)) = (&self.mode, &self.filter) {
            let x = scr.text(1, y, " filter ", tui::bold(st(Color::AnsiValue(16), Color::AnsiValue(221))), w) + 2;
            let buf: Vec<char> = q.chars().collect();
            text_field(scr, x, y, w.saturating_sub(x + 1).min(48), &buf, buf.len());
            if w > x + 76 {
                scr.text(x + 50, y, "Enter go · Esc cancel · :Class", fg(244), 30);
            }
        } else if !self.status.is_empty() {
            let (mark, color) = if self.status_err { ('✗', 203) } else { ('✓', 114) };
            scr.put(1, y, mark, tui::bold(fg(color)));
            scr.text(3, y, &self.status, fg(color), w.saturating_sub(4));
        } else if let Some(s) = &self.stale {
            scr.text(1, y, &format!("⚠ {s}"), fg(221), w.saturating_sub(2));
        } else if self.focus == Focus::Props {
            hints(scr, y, &[("Enter", "edit"), ("r", "reset"), ("Tab", "tree"), ("Ctrl+S", "save"), ("?", "help")]);
        } else {
            hints(scr, y, &[("?", "help"), ("m", "menu"), ("Enter", "open"), ("/", "filter"), ("Ctrl+K", "commands"), ("Ctrl+S", "save"), ("Space", "actions"), ("q", "quit")]);
        }

        // overlays
        match &self.mode {
            Mode::Bar(menu, sel) => {
                let (bx, by, bw, bh) = dropdown(*menu, w, h);
                let (ix, iy, iw, ih) = scr.boxed(bx, by, bw, bh, "", tui::BOX);
                let top = dropdown_top(*sel, bh);
                for (row, e) in BAR_MENUS[*menu].1.iter().skip(top).take(ih).enumerate() {
                    let s = if row + top == *sel { tui::BOX_SEL } else { tui::BOX };
                    scr.fill(ix, iy + row, iw, 1, s);
                    scr.text(ix + 1, iy + row, e.0, s, iw.saturating_sub(1));
                    let len = e.1.chars().count();
                    scr.text((ix + iw).saturating_sub(len + 1), iy + row, e.1, s, len);
                }
            }
            Mode::Menu(m) => {
                let (ix, iy, iw) = popup(scr, 30, m.items.len() + 2, "Actions", tui::BOX);
                for (i, (_, label)) in m.items.iter().enumerate() {
                    let s = if i == m.sel { tui::BOX_SEL } else { tui::BOX };
                    scr.fill(ix, iy + i, iw, 1, s);
                    scr.text(ix + 1, iy + i, label, s, iw.saturating_sub(1));
                }
            }
            Mode::Palette(q, sel) => {
                let (ix, iy, iw) = popup(scr, PALETTE_W, PALETTE_ROWS + 4, "Commands", tui::BOX);
                let buf: Vec<char> = q.chars().collect();
                text_field(scr, ix, iy, iw, &buf, buf.len());
                let found = palette_matches(q);
                let top = sel.saturating_sub(PALETTE_ROWS - 1);
                for (row, c) in found.iter().skip(top).take(PALETTE_ROWS).enumerate() {
                    let s = if row + top == *sel { tui::BOX_SEL } else { tui::BOX };
                    let y = iy + 2 + row;
                    scr.fill(ix, y, iw, 1, s);
                    scr.text(ix + 1, y, c.0, s, iw.saturating_sub(10));
                    scr.text(ix + iw - 1 - c.1.chars().count(), y, c.1, s, c.1.chars().count());
                }
                if found.is_empty() {
                    scr.text(ix + 1, iy + 2, "No such command", tui::BOX, iw.saturating_sub(2));
                }
            }
            Mode::Form(f, _) => f.draw(scr),
            Mode::Help => {
                let (ix, iy, iw) = popup(scr, 62, HELP.len() + 2, "Keys · any key closes", tui::BOX);
                for (i, (k, what)) in HELP.iter().enumerate().take(h.saturating_sub(4)) {
                    scr.text(ix + 1, iy + i, k, tui::bold(st(Color::AnsiValue(117), tui::BOX.bg)), 20);
                    scr.text(ix + 22, iy + i, what, tui::BOX, iw.saturating_sub(23));
                }
            }
            Mode::Input(i) => {
                let (ix, iy, iw) = popup(scr, 64, 5, &i.title, tui::BOX);
                text_field(scr, ix + 1, iy, iw.saturating_sub(2), &i.buf, i.cur);
                scr.text(ix + 1, iy + 2, "Enter ok · Esc cancel", st(Color::AnsiValue(244), tui::BOX.bg), iw.saturating_sub(2));
            }
            Mode::Confirm(msg, _) => {
                let (ix, iy, iw) = popup(scr, 72, 6, "Confirm", tui::ERR);
                let room = iw.saturating_sub(2).max(1);
                for (n, line) in wrap(msg, room).iter().take(2).enumerate() {
                    scr.text(ix + 1, iy + n, line, tui::ERR, room);
                }
                scr.text(ix + 1, iy + 3, "  Yes (y)  ", tui::BOX_SEL, room);
                scr.text(ix + 14, iy + 3, "  No (n)  ", tui::BOX, room.saturating_sub(13));
            }
            _ => {}
        }
        if let Mode::Console(c) = &mut self.mode {
            c.draw(scr);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuzzy_and_filter() {
        assert_eq!(fuzzy("rs", "ReplicatedStorage"), Some(vec![0, 10]));
        assert!(fuzzy("zz", "Main").is_none());
        let mut svc = Instance::new("a", "ServerScriptService", "ServerScriptService");
        svc.children.push(Instance::new("b", "Script", "Main"));
        svc.children.push(Instance::new("c", "Folder", "Other"));
        for q in ["main", ":Script"] {
            let mut rows = Vec::new();
            filtered_rows(std::slice::from_ref(&svc), q, &mut Vec::new(), 0, &mut rows);
            assert!(rows.iter().any(|r| r.name == "Main"), "{q}");
            assert!(!rows.iter().any(|r| r.name == "Other"), "{q}");
        }
    }

    #[test]
    fn layouts_fill_the_screen_without_overlap() {
        for (w, h) in [(40, 12), (80, 24), (120, 40), (200, 60)] {
            let l = layout(w, h, true);
            for r in [l.tree, l.props, l.preview] {
                assert!(r.x + r.w <= w && r.y >= 2 || r.h == 0, "{w}x{h}");
                assert!(r.y + r.h <= h - 1, "{w}x{h}");
            }
            assert_eq!(l.props.h + l.preview.h + if w >= 90 { 0 } else { l.tree.h }, h - 3);
        }
    }

    #[test]
    fn top_bar_fits_small_terminals() {
        let (at, len) = *bar_spans().last().unwrap();
        assert!(at + len <= 40);
        for menu in 0..BAR_MENUS.len() {
            let (x, y, w, h) = dropdown(menu, 40, 12);
            assert!(x + w <= 40 && y + h < 12, "{}", BAR_MENUS[menu].0);
        }
    }

    #[test]
    fn typed_commands_are_split() {
        assert_eq!(split_args("stewally add a/b  --as 'My Lib'"), ["stewally", "add", "a/b", "--as", "My Lib"]);
        assert!(split_args("   ").is_empty());
    }
}
