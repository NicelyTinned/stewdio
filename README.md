# Stewdio v0.13

A standalone Roblox place file toolkit: **decompile → edit → compile → upload**, no Roblox Studio required.

## Universes (new in 0.13)

```
My Game/
  Project.toml            universe settings and the list of places
  StewdioPackages/
    Shared/               -> ReplicatedStorage/StewdioPackages in every place
    Server/               -> ServerScriptService/StewdioPackages in every place
  ingredients/            shared by all places
  My Game/                the start place (named like the universe)
  Lobby/
```

```toml
[universe]
name = "My Game"
start = "My Game"
universe_id = 123

[places."My Game"]
place_id = 456

[places.Lobby]
place_id = 789

# optional: StarterPlayer values applied to every place at compile time
[character]
CharacterWalkSpeed = 20

# optional: universe avatar settings, sent with `universe avatar apply`
[avatar]
type = "r15"              # r6 | r15 | choice
[avatar.min_scales]
height = 0.9              # height width head depth proportion body_type
```

### Migrating an old project

```
cd "My Game"
stewdio migrate --dry-run     # show the moves and the new Project.toml
stewdio migrate               # then do it
```

Instance folders, Wally files, `build/` and `.stewdio/` move into `My Game/My Game/`. Your old `Project.toml` is kept in `My Game/My Game/.stewdio/`. Commit first.

### Commands

```
stewdio universe new "My Game" --place Lobby
stewdio universe add-place Arena --id 1011
stewdio universe package Util            # --server for server-only
stewdio universe list
stewdio universe push [--publish]        # compile and upload every place from its folder
stewdio universe sync [--publish]        # update only StewdioPackages in the places on Roblox
stewdio universe avatar set type r15
stewdio universe avatar apply
stewdio --in Lobby compile               # any command, for a chosen place
```

Commands act on the place folder you are in, or the start place at the universe root.

### Package syncing

`stewdio push` from a place uploads it, and if the packages changed, offers to update the other places (`--sync` does it without asking, `--no-sync` skips; `--force` alone skips). Syncing downloads each place, replaces only the `StewdioPackages` folders and uploads it again, so Studio work elsewhere in that place is kept.

- Close or reload those places in Studio first, or an open session may overwrite the sync.
- `--publish` publishes that place's latest saved version, including unpublished Studio work.
- A place whose file cannot be rewritten without loss is refused (`universe sync --allow-lossy` overrides). The pre-sync copy is kept for `stewdio --in <place> revert`.
- `pull` never overwrites your local packages.
- `universe push`, unlike `sync`, replaces each place with its local folder.

### Avatar settings and your cookie

Roblox only offers these through a cookie-authenticated legacy API, not API keys. `avatar apply` and `avatar show --remote` read `STEWDIO_ROBLOSECURITY`. That cookie grants full access to your account: never commit or share it. Stewdio does not store it.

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
| `ingredients import/upload/list/sync/forget` | Manage images, audio, models and video in `ingredients/` |
| `stewally ...` | Wally-compatible package manager |
| `rojo export` / `rojo import` | Convert between Stewdio and Rojo projects |
| `serve [rojo project]` | Live sync to Studio through the Rojo plugin |
| `edit <script>` | Open one script in your editor |
| `clean`, `completions <shell>` | Remove build output / shell completions |

## Project layout

    my-game/
    ├── Project.toml
    ├── Ingredients.toml            # asset ids written by Stewdio (commit it)
    ├── ingredients/                # files you reference as file://name.png
    ├── Workspace/             # one folder per instance, each with Instance.data.hjson
    └── ServerScriptService/
        ├── Main.server.lua            # a script is a file ...
        ├── Main.server.data.hjson     # ... with its metadata
        └── Main/                      # ... and an optional folder holding its children
            └── Config.module.lua

Scripts can have children like any other instance: put them in a folder with the script's name next to the script
file (`Main.server.lua` + `Main/`). The older layout (a folder with `init.server.lua`) still loads.

## Ingredients in your game

