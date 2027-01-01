//! Ingredients (asset) system: files in `ingredients/` are referenced as `file://name.png` from scripts and instance
//! properties. At compile time Stewdio uploads new or changed assets with Open Cloud, records the
//! result in `Ingredients.toml`, and rewrites each reference to `rbxassetid://<id>` in the output.
use clap::{Args, Subcommand};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::*;
use crate::model::*;
use crate::project::Project;
use crate::{auth, fsproj, hjson, http, ui, util};

pub const DIR: &str = "ingredients";
pub const REGISTRY: &str = "Ingredients.toml";
const OLD_DIR: &str = "assets";
const OLD_REGISTRY: &str = "Assets.toml";

/// The ingredients folder of a project; older projects may still have `assets/`.
/// Ingredients are shared by every place of a universe, so they live at its root.
fn base(root: &Path) -> PathBuf {
    crate::universe::universe_of(root).unwrap_or_else(|| root.to_path_buf())
}

pub fn dir(root: &Path) -> PathBuf {
    let root = &base(root);
    let old = root.join(OLD_DIR);
    if !root.join(DIR).is_dir() && old.is_dir() && !old.join("Instance.data.hjson").exists() {
        old
    } else {
        root.join(DIR)
    }
}

fn registry_path(root: &Path) -> PathBuf {
    let root = &base(root);
    let old = root.join(OLD_REGISTRY);
    if !root.join(REGISTRY).exists() && old.exists() {
        old
    } else {
        root.join(REGISTRY)
    }
}

