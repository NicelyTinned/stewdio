//! Stewally: a package manager that reads `wally.toml` and uses the Wally registry. Packages are
//! converted into Stewdio instance files; Rojo packages and Stewdio projects are both understood.
use clap::{Args, Subcommand, ValueEnum};
use semver::{Version, VersionReq};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use crate::error::*;
use crate::fsproj::{self, WriteOptions};
use crate::hjson::{self, Value};
use crate::model::*;
use crate::project::Project;
use crate::{api, http, publish, rojo, ui, util};

const MANIFEST: &str = "wally.toml";
const LOCK: &str = "wally.lock";
pub const DEFAULT_REGISTRY: &str = "https://github.com/UpliftGames/wally-index";
/// The registry rejects clients that do not say which Wally protocol version they speak.
pub const WALLY_VERSION: &str = "0.3.2";
const MAX_UNPACKED: u64 = 256 * 1024 * 1024;

#[derive(Args)]
pub struct StewallyArgs {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create wally.toml in this project
    Init,
    /// Add a dependency (scope/name or scope/name@version) and install it
    Add {
        package: String,
        /// Name to require it by (default: PascalCase of the package name)
        #[arg(long = "as")]
        alias: Option<String>,
        #[arg(long, conflicts_with = "dev")]
        server: bool,
        #[arg(long)]
        dev: bool,
    },
    /// Remove a dependency by the name you require it by, and reinstall
    Remove { alias: String },
    /// Install the dependencies in wally.toml, keeping the versions in wally.lock
    Install {
        /// Fail instead of changing wally.lock (for CI)
        #[arg(long)]
        locked: bool,
    },
    /// Install the newest versions that wally.toml allows
    Update {
        /// Only these (dependency names or scope/name); everything if none are given
        packages: Vec<String>,
    },
    /// Zip the package as it would be published
    Package {
        /// Where to write the zip
        #[arg(long, default_value = "package.zip")]
        output: PathBuf,
        /// Only list the files
        #[arg(long)]
        list: bool,
        /// The ModuleScript to package, such as ReplicatedStorage/MyLib
        #[arg(long)]
        path: Option<String>,
    },
    /// Print wally.toml as JSON
    ManifestToJson,
    /// Show the installed packages
    List,
    /// Search the registry
    Search { query: String },
    /// Log in to the registry with GitHub (shares Wally's login)
    Login {
        /// Use this token instead of the GitHub code prompt
        #[arg(long)]
        token: Option<String>,
    },
    /// Forget the saved registry login
    Logout,
    /// Convert a package to Rojo and publish it to the registry
    Publish {
        /// The ModuleScript to publish, such as ReplicatedStorage/MyLib
        #[arg(long)]
        path: Option<String>,
        /// Show what would be uploaded, without logging in or uploading
        #[arg(long)]
        dry_run: bool,
        /// Do not ask for confirmation
        #[arg(long, short)]
        yes: bool,
        #[arg(long)]
        token: Option<String>,
    },
    /// Make `stewally` a shell shortcut for `stewdio stewally`
    Alias {
        /// Shell to set up (default: detected)
        #[arg(long)]
        shell: Option<Shell>,
        /// Only print the line, e.g. for `eval "$(stewdio stewally alias --print)"`
        #[arg(long)]
        print: bool,
    },
}

#[derive(Clone, Copy, ValueEnum, PartialEq, Debug)]
pub enum Shell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Realm {
    Shared,
    Server,
    Dev,
}

impl Realm {
    const ALL: [Realm; 3] = [Realm::Shared, Realm::Server, Realm::Dev];
    fn table(self) -> &'static str {
        match self {
            Realm::Shared => "dependencies",
            Realm::Server => "server-dependencies",
            Realm::Dev => "dev-dependencies",
        }
    }
    fn parse(s: &str) -> Realm {
        match s {
            "server" => Realm::Server,
            "dev" => Realm::Dev,
            _ => Realm::Shared,
        }
    }
}

fn fail(msg: impl Into<String>) -> CliError {
    CliError::new(GENERAL, msg.into())
}

// ----------------------------------------------------------------- manifest

#[derive(Clone, Debug)]
enum Spec {
    Registry { name: String, req: VersionReq },
    /// `{ path = "../lib" }`: a local folder (a Stewdio extension to the Wally format)
    Path(PathBuf),
}

#[derive(Clone, Debug)]
struct Dep {
    alias: String,
    realm: Realm,
    spec: Spec,
}

pub fn valid_name(s: &str) -> bool {
    let part = |p: &str| !p.is_empty() && p.len() <= 64 && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    matches!(s.split_once('/'), Some((a, b)) if part(a) && part(b))
}