Put files in `ingredients/` and refer to them as `file://<path inside ingredients/>` from scripts and instance properties:

    local icon = "file://ui/sprite.png"       -- ingredients/ui/sprite.png
    Image: file://ui/sprite.png               -- in Instance.data.hjson

On `compile` (and `upload`, `watch`) Stewdio finds every reference, uploads new or changed files with the Open Cloud
Assets API using your API key, records the result in `Ingredients.toml`, and rewrites the references to
`rbxassetid://<id>` in the compiled file (your sources keep `file://`). Unchanged files are never uploaded twice.

- API key permissions: **asset:read** and **asset:write** (Assets API), plus **legacy-asset:manage** for the Decal → Image conversion. Uploads are owned by the key's owner, or set
  `ingredients.creator_user_id` / `ingredients.creator_group_id` with `stewdio settings set`.
- Supported: png, jpg, bmp, tga (uploaded as Decals), mp3, ogg, wav, flac (Audio), fbx, gltf, glb, rbxm, rbxmx (Model),
  `*.anim.rbxm(x)` (Animation), mp4, mov (Video). Roblox accepts up to 20 MB per file.
- `stewdio ingredients status|list|sync [--all] [--force]|forget <path>`; `compile --no-upload` fails instead of uploading,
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
- `file://` references are sent with the ids already in `Ingredients.toml` (nothing is uploaded; run `ingredients sync` first).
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

## Ingredients (formerly Assets)

    stewdio ingredients import                  # file picker (asks for a path if there is none)
    stewdio ingredients import a.png --to ui
    stewdio ingredients upload ui/a.png         # upload just this one
    stewdio ingredients list

Old projects keep working; `assets/`, `Assets.toml` and `[assets]` are renamed the first time you run
`ingredients` or `settings`. `stewdio assets` still works.

## Stewally

    stewdio stewally add evaera/promise          # --server, --dev, --as Name
    stewdio stewally install                     # --locked fails if wally.lock would change (CI)
    stewdio stewally update                      # or update <Name>; also remove <Name>, list, search <text>
    stewdio stewally package --list              # also manifest-to-json
    stewdio stewally alias                       # then just `stewally add ...`

Reads `wally.toml` and uses the Wally registry. Rojo packages are converted to Stewdio files; Stewdio projects are
copied as they are. `MyLib = { path = "../mylib" }` installs a local folder (Stewally only; Wally will not read it).
Like Wally, packages are installed into separate folders at the project root: `Packages/` (shared), `ServerPackages/`
and `DevPackages/`. Each is replaced on install. In a place project they appear in the game at these paths, which you
can change (model projects have no services, so there the setting is the folder itself):

    stewdio settings set stewally.shared ReplicatedStorage/Packages             # default
    stewdio settings set stewally.server ServerScriptService/ServerPackages     # default
    stewdio settings set stewally.dev ReplicatedStorage/DevPackages             # default

Packages installed by 0.10 or older move to the root folders on the next `install`.

### Publishing

    stewdio stewally login                                   # GitHub code; same login as `wally login`
    stewdio stewally publish --path ReplicatedStorage/MyLib --dry-run
    stewdio stewally publish --path ReplicatedStorage/MyLib

Set `name = "your-github-username/my-lib"` in `wally.toml` first. The ModuleScript (with its children) is converted to
a Rojo package, checked to convert back unchanged, and uploaded after you confirm. Published versions cannot be
replaced. Inside a package, require dependencies as `script.Parent.Name`, as with Wally. `--path` can be left out for a
model project with one root, or saved with `stewdio settings set stewally.package <path>`.

Not supported: private-registry reads and fallback registries.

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

    stewdio explorer

Two panes (stacked on narrow terminals) with a highlighted source preview for scripts. The top bar (click it, or press
`m` / `F10`) has File, Edit, View, Project, Tools and Help menus. Project and Tools run commands such as compile,
upload and pull without closing the explorer (unsaved changes are saved first, after asking), and Tools > Run command
takes any other one. Output appears in a window inside the explorer, with a line for answering prompts; `Ctrl+C` stops
the command (this is how you end `serve` or `watch`). `/` filters live (`:Part` by
class), `Ctrl+K` opens the command palette, `?` lists every key. Enter opens a script or expands, Space or right-click
opens the actions menu, double-click opens. `Ctrl+Z`/`Ctrl+Y` undo and redo, `F5` reloads from disk, and saving asks
before overwriting files that changed outside the explorer. Expanded folders and the selection are remembered.

