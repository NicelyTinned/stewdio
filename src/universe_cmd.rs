//! `stewdio universe ...` and `stewdio migrate`.
use clap::{Args, Subcommand};
use std::fs;
use std::path::{Path, PathBuf};
use toml_edit::{value, DocumentMut, Item, Table};

use crate::commands::{self, CompileArgs};
use crate::error::*;
use crate::model::Instance;
use crate::project::{self, Project};
use crate::universe::{self, UniverseFile, PACKAGES, REALMS};
use crate::fsproj::WriteOptions;
use crate::{api, auth, fsproj, history, http, ingredients, rbxl, rbxlx, remote, ui, upload, util};

#[derive(Args)]
pub struct UniverseArgs {
    #[command(subcommand)]
    command: UniverseCmd,
}

#[derive(Subcommand)]
enum UniverseCmd {
    /// Create a new universe folder with its places and StewdioPackages/
    New {
        name: String,
        /// Extra places besides the start place (repeatable)
        #[arg(long = "place")]
        places: Vec<String>,
        #[arg(long)]
        universe_id: Option<u64>,
        /// Directory to create the universe in
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Add a place folder to this universe
    AddPlace {
        name: String,
        /// Roblox place ID (then run `stewdio --in <name> pull` to download it)
        #[arg(long)]
        id: Option<u64>,
    },
    /// Show places, IDs and whether their packages are up to date
    List,
    /// Add a ModuleScript to StewdioPackages
    Package {
        name: String,
        /// Server-only (ServerScriptService) instead of shared
        #[arg(long)]
        server: bool,
    },
    /// Compile every place from its local folder and upload it
    Push {
        #[arg(long)]
        publish: bool,
        /// Only these places (repeatable)
        #[arg(long)]
        only: Vec<String>,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Replace only StewdioPackages in the places on Roblox, keeping everything else there
    Sync {
        #[arg(long)]
        publish: bool,
        #[arg(long)]
        only: Vec<String>,
        /// Also re-upload places that already have the current packages
        #[arg(long)]
        all: bool,
        /// Rewrite a place even if some of its values cannot be preserved
        #[arg(long)]
        allow_lossy: bool,
        #[arg(long)]
        yes: bool,
        #[arg(long)]
        profile: Option<String>,
    },
    /// Universe avatar settings ([avatar] in Project.toml)
    Avatar {
        #[command(subcommand)]
        command: AvatarCmd,
    },
}

#[derive(Subcommand)]
enum AvatarCmd {
    /// Show the [avatar] settings (--remote: what Roblox has)
    Show {
        #[arg(long)]
        remote: bool,
    },
    /// Keys: type, animation, collision, joints, min.<scale>, max.<scale>
    Set { key: String, value: String },
    Unset { key: String },
    /// Send [avatar] to Roblox (needs STEWDIO_ROBLOSECURITY)
    Apply {
        #[arg(long)]
        yes: bool,
    },
}

/// The universe around the current directory.
fn current() -> CliResult<(PathBuf, UniverseFile)> {
    let cwd = std::env::current_dir()?;
    let mut dir = Project::find_root(&cwd);
    while let Some(d) = dir {
        if let Some(u) = universe::read(&d)? {
            return Ok((d, u));
        }
        dir = d.parent().and_then(Project::find_root);
    }
    Err(CliError::new(PROJECT, "Not inside a universe (create one with `stewdio universe new`, or run `stewdio migrate`)"))
}

fn read_doc(root: &Path) -> CliResult<(String, DocumentMut)> {
    let text = fs::read_to_string(root.join("Project.toml"))?;
    let doc = text.parse().map_err(|e| CliError::new(PROJECT, format!("Invalid Project.toml: {e}")))?;
    Ok((text, doc))
}

/// Save, and roll back if the universe no longer loads.
fn commit(root: &Path, old: &str, doc: &DocumentMut) -> CliResult<()> {
    let path = root.join("Project.toml");
    fs::write(&path, doc.to_string())?;
    if let Err(e) = universe::read(root) {
        fs::write(&path, old)?;
        return Err(e);
    }
    Ok(())
}

fn table<'a>(parent: &'a mut Table, name: &str) -> CliResult<&'a mut Table> {
    parent
        .entry(name)
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| CliError::new(PROJECT, format!("[{name}] in Project.toml is not a table")))
}

fn write_place(dir: &Path) -> CliResult<()> {
    fs::create_dir_all(dir)?;
    let mut warnings = Vec::new();
    fsproj::write_children(dir, &commands::default_tree(true), &WriteOptions { write_scripts: true }, &mut warnings)?;
    fs::write(dir.join(".stewdioignore"), project::DEFAULT_IGNORE)?;
    Ok(())
}

