//! `stewally login`, `logout` and `publish` against the Wally registry.
//! The token is kept where Wally keeps it (`~/.wally/auth.toml`), so either tool can log in for both.
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::error::*;
use crate::hjson::Value;
use crate::model::*;
use crate::project::Project;
use crate::stewally::{self, Registry};
use crate::{fsproj, http, ingredients, rojo, ui, util};

/// The registry refuses larger uploads.
const MAX_PACKAGE: usize = 2 * 1024 * 1024;

fn fail(msg: impl Into<String>) -> CliError {
    CliError::new(GENERAL, msg.into())
}

/// The registry named in wally.toml here, or the public one.
fn current_index() -> String {
    Project::current()
        .ok()
        .and_then(|p| fs::read_to_string(p.root.join("wally.toml")).ok())
        .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
        .and_then(|t| t.get("package")?.get("registry")?.as_str().map(str::to_string))
        .unwrap_or_else(|| stewally::DEFAULT_REGISTRY.to_string())
}

// -------------------------------------------------------------------- tokens

fn auth_file() -> CliResult<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    Ok(PathBuf::from(home.ok_or_else(|| fail("HOME is not set"))?).join(".wally").join("auth.toml"))
}

fn token_key(registry: &Registry) -> String {
    format!("{}/", registry.api.trim_end_matches('/'))
}

fn auth_doc() -> CliResult<toml_edit::DocumentMut> {
    let text = match fs::read_to_string(auth_file()?) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    text.parse().map_err(|_| CliError::new(PARSE, "~/.wally/auth.toml is not valid TOML"))
}

fn stored_token(registry: &Registry) -> CliResult<Option<String>> {
    Ok(auth_doc()?.get("tokens").and_then(|t| t.get(&token_key(registry))).and_then(|v| v.as_str()).map(str::to_string))
}

fn store_token(registry: &Registry, token: Option<&str>) -> CliResult<()> {
    let path = auth_file()?;
    let mut doc = auth_doc()?;
    let tokens = doc.entry("tokens").or_insert(toml_edit::Item::Table(toml_edit::Table::new()));
    let tokens = tokens.as_table_like_mut().ok_or_else(|| fail("[tokens] in auth.toml is not a table"))?;
    match token {
        Some(t) => {
            tokens.insert(&token_key(registry), toml_edit::value(t));
        }
        None => {
            tokens.remove(&token_key(registry));
        }
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&path)?.write_all(doc.to_string().as_bytes())?;
    #[cfg(unix)]
    fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    Ok(())
}

// --------------------------------------------------------------------- login

fn github(url: &str, body: &str) -> CliResult<Value> {
    let headers = [("Accept", "application/json".to_string()), ("Content-Type", "application/json".to_string())];
    let r = http::request("POST", url, &headers, None, Some(body)).map_err(fail)?;
    stewally::parse_response(r, "GitHub login")
}

fn open_browser(url: &str) {
    let (program, args): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("open", &[])
    } else if cfg!(windows) {
        ("rundll32", &["url.dll,FileProtocolHandler"])
    } else {
        ("xdg-open", &[])
    };
    let _ = Command::new(program).args(args).arg(url).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// GitHub's device flow: show a code, wait for the user to enter it on github.com.
fn device_login(client_id: &str) -> CliResult<String> {
    let id = util::toml_escape(client_id);
    let v = github("https://github.com/login/device/code", &format!("{{\"client_id\":\"{id}\",\"scope\":\"read:user\"}}"))?;
    let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let number = |k: &str, d: u64| match v.get(k) {
        Some(Value::Number(n)) => n.parse().unwrap_or(d),
        _ => d,
    };
    let (Some(device), Some(code), Some(url)) = (text("device_code"), text("user_code"), text("verification_uri")) else {
        return Err(fail("GitHub did not return a login code"));
    };
    println!("\nGo to {url}\nand enter the code: {code}\n\nWaiting for you to authorize...");
    if url.starts_with("https://github.com/") {
        open_browser(&url);
    }
    let mut wait = number("interval", 5);
    let until = Instant::now() + Duration::from_secs(number("expires_in", 900));
    let body = format!(
        "{{\"client_id\":\"{id}\",\"device_code\":\"{}\",\"grant_type\":\"urn:ietf:params:oauth:grant-type:device_code\"}}",
        util::toml_escape(&device)
    );
    while Instant::now() < until {
        std::thread::sleep(Duration::from_secs(wait));
        let r = github("https://github.com/login/oauth/access_token", &body)?;
        if let Some(token) = r.get("access_token").and_then(|x| x.as_str()) {
            return Ok(token.to_string());
        }
        match r.get("error").and_then(|x| x.as_str()) {
            Some("authorization_pending") => {}
            Some("slow_down") => wait += 5,
            Some(other) => return Err(fail(format!("GitHub login failed: {other}"))),
            None => return Err(fail("unexpected reply from GitHub")),
        }
    }
    Err(fail("the login code expired; run `stewdio stewally login` again"))
}

