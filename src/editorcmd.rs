//! External script editors (`editor.command`): the OS default, or a command such as `nvim $file`.
//!
//! The setting is read from the global config, `--editor` or `STEWDIO_EDITOR` only. It is never read
//! from Project.toml, so opening someone else's project cannot run a program of their choosing.
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::config::Global;

#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Builtin,
    System,
    Command(String),
}

pub fn parse(s: &str) -> Choice {
    match s.trim() {
        "" | "builtin" => Choice::Builtin,
        "system" | "default" => Choice::System,
        c => Choice::Command(c.to_string()),
    }
}

/// `--editor` > `STEWDIO_EDITOR` > global `editor.command` > built-in.
pub fn configured(flag: Option<&str>) -> Choice {
    let v = flag
        .map(str::to_string)
        .or_else(|| std::env::var("STEWDIO_EDITOR").ok())
        .or_else(|| Global::load().get("editor.command"));
    parse(v.as_deref().unwrap_or(""))
}

/// Split a command line into arguments (single and double quotes group words; no shell is involved).
fn split(cmd: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut started = false;
    for c in cmd.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => cur.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            None => {
                cur.push(c);
                started = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in editor command".to_string());
    }
    if started {
        out.push(cur);
    }
    Ok(out)
}

/// Arguments for `cmd` editing `file`: `$file` is substituted, or the path is appended.
pub fn argv(cmd: &str, file: &Path) -> Result<Vec<String>, String> {
    let mut args = split(cmd)?;
    if args.is_empty() {
        return Err("editor command is empty".to_string());
    }
    let path = file.to_string_lossy();
    let has = args.iter().any(|a| a.contains("$file") || a.contains("${file}"));
    for a in args.iter_mut() {
        *a = a.replace("${file}", "$file").replace("$file", &path);
    }
    if !has {
        args.push(path.into_owned());
    }
    Ok(args)
}

/// On Windows, `code` is really `code.cmd`, which `Command` will not find on its own.
fn program(name: &str) -> PathBuf {
    if cfg!(windows) && Path::new(name).extension().is_none() {
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                for ext in ["exe", "cmd", "bat"] {
                    let p = dir.join(format!("{name}.{ext}"));
                    if p.is_file() {
                        return p;
                    }
                }
            }
        }
    }
    PathBuf::from(name)
}

fn system_command(file: &Path) -> Command {
    if cfg!(target_os = "macos") {
        let mut c = Command::new("open");
        c.args(["-W", "-n", "-t"]).arg(file);
        c
    } else if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", "/WAIT"]).arg(file);
        c
    } else {
        let mut c = Command::new("xdg-open");
        c.arg(file);
        c
    }
}

/// Start the editor on `file` and wait for the process to exit.
pub fn launch(choice: &Choice, file: &Path) -> Result<(), String> {
    let (mut cmd, label) = match choice {
        Choice::Command(c) => {
            let a = argv(c, file)?;
            let mut cmd = Command::new(program(&a[0]));
            cmd.args(&a[1..]);
            (cmd, a[0].clone())
        }
        _ => (system_command(file), "the system opener".to_string()),
    };
    match cmd.status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("{label} exited with {s}")),
        Err(e) => Err(format!("cannot run {label}: {e}")),
    }
}

fn private_dir() -> io::Result<PathBuf> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("stewdio-edit-{}-{nanos}", std::process::id()));
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&dir)?;
    Ok(dir)
}

/// Edit `text` in a temporary file. The terminal must be in its normal (not raw) mode.
pub fn edit_text(choice: &Choice, stem: &str, kind: &str, text: &str) -> Result<String, String> {
    let dir = private_dir().map_err(|e| format!("cannot create a temporary directory: {e}"))?;
    // `.luau` in system mode: some systems *run* `.lua` files when they are "opened".
    let ext = if *choice == Choice::System { "luau" } else { "lua" };
    let file = dir.join(format!("{}.{kind}.{ext}", crate::util::sanitize_name(stem)));
    fs::write(&file, text).map_err(|e| format!("cannot write the temporary file: {e}"))?;

    let started = Instant::now();
    if let Err(e) = launch(choice, &file) {
        if fs::read_to_string(&file).is_ok_and(|now| now == text) {
            let _ = fs::remove_dir_all(&dir);
            return Err(format!("{e} (nothing changed)"));
        }
        return Err(format!("{e} (nothing changed; the file is at {})", file.display()));
    }
    let mut new = fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    // GUI editors often return at once: don't read the file back until the user says so.
    let linux_opener = *choice == Choice::System && !cfg!(any(windows, target_os = "macos"));
    if linux_opener || (new == text && started.elapsed() < Duration::from_millis(1500)) {
        println!("Editing {}", file.display());
        print!("Press Enter when you have saved and finished (or type c + Enter to discard): ");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
        if line.trim() == "c" {
            let _ = fs::remove_dir_all(&dir);
            return Ok(text.to_string());
        }
        new = fs::read_to_string(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
    }
    let _ = fs::remove_dir_all(&dir);
    // Editors usually add a final newline; do not report that alone as a change.
    if !text.ends_with('\n') && new.strip_suffix('\n') == Some(text) {
        new.pop();
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_arguments_without_a_shell() {
        let f = Path::new("/tmp/a b/$(x).lua");
        assert_eq!(argv("nvim $file", f).unwrap(), ["nvim", "/tmp/a b/$(x).lua"]);
        assert_eq!(argv("code --wait", f).unwrap(), ["code", "--wait", "/tmp/a b/$(x).lua"]);
        assert_eq!(argv("\"/my editor/ed\" -f=${file}", f).unwrap(), ["/my editor/ed", "-f=/tmp/a b/$(x).lua"]);
        assert!(argv("ed '", f).is_err());
        assert_eq!(parse("system"), Choice::System);
        assert_eq!(parse(""), Choice::Builtin);
    }

    #[cfg(unix)]
    #[test]
    fn edits_through_an_external_command() {
        let c = parse("sh -c 'printf \"print(2)\\n\" > \"$0\"' $file");
        assert_eq!(edit_text(&c, "Main", "server", "print(1)\n").unwrap(), "print(2)\n");
        assert!(edit_text(&parse("false"), "Main", "server", "x").is_err());
    }
}