fn place_table(id: Option<u64>) -> Item {
    let mut t = Table::new();
    if let Some(id) = id {
        t.insert("place_id", value(id as i64));
    }
    Item::Table(t)
}

fn write_package_dirs(root: &Path) -> CliResult<()> {
    for (disk, _) in REALMS {
        let dir = root.join(PACKAGES).join(disk);
        fs::create_dir_all(&dir)?;
        if !dir.join("Instance.data.hjson").is_file() {
            fsproj::write_meta(&dir, &Instance::new(&format!("packages-{disk}"), "Folder", disk))?;
        }
    }
    Ok(())
}

fn new_universe(name: &str, extra: &[String], universe_id: Option<u64>, path: Option<PathBuf>) -> CliResult<()> {
    universe::check_name(name)?;
    let mut places = vec![name.to_string()];
    for p in extra {
        universe::check_name(p)?;
        if places.iter().any(|x| x.eq_ignore_ascii_case(p)) {
            return Err(CliError::new(ARGS, format!("Place '{p}' is listed twice")));
        }
        places.push(p.clone());
    }
    let root = path.unwrap_or_else(|| PathBuf::from(".")).join(name);
    if root.exists() && fs::read_dir(&root)?.next().is_some() {
        return Err(CliError::new(GENERAL, format!("Directory '{}' already exists and is not empty", root.display())));
    }
    let mut doc = DocumentMut::new();
    let u = table(doc.as_table_mut(), "universe")?;
    u.insert("name", value(name));
    u.insert("start", value(name));
    if let Some(id) = universe_id {
        u.insert("universe_id", value(id as i64));
    }
    let t = table(doc.as_table_mut(), "places")?;
    t.set_implicit(true);
    for p in &places {
        t.insert(p, place_table(None));
        write_place(&root.join(p))?;
    }
    write_package_dirs(&root)?;
    fs::create_dir_all(root.join(ingredients::DIR))?;
    fs::write(root.join(ingredients::DIR).join(".gitkeep"), "")?;
    fs::write(root.join(".gitignore"), "build/\n.stewdio/\n")?;
    fs::write(root.join("Project.toml"), doc.to_string())?;
    println!("Created universe '{name}' with {} place(s) at {}", places.len(), root.display());
    println!("\nNext steps:\n  cd \"{}\"\n  stewdio compile", root.display());
    Ok(())
}

// ------------------------------------------------------------- package sync

/// Hash of the packages' content, including the files behind their file:// references.
fn packages_hash(uroot: &Path) -> CliResult<(String, usize)> {
    let mut diags = Vec::new();
    let packages = universe::load_packages(uroot, &mut diags);
    if let Some(d) = diags.iter().find(|d| d.is_error) {
        return Err(CliError::new(PROJECT, d.msg.clone()));
    }
    let mut text = String::new();
    let mut count = 0;
    let insts: Vec<Instance> = packages.into_iter().map(|p| p.1).collect();
    for i in &insts {
        universe::describe(i, &mut text);
        count += i.count() - 1;
    }
    let mut bytes = text.into_bytes();
    let known = ingredients::known_files(uroot);
    let mut refs: Vec<String> = ingredients::collect(&insts, &known).refs.into_iter().collect();
    refs.sort();
    for r in refs {
        bytes.extend(fs::read(ingredients::dir(uroot).join(&r)).unwrap_or_default());
    }
    Ok((util::hash16(&bytes).iter().map(|b| format!("{b:02x}")).collect(), count))
}

fn state_path(uroot: &Path) -> PathBuf {
    uroot.join(".stewdio").join("packages.tsv")
}

/// Does `place` already have these packages (published, if `publish`)?
fn is_synced(uroot: &Path, place: u64, hash: &str, publish: bool) -> bool {
    let text = fs::read_to_string(state_path(uroot)).unwrap_or_default();
    let key = format!("{place}\t{}\t", if publish { "published" } else { "saved" });
    text.lines().any(|l| l.strip_prefix(&key) == Some(hash))
}

fn mark_synced(uroot: &Path, place: u64, hash: &str, publish: bool) -> CliResult<()> {
    let kinds: &[&str] = if publish { &["saved", "published"] } else { &["saved"] };
    let text = fs::read_to_string(state_path(uroot)).unwrap_or_default();
    let mut lines: Vec<String> = text
        .lines()
        .filter(|l| !kinds.iter().any(|k| l.starts_with(&format!("{place}\t{k}\t"))))
        .map(str::to_string)
        .collect();
    lines.extend(kinds.iter().map(|k| format!("{place}\t{k}\t{hash}")));
    fs::create_dir_all(uroot.join(".stewdio"))?;
    fs::write(state_path(uroot), lines.join("\n") + "\n")?;
    Ok(())
}

