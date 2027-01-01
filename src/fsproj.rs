//! Filesystem project <-> Instance tree.
use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::hjson::{self, Value};
use crate::ignore::IgnoreSet;
use crate::model::*;
use crate::project::Project;
use crate::util;

const RESERVED: &[&str] = &[
    "project.toml",
    ".stewdioignore",
    "instance.data.hjson",
    "init.server.lua",
    "init.client.lua",
    "init.module.lua",
];

// ------------------------------------------------------------- writing

pub struct WriteOptions {
    pub write_scripts: bool,
}

pub fn meta_value(inst: &Instance) -> Value {
    let props: Vec<(String, Value)> =
        inst.properties.iter().map(|p| (p.name.clone(), prop_to_hjson(p))).collect();
    Value::Object(vec![
        ("$className".to_string(), Value::Str(inst.class.clone())),
        ("$name".to_string(), Value::Str(inst.name.clone())),
        ("$id".to_string(), Value::Str(inst.id.clone())),
        ("Properties".to_string(), Value::Object(props)),
        ("Attributes".to_string(), Value::Object(Vec::new())),
        ("Tags".to_string(), Value::Array(inst.tags.iter().map(|t| Value::Str(t.clone())).collect())),
    ])
}

pub fn meta_text(inst: &Instance) -> String {
    hjson::to_string_with_header(&meta_value(inst), "Stewdio instance metadata (HJSON)")
}

pub fn write_meta(dir: &Path, inst: &Instance) -> io::Result<()> {
    fs::write(dir.join("Instance.data.hjson"), meta_text(inst))
}

pub fn unique(used: &mut HashSet<String>, base: &str, make: impl Fn(&str) -> String) -> (String, String) {
    let mut b = base.to_string();
    let mut n = 1;
    loop {
        let f = make(&b);
        let key = f.to_lowercase();
        if !used.contains(&key) {
            used.insert(key);
            return (b, f);
        }
        n += 1;
        b = format!("{base}~{n}");
    }
}

pub fn write_children(
    dir: &Path,
    children: &[Instance],
    opts: &WriteOptions,
    warnings: &mut Vec<String>,
) -> io::Result<()> {
    let mut used: HashSet<String> = RESERVED.iter().map(|s| s.to_string()).collect();
    for c in children {
        write_instance(dir, c, &mut used, opts, warnings)?;
    }
    Ok(())
}

fn write_instance(
    dir: &Path,
    inst: &Instance,
    used: &mut HashSet<String>,
    opts: &WriteOptions,
    warnings: &mut Vec<String>,
) -> io::Result<()> {
    let base = util::sanitize_name(&inst.name);
    let kind = script_kind(&inst.class);
    // Scripts are always a file plus sidecar; a script with children also gets a companion
    // folder with the same name (`Main.server.lua` + `Main/`) that holds its children.
    if opts.write_scripts && inst.source.is_some() && kind.is_some() {
        let kind = kind.unwrap_or("module");
        let mut b = base.clone();
        let mut n = 1;
        let fname = loop {
            let f = format!("{b}.{kind}.lua");
            let (fk, dk) = (f.to_lowercase(), b.to_lowercase());
            if !used.contains(&fk) && !used.contains(&dk) {
                used.insert(fk);
                used.insert(dk);
                break f;
            }
            n += 1;
            b = format!("{base}~{n}");
        };
        if b != base {
            warnings.push(format!("'{}' was renamed to '{}' on disk (name collision)", inst.name, b));
        }
        let stem = format!("{b}.{kind}");
        fs::write(dir.join(&fname), inst.source.as_deref().unwrap_or(""))?;
        fs::write(dir.join(format!("{stem}.data.hjson")), meta_text(inst))?;
        if !inst.children.is_empty() {
            let companion = dir.join(&b);
            fs::create_dir_all(&companion)?;
            write_children(&companion, &inst.children, opts, warnings)?;
        }
        return Ok(());
    }
    let (b, dname) = unique(used, &base, |b: &str| b.to_string());
    if b != base {
        warnings.push(format!("'{}' was renamed to '{}' on disk (name collision)", inst.name, b));
    }
    let d = dir.join(&dname);
    fs::create_dir_all(&d)?;
    write_meta(&d, inst)?;
    if opts.write_scripts {
        if let (Some(k), Some(src)) = (kind, inst.source.as_ref()) {
            fs::write(d.join(format!("init.{k}.lua")), src)?;
        }
    }
    write_children(&d, &inst.children, opts, warnings)
}

