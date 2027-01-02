//! `stewdio import`: bring a Roblox model or a 3D model file into the project as instances.
//! 3D files are uploaded as Model assets and downloaded back, so Roblox builds the MeshParts.
use clap::Args;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::error::*;
use crate::explorer::{apply_map, collect_map, max_numeric_id};
use crate::model::*;
use crate::project::Project;
use crate::{auth, commands, fsproj, ingredients, remote, ui, util};

#[derive(Args)]
pub struct ImportArgs {
    /// Model file (.rbxm, .rbxmx, .fbx, .glb, .gltf, .obj), or a Roblox model asset: 123, rbxassetid://123 or a Creator Store link
    pub file: PathBuf,
    /// Parent for the model: an $id or a path such as Workspace/Props (default: Workspace)
    #[arg(long)]
    pub into: Option<String>,
    /// Put a rigged model in StarterPlayer as StarterCharacter
    #[arg(long)]
    pub starter_character: bool,
    /// Keep a rigged model as it is instead of turning it into a character
    #[arg(long)]
    pub no_character: bool,
    /// Authentication profile to use (3D files and asset ids)
    #[arg(long)]
    pub profile: Option<String>,
}

fn err(msg: impl Into<String>) -> CliError {
    CliError::new(GENERAL, msg)
}

/// The asset id, if `arg` names a Roblox asset and not a file.
fn asset_id(arg: &str) -> Option<u64> {
    let digits = |s: &str| {
        let d: String = s.chars().take_while(char::is_ascii_digit).collect();
        d.parse::<u64>().ok().filter(|n| *n > 0)
    };
    if let Some(rest) = arg.strip_prefix("rbxassetid://") {
        return digits(rest);
    }
    if arg.contains("roblox.com/") {
        return ["/asset/", "/library/", "/models/", "?id="].iter().find_map(|k| arg.split_once(k).and_then(|(_, r)| digits(r)));
    }
    if arg.chars().all(|c| c.is_ascii_digit()) {
        return digits(arg);
    }
    None
}

fn contains(data: &[u8], needle: &[u8]) -> bool {
    data.windows(needle.len()).any(|w| w == needle)
}

/// The JSON chunk of a .glb, or the whole .gltf.
fn gltf_json(data: &[u8]) -> Option<crate::hjson::Value> {
    let json = if data.starts_with(b"glTF") {
        let len = u32::from_le_bytes(data.get(12..16)?.try_into().ok()?) as usize;
        data.get(20..20usize.checked_add(len)?)?
    } else {
        data
    };
    crate::hjson::parse(&String::from_utf8_lossy(json)).ok()
}

/// Does the source file carry a skeleton?
fn file_is_rigged(ext: &str, data: &[u8]) -> bool {
    match ext {
        "glb" | "gltf" => gltf_json(data).is_some_and(|v| matches!(v.get("skins"), Some(crate::hjson::Value::Array(a)) if !a.is_empty())),
        "fbx" => contains(data, b"Deformer") && contains(data, b"Cluster"),
        _ => false,
    }
}

fn has_class(i: &Instance, classes: &[&str]) -> bool {
    classes.contains(&i.class.as_str()) || i.children.iter().any(|c| has_class(c, classes))
}