/// Aliases become file names, so keep them to identifiers.
fn valid_alias(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s != "_Index" && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn parse_spec(text: &str) -> CliResult<Spec> {
    let (name, req) = text.split_once('@').ok_or_else(|| fail(format!("'{text}' should look like scope/name@version")))?;
    if !valid_name(name) {
        return Err(fail(format!("'{name}' is not a package name (scope/name, lowercase, digits and '-')")));
    }
    let req = VersionReq::parse(req).map_err(|e| fail(format!("'{text}': bad version requirement ({e})")))?;
    Ok(Spec::Registry { name: name.to_string(), req })
}

fn read_manifest(dir: &Path) -> CliResult<(toml::Table, Vec<Dep>)> {
    let text = fs::read_to_string(dir.join(MANIFEST))?;
    let table: toml::Table = toml::from_str(&text).map_err(|e| CliError::new(PARSE, format!("invalid {MANIFEST}: {e}")))?;
    let mut deps = Vec::new();
    for realm in Realm::ALL {
        for (alias, v) in table.get(realm.table()).and_then(|v| v.as_table()).into_iter().flatten() {
            if !valid_alias(alias) {
                return Err(fail(format!("{MANIFEST}: '{alias}' is not a usable dependency name")));
            }
            let spec = match v {
                toml::Value::String(s) => parse_spec(s)?,
                v => match v.get("path").and_then(|p| p.as_str()) {
                    Some(p) => Spec::Path(dir.join(p)),
                    None => return Err(fail(format!("{MANIFEST}: '{alias}' needs \"scope/name@version\" or {{ path = \"...\" }}"))),
                },
            };
            deps.push(Dep { alias: alias.clone(), realm, spec });
        }
    }
    Ok((table, deps))
}

// ----------------------------------------------------------------- registry

pub struct Registry {
    pub api: String,
}

impl Registry {
    pub fn new(index: &str) -> CliResult<Registry> {
        let index = index.trim_end_matches('/').trim_end_matches(".git");
        if index == DEFAULT_REGISTRY {
            return Ok(Registry { api: "https://api.wally.run".to_string() });
        }
        Ok(Self::with_config(index)?.0)
    }

    /// Read the index's config.json: where the API is, and the GitHub app used to log in.
    pub fn with_config(index: &str) -> CliResult<(Registry, Option<String>)> {
        let index = index.trim_end_matches('/').trim_end_matches(".git");
        let repo = index
            .strip_prefix("https://github.com/")
            .ok_or_else(|| fail(format!("unsupported registry '{index}' (GitHub index repositories only)")))?;
        let v = get_json(&format!("https://raw.githubusercontent.com/{repo}/HEAD/config.json"), "registry config")?;
        let api = v.get("api").and_then(|a| a.as_str()).filter(|a| a.starts_with("https://"));
        let api = api.ok_or_else(|| fail("the registry's config.json has no https \"api\""))?;
        let oauth = v.get("github_oauth_id").and_then(|a| a.as_str()).map(str::to_string);
        Ok((Registry { api: api.trim_end_matches('/').to_string() }, oauth))
    }

    pub fn has_version(&self, name: &str, version: &Version) -> CliResult<bool> {
        let r = self.get(&format!("/v1/package-metadata/{name}"))?;
        if r.status == 404 {
            return Ok(false);
        }
        let v = parse_response(r, &format!("package {name}"))?;
        let wanted = version.to_string();
        Ok(v.get("versions").and_then(|a| a.as_array()).into_iter().flatten().any(|m| {
            m.get("package").and_then(|p| p.get("version")).and_then(|x| x.as_str()) == Some(wanted.as_str())
        }))
    }

    fn get(&self, path: &str) -> CliResult<http::Resp> {
        let headers = [("Wally-Version", WALLY_VERSION.to_string())];
        http::request("GET", &format!("{}{path}", self.api), &headers, None, None).map_err(fail)
    }

    /// Every published version of `scope/name`, newest first.
    fn versions(&self, name: &str) -> CliResult<Vec<(Version, Value)>> {
        let r = self.get(&format!("/v1/package-metadata/{name}"))?;
        let v = parse_response(r, &format!("package {name}"))?;
        let mut out: Vec<(Version, Value)> = v
            .get("versions")
            .and_then(|a| a.as_array())
            .into_iter()
            .flatten()
            .filter_map(|m| {
                let ver = m.get("package")?.get("version")?.as_str()?;
                Some((Version::parse(ver).ok()?, m.clone()))
            })
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0));
        if out.is_empty() {
            return Err(fail(format!("package {name} has no versions")));
        }
        Ok(out)
    }

    fn contents(&self, name: &str, version: &Version) -> CliResult<Vec<u8>> {
        let r = self.get(&format!("/v1/package-contents/{name}/{version}"))?;
        if r.status != 200 {
            return Err(fail(format!("downloading {name}@{version} failed (HTTP {})", r.status)));
        }
        Ok(r.body)
    }
}

pub fn parse_response(r: http::Resp, what: &str) -> CliResult<Value> {
    match r.status {
        200 => hjson::parse(&String::from_utf8_lossy(&r.body)).map_err(|_| CliError::new(PARSE, format!("unexpected response for {what}"))),
        404 => Err(fail(format!("{what} was not found"))),
        s => Err(fail(format!("the registry returned HTTP {s} for {what}"))),
    }
}

fn get_json(url: &str, what: &str) -> CliResult<Value> {
    parse_response(http::request("GET", url, &[], None, None).map_err(fail)?, what)
}

// --------------------------------------------------------------- resolution

enum Source {
    Registry { name: String, version: Version },
    Path(PathBuf),
}

struct Package {
    /// Folder under `_Index`: `scope_name@1.0.0`
    folder: String,
    /// Instance name inside that folder, which is what link modules require
    short: String,
    source: Source,
    /// Where it gets installed (the most widely visible realm that needs it)
    origin: Realm,
    deps: Vec<(String, usize)>,
}

struct Graph {
    packages: Vec<Package>,
    /// The project's own dependencies: (alias, realm that asked, package)
    roots: Vec<(String, Realm, usize)>,
}

/// Semver-compatible versions share one copy.
fn compatible(a: &Version, b: &Version) -> bool {
    a == b || (a.major == b.major && (a.major != 0 || a.minor == b.minor))
}

fn wider(a: Realm, b: Realm) -> Realm {
    if a == Realm::Shared || b == Realm::Shared {
        Realm::Shared
    } else if a == Realm::Server || b == Realm::Server {
        Realm::Server
    } else {
        Realm::Dev
    }
}

