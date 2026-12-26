//! `stewdio explorer`: an interactive instance explorer / properties / script editor.
use clap::Args;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use crossterm::style::Color;
use crossterm::terminal;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io;

use crate::api::{self, Api, ApiProp};
use crate::editor::{Editor, EditorEvent};
use crate::editorcmd;
use crate::error::*;
use crate::model::*;
use crate::project::Project;
use crate::runner::Console;
use crate::tui::{self, st, Screen, Style, Term};
use crate::{fsproj, ui, util};

#[path = "explorer_view.rs"]
mod view;

#[derive(Args)]
pub struct ExplorerArgs {
    /// Script editor for this run: builtin, system, or a command such as 'nvim $file'
    /// (default: STEWDIO_EDITOR, then the editor.command setting)
    #[arg(long)]
    editor: Option<String>,
}

// ------------------------------------------------------------------ tree helpers

fn get<'a>(roots: &'a [Instance], path: &[usize]) -> Option<&'a Instance> {
    let (first, rest) = path.split_first()?;
    let mut cur = roots.get(*first)?;
    for i in rest {
        cur = cur.children.get(*i)?;
    }
    Some(cur)
}

fn get_mut<'a>(roots: &'a mut [Instance], path: &[usize]) -> Option<&'a mut Instance> {
    let (first, rest) = path.split_first()?;
    let mut cur = roots.get_mut(*first)?;
    for i in rest {
        cur = cur.children.get_mut(*i)?;
    }
    Some(cur)
}

fn children_mut<'a>(roots: &'a mut Vec<Instance>, parent: &[usize]) -> Option<&'a mut Vec<Instance>> {
    if parent.is_empty() {
        return Some(roots);
    }
    get_mut(roots, parent).map(|i| &mut i.children)
}

fn remove_at(roots: &mut Vec<Instance>, path: &[usize]) -> Option<Instance> {
    let (last, parent) = path.split_last()?;
    let list = children_mut(roots, parent)?;
    if *last < list.len() {
        Some(list.remove(*last))
    } else {
        None
    }
}