/// Wavefront OBJ (geometry, normals, UVs; materials are not carried over) to a binary glTF.
fn obj_to_glb(src: &str) -> Result<Vec<u8>, String> {
    let (mut pos, mut uv, mut nor) = (Vec::<Vec<f32>>::new(), Vec::<Vec<f32>>::new(), Vec::<Vec<f32>>::new());
    // one vertex per face corner keeps the converter simple and exact
    let (mut p, mut t, mut n) = (Vec::<f32>::new(), Vec::<f32>::new(), Vec::<f32>::new());
    for (line_no, line) in src.lines().enumerate() {
        let bad = || format!("OBJ line {}: cannot read '{}'", line_no + 1, line.trim());
        let mut it = line.split_whitespace();
        let tag = it.next().unwrap_or("");
        match tag {
            "v" | "vt" | "vn" => {
                let v: Vec<f32> = it.map(|x| x.parse().map_err(|_| bad())).collect::<Result<_, _>>()?;
                if v.len() < if tag == "vt" { 2 } else { 3 } {
                    return Err(bad());
                }
                match tag {
                    "v" => pos.push(v),
                    "vt" => uv.push(v),
                    _ => nor.push(v),
                }
            }
            "f" => {
                let mut corners = Vec::new();
                for c in it {
                    let mut ix = c.split('/');
                    let get = |s: Option<&str>, list: &[Vec<f32>]| -> Option<Vec<f32>> {
                        let i: i64 = s?.parse().ok()?;
                        let i = if i < 0 { list.len() as i64 + i } else { i - 1 };
                        list.get(usize::try_from(i).ok()?).cloned()
                    };
                    let v = get(ix.next(), &pos).ok_or_else(bad)?;
                    corners.push((v, get(ix.next(), &uv), get(ix.next(), &nor)));
                }
                if corners.len() < 3 {
                    return Err(bad());
                }
                for k in 1..corners.len() - 1 {
                    let tri = [&corners[0], &corners[k], &corners[k + 1]];
                    let (a, b, c) = (&tri[0].0, &tri[1].0, &tri[2].0);
                    let (u, w): (Vec<f32>, Vec<f32>) = ((0..3).map(|i| b[i] - a[i]).collect(), (0..3).map(|i| c[i] - a[i]).collect());
                    let mut face = [u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0]];
                    let len = face.iter().map(|x| x * x).sum::<f32>().sqrt();
                    face = if len > 0.0 { face.map(|x| x / len) } else { [0.0, 1.0, 0.0] };
                    for (v, tc, vn) in tri {
                        p.extend_from_slice(&v[..3]);
                        match tc {
                            Some(x) => t.extend([x[0], 1.0 - x[1]]),
                            None => t.extend([0.0, 0.0]),
                        }
                        match vn {
                            Some(x) => n.extend_from_slice(&x[..3]),
                            None => n.extend(face),
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let count = p.len() / 3;
    if count == 0 {
        return Err("the OBJ file has no faces".into());
    }
    let mut min = [f32::MAX; 3];
    let mut max = [f32::MIN; 3];
    for v in p.chunks(3) {
        for i in 0..3 {
            min[i] = min[i].min(v[i]);
            max[i] = max[i].max(v[i]);
        }
    }
    let bin: Vec<u8> = p.iter().chain(&n).chain(&t).flat_map(|x| x.to_le_bytes()).collect();
    let (pl, tl) = (p.len() * 4, t.len() * 4);
    let mut json = format!(
        concat!(
            r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],"#,
            r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}}}}]}}],"#,
            r#""buffers":[{{"byteLength":{total}}}],"bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{pl}}},"#,
            r#"{{"buffer":0,"byteOffset":{pl},"byteLength":{pl}}},{{"buffer":0,"byteOffset":{to},"byteLength":{tl}}}],"#,
            r#""accessors":[{{"bufferView":0,"componentType":5126,"count":{c},"type":"VEC3","min":{min:?},"max":{max:?}}},"#,
            r#"{{"bufferView":1,"componentType":5126,"count":{c},"type":"VEC3"}},"#,
            r#"{{"bufferView":2,"componentType":5126,"count":{c},"type":"VEC2"}}]}}"#
        ),
        total = bin.len(),
        pl = pl,
        to = pl * 2,
        tl = tl,
        c = count,
        min = min,
        max = max,
    )
    .into_bytes();
    while json.len() % 4 != 0 {
        json.push(b' ');
    }
    let mut out = b"glTF".to_vec();
    for x in [2, (28 + json.len() + bin.len()) as u32, json.len() as u32] {
        out.extend(x.to_le_bytes());
    }
    out.extend(b"JSON");
    out.extend(&json);
    out.extend((bin.len() as u32).to_le_bytes());
    out.extend(b"BIN\0");
    out.extend(&bin);
    Ok(out)
}

// ---------------------------------------------------------------- character

fn get<'a>(i: &'a Instance, name: &str) -> Option<&'a PropValue> {
    i.properties.iter().find(|p| p.name.eq_ignore_ascii_case(name)).map(|p| &p.value)
}

fn number(v: Option<&PropValue>, key: &str, or: f64) -> f64 {
    match v {
        Some(PropValue::Fields(f)) => f
            .iter()
            .find(|x| x.0 == key)
            .and_then(|x| if let PropValue::Text(t) = &x.1 { t.parse().ok() } else { None })
            .unwrap_or(or),
        _ => or,
    }
}

fn prop(i: &mut Instance, name: &str, ty: &str, value: PropValue) {
    i.properties.retain(|p| p.name != name);
    i.properties.push(Property { name: name.into(), ty: ty.into(), value });
}

fn scalar(i: &mut Instance, name: &str, ty: &str, value: impl ToString) {
    prop(i, name, ty, PropValue::Text(value.to_string()));
}

