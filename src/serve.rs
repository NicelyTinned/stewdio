//! `stewdio serve`: a server for the Rojo Studio plugin (protocol 5, Rojo 7.7 and newer), and
//! `stewdio edit`. Both work on Stewdio projects and on Rojo projects.
use clap::Args;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::net::{IpAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::editorcmd::{self, Choice};
use crate::error::*;
use crate::hjson::Value;
use crate::model::*;
use crate::project::Project;
use crate::{api, ingredients, fsproj, net, rojo, ui, util};

const PROTOCOL_VERSION: u32 = 5;
const SERVER_VERSION: &str = "7.7.0";
const DEFAULT_PORT: u16 = 34872;
const NO_PARENT: &str = "00000000000000000000000000000000";

#[derive(Args)]
pub struct ServeArgs {
    /// A Rojo project (directory or *.project.json). Default: the current Stewdio project,
    /// or ./default.project.json
    input: Option<PathBuf>,
    /// Port (default: the Rojo project's servePort, else 34872)
    #[arg(long)]
    port: Option<u16>,
    /// Address to listen on. The API has no password: anyone who can reach it can read your scripts
    #[arg(long)]
    address: Option<IpAddr>,
    /// Let the plugin delete Studio instances that are not in the project when it connects
    #[arg(long)]
    delete_unknown: bool,
    /// Never write changes from Studio back to files
    #[arg(long)]
    read_only: bool,
    /// Editor for scripts opened from Studio: system, or a command such as 'code $file'
    #[arg(long)]
    editor: Option<String>,
}

#[derive(Args)]
pub struct EditArgs {
    /// Script name or path, such as Main or ServerScriptService/Main
    script: String,
    /// system, or a command such as 'nvim $file' (default: the editor.command setting)
    #[arg(long)]
    editor: Option<String>,
}

// ----------------------------------------------------------------- source

enum Source {
    Stewdio(PathBuf),
    Rojo(PathBuf),
}

struct Snapshot {
    name: String,
    roots: Vec<Instance>,
    is_place: bool,
    watch: Vec<PathBuf>,
    project: Value,
    warnings: Vec<String>,
}

fn find_source(input: Option<&Path>) -> CliResult<Source> {
    if let Some(p) = input {
        return Ok(Source::Rojo(rojo::project_file(p)));
    }
    match Project::current() {
        Ok(p) => Ok(Source::Stewdio(p.root)),
        Err(e) if Path::new("default.project.json").is_file() => {
            let _ = e;
            Ok(Source::Rojo(PathBuf::from("default.project.json")))
        }
        Err(e) => Err(e),
    }
}

/// Fails if anything could not be read, so a half-saved file never turns into deletions in Studio.
fn load(source: &Source) -> CliResult<Snapshot> {
    match source {
        Source::Stewdio(root) => {
            let p = Project::load(root)?;
            let l = fsproj::load(&p.root, p.is_model());
            if let Some(d) = l.diags.iter().find(|d| d.is_error) {
                return Err(CliError::new(PROJECT, d.msg.clone()));
            }
            Ok(Snapshot {
                name: p.file.project.name.clone(),
                is_place: !p.is_model(),
                roots: l.roots,
                watch: std::iter::once(p.root).chain(p.universe.map(|u| u.join(crate::universe::PACKAGES))).collect(),
                project: Value::Null,
                warnings: l.diags.into_iter().map(|d| d.msg).collect(),
            })
        }
        Source::Rojo(file) => {
            let t = rojo::load(file, None)?;
            if t.broken {
                return Err(CliError::new(PARSE, t.warnings.join("; ")));
            }
            Ok(Snapshot {
                name: t.name,
                roots: t.roots,
                is_place: t.is_place,
                watch: t.watch,
                project: t.project,
                warnings: t.warnings,
            })
        }
    }
}

/// Changes whenever any file under `paths` is added, removed or modified.
pub fn fingerprint(paths: &[PathBuf]) -> u64 {
    fn go(p: &Path, h: &mut DefaultHasher, depth: usize) {
        let Ok(md) = fs::metadata(p) else { return };
        if md.is_dir() {
            if depth > 64 {
                return;
            }
            let mut kids: Vec<PathBuf> = fs::read_dir(p).into_iter().flatten().flatten().map(|e| e.path()).collect();
            kids.sort();
            for k in kids {
                let name = k.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                if !name.starts_with('.') || name == ".stewdioignore" {
                    go(&k, h, depth + 1);
                }
            }
        } else {
            p.hash(h);
            md.len().hash(h);
            md.modified().ok().hash(h);
        }
    }
    let mut h = DefaultHasher::new();
    paths.iter().for_each(|p| go(p, &mut h, 0));
    h.finish()
}

// ------------------------------------------------------------------- tree

#[derive(Clone)]
struct Node {
    parent: String,
    name: String,
    class: String,
    props: Vec<(String, Value)>,
    children: Vec<String>,
    file: Option<PathBuf>,
    /// (rbxassetid URL sent to Studio, file:// reference in the script file)
    assets: Vec<(String, String)>,
}

struct Tree {
    root: String,
    nodes: HashMap<String, Node>,
}

fn s(v: &str) -> Value {
    Value::Str(v.to_string())
}

fn obj(items: Vec<(&str, Value)>) -> Value {
    Value::Object(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

fn one(k: &str, v: Value) -> Value {
    obj(vec![(k, v)])
}

fn num(t: &str) -> Option<Value> {
    let t = t.trim();
    util::is_json_number(t).then(|| Value::Number(t.to_string()))
}

fn field<'a>(v: &'a PropValue, k: &str) -> Option<&'a PropValue> {
    match v {
        PropValue::Fields(f) => f.iter().find(|(n, _)| n == k).map(|(_, x)| x),
        _ => None,
    }
}

fn text<'a>(v: &'a PropValue, k: &str) -> Option<&'a str> {
    match field(v, k) {
        Some(PropValue::Text(t)) => Some(t),
        _ => None,
    }
}