| Key | Action |
|---|---|
| `?` / `Ctrl+K` | Help / command palette |
| `m` / `F10` | Top bar menus |
| Arrows or `h j k l` | Move, collapse, expand |
| `Enter` / `Space` | Open script or expand / actions menu |
| `e` `r` `i` `a` | Edit, rename, insert child, add sibling |
| `c` `x` `Ctrl+P` | Copy, cut, paste |
| `d` / `Ctrl+D` | Delete / duplicate |
| `/` then `n` | Live filter / next match |
| `*` / `-` | Expand all / collapse all |
| `Tab` | Switch between tree and properties |
| `Ctrl+S` `Ctrl+Z` `Ctrl+Y` | Save, undo, redo |

The built-in script editor has Luau highlighting (including `const`, `export`, `type` and interpolated strings), autocomplete
(`Tab` accepts), block closing on Enter, bracket pairing, selection, clipboard, comment toggle, find and replace, go to
line, undo/redo and block-balance diagnostics (`F1` lists the keys); `Ctrl+X` exits
and `Ctrl+S` applies without leaving. The properties pane lists every savable property of the class, grouped by category.
Unset ones show their default in grey; Enter sets one (enum names such as `Wood` work) and `r` / Delete resets it. This
needs `stewdio api update`; without it only set properties are listed. Saving moves the old instance folders to
`.stewdio/backup/` first (the newest 5 are kept).

## Editing properties and using tools

Enter on a property opens a popup made for its type: a colour picker, a list for enums and references, separate boxes
for vectors, UDim2 and CFrame (rotation in degrees), keypoint rows for sequences. Asset properties take an id, an
existing ingredient, or a file path (the file is copied into `ingredients/`). Tools and Project menu entries open a form
first, then run in a popup window. In popups: Tab moves, Ctrl+S accepts, Esc cancels. The colour picker needs a
true-colour terminal to show exact shades (typing a hex code works everywhere).

## Importing models

    stewdio import chair.rbxm --into Workspace/Props
    stewdio import hero.fbx --starter-character

`.rbxm` / `.rbxmx` are inserted as they are. `.fbx`, `.glb`, `.gltf` (self-contained) and `.obj` are uploaded as Model
assets and downloaded back, so this needs an API key with asset:read, asset:write and legacy-asset:manage. OBJ is
converted to GLB first (no materials). A rigged model becomes a Character (HumanoidRootPart, Motor6D joints, Humanoid);
`--no-character` turns that off. Check skinned meshes in Studio: if Roblox returns no bones, the mesh will not animate.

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

- UniqueId, SecurityCapabilities and new-style Content values are kept when `universe sync` rewrites a place, but are not stored in project files. Content that references objects, and unknown types, are skipped with a warning.
- Binary strings are typed by property name; SharedString keys use a Stewdio hash instead of MD5.
- Attributes are kept as a raw `AttributesSerialize` BinaryString.
- The script editor has no text selection or LSP (highlighting + block diagnostics only).
- Only places can be uploaded.

## Build

    cargo build --release
    cargo test

Exit codes: 0 success · 1 general · 2 arguments · 3 invalid project · 4 parsing · 5 compilation ·
6 authentication · 7 upload · 8 unsupported format

## Converting and importing

    stewdio convert Place.rbxl                 # -> Place.rbxlx (no project needed)
    stewdio convert Model.rbxmx Model.rbxm
    stewdio import 123456789 --into Workspace  # a model asset id, rbxassetid:// or Creator Store link

Asset downloads need the `legacy-asset:manage` key permission.

Binary files now keep `Content`, `UniqueId` and `SecurityCapabilities` values in projects and XML.
Projects decompiled with an older build need a fresh `pull` or `decompile` to get them back.