fn xyz(v: [f64; 3]) -> PropValue {
    PropValue::Fields(["X", "Y", "Z"].iter().zip(v).map(|(k, x)| (k.to_string(), PropValue::Text(x.to_string()))).collect())
}

fn cframe(pos: [f64; 3], rot: [f64; 9]) -> PropValue {
    let keys = ["X", "Y", "Z", "R00", "R01", "R02", "R10", "R11", "R12", "R20", "R21", "R22"];
    PropValue::Fields(keys.iter().zip(pos.into_iter().chain(rot)).map(|(k, x)| (k.to_string(), PropValue::Text(x.to_string()))).collect())
}

/// (position, rotation, size) of a part.
fn placement(i: &Instance) -> ([f64; 3], [f64; 9], [f64; 3]) {
    let cf = get(i, "CFrame");
    let keys = ["R00", "R01", "R02", "R10", "R11", "R12", "R20", "R21", "R22"];
    let mut rot = [0.0; 9];
    for (n, k) in keys.iter().enumerate() {
        rot[n] = number(cf, k, if n % 4 == 0 { 1.0 } else { 0.0 });
    }
    let size = get(i, "size");
    (["X", "Y", "Z"].map(|k| number(cf, k, 0.0)), rot, ["X", "Y", "Z"].map(|k| number(size, k, 1.0)))
}

fn parts<'a>(i: &'a mut Instance, out: &mut Vec<&'a mut Instance>) {
    if matches!(i.class.as_str(), "Part" | "MeshPart" | "WedgePart" | "UnionOperation") {
        out.push(i);
        // parts nested in parts keep their own joints
        return;
    }
    for c in i.children.iter_mut() {
        parts(c, out);
    }
}

fn joined_parts(i: &Instance, out: &mut BTreeSet<String>) {
    if matches!(i.class.as_str(), "Motor6D" | "Weld" | "WeldConstraint") {
        for p in &i.properties {
            if let (true, PropValue::Text(t)) = (p.name.starts_with("Part1"), &p.value) {
                out.insert(t.clone());
            }
        }
    }
    for c in &i.children {
        joined_parts(c, out);
    }
}

/// Turn imported instances into a character model: Humanoid, HumanoidRootPart and Motor6D joints.
/// Ids of new instances start with `new-`; the caller renumbers everything.
pub fn make_character(roots: Vec<Instance>, name: &str) -> Result<Instance, String> {
    let mut model = match <[Instance; 1]>::try_from(roots) {
        Ok([only]) if only.class == "Model" => only,
        Ok(one) => {
            let mut m = Instance::new("new-model", "Model", name);
            m.children.extend(one);
            m
        }
        Err(many) => {
            let mut m = Instance::new("new-model", "Model", name);
            m.children = many;
            m
        }
    };
    let mut joined = BTreeSet::new();
    joined_parts(&model, &mut joined);
    let mut found = Vec::new();
    for c in model.children.iter_mut() {
        parts(c, &mut found);
    }
    if found.is_empty() {
        return Err("there are no parts to build a character from".into());
    }
    let existing = found.iter().position(|p| p.name == "HumanoidRootPart");
    let first = placement(found[0]);
    let mut bottom = f64::MAX;
    for part in found.iter_mut() {
        let (pos, rot, size) = placement(part);
        // world height of a rotated box
        let height = (0..3).map(|i| rot[3 + i].abs() * size[i]).sum::<f64>();
        bottom = bottom.min(pos[1] - height / 2.0);
        scalar(part, "Anchored", "bool", false);
    }
    let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let (root_id, root_pos) = match existing {
        Some(i) => (found[i].id.clone(), placement(found[i]).0),
        None => ("new-root".to_string(), first.0),
    };
    if existing.is_none() {
        let mut joints = Vec::new();
        for (n, part) in found.iter().enumerate() {
            if joined.contains(&part.id) {
                continue;
            }
            let (pos, rot, _) = placement(part);
            let offset = [pos[0] - root_pos[0], pos[1] - root_pos[1], pos[2] - root_pos[2]];
            let mut motor = Instance::new(&format!("new-joint{n}"), "Motor6D", &part.name);
            scalar(&mut motor, "Part0", "Ref", &root_id);
            scalar(&mut motor, "Part1", "Ref", &part.id);
            prop(&mut motor, "C0", "CoordinateFrame", cframe(offset, rot));
            prop(&mut motor, "C1", "CoordinateFrame", cframe([0.0; 3], identity));
            joints.push(motor);
        }
        let mut root = Instance::new(&root_id, "Part", "HumanoidRootPart");
        prop(&mut root, "size", "Vector3", xyz([2.0, 2.0, 1.0]));
        prop(&mut root, "CFrame", "CoordinateFrame", cframe(root_pos, identity));
        scalar(&mut root, "Transparency", "float", 1);
        scalar(&mut root, "CanCollide", "bool", false);
        scalar(&mut root, "Anchored", "bool", false);
        root.children = joints;
        drop(found);
        model.children.insert(0, root);
    } else {
        drop(found);
    }
    if !model.children.iter().any(|c| c.class == "Humanoid") {
        let mut humanoid = Instance::new("new-humanoid", "Humanoid", "Humanoid");
        scalar(&mut humanoid, "RigType", "token", 1);
        scalar(&mut humanoid, "HipHeight", "float", (root_pos[1] - 1.0 - bottom).max(0.0));
        scalar(&mut humanoid, "RequiresNeck", "bool", false);
        humanoid.children.push(Instance::new("new-animator", "Animator", "Animator"));
        model.children.push(humanoid);
    }
    scalar(&mut model, "PrimaryPart", "Ref", &root_id);
    model.name = name.to_string();
    Ok(model)
}