fn nums(v: &PropValue, keys: &[&str]) -> Option<Value> {
    keys.iter().map(|k| text(v, k).and_then(num)).collect::<Option<Vec<_>>>().map(Value::Array)
}

/// Encode a property the way the plugin decodes it (rbx_dom_lua's EncodedValue).
fn encode(p: &Property, refs: &HashMap<String, String>) -> Option<(String, Value)> {
    let name = match p.name.as_str() {
        "size" => "Size",
        "shape" => "Shape",
        "Color3uint8" => "Color",
        "AttributesSerialize" | "ScriptGuid" | "SourceAssetId" | "HistoryId" | "UniqueId" | "LinkedSource" => return None,
        n => n,
    }
    .to_string();
    let v = &p.value;
    let t = match v {
        PropValue::Text(t) => t.as_str(),
        _ => "",
    };
    let value = match p.ty.as_str() {
        "bool" => one("Bool", Value::Bool(t.trim() == "true")),
        "string" | "ProtectedString" => one("String", s(t)),
        "int" => one("Int32", num(t)?),
        "int64" => one("Int64", num(t)?),
        "float" => one("Float32", num(t)?),
        "double" => one("Float64", num(t)?),
        "token" => one("Enum", num(t)?),
        "BrickColor" => one("BrickColor", num(t)?),
        "Ref" => one("Ref", s(refs.get(t).map(String::as_str).unwrap_or(NO_PARENT))),
        "Vector3" => one("Vector3", nums(v, &["X", "Y", "Z"])?),
        "Vector3int16" => one("Vector3int16", nums(v, &["X", "Y", "Z"])?),
        "Vector2" => one("Vector2", nums(v, &["X", "Y"])?),
        "Vector2int16" => one("Vector2int16", nums(v, &["X", "Y"])?),
        "Color3" => one("Color3", nums(v, &["R", "G", "B"])?),
        "Color3uint8" => {
            let u: u32 = t.trim().parse().ok()?;
            let c = |sh: u32| Value::Number(((u >> sh) & 255).to_string());
            one("Color3uint8", Value::Array(vec![c(16), c(8), c(0)]))
        }
        "UDim" => one("UDim", nums(v, &["S", "O"])?),
        "UDim2" => one("UDim2", Value::Array(vec![nums(v, &["XS", "XO"])?, nums(v, &["YS", "YO"])?])),
        "CoordinateFrame" => one(
            "CFrame",
            obj(vec![
                ("position", nums(v, &["X", "Y", "Z"])?),
                (
                    "orientation",
                    Value::Array(vec![
                        nums(v, &["R00", "R01", "R02"])?,
                        nums(v, &["R10", "R11", "R12"])?,
                        nums(v, &["R20", "R21", "R22"])?,
                    ]),
                ),
            ]),
        ),
        "Content" => {
            let url = match v {
                PropValue::Text(t) => t.as_str(),
                _ => text(v, "uri").or_else(|| text(v, "url")).unwrap_or(""),
            };
            if name.ends_with("Content") {
                let inner = if url.is_empty() { s("None") } else { one("Uri", s(url)) };
                one("Content", inner)
            } else {
                one("ContentId", s(url))
            }
        }
        "NumberRange" => {
            let a = t.split_whitespace().map(num).collect::<Option<Vec<_>>>()?;
            (a.len() == 2).then(|| one("NumberRange", Value::Array(a)))?
        }
        "NumberSequence" | "ColorSequence" => {
            let a = t.split_whitespace().map(num).collect::<Option<Vec<_>>>()?;
            let color = p.ty == "ColorSequence";
            let width = if color { 5 } else { 3 };
            if a.is_empty() || a.len() % width != 0 {
                return None;
            }
            let keys = a
                .chunks(width)
                .map(|k| {
                    if color {
                        obj(vec![("time", k[0].clone()), ("color", Value::Array(k[1..4].to_vec()))])
                    } else {
                        obj(vec![("time", k[0].clone()), ("value", k[1].clone()), ("envelope", k[2].clone())])
                    }
                })
                .collect();
            one(&p.ty, one("keypoints", Value::Array(keys)))
        }
        _ => return None,
    };
    Some((name, value))
}