fn find_path(roots: &[Instance], id: &str) -> Option<Vec<usize>> {
    fn go(list: &[Instance], id: &str, path: &mut Vec<usize>) -> bool {
        for (i, inst) in list.iter().enumerate() {
            path.push(i);
            if inst.id == id || go(&inst.children, id, path) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    if go(roots, id, &mut path) {
        Some(path)
    } else {
        None
    }
}

fn collect_ids(inst: &Instance, out: &mut HashSet<String>) {
    out.insert(inst.id.clone());
    for c in &inst.children {
        collect_ids(c, out);
    }
}

fn all_ids(roots: &[Instance]) -> HashSet<String> {
    let mut s = HashSet::new();
    for r in roots {
        collect_ids(r, &mut s);
    }
    s
}

fn null_refs(inst: &mut Instance, dead: &HashSet<String>) {
    for p in inst.properties.iter_mut() {
        if p.ty == "Ref" {
            if let PropValue::Text(t) = &mut p.value {
                if dead.contains(t.as_str()) {
                    *t = "null".to_string();
                }
            }
        }
    }
    for c in inst.children.iter_mut() {
        null_refs(c, dead);
    }
}

fn collect_map(inst: &Instance, next: &mut usize, map: &mut HashMap<String, String>) {
    *next += 1;
    map.insert(inst.id.clone(), format!("instance-{:03}", *next));
    for c in &inst.children {
        collect_map(c, next, map);
    }
}

fn apply_map(inst: &mut Instance, map: &HashMap<String, String>) {
    if let Some(n) = map.get(&inst.id) {
        inst.id = n.clone();
    }
    for p in inst.properties.iter_mut() {
        if p.ty == "Ref" {
            if let PropValue::Text(t) = &mut p.value {
                if let Some(n) = map.get(t.as_str()) {
                    *t = n.clone();
                }
            }
        }
    }
    for c in inst.children.iter_mut() {
        apply_map(c, map);
    }
}

fn max_numeric_id(roots: &[Instance]) -> usize {
    fn go(i: &Instance, m: &mut usize) {
        if let Some(n) = i.id.strip_prefix("instance-").and_then(|s| s.parse::<usize>().ok()) {
            *m = (*m).max(n);
        }
        for c in &i.children {
            go(c, m);
        }
    }
    let mut m = 0;
    for r in roots {
        go(r, &mut m);
    }
    m
}

fn contains_path(ancestor: &[usize], p: &[usize]) -> bool {
    p.len() >= ancestor.len() && &p[..ancestor.len()] == ancestor
}

// ------------------------------------------------------------------ model of the UI

#[derive(Clone, Copy, PartialEq)]
enum Focus {
    Explorer,
    Props,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Edit,
    Rename,
    Cut,
    Copy,
    Paste,
    Duplicate,
    Add,
    Insert,
    Delete,
}

struct Row {
    path: Vec<usize>,
    depth: usize,
    has_children: bool,
    open: bool,
    id: String,
    name: String,
    class: String,
}

struct Clip {
    items: Vec<Instance>,
    cut: bool,
}

struct Menu {
    items: Vec<(Action, &'static str)>,
    sel: usize,
}

enum Purpose {
    Rename(String),
    EditProp(String, String),
    NewProp(String, String),
    Insert(Option<String>),
    Add(String),
    Tags(String),
    Run,
    AddPackage,
}

struct Input {
    title: String,
    buf: Vec<char>,
    cur: usize,
    purpose: Purpose,
}

enum ConfirmKind {
    Delete(String),
    Quit,
    Overwrite,
    Reload,
    /// Save, then run this stewdio command.
    Run(Vec<String>),
}

enum Mode {
    Normal,
    Menu(Menu),
    Input(Input),
    Confirm(String, ConfirmKind),
    Editor(Box<Editor>, String),
    /// Live filter; remembers what was selected before.
    Filter(String),
    Palette(String, usize),
    Help,
    /// An open top bar menu: which one, and the highlighted entry.
    Bar(usize, usize),
    /// A stewdio command running inside the TUI.
    Console(Box<Console>),
}

#[derive(Clone)]
enum PKind {
    Name,
    Class,
    Id,
    Tags,
    Source,
    Prop(String),
    Unset(String),
    Header,
}

struct PRow {
    key: String,
    val: String,
    kind: PKind,
    default: bool,
}

fn summarize(v: &PropValue) -> String {
    match v {
        PropValue::Text(t) => t.replace('\n', "⏎"),
        PropValue::Fields(f) => f
            .iter()
            .map(|(k, x)| match x {
                PropValue::Text(t) => format!("{k}={t}"),
                PropValue::Fields(_) => format!("{k}={{…}}"),
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// Value text for a set property; enum tokens show their name when the API data knows it.
fn display_value(api: Option<&Api>, class: &str, p: &Property) -> String {
    if let (Some(a), PropValue::Text(t)) = (api, &p.value) {
        if p.ty == "token" {
            if let Some(ap) = a.find_prop(class, api::dump_name(&p.name)) {
                if ap.cat == "Enum" {
                    if let Some(label) = t.trim().parse::<i64>().ok().and_then(|n| a.enum_label(&ap.ty, n)) {
                        return format!("{label} ({t})");
                    }
                }
            }
        }
    }
    summarize(&p.value)
}

/// Text shown when editing a property (enum names instead of numbers when known).
fn edit_initial(api: Option<&Api>, class: &str, p: &Property) -> Option<String> {
    if let (Some(a), PropValue::Text(t)) = (api, &p.value) {
        if p.ty == "token" {
            if let Some(ap) = a.find_prop(class, api::dump_name(&p.name)) {
                if let Some(label) = t.trim().parse::<i64>().ok().and_then(|n| a.enum_label(&ap.ty, n)) {
                    return Some(label.to_string());
                }
            }
        }
    }
    editable_text(&p.value)
}

fn prop_row(key: &str, val: String, kind: PKind, default: bool) -> PRow {
    PRow { key: key.to_string(), val, kind, default }
}

fn prop_rows(inst: &Instance, api: Option<&Api>) -> Vec<PRow> {
    let mut rows = vec![
        prop_row("Name", inst.name.clone(), PKind::Name, false),
        prop_row("ClassName", inst.class.clone(), PKind::Class, false),
        prop_row("$id", inst.id.clone(), PKind::Id, false),
        prop_row("Tags", inst.tags.join(", "), PKind::Tags, false),
    ];
    if is_script_class(&inst.class) {
        let n = inst.source.as_ref().map(|s| s.lines().count()).unwrap_or(0);
        rows.push(prop_row("Source", format!("({n} lines) Enter to open the editor"), PKind::Source, false));
    }
    let known = api.filter(|a| a.classes.contains_key(&inst.class));
    match known {
        None => {
            for p in &inst.properties {
                rows.push(prop_row(&p.name, format!("{}  <{}>", summarize(&p.value), p.ty), PKind::Prop(p.name.clone()), false));
            }
        }
        Some(a) => {
            let mut set: HashMap<String, &Property> = HashMap::new();
            for p in &inst.properties {
                set.insert(api::dump_name(&p.name).to_string(), p);
            }
            let mut by_cat: BTreeMap<String, Vec<(&str, &ApiProp)>> = BTreeMap::new();
            let mut seen: HashSet<&str> = HashSet::new();
            for (name, ap) in a.chain_props(&inst.class) {
                if !ap.save || ap.read_only || matches!(name, "Name" | "Source" | "Tags") || !seen.insert(name) {
                    continue;
                }
                let cat = if ap.category.is_empty() { "Properties".to_string() } else { ap.category.clone() };
                by_cat.entry(cat).or_default().push((name, ap));
            }
            for (cat, mut items) in by_cat {
                items.sort_by(|x, y| x.0.cmp(y.0));
                rows.push(prop_row(&cat, String::new(), PKind::Header, false));
                for (name, ap) in items {
                    match set.remove(name) {
                        Some(p) => rows.push(prop_row(
                            name,
                            format!("{}  <{}>", display_value(api, &inst.class, p), p.ty),
                            PKind::Prop(p.name.clone()),
                            false,
                        )),
                        None => {
                            let shown = match api::default_value(a, &inst.class, name, ap) {
                                Some((ty, v)) => {
                                    let tmp = Property { name: name.to_string(), ty, value: v };
                                    format!("{}  (default)", display_value(api, &inst.class, &tmp))
                                }
                                None => format!("-  <{}>", ap.ty),
                            };
                            rows.push(prop_row(name, shown, PKind::Unset(name.to_string()), true));
                        }
                    }
                }
            }
            if !set.is_empty() {
                let mut rest: Vec<&Property> = set.into_values().collect();
                rest.sort_by(|a, b| a.name.cmp(&b.name));
                rows.push(prop_row("Other", String::new(), PKind::Header, false));
                for p in rest {
                    rows.push(prop_row(&p.name, format!("{}  <{}>", summarize(&p.value), p.ty), PKind::Prop(p.name.clone()), false));
                }
            }
        }
    }
    rows
}

/// Enum names typed by the user ("Wood") become the numeric token Roblox stores.
fn resolve_enum_text(api: Option<&Api>, class: &str, name: &str, text: &str) -> String {
    if let Some(a) = api {
        if let Some(ap) = a.find_prop(class, api::dump_name(name)) {
            if ap.cat == "Enum" && text.trim().parse::<i64>().is_err() {
                if let Some(v) = a.enum_value(&ap.ty, text.trim()) {
                    return v.to_string();
                }
            }
        }
    }
    text.to_string()
}

/// Create a property that was not set yet (starting from its default, or a neutral value) and apply `text`.
fn create_prop(api: &Api, inst: &mut Instance, name: &str, text: &str, ids: &HashSet<String>) -> Result<(), String> {
    let ap = api.find_prop(&inst.class, name).ok_or_else(|| "unknown property".to_string())?;
    let (ty, value) = api::default_value(api, &inst.class, name, ap)
        .or_else(|| api::zero_value(api, ap))
        .ok_or_else(|| format!("{name} ({}) cannot be created here; edit Instance.data.hjson", ap.ty))?;
    inst.properties.push(Property { name: name.to_string(), ty, value });
    let text = resolve_enum_text(Some(api), &inst.class, name, text);
    if let Err(e) = apply_prop_edit(inst, name, &text, ids) {
        inst.properties.pop();
        return Err(e);
    }
    // normalize aliases (Size -> size, Color -> Color3uint8, ...)
    let mut tmp = inst.clone();
    tmp.children.clear();
    let fill = api::process(Some(api), std::slice::from_mut(&mut tmp), api::Mode::Normalize);
    if let Some(e) = fill.errors.first() {
        inst.properties.pop();
        return Err(e.clone());
    }
    inst.properties = tmp.properties;
    Ok(())
}

fn apply_prop_edit(inst: &mut Instance, name: &str, input: &str, ids: &HashSet<String>) -> Result<(), String> {
    let p = inst
        .properties
        .iter_mut()
        .find(|p| p.name == name)
        .ok_or_else(|| "property not found".to_string())?;
    let ty = p.ty.clone();
    match &mut p.value {
        PropValue::Text(t) => {
            let v = input.trim();
            match ty.as_str() {
                "bool" => {
                    if v != "true" && v != "false" {
                        return Err("expected true or false".into());
                    }
                }
                "int" | "int64" | "token" | "BrickColor" => {
                    v.parse::<i64>().map_err(|_| "expected an integer".to_string())?;
                }
                "float" | "double" => {
                    v.parse::<f64>().map_err(|_| "expected a number".to_string())?;
                }
                "Color3uint8" => {
                    v.parse::<u32>().map_err(|_| "expected an unsigned integer".to_string())?;
                }
                "Ref" => {
                    if v != "null" && !ids.contains(v) {
                        return Err(format!("no instance with $id '{v}' (or use null)"));
                    }
                }
                _ => {}
            }
            *t = if matches!(ty.as_str(), "string" | "ProtectedString" | "Content" | "BinaryString" | "NumberSequence" | "ColorSequence" | "NumberRange") {
                input.to_string()
            } else {
                v.to_string()
            };
            Ok(())
        }
        PropValue::Fields(fields) => {
            let mut parsed: Vec<(String, String)> = Vec::new();
            for part in input.split_whitespace() {
                let (k, v) = part.split_once('=').ok_or_else(|| format!("expected key=value, got '{part}'"))?;
                parsed.push((k.to_string(), v.to_string()));
            }
            for (k, v) in parsed {
                match fields.iter_mut().find(|(n, _)| n.as_str() == k) {
                    Some((_, PropValue::Text(t))) => *t = v,
                    Some(_) => return Err(format!("'{k}' is nested; edit Instance.data.hjson instead")),
                    None => return Err(format!("unknown field '{k}'")),
                }
            }
            Ok(())
        }
    }
}

fn editable_text(v: &PropValue) -> Option<String> {
    match v {
        PropValue::Text(t) => Some(t.clone()),
        PropValue::Fields(f) => {
            let mut parts = Vec::new();
            for (k, x) in f {
                match x {
                    PropValue::Text(t) => parts.push(format!("{k}={t}")),
                    PropValue::Fields(_) => return None,
                }
            }
            Some(parts.join(" "))
        }
    }
}

struct App {
    editor: editorcmd::Choice,
    /// Script waiting to be opened in the external editor by the event loop.
    external: Option<String>,
    /// Set when Quit is chosen with the mouse.
    quit: bool,
    project: Project,
    roots: Vec<Instance>,
    rows: Vec<Row>,
    open: HashSet<String>,
    sel: usize,
    scroll: usize,
    psel: usize,
    pscroll: usize,
    focus: Focus,
    mode: Mode,
    clip: Option<Clip>,
    undo: Vec<Vec<Instance>>,
    dirty: bool,
    status: String,
    status_err: bool,
    api: Option<Api>,
    stale: Option<String>,
    search: String,
    next_id: usize,
    redo: Vec<Vec<Instance>>,
    filter: Option<String>,
    last_click: Option<(usize, std::time::Instant)>,
    /// State of the files when they were last read or written, to notice outside edits.
    stamp: u64,
}

impl App {
    fn new(project: Project, roots: Vec<Instance>, api: Option<Api>) -> App {
        let stale = api::stale_hint(api.as_ref());
        let next_id = max_numeric_id(&roots);
        let mut open = HashSet::new();
        for r in &roots {
            open.insert(r.id.clone());
        }
        let mut a = App {
            editor: editorcmd::Choice::Builtin,
            external: None,
            quit: false,
            project,
            roots,
            rows: Vec::new(),
            open,
            sel: 0,
            scroll: 0,
            psel: 0,
            pscroll: 0,
            focus: Focus::Explorer,
            mode: Mode::Normal,
            clip: None,
            undo: Vec::new(),
            dirty: false,
            status: String::new(),
            status_err: false,
            api,
            stale,
            search: String::new(),
            next_id,
            redo: Vec::new(),
            filter: None,
            last_click: None,
            stamp: 0,
        };
        a.stamp = a.disk_stamp();
        a.rebuild();
        a
    }

    fn walk(list: &[Instance], path: &mut Vec<usize>, depth: usize, open: &HashSet<String>, rows: &mut Vec<Row>) {
        for (i, inst) in list.iter().enumerate() {
            path.push(i);
            let is_open = open.contains(&inst.id);
            rows.push(Row {
                path: path.clone(),
                depth,
                has_children: !inst.children.is_empty(),
                open: is_open,
                id: inst.id.clone(),
                name: inst.name.clone(),
                class: inst.class.clone(),
            });
            if is_open && !inst.children.is_empty() {
                Self::walk(&inst.children, path, depth + 1, open, rows);
            }
            path.pop();
        }
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        match self.filter.as_deref().filter(|q| !q.is_empty()) {
            Some(q) => {
                view::filtered_rows(&self.roots, q, &mut Vec::new(), 0, &mut rows);
            }
            None => Self::walk(&self.roots, &mut Vec::new(), 0, &self.open, &mut rows),
        }
        self.rows = rows;
        if self.rows.is_empty() {
            self.sel = 0;
        } else if self.sel >= self.rows.len() {
            self.sel = self.rows.len() - 1;
        }
    }

    fn select_id(&mut self, id: &str) {
        if let Some(i) = self.rows.iter().position(|r| r.id == id) {
            self.sel = i;
        }
    }

    fn selected(&self) -> Option<&Instance> {
        let r = self.rows.get(self.sel)?;
        get(&self.roots, &r.path)
    }

    fn selected_id(&self) -> Option<String> {
        self.rows.get(self.sel).map(|r| r.id.clone())
    }

    fn say(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        self.status_err = false;
    }

    fn fail(&mut self, msg: impl Into<String>) {
        self.status = msg.into();
        self.status_err = true;
    }

    fn snapshot(&mut self) {
        self.undo.push(self.roots.clone());
        if self.undo.len() > 40 {
            self.undo.remove(0);
        }
        self.redo.clear();
        self.dirty = true;
    }

    fn fresh_id(&mut self) -> String {
        self.next_id += 1;
        format!("instance-{:03}", self.next_id)
    }

    fn clone_fresh(&mut self, inst: &Instance) -> Instance {
        let mut map = HashMap::new();
        let mut next = self.next_id;
        collect_map(inst, &mut next, &mut map);
        self.next_id = next;
        let mut c = inst.clone();
        apply_map(&mut c, &map);
        c
    }

    // ------------------------------------------------------------ actions

    fn menu_items(&self) -> Vec<(Action, &'static str)> {
        let mut v = vec![(Action::Edit, "Edit"), (Action::Rename, "Rename"), (Action::Cut, "Cut"), (Action::Copy, "Copy")];
        if self.clip.is_some() {
            v.push((Action::Paste, "Paste (Ctrl+P)"));
        }
        v.push((Action::Duplicate, "Duplicate (Ctrl+D)"));
        v.push((Action::Add, "Add (sibling below)"));
        v.push((Action::Insert, "Insert child"));
        v.push((Action::Delete, "Delete"));
        v
    }

    fn open_menu(&mut self) {
        if self.rows.is_empty() {
            self.mode = Mode::Input(Input {
                title: "Insert instance (class name)".into(),
                buf: Vec::new(),
                cur: 0,
                purpose: Purpose::Insert(None),
            });
            return;
        }
        self.mode = Mode::Menu(Menu { items: self.menu_items(), sel: 0 });
    }

    fn prompt(&mut self, title: &str, initial: &str, purpose: Purpose) {
        let buf: Vec<char> = initial.chars().collect();
        let cur = buf.len();
        self.mode = Mode::Input(Input { title: title.to_string(), buf, cur, purpose });
    }

    fn do_action(&mut self, a: Action) {
        let id = match self.selected_id() {
            Some(i) => i,
            None => return,
        };
        let inst = match self.selected() {
            Some(i) => i.clone(),
            None => return,
        };
        match a {
            Action::Edit => {
                if is_script_class(&inst.class) {
                    self.open_editor(&id);
                } else {
                    self.focus = Focus::Props;
                    self.psel = 0;
                    self.pscroll = 0;
                    self.say("Properties: Up/Down select, Enter edits, Esc/Tab returns to the explorer");
                }
            }
            Action::Rename => self.prompt("Rename", &inst.name, Purpose::Rename(id)),
            Action::Copy => {
                self.clip = Some(Clip { items: vec![inst.clone()], cut: false });
                self.say(format!("Copied '{}'", inst.name));
            }
            Action::Cut => {
                self.clip = Some(Clip { items: vec![inst.clone()], cut: true });
                self.say(format!("Cut '{}' (Ctrl+P to paste it)", inst.name));
            }
            Action::Paste => self.paste(),
            Action::Duplicate => self.duplicate(),
            Action::Add => self.prompt("Add instance below (class name)", &inst.class, Purpose::Add(id)),
            Action::Insert => self.prompt("Insert child (class name)", "Part", Purpose::Insert(Some(id))),
            Action::Delete => {
                let n = inst.count() - 1;
                let msg = if n > 0 {
                    format!("Delete '{}' and its {} descendant(s)?", inst.name, n)
                } else {
                    format!("Delete '{}'?", inst.name)
                };
                self.mode = Mode::Confirm(msg, ConfirmKind::Delete(id));
            }
        }
    }

    fn open_editor(&mut self, id: &str) {
        if let Some(path) = find_path(&self.roots, id) {
            if let Some(inst) = get(&self.roots, &path) {
                if self.editor == editorcmd::Choice::Builtin {
                    let ed = Editor::new(&inst.name, inst.source.as_deref().unwrap_or(""));
                    self.mode = Mode::Editor(Box::new(ed), id.to_string());
                } else {
                    self.external = Some(id.to_string());
                }
            }
        }
    }

    fn delete(&mut self, id: &str) {
        if let Some(path) = find_path(&self.roots, id) {
            self.snapshot();
            if let Some(removed) = remove_at(&mut self.roots, &path) {
                let mut dead = HashSet::new();
                collect_ids(&removed, &mut dead);
                for r in self.roots.iter_mut() {
                    null_refs(r, &dead);
                }
                self.say(format!("Deleted '{}'", removed.name));
            }
            self.rebuild();
        }
    }

    fn paste(&mut self) {
        let clip = match self.clip.take() {
            Some(c) => c,
            None => {
                self.fail("Nothing to paste");
                return;
            }
        };
        let target_path: Vec<usize> = self.rows.get(self.sel).map(|r| r.path.clone()).unwrap_or_default();
        if clip.cut {
            // refuse to move an instance into itself
            let mut bad = false;
            for it in &clip.items {
                if let Some(src) = find_path(&self.roots, &it.id) {
                    if contains_path(&src, &target_path) {
                        bad = true;
                    }
                }
            }
            if bad {
                self.clip = Some(clip);
                self.fail("Cannot paste an instance into itself");
                return;
            }
        }
        self.snapshot();
        let mut pasted: Vec<Instance> = Vec::new();
        for it in &clip.items {
            if clip.cut {
                if let Some(src) = find_path(&self.roots, &it.id) {
                    if let Some(moved) = remove_at(&mut self.roots, &src) {
                        pasted.push(moved);
                    }
                }
            } else {
                let c = self.clone_fresh(it);
                pasted.push(c);
            }
        }
        // the target path may have shifted after removing cut items; locate it again by id
        let target_id = self.rows.get(self.sel).map(|r| r.id.clone());
        let new_path = target_id.and_then(|id| find_path(&self.roots, &id)).unwrap_or_default();
        let n = pasted.len();
        let mut last_id = None;
        if let Some(list) = if new_path.is_empty() {
            Some(&mut self.roots)
        } else {
            get_mut(&mut self.roots, &new_path).map(|i| &mut i.children)
        } {
            for p in pasted {
                last_id = Some(p.id.clone());
                list.push(p);
            }
        }
        if let Some(id) = self.rows.get(self.sel).map(|r| r.id.clone()) {
            self.open.insert(id);
        }
        self.rebuild();
        if let Some(id) = last_id {
            self.select_id(&id);
        }
        if clip.cut {
            self.clip = None;
        } else {
            self.clip = Some(clip);
        }
        self.say(format!("Pasted {n} instance(s)"));
    }

    fn duplicate(&mut self) {
        let inst = match self.selected() {
            Some(i) => i.clone(),
            None => return,
        };
        let path = match find_path(&self.roots, &inst.id) {
            Some(p) => p,
            None => return,
        };
        let copy = self.clone_fresh(&inst);
        let new_id = copy.id.clone();
        self.snapshot();
        if let Some((last, parent)) = path.split_last() {
            if let Some(list) = children_mut(&mut self.roots, parent) {
                let at = (*last + 1).min(list.len());
                list.insert(at, copy);
            }
        }
        self.rebuild();
        self.select_id(&new_id);
        self.say(format!("Duplicated '{}'", inst.name));
    }

    fn move_psel(&mut self, dir: isize) {
        let rows = match self.selected() {
            Some(i) => prop_rows(i, self.api.as_ref()),
            None => return,
        };
        let mut i = self.psel as isize;
        loop {
            i += dir;
            if i < 0 || i as usize >= rows.len() {
                return;
            }
            if !matches!(rows[i as usize].kind, PKind::Header) {
                self.psel = i as usize;
                return;
            }
        }
    }

    fn reset_prop(&mut self) {
        let inst = match self.selected() {
            Some(i) => i.clone(),
            None => return,
        };
        let rows = prop_rows(&inst, self.api.as_ref());
        let name = match rows.get(self.psel).map(|r| r.kind.clone()) {
            Some(PKind::Prop(n)) => n,
            _ => {
                self.fail("Only properties that are set can be reset to their default");
                return;
            }
        };
        self.snapshot();
        if let Some(path) = find_path(&self.roots, &inst.id) {
            if let Some(i) = get_mut(&mut self.roots, &path) {
                i.properties.retain(|p| p.name != name);
            }
        }
        let count = self.selected().map(|i| prop_rows(i, self.api.as_ref()).len()).unwrap_or(1);
        self.psel = self.psel.min(count.saturating_sub(1));
        self.say(format!("{name} reset to its default"));
    }

    fn begin_new_prop(&mut self, inst: &Instance, name: &str) {
        let res: Result<String, String> = (|| {
            let api = self.api.as_ref().ok_or("Roblox API data is not installed (run `stewdio api update`)")?;
            let ap = api.find_prop(&inst.class, name).ok_or("unknown property")?;
            let (ty, value) = api::default_value(api, &inst.class, name, ap)
                .or_else(|| api::zero_value(api, ap))
                .ok_or_else(|| format!("{name} ({}) cannot be created here; edit Instance.data.hjson", ap.ty))?;
            let tmp = Property { name: name.to_string(), ty, value };
            edit_initial(Some(api), &inst.class, &tmp).ok_or_else(|| "nested value; edit Instance.data.hjson".to_string())
        })();
        match res {
            Ok(text) => self.prompt(&format!("Set {name}"), &text, Purpose::NewProp(inst.id.clone(), name.to_string())),
            Err(e) => self.fail(e),
        }
    }

    /// Validate a class name (syntax + the API database when available).
    fn check_class(&mut self, class: &str) -> Option<String> {
        let class = class.trim().to_string();
        if class.is_empty() || !class.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            self.fail("Invalid class name");
            return None;
        }
        let unknown = match &self.api {
            Some(api) if !api.classes.contains_key(&class) => Some(
                util::suggest(&class, api.classes.keys().map(|s| s.as_str()))
                    .map(|s| format!(" (did you mean '{s}'?)"))
                    .unwrap_or_default(),
            ),
            _ => None,
        };
        if let Some(hint) = unknown {
            self.fail(format!("Unknown class '{class}'{hint}"));
            return None;
        }
        Some(class)
    }

    fn insert(&mut self, parent: Option<String>, class: &str) {
        let class = match self.check_class(class) {
            Some(c) => c,
            None => return,
        };
        self.snapshot();
        let id = self.fresh_id();
        let inst = Instance::new(&id, &class, &class);
        match parent.and_then(|p| find_path(&self.roots, &p)) {
            Some(path) => {
                if let Some(p) = get_mut(&mut self.roots, &path) {
                    let pid = p.id.clone();
                    p.children.push(inst);
                    self.open.insert(pid);
                }
            }
            None => self.roots.push(inst),
        }
        self.rebuild();
        self.select_id(&id);
        self.say(format!("Inserted {class}"));
    }

    /// Add a new instance as the next sibling of `below`.
    fn add_below(&mut self, below: String, class: &str) {
        let class = match self.check_class(class) {
            Some(c) => c,
            None => return,
        };
        let path = match find_path(&self.roots, &below) {
            Some(p) => p,
            None => {
                self.fail("The selected instance no longer exists");
                return;
            }
        };
        self.snapshot();
        let id = self.fresh_id();
        let inst = Instance::new(&id, &class, &class);
        if let Some((last, parent)) = path.split_last() {
            if let Some(list) = children_mut(&mut self.roots, parent) {
                let at = (*last + 1).min(list.len());
                list.insert(at, inst);
            }
        }
        self.rebuild();
        self.select_id(&id);
        self.say(format!("Added {class} below the selected instance"));
    }

    fn save(&mut self) {
        let result = fsproj::save_project(&self.project.root, self.project.is_model(), &self.roots);
        match result {
            Ok(backup) => {
                self.dirty = false;
                self.stamp = self.disk_stamp();
                match backup {
                    Some(b) => self.say(format!("Saved. Previous version backed up in {}", b.display())),
                    None => self.say("Saved"),
                }
            }
            Err(e) => self.fail(format!("Save failed: {e} (see .stewdio/backup)")),
        }
    }

    fn undo(&mut self) {
        match self.undo.pop() {
            Some(prev) => {
                self.redo.push(std::mem::replace(&mut self.roots, prev));
                self.dirty = true;
                self.rebuild();
                self.say("Undone");
            }
            None => self.fail("Nothing to undo"),
        }
    }

    fn redo(&mut self) {
        match self.redo.pop() {
            Some(next) => {
                self.undo.push(std::mem::replace(&mut self.roots, next));
                self.dirty = true;
                self.rebuild();
                self.say("Redone");
            }
            None => self.fail("Nothing to redo"),
        }
    }

    /// Changes when the instance folders are edited by something else.
    fn disk_stamp(&self) -> u64 {
        let mut dirs: Vec<_> = std::fs::read_dir(&self.project.root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                e.path().is_dir() && !name.starts_with('.') && !["build", "ingredients", "assets"].contains(&name.as_str())
            })
            .map(|e| e.path())
            .collect();
        dirs.sort();
        crate::serve::fingerprint(&dirs)
    }

    /// Saving rewrites every instance file, so ask before replacing outside edits.
    fn save_checked(&mut self) {
        if self.disk_stamp() != self.stamp {
            self.mode = Mode::Confirm(
                "Files changed on disk since they were loaded. Overwrite them with what is in the explorer?".into(),
                ConfirmKind::Overwrite,
            );
        } else {
            self.save();
        }
    }

    fn reload(&mut self) {
        let loaded = fsproj::load(&self.project.root, self.project.is_model());
        if let Some(d) = loaded.diags.iter().find(|d| d.is_error) {
            self.fail(format!("Not reloaded: {}", d.msg));
            return;
        }
        let keep = self.selected_id();
        self.next_id = max_numeric_id(&loaded.roots);
        self.roots = loaded.roots;
        self.undo.clear();
        self.redo.clear();
        self.dirty = false;
        self.stamp = self.disk_stamp();
        self.rebuild();
        if let Some(id) = keep {
            self.select_id(&id);
        }
        self.say("Reloaded from disk");
    }

    fn view_file(&self) -> std::path::PathBuf {
        self.project.root.join(".stewdio").join("explorer-view")
    }

    /// First line: the selected instance; the rest: expanded ones.
    fn remember_view(&self) {
        let mut text = self.selected_id().unwrap_or_default() + "\n";
        let mut open: Vec<&String> = self.open.iter().collect();
        open.sort();
        for id in open {
            text.push_str(id);
            text.push('\n');
        }
        let file = self.view_file();
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(file, text);
    }

    fn restore_view(&mut self) {
        let Ok(text) = std::fs::read_to_string(self.view_file()) else { return };
        let mut lines = text.lines();
        let selected = lines.next().unwrap_or("").to_string();
        self.open = lines.map(str::to_string).collect();
        self.rebuild();
        self.reveal(&selected);
    }

    fn search_next(&mut self) {
        if self.search.is_empty() {
            return;
        }
        let needle = self.search.to_lowercase();
        // search the whole tree in display order, opening ancestors as needed
        fn flat(list: &[Instance], out: &mut Vec<(String, String, Vec<String>)>, anc: &mut Vec<String>) {
            for i in list {
                out.push((i.id.clone(), i.name.to_lowercase(), anc.clone()));
                anc.push(i.id.clone());
                flat(&i.children, out, anc);
                anc.pop();
            }
        }
        let mut all = Vec::new();
        flat(&self.roots, &mut all, &mut Vec::new());
        if all.is_empty() {
            return;
        }
        let cur_id = self.selected_id().unwrap_or_default();
        let start = all.iter().position(|(id, _, _)| *id == cur_id).map(|p| p + 1).unwrap_or(0);
        for off in 0..all.len() {
            let (id, name, anc) = &all[(start + off) % all.len()];
            if name.contains(&needle) {
                for a in anc {
                    self.open.insert(a.clone());
                }
                let id = id.clone();
                self.rebuild();
                self.select_id(&id);
                self.say(format!("Found '{}'", self.search));
                return;
            }
        }
        self.fail(format!("No instance named '{}'", self.search));
    }

    fn activate_prop(&mut self) {
        let inst = match self.selected() {
            Some(i) => i.clone(),
            None => return,
        };
        let rows = prop_rows(&inst, self.api.as_ref());
        let row = match rows.get(self.psel) {
            Some(r) => r.clone_row(),
            None => return,
        };
        match row.kind {
            PKind::Header => {}
            PKind::Name => self.prompt("Rename", &inst.name, Purpose::Rename(inst.id.clone())),
            PKind::Class | PKind::Id => self.fail("This field is read-only"),
            PKind::Tags => self.prompt("Tags (comma separated)", &inst.tags.join(", "), Purpose::Tags(inst.id.clone())),
            PKind::Source => self.open_editor(&inst.id),
            PKind::Unset(name) => self.begin_new_prop(&inst, &name),
            PKind::Prop(name) => {
                let value = inst
                    .properties
                    .iter()
                    .find(|p| p.name == name)
                    .and_then(|p| edit_initial(self.api.as_ref(), &inst.class, p));
                match value {
                    Some(v) => self.prompt(&format!("Edit {name}"), &v, Purpose::EditProp(inst.id.clone(), name)),
                    None => self.fail("Nested value; edit Instance.data.hjson to change it"),
                }
            }
        }
    }

    fn submit_input(&mut self, purpose: Purpose, text: String) {
        match purpose {
            Purpose::Rename(id) => {
                if let Some(path) = find_path(&self.roots, &id) {
                    self.snapshot();
                    if let Some(i) = get_mut(&mut self.roots, &path) {
                        i.name = text;
                    }
                    self.rebuild();
                    self.say("Renamed");
                }
            }
            Purpose::Tags(id) => {
                if let Some(path) = find_path(&self.roots, &id) {
                    self.snapshot();
                    if let Some(i) = get_mut(&mut self.roots, &path) {
                        i.tags = text.split(',').map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();
                    }
                    self.say("Tags updated");
                }
            }
            Purpose::EditProp(id, name) => {
                let ids = all_ids(&self.roots);
                if let Some(path) = find_path(&self.roots, &id) {
                    let before = self.roots.clone();
                    let class = get(&self.roots, &path).map(|i| i.class.clone()).unwrap_or_default();
                    let text = resolve_enum_text(self.api.as_ref(), &class, &name, &text);
                    let result = match get_mut(&mut self.roots, &path) {
                        Some(i) => apply_prop_edit(i, &name, &text, &ids),
                        None => Err("instance vanished".to_string()),
                    };
                    match result {
                        Ok(()) => {
                            self.undo.push(before);
                            self.dirty = true;
                            self.say(format!("{name} updated"));
                        }
                        Err(e) => self.fail(format!("{name}: {e}")),
                    }
                }
            }
            Purpose::NewProp(id, name) => {
                let ids = all_ids(&self.roots);
                if let Some(path) = find_path(&self.roots, &id) {
                    let before = self.roots.clone();
                    let api = self.api.take();
                    let result = match (&api, get_mut(&mut self.roots, &path)) {
                        (Some(a), Some(i)) => create_prop(a, i, &name, &text, &ids),
                        _ => Err("Roblox API data is not installed".to_string()),
                    };
                    self.api = api;
                    match result {
                        Ok(()) => {
                            self.undo.push(before);
                            self.dirty = true;
                            self.say(format!("{name} set"));
                        }
                        Err(e) => self.fail(format!("{name}: {e}")),
                    }
                }
            }
            Purpose::Insert(parent) => self.insert(parent, &text),
            Purpose::Add(id) => self.add_below(id, &text),
            Purpose::Run => self.request_tool(split_args(&text)),
            Purpose::AddPackage => {
                let typed = split_args(&text);
                if !typed.is_empty() {
                    let mut args = vec!["stewally".to_string(), "add".to_string()];
                    args.extend(typed);
                    self.request_tool(args);
                }
            }
        }
    }

    // ------------------------------------------------------------ stewdio commands

    /// Commands read the project from disk, so unsaved changes are saved first.
    fn request_tool(&mut self, mut args: Vec<String>) {
        if args.first().is_some_and(|a| a == "stewdio") {
            args.remove(0);
        }
        match args.first().map(String::as_str) {
            None => {}
            Some("explorer") => self.fail("The explorer is already open"),
            Some("edit") => self.fail("Open the script from the tree instead"),
            Some("settings") if args.get(1).is_some_and(|a| a == "edit") => self.fail("Use Project settings in the File menu instead"),
            Some(_) if self.dirty => {
                let msg = if self.disk_stamp() != self.stamp {
                    "Files also changed on disk. Overwrite them with your changes, then run the command?"
                } else {
                    "Save your changes, then run the command?"
                };
                self.mode = Mode::Confirm(msg.into(), ConfirmKind::Run(args));
            }
            Some(_) => self.start_tool(args),
        }
    }

    fn start_tool(&mut self, args: Vec<String>) {
        match Console::start(args, &self.project.root) {
            Ok(c) => self.mode = Mode::Console(Box::new(c)),
            Err(e) => self.fail(format!("Cannot run the command: {e}")),
        }
    }

    /// Pick up whatever a finished command changed.
    fn after_tool(&mut self, args: &[String], ok: bool) {
        match Project::load(&self.project.root) {
            Ok(p) => self.project = p,
            Err(e) => return self.fail(e.message),
        }
        self.api = Api::load();
        if self.disk_stamp() != self.stamp {
            self.clip = None;
            self.reload();
            if self.status_err {
                return;
            }
        }
        let shown = format!("stewdio {}", args.join(" "));
        if ok {
            self.say(format!("Finished: {shown}"));
        } else {
            self.fail(format!("Failed: {shown}"));
        }
    }

    fn close_console(&mut self, console: Box<Console>) {
        self.after_tool(&console.args, console.done == Some(true));
    }

    fn console_running(&self) -> bool {
        matches!(&self.mode, Mode::Console(c) if c.done.is_none())
    }

    fn tick(&mut self) -> bool {
        match &mut self.mode {
            Mode::Console(c) => c.tick(),
            _ => false,
        }
    }

    // ------------------------------------------------------------ input

    fn on_key(&mut self, k: KeyEvent) -> bool {
        let mode = std::mem::replace(&mut self.mode, Mode::Normal);
        match mode {
            Mode::Normal => return self.key_normal(k),
            Mode::Menu(m) => self.key_menu(m, k),
            Mode::Input(i) => self.key_input(i, k),
            Mode::Confirm(msg, kind) => return self.key_confirm(msg, kind, k),
            Mode::Editor(ed, id) => self.key_editor(ed, id, k),
            Mode::Filter(back) => self.key_filter(back, k),
            Mode::Palette(q, sel) => return self.key_palette(q, sel, k),
            Mode::Help => {}
            Mode::Bar(menu, sel) => return self.key_bar(menu, sel, k),
            Mode::Console(mut c) => {
                if c.on_key(k) {
                    self.close_console(c);
                } else {
                    self.mode = Mode::Console(c);
                }
            }
        }
        false
    }

    fn key_normal(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl {
            match k.code {
                KeyCode::Char('p') => self.paste(),
                KeyCode::Char('d') => self.duplicate(),
                KeyCode::Char('s') => self.save_checked(),
                KeyCode::Char('y') => self.redo(),
                KeyCode::Char('k') => self.mode = Mode::Palette(String::new(), 0),
                KeyCode::Char('z') => self.undo(),
                KeyCode::Char('c') | KeyCode::Char('q') => return self.try_quit(),
                _ => {}
            }
            return false;
        }
        match k.code {
            KeyCode::Char('?') | KeyCode::F(1) => self.mode = Mode::Help,
            KeyCode::Char(':') => self.mode = Mode::Palette(String::new(), 0),
            KeyCode::Char('m') | KeyCode::F(10) => self.mode = Mode::Bar(0, 0),
            KeyCode::F(5) => return self.run_command(view::Cmd::Reload),
            _ => {}
        }
        if matches!(k.code, KeyCode::Char('?' | ':' | 'm') | KeyCode::F(1) | KeyCode::F(5) | KeyCode::F(10)) {
            return false;
        }
        match self.focus {
            Focus::Explorer => self.key_explorer(k),
            Focus::Props => {
                self.key_props(k);
                false
            }
        }
    }

    fn try_quit(&mut self) -> bool {
        if self.dirty {
            self.mode = Mode::Confirm("You have unsaved changes. Save before quitting?  (y = save, n = discard, Esc = cancel)".into(), ConfirmKind::Quit);
            false
        } else {
            true
        }
    }

    fn key_explorer(&mut self, k: KeyEvent) -> bool {
        let n = self.rows.len();
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.sel = self.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                if self.sel + 1 < n {
                    self.sel += 1;
                }
            }
            KeyCode::PageUp => self.sel = self.sel.saturating_sub(10),
            KeyCode::PageDown => self.sel = (self.sel + 10).min(n.saturating_sub(1)),
            KeyCode::Home => self.sel = 0,
            KeyCode::End => self.sel = n.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => {
                if let Some(r) = self.rows.get(self.sel) {
                    if r.has_children {
                        if !r.open {
                            let id = r.id.clone();
                            self.open.insert(id);
                            self.rebuild();
                        } else if self.sel + 1 < n {
                            self.sel += 1;
                        }
                    }
                }
            }
            KeyCode::Left | KeyCode::Char('h') => {
                if let Some(r) = self.rows.get(self.sel) {
                    if r.has_children && r.open {
                        let id = r.id.clone();
                        self.open.remove(&id);
                        self.rebuild();
                    } else if r.path.len() > 1 {
                        let parent: Vec<usize> = r.path[..r.path.len() - 1].to_vec();
                        if let Some(p) = self.rows.iter().position(|x| x.path == parent) {
                            self.sel = p;
                        }
                    }
                }
            }
            KeyCode::Enter => self.activate_row(),
            KeyCode::Char(' ') => self.open_menu(),
            KeyCode::Tab => self.focus = Focus::Props,
            KeyCode::Delete | KeyCode::Char('d') => self.do_action(Action::Delete),
            KeyCode::F(2) | KeyCode::Char('r') => self.do_action(Action::Rename),
            KeyCode::Char('c') => self.do_action(Action::Copy),
            KeyCode::Char('x') => self.do_action(Action::Cut),
            KeyCode::Char('e') => self.do_action(Action::Edit),
            KeyCode::Char('a') => self.do_action(Action::Add),
            KeyCode::Char('i') | KeyCode::Insert => self.do_action(Action::Insert),
            KeyCode::Char('/') => self.start_filter(),
            KeyCode::Char('n') => self.search_next(),
            KeyCode::Char('*') => {
                // expand everything
                let mut ids = HashSet::new();
                for r in &self.roots {
                    collect_ids(r, &mut ids);
                }
                self.open = ids;
                self.rebuild();
            }
            KeyCode::Char('-') => {
                self.open.clear();
                self.rebuild();
                self.sel = 0;
            }
            KeyCode::Char('q') | KeyCode::Esc => return self.try_quit(),
            _ => {}
        }
        self.psel = 0;
        false
    }

    fn key_props(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_psel(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_psel(1),
            KeyCode::PageUp => {
                for _ in 0..8 {
                    self.move_psel(-1);
                }
            }
            KeyCode::PageDown => {
                for _ in 0..8 {
                    self.move_psel(1);
                }
            }
            KeyCode::Enter | KeyCode::Char(' ') => self.activate_prop(),
            KeyCode::Delete | KeyCode::Char('r') => self.reset_prop(),
            KeyCode::Tab | KeyCode::Esc => self.focus = Focus::Explorer,
            _ => {}
        }
    }

    fn key_menu(&mut self, mut m: Menu, k: KeyEvent) {
        match k.code {
            KeyCode::Up => m.sel = m.sel.saturating_sub(1),
            KeyCode::Down => {
                if m.sel + 1 < m.items.len() {
                    m.sel += 1;
                }
            }
            KeyCode::Esc => return,
            KeyCode::Enter | KeyCode::Char(' ') => {
                let a = m.items[m.sel].0;
                self.do_action(a);
                return;
            }
            _ => {}
        }
        self.mode = Mode::Menu(m);
    }

    fn key_input(&mut self, mut i: Input, k: KeyEvent) {
        match k.code {
            KeyCode::Esc => return,
            KeyCode::Enter => {
                let text: String = i.buf.iter().collect();
                self.submit_input(i.purpose, text);
                return;
            }
            KeyCode::Left => i.cur = i.cur.saturating_sub(1),
            KeyCode::Right => i.cur = (i.cur + 1).min(i.buf.len()),
            KeyCode::Home => i.cur = 0,
            KeyCode::End => i.cur = i.buf.len(),
            KeyCode::Backspace => {
                if i.cur > 0 {
                    i.buf.remove(i.cur - 1);
                    i.cur -= 1;
                }
            }
            KeyCode::Delete => {
                if i.cur < i.buf.len() {
                    i.buf.remove(i.cur);
                }
            }
            KeyCode::Char(c) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                i.buf.insert(i.cur, c);
                i.cur += 1;
            }
            _ => {}
        }
        self.mode = Mode::Input(i);
    }

    fn key_confirm(&mut self, msg: String, kind: ConfirmKind, k: KeyEvent) -> bool {
        let yes = matches!(k.code, KeyCode::Char('y') | KeyCode::Enter);
        let no = matches!(k.code, KeyCode::Char('n') | KeyCode::Esc);
        match kind {
            ConfirmKind::Overwrite | ConfirmKind::Reload => {
                let overwrite = matches!(kind, ConfirmKind::Overwrite);
                if k.code == KeyCode::Char('y') {
                    if overwrite {
                        self.save();
                    } else {
                        self.reload();
                    }
                } else if !no {
                    self.mode = Mode::Confirm(msg, kind);
                }
                false
            }
            ConfirmKind::Delete(id) => {
                if yes {
                    self.delete(&id);
                } else if !no {
                    self.mode = Mode::Confirm(msg, ConfirmKind::Delete(id));
                }
                false
            }
            ConfirmKind::Run(args) => {
                if k.code == KeyCode::Char('y') {
                    self.save();
                    if !self.dirty {
                        self.start_tool(args);
                    }
                } else if !no {
                    self.mode = Mode::Confirm(msg, ConfirmKind::Run(args));
                }
                false
            }
            ConfirmKind::Quit => {
                if yes {
                    self.save_checked();
                    return !self.dirty;
                }
                if k.code == KeyCode::Char('n') {
                    return true;
                }
                if !no {
                    self.mode = Mode::Confirm(msg, ConfirmKind::Quit);
                }
                false
            }
        }
    }

    fn key_editor(&mut self, mut ed: Box<Editor>, id: String, k: KeyEvent) {
        match ed.on_key(k) {
            EditorEvent::Exit => {
                self.apply_editor(&ed, &id);
                self.say("Script updated (Ctrl+S writes the project to disk)");
                return;
            }
            EditorEvent::Save => {
                self.apply_editor(&ed, &id);
                ed.mark_saved();
            }
            EditorEvent::None => {}
        }
        self.mode = Mode::Editor(ed, id);
    }

    fn run_external(&mut self, id: &str) -> io::Result<()> {
        let Some(inst) = find_path(&self.roots, id).and_then(|p| get(&self.roots, &p)) else {
            return Ok(());
        };
        let (name, src) = (inst.name.clone(), inst.source.clone().unwrap_or_default());
        let kind = script_kind(&inst.class).unwrap_or("module");
        let choice = self.editor.clone();
        match tui::suspend(|| editorcmd::edit_text(&choice, &name, kind, &src))? {
            Ok(new) if new == src => self.say("Script unchanged"),
            Ok(new) => {
                self.apply_text(new, id);
                self.say("Script updated (Ctrl+S writes the project to disk)");
            }
            Err(e) => self.fail(e),
        }
        Ok(())
    }

    fn apply_editor(&mut self, ed: &Editor, id: &str) {
        self.apply_text(ed.text(), id);
    }

    fn apply_text(&mut self, text: String, id: &str) {
        if let Some(path) = find_path(&self.roots, id) {
            let changed = get(&self.roots, &path).map(|i| i.source.as_deref() != Some(text.as_str())).unwrap_or(false);
            if changed {
                self.snapshot();
                if let Some(i) = get_mut(&mut self.roots, &path) {
                    i.source = Some(text);
                }
            }
        }
    }

    fn on_paste(&mut self, s: String) {
        match &mut self.mode {
            Mode::Editor(ed, _) => ed.on_paste(&s),
            Mode::Console(c) => c.on_paste(&s),
            Mode::Filter(_) => {
                let q = self.filter.clone().unwrap_or_default() + s.trim();
                self.set_filter(q);
            }
            Mode::Input(i) => {
                for c in s.chars().filter(|c| *c != '\n' && *c != '\r') {
                    i.buf.insert(i.cur, c);
                    i.cur += 1;
                }
            }
            _ => {}
        }
    }

}

/// Split a typed command line at spaces; quotes keep spaces together.
fn split_args(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut started = false;
    for c in line.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    args.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(cur);
    }
    args
}

impl PRow {
    fn clone_row(&self) -> PRow {
        PRow { key: self.key.clone(), val: self.val.clone(), kind: self.kind.clone(), default: self.default }
    }
}

pub fn run(a: ExplorerArgs) -> CliResult<()> {
    let project = Project::current()?;
    let loaded = fsproj::load(&project.root, project.is_model());
    let errors = loaded.diags.iter().filter(|d| d.is_error).count();
    if errors > 0 {
        for d in loaded.diags.iter().filter(|d| d.is_error) {
            ui::error(&d.msg);
        }
        return Err(CliError::new(
            PROJECT,
            "Fix the errors above first (a partial project could be overwritten when you save)",
        ));
    }
    let database = Api::load();
    let mut app = App::new(project, loaded.roots, database);
    app.editor = editorcmd::configured(a.editor.as_deref());
    app.restore_view();
    let term = Term::enter().map_err(|e| CliError::new(GENERAL, format!("cannot start the terminal UI: {e}")))?;
    let result = event_loop(&mut app);
    drop(term);
    app.remember_view();
    result.map_err(|e| CliError::new(GENERAL, format!("terminal error: {e}")))?;
    Ok(())
}

fn event_loop(app: &mut App) -> io::Result<()> {
    let mut out = io::stdout();
    loop {
        let (w, h) = terminal::size()?;
        let mut scr = Screen::new(w as usize, h as usize);
        app.draw(&mut scr);
        scr.flush(&mut out)?;
        if app.console_running() {
            let mut changed = false;
            while !changed && !event::poll(std::time::Duration::from_millis(80))? {
                changed = app.tick();
            }
            app.tick();
            if !event::poll(std::time::Duration::ZERO)? {
                continue;
            }
        }
        match event::read()? {
            Event::Key(k) => {
                if k.kind == KeyEventKind::Release {
                    continue;
                }
                app.stale = None; // shown until the first key press
                app.status.clear();
                app.status_err = false;
                if app.on_key(k) {
                    return Ok(());
                }
            }
            Event::Mouse(m) => {
                app.on_mouse(m, w as usize, h as usize);
                if app.quit {
                    return Ok(());
                }
            }
            Event::Paste(s) => app.on_paste(s),
            _ => {}
        }
        if let Some(id) = app.external.take() {
            app.run_external(&id)?;
        }
    }
}