pub fn login(token: Option<String>) -> CliResult<()> {
    let (registry, oauth) = Registry::with_config(&current_index())?;
    println!("Logging in to {}", registry.api);
    let token = match (token, oauth) {
        (Some(t), _) => t,
        (None, Some(client_id)) => device_login(&client_id)?,
        (None, None) => return Err(fail("this registry has no GitHub login; pass --token <token>")),
    };
    store_token(&registry, Some(token.trim()))?;
    ui::success(&format!("Logged in (saved to {})", auth_file()?.display()));
    Ok(())
}

pub fn logout() -> CliResult<()> {
    let registry = Registry::new(&current_index())?;
    store_token(&registry, None)?;
    println!("Logged out of {}", registry.api);
    Ok(())
}

// ------------------------------------------------------------------- publish

struct Info {
    name: String,
    version: semver::Version,
    registry: String,
}

impl Info {
    fn short(&self) -> &str {
        self.name.split_once('/').map_or("", |x| x.1)
    }
}

/// Check wally.toml against what the registry and plain Wally will accept.
fn read_info(text: &str) -> CliResult<Info> {
    let t: toml::Table = toml::from_str(text).map_err(|e| CliError::new(PARSE, format!("invalid wally.toml: {e}")))?;
    let package = t.get("package").ok_or_else(|| fail("wally.toml has no [package] section"))?;
    let get = |k: &str| package.get(k).and_then(|v| v.as_str()).ok_or_else(|| fail(format!("wally.toml: package.{k} is missing")));
    let name = get("name")?.to_string();
    if !stewally::valid_name(&name) {
        return Err(fail(format!("wally.toml: '{name}' is not scope/name (lowercase, digits and '-')")));
    }
    if name.starts_with("stewdio/") {
        return Err(fail("wally.toml: change the scope in package.name from 'stewdio' to your GitHub username (lowercase)"));
    }
    let version = semver::Version::parse(get("version")?).map_err(|e| fail(format!("wally.toml: bad version ({e})")))?;
    if !["shared", "server"].contains(&get("realm")?) {
        return Err(fail("wally.toml: package.realm must be \"shared\" or \"server\""));
    }
    if package.get("private").and_then(|v| v.as_bool()) == Some(true) {
        return Err(fail("wally.toml marks this package private, so it will not be published"));
    }
    for table in ["dependencies", "server-dependencies", "dev-dependencies"] {
        for (alias, v) in t.get(table).and_then(|v| v.as_table()).into_iter().flatten() {
            if !v.is_str() {
                return Err(fail(format!("wally.toml: '{alias}' is a local path dependency; publish it first and depend on it by version")));
            }
        }
    }
    Ok(Info { name, version, registry: get("registry")?.to_string() })
}

/// The instance that becomes the package.
fn package_root(project: &Project, roots: Vec<Instance>, path: Option<&str>) -> CliResult<Instance> {
    let wanted = path.map(str::to_string).or_else(|| project.file.stewally.package.clone());
    let found = match &wanted {
        Some(path) => {
            let mut list = roots;
            let mut found = None;
            let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            for (n, part) in parts.iter().enumerate() {
                let Some(i) = list.iter().position(|i| i.name == *part) else { break };
                let inst = list.swap_remove(i);
                if n + 1 == parts.len() {
                    found = Some(inst);
                    break;
                }
                list = inst.children;
            }
            found.ok_or_else(|| fail(format!("there is no instance at '{path}'")))?
        }
        None if project.is_model() && roots.len() == 1 => roots.into_iter().next().ok_or_else(|| fail("the project is empty"))?,
        None => {
            return Err(fail(
                "say which instance is the package: --path ReplicatedStorage/MyLib (or `stewdio settings set stewally.package <path>`)",
            ))
        }
    };
    if found.class != "ModuleScript" {
        return Err(fail(format!("the package must be a ModuleScript so it can be required ('{}' is a {})", found.name, found.class)));
    }
    Ok(found)
}