/// Dependencies listed in a registry package's metadata. `path` entries are not accepted here.
fn metadata_deps(m: &Value) -> CliResult<Vec<Dep>> {
    let mut out = Vec::new();
    for realm in [Realm::Shared, Realm::Server] {
        let Some(Value::Object(o)) = m.get(realm.table()) else { continue };
        for (alias, v) in o {
            if !valid_alias(alias) {
                return Err(fail(format!("a package uses the unusable dependency name '{alias}'")));
            }
            let spec = parse_spec(v.as_str().unwrap_or(""))?;
            out.push(Dep { alias: alias.clone(), realm, spec });
        }
    }
    Ok(out)
}

fn resolve(root_deps: Vec<Dep>, registry: &Registry, locked: &BTreeSet<(String, Version)>) -> CliResult<Graph> {
    let mut g = Graph { packages: Vec::new(), roots: Vec::new() };
    let mut cache: BTreeMap<String, Vec<(Version, Value)>> = BTreeMap::new();
    // (who asked, the dependency, realm the whole chain started in)
    let mut queue: VecDeque<(Option<usize>, Dep, Realm)> = root_deps.into_iter().map(|d| (None, d.clone(), d.realm)).collect();
    while let Some((parent, dep, origin)) = queue.pop_front() {
        let mut new_deps = Vec::new();
        let index = match &dep.spec {
            Spec::Registry { name, req } => {
                let same = |p: &Package| match &p.source {
                    Source::Registry { name: n, version } if n == name => Some(version.clone()),
                    _ => None,
                };
                let reuse = (0..g.packages.len())
                    .filter(|i| same(&g.packages[*i]).is_some_and(|v| req.matches(&v)))
                    .max_by_key(|i| same(&g.packages[*i]));
                match reuse {
                    Some(i) => i,
                    None => {
                        if !cache.contains_key(name) {
                            cache.insert(name.clone(), registry.versions(name)?);
                        }
                        let mut candidates: Vec<&(Version, Value)> = cache[name].iter().filter(|(v, _)| req.matches(v)).collect();
                        // stable: locked versions first, otherwise newest first
                        candidates.sort_by_key(|(v, _)| !locked.contains(&(name.clone(), v.clone())));
                        let pick = candidates.into_iter().find(|(v, m)| {
                            let realm = m.get("package").and_then(|p| p.get("realm")).and_then(|r| r.as_str()).unwrap_or("shared");
                            let realm_ok = dep.realm != Realm::Shared || Realm::parse(realm) == Realm::Shared;
                            realm_ok && !g.packages.iter().filter_map(same).any(|a| compatible(v, &a))
                        });
                        let Some((version, meta)) = pick else {
                            return Err(fail(format!("no usable version of {name} matches {req} (check the realm, or a conflicting version)")));
                        };
                        new_deps = metadata_deps(meta)?;
                        let (scope, short) = name.split_once('/').unwrap_or(("", name));
                        g.packages.push(Package {
                            folder: format!("{scope}_{short}@{version}"),
                            short: short.to_string(),
                            source: Source::Registry { name: name.clone(), version: version.clone() },
                            origin,
                            deps: Vec::new(),
                        });
                        g.packages.len() - 1
                    }
                }
            }
            Spec::Path(path) => {
                let dir = path.canonicalize().map_err(|e| fail(format!("{}: {e}", path.display())))?;
                if !dir.is_dir() {
                    return Err(fail(format!("{} is not a folder", dir.display())));
                }
                let reuse = g.packages.iter().position(|p| matches!(&p.source, Source::Path(d) if d == &dir));
                match reuse {
                    Some(i) => i,
                    None => {
                        let mut short = dir.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        if dir.join(MANIFEST).is_file() {
                            let (table, deps) = read_manifest(&dir)?;
                            new_deps = deps.into_iter().filter(|d| d.realm != Realm::Dev).collect();
                            let name = table.get("package").and_then(|p| p.get("name")).and_then(|n| n.as_str());
                            if let Some((_, n)) = name.filter(|n| valid_name(n)).and_then(|n| n.split_once('/')) {
                                short = n.to_string();
                            }
                        }
                        let short = util::sanitize_name(&short);
                        let base = format!("path_{short}");
                        let mut folder = base.clone();
                        let mut n = 1;
                        while g.packages.iter().any(|p| p.folder == folder) {
                            n += 1;
                            folder = format!("{base}-{n}");
                        }
                        g.packages.push(Package { folder, short, source: Source::Path(dir), origin, deps: Vec::new() });
                        g.packages.len() - 1
                    }
                }
            }
        };
        g.packages[index].origin = wider(g.packages[index].origin, origin);
        match parent {
            Some(p) => g.packages[p].deps.push((dep.alias.clone(), index)),
            None => g.roots.push((dep.alias.clone(), dep.realm, index)),
        }
        queue.extend(new_deps.into_iter().map(|d| (Some(index), d, origin)));
    }
    Ok(g)
}

// --------------------------------------------------------------- conversion

fn unpack(zip_bytes: &[u8], to: &Path) -> CliResult<()> {
    let bad = |e: &dyn std::fmt::Display| fail(format!("bad package archive: {e}"));
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(zip_bytes)).map_err(|e| bad(&e))?;
    let mut budget = MAX_UNPACKED;
    for i in 0..zip.len() {
        let file = zip.by_index(i).map_err(|e| bad(&e))?;
        // `enclosed_name` rejects `..` and absolute paths; symlinks are written as plain files
        let rel = file.enclosed_name().ok_or_else(|| bad(&"unsafe file path"))?;
        let target = to.join(rel);
        if file.is_dir() {
            fs::create_dir_all(&target)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let copied = std::io::copy(&mut file.take(budget + 1), &mut fs::File::create(&target)?)?;
        budget = budget.checked_sub(copied).ok_or_else(|| bad(&"package is too large"))?;
    }
    Ok(())
}