/// The packages ready to be written into a live place: normalized, with assets uploaded.
fn prepare_packages(project: &Project, uroot: &Path, profile: Option<&str>) -> CliResult<Vec<(&'static str, Instance)>> {
    let mut diags = Vec::new();
    let packages = universe::load_packages(uroot, &mut diags);
    if let Some(d) = diags.iter().find(|d| d.is_error) {
        return Err(CliError::new(PROJECT, d.msg.clone()));
    }
    let services: Vec<&'static str> = packages.iter().map(|p| p.0).collect();
    let mut roots: Vec<Instance> = packages.into_iter().map(|p| p.1).collect();
    let mode = project.settings().autofill;
    let database = if mode == api::Mode::Off { None } else { api::Api::load() };
    let fill = api::process(database.as_ref(), &mut roots, mode);
    let known = ingredients::known_files(uroot);
    let col = ingredients::collect(&roots, &known);
    if let Some(e) = fill.errors.iter().chain(&col.missing).next() {
        return Err(CliError::new(PROJECT, e.clone()));
    }
    if !col.refs.is_empty() {
        let opts = ingredients::SyncOpts { allow_upload: true, force: false, quiet: false, profile: profile.map(str::to_string) };
        let res = ingredients::ensure_uploaded(project, &col.refs, &opts)?;
        ingredients::rewrite(&mut roots, &known, &res.ids);
    }
    Ok(services.into_iter().zip(roots).collect())
}