/// Names, classes and sources, independent of sibling order.
fn outline(i: &Instance, path: &str, out: &mut Vec<(String, String, Option<String>)>) {
    out.push((path.to_string(), i.class.clone(), i.source.as_ref().map(|s| s.replace("\r\n", "\n"))));
    for c in &i.children {
        outline(c, &format!("{path}/{}", c.name), out);
    }
}

fn sorted_outline(i: &Instance) -> Vec<(String, String, Option<String>)> {
    let mut v = Vec::new();
    outline(i, "", &mut v);
    v.sort();
    v
}

/// Every file under `dir` as (name in the archive, path).
fn files(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        let rel = if rel.is_empty() { name } else { format!("{rel}/{name}") };
        if e.path().is_dir() {
            files(&e.path(), &rel, out)?;
        } else if !rel.ends_with(".gitkeep") {
            out.push((rel, e.path()));
        }
    }
    Ok(())
}

fn zip_up(list: &[(String, PathBuf)]) -> CliResult<Vec<u8>> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let bad = |e: zip::result::ZipError| fail(format!("cannot create the archive: {e}"));
    for (name, path) in list {
        zip.start_file(name.as_str(), zip::write::SimpleFileOptions::default()).map_err(bad)?;
        zip.write_all(&fs::read(path)?)?;
    }
    Ok(zip.finish().map_err(bad)?.into_inner())
}

/// Write the package as a Rojo project in `stage` and return the warnings.
fn build(project: &Project, manifest: &str, info: &Info, path: Option<&str>, stage: &Path) -> CliResult<Vec<String>> {
    let loaded = fsproj::load(&project.root, project.is_model());
    if let Some(d) = loaded.diags.iter().find(|d| d.is_error) {
        return Err(CliError::new(PROJECT, d.msg.clone()));
    }
    let root = package_root(project, loaded.roots, path)?;

    // consumers do not get your ingredients folder, so references must already be asset ids
    let known = ingredients::known_files(&project.root);
    let ids = ingredients::Registry::load(&project.root).entries.iter().map(|(k, e)| (k.clone(), e.id)).collect();
    let mut list = [root];
    let used = ingredients::collect(&list, &known);
    if !used.missing.is_empty() {
        return Err(fail(used.missing.join("; ")));
    }
    if let Some(missing) = used.refs.iter().find(|r| !ingredients::Registry::load(&project.root).entries.contains_key(*r)) {
        return Err(fail(format!("'{missing}' is referenced but not uploaded; run `stewdio ingredients sync`")));
    }
    ingredients::rewrite(&mut list, &known, &ids);
    let [mut root] = list;
    root.name = info.short().to_string();

    let warnings = rojo::write_package(&root, &info.name[info.name.find('/').map_or(0, |i| i + 1)..], stage)?;
    fs::write(stage.join("wally.toml"), manifest)?;

    // Publishing cannot be undone, so make sure it installs as the same scripts.
    let (installed, _) = stewally::convert(stage, info.short(), &mut Vec::new())?;
    if sorted_outline(&installed) != sorted_outline(&root) {
        return Err(fail(
            "converting to Rojo would change this package's scripts or hierarchy (look for duplicate sibling names, or names with characters such as / : . at the end); nothing was published",
        ));
    }
    for extra in ["README.md", "LICENSE", "LICENSE.md", "LICENSE.txt"] {
        if project.root.join(extra).is_file() {
            fs::copy(project.root.join(extra), stage.join(extra))?;
        }
    }
    Ok(warnings)
}

