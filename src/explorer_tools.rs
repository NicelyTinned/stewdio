//! The popup form of every tool in the menus, and the command line each one runs.
use crate::form::{Field, Form};
use crate::project::Project;

#[derive(Clone, Copy)]
pub enum Tool {
    Settings,
    Compile,
    Validate,
    Open,
    Upload,
    Publish,
    Pull,
    Diff,
    Info,
    AddPackage,
    ImportModel,
    AddIngredient,
    Install,
    Update,
    ApiUpdate,
    Login,
    Doctor,
}

const SETTING_ACTIONS: [&str; 4] = ["list", "get", "set", "unset"];

impl Tool {
    /// `selected`: path of the instance selected in the tree.
    pub fn form(self, project: &Project, selected: &str) -> Form {
        let new = |title: &str, note: &str, ok: &str, fields: Vec<Field>| Form::new(title, note, ok, fields);
        match self {
            Tool::Settings => new("Project settings", "Project.toml. Key and value are only used by get / set / unset.", "Run", vec![
                Field::choice("Action", SETTING_ACTIONS.map(String::from).to_vec(), "list"),
                Field::text("Key", ""),
                Field::text("Value", ""),
            ]),
            Tool::Compile => new("Compile", "Leave Output empty for the default file.", "Compile", vec![
                Field::text("Output", ""),
                Field::choice("Format", vec!["auto".into(), "binary".into(), "xml".into()], "auto"),
                Field::toggle("Release checks", false),
                Field::toggle("Verbose", false),
                Field::toggle("Upload new assets", true),
            ]),
            Tool::Validate => new("Validate", "", "Validate", vec![Field::toggle("Strict", false), Field::toggle("Verbose", false)]),
            Tool::Open => new("Open in Studio", "Compile and open the result with the default program.", "Open", Vec::new()),
            Tool::Upload | Tool::Publish => {
                let r = &project.file.roblox;
                let id = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_default();
                new("Upload to Roblox", "This uploads as soon as you press Upload. Publish makes the version live for players.", "Upload", vec![
                    Field::text("Universe ID", id(r.universe_id)),
                    Field::text("Place ID", id(r.place_id)),
                    Field::toggle("Publish (go live)", matches!(self, Tool::Publish)),
                    Field::toggle("Keep snapshot", true),
                ])
            }
            Tool::Pull => new("Pull from Roblox", "Replaces this project's instances with the place on Roblox. Old files go to .stewdio/backup.", "Replace", vec![
                Field::text("Version (empty = latest)", ""),
            ]),
            Tool::Diff => new("Diff with live place", "", "Compare", Vec::new()),
            Tool::Info => new("Project info", "", "Show", Vec::new()),
            Tool::AddPackage => new("Add package", "From the Wally registry, as scope/name.", "Add", vec![
                Field::text("Package", ""),
                Field::choice("Realm", vec!["shared".into(), "server".into(), "dev".into()], "shared"),
                Field::text("Alias (optional)", ""),
            ]),
            Tool::ImportModel => new(
                "Import model",
                ".rbxm / .rbxmx are inserted directly. .fbx / .glb / .gltf / .obj are uploaded to your Roblox account first.",
                "Import",
                vec![
                    Field::text("File path", ""),
                    Field::text("Into (path or $id)", if selected.is_empty() && !project.is_model() { "Workspace" } else { selected }),
                    Field::toggle("As StarterCharacter", false),
                    Field::toggle("Rigged → Character", true),
                ],
            ),
            Tool::AddIngredient => new("Add ingredient", "Copies a file into ingredients/. It uploads when you compile.", "Add", vec![
                Field::text("File path", ""),
                Field::text("Folder (optional)", ""),
                Field::toggle("Replace existing", false),
                Field::toggle("Upload now", false),
            ]),
            Tool::Install => new("Install packages", "", "Install", vec![Field::toggle("Locked", false)]),
            Tool::Update => new("Update packages", "Leave empty to update everything.", "Update", vec![Field::text("Package name", "")]),
            Tool::ApiUpdate => new("Update API data", "Downloads the Roblox API database.", "Download", vec![Field::text("URL (optional)", "")]),
            Tool::Login => new("Log in", "The next window asks for your Open Cloud API key; it is shown as ****.", "Continue", Vec::new()),
            Tool::Doctor => new("Doctor", "Check curl, API data, credentials and the project.", "Check", Vec::new()),
        }
    }