/// Swap the packages inside a downloaded place file. Returns (bytes, is_binary).
fn patch(
    data: &[u8],
    packages: &[(&'static str, Instance)],
    compression: rbxl::Compression,
    allow_lossy: bool,
) -> Result<(Vec<u8>, bool), String> {
    let binary = data.starts_with(b"<roblox!");
    let decoded = if binary {
        rbxl::decode_preserving(data)?
    } else {
        rbxlx::decode(std::str::from_utf8(data).map_err(|_| "place is not valid UTF-8".to_string())?)?
    };
    // a file signature is invalid after any edit, so dropping it loses nothing
    let mut lost: Vec<String> = decoded.warnings.into_iter().filter(|w| !w.starts_with("unknown chunk 'SIGN'")).collect();
    let mut roots = decoded.roots;
    universe::replace_packages(&mut roots, packages);
    let bytes = if binary {
        let enc = rbxl::encode(&roots, true, compression)?;
        lost.extend(enc.warnings);
        enc.bytes
    } else {
        rbxlx::encode(&roots)?.into_bytes()
    };
    if let (false, Some(first)) = (allow_lossy, lost.first()) {
        return Err(format!(
            "rewriting it would lose data ({} problem(s), first: {first}). Push this place from its folder, or use --allow-lossy",
            lost.len()
        ));
    }
    let check = if binary {
        rbxl::decode_preserving(&bytes)?
    } else {
        rbxlx::decode(&String::from_utf8_lossy(&bytes))?
    };
    let count = |r: &[Instance]| r.iter().map(Instance::count).sum::<usize>();
    if count(&check.roots) != count(&roots) {
        return Err("the rewritten place failed verification".to_string());
    }
    Ok((bytes, binary))
}

struct Sync<'a> {
    uroot: &'a Path,
    publish: bool,
    allow_lossy: bool,
    profile: Option<&'a str>,
}

/// Download each place, replace its packages and upload it again. Carries on past failures.
fn sync_places(s: &Sync, universe_id: u64, places: &[(String, u64)]) -> CliResult<()> {
    let key = auth::current_key(s.profile)
        .ok_or_else(|| CliError::new(AUTH, "Roblox authentication failed: no API key configured (run `stewdio auth login`)"))?;
    let (hash, _) = packages_hash(s.uroot)?;
    let project = Project::load(&s.uroot.join(&places[0].0))?;
    let packages = prepare_packages(&project, s.uroot, s.profile)?;
    let mut failed = Vec::new();
    for (name, id) in places {
        ui::step(&format!("Syncing packages into '{name}' ({id})..."));
        let one = || -> CliResult<String> {
            let place_dir = s.uroot.join(name);
            let data = remote::download_place(*id, None, &key)?;
            let (bytes, binary) = patch(&data, &packages, project.settings().compression, s.allow_lossy)
                .map_err(|e| CliError::new(COMPILE, e))?;
            let work = place_dir.join(".stewdio");
            fs::create_dir_all(&work)?;
            // keep what was there so `stewdio revert` can restore it; refuse to upload without it
            let original = work.join(if data.starts_with(b"<roblox!") { "presync.rbxl" } else { "presync.rbxlx" });
            fs::write(&original, &data)?;
            history::record(&place_dir, &original, universe_id, *id, "base", "PreSync")?;
            let file = work.join(if binary { "sync.rbxl" } else { "sync.rbxlx" });
            fs::write(&file, &bytes)?;
            let version = upload::send(&file, binary, universe_id, *id, s.publish, key.clone())?;
            if let Err(e) = history::record(&place_dir, &file, universe_id, *id, &version, if s.publish { "Published" } else { "Saved" }) {
                ui::warning(&format!("could not keep a local snapshot: {e}"));
            }
            let _ = fs::remove_file(original);
            let _ = fs::remove_file(file);
            Ok(version)
        };
        match one() {
            Ok(v) => {
                mark_synced(s.uroot, *id, &hash, s.publish)?;
                ui::success(&format!("  {name}: version {v}"));
            }
            Err(e) => {
                ui::error(&format!("{name}: {}", e.message));
                failed.push(name.clone());
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(CliError::new(UPLOAD, format!("Packages were not synced to: {}", failed.join(", "))))
    }
}

fn sync_warning(publish: bool) {
    println!("Each place is downloaded, only its StewdioPackages folders are replaced, and it is uploaded again.");
    println!("Close (or reload) those places in Studio first: an open session can overwrite the sync.");
    if publish {
        ui::warning("publishing makes each place's LATEST SAVED version live, including unpublished Studio work");
    }
}

/// Called after `stewdio push` of one universe place.
pub fn after_push(p: &Project, place: u64, publish: bool, sync: bool, no_sync: bool, force: bool, profile: Option<&str>) -> CliResult<()> {
    let Some(uroot) = &p.universe else { return Ok(()) };
    let Some(u) = universe::read(uroot)? else { return Ok(()) };
    let Some(universe_id) = u.universe.universe_id else { return Ok(()) };
    let (hash, count) = packages_hash(uroot)?;
    let ever = state_path(uroot).is_file();
    if count == 0 && !ever {
        return Ok(()); // this universe has never had packages
    }
    mark_synced(uroot, place, &hash, publish)?;
    if no_sync {
        return Ok(());
    }
    let others: Vec<(String, u64)> = u
        .places
        .iter()
        .filter_map(|(n, e)| Some((n.clone(), e.place_id?)))
        .filter(|(_, id)| *id != place && !is_synced(uroot, *id, &hash, publish))
        .collect();
    if others.is_empty() {
        return Ok(());
    }
    println!("\nStewdioPackages changed for {} other place(s): {}", others.len(), others.iter().map(|o| o.0.as_str()).collect::<Vec<_>>().join(", "));
    if !sync {
        sync_warning(publish);
        if force || !util::confirm("Sync the packages to them now?") {
            ui::hint("run `stewdio universe sync` (or push with --sync) to update them later");
            return Ok(());
        }
    }
    sync_places(&Sync { uroot, publish, allow_lossy: false, profile }, universe_id, &others)
}

/// Places with IDs, limited to `only` (every name in `only` must exist and have an ID).
fn selected(u: &UniverseFile, only: &[String]) -> CliResult<Vec<(String, u64)>> {
    for name in only {
        if u.places.get(name).and_then(|e| e.place_id).is_none() {
            return Err(CliError::new(ARGS, format!("'{name}' is not a place with a place_id in Project.toml")));
        }
    }
    let list: Vec<(String, u64)> = u
        .places
        .iter()
        .filter(|(n, _)| only.is_empty() || only.contains(n))
        .filter_map(|(n, e)| match e.place_id {
            Some(id) => Some((n.clone(), id)),
            None => {
                ui::warning(&format!("skipping '{n}': no place_id"));
                None
            }
        })
        .collect();
    if list.is_empty() {
        return Err(CliError::new(PROJECT, "No places with a place_id (use `stewdio --in <place> settings set roblox.place_id <id>`)"));
    }
    Ok(list)
}

fn universe_id(u: &UniverseFile) -> CliResult<u64> {
    u.universe.universe_id.ok_or_else(|| CliError::new(PROJECT, "Set universe.universe_id in Project.toml first"))
}

fn push(publish: bool, only: &[String], yes: bool, profile: Option<&str>) -> CliResult<()> {
    let (uroot, u) = current()?;
    let uid = universe_id(&u)?;
    let places = selected(&u, only)?;
    let key = auth::current_key(profile)
        .ok_or_else(|| CliError::new(AUTH, "Roblox authentication failed: no API key configured (run `stewdio auth login`)"))?;
    let (hash, _) = packages_hash(&uroot)?;
    // build everything before uploading anything, so one broken place cannot leave a half push
    let mut built = Vec::new();
    for (name, id) in &places {
        ui::step(&format!("Compiling '{name}'..."));
        let p = Project::load(&uroot.join(name))?;
        let args = CompileArgs { xml: false, binary: false, output: None, release: false, verbose: false, quiet: true, no_cache: false, autofill: None, no_assets: false, no_upload: false };
        built.push((name, *id, commands::build(&p, &args)?));
    }
    let kind = if publish { "Published" } else { "Saved" };
    println!("Universe {uid}: {} place(s) as {kind}{}", built.len(), if publish { " (goes live)" } else { "" });
    for (name, id, _) in &built {
        println!("  {name} ({id})");
    }
    println!("This replaces each place on Roblox with its local folder.");
    if !yes && !util::confirm("Upload all of these?") {
        return Err(CliError::new(GENERAL, "Upload cancelled"));
    }
    for (name, id, b) in &built {
        let version = upload::send(&b.out, !b.use_xml, uid, *id, publish, key.clone())
            .map_err(|e| CliError::new(e.code, format!("{name}: {}", e.message)))?;
        mark_synced(&uroot, *id, &hash, publish)?;
        if let Err(e) = history::record(&uroot.join(name), &b.out, uid, *id, &version, kind) {
            ui::warning(&format!("could not keep a local snapshot: {e}"));
        }
        ui::success(&format!("  {name}: version {version}"));
    }
    Ok(())
}

// ------------------------------------------------------------- avatar

const SCALES: [(&str, &str); 6] =
    [("height", "height"), ("width", "width"), ("head", "head"), ("depth", "depth"), ("proportion", "proportion"), ("body_type", "bodyType")];

/// (key, API field, allowed values with their API numbers)
const AVATAR: [(&str, &str, &[(&str, u8)]); 4] = [
    ("type", "universeAvatarType", &[("r6", 1), ("choice", 2), ("r15", 3)]),
    ("animation", "universeAnimationType", &[("standard", 1), ("choice", 2)]),
    ("collision", "universeCollisionType", &[("inner", 1), ("outer", 2)]),
    ("joints", "universeJointPositioningType", &[("standard", 1), ("artist", 2)]),
];

/// The request body for `[avatar]`, checking every key and value.
fn avatar_json(avatar: &toml::Table) -> Result<String, String> {
    let mut fields = Vec::new();
    for (k, v) in avatar {
        if k == "min_scales" || k == "max_scales" {
            let t = v.as_table().ok_or_else(|| format!("avatar.{k} must be a table"))?;
            let mut scales = Vec::new();
            for (s, n) in t {
                let api = SCALES.iter().find(|x| x.0 == s).ok_or_else(|| format!("unknown scale '{s}'"))?.1;
                let n = n
                    .as_float()
                    .or_else(|| n.as_integer().map(|i| i as f64))
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or_else(|| format!("avatar.{k}.{s} must be a non-negative number"))?;
                scales.push(format!("\"{api}\":{n}"));
            }
            let api = if k == "min_scales" { "universeAvatarMinScales" } else { "universeAvatarMaxScales" };
            fields.push(format!("\"{api}\":{{{}}}", scales.join(",")));
            continue;
        }
        let (_, api, allowed) = AVATAR.iter().find(|x| x.0 == k).ok_or_else(|| format!("unknown avatar setting '{k}'"))?;
        let names: Vec<&str> = allowed.iter().map(|a| a.0).collect();
        let n = v
            .as_str()
            .and_then(|s| allowed.iter().find(|a| a.0 == s))
            .ok_or_else(|| format!("avatar.{k} must be one of: {}", names.join(", ")))?
            .1;
        fields.push(format!("\"{api}\":{n}"));
    }
    if fields.is_empty() {
        return Err("[avatar] is empty (see `stewdio universe avatar set --help`)".to_string());
    }
    Ok(format!("{{{}}}", fields.join(",")))
}

fn cookie() -> CliResult<String> {
    std::env::var("STEWDIO_ROBLOSECURITY").ok().filter(|c| !c.trim().is_empty()).map(|c| c.trim().to_string()).ok_or_else(|| {
        CliError::new(
            AUTH,
            "Roblox has no API-key endpoint for avatar settings. Set STEWDIO_ROBLOSECURITY to your own .ROBLOSECURITY cookie \
             (it gives full access to your account: never share or commit it; Stewdio does not store it)",
        )
    })
}

fn http_error(status: u16, body: &[u8]) -> CliError {
    let body: String = String::from_utf8_lossy(body).chars().take(300).collect();
    CliError::new(UPLOAD, format!("Roblox returned HTTP {status}: {body}"))
}

fn avatar(command: AvatarCmd) -> CliResult<()> {
    let (uroot, u) = current()?;
    let split = |key: &str| -> (Option<String>, String) {
        match key.split_once('.') {
            Some((a @ ("min" | "max"), b)) => (Some(format!("{a}_scales")), b.to_string()),
            _ => (None, key.to_string()),
        }
    };
    match command {
        AvatarCmd::Set { key, value: raw } => {
            let (sub, name) = split(&key);
            let (old, mut doc) = read_doc(&uroot)?;
            let mut t = table(doc.as_table_mut(), "avatar")?;
            if let Some(s) = &sub {
                t = table(t, s)?;
                let n: f64 = raw.parse().map_err(|_| CliError::new(ARGS, format!("{key} expects a number")))?;
                t.insert(&name, value(n));
            } else {
                t.insert(&name, value(raw));
            }
            let parsed: toml::Table = toml::from_str(&doc.to_string()).map_err(|e| CliError::new(ARGS, e.to_string()))?;
            if let Some(a) = parsed.get("avatar").and_then(|a| a.as_table()) {
                avatar_json(a).map_err(|e| CliError::new(ARGS, e))?;
            }
            commit(&uroot, &old, &doc)?;
            println!("Set avatar.{key} (run `stewdio universe avatar apply` to send it to Roblox)");
        }
        AvatarCmd::Unset { key } => {
            let (sub, name) = split(&key);
            let (old, mut doc) = read_doc(&uroot)?;
            let mut t = doc.get_mut("avatar").and_then(|i| i.as_table_mut());
            if let Some(s) = &sub {
                t = t.and_then(|t| t.get_mut(s)).and_then(|i| i.as_table_mut());
            }
            if t.and_then(|t| t.remove(&name)).is_none() {
                return Err(CliError::new(ARGS, format!("avatar.{key} is not set")));
            }
            if let (Some(s), Some(a)) = (&sub, doc.get_mut("avatar").and_then(|i| i.as_table_mut())) {
                if a.get(s).and_then(|i| i.as_table()).is_some_and(|t| t.is_empty()) {
                    a.remove(s);
                }
            }
            commit(&uroot, &old, &doc)?;
        }
        AvatarCmd::Show { remote: false } => {
            if u.avatar.is_empty() {
                println!("No [avatar] settings yet");
            } else {
                print!("{}", toml::to_string(&u.avatar).unwrap_or_default());
            }
        }
        AvatarCmd::Show { remote: true } => {
            let url = format!("https://develop.roblox.com/v1/universes/{}/configuration", universe_id(&u)?);
            let (r, _) = http::request_cookie("GET", &url, &cookie()?, None, None).map_err(|e| CliError::new(GENERAL, e))?;
            if r.status != 200 {
                return Err(http_error(r.status, &r.body));
            }
            println!("{}", String::from_utf8_lossy(&r.body));
        }
        AvatarCmd::Apply { yes } => {
            let body = avatar_json(&u.avatar).map_err(|e| CliError::new(PROJECT, e))?;
            let uid = universe_id(&u)?;
            let cookie = cookie()?;
            println!("Universe {uid}: {body}");
            println!("Changing the avatar type can shut down running servers.");
            if !yes && !util::confirm("Apply these avatar settings?") {
                return Err(CliError::new(GENERAL, "Cancelled"));
            }
            let url = format!("https://develop.roblox.com/v2/universes/{uid}/configuration");
            let send = |token: Option<&str>| {
                http::request_cookie("PATCH", &url, &cookie, token, Some(&body)).map_err(|e| CliError::new(UPLOAD, e))
            };
            // Roblox answers the first write with 403 and the CSRF token to repeat it with
            let (mut r, token) = send(None)?;
            if r.status == 403 && token.is_some() {
                r = send(token.as_deref())?.0;
            }
            if r.status != 200 {
                return Err(http_error(r.status, &r.body));
            }
            ui::success("Avatar settings applied");
        }
    }
    Ok(())
}

pub fn run(a: UniverseArgs) -> CliResult<()> {
    match a.command {
        UniverseCmd::New { name, places, universe_id, path } => new_universe(&name, &places, universe_id, path),
        UniverseCmd::AddPlace { name, id } => {
            universe::check_name(&name)?;
            let (uroot, u) = current()?;
            if u.places.keys().any(|k| k.eq_ignore_ascii_case(&name)) {
                return Err(CliError::new(ARGS, format!("Place '{name}' already exists")));
            }
            let dir = uroot.join(&name);
            if dir.exists() && fs::read_dir(&dir)?.next().is_some() {
                return Err(CliError::new(GENERAL, format!("'{}' already exists and is not empty", dir.display())));
            }
            let (old, mut doc) = read_doc(&uroot)?;
            table(doc.as_table_mut(), "places")?.insert(&name, place_table(id));
            write_place(&dir)?;
            commit(&uroot, &old, &doc)?;
            println!("Added place '{name}'");
            if id.is_some() {
                println!("Download it with: stewdio --in \"{name}\" pull");
            }
            Ok(())
        }
        UniverseCmd::List => {
            let (uroot, u) = current()?;
            let (hash, count) = packages_hash(&uroot)?;
            println!("Universe '{}' (id {})", u.universe.name, u.universe.universe_id.map_or("not set".into(), |i| i.to_string()));
            println!("StewdioPackages: {count} instance(s)");
            for (name, e) in &u.places {
                let start = if name == u.start() { "  [start]" } else { "" };
                let state = match e.place_id {
                    None => "no place_id".to_string(),
                    Some(id) => format!(
                        "{id}, packages {}",
                        if is_synced(&uroot, id, &hash, true) {
                            "published"
                        } else if is_synced(&uroot, id, &hash, false) {
                            "saved, not published"
                        } else {
                            "not synced from here"
                        }
                    ),
                };
                println!("  {name}: {state}{start}");
            }
            Ok(())
        }
        UniverseCmd::Package { name, server } => {
            universe::check_name(&name)?;
            let (uroot, _) = current()?;
            write_package_dirs(&uroot)?;
            let file = uroot.join(PACKAGES).join(if server { "Server" } else { "Shared" }).join(format!("{name}.module.lua"));
            if file.exists() {
                return Err(CliError::new(GENERAL, format!("{} already exists", file.display())));
            }
            fs::write(&file, "local module = {}\n\nreturn module\n")?;
            let service = REALMS[server as usize].1;
            println!("Created {}\nRequire it from: game.{service}.{PACKAGES}[\"{name}\"]", file.display());
            Ok(())
        }
        UniverseCmd::Push { publish, only, yes, profile } => push(publish, &only, yes, profile.as_deref()),
        UniverseCmd::Sync { publish, only, all, allow_lossy, yes, profile } => {
            let (uroot, u) = current()?;
            let uid = universe_id(&u)?;
            let (hash, _) = packages_hash(&uroot)?;
            let mut places = selected(&u, &only)?;
            if !all {
                places.retain(|(_, id)| !is_synced(&uroot, *id, &hash, publish));
            }
            if places.is_empty() {
                println!("Every place already has the current packages (--all to re-upload anyway)");
                return Ok(());
            }
            println!("Places: {}", places.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join(", "));
            sync_warning(publish);
            if !yes && !util::confirm("Continue?") {
                return Err(CliError::new(GENERAL, "Cancelled"));
            }
            sync_places(&Sync { uroot: &uroot, publish, allow_lossy, profile: profile.as_deref() }, uid, &places)
        }
        UniverseCmd::Avatar { command } => avatar(command),
    }
}

// ------------------------------------------------------------- migrate

#[derive(Args)]
pub struct MigrateArgs {
    /// Folder for the existing place (default: the project name, like a Roblox start place)
    #[arg(long)]
    pub place_name: Option<String>,
    /// Universe name (default: the project name)
    #[arg(long)]
    pub universe_name: Option<String>,
    /// Only show what would change
    #[arg(long)]
    pub dry_run: bool,
    /// Do not ask for confirmation
    #[arg(long)]
    pub yes: bool,
}

/// What belongs to the place rather than the universe: its instances and per-place state.
fn place_items(root: &Path) -> CliResult<Vec<String>> {
    let mut items = Vec::new();
    for e in fs::read_dir(root)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        let path = e.path();
        let take = if path.is_dir() {
            matches!(name.as_str(), ".stewdio" | "build" | "Packages" | "ServerPackages" | "DevPackages")
                || (!name.starts_with('.') && name != "ingredients" && name != "assets" && path.join("Instance.data.hjson").is_file())
        } else {
            name == "wally.toml" || name == "wally.lock"
        };
        if take {
            items.push(name);
        }
    }
    items.sort();
    Ok(items)
}

/// The universe Project.toml for an existing single-place one, keeping shared sections.
fn migrated_toml(old: &str, universe_name: &str, place: &str) -> CliResult<String> {
    let mut doc: DocumentMut = old.parse().map_err(|e| CliError::new(PROJECT, format!("Invalid Project.toml: {e}")))?;
    let ids = doc.remove("roblox");
    doc.remove("project");
    let id = |k: &str| ids.as_ref().and_then(|r| r.get(k)).and_then(|v| v.as_integer());
    let output = doc
        .get_mut("compiler")
        .and_then(|c| c.as_table_mut())
        .and_then(|c| c.remove("output"))
        .and_then(|o| o.as_str().map(str::to_string));

    let mut u = Table::new();
    u.insert("name", value(universe_name));
    u.insert("start", value(place));
    if let Some(i) = id("universe_id") {
        u.insert("universe_id", value(i));
    }
    u.set_position(0);
    doc.insert("universe", Item::Table(u));

    let mut entry = Table::new();
    if let Some(i) = id("place_id") {
        entry.insert("place_id", value(i));
    }
    // the default output is derived from the folder name; only keep a custom one
    if let Some(o) = output.filter(|o| !(o.starts_with("build/") && o.matches('/').count() == 1)) {
        entry.insert("output", value(o));
    }
    let mut places = Table::new();
    places.set_implicit(true);
    places.insert(place, Item::Table(entry));
    places.set_position(1);
    doc.insert("places", Item::Table(places));
    Ok(doc.to_string())
}

pub fn migrate(a: MigrateArgs) -> CliResult<()> {
    let root = Project::find_root(&std::env::current_dir()?)
        .ok_or_else(|| CliError::new(PROJECT, "Project.toml not found"))?;
    if universe::read(&root)?.is_some() {
        return Err(CliError::new(PROJECT, "This project is already a universe"));
    }
    let project = Project::load(&root)?;
    if project.is_model() {
        return Err(CliError::new(UNSUPPORTED, "Model projects cannot become universes"));
    }
    let name = a.universe_name.unwrap_or_else(|| util::sanitize_name(&project.file.project.name));
    let place = a.place_name.unwrap_or_else(|| name.clone());
    universe::check_name(&name)?;
    universe::check_name(&place)?;
    if root.join(PACKAGES).exists() {
        return Err(CliError::new(GENERAL, format!("{PACKAGES}/ already exists here")));
    }
    let items = place_items(&root)?;
    let dest = root.join(&place);
    if dest.exists() && !items.contains(&place) {
        return Err(CliError::new(GENERAL, format!("'{place}' already exists here; choose another --place-name")));
    }
    let old = fs::read_to_string(root.join("Project.toml"))?;
    let new = migrated_toml(&old, &name, &place)?;

    println!("Migrating to universe '{name}':");
    for i in &items {
        println!("  {i} -> {place}/{i}");
    }
    println!("  add {PACKAGES}/Shared and {PACKAGES}/Server");
    println!("  ingredients/ stays at the root (shared by all places)\n\nNew Project.toml:\n{new}");
    if fs::read_to_string(root.join("wally.toml")).is_ok_and(|t| t.contains("path")) {
        ui::warning("wally.toml moves one folder down; check any relative `path = ` dependencies");
    }
    if a.dry_run {
        println!("Dry run: nothing was changed");
        return Ok(());
    }
    if !a.yes && !util::confirm("Migrate this project?") {
        return Err(CliError::new(GENERAL, "Cancelled"));
    }

    // gather into a staging folder first, so a folder with the place's name can move inside it
    let staging = root.join(".stewdio-migrate");
    fs::create_dir(&staging)?;
    let mut moved = Vec::new();
    let result = (|| -> std::io::Result<()> {
        for i in &items {
            fs::rename(root.join(i), staging.join(i))?;
            moved.push(i.clone());
        }
        fs::rename(&staging, &dest)
    })();
    if let Err(e) = result {
        for i in &moved {
            let _ = fs::rename(staging.join(i), root.join(i));
        }
        let _ = fs::remove_dir(&staging);
        return Err(CliError::new(GENERAL, format!("Migration failed and was undone: {e}")));
    }
    let ignore = root.join(".stewdioignore");
    if ignore.is_file() {
        fs::copy(&ignore, dest.join(".stewdioignore"))?;
    }
    fs::create_dir_all(dest.join(".stewdio"))?;
    fs::write(dest.join(".stewdio").join("Project.toml.pre-migrate"), &old)?;
    write_package_dirs(&root)?;
    fs::write(root.join("Project.toml"), new)?;
    ui::success("Migrated");
    println!("Old Project.toml saved in {place}/.stewdio/Project.toml.pre-migrate");
    Ok(())
}

#[cfg(test)]
mod tests;