// ------------------------------------------------------------------ command

/// Upload a 3D file and download the model Roblox made from it.
fn via_roblox(project: &Project, file: &Path, ext: &str, data: Vec<u8>, profile: Option<String>) -> CliResult<Vec<u8>> {
    let key = auth::current_key(profile.as_deref())
        .ok_or_else(|| CliError::new(AUTH, "Importing 3D files needs an API key: run `stewdio auth login`"))?;
    let stem = util::sanitize_name(&file.file_stem().unwrap_or_default().to_string_lossy());
    let tmp = util::temp_dir("import")?;
    let source = if ext == "obj" {
        let out = tmp.join(format!("{stem}.glb"));
        std::fs::write(&out, obj_to_glb(&String::from_utf8_lossy(&data)).map_err(|e| CliError::new(PARSE, e))?)?;
        out
    } else {
        file.to_path_buf()
    };
    let rel = ingredients::import_file(&project.root, &source, Some("models"), false);
    let _ = std::fs::remove_dir_all(&tmp);
    let rel = rel?;
    let opts = ingredients::SyncOpts { allow_upload: true, force: false, quiet: false, profile };
    let res = ingredients::ensure_uploaded(project, &BTreeSet::from([rel.clone()]), &opts)?;
    let id = *res.ids.get(&rel).ok_or_else(|| err("the upload returned no asset id"))?;
    ui::step(&format!("Downloading the model Roblox built (asset {id})..."));
    let mut last = err("the download failed");
    for attempt in 0..10 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        match remote::download_asset(id, None, &key, "Model") {
            Ok(d) => return Ok(d),
            Err(e) if e.code == AUTH => return Err(e),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn find_target<'a>(roots: &'a mut [Instance], want: &str) -> Option<&'a mut Instance> {
    fn by_id<'a>(list: &'a mut [Instance], id: &str) -> Option<&'a mut Instance> {
        for i in list {
            if i.id == id {
                return Some(i);
            }
            if let Some(found) = by_id(&mut i.children, id) {
                return Some(found);
            }
        }
        None
    }
    if crate::explorer::has_id(roots, want) {
        return by_id(roots, want);
    }
    let mut parts = want.split('/').filter(|p| !p.is_empty());
    let first = parts.next()?;
    let mut at = roots.iter_mut().find(|i| i.name == first)?;
    for p in parts {
        at = at.children.iter_mut().find(|i| i.name == p)?;
    }
    Some(at)
}

