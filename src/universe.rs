//! Universes: one `Project.toml`, one folder per place, and `StewdioPackages/` shared by all of them.
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::*;
use crate::fsproj::{self, Diag, WriteOptions};
use crate::model::{Instance, PropValue};
use crate::project::{CompilerSection, DecompilerSection, IngredientsSection, StewallySection, TemplatesSection};
use crate::util;

pub const PACKAGES: &str = "StewdioPackages";
/// (folder under StewdioPackages/, service it appears in)
pub const REALMS: [(&str, &str); 2] = [("Shared", "ReplicatedStorage"), ("Server", "ServerScriptService")];
/// StarterPlayer properties that may be set for every place in `[character]`.
const CHARACTER: &[(&str, &str)] = &[
    ("CharacterWalkSpeed", "float"),
    ("CharacterUseJumpPower", "bool"),
    ("CharacterJumpPower", "float"),
    ("CharacterJumpHeight", "float"),
    ("CharacterMaxSlopeAngle", "float"),
    ("CameraMaxZoomDistance", "float"),
    ("CameraMinZoomDistance", "float"),
    ("AutoJumpEnabled", "bool"),
    ("LoadCharacterAppearance", "bool"),
];

#[derive(Debug, Clone, Deserialize)]
pub struct UniverseSection {
    pub name: String,
    /// The start place's folder (default: the universe name, as Roblox does).
    pub start: Option<String>,
    pub universe_id: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct PlaceEntry {
    pub place_id: Option<u64>,
    pub output: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UniverseFile {
    pub universe: UniverseSection,
    #[serde(default)]
    pub places: BTreeMap<String, PlaceEntry>,
    #[serde(default)]
    pub compiler: CompilerSection,
    #[serde(default)]
    pub decompiler: DecompilerSection,
    #[serde(default)]
    pub templates: TemplatesSection,
    #[serde(default)]
    pub ingredients: IngredientsSection,
    #[serde(default)]
    pub stewally: StewallySection,
    #[serde(default)]
    pub character: toml::Table,
    #[serde(default)]
    pub avatar: toml::Table,
}

impl UniverseFile {
    pub fn start(&self) -> &str {
        self.universe.start.as_deref().unwrap_or(&self.universe.name)
    }
}

/// `Ok(None)` when `root/Project.toml` is missing or is an ordinary project.
pub fn read(root: &Path) -> CliResult<Option<UniverseFile>> {
    let Ok(text) = fs::read_to_string(root.join("Project.toml")) else { return Ok(None) };
    let bad = |e: String| CliError::new(PROJECT, format!("Invalid Project.toml: {e}"));
    let table: toml::Table = toml::from_str(&text).map_err(|e| bad(e.to_string()))?;
    if !table.contains_key("universe") {
        return Ok(None);
    }
    let file: UniverseFile = toml::from_str(&text).map_err(|e| bad(e.to_string()))?;
    for name in file.places.keys() {
        check_name(name)?;
    }
    for (k, v) in &file.character {
        let ok = CHARACTER.iter().any(|(n, t)| {
            n == k && if *t == "bool" { v.is_bool() } else { v.is_integer() || v.is_float() }
        });
        if !ok {
            let names: Vec<&str> = CHARACTER.iter().map(|c| c.0).collect();
            return Err(bad(format!("[character] {k} is unknown or has the wrong type (allowed: {})", names.join(", "))));
        }
    }
    Ok(Some(file))
}

pub fn check_name(name: &str) -> CliResult<()> {
    let reserved = [PACKAGES, "ingredients", "assets", "build"];
    if name.trim().is_empty()
        || name.starts_with('.')
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        || reserved.iter().any(|r| r.eq_ignore_ascii_case(name))
    {
        return Err(CliError::new(ARGS, format!("'{name}' cannot be used as a place or universe folder name")));
    }
    Ok(())
}

/// The universe that the directory `place` belongs to.
pub fn universe_of(place: &Path) -> Option<PathBuf> {
    if place.join("Project.toml").is_file() {
        return None;
    }
    let abs = fs::canonicalize(place).ok()?;
    let parent = abs.parent()?;
    let file = read(parent).ok()??;
    file.places.contains_key(abs.file_name()?.to_str()?).then(|| parent.to_path_buf())
}

// ------------------------------------------------------------- packages

/// The universe's packages as (realm, folder instance). Missing realm folders are left out.
pub fn load_packages(uroot: &Path, diags: &mut Vec<Diag>) -> Vec<(&'static str, Instance)> {
    let mut out = Vec::new();
    for (disk, service) in REALMS {
        let dir = uroot.join(PACKAGES).join(disk);
        if !dir.is_dir() {
            continue;
        }
        let Some(mut inst) = fsproj::load_folder(&dir, &format!("{PACKAGES}/{disk}"), diags) else { continue };
        inst.name = PACKAGES.to_string();
        // package ids get their own namespace so they never collide with a place's ids
        let mut ids = HashMap::new();
        rename_ids(&mut inst, &format!("pkg-{disk}:"), &mut ids);
        remap_refs(&mut inst, &ids);
        out.push((service, inst));
    }
    out
}

fn rename_ids(i: &mut Instance, prefix: &str, ids: &mut HashMap<String, String>) {
    let new = format!("{prefix}{}", i.id);
    ids.insert(std::mem::replace(&mut i.id, new.clone()), new);
    for c in &mut i.children {
        rename_ids(c, prefix, ids);
    }
}

fn remap_refs(i: &mut Instance, ids: &HashMap<String, String>) {
    for p in &mut i.properties {
        if p.ty == "Ref" {
            if let PropValue::Text(t) = &mut p.value {
                if let Some(n) = ids.get(t.as_str()) {
                    *t = n.clone();
                }
            }
        }
    }
    for c in &mut i.children {
        remap_refs(c, ids);
    }
}

fn service<'a>(roots: &'a mut Vec<Instance>, name: &str) -> &'a mut Instance {
    let i = match roots.iter().position(|r| r.class == name) {
        Some(i) => i,
        None => {
            roots.push(Instance::new(&format!("auto:{name}"), name, name));
            roots.len() - 1
        }
    };
    &mut roots[i]
}