// ------------------------------------------------------ package folders

/// Stewally's folders at the project root (as in Wally), and where each appears in the game.
/// Model projects have no services, so their package folders are ordinary folders.
pub fn package_mounts(root: &Path, model: bool) -> Vec<(&'static str, Vec<String>)> {
    if model {
        return Vec::new();
    }
    let set = Project::load(root).map(|p| p.file.stewally).unwrap_or_default();
    [
        ("Packages", set.shared, "ReplicatedStorage/Packages"),
        ("ServerPackages", set.server, "ServerScriptService/ServerPackages"),
        ("DevPackages", set.dev, "ReplicatedStorage/DevPackages"),
    ]
    .into_iter()
    .map(|(disk, path, default)| {
        let path = path.unwrap_or_else(|| default.to_string());
        (disk, path.split('/').filter(|p| !p.is_empty()).map(str::to_string).collect::<Vec<String>>())
    })
    .filter(|(_, parts)| parts.len() >= 2)
    .collect()
}

/// Put a package folder at `parts`, making the service and folders above it if needed.
/// False if something that is not a package folder is already there.
fn attach(roots: &mut Vec<Instance>, parts: &[String], mut inst: Instance) -> bool {
    let Some((name, parents)) = parts.split_last() else { return false };
    let mut list = roots;
    for (n, part) in parents.iter().enumerate() {
        let i = match list.iter().position(|c| &c.name == part) {
            Some(i) => i,
            None => {
                let class = if n == 0 { part.as_str() } else { "Folder" };
                list.push(Instance::new(&format!("auto:{}", parts[..=n].join("/")), class, part));
                list.len() - 1
            }
        };
        list = &mut list[i].children;
    }
    if let Some(i) = list.iter().position(|c| &c.name == name) {
        if !list[i].children.iter().any(|c| c.name == "_Index") {
            return false;
        }
        list.remove(i); // left over from an install by an older version
    }
    inst.name = name.clone();
    list.push(inst);
    true
}

/// Take the package folder at `parts` out of the tree.
fn detach(list: &mut Vec<Instance>, parts: &[String]) -> Option<Instance> {
    let (first, rest) = parts.split_first()?;
    let i = list.iter().position(|c| &c.name == first)?;
    if rest.is_empty() {
        return list[i].children.iter().any(|c| c.name == "_Index").then(|| list.remove(i));
    }
    detach(&mut list[i].children, rest)
}

fn is_package_dir(dir: &Path) -> bool {
    dir.join("_Index").is_dir() && dir.join("Instance.data.hjson").is_file()
}

// ------------------------------------------------------------- reading

pub struct Diag {
    pub is_error: bool,
    pub msg: String,
}

pub struct Loaded {
    pub roots: Vec<Instance>,
    pub diags: Vec<Diag>,
    pub ignored: usize,
}

struct Loader {
    ignore: IgnoreSet,
    diags: Vec<Diag>,
    ignored: usize,
}

pub fn load(root: &Path, model: bool) -> Loaded {
    let mut l = Loader { ignore: IgnoreSet::load(root), diags: Vec::new(), ignored: 0 };
    let mut roots = Vec::new();
    let mounts = package_mounts(root, model);
    for (name, p, is_dir) in l.entries(root) {
        if name.starts_with('.') || name == "Project.toml" || (is_dir && (name == "assets" || name == "ingredients")) {
            continue;
        }
        if l.ignore.is_ignored(&name, is_dir) {
            l.ignored += 1;
            continue;
        }
        if !is_dir {
            continue; // loose files at the project root (README, .gitignore, ...)
        }
        if mounts.iter().any(|m| m.0 == name) && is_package_dir(&p) {
            continue; // placed inside its service below
        }
        if let Some(i) = l.load_dir(&p, &name, !model) {
            roots.push(i);
        }
    }
    for (disk, parts) in &mounts {
        let dir = root.join(disk);
        if !is_package_dir(&dir) || l.ignore.is_ignored(disk, true) {
            continue;
        }
        if let Some(i) = l.load_dir(&dir, disk, false) {
            if !attach(&mut roots, parts, i) {
                l.err(format!("{disk}/ belongs at {}, but something else is already there", parts.join("/")));
            }
        }
    }
    let mut diags = l.diags;
    if let Some(u) = crate::universe::universe_of(root) {
        crate::universe::mount(&u, &mut roots, &mut diags);
    }
    Loaded { roots, diags, ignored: l.ignored }
}