/// Ids are derived from where an instance sits, so they survive reloads.
fn make_id(key: &str) -> String {
    util::hash16(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

fn assign_ids(list: &[Instance], parent_key: &str, refs: &mut HashMap<String, String>, keys: &mut Vec<String>) {
    let mut seen: HashMap<(&str, &str), usize> = HashMap::new();
    for i in list {
        let n = seen.entry((&i.name, &i.class)).or_insert(0);
        let key = format!("{parent_key}\0{}\0{}\0{n}", i.name, i.class);
        *n += 1;
        refs.insert(i.id.clone(), make_id(&key));
        keys.push(key.clone());
        assign_ids(&i.children, &key, refs, keys);
    }
}

struct Builder<'a> {
    keys: std::vec::IntoIter<String>,
    refs: HashMap<String, String>,
    nodes: HashMap<String, Node>,
    assets: &'a HashMap<String, u64>,
}

impl Builder<'_> {
    fn add(&mut self, mut i: Instance, parent: &str) -> String {
        let id = make_id(&self.keys.next().unwrap_or_default());
        let mut used = Vec::new();
        if let Some(src) = i.source.as_mut() {
            let mut known: Vec<_> = self.assets.iter().collect();
            known.sort_by_key(|(k, _)| std::cmp::Reverse(k.len()));
            for (path, asset) in known {
                let from = format!("file://{path}");
                if src.contains(&from) {
                    let to = format!("rbxassetid://{asset}");
                    *src = src.replace(&from, &to);
                    used.push((to, from));
                }
            }
        }
        let mut props: Vec<(String, Value)> = i.properties.iter().filter_map(|p| encode(p, &self.refs)).collect();
        if let Some(src) = &i.source {
            props.push(("Source".to_string(), one("String", s(src))));
        }
        if !i.tags.is_empty() {
            props.push(("Tags".to_string(), one("Tags", Value::Array(i.tags.iter().map(|t| s(t)).collect()))));
        }
        let children = std::mem::take(&mut i.children).into_iter().map(|c| self.add(c, &id)).collect();
        let node = Node { parent: parent.to_string(), name: i.name, class: i.class, props, children, file: i.file, assets: used };
        self.nodes.insert(id.clone(), node);
        id
    }
}