/// Turn a package folder into one instance. Returns it with a label saying what it was.
pub fn convert(dir: &Path, name: &str, warnings: &mut Vec<String>) -> CliResult<(Instance, &'static str)> {
    let (mut roots, kind) = if dir.join("Project.toml").is_file() {
        let model = Project::load(dir)?.is_model();
        let l = fsproj::load(dir, model);
        if let Some(e) = l.diags.iter().find(|d| d.is_error) {
            return Err(fail(format!("{name}: {}", e.msg)));
        }
        (l.roots, "Stewdio project")
    } else {
        let rojo_project = dir.join("default.project.json").is_file();
        if !rojo_project {
            // a plain folder of scripts: treat it as `"$path": "."`
            fs::write(dir.join("default.project.json"), r#"{"name":"package","tree":{"$path":"."}}"#)?;
        }
        let loaded = rojo::load_confined(dir, Some(name.to_string()), Some(dir));
        if !rojo_project {
            let _ = fs::remove_file(dir.join("default.project.json"));
        }
        let t = loaded?;
        if t.broken {
            return Err(fail(format!("{name}: {}", t.warnings.join("; "))));
        }
        // type declarations and a missing API database are expected here, not worth a warning
        let noise = |w: &&String| w.contains("Roblox API data is not installed") || w.ends_with(".d.ts: unsupported file type was skipped");
        warnings.extend(t.warnings.iter().filter(|w| !noise(w)).map(|w| format!("{name}: {w}")));
        (t.roots, if rojo_project { "Rojo project, converted" } else { "plain Luau folder, converted" })
    };
    if roots.is_empty() {
        return Err(fail(format!("{name}: the package has nothing to install")));
    }
    let mut inst = if roots.len() == 1 {
        roots.remove(0)
    } else {
        let mut folder = Instance::new("", "Folder", name);
        folder.children = roots;
        folder
    };
    inst.name = name.to_string();
    Ok((inst, kind))
}

/// Copy a local package somewhere the converter may write to.
fn copy_dir(from: &Path, to: &Path, depth: usize) -> CliResult<()> {
    if depth > 32 {
        return Err(fail(format!("{} is nested too deeply", from.display())));
    }
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        let name = e.file_name();
        let text = name.to_string_lossy();
        if (text.starts_with('.') && text != ".stewdioignore") || ["build", "Packages", "ServerPackages", "DevPackages", "node_modules"].contains(&text.as_ref()) {
            continue;
        }
        if e.path().is_dir() {
            copy_dir(&e.path(), &to.join(&name), depth + 1)?;
        } else {
            fs::copy(e.path(), to.join(&name))?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ install

struct Target {
    realm: Realm,
    /// Path inside the project, e.g. ["ReplicatedStorage", "Packages"]
    parts: Vec<String>,
}

impl Target {
    fn require_path(&self) -> String {
        self.parts.iter().fold("game".to_string(), |acc, p| format!("{acc}[{}]", lua_str(p)))
    }
}

fn lua_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

const SERVICES: &[&str] = &["ReplicatedStorage", "ReplicatedFirst", "ServerScriptService", "ServerStorage", "StarterGui", "StarterPack", "StarterPlayer", "Workspace", "Lighting", "SoundService", "TestService"];

impl Realm {
    /// The folder at the project root that holds this realm's packages.
    fn disk_name(self) -> &'static str {
        match self {
            Realm::Shared => "Packages",
            Realm::Server => "ServerPackages",
            Realm::Dev => "DevPackages",
        }
    }
}

fn targets(project: &Project) -> CliResult<Vec<Target>> {
    let model = project.is_model();
    let s = &project.file.stewally;
    let mut out: Vec<Target> = Vec::new();
    for realm in Realm::ALL {
        let (set, place_default, model_default) = match realm {
            Realm::Shared => (&s.shared, "ReplicatedStorage/Packages", "Packages"),
            Realm::Server => (&s.server, "ServerScriptService/ServerPackages", "ServerPackages"),
            Realm::Dev => (&s.dev, "ReplicatedStorage/DevPackages", "DevPackages"),
        };
        let path = set.as_deref().unwrap_or(if model { model_default } else { place_default });
        let parts: Vec<String> = path.split('/').filter(|p| !p.is_empty()).map(str::to_string).collect();
        let safe = Path::new(path).components().all(|c| matches!(c, Component::Normal(_)))
            && parts.iter().all(|p| !p.starts_with('.') && util::sanitize_name(p) == *p);
        let service_ok = model || (parts.len() >= 2 && SERVICES.contains(&parts[0].as_str()));
        if !safe || !service_ok || parts.is_empty() {
            return Err(fail(format!("stewally folder '{path}' must be Service/Folder, such as ReplicatedStorage/Packages")));
        }
        if out.iter().any(|t| t.parts.starts_with(&parts) || parts.starts_with(&t.parts)) {
            return Err(fail("the stewally folders must not be the same as, or inside, one another"));
        }
        out.push(Target { realm, parts });
    }
    Ok(out)
}

/// Installing replaces the folder, so refuse to touch one that Stewally did not make.
fn check_replaceable(dir: &Path) -> CliResult<()> {
    let only_own = fs::read_dir(dir).map_or(true, |rd| {
        rd.flatten().all(|e| e.file_name() == "Instance.data.hjson")
    });
    if only_own || dir.join("_Index").is_dir() {
        Ok(())
    } else {
        Err(fail(format!(
            "{} already has files that Stewally did not install; move them somewhere else first",
            dir.display()
        )))
    }
}

fn link(alias: &str, expr: String) -> Instance {
    let mut i = Instance::new("", "ModuleScript", alias);
    i.source = Some(format!("return require({expr})\n"));
    i
}

/// How code in `from` realm requires `package`; `inside_index` is true for package-to-package links.
fn require_expr(g: &Graph, t: &[Target], from: Realm, package: usize, inside_index: bool) -> CliResult<String> {
    let p = &g.packages[package];
    let tail = format!("[{}][{}]", lua_str(&p.folder), lua_str(&p.short));
    if p.origin == from {
        let base = if inside_index { "script.Parent.Parent" } else { "script.Parent._Index" };
        return Ok(format!("{base}{tail}"));
    }
    if p.origin == Realm::Dev {
        return Err(fail("a dev dependency cannot be depended on from outside dev-dependencies"));
    }
    let target = t.iter().find(|x| x.realm == p.origin).ok_or_else(|| fail("missing realm"))?;
    Ok(format!("{}[\"_Index\"]{tail}", target.require_path()))
}

/// Give every instance a unique id that stays the same from one install to the next.
fn assign_ids(i: &mut Instance, path: &str) {
    i.id = util::hash16(path.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    for c in i.children.iter_mut() {
        let n = seen.entry(c.name.clone()).or_insert(0);
        *n += 1;
        let child = format!("{path}/{}#{n}", c.name);
        assign_ids(c, &child);
    }
}

/// Create the folders leading to a packages folder, as services or plain folders.
fn ensure_parents(root: &Path, parts: &[String], model: bool) -> CliResult<PathBuf> {
    let mut dir = root.to_path_buf();
    for (n, part) in parts[..parts.len() - 1].iter().enumerate() {
        dir.push(part);
        fs::create_dir_all(&dir)?;
        if !dir.join("Instance.data.hjson").exists() {
            let class = if n == 0 && !model { part.as_str() } else { "Folder" };
            let mut i = Instance::new("", class, part);
            assign_ids(&mut i, &format!("stewally-parent/{}", parts[..=n].join("/")));
            fsproj::write_meta(&dir, &i)?;
        }
    }
    Ok(dir.join(&parts[parts.len() - 1]))
}

/// `refresh`: `None` keeps wally.lock, an empty list updates everything, otherwise only those named.
fn install(project: &Project, refresh: Option<&[String]>, frozen: bool) -> CliResult<()> {
    let root = &project.root;
    let (manifest, deps) = read_manifest(root)?;
    let meta = |k: &str, d: &str| manifest.get("package").and_then(|p| p.get(k)).and_then(|v| v.as_str()).unwrap_or(d).to_string();
    let index_url = meta("registry", DEFAULT_REGISTRY);
    let targets = targets(project)?;
    let model = project.is_model();
    let inside = |t: &Target| t.parts.iter().fold(root.clone(), |d, p| d.join(p));
    let dirs: Vec<PathBuf> = targets.iter().map(|t| if model { inside(t) } else { root.join(t.realm.disk_name()) }).collect();
    for d in &dirs {
        check_replaceable(d)?;
    }

    let mut locked = BTreeSet::new();
    if refresh.map_or(true, |names| !names.is_empty()) {
        let lock: toml::Table = fs::read_to_string(root.join(LOCK)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        for p in lock.get("package").and_then(|p| p.as_array()).into_iter().flatten() {
            let get = |k: &str| p.get(k).and_then(|v| v.as_str());
            if let (Some(n), Some(Ok(v))) = (get("name"), get("version").map(Version::parse)) {
                locked.insert((n.to_string(), v));
            }
        }
    }
    for wanted in refresh.unwrap_or_default() {
        let name = deps
            .iter()
            .find_map(|d| match &d.spec {
                Spec::Registry { name, .. } if &d.alias == wanted => Some(name.clone()),
                _ => None,
            })
            .unwrap_or_else(|| wanted.clone());
        let before = locked.len();
        locked.retain(|(n, _)| n != &name);
        if before == locked.len() && !deps.iter().any(|d| &d.alias == wanted) {
            return Err(fail(format!("'{wanted}' is not an installed package")));
        }
    }
    let registry = Registry::new(&index_url)?;
    ui::step("Resolving dependencies...");
    let g = resolve(deps, &registry, &locked)?;
    if frozen {
        let resolved: BTreeSet<(String, Version)> = g
            .packages
            .iter()
            .filter_map(|p| match &p.source {
                Source::Registry { name, version } => Some((name.clone(), version.clone())),
                Source::Path(_) => None,
            })
            .collect();
        if resolved != locked {
            return Err(fail(format!("{LOCK} is out of date; run `stewdio stewally install` without --locked")));
        }
    }

    // Everything is downloaded and converted before the project is touched.
    let stage = util::temp_dir("stewally")?;
    let mut warnings = Vec::new();
    let result = (|| -> CliResult<()> {
        let mut converted = Vec::new();
        for (n, p) in g.packages.iter().enumerate() {
            let dir = stage.join(format!("src{n}"));
            fs::create_dir_all(&dir)?;
            match &p.source {
                Source::Registry { name, version } => {
                    ui::step(&format!("Downloading {name}@{version}..."));
                    unpack(&registry.contents(name, version)?, &dir)?;
                }
                Source::Path(from) => copy_dir(from, &dir, 0)?,
            }
            let (inst, kind) = convert(&dir, &p.short, &mut warnings)?;
            println!("  {} ({kind})", p.folder);
            converted.push(Some(inst));
        }
        let database = api::Api::load();
        let mut built = Vec::new();
        for t in &targets {
            let mut folder = Instance::new("", "Folder", t.parts.last().map(String::as_str).unwrap_or("Packages"));
            for (alias, _, i) in g.roots.iter().filter(|(_, r, _)| *r == t.realm) {
                folder.children.push(link(alias, require_expr(&g, &targets, t.realm, *i, false)?));
            }
            let mut index = Instance::new("", "Folder", "_Index");
            for (n, p) in g.packages.iter().enumerate().filter(|(_, p)| p.origin == t.realm) {
                let mut holder = Instance::new("", "Folder", &p.folder);
                for (alias, i) in &p.deps {
                    if alias == &p.short {
                        return Err(fail(format!("{}: dependency name '{alias}' clashes with the package name", p.folder)));
                    }
                    holder.children.push(link(alias, require_expr(&g, &targets, t.realm, *i, true)?));
                }
                holder.children.extend(converted[n].take());
                index.children.push(holder);
            }
            if folder.children.is_empty() && index.children.is_empty() {
                built.push(None);
                continue;
            }
            folder.children.push(index);
            let mut list = [folder];
            api::process(database.as_ref(), &mut list, api::Mode::Normalize);
            let [mut folder] = list;
            assign_ids(&mut folder, &format!("stewally/{}", t.parts.join("/")));
            let out = stage.join(format!("out{}", built.len()));
            fs::create_dir_all(&out)?;
            fsproj::write_meta(&out, &folder)?;
            fsproj::write_children(&out, &folder.children, &WriteOptions { write_scripts: true }, &mut warnings)?;
            built.push(Some(out));
        }
        for ((t, dest), out) in targets.iter().zip(&dirs).zip(built) {
            match out {
                Some(out) => {
                    ensure_parents(root, &t.parts, model)?;
                    if dest.exists() {
                        fs::remove_dir_all(dest)?;
                    }
                    // the temporary directory may be on another filesystem
                    copy_all(&out, dest)?;
                }
                None if dest.join("_Index").is_dir() => fs::remove_dir_all(dest)?,
                None => {}
            }
            // older versions installed inside the service folders
            let old = inside(t);
            if old != *dest && old.join("_Index").is_dir() {
                fs::remove_dir_all(&old)?;
                ui::step(&format!("Moved {} to {}", t.parts.join("/"), t.realm.disk_name()));
            }
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result?;
    // Remember where packages went, to point out copies left behind when the folders are changed.
    let record = root.join(".stewdio").join("stewally-folders");
    let previous = fs::read_to_string(&record).unwrap_or_default();
    let defaults = ["ReplicatedStorage/Packages", "ServerScriptService/ServerPackages", "ReplicatedStorage/DevPackages"];
    for old in previous.lines().chain(defaults).collect::<BTreeSet<_>>() {
        if !targets.iter().any(|t| t.parts.join("/") == old) && root.join(old).join("_Index").is_dir() {
            ui::warning(&format!("{old} still holds packages from before the folder setting changed; delete it if you no longer need it"));
        }
    }
    fs::create_dir_all(root.join(".stewdio"))?;
    fs::write(&record, targets.iter().map(|t| t.parts.join("/") + "\n").collect::<String>())?;
    write_lock(root, &index_url, &meta("name", "stewdio/project"), &meta("version", "0.1.0"), &g)?;
    for w in warnings.iter().take(10) {
        ui::warning(w);
    }
    ui::success(&format!("Installed {} package(s)", g.packages.len()));
    for (t, dest) in targets.iter().zip(&dirs) {
        let count = g.packages.iter().filter(|p| p.origin == t.realm).count();
        if count > 0 {
            let dir = dest.strip_prefix(root).unwrap_or(dest).display();
            println!("  {dir}/  {count} package(s), in game at {}", t.parts.join("/"));
        }
    }
    Ok(())
}

fn copy_all(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for e in fs::read_dir(from)? {
        let e = e?;
        if e.path().is_dir() {
            copy_all(&e.path(), &to.join(e.file_name()))?;
        } else {
            fs::copy(e.path(), to.join(e.file_name()))?;
        }
    }
    Ok(())
}

fn write_lock(root: &Path, registry: &str, name: &str, version: &str, g: &Graph) -> CliResult<()> {
    let id = |p: &Package| match &p.source {
        Source::Registry { name, version } => Some((name.clone(), version.to_string())),
        Source::Path(_) => None, // local folders are not locked
    };
    let q = |s: &str| format!("\"{}\"", util::toml_escape(s));
    let mut out = format!("# This file is automatically @generated by Stewally.\n# It is not intended for manual editing.\nregistry = {}\n\n", q(registry));
    let mut entries: Vec<(String, String, Vec<(String, usize)>)> =
        vec![(name.to_string(), version.to_string(), g.roots.iter().map(|(a, _, i)| (a.clone(), *i)).collect())];
    entries.extend(g.packages.iter().filter_map(|p| id(p).map(|(n, v)| (n, v, p.deps.clone()))));
    entries[1..].sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    for (name, version, mut deps) in entries {
        deps.sort();
        let lines: String = deps
            .iter()
            .filter_map(|(alias, i)| id(&g.packages[*i]).map(|(n, v)| format!("\t[{}, {}],\n", q(alias), q(&format!("{n}@{v}")))))
            .collect();
        let deps = if lines.is_empty() { "[]".to_string() } else { format!("[\n{lines}]") };
        out.push_str(&format!("[[package]]\nname = {}\nversion = {}\ndependencies = {deps}\n\n", q(&name), q(&version)));
    }
    fs::write(root.join(LOCK), out)?;
    Ok(())
}

// ----------------------------------------------------------------- commands

fn pascal(name: &str) -> String {
    name.split(['-', '_'])
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_ascii_uppercase().to_string() + c.as_str()).unwrap_or_default()
        })
        .collect()
}

fn init(project: &Project) -> CliResult<()> {
    let path = project.root.join(MANIFEST);
    if path.exists() {
        return Ok(());
    }
    let slug = |s: &str| -> String {
        let t: String = s.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
        let t = t.trim_matches('-').to_string();
        if t.is_empty() { "project".to_string() } else { t.chars().take(64).collect() }
    };
    fs::write(
        &path,
        format!(
            "[package]\nname = \"stewdio/{}\"\nversion = \"0.1.0\"\nregistry = \"{DEFAULT_REGISTRY}\"\nrealm = \"shared\"\n\n[dependencies]\n\n[server-dependencies]\n\n[dev-dependencies]\n",
            slug(&project.file.project.name)
        ),
    )?;
    println!("Created {MANIFEST}");
    Ok(())
}

/// Edit wally.toml, install, and put the old manifest back if that fails.
fn change_manifest(project: &Project, edit: impl FnOnce(&mut toml_edit::DocumentMut) -> CliResult<()>) -> CliResult<()> {
    let path = project.root.join(MANIFEST);
    let old = fs::read_to_string(&path)?;
    let mut doc: toml_edit::DocumentMut = old.parse().map_err(|e| CliError::new(PARSE, format!("invalid {MANIFEST}: {e}")))?;
    edit(&mut doc)?;
    fs::write(&path, doc.to_string())?;
    install(project, None, false).inspect_err(|_| {
        let _ = fs::write(&path, &old);
    })
}

fn add(project: &Project, package: &str, alias: Option<String>, realm: Realm) -> CliResult<()> {
    init(project)?;
    let (manifest, deps) = read_manifest(&project.root)?;
    let spec = if package.contains('@') {
        parse_spec(package)?;
        package.to_string()
    } else {
        if !valid_name(package) {
            return Err(fail(format!("'{package}' is not a package name (scope/name)")));
        }
        let url = manifest.get("package").and_then(|p| p.get("registry")).and_then(|v| v.as_str()).unwrap_or(DEFAULT_REGISTRY);
        let versions = Registry::new(url)?.versions(package)?;
        let latest = versions.iter().find(|(v, _)| v.pre.is_empty()).unwrap_or(&versions[0]);
        format!("{package}@{}", latest.0)
    };
    let short = spec.split('@').next().unwrap_or("").rsplit('/').next().unwrap_or("").to_string();
    let alias = alias.unwrap_or_else(|| pascal(&short));
    if !valid_alias(&alias) {
        return Err(fail(format!("'{alias}' is not a usable name")));
    }
    if deps.iter().any(|d| d.alias == alias) {
        return Err(fail(format!("'{alias}' is already a dependency (use --as to pick another name)")));
    }
    change_manifest(project, |doc| {
        let table = doc.entry(realm.table()).or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
        let table = table.as_table_like_mut().ok_or_else(|| fail(format!("{MANIFEST}: [{}] is not a table", realm.table())))?;
        table.insert(&alias, toml_edit::value(spec.clone()));
        Ok(())
    })?;
    let t = targets(project)?;
    let dir = t.iter().find(|x| x.realm == realm).map(|x| x.parts.clone()).unwrap_or_default();
    println!("Added {spec} as {alias}. Use it with: require(game.{}.{alias})", dir.join("."));
    Ok(())
}

fn shell_line(shell: Shell) -> &'static str {
    match shell {
        Shell::Bash | Shell::Zsh => "alias stewally='stewdio stewally'",
        Shell::Fish => "alias stewally 'stewdio stewally'",
        Shell::Powershell => "function stewally { stewdio stewally @args }",
    }
}

fn detect_shell() -> Option<Shell> {
    let shell = std::env::var("SHELL").unwrap_or_default();
    match Path::new(&shell).file_stem().and_then(|s| s.to_str()) {
        Some("bash") => Some(Shell::Bash),
        Some("zsh") => Some(Shell::Zsh),
        Some("fish") => Some(Shell::Fish),
        Some("pwsh") => Some(Shell::Powershell),
        _ if cfg!(windows) && shell.is_empty() => Some(Shell::Powershell),
        _ => None,
    }
}

/// The startup file the shell reads.
fn rc_file(shell: Shell) -> CliResult<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if shell == Shell::Powershell {
        // PowerShell knows where its profile is, which varies between versions and OneDrive setups
        for exe in ["pwsh", "powershell"] {
            if let Ok(o) = std::process::Command::new(exe).args(["-NoProfile", "-Command", "$PROFILE"]).output() {
                let p = String::from_utf8_lossy(&o.stdout).trim().to_string();
                if o.status.success() && !p.is_empty() {
                    return Ok(PathBuf::from(p));
                }
            }
        }
        return Err(fail("could not ask PowerShell for $PROFILE; use --print and add the line yourself"));
    }
    let home = var("HOME").ok_or_else(|| fail("HOME is not set"))?;
    Ok(match shell {
        Shell::Zsh => var("ZDOTDIR").unwrap_or(home).join(".zshrc"),
        Shell::Fish => var("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config")).join("fish/config.fish"),
        _ if cfg!(target_os = "macos") => home.join(".bash_profile"),
        _ => home.join(".bashrc"),
    })
}

fn alias(shell: Option<Shell>, print: bool) -> CliResult<()> {
    let shell = shell
        .or_else(detect_shell)
        .ok_or_else(|| fail("could not tell which shell you use; pass --shell bash|zsh|fish|powershell"))?;
    let line = shell_line(shell);
    if print {
        println!("{line}");
        return Ok(());
    }
    let rc = rc_file(shell)?;
    let old = fs::read_to_string(&rc).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(String::new()) } else { Err(e) })?;
    if old.lines().any(|l| l.trim() == line) {
        println!("The alias is already in {}", rc.display());
    } else {
        if let Some(p) = rc.parent() {
            fs::create_dir_all(p)?;
        }
        let gap = if old.is_empty() || old.ends_with('\n') { "" } else { "\n" };
        let mut f = fs::OpenOptions::new().create(true).append(true).open(&rc)?;
        std::io::Write::write_all(&mut f, format!("{gap}\n# added by stewdio\n{line}\n").as_bytes())?;
        println!("Added the alias to {}", rc.display());
    }
    let reload = if shell == Shell::Powershell { ". $PROFILE".to_string() } else { format!("source '{}'", rc.display()) };
    println!("To use it in this terminal, run:  {reload}");
    Ok(())
}