fn confirm(question: &str) -> bool {
    print!("{question} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    matches!(line.trim(), "y" | "Y" | "yes")
}

/// `stewally package`: the zip that publishing would upload, without uploading it.
pub fn package(path: Option<String>, output: PathBuf, list_only: bool) -> CliResult<()> {
    let project = Project::current()?;
    let manifest = fs::read_to_string(project.root.join("wally.toml"))
        .map_err(|_| fail("no wally.toml here; run `stewdio stewally init` and set the package name"))?;
    let info = read_info(&manifest)?;
    let stage = util::temp_dir("package")?;
    let result = (|| -> CliResult<()> {
        let pkg = stage.join("pkg");
        fs::create_dir_all(&pkg)?;
        for w in build(&project, &manifest, &info, path.as_deref(), &pkg)? {
            ui::warning(&w);
        }
        let mut list = Vec::new();
        files(&pkg, "", &mut list)?;
        list.sort();
        if list_only {
            for (name, _) in &list {
                println!("{name}");
            }
        } else {
            fs::write(&output, zip_up(&list)?)?;
            ui::success(&format!("Wrote {}", output.display()));
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

pub fn publish(path: Option<String>, dry_run: bool, yes: bool, token: Option<String>) -> CliResult<()> {
    let project = Project::current()?;
    let manifest = fs::read_to_string(project.root.join("wally.toml"))
        .map_err(|_| fail("no wally.toml here; run `stewdio stewally init` and set the package name"))?;
    let info = read_info(&manifest)?;
    let stage = util::temp_dir("publish")?;
    let result = (|| -> CliResult<()> {
        let pkg = stage.join("pkg");
        fs::create_dir_all(&pkg)?;
        let warnings = build(&project, &manifest, &info, path.as_deref(), &pkg)?;
        let mut list = Vec::new();
        files(&pkg, "", &mut list)?;
        list.sort();
        let data = zip_up(&list)?;
        println!("\n{}@{} will contain:", info.name, info.version);
        for (name, _) in &list {
            println!("  {name}");
        }
        println!("{} bytes compressed", data.len());
        for w in &warnings {
            ui::warning(w);
        }
        if data.len() > MAX_PACKAGE {
            return Err(fail("the package is larger than the registry's 2 MB limit"));
        }
        if dry_run {
            println!("Dry run: nothing was uploaded");
            return Ok(());
        }
        let registry = Registry::new(&info.registry)?;
        let token = match token.clone() {
            Some(t) => t,
            None => stored_token(&registry)?.ok_or_else(|| fail("not logged in; run `stewdio stewally login`"))?,
        };
        if registry.has_version(&info.name, &info.version)? {
            return Err(fail(format!("{}@{} is already published; raise the version in wally.toml", info.name, info.version)));
        }
        if !yes && !confirm(&format!("Publish to {}? This is public and cannot be undone.", registry.api)) {
            return Err(fail("not published"));
        }
        let archive = stage.join("package.zip");
        fs::write(&archive, &data)?;
        let headers = [
            ("Authorization", format!("Bearer {token}")),
            ("Wally-Version", stewally::WALLY_VERSION.to_string()),
            ("Accept", "application/json".to_string()),
            ("Content-Type", "application/zip".to_string()),
        ];
        let r = http::request("POST", &format!("{}/v1/publish", registry.api), &headers, Some(&archive), None).map_err(fail)?;
        match r.status {
            200 => {
                ui::success(&format!("Published {}@{}", info.name, info.version));
                Ok(())
            }
            401 => Err(fail(format!(
                "the registry refused (HTTP 401). Log in again, and make sure the scope is your GitHub username or one you own.\n{}",
                String::from_utf8_lossy(&r.body).chars().take(300).collect::<String>()
            ))),
            s => Err(fail(format!("publish failed (HTTP {s}): {}", String::from_utf8_lossy(&r.body).chars().take(300).collect::<String>()))),
        }
    })();
    let _ = fs::remove_dir_all(&stage);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_checks() {
        let base = |name: &str, extra: &str| format!("[package]\nname=\"{name}\"\nversion=\"1.0.0\"\nregistry=\"r\"\nrealm=\"shared\"\n{extra}");
        assert!(read_info(&base("me/lib", "")).is_ok());
        assert!(read_info(&base("stewdio/lib", "")).is_err());
        assert!(read_info(&base("me/lib", "private=true")).is_err());
        assert!(read_info(&base("me/lib", "[dependencies]\nX={path=\"../x\"}")).is_err());
    }
}