/// Rename the pre-0.9 `assets` names (folder, registry, Project.toml section).
pub fn migrate(root: &Path) -> std::io::Result<()> {
    let rename = |from: PathBuf, to: PathBuf| -> std::io::Result<()> {
        if from != to && from.exists() && !to.exists() {
            fs::rename(&from, &to)?;
            ui::step(&format!("Renamed {} to {}", from.display(), to.display()));
        }
        Ok(())
    };
    let old = root.join(OLD_DIR);
    if old.is_dir() && !old.join("Instance.data.hjson").exists() {
        rename(old, root.join(DIR))?;
    }
    rename(root.join(OLD_REGISTRY), root.join(REGISTRY))?;
    let toml_path = root.join("Project.toml");
    if let Ok(mut doc) = fs::read_to_string(&toml_path).unwrap_or_default().parse::<toml_edit::DocumentMut>() {
        if !doc.contains_key(DIR) {
            if let Some(section) = doc.remove(OLD_DIR) {
                doc.insert(DIR, section);
                fs::write(&toml_path, doc.to_string())?;
                ui::step("Renamed [assets] to [ingredients] in Project.toml");
            }
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ registry

#[derive(Clone)]
pub struct Entry {
    /// The id used in `rbxassetid://` (the Image id once a Decal has been resolved).
    pub id: u64,
    pub hash: String,
    pub kind: String,
    pub uploaded: u64,
    /// For Decals: the id of the Decal asset that was uploaded.
    pub decal_id: u64,
    /// True once `id` is the Image id behind the Decal (always false for other asset types).
    pub image: bool,
}

#[derive(Default)]
pub struct Registry {
    pub entries: BTreeMap<String, Entry>,
}

impl Registry {
    pub fn load(root: &Path) -> Registry {
        let t: toml::Table = fs::read_to_string(registry_path(root))
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        let mut entries = BTreeMap::new();
        if let Some(tbl) = t.get(DIR).or_else(|| t.get(OLD_DIR)).and_then(|v| v.as_table()) {
            for (k, v) in tbl {
                if let Some(e) = v.as_table() {
                    let id = e.get("id").and_then(|x| x.as_integer()).unwrap_or(0);
                    if id <= 0 {
                        continue;
                    }
                    let kind = e.get("type").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    // entries from older versions only knew the Decal id
                    let decal_id = match e.get("decal_id").and_then(|x| x.as_integer()) {
                        Some(d) if d > 0 => d as u64,
                        _ if kind == "Decal" => id as u64,
                        _ => 0,
                    };
                    entries.insert(
                        k.clone(),
                        Entry {
                            id: id as u64,
                            hash: e.get("hash").and_then(|x| x.as_str()).unwrap_or("").to_string(),
                            kind,
                            uploaded: e.get("uploaded").and_then(|x| x.as_integer()).unwrap_or(0) as u64,
                            decal_id,
                            image: e.get("image").and_then(|x| x.as_bool()).unwrap_or(false),
                        },
                    );
                }
            }
        }
        Registry { entries }
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        let mut assets = toml::Table::new();
        for (k, e) in &self.entries {
            let mut t = toml::Table::new();
            t.insert("id".to_string(), toml::Value::Integer(e.id as i64));
            t.insert("hash".to_string(), toml::Value::String(e.hash.clone()));
            t.insert("type".to_string(), toml::Value::String(e.kind.clone()));
            t.insert("uploaded".to_string(), toml::Value::Integer(e.uploaded as i64));
            if e.kind == "Decal" {
                t.insert("decal_id".to_string(), toml::Value::Integer(e.decal_id as i64));
                t.insert("image".to_string(), toml::Value::Boolean(e.image));
            }
            assets.insert(k.clone(), toml::Value::Table(t));
        }
        let mut top = toml::Table::new();
        top.insert(DIR.to_string(), toml::Value::Table(assets));
        let body = toml::to_string(&top).map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))?;
        fs::write(
            registry_path(root),
            format!("# Generated by Stewdio: maps files in ingredients/ to uploaded Roblox asset IDs.\n# Commit this file so teammates and CI reuse the uploads.\n\n{body}"),
        )
    }
}

// --------------------------------------------------------------------- files

pub fn known_files(root: &Path) -> HashSet<String> {
    fn go(dir: &Path, rel: &str, out: &mut HashSet<String>) {
        let rd = match fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let p = e.path();
            let child = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
            if p.is_dir() {
                go(&p, &child, out);
            } else {
                out.insert(child);
            }
        }
    }
    let mut out = HashSet::new();
    go(&dir(root), "", &mut out);
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn file_hash(path: &Path) -> std::io::Result<String> {
    let data = fs::read(path)?;
    Ok(format!("{}-{}", hex(&util::hash16(&data)), data.len()))
}

/// Roblox asset type and MIME type for a file, decided by its extension.
pub fn type_for(rel: &str) -> Result<(&'static str, &'static str), String> {
    let ext = Path::new(rel).extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    // `name.anim.rbxm` is an animation; any other Roblox file is a model
    let animation = rel.to_lowercase().contains(".anim.rbxm");
    match ext.as_str() {
        "png" => Ok(("Decal", "image/png")),
        "jpg" | "jpeg" => Ok(("Decal", "image/jpeg")),
        "bmp" => Ok(("Decal", "image/bmp")),
        "tga" => Ok(("Decal", "image/tga")),
        "mp3" => Ok(("Audio", "audio/mpeg")),
        "ogg" => Ok(("Audio", "audio/ogg")),
        "wav" => Ok(("Audio", "audio/wav")),
        "flac" => Ok(("Audio", "audio/flac")),
        "fbx" => Ok(("Model", "model/fbx")),
        "gltf" => Ok(("Model", "model/gltf+json")),
        "glb" => Ok(("Model", "model/gltf-binary")),
        "rbxm" | "rbxmx" if animation => Ok(("Animation", "model/x-rbxm")),
        "rbxm" | "rbxmx" => Ok(("Model", "model/x-rbxm")),
        "mp4" => Ok(("Video", "video/mp4")),
        "mov" => Ok(("Video", "video/mov")),
        _ => Err(format!(
            "'{rel}': unsupported asset type (supported: png, jpg, bmp, tga, mp3, ogg, wav, flac, fbx, gltf, glb, rbxm, rbxmx, mp4, mov)"
        )),
    }
}

// ------------------------------------------------------------------ scanning

const STOP: &[char] = &['"', '\'', '`', '\n', '\r', ')', ']', '}', ',', ';', '<', '>'];

pub struct Ref {
    pub start: usize,
    pub end: usize,
    /// Ok(path inside assets/) or Err(text that matched no file)
    pub target: Result<String, String>,
}

/// Find `file://...` references in `text`. Paths may contain spaces; the longest prefix that is an
/// existing asset wins.
pub fn scan(text: &str, known: &HashSet<String>) -> Vec<Ref> {
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(pos) = text[i..].find("file://") {
        let start = i + pos;
        let body = start + 7;
        let run_end = text[body..].find(|c: char| STOP.contains(&c)).map(|p| body + p).unwrap_or(text.len());
        let mut cand_end = run_end;
        i = run_end.max(body);
        loop {
            let cand = text[body..cand_end].trim_end();
            if cand.is_empty() {
                break;
            }
            if known.contains(cand) {
                out.push(Ref { start, end: body + cand.len(), target: Ok(cand.to_string()) });
                i = body + cand.len();
                break;
            }
            match text[body..cand_end].rfind(' ') {
                Some(sp) => cand_end = body + sp,
                None => {
                    out.push(Ref { start, end: run_end, target: Err(text[body..run_end].trim().to_string()) });
                    break;
                }
            }
        }
        if i <= start {
            i = start + 7;
        }
    }
    out
}

#[derive(Default)]
pub struct Collected {
    pub refs: BTreeSet<String>,
    pub missing: Vec<String>,
}

fn note(text: &str, here: &str, known: &HashSet<String>, c: &mut Collected) {
    for r in scan(text, known) {
        match r.target {
            Ok(p) => {
                c.refs.insert(p);
            }
            Err(raw) => c.missing.push(format!("{here}: asset 'file://{raw}' was not found in {DIR}/")),
        }
    }
}

fn note_value(v: &PropValue, here: &str, known: &HashSet<String>, c: &mut Collected) {
    match v {
        PropValue::Text(t) => note(t, here, known, c),
        PropValue::Fields(f) => {
            for (_, x) in f {
                note_value(x, here, known, c);
            }
        }
    }
}

fn walk_collect(inst: &Instance, parent: &str, known: &HashSet<String>, c: &mut Collected) {
    let here = if parent.is_empty() { inst.name.clone() } else { format!("{parent}/{}", inst.name) };
    if let Some(src) = &inst.source {
        note(src, &here, known, c);
    }
    for p in &inst.properties {
        if p.ty != "BinaryString" {
            note_value(&p.value, &here, known, c);
        }
    }
    for ch in &inst.children {
        walk_collect(ch, &here, known, c);
    }
}

pub fn collect(roots: &[Instance], known: &HashSet<String>) -> Collected {
    let mut c = Collected::default();
    for r in roots {
        walk_collect(r, "", known, &mut c);
    }
    c
}

fn rewrite_text(t: &mut String, known: &HashSet<String>, ids: &HashMap<String, u64>) {
    let refs = scan(t, known);
    if refs.is_empty() {
        return;
    }
    let mut out = String::with_capacity(t.len());
    let mut last = 0;
    for r in refs {
        if let Ok(p) = &r.target {
            if let Some(id) = ids.get(p) {
                out.push_str(&t[last..r.start]);
                out.push_str(&format!("rbxassetid://{id}"));
                last = r.end;
            }
        }
    }
    out.push_str(&t[last..]);
    *t = out;
}

fn rewrite_value(v: &mut PropValue, known: &HashSet<String>, ids: &HashMap<String, u64>) {
    match v {
        PropValue::Text(t) => rewrite_text(t, known, ids),
        PropValue::Fields(f) => {
            for (_, x) in f.iter_mut() {
                rewrite_value(x, known, ids);
            }
        }
    }
}

/// Replace every `file://x` with `rbxassetid://<id>` using `ids`.
pub fn rewrite(roots: &mut [Instance], known: &HashSet<String>, ids: &HashMap<String, u64>) {
    for r in roots.iter_mut() {
        if let Some(s) = &mut r.source {
            rewrite_text(s, known, ids);
        }
        for p in r.properties.iter_mut() {
            if p.ty != "BinaryString" {
                rewrite_value(&mut p.value, known, ids);
            }
        }
        rewrite(&mut r.children, known, ids);
    }
}

// ------------------------------------------------------------------- upload

#[derive(Clone)]
pub enum Creator {
    User(String),
    Group(String),
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn display_name(rel: &str) -> String {
    let stem = Path::new(rel).file_stem().and_then(|s| s.to_str()).unwrap_or("asset");
    let cleaned: String = stem
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.') { c } else { '_' })
        .take(50)
        .collect();
    if cleaned.trim().is_empty() {
        "asset".to_string()
    } else {
        cleaned
    }
}

fn credentials(project: &Project, profile: Option<&str>) -> CliResult<(String, Creator)> {
    let key = auth::current_key(profile).ok_or_else(|| {
        CliError::new(
            AUTH,
            "Roblox authentication failed: no API key configured (run `stewdio auth login`); assets need uploading",
        )
    })?;
    let a = &project.file.ingredients;
    let creator = if let Some(g) = a.creator_group_id {
        Creator::Group(g.to_string())
    } else if let Some(u) = a.creator_user_id {
        Creator::User(u.to_string())
    } else if let Some(u) = auth::authorized_user(&key) {
        Creator::User(u)
    } else {
        return Err(CliError::new(
            GENERAL,
            "Cannot tell who should own uploaded assets. Run `stewdio settings set ingredients.creator_user_id <your user id>` (or ingredients.creator_group_id)",
        ));
    };
    Ok((key, creator))
}

fn op_result(v: &hjson::Value) -> Option<Result<u64, String>> {
    if v.get("done").and_then(|x| x.as_bool()) != Some(true) {
        return None;
    }
    if let Some(err) = v.get("error") {
        let msg = err.get("message").and_then(|m| m.as_str()).unwrap_or("the upload was rejected");
        return Some(Err(msg.to_string()));
    }
    let id = v.get("response").and_then(|r| r.get("assetId"));
    Some(match id {
        Some(hjson::Value::Str(s)) => s.parse::<u64>().map_err(|_| "invalid asset id in response".to_string()),
        Some(hjson::Value::Number(n)) => n.parse::<u64>().map_err(|_| "invalid asset id in response".to_string()),
        _ => Err("the response had no assetId".to_string()),
    })
}

fn api_error(status: u16, body: &[u8]) -> CliError {
    let msg = hjson::parse(&String::from_utf8_lossy(body))
        .ok()
        .and_then(|v| v.get("message").and_then(|m| m.as_str().map(|x| x.to_string())))
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(200).collect());
    match status {
        401 => CliError::new(AUTH, "Roblox authentication failed (HTTP 401): the API key is invalid, disabled or expired"),
        403 => CliError::new(
            AUTH,
            "Permission denied (HTTP 403): the API key needs the Assets API permissions asset:read and asset:write, and your IP must be allowed",
        ),
        429 => CliError::new(GENERAL, "Rate limited by Roblox (HTTP 429): try again in a minute"),
        s => CliError::new(GENERAL, format!("Roblox rejected the asset upload (HTTP {s}): {msg}")),
    }
}

/// Upload one file with the Open Cloud Assets API. Returns (asset id, asset type).
pub fn upload_asset(key: &str, creator: &Creator, file: &Path, rel: &str) -> CliResult<(u64, String)> {
    let (kind, mime) = type_for(rel).map_err(|e| CliError::new(UNSUPPORTED, e))?;
    if fs::metadata(file)?.len() > 20 * 1024 * 1024 {
        return Err(CliError::new(UNSUPPORTED, format!("{rel}: Roblox accepts files up to 20 MB")));
    }
    let creator_json = match creator {
        Creator::User(id) => format!("{{\"userId\":{}}}", json_str(id)),
        Creator::Group(id) => format!("{{\"groupId\":{}}}", json_str(id)),
    };
    let req = format!(
        "{{\"assetType\":{},\"displayName\":{},\"description\":{},\"creationContext\":{{\"creator\":{}}}}}",
        json_str(kind),
        json_str(&display_name(rel)),
        json_str("Uploaded by Stewdio"),
        creator_json
    );
    let tmp = std::env::temp_dir().join(format!("stewdio-asset-{}-{}.json", std::process::id(), util::now_secs()));
    fs::write(&tmp, req)?;
    let forms = vec![
        format!("request=<\"{}\";type=application/json", tmp.display()),
        format!("fileContent=@\"{}\";type={}", file.display(), mime),
    ];
    let resp = http::request_form("POST", "https://apis.roblox.com/assets/v1/assets", &[("x-api-key", key.to_string())], &forms);
    let _ = fs::remove_file(&tmp);
    let resp = resp.map_err(|e| CliError::new(GENERAL, e))?;
    if resp.status != 200 {
        return Err(api_error(resp.status, &resp.body));
    }
    let v = hjson::parse(&String::from_utf8_lossy(&resp.body))
        .map_err(|_| CliError::new(PARSE, "Unexpected response from the Assets API"))?;
    if let Some(r) = op_result(&v) {
        return r.map(|id| (id, kind.to_string())).map_err(|e| CliError::new(GENERAL, format!("{rel}: {e}")));
    }
    let op = v
        .get("path")
        .and_then(|p| p.as_str())
        .and_then(|p| p.rsplit('/').next())
        .ok_or_else(|| CliError::new(PARSE, "The Assets API did not return an operation"))?
        .to_string();
    let url = format!("https://apis.roblox.com/assets/v1/operations/{op}");
    for _ in 0..120 {
        std::thread::sleep(Duration::from_secs(1));
        let r = http::request("GET", &url, &[("x-api-key", key.to_string())], None, None)
            .map_err(|e| CliError::new(GENERAL, e))?;
        if r.status != 200 {
            return Err(api_error(r.status, &r.body));
        }
        if let Ok(v) = hjson::parse(&String::from_utf8_lossy(&r.body)) {
            if let Some(res) = op_result(&v) {
                return res.map(|id| (id, kind.to_string())).map_err(|e| CliError::new(GENERAL, format!("{rel}: {e}")));
            }
        }
    }
    Err(CliError::new(GENERAL, format!("{rel}: timed out waiting for Roblox to process the upload")))
}

/// Asset ids mentioned in text such as `http://www.roblox.com/asset/?id=123` or `rbxassetid://123`.
fn ids_in(text: &str) -> Vec<u64> {
    let lower = text.to_lowercase();
    let mut out = Vec::new();
    for pat in ["rbxassetid://", "asset/?id=", "assetid="] {
        let mut i = 0;
        while let Some(p) = lower[i..].find(pat) {
            let start = i + p + pat.len();
            let digits: String = lower[start..].chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u64>() {
                out.push(n);
            }
            i = start;
        }
    }
    out
}

fn push_texts(v: &PropValue, out: &mut Vec<String>) {
    match v {
        PropValue::Text(t) => out.push(t.clone()),
        PropValue::Fields(f) => {
            for (_, x) in f {
                push_texts(x, out);
            }
        }
    }
}

fn walk_texts(i: &Instance, out: &mut Vec<String>) {
    for p in &i.properties {
        push_texts(&p.value, out);
    }
    for c in &i.children {
        walk_texts(c, out);
    }
}

/// A Decal asset is a tiny model whose Texture points at the real Image asset; find that id.
pub fn image_id_from_decal(data: &[u8], decal: u64) -> Option<u64> {
    let mut texts: Vec<String> = Vec::new();
    if data.starts_with(b"<roblox!") {
        if let Ok(d) = crate::rbxl::decode(data) {
            for r in &d.roots {
                walk_texts(r, &mut texts);
            }
        }
    } else {
        texts.push(String::from_utf8_lossy(data).to_string());
    }
    texts.iter().flat_map(|t| ids_in(t)).find(|n| *n != decal && *n > 0)
}

/// Look up the Image id behind a Decal id (needs the key's `legacy-asset:manage` permission).
/// Right after an upload the file may not be available yet, so `attempts` > 1 retries.
pub fn resolve_image(key: &str, decal: u64, attempts: usize) -> CliResult<u64> {
    let mut last: Option<CliError> = None;
    for n in 0..attempts.max(1) {
        if n > 0 {
            std::thread::sleep(Duration::from_secs(2));
        }
        match crate::remote::download_asset(decal, None, key, "Decal") {
            Ok(data) => match image_id_from_decal(&data, decal) {
                Some(id) => return Ok(id),
                None => last = Some(CliError::new(PARSE, "could not find the image id inside the decal")),
            },
            Err(e) => {
                if e.code == AUTH {
                    return Err(e); // permission problems will not fix themselves
                }
                last = Some(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| CliError::new(GENERAL, "image id lookup failed")))
}

/// Turn a stored Decal id into its Image id. Returns a warning message when that was not possible.
fn convert_entry(root: &Path, reg: &mut Registry, rel: &str, key: &str, attempts: usize) -> Option<String> {
    let decal = reg.entries.get(rel)?.decal_id;
    match resolve_image(key, decal, attempts) {
        Ok(img) => {
            if let Some(e) = reg.entries.get_mut(rel) {
                e.id = img;
                e.image = true;
            }
            if let Err(e) = reg.save(root) {
                return Some(format!("{rel}: could not save {REGISTRY}: {e}"));
            }
            None
        }
        Err(e) => Some(format!("{rel}: using the Decal id because the Image id could not be resolved ({})", e.message)),
    }
}

pub struct SyncOpts {
    pub allow_upload: bool,
    pub force: bool,
    pub quiet: bool,
    pub profile: Option<String>,
}

pub struct SyncResult {
    pub ids: HashMap<String, u64>,
    pub uploaded: usize,
}

/// Make sure every asset in `wanted` has an up-to-date upload; returns their asset ids.
/// Images are uploaded as Decals and then converted to the Image ids that `rbxassetid://` expects.
pub fn ensure_uploaded(project: &Project, wanted: &BTreeSet<String>, opts: &SyncOpts) -> CliResult<SyncResult> {
    let mut reg = Registry::load(&project.root);
    let mut ids = HashMap::new();
    let mut uploaded = 0;
    let mut cred: Option<(String, Creator)> = None;
    let mut no_key_for: Vec<String> = Vec::new();
    for rel in wanted {
        let path = dir(&project.root).join(rel);
        let hash = file_hash(&path)
            .map_err(|e| CliError::new(GENERAL, format!("cannot read {}: {e}", path.display())))?;
        let unchanged = !opts.force && reg.entries.get(rel).map(|e| e.hash == hash).unwrap_or(false);
        if unchanged {
            let pending = reg.entries.get(rel).map(|e| e.kind == "Decal" && !e.image).unwrap_or(false);
            if pending {
                let key = match &cred {
                    Some((k, _)) => Some(k.clone()),
                    None => auth::current_key(opts.profile.as_deref()),
                };
                match key {
                    Some(k) => {
                        if !opts.quiet {
                            ui::step(&format!("Resolving the Image id for {rel}..."));
                        }
                        if let Some(w) = convert_entry(&project.root, &mut reg, rel, &k, 1) {
                            ui::warning(&w);
                        }
                    }
                    None => no_key_for.push(rel.clone()),
                }
            }
            if let Some(e) = reg.entries.get(rel) {
                ids.insert(rel.clone(), e.id);
            }
            continue;
        }
        if !opts.allow_upload {
            return Err(CliError::new(
                GENERAL,
                format!("Asset '{rel}' is new or changed but uploading is disabled (--no-upload); run `stewdio ingredients sync`"),
            ));
        }
        let (key, creator) = match &cred {
            Some(c) => c.clone(),
            None => {
                let c = credentials(project, opts.profile.as_deref())?;
                cred = Some(c.clone());
                c
            }
        };
        if !opts.quiet {
            ui::step(&format!("Uploading asset {rel}..."));
        }
        let (id, kind) = upload_asset(&key, &creator, &path, rel)?;
        let decal_id = if kind == "Decal" { id } else { 0 };
        reg.entries.insert(
            rel.clone(),
            Entry { id, hash, kind: kind.clone(), uploaded: util::now_secs(), decal_id, image: false },
        );
        reg.save(&project.root)?;
        if kind == "Decal" {
            if !opts.quiet {
                ui::step(&format!("Resolving the Image id for {rel}..."));
            }
            if let Some(w) = convert_entry(&project.root, &mut reg, rel, &key, 10) {
                ui::warning(&w);
            }
        }
        if let Some(e) = reg.entries.get(rel) {
            ids.insert(rel.clone(), e.id);
        }
        uploaded += 1;
    }
    if !no_key_for.is_empty() {
        ui::warning(&format!(
            "{} image asset(s) still use Decal ids because no API key is configured to look up their Image ids (run `stewdio auth login`)",
            no_key_for.len()
        ));
    }
    Ok(SyncResult { ids, uploaded })
}

// ------------------------------------------------------------------ command

#[derive(Args)]
pub struct IngredientsArgs {
    #[command(subcommand)]
    pub cmd: Option<IngredientsCmd>,
}

#[derive(Subcommand)]
pub enum IngredientsCmd {
    /// Upload particular files now (names in ingredients/, or paths, which are imported first)
    Upload {
        #[arg(required = true)]
        files: Vec<String>,
        /// Upload again even if the file did not change
        #[arg(long)]
        force: bool,
        /// Authentication profile to use
        #[arg(long)]
        profile: Option<String>,
    },
    /// Copy files into ingredients/ (with no paths, opens a file picker)
    Import {
        paths: Vec<PathBuf>,
        /// Sub-folder of ingredients/ to put them in
        #[arg(long)]
        to: Option<String>,
        /// Replace a different file with the same name
        #[arg(long)]
        force: bool,
    },
    /// List ingredients with their upload state and asset ids
    #[command(visible_alias = "status")]
    List,
    /// Upload new or changed ingredients now (referenced ones by default)
    Sync {
        /// Upload every file in ingredients/, not just referenced ones
        #[arg(long)]
        all: bool,
        /// Upload again even if the file did not change
        #[arg(long)]
        force: bool,
        /// Authentication profile to use
        #[arg(long)]
        profile: Option<String>,
    },
    /// Forget an upload so the file is uploaded again next time
    Forget { path: String },
}

/// Ask the desktop's file dialog for files. None if there is no dialog to show.
fn pick_files() -> Option<CliResult<Vec<PathBuf>>> {
    let tries: Vec<(&str, Vec<&str>)> = if cfg!(target_os = "macos") {
        vec![("osascript", vec![
            "-e", "set picked to choose file with prompt \"Import ingredients\" with multiple selections allowed",
            "-e", "set out to \"\"",
            "-e", "repeat with f in picked",
            "-e", "set out to out & POSIX path of f & linefeed",
            "-e", "end repeat",
            "-e", "out",
        ])]
    } else if cfg!(windows) {
        vec![("powershell", vec![
            "-NoProfile", "-STA", "-Command",
            "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Add-Type -AssemblyName System.Windows.Forms; $d=New-Object System.Windows.Forms.OpenFileDialog; $d.Multiselect=$true; if($d.ShowDialog() -eq 'OK'){$d.FileNames}else{exit 1}",
        ])]
    } else {
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return None;
        }
        vec![
            ("zenity", vec!["--file-selection", "--multiple", "--separator=\n", "--title=Import ingredients"]),
            ("kdialog", vec!["--getopenfilename", ".", "--multiple", "--separate-output"]),
        ]
    };
    for (program, args) in tries {
        match std::process::Command::new(program).args(args).stderr(std::process::Stdio::null()).output() {
            Ok(o) if o.status.success() => {
                return Some(Ok(String::from_utf8_lossy(&o.stdout).lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect()))
            }
            Ok(_) => return Some(Err(CliError::new(GENERAL, "No file was selected"))),
            Err(_) => continue,
        }
    }
    None
}

fn ask_for_files() -> CliResult<Vec<PathBuf>> {
    if let Some(picked) = pick_files() {
        return picked;
    }
    print!("No file dialog is available. Path of the file to import: ");
    std::io::Write::flush(&mut std::io::stdout())?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    // terminals quote paths that are dragged onto them
    let line = line.trim().trim_matches(|c| c == '\'' || c == '"');
    if line.is_empty() {
        return Err(CliError::new(ARGS, "No file was given"));
    }
    Ok(vec![PathBuf::from(line)])
}

/// Copy `from` into the ingredients folder and return its name there.
pub fn import_file(root: &Path, from: &Path, to: Option<&str>, force: bool) -> CliResult<String> {
    if !from.is_file() {
        return Err(CliError::new(ARGS, format!("'{}' is not a file", from.display())));
    }
    let name = from.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let sub = to.unwrap_or("").trim_matches('/');
    if Path::new(sub).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return Err(CliError::new(ARGS, "--to must be a folder inside ingredients/"));
    }
    let rel = if sub.is_empty() { name } else { format!("{sub}/{name}") };
    type_for(&rel).map_err(|e| CliError::new(UNSUPPORTED, e))?;
    let target = dir(root).join(&rel);
    if target.exists() {
        if file_hash(&target)? == file_hash(from)? {
            return Ok(rel);
        }
        if !force {
            return Err(CliError::new(GENERAL, format!("{rel} already exists with different contents (use --force to replace it)")));
        }
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(from, &target)?;
    Ok(rel)
}

pub fn run(a: IngredientsArgs) -> CliResult<()> {
    let root = Project::current()?.root;
    migrate(&root)?;
    let project = Project::load(&root)?;
    let mut reg = Registry::load(&root);
    match a.cmd.unwrap_or(IngredientsCmd::List) {
        IngredientsCmd::Import { paths, to, force } => {
            let paths = if paths.is_empty() { ask_for_files()? } else { paths };
            for p in paths {
                let rel = import_file(&root, &p, to.as_deref(), force)?;
                ui::success(&format!("Imported {rel}  (use it as file://{rel})"));
            }
        }
        IngredientsCmd::Upload { files, force, profile } => {
            let mut wanted = BTreeSet::new();
            for f in files {
                let name = f.strip_prefix("ingredients/").unwrap_or(&f).to_string();
                let rel = if known_files(&root).contains(&name) {
                    name
                } else {
                    let path = Path::new(&f);
                    let inside = path.canonicalize().ok().and_then(|p| {
                        let base = dir(&root).canonicalize().ok()?;
                        p.strip_prefix(base).ok().map(|r| r.to_string_lossy().replace('\\', "/"))
                    });
                    match inside {
                        Some(r) => r,
                        None => import_file(&root, path, None, false)?,
                    }
                };
                wanted.insert(rel);
            }
            let res = ensure_uploaded(&project, &wanted, &SyncOpts { allow_upload: true, force, quiet: false, profile })?;
            for rel in &wanted {
                if let Some(id) = res.ids.get(rel) {
                    println!("{rel}  rbxassetid://{id}");
                }
            }
            println!("{} uploaded, {} already up to date", res.uploaded, wanted.len() - res.uploaded);
        }
        IngredientsCmd::List => {
            let known = known_files(&root);
            let col = collect(&fsproj::load(&root, project.is_model()).roots, &known);
            let mut files: Vec<&String> = known.iter().filter(|f| !f.ends_with(".gitkeep")).collect();
            files.sort();
            if files.is_empty() {
                println!("No ingredients yet. Add some with `stewdio ingredients import` and use them as file://name.png");
            }
            for f in files {
                let state = match reg.entries.get(f.as_str()) {
                    Some(e) if file_hash(&dir(&root).join(f)).is_ok_and(|h| h == e.hash) => {
                        let note = if e.kind == "Decal" && !e.image { " (Decal id; Image id not resolved yet)" } else { "" };
                        format!("uploaded {}  rbxassetid://{}{note}", util::fmt_time(e.uploaded), e.id)
                    }
                    Some(_) => "changed since upload".to_string(),
                    None => "not uploaded".to_string(),
                };
                println!("{f:<32} {state}{}", if col.refs.contains(f) { "" } else { "  (unused)" });
            }
            for m in &col.missing {
                ui::error(m);
            }
            for k in reg.entries.keys().filter(|k| !known.contains(*k)) {
                ui::warning(&format!("{REGISTRY} lists '{k}' but the file no longer exists"));
            }
        }
        IngredientsCmd::Sync { all, force, profile } => {
            let known = known_files(&root);
            let col = collect(&fsproj::load(&root, project.is_model()).roots, &known);
            if !col.missing.is_empty() {
                for m in &col.missing {
                    ui::error(m);
                }
                return Err(CliError::new(GENERAL, "Fix the missing ingredient references first"));
            }
            let wanted: BTreeSet<String> = if all { known.into_iter().filter(|f| type_for(f).is_ok()).collect() } else { col.refs };
            let res = ensure_uploaded(&project, &wanted, &SyncOpts { allow_upload: true, force, quiet: false, profile })?;
            println!("{} uploaded, {} already up to date", res.uploaded, wanted.len() - res.uploaded);
        }
        IngredientsCmd::Forget { path } => {
            let rel = path.strip_prefix("ingredients/").unwrap_or(&path);
            if reg.entries.remove(rel).is_none() {
                return Err(CliError::new(ARGS, format!("'{rel}' is not in {REGISTRY}")));
            }
            reg.save(&root)?;
            println!("Forgot {rel}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn finds_and_rewrites_references() {
        let k = known(&["sprite.png", "ui/my icon.png"]);
        let text = "local a = \"file://sprite.png\"\nlocal b = 'file://ui/my icon.png'\nprint(\"file://nope.png\")";
        let refs = scan(text, &k);
        assert_eq!(refs.len(), 3);
        assert_eq!(refs[0].target, Ok("sprite.png".to_string()));
        assert_eq!(refs[1].target, Ok("ui/my icon.png".to_string()));
        assert!(refs[2].target.is_err());
        let mut ids = HashMap::new();
        ids.insert("sprite.png".to_string(), 111u64);
        ids.insert("ui/my icon.png".to_string(), 222u64);
        let mut t = text.to_string();
        rewrite_text(&mut t, &k, &ids);
        assert!(t.contains("\"rbxassetid://111\""));
        assert!(t.contains("'rbxassetid://222'"));
        assert!(t.contains("file://nope.png"));
    }

    #[test]
    fn finds_image_id_in_decal_xml() {
        let xml = "<roblox><Item class=\"Decal\"><Properties><Content name=\"Texture\"><url>http://www.roblox.com/asset/?id=987654</url></Content></Properties></Item></roblox>";
        assert_eq!(image_id_from_decal(xml.as_bytes(), 1), Some(987654));
        assert_eq!(image_id_from_decal(b"<roblox></roblox>", 1), None);
        assert_eq!(ids_in("rbxassetid://12 and Asset/?ID=34"), vec![12, 34]);
    }

    #[test]
    fn registry_round_trips() {
        let dir = std::env::temp_dir().join(format!("stewdio-reg-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut r = Registry::default();
        r.entries.insert("a b.png".to_string(), Entry { id: 42, hash: "h-1".to_string(), kind: "Decal".to_string(), uploaded: 7, decal_id: 41, image: true });
        r.save(&dir).unwrap();
        let back = Registry::load(&dir);
        assert_eq!(back.entries["a b.png"].id, 42);
        assert_eq!(back.entries["a b.png"].decal_id, 41);
        assert!(back.entries["a b.png"].image);
        let _ = fs::remove_dir_all(&dir);
    }
}