fn build_tree(mut snap: Snapshot, assets: &HashMap<String, u64>) -> Tree {
    let database = api::Api::load();
    api::process(database.as_ref(), &mut snap.roots, api::Mode::Normalize);
    let root = if snap.is_place || snap.roots.len() != 1 {
        let class = if snap.is_place { "DataModel" } else { "Folder" };
        let mut r = Instance::new("\0root", class, &snap.name);
        r.children = std::mem::take(&mut snap.roots);
        r
    } else {
        snap.roots.remove(0)
    };
    let list = [root];
    let (mut refs, mut keys) = (HashMap::new(), Vec::new());
    assign_ids(&list, "", &mut refs, &mut keys);
    let mut b = Builder { keys: keys.into_iter(), refs, nodes: HashMap::new(), assets };
    let [root] = list;
    let root = b.add(root, NO_PARENT);
    Tree { root, nodes: b.nodes }
}

fn instance_value(id: &str, n: &Node, ignore_unknown: bool) -> Value {
    obj(vec![
        ("Id", s(id)),
        ("Parent", s(&n.parent)),
        ("Name", s(&n.name)),
        ("ClassName", s(&n.class)),
        ("Properties", Value::Object(n.props.clone())),
        ("Children", Value::Array(n.children.iter().map(|c| s(c)).collect())),
        ("Metadata", one("ignoreUnknownInstances", Value::Bool(ignore_unknown))),
    ])
}

/// The patch turning `old` into `new`, or None if nothing changed.
fn diff(old: &Tree, new: &Tree, ignore_unknown: bool) -> Option<Value> {
    let removed: Vec<Value> = old
        .nodes
        .iter()
        .filter(|(id, n)| !new.nodes.contains_key(*id) && (new.nodes.contains_key(&n.parent)))
        .map(|(id, _)| s(id))
        .collect();
    let mut added = Vec::new();
    let mut updated = Vec::new();
    for (id, n) in &new.nodes {
        let Some(o) = old.nodes.get(id) else {
            added.push((id.clone(), instance_value(id, n, ignore_unknown)));
            continue;
        };
        let text = |v: &Value| crate::hjson::to_json_string(v);
        let changed: Vec<(String, Value)> = n
            .props
            .iter()
            .filter(|(k, v)| o.props.iter().find(|(ok, _)| ok == k).map_or(true, |(_, ov)| text(ov) != text(v)))
            .cloned()
            .collect();
        if !changed.is_empty() {
            updated.push(obj(vec![("id", s(id)), ("changedProperties", Value::Object(changed))]));
        }
    }
    if removed.is_empty() && added.is_empty() && updated.is_empty() {
        return None;
    }
    Some(obj(vec![("removed", Value::Array(removed)), ("added", Value::Object(added)), ("updated", Value::Array(updated))]))
}

// ----------------------------------------------------------------- server

struct State {
    tree: Tree,
    /// Every patch since the server started; the plugin's cursor is an index into it.
    messages: Vec<Value>,
}

struct Shared {
    state: Mutex<State>,
    session: String,
    project_name: String,
    info_extra: Vec<(String, Value)>,
    allowed_hosts: Vec<String>,
    ignore_unknown: bool,
    read_only: bool,
    editor: Choice,
    /// Set while a (possibly full-screen terminal) editor owns the console.
    editing: AtomicBool,
}