/// Load one folder of instances that lives outside a project tree (universe packages).
pub fn load_folder(dir: &Path, rel: &str, diags: &mut Vec<Diag>) -> Option<Instance> {
    if !dir.is_dir() {
        return None;
    }
    let mut l = Loader { ignore: IgnoreSet::load(dir), diags: Vec::new(), ignored: 0 };
    let inst = l.load_dir(dir, rel, false);
    diags.append(&mut l.diags);
    inst
}

fn init_kind(name: &str) -> Option<&'static str> {
    match name {
        "init.server.lua" => Some("server"),
        "init.client.lua" => Some("client"),
        "init.module.lua" => Some("module"),
        _ => None,
    }
}

impl Loader {
    fn err(&mut self, msg: String) {
        self.diags.push(Diag { is_error: true, msg });
    }

    fn warn(&mut self, msg: String) {
        self.diags.push(Diag { is_error: false, msg });
    }

    fn entries(&mut self, dir: &Path) -> Vec<(String, PathBuf, bool)> {
        let mut v = Vec::new();
        match fs::read_dir(dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    let p = e.path();
                    let is_dir = p.is_dir();
                    v.push((name, p, is_dir));
                }
            }
            Err(e) => self.err(format!("cannot read directory {}: {e}", dir.display())),
        }
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    fn read_source(&mut self, p: &Path, rel: &str) -> Option<String> {
        match fs::read(p) {
            Ok(b) => Some(String::from_utf8_lossy(&b).into_owned()),
            Err(e) => {
                self.err(format!("{rel}: cannot read script ({e})"));
                None
            }
        }
    }

    fn read_meta(&mut self, path: &Path, rel: &str) -> Option<Value> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.err(format!("{rel}: cannot read instance metadata ({e})"));
                return None;
            }
        };
        match hjson::parse(&text) {
            Ok(v) => Some(v),
            Err(e) => {
                self.err(format!("Invalid instance metadata in {rel}: {e}"));
                None
            }
        }
    }

    /// Load the instances inside a directory. With `allow_init`, `init.*.lua` files define the
    /// directory's own script source (returned as the second value).
    fn load_entries(&mut self, path: &Path, rel: &str, allow_init: bool) -> (Vec<Instance>, Option<(String, String)>) {
        let mut init_src: Option<(String, String)> = None;
        let mut children = Vec::new();
        let entries = self.entries(path);
        let names: HashSet<String> = entries.iter().map(|e| e.0.clone()).collect();
        // names of scripts that may own a companion folder
        let mut script_names: HashSet<String> = HashSet::new();
        for (n, _, is_dir) in &entries {
            if *is_dir {
                continue;
            }
            if let Some(stem) = n.strip_suffix(".lua") {
                let name = stem
                    .strip_suffix(".server")
                    .or_else(|| stem.strip_suffix(".client"))
                    .or_else(|| stem.strip_suffix(".module"))
                    .unwrap_or(stem);
                script_names.insert(name.to_string());
            }
        }
        for (name, p, is_dir) in entries {
            let child_rel = format!("{rel}/{name}");
            if self.ignore.is_ignored(&child_rel, is_dir) {
                self.ignored += 1;
                continue;
            }
            if is_dir {
                if script_names.contains(&name) && !p.join("Instance.data.hjson").is_file() {
                    continue; // children of the script with the same name
                }
                if let Some(c) = self.load_dir(&p, &child_rel, false) {
                    children.push(c);
                }
                continue;
            }
            if name == "Instance.data.hjson" {
                continue;
            }
            if let Some(kind) = init_kind(&name) {
                if allow_init {
                    if let Some(src) = self.read_source(&p, &child_rel) {
                        init_src = Some((kind.to_string(), src));
                    }
                } else {
                    self.warn(format!("{child_rel}: init script ignored inside a script's companion folder"));
                }
                continue;
            }
            if let Some(stem) = name.strip_suffix(".data.hjson") {
                if !names.contains(&format!("{stem}.lua")) {
                    self.warn(format!("{child_rel}: metadata file has no matching .lua script"));
                }
                continue;
            }
            if let Some(stem) = name.strip_suffix(".lua") {
                if let Some(c) = self.load_script(&p, &child_rel, stem, path, rel) {
                    children.push(c);
                }
                continue;
            }
            self.warn(format!("{child_rel}: unsupported file ignored"));
        }
        (children, init_src)
    }

    fn load_dir(&mut self, path: &Path, rel: &str, top: bool) -> Option<Instance> {
        let dirname = path.file_name()?.to_string_lossy().to_string();
        let meta_path = path.join("Instance.data.hjson");
        let meta: Option<Value> = if meta_path.is_file() {
            match self.read_meta(&meta_path, rel) {
                Some(v) => Some(v),
                None => return None,
            }
        } else {
            None
        };
        if meta.is_none() {
            if top {
                self.warn(format!("{rel}: directory has no Instance.data.hjson and was skipped"));
                return None;
            }
            self.warn(format!("{rel}: no Instance.data.hjson, treating as a Folder"));
        }

        let (children, init_src) = self.load_entries(path, rel, true);

        let default_class: String = match (&init_src, &meta) {
            (Some((k, _)), _) => class_for_kind(k).unwrap_or("ModuleScript").to_string(),
            (None, Some(_)) => String::new(),
            (None, None) => "Folder".to_string(),
        };
        let mut inst = self.build_instance(meta.as_ref(), &default_class, &dirname, rel)?;
        if let Some((k, src)) = init_src {
            inst.file = Some(path.join(format!("init.{k}.lua")));
            inst.source = Some(src);
        }
        inst.children = children;
        Some(inst)
    }

    fn load_script(&mut self, p: &Path, rel: &str, stem: &str, dir: &Path, dir_rel: &str) -> Option<Instance> {
        let (name_stem, kind) = if let Some(s) = stem.strip_suffix(".server") {
            (s, "server")
        } else if let Some(s) = stem.strip_suffix(".client") {
            (s, "client")
        } else if let Some(s) = stem.strip_suffix(".module") {
            (s, "module")
        } else {
            self.warn(format!("{rel}: plain .lua file treated as a ModuleScript"));
            (stem, "module")
        };
        let src = self.read_source(p, rel)?;
        let sidecar = dir.join(format!("{stem}.data.hjson"));
        let meta: Option<Value> = if sidecar.is_file() {
            match self.read_meta(&sidecar, rel) {
                Some(v) => Some(v),
                None => return None,
            }
        } else {
            None
        };
        let default_class = class_for_kind(kind).unwrap_or("ModuleScript");
        let mut inst = self.build_instance(meta.as_ref(), default_class, name_stem, rel)?;
        inst.source = Some(src);
        inst.file = Some(p.to_path_buf());
        // companion folder: `Name/` next to `Name.server.lua` holds the script's children
        let companion = dir.join(name_stem);
        if companion.is_dir() && !companion.join("Instance.data.hjson").is_file() {
            let comp_rel = format!("{dir_rel}/{name_stem}");
            if !self.ignore.is_ignored(&comp_rel, true) {
                let (kids, _) = self.load_entries(&companion, &comp_rel, false);
                inst.children = kids;
            }
        }
        Some(inst)
    }

    fn build_instance(
        &mut self,
        meta: Option<&Value>,
        default_class: &str,
        default_name: &str,
        rel: &str,
    ) -> Option<Instance> {
        let mut class = default_class.to_string();
        let mut name = default_name.to_string();
        let mut id: Option<String> = None;
        let mut props: Vec<Property> = Vec::new();
        let mut tags: Vec<String> = Vec::new();
        let mut source: Option<String> = None;

        if let Some(m) = meta {
            if !matches!(m, Value::Object(_)) {
                self.err(format!("{rel}: instance metadata must be an object"));
                return None;
            }
            match m.get("$className") {
                Some(Value::Str(s)) => class = s.clone(),
                Some(_) => {
                    self.err(format!("{rel}: $className must be a string"));
                    return None;
                }
                None => {
                    if class.is_empty() {
                        self.err(format!("{rel}: invalid instance metadata, missing $className"));
                        return None;
                    }
                }
            }
            if let Some(Value::Str(s)) = m.get("$name") {
                name = s.clone();
            }
            if let Some(Value::Str(s)) = m.get("$id") {
                id = Some(s.clone());
            }
            match m.get("Properties") {
                Some(Value::Object(o)) => {
                    for (k, v) in o {
                        if k == "Name" {
                            if let Value::Str(s) = v {
                                name = s.clone();
                            }
                            continue;
                        }
                        if k == "Source" && is_script_class(&class) {
                            if let Value::Str(s) = v {
                                source = Some(s.clone());
                                continue;
                            }
                        }
                        match hjson_to_prop(k, v) {
                            Ok(p) => props.push(p),
                            Err(e) => self.err(format!("{rel}: {e}")),
                        }
                    }
                }
                Some(_) => self.err(format!("{rel}: Properties must be an object")),
                None => {}
            }
            if let Some(Value::Object(a)) = m.get("Attributes") {
                if !a.is_empty() {
                    self.warn(format!("{rel}: attributes are not serialized in v0.1 and will be dropped"));
                }
            }
            match m.get("Tags") {
                Some(Value::Array(t)) => {
                    for x in t {
                        match x {
                            Value::Str(s) => tags.push(s.clone()),
                            _ => self.err(format!("{rel}: Tags must be strings")),
                        }
                    }
                }
                Some(_) => self.err(format!("{rel}: Tags must be an array")),
                None => {}
            }
        }

        let id = id.unwrap_or_else(|| format!("auto:{rel}"));
        Some(Instance { id, class, name, properties: props, tags, source, children: Vec::new(), file: None })
    }
}