/// Put the universe packages into a place tree.
pub fn mount(uroot: &Path, roots: &mut Vec<Instance>, diags: &mut Vec<Diag>) {
    for (svc, inst) in load_packages(uroot, diags) {
        let s = service(roots, svc);
        if s.children.iter().any(|c| c.name == PACKAGES) {
            diags.push(Diag {
                is_error: true,
                msg: format!("{svc}/{PACKAGES} is reserved for the universe packages, but the place has its own"),
            });
        } else {
            s.children.push(inst);
        }
    }
}

/// Remove the package folders from a place tree.
pub fn take(roots: &mut [Instance]) -> Vec<(&'static str, Instance)> {
    let mut out = Vec::new();
    for (disk, svc) in REALMS {
        for r in roots.iter_mut().filter(|r| r.class == svc) {
            if let Some(i) = r.children.iter().position(|c| c.name == PACKAGES) {
                out.push((disk, r.children.remove(i)));
            }
        }
    }
    out
}

/// Stable text of a tree's content (ids excluded), for change detection.
pub fn describe(i: &Instance, out: &mut String) {
    out.push_str(&format!("({}|{:?}|{:?}|{:?}", i.class, i.name, i.tags, i.source));
    let mut props: Vec<String> = i.properties.iter().filter(|p| p.ty != "Ref").map(|p| format!("{p:?}")).collect();
    props.sort();
    out.push_str(&props.concat());
    for c in &i.children {
        describe(c, out);
    }
    out.push(')');
}

