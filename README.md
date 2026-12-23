# Stewdio v0.8

A standalone Roblox place file toolkit: **decompile → edit → compile → upload**, no Roblox Studio required.

## Commands

| Command | What it does |
|---|---|
| `from <universe> <place>` | Create a project by downloading a place from Roblox |
| `pull` | Replace the project's instances with the latest copy of its place |
| `new`, `init` | Create / initialize a place or `--model` project |
| `decompile <file>` | `.rbxl`, `.rbxlx`, `.rbxm`, `.rbxmx` → project directory |
| `compile` | Project → `.rbxl` / `.rbxlx` (places) or `.rbxm` / `.rbxmx` (models) |
| `explorer` | Terminal UI: instance tree, properties and a script editor |
| `watch` | Rebuild automatically when files change |
| `validate`, `info`, `doctor` | Checks and information |
| `api update` / `api status` | Download / inspect the Roblox API database |
| `settings` | Edit `Project.toml` from the CLI (`list`, `get`, `set`, `unset`, `edit`, or interactive) |
| `config` | Global settings |
| `auth` | `login`, `logout`, `status`, `list`, `use <profile>` |
| `upload` / `push` | Upload a place with Open Cloud (saved by default, `--publish` to go live) |
| `revert` | Re-upload an earlier snapshot as a new version |
| `diff` | Show how this project differs from the latest downloadable copy of its place |
| `diff <a> <b>` | Compare two place/model files or project directories |
| `tree`, `find <text>` | Print the hierarchy / search names, scripts and property values |
| `open` | Compile and open the result in Roblox Studio (default program) |
| `assets` | Manage `assets/`: `status`, `list`, `sync`, `forget` |
| `rojo export` / `rojo import` | Convert between Stewdio and Rojo projects |
| `serve [rojo project]` | Live sync to Studio through the Rojo plugin |
| `edit <script>` | Open one script in your editor |
| `clean`, `completions <shell>` | Remove build output / shell completions |

## Project layout

    my-game/
    ├── Project.toml
    ├── Assets.toml            # asset ids written by Stewdio (commit it)
    ├── assets/                # files you reference as file://name.png
    ├── Workspace/             # one folder per instance, each with Instance.data.hjson
    └── ServerScriptService/
        ├── Main.server.lua            # a script is a file ...
        ├── Main.server.data.hjson     # ... with its metadata
        └── Main/                      # ... and an optional folder holding its children
            └── Config.module.lua

Scripts can have children like any other instance: put them in a folder with the script's name next to the script
file (`Main.server.lua` + `Main/`). The older layout (a folder with `init.server.lua`) still loads.

## Assets

Put files in `assets/` and refer to them as `file://<path inside assets/>` from scripts and instance properties:

    local icon = "file://ui/sprite.png"       -- assets/ui/sprite.png
    Image: file://ui/sprite.png               -- in Instance.data.hjson

On `compile` (and `upload`, `watch`) Stewdio finds every reference, uploads new or changed files with the Open Cloud
Assets API using your API key, records the result in `Assets.toml`, and rewrites the references to
`rbxassetid://<id>` in the compiled file (your sources keep `file://`). Unchanged files are never uploaded twice.

- API key permissions: **asset:read** and **asset:write** (Assets API), plus **legacy-asset:manage** for the Decal → Image conversion. Uploads are owned by the key's owner, or set
  `assets.creator_user_id` / `assets.creator_group_id` with `stewdio settings set`.
- Supported: png, jpg, bmp, tga (uploaded as Decals), mp3, ogg (Audio), fbx (Model), mp4, mov (Video).
- `stewdio assets status|list|sync [--all] [--force]|forget <path>`; `compile --no-upload` fails instead of uploading,
  `compile --no-assets` leaves `file://` untouched. `validate` reports references to missing files.
- Images are uploaded as Decals, but `rbxassetid://` needs the **Image** id behind the Decal. Stewdio converts it
  automatically: after an upload it downloads the Decal through the asset delivery API, reads the image id out of it and
  stores that as `id` (the original in `decal_id`). This needs the `legacy-asset:manage` permission on the key; if the
  lookup fails Stewdio warns and uses the Decal id, and retries on the next compile. Entries from earlier versions are
  converted the same way.
- Changed images become new assets with new ids (Roblox cannot overwrite decals); Roblox moderation can reject uploads.

## Live sync with the Rojo plugin

    stewdio serve                      # the current Stewdio project (or ./default.project.json)
    stewdio serve path/to/rojo-project # a Rojo project; no conversion needed