impl Shared {
    fn log(&self, msg: &str) {
        if !self.editing.load(Ordering::SeqCst) {
            ui::step(msg);
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Defends against other web pages in your browser (DNS rebinding, cross-origin sockets).
    fn host_ok(&self, value: &str) -> bool {
        if self.allowed_hosts.is_empty() {
            return true;
        }
        let v = value.strip_prefix("http://").unwrap_or(value);
        let host = if let Some(rest) = v.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            v.split(':').next().unwrap_or("")
        };
        self.allowed_hosts.iter().any(|a| a.eq_ignore_ascii_case(host))
    }
}

type Reply = (&'static str, Value);

fn error(status: &'static str, kind: &str, details: &str) -> Reply {
    (status, obj(vec![("kind", s(kind)), ("details", s(details))]))
}

fn bad_request(details: &str) -> Reply {
    error("400 Bad Request", "BadRequest", details)
}

fn info(sh: &Shared) -> Reply {
    let root = sh.state().tree.root.clone();
    let mut v = vec![
        ("sessionId".to_string(), s(&sh.session)),
        ("serverVersion".to_string(), s(SERVER_VERSION)),
        ("protocolVersion".to_string(), Value::Number(PROTOCOL_VERSION.to_string())),
        ("projectName".to_string(), s(&sh.project_name)),
        ("rootInstanceId".to_string(), s(&root)),
    ];
    v.extend(sh.info_extra.clone());
    ("200 OK", Value::Object(v))
}

fn read(sh: &Shared, ids: &str) -> Reply {
    let st = sh.state();
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut seen = HashSet::new();
    let mut todo: Vec<&str> = ids.split(',').collect();
    while let Some(id) = todo.pop() {
        if let Some(n) = st.tree.nodes.get(id) {
            if seen.insert(id.to_string()) {
                out.push((id.to_string(), instance_value(id, n, sh.ignore_unknown)));
                todo.extend(n.children.iter().map(String::as_str));
            }
        }
    }
    let cursor = Value::Number(st.messages.len().to_string());
    ("200 OK", obj(vec![("sessionId", s(&sh.session)), ("messageCursor", cursor), ("instances", Value::Object(out))]))
}

/// Two-way sync. Only script sources are written back, and only to files that already exist.
fn write(sh: &Shared, body: &[u8]) -> Reply {
    let Some(req) = net::decode(body) else { return bad_request("Invalid body") };
    if req.get("sessionId").and_then(|v| v.as_str()) != Some(sh.session.as_str()) {
        return bad_request("Wrong session ID");
    }
    let mut ignored = 0;
    for u in req.get("updated").and_then(|u| u.as_array()).into_iter().flatten() {
        let id = u.get("id").and_then(|v| v.as_str()).unwrap_or("");
        if u.get("changedName").is_some_and(|v| v.as_str().is_some()) {
            ignored += 1;
        }
        let Some(Value::Object(props)) = u.get("changedProperties") else { continue };
        for (name, value) in props {
            let source = value.get("String").and_then(|v| v.as_str());
            let mut st = sh.state();
            let node = st.tree.nodes.get_mut(id);
            let (Some(node), Some(source), "Source", false) = (node, source, name.as_str(), sh.read_only) else {
                ignored += 1;
                continue;
            };
            let Some(file) = node.file.clone().filter(|f| f.is_file()) else {
                ignored += 1;
                continue;
            };
            let mut text = source.to_string();
            for (url, original) in &node.assets {
                text = text.replace(url, original);
            }
            if fs::read(&file).is_ok_and(|old| old.windows(2).any(|w| w == b"\r\n")) {
                text = text.replace("\r\n", "\n").replace('\n', "\r\n");
            }
            if let Err(e) = fs::write(&file, &text) {
                return error("500 Internal Server Error", "InternalError", &format!("cannot write {}: {e}", file.display()));
            }
            // remember what is on disk now, so the watcher does not echo it back
            let sent = node.assets.iter().fold(text, |t, (url, original)| t.replace(original, url));
            if let Some(p) = node.props.iter_mut().find(|(k, _)| k == "Source") {
                p.1 = one("String", s(&sent));
            }
            sh.log(&format!("Studio -> {}", file.display()));
        }
    }
    ignored += req.get("removed").and_then(|r| r.as_array()).map_or(0, |a| a.len());
    if ignored > 0 {
        sh.log(&format!("Ignored {ignored} change(s) from Studio (only edits to existing script files are saved)"));
    }
    ("200 OK", one("sessionId", s(&sh.session)))
}

fn open(sh: &Shared, id: &str, peer: IpAddr) -> Reply {
    // Starting a program must never be possible from another machine.
    if !peer.to_canonical().is_loopback() {
        return error("403 Forbidden", "Forbidden", "/api/open is only available to local clients");
    }
    let file = sh.state().tree.nodes.get(id).and_then(|n| n.file.clone()).filter(|f| f.is_file());
    let Some(file) = file else {
        return error("404 Not Found", "NotFound", "No file can be opened for this script");
    };
    if sh.editing.swap(true, Ordering::SeqCst) {
        return bad_request("An editor is already open");
    }
    let choice = match &sh.editor {
        Choice::Builtin => Choice::System,
        c => c.clone(),
    };
    let result = editorcmd::launch(&choice, &file);
    sh.editing.store(false, Ordering::SeqCst);
    match result {
        Ok(()) => ("200 OK", one("sessionId", s(&sh.session))),
        Err(e) => {
            sh.log(&e);
            error("500 Internal Server Error", "InternalError", &e)
        }
    }
}

fn socket(sh: &Shared, stream: &mut TcpStream, key: &str, cursor: usize) -> std::io::Result<()> {
    use std::io::Write;
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
        net::accept_key(key)
    )?;
    let mut cursor = cursor.min(sh.state().messages.len());
    loop {
        let packet = {
            let st = sh.state();
            (st.messages.len() > cursor).then(|| {
                let batch = st.messages[cursor..].to_vec();
                cursor = st.messages.len();
                let body = obj(vec![("messageCursor", Value::Number(cursor.to_string())), ("messages", Value::Array(batch))]);
                net::encode(&obj(vec![("sessionId", s(&sh.session)), ("packetType", s("messages")), ("body", body)]))
            })
        };
        if let Some(p) = packet {
            net::write_frame(stream, net::WS_BINARY, &p)?;
        }
        // wait for a client frame without consuming half of one on timeout
        stream.set_read_timeout(Some(Duration::from_millis(150)))?;
        let mut probe = [0u8; 1];
        match stream.peek(&mut probe) {
            Ok(0) => return Ok(()),
            Ok(_) => {
                stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                match net::read_frame(stream)? {
                    (net::WS_CLOSE, data) => return net::write_frame(stream, net::WS_CLOSE, &data),
                    (net::WS_PING, data) => net::write_frame(stream, net::WS_PONG, &data)?,
                    _ => {}
                }
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(e) => return Err(e),
        }
    }
}

fn handle(sh: &Shared, mut stream: TcpStream) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let peer = stream.peer_addr()?.ip();
    let req = net::read_request(&mut stream)?;
    let host_ok = req.header("host").is_some_and(|h| sh.host_ok(h)) && req.header("origin").is_none_or(|o| sh.host_ok(o));
    let (status, value) = if !host_ok {
        error("403 Forbidden", "Forbidden", "Host or Origin is not allowed")
    } else {
        let path = req.path.as_str();
        match req.method.as_str() {
            "GET" if path == "/api/rojo" => info(sh),
            "GET" if path.starts_with("/api/read/") => read(sh, &path["/api/read/".len()..]),
            "GET" if path.starts_with("/api/socket/") => {
                match (req.header("sec-websocket-key"), path["/api/socket/".len()..].parse()) {
                    (Some(key), Ok(cursor)) => return socket(sh, &mut stream, key, cursor),
                    _ => bad_request("/api/socket needs a websocket upgrade and a numeric cursor"),
                }
            }
            "POST" if path == "/api/write" => write(sh, &req.body),
            "POST" if path.starts_with("/api/open/") => open(sh, &path["/api/open/".len()..], peer),
            _ => error("404 Not Found", "NotFound", "Route not found"),
        }
    };
    net::respond(&mut stream, status, "application/msgpack", &net::encode(&value))
}

fn known_assets(source: &Source) -> HashMap<String, u64> {
    match source {
        Source::Stewdio(root) => ingredients::Registry::load(root).entries.iter().map(|(k, e)| (k.clone(), e.id)).collect(),
        Source::Rojo(_) => HashMap::new(),
    }
}

pub fn run(a: ServeArgs) -> CliResult<()> {
    let source = find_source(a.input.as_deref())?;
    let snap = load(&source)?;
    for w in snap.warnings.iter().take(10) {
        ui::warning(w);
    }
    let setting = |k: &str| snap.project.get(k).cloned();
    let number = |v: Option<Value>| match v {
        Some(Value::Number(n)) => n.parse::<u64>().ok(),
        _ => None,
    };
    let port = a.port.or_else(|| number(setting("servePort")).and_then(|p| u16::try_from(p).ok())).unwrap_or(DEFAULT_PORT);
    let address = a
        .address
        .or_else(|| setting("serveAddress").and_then(|v| v.as_str().and_then(|s| s.parse().ok())).filter(IpAddr::is_loopback))
        .unwrap_or(IpAddr::from([127, 0, 0, 1]));
    let mut info_extra = Vec::new();
    for (key, out) in [("servePlaceIds", "expectedPlaceIds"), ("blockedPlaceIds", "unexpectedPlaceIds"), ("placeId", "placeId"), ("gameId", "gameId")] {
        if let Some(v @ (Value::Array(_) | Value::Number(_))) = setting(key) {
            info_extra.push((out.to_string(), v));
        }
    }
    let mut allowed_hosts = Vec::new();
    if address.is_unspecified() {
        ui::warning("listening on every interface with no password: anyone on your network can read and change your scripts");
    } else {
        allowed_hosts = vec!["localhost".to_string(), "127.0.0.1".to_string(), "::1".to_string(), address.to_string()];
        if !address.is_loopback() {
            ui::warning("the server has no password: anyone who can reach this address can read and change your scripts");
        }
    }
    let listener = TcpListener::bind((address, port))
        .map_err(|e| CliError::new(GENERAL, format!("cannot listen on {address}:{port}: {e}")))?;
    let watch = snap.watch.clone();
    let name = snap.name.clone();
    let tree = build_tree(snap, &known_assets(&source));
    let count = tree.nodes.len();
    let session = make_id(&format!("{}-{:?}", std::process::id(), std::time::SystemTime::now()));
    let shared = Arc::new(Shared {
        state: Mutex::new(State { tree, messages: Vec::new() }),
        session,
        project_name: name.clone(),
        info_extra,
        allowed_hosts,
        ignore_unknown: !a.delete_unknown,
        read_only: a.read_only,
        editor: editorcmd::configured(a.editor.as_deref()),
        editing: AtomicBool::new(false),
    });
    ui::success(&format!("Serving '{name}' ({count} instances) on {address}:{port}"));
    println!("In Studio, open the Rojo plugin (7.7 or newer), enter this address and port, and press Connect.");
    println!("Press Ctrl+C to stop.");

    let accept = shared.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let sh = accept.clone();
            std::thread::spawn(move || {
                let _ = handle(&sh, stream);
            });
        }
    });

    // Project loading recurses, so it stays on this thread (which has a large stack).
    let mut watch = watch;
    // 0 makes the first pass reload, catching anything saved while the server was starting
    let mut stamp = 0;
    let mut last_error = String::new();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let now = fingerprint(&watch);
        if now == stamp {
            continue;
        }
        std::thread::sleep(Duration::from_millis(200)); // let editors finish writing
        stamp = fingerprint(&watch);
        match load(&source) {
            Ok(snap) => {
                last_error.clear();
                if watch != snap.watch {
                    watch = snap.watch.clone();
                    stamp = 0;
                }
                let tree = build_tree(snap, &known_assets(&source));
                let mut st = shared.state();
                if let Some(patch) = diff(&st.tree, &tree, shared.ignore_unknown) {
                    st.messages.push(patch);
                    shared.log("Change detected, synced");
                }
                st.tree = tree;
            }
            Err(e) if e.message != last_error => {
                last_error = e.message.clone();
                shared.log(&format!("Not synced until this is fixed: {}", e.message));
            }
            Err(_) => {}
        }
    }
}