/// Write package folders edited in a place (e.g. in the explorer) back to the universe.
/// Unchanged realms are not touched; replaced ones are backed up first.
pub fn save_back(uroot: &Path, taken: Vec<(&'static str, Instance)>) -> std::io::Result<()> {
    for (disk, mut inst) in taken {
        let prefix = format!("pkg-{disk}:");
        let mut ids = HashMap::new();
        strip_prefix(&mut inst, &prefix, &mut ids);
        remap_refs(&mut inst, &ids);
        let mut diags = Vec::new();
        let dir = uroot.join(PACKAGES).join(disk);
        if let Some(old) = fsproj::load_folder(&dir, &format!("{PACKAGES}/{disk}"), &mut diags) {
            let (mut a, mut b) = (String::new(), String::new());
            old.children.iter().for_each(|c| describe(c, &mut a));
            inst.children.iter().for_each(|c| describe(c, &mut b));
            if a == b {
                continue;
            }
        }
        if diags.iter().any(|d| d.is_error) {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "the universe packages have errors; fix them before saving"));
        }
        if dir.is_dir() {
            let backup = uroot.join(".stewdio").join("backup").join(format!("{}-{disk}", util::now_secs()));
            fs::create_dir_all(backup.parent().unwrap_or(uroot))?;
            fs::rename(&dir, &backup)?;
        }
        fs::create_dir_all(&dir)?;
        inst.name = disk.to_string();
        fsproj::write_meta(&dir, &inst)?;
        let mut warnings = Vec::new();
        fsproj::write_children(&dir, &inst.children, &WriteOptions { write_scripts: true }, &mut warnings)?;
    }
    Ok(())
}

fn strip_prefix(i: &mut Instance, prefix: &str, ids: &mut HashMap<String, String>) {
    if let Some(rest) = i.id.strip_prefix(prefix) {
        let new = rest.to_string();
        ids.insert(std::mem::replace(&mut i.id, new.clone()), new);
    }
    for c in &mut i.children {
        strip_prefix(c, prefix, ids);
    }
}

fn paths(i: &Instance, prefix: &str, out: &mut HashMap<String, String>) {
    for c in &i.children {
        let p = format!("{prefix}/{}", c.name);
        out.entry(p.clone()).or_insert_with(|| c.id.clone());
        paths(c, &p, out);
    }
}

fn all_ids(i: &Instance, path: &str, out: &mut Vec<(String, String)>) {
    out.push((i.id.clone(), path.to_string()));
    for c in &i.children {
        all_ids(c, &format!("{path}/{}", c.name), out);
    }
}

/// Replace only the package folders of a downloaded place. References from elsewhere in the
/// place to old package instances follow the instance with the same path, or become null.
pub fn replace_packages(roots: &mut Vec<Instance>, packages: &[(&'static str, Instance)]) {
    let mut ids = HashMap::new();
    for (svc, new) in packages {
        let s = service(roots, svc);
        let mut new_paths = HashMap::from([(String::new(), new.id.clone())]);
        paths(new, "", &mut new_paths);
        let mut old = Vec::new();
        while let Some(i) = s.children.iter().position(|c| c.name == PACKAGES) {
            all_ids(&s.children.remove(i), "", &mut old);
        }
        for (id, path) in old {
            ids.insert(id, new_paths.get(&path).cloned().unwrap_or_else(|| "null".to_string()));
        }
        s.children.push(new.clone());
    }
    for r in roots {
        remap_refs(r, &ids);
    }
}

/// Set `[character]` values on StarterPlayer.
pub fn apply_character(table: &toml::Table, roots: &mut Vec<Instance>) {
    if table.is_empty() {
        return;
    }
    let s = service(roots, "StarterPlayer");
    for (name, ty) in CHARACTER {
        if let Some(v) = table.get(*name) {
            s.properties.retain(|p| p.name != *name);
            s.properties.push(crate::model::Property {
                name: name.to_string(),
                ty: ty.to_string(),
                value: PropValue::Text(v.to_string()),
            });
        }
    }
}

#[cfg(test)]
mod tests;