fn need_manifest(project: &Project) -> CliResult<()> {
    if project.root.join(MANIFEST).is_file() {
        return Ok(());
    }
    Err(fail(format!("no {MANIFEST} here; run `stewdio stewally init` or `stewdio stewally add <scope/name>`")))
}

fn json_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn to_json(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => json_string(s),
        toml::Value::Array(a) => format!("[{}]", a.iter().map(to_json).collect::<Vec<_>>().join(",")),
        toml::Value::Table(t) => {
            let fields: Vec<String> = t.iter().map(|(k, v)| format!("{}:{}", json_string(k), to_json(v))).collect();
            format!("{{{}}}", fields.join(","))
        }
        toml::Value::Datetime(d) => json_string(&d.to_string()),
        other => other.to_string(),
    }
}

pub fn run(a: StewallyArgs) -> CliResult<()> {
    match a.cmd {
        Cmd::Alias { shell, print } => alias(shell, print),
        Cmd::Login { token } => publish::login(token),
        Cmd::Logout => publish::logout(),
        Cmd::Publish { path, dry_run, yes, token } => publish::publish(path, dry_run, yes, token),
        Cmd::Package { output, list, path } => publish::package(path, output, list),
        Cmd::Search { query } => {
            let registry = match Project::current().ok().and_then(|p| read_manifest(&p.root).ok()) {
                Some((m, _)) => Registry::new(m.get("package").and_then(|p| p.get("registry")).and_then(|v| v.as_str()).unwrap_or(DEFAULT_REGISTRY))?,
                None => Registry::new(DEFAULT_REGISTRY)?,
            };
            let q: String = query.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
            let v = parse_response(registry.get(&format!("/v1/package-search?query={q}"))?, "search")?;
            let results = v.as_array().map(|a| a.to_vec()).unwrap_or_default();
            if results.is_empty() {
                println!("No packages found");
            }
            for r in results.iter().take(20) {
                let get = |k: &str| r.get(k).and_then(|x| x.as_str()).unwrap_or("");
                let latest = r.get("versions").and_then(|x| x.as_array()).and_then(|x| x.first()).and_then(|x| x.as_str()).unwrap_or("");
                println!("{}/{}@{latest}  {}", get("scope"), get("name"), get("description"));
            }
            Ok(())
        }
        cmd => {
            let project = Project::current()?;
            match cmd {
                Cmd::Init => init(&project),
                Cmd::Add { package, alias, server, dev } => {
                    let realm = if server { Realm::Server } else if dev { Realm::Dev } else { Realm::Shared };
                    add(&project, &package, alias, realm)
                }
                Cmd::Remove { alias } => {
                    let (_, deps) = read_manifest(&project.root)?;
                    let realm = deps.iter().find(|d| d.alias == alias).map(|d| d.realm);
                    let realm = realm.ok_or_else(|| fail(format!("'{alias}' is not a dependency")))?;
                    change_manifest(&project, |doc| {
                        if let Some(t) = doc.get_mut(realm.table()).and_then(|i| i.as_table_like_mut()) {
                            t.remove(&alias);
                        }
                        Ok(())
                    })
                }
                Cmd::Install { locked } => {
                    need_manifest(&project)?;
                    install(&project, None, locked)
                }
                Cmd::Update { packages } => {
                    need_manifest(&project)?;
                    install(&project, Some(&packages), false)
                }
                Cmd::ManifestToJson => {
                    need_manifest(&project)?;
                    let (table, _) = read_manifest(&project.root)?;
                    println!("{}", to_json(&toml::Value::Table(table)));
                    Ok(())
                }
                Cmd::List => {
                    let (_, deps) = read_manifest(&project.root)?;
                    for d in &deps {
                        let what = match &d.spec {
                            Spec::Registry { name, req } => format!("{name} ({req})"),
                            Spec::Path(p) => format!("path {}", p.display()),
                        };
                        println!("{:<20} {what}  [{}]", d.alias, d.realm.table());
                    }
                    let lock: toml::Table = fs::read_to_string(project.root.join(LOCK)).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
                    let locked = lock.get("package").and_then(|p| p.as_array()).map(|a| a.iter().skip(1).collect::<Vec<_>>()).unwrap_or_default();
                    if !locked.is_empty() {
                        println!("\nLocked versions:");
                        for p in locked {
                            let get = |k: &str| p.get(k).and_then(|v| v.as_str()).unwrap_or("?");
                            println!("  {}@{}", get("name"), get("version"));
                        }
                    }
                    Ok(())
                }
                _ => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_names_and_aliases() {
        let v = |s: &str| Version::parse(s).unwrap();
        assert!(compatible(&v("1.2.0"), &v("1.9.1")));
        assert!(!compatible(&v("0.2.0"), &v("0.3.0")));
        assert!(valid_name("evaera/promise"));
        assert!(!valid_name("../evil"));
        assert!(!valid_alias("../x"));
        assert!(!valid_alias("_Index"));
        assert_eq!(pascal("table-util"), "TableUtil");
    }

    #[test]
    fn packages_cannot_read_outside_themselves() {
        let dir = util::temp_dir("stewally-test").unwrap();
        fs::write(dir.join("secret.lua"), "return 'secret'").unwrap();
        fs::create_dir_all(dir.join("pkg")).unwrap();
        fs::write(dir.join("pkg/default.project.json"), r#"{"name":"p","tree":{"$path":"../secret.lua"}}"#).unwrap();
        assert!(convert(&dir.join("pkg"), "p", &mut Vec::new()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