Then press **Connect** in the Rojo Studio plugin. This needs **plugin 7.7 or newer** (protocol 5); Rojo itself does not
need to be installed. Saved files are pushed to Studio. With the plugin's two-way sync on, edits to **existing script
sources** are written back; property, name, new-instance and delete changes from Studio are not. `--read-only` turns
write-back off.

- By default, connecting never deletes Studio instances that are missing from the project. `--delete-unknown` mirrors the
  project exactly (review the plugin's confirmation first). Files deleted *while connected* are removed either way.
- `file://` references are sent with the ids already in `Assets.toml` (nothing is uploaded; run `assets sync` first).
- Rojo projects: `servePort`, `serveAddress` (loopback only), `placeId`, `gameId`, `servePlaceIds`, `blockedPlaceIds`
  and `globIgnorePaths` are honored.
- Not served: attributes, and values Stewdio does not interpret. A file with a parse error pauses syncing until fixed.
- The server listens on `127.0.0.1:34872` and has no password. Only use `--address` on a network you trust.

## Script editor

    stewdio config set editor.command 'nvim $file'          # quote it, or your shell expands $file
    stewdio config set editor.command 'code --wait $file'
    stewdio config set editor.command system                # the OS default program
    stewdio config set editor.command builtin               # default

`--editor` (on `explorer`, `edit`, `serve`) and `STEWDIO_EDITOR` override it. The command runs directly, not through a
shell. It is deliberately **not** read from `Project.toml`, so a downloaded project cannot run programs. The explorer
edits a temporary copy and takes the result when the editor exits (GUI editors that return at once: press Enter when
done); Ctrl+S in the explorer then saves the project. `edit` and the plugin's "open scripts externally" edit the real file.

## Rojo conversion

    stewdio rojo export [--output DIR] [--resolve-assets]   # Stewdio project -> default.project.json + src/
    stewdio rojo import <dir | file.project.json>           # Rojo project -> Stewdio project

Export writes scripts as `.server.lua` / `.client.lua` / `.lua` (with `init.*` for scripts that have children), folders as
directories, and every other instance as a `.model.json`. Import understands `$className`, `$path`, `$properties`,
`init.*` files, `.meta.json`, `.model.json`, `.rbxm(x)` and `.txt`; run `stewdio api update` first so enum names and other
loosely written Rojo values get their proper types. Nested project files and `.json`/`.toml` data files
(as ModuleScripts) are imported. Not converted: attributes, Ref properties, `.csv` files; `export` also drops tags.

## Metadata format

`Instance.data.hjson` files are real [HJSON](https://hjson.github.io): unquoted keys, quoteless strings, no commas,
`#` comments. Hand-written JSON-style files (quoted keys, commas) still load.

    # Stewdio instance metadata (HJSON)
    {
      $className: Part
      $name: Baseplate
      $id: instance-002
      Properties: {
        Anchored: true
        size: {
          $type: Vector3
          X: 512
          Y: 1
          Z: 512
        }
      }
      Attributes: {}
      Tags: []
    }

## Downloading a place (`from` / `pull`)

    stewdio auth login                  # key needs the "legacy-asset:manage" permission
    stewdio from 123456789 987654321    # <universe_id> <place_id>
    cd my-place && stewdio explorer
    stewdio pull                        # later: refresh from Roblox (old files go to .stewdio/backup)

`from` asks Roblox's asset delivery API for the place file, converts it into a project (universe and place IDs are
written to `Project.toml`, so `upload` works immediately) and keeps the download as a baseline snapshot for `revert`.
Options: `--name`, `--path`, `--version <n>`, `--no-scripts`, `--profile`. The place must belong to the API key's owner.

## Explorer

`stewdio explorer` opens the project in a split terminal view: the **instance tree** on top and the **properties** of
the selected instance below. Rows are indented by depth; `▸` marks a closed instance with children and `▾` an open one.

| Key | Action |
|---|---|
| Up / Down, PgUp / PgDn | Move |
| Right / Left | Open / close (or jump to the parent) |
| Space / Enter | Action menu: **Edit, Rename, Cut, Copy, Paste, Add, Insert child, Delete** |
| `a` | **Add** a new instance as the sibling directly below the selected one |
| `i` | Insert a child |
| `e` `r` `c` `x` `d` | Edit, rename, copy, cut, delete shortcuts |
| Ctrl+P | Paste the copied/cut instances into the selected parent |
| Tab | Switch between the explorer and the properties tab |
| Ctrl+S / Ctrl+Z | Save the project to disk / undo |
| `/` then `n` | Find instance by name / next match |
| `*` / `-` | Expand all / collapse all |
| `q` | Quit (asks about unsaved changes) |

**Edit** on a Script, LocalScript or ModuleScript opens a full-screen script editor (Luau syntax highlighting, block
balance diagnostics, auto-indent, find, undo). **Ctrl+X exits** the editor; Ctrl+S applies without leaving. **Edit** on any
other instance moves to the properties tab. The **properties tab lists every savable property of the class** (grouped by category, like Studio). Properties you have
not set show their default value in grey; Enter on one creates it with the value you type (enum names such as `Wood` are
accepted), `r` / Delete resets a set property back to its default. This needs `stewdio api update`; without the data only
the properties that are set are listed. Defaults come from the dump when it has them, plus a small built-in table.
Ctrl+D duplicates the selected instance. The mouse works too (click rows and menu items,
scroll wheel). Saving moves the old instance folders to `.stewdio/backup/` first (the newest 5 are kept).

## Compression

Binary places and models (`.rbxl` / `.rbxm`) store their chunks compressed. Stewdio **reads both LZ4 and Zstandard**
chunks (detected per chunk by the Zstd magic number) and decompresses them transparently. For **writing**, set
`compiler.compression` (Project.toml or `stewdio config`): `automatic` (LZ4 when it helps, the default), `enabled`
(always LZ4), `disabled`, or `zstd` (Zstandard when it helps). LZ4 stays the default because every Studio version can
read it; switch to `zstd` if you specifically want Zstd output. XML files are never compressed. Zstd uses the pure-Rust
`ruzstd` crate, so it works on every build target.

## Troubleshooting binary files

`stewdio chunks <file.rbxl>` prints the header and every chunk (sizes, how it is compressed, the first bytes) and tells
you which chunk cannot be decompressed. When `from` or `pull` cannot convert a download, the file is kept as
`stewdio-failed-<place id>.rbxl` in the current directory so you can run `chunks` on it.

## Output format

The **file extension decides the format** (`--output game.rbxlx` is always XML); `--xml` / `--binary` override the
default, and a conflict is an error. Every compile re-reads what it wrote and checks the instance count, and `upload`
refuses a file whose contents do not match its extension.

## Autofill and validation (Roblox API database)

Run `stewdio api update`. It downloads the current API dump from the
[Roblox-Client-Tracker](https://github.com/MaximumADHD/Roblox-Client-Tracker) repository and caches a compact index.
`compile`, `validate`, `info`, `doctor` and the explorer then nudge you when the data is older than `api.max_age_days`
(default 30) or missing. With the data installed, compiling checks class/property names ("did you mean...?") and
coerces loosely written values (enum names, integers → floats, `[r,g,b]`, `"#rrggbb"`, ids → Refs).
`compiler.autofill = "defaults"` additionally writes default values when the dump provides them.

## Upload and revert

    stewdio auth login          # Open Cloud API key (OS credential store; STEWDIO_API_KEY overrides)
    stewdio upload              # confirm, upload as a *Saved* version
    stewdio upload --publish    # publish instead
    stewdio revert --list       # local upload history
    stewdio revert              # pick an earlier upload and re-upload it as a new version

Open Cloud cannot list or roll back server-side place versions, so `revert` uses snapshots Stewdio keeps in
`.stewdio/history/` whenever it uploads (newest 20). Roblox records a revert as a new version.

## Other

- Settings precedence: CLI > Project.toml > global config > defaults.
- `.stewdioignore` supports `*`, `?`, `**`, trailing `/`, leading `/` and `!` negation.
- Network features use the system `curl`; `stewdio doctor` checks for it.

## Known limitations

- Binary-format property types not interpreted (Font, UniqueId, OptionalCFrame, SecurityCapabilities) are skipped with a warning.
- Binary strings are typed by property name; SharedString keys use a Stewdio hash instead of MD5.
- Attributes are kept as a raw `AttributesSerialize` BinaryString.
- The script editor has no text selection or LSP (highlighting + block diagnostics only).
- Only places can be uploaded.

## Build

    cargo build --release
    cargo test

Exit codes: 0 success · 1 general · 2 arguments · 3 invalid project · 4 parsing · 5 compilation ·
6 authentication · 7 upload · 8 unsupported format