// ------------------------------------------------------------- saving

/// Write `roots` back into the project directory. The directories that held the previous
/// instances are moved to `.stewdio/backup/<timestamp>/` first (the newest 5 are kept).
pub fn save_project(root: &Path, model: bool, roots: &[Instance]) -> io::Result<Option<PathBuf>> {
    let ignore = IgnoreSet::load(root);
    let backup = root.join(".stewdio").join("backup").join(util::now_secs().to_string());
    let mut moved = false;
    // package folders are saved at the project root, not inside their services
    let mut roots = roots.to_vec();
    let mut packages = Vec::new();
    if let Some(u) = crate::universe::universe_of(root) {
        let taken = crate::universe::take(&mut roots);
        crate::universe::save_back(&u, taken)?;
    }
    for (disk, parts) in package_mounts(root, model) {
        if ignore.is_ignored(disk, true) || roots.iter().any(|r| r.name == disk) {
            continue;
        }
        if let Some(i) = detach(&mut roots, &parts) {
            packages.push((disk, i));
        }
    }
    for e in fs::read_dir(root)?.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if !p.is_dir() || name.starts_with('.') || name == "assets" || name == "ingredients" || ignore.is_ignored(&name, true) {
            continue;
        }
        if model || p.join("Instance.data.hjson").is_file() {
            fs::create_dir_all(&backup)?;
            fs::rename(&p, backup.join(&name))?;
            moved = true;
        }
    }
    let mut warnings = Vec::new();
    write_children(root, &roots, &WriteOptions { write_scripts: true }, &mut warnings)?;
    for (disk, inst) in &packages {
        let dir = root.join(disk);
        fs::create_dir_all(&dir)?;
        write_meta(&dir, inst)?;
        write_children(&dir, &inst.children, &WriteOptions { write_scripts: true }, &mut warnings)?;
    }
    prune_backups(root, 5);
    Ok(if moved { Some(backup) } else { None })
}

fn prune_backups(root: &Path, keep: usize) {
    let dir = root.join(".stewdio").join("backup");
    let mut names: Vec<String> = match fs::read_dir(&dir) {
        Ok(rd) => rd.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect(),
        Err(_) => return,
    };
    names.sort();
    while names.len() > keep {
        let n = names.remove(0);
        let _ = fs::remove_dir_all(dir.join(n));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_live_at_the_root_and_load_into_their_service() {
        let dir = util::temp_dir("mount-test").unwrap();
        let mut service = Instance::new("a", "ReplicatedStorage", "ReplicatedStorage");
        let mut packages = Instance::new("b", "Folder", "Packages");
        packages.children.push(Instance::new("c", "Folder", "_Index"));
        service.children.push(packages);
        save_project(&dir, false, &[service]).unwrap();
        assert!(dir.join("Packages/_Index").is_dir());
        assert!(!dir.join("ReplicatedStorage/Packages").exists());
        let loaded = load(&dir, false);
        assert_eq!(loaded.roots[0].children[0].name, "Packages");
        fs::remove_dir_all(dir).unwrap();
    }
}