// ------------------------------------------------------------------- edit

fn scripts<'a>(list: &'a [Instance], at: &str, out: &mut Vec<(String, &'a Instance)>) {
    for i in list {
        let path = if at.is_empty() { i.name.clone() } else { format!("{at}/{}", i.name) };
        if i.file.is_some() {
            out.push((path.clone(), i));
        }
        scripts(&i.children, &path, out);
    }
}

pub fn edit(a: EditArgs) -> CliResult<()> {
    let snap = load(&find_source(None)?)?;
    let mut all = Vec::new();
    scripts(&snap.roots, "", &mut all);
    let q = a.script.trim_matches('/');
    let mut hits: Vec<_> = all.iter().filter(|(p, _)| p == q).collect();
    if hits.is_empty() {
        hits = all.iter().filter(|(p, i)| i.name == q || p.ends_with(&format!("/{q}"))).collect();
    }
    let file = match hits.as_slice() {
        [(_, i)] => i.file.clone().unwrap_or_default(),
        [] => return Err(CliError::new(ARGS, format!("no script matches '{q}'"))),
        many => {
            let list: Vec<&str> = many.iter().map(|(p, _)| p.as_str()).collect();
            return Err(CliError::new(ARGS, format!("'{q}' is ambiguous: {}", list.join(", "))));
        }
    };
    let choice = match editorcmd::configured(a.editor.as_deref()) {
        Choice::Builtin => return builtin_edit(&file),
        c => c,
    };
    editorcmd::launch(&choice, &file).map_err(|e| CliError::new(GENERAL, e))
}