pub fn run(a: ImportArgs) -> CliResult<()> {
    let project = Project::current()?;
    let loaded = fsproj::load(&project.root, project.is_model());
    if let Some(d) = loaded.diags.iter().find(|d| d.is_error) {
        return Err(CliError::new(PROJECT, format!("Fix the project first: {}", d.msg)));
    }
    let mut roots = loaded.roots;
    let file = a.file.clone();
    // a real file wins over an id with the same spelling
    let asset = if file.exists() { None } else { asset_id(&file.to_string_lossy()) };
    let ext = match asset {
        Some(_) => "asset".to_string(),
        None => file.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase(),
    };
    let data = match asset {
        Some(id) => {
            let key = auth::current_key(a.profile.as_deref())
                .ok_or_else(|| CliError::new(AUTH, "no API key configured (run `stewdio auth login`)"))?;
            ui::step("Downloading model...");
            remote::download_asset(id, None, &key, "Asset")?
        }
        None => std::fs::read(&file).map_err(|e| err(format!("cannot read {}: {e}", file.display())))?,
    };
    let name = match asset {
        Some(id) => format!("Asset{id}"),
        None => util::sanitize_name(&file.file_stem().unwrap_or_default().to_string_lossy()),
    };

    // check the destination before anything is uploaded
    let dest = if a.starter_character { Some("StarterPlayer".to_string()) } else { a.into.clone() };
    let dest = dest.or_else(|| (!project.is_model()).then(|| "Workspace".to_string()));
    if let Some(d) = &dest {
        match find_target(&mut roots, d) {
            Some(t) if a.starter_character && t.children.iter().any(|c| c.name == "StarterCharacter") => {
                return Err(err("StarterPlayer already has a StarterCharacter; delete or rename it first"));
            }
            Some(_) => {}
            None => return Err(CliError::new(ARGS, format!("'{d}' was not found in the project"))),
        }
    }

    let rigged_file = file_is_rigged(&ext, &data);
    let model = match ext.as_str() {
        "rbxm" | "rbxmx" | "asset" => data,
        "gltf" if gltf_json(&data).is_some_and(|v| format!("{v:?}").contains(".bin")) => {
            return Err(err("This .gltf needs a separate .bin file, which cannot be uploaded. Export it as .glb"));
        }
        "fbx" | "glb" | "gltf" | "obj" => via_roblox(&project, &file, &ext, data, a.profile.clone())?,
        _ => return Err(CliError::new(UNSUPPORTED, "Supported: .rbxm, .rbxmx, .fbx, .glb, .gltf, .obj")),
    };
    let decoded = commands::decode_bytes(&model)?;
    for w in decoded.warnings.iter().take(20) {
        ui::warning(w);
    }
    let mut new = decoded.roots;
    if new.is_empty() {
        return Err(err("the file contains no instances"));
    }
    let rigged = rigged_file || new.iter().any(|i| has_class(i, &["Bone", "Motor6D"]));
    if a.starter_character && !rigged {
        return Err(err("This model is not rigged, so it cannot be a StarterCharacter"));
    }
    if rigged_file && !new.iter().any(|i| has_class(i, &["Bone", "Motor6D"])) {
        ui::warning("The file is rigged but Roblox returned no Bones or Motor6Ds, so the mesh will not animate. Studio's 3D Importer keeps skinning.");
    }
    if rigged && !a.no_character {
        ui::step("Rigged model: building a Character...");
        let title = if a.starter_character { "StarterCharacter" } else { &name };
        new = vec![make_character(new, title).map_err(err)?];
    }

    let mut next = max_numeric_id(&roots);
    for i in new.iter_mut() {
        let mut map = HashMap::new();
        collect_map(i, &mut next, &mut map);
        apply_map(i, &map);
    }
    let added: usize = new.iter().map(|i| i.count()).sum();
    match &dest {
        Some(d) => find_target(&mut roots, d).ok_or_else(|| err("destination vanished"))?.children.extend(new),
        None => roots.extend(new),
    }
    fsproj::save_project(&project.root, project.is_model(), &roots)?;
    ui::success(&format!("Imported {added} instance(s) into {}", dest.as_deref().unwrap_or("the model root")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_ids() {
        assert_eq!(asset_id("123"), Some(123));
        assert_eq!(asset_id("rbxassetid://45"), Some(45));
        assert_eq!(asset_id("https://create.roblox.com/store/asset/678/Chair"), Some(678));
        assert_eq!(asset_id("chair.rbxm"), None);
    }

    #[test]
    fn obj_becomes_a_glb() {
        let glb = obj_to_glb("v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nf 1 2 3 4\n").unwrap();
        assert_eq!(u32::from_le_bytes(glb[8..12].try_into().unwrap()) as usize, glb.len());
        assert!(gltf_json(&glb).is_some());
        assert!(!file_is_rigged("glb", &glb));
        assert!(obj_to_glb("v 0 0 0\nf 1 2 3\n").is_err());
    }

    #[test]
    fn rigged_models_get_a_character() {
        let mesh = Instance::new("a", "MeshPart", "Body");
        let c = make_character(vec![mesh], "Hero").unwrap();
        assert_eq!(c.class, "Model");
        assert_eq!(c.children[0].name, "HumanoidRootPart");
        assert_eq!(c.children[0].children[0].class, "Motor6D");
        assert!(c.children.iter().any(|x| x.class == "Humanoid"));
    }
}