    pub fn args(self, f: &Form) -> Result<Vec<String>, String> {
        fn words(list: &[&str]) -> Vec<String> {
            list.iter().map(|s| s.to_string()).collect()
        }
        // file paths are often pasted or dragged in with quotes
        let path = |i: usize| f.get(i).trim().trim_matches(|c| c == '"' || c == '\'').to_string();
        let value = |i: usize| f.get(i).trim().to_string();
        let flag = |a: &mut Vec<String>, on: bool, name: &str| {
            if on {
                a.push(name.to_string());
            }
        };
        let option = |a: &mut Vec<String>, v: String, name: &str| {
            if !v.is_empty() {
                a.push(format!("{name}={v}"));
            }
        };
        let need = |v: String, what: &str| if v.is_empty() { Err(format!("{what} is required")) } else { Ok(v) };
        Ok(match self {
            Tool::Settings => {
                let action = value(0);
                let mut a = words(&["settings", &action]);
                if action != "list" {
                    a.push(need(value(1), "Key")?);
                }
                if action == "set" {
                    a.push(need(value(2), "Value")?);
                }
                a
            }
            Tool::Compile => {
                let mut a = words(&["compile"]);
                option(&mut a, path(0), "--output");
                flag(&mut a, value(1) == "binary", "--binary");
                flag(&mut a, value(1) == "xml", "--xml");
                flag(&mut a, f.on(2), "--release");
                flag(&mut a, f.on(3), "--verbose");
                flag(&mut a, !f.on(4), "--no-upload");
                a
            }
            Tool::Validate => {
                let mut a = words(&["validate"]);
                flag(&mut a, f.on(0), "--strict");
                flag(&mut a, f.on(1), "--verbose");
                a
            }
            Tool::Open => words(&["open"]),
            Tool::Upload | Tool::Publish => {
                let mut a = words(&["upload", "--force"]);
                for (i, name) in [(0, "--universe"), (1, "--place")] {
                    let v = value(i);
                    if need(v.clone(), name)?.parse::<u64>().is_err() {
                        return Err(format!("{name} must be a number"));
                    }
                    option(&mut a, v, name);
                }
                flag(&mut a, f.on(2), "--publish");
                flag(&mut a, !f.on(3), "--no-history");
                a
            }
            Tool::Pull => {
                let mut a = words(&["pull", "--force"]);
                option(&mut a, value(0), "--version");
                a
            }
            Tool::Diff => words(&["diff"]),
            Tool::Info => words(&["info"]),
            Tool::AddPackage => {
                let mut a = words(&["stewally", "add"]);
                a.push(need(value(0), "Package")?);
                flag(&mut a, value(1) == "server", "--server");
                flag(&mut a, value(1) == "dev", "--dev");
                option(&mut a, value(2), "--as");
                a
            }
            Tool::ImportModel => {
                let mut a = words(&["import"]);
                option(&mut a, if f.on(2) { String::new() } else { value(1) }, "--into");
                flag(&mut a, f.on(2), "--starter-character");
                flag(&mut a, !f.on(3), "--no-character");
                a.push("--".into());
                a.push(need(path(0), "File path")?);
                a
            }
            Tool::AddIngredient => {
                let file = need(path(0), "File path")?;
                let mut a = words(&["ingredients", "import"]);
                option(&mut a, value(1), "--to");
                flag(&mut a, f.on(2), "--force");
                if f.on(3) {
                    if !value(1).is_empty() || f.on(2) {
                        return Err("Upload now cannot be combined with Folder or Replace".into());
                    }
                    a = words(&["ingredients", "upload"]);
                }
                a.push("--".into());
                a.push(file);
                a
            }
            Tool::Install => {
                let mut a = words(&["stewally", "install"]);
                flag(&mut a, f.on(0), "--locked");
                a
            }
            Tool::Update => {
                let mut a = words(&["stewally", "update"]);
                if !value(0).is_empty() {
                    a.push(value(0));
                }
                a
            }
            Tool::ApiUpdate => {
                let mut a = words(&["api", "update"]);
                option(&mut a, value(0), "--url");
                a
            }
            Tool::Login => words(&["auth", "login"]),
            Tool::Doctor => words(&["doctor"]),
        })
    }
}