/// The explorer's editor on a single file: Ctrl+S saves, Ctrl+X saves and exits.
fn builtin_edit(file: &Path) -> CliResult<()> {
    use crate::editor::{Editor, EditorEvent};
    use crate::tui::{Screen, Term};
    use crossterm::event::{self, Event, KeyEventKind};
    let title = file.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut ed = Editor::new(&title, &fs::read_to_string(file)?);
    let _term = Term::enter()?;
    loop {
        let (w, h) = crossterm::terminal::size()?;
        let mut scr = Screen::new(w as usize, h as usize);
        ed.draw(&mut scr);
        scr.flush(&mut std::io::stdout())?;
        match event::read()? {
            Event::Key(k) if k.kind != KeyEventKind::Release => match ed.on_key(k) {
                EditorEvent::None => {}
                ev => {
                    if ed.modified {
                        fs::write(file, ed.text())?;
                        ed.mark_saved();
                    }
                    if matches!(ev, EditorEvent::Exit) {
                        return Ok(());
                    }
                }
            },
            Event::Mouse(m) => ed.on_mouse(m),
            Event::Paste(p) => ed.on_paste(&p),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(children: Vec<Instance>) -> Snapshot {
        let mut svc = Instance::new("s", "ServerScriptService", "ServerScriptService");
        svc.children = children;
        Snapshot { name: "t".into(), roots: vec![svc], is_place: true, watch: vec![], project: Value::Null, warnings: vec![] }
    }

    fn script(name: &str, src: &str) -> Instance {
        let mut i = Instance::new(name, "Script", name);
        i.source = Some(src.to_string());
        i
    }

    #[test]
    fn diffs_keep_ids_stable() {
        let none = HashMap::new();
        let a = build_tree(snap(vec![script("A", "1"), script("B", "2")]), &none);
        let same = build_tree(snap(vec![script("A", "1"), script("B", "2")]), &none);
        assert!(diff(&a, &same, true).is_none());
        let b = build_tree(snap(vec![script("A", "changed"), script("C", "3")]), &none);
        let patch = diff(&a, &b, true).unwrap();
        for key in ["removed", "updated"] {
            assert_eq!(patch.get(key).and_then(|v| v.as_array()).unwrap().len(), 1, "{key}");
        }
        assert!(matches!(patch.get("added"), Some(Value::Object(o)) if o.len() == 1));
    }

    #[test]
    fn asset_references_are_resolved_and_remembered() {
        let ids = HashMap::from([("a.png".to_string(), 7u64)]);
        let t = build_tree(snap(vec![script("A", "x = 'file://a.png'")]), &ids);
        let n = t.nodes.values().find(|n| n.name == "A").unwrap();
        assert_eq!(n.assets, vec![("rbxassetid://7".to_string(), "file://a.png".to_string())]);
    }
}
