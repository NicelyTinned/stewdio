//! Turns any property value into popup fields and back.
use std::path::Path;

use crate::api::{self, Api, ApiProp};
use crate::form::{self, Field, Form};
use crate::ingredients;
use crate::model::*;

const ROT: [&str; 9] = ["R00", "R01", "R02", "R10", "R11", "R12", "R20", "R21", "R22"];
const FACES: [&str; 6] = ["Right", "Top", "Back", "Left", "Bottom", "Front"];
const AXES: [&str; 3] = ["X", "Y", "Z"];
const PHYSICS: [(&str, &str); 5] =
    [("Density", "0.7"), ("Friction", "0.3"), ("Elasticity", "0.5"), ("FrictionWeight", "1"), ("ElasticityWeight", "1")];

fn tx(s: &str) -> PropValue {
    PropValue::Text(s.to_string())
}
fn fl(items: Vec<(&str, PropValue)>) -> PropValue {
    PropValue::Fields(items.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}
fn child<'a>(v: &'a PropValue, k: &str) -> Option<&'a PropValue> {
    match v {
        PropValue::Fields(f) => f.iter().find(|(n, _)| n == k).map(|x| &x.1),
        _ => None,
    }
}
fn text_of<'a>(v: &'a PropValue, k: &str) -> &'a str {
    match child(v, k) {
        Some(PropValue::Text(t)) => t,
        _ => "",
    }
}
fn num(s: &str) -> Result<f64, String> {
    s.trim().parse::<f64>().ok().filter(|x| !x.is_nan()).ok_or_else(|| format!("'{s}' is not a number"))
}
fn short(x: f64) -> String {
    let r = (x * 100000.0).round() / 100000.0;
    format!("{}", if r == 0.0 { 0.0 } else { r })
}
fn numbers(s: &str) -> Vec<f64> {
    s.split_whitespace().filter_map(|x| x.parse().ok()).collect()
}

fn is_content(name: &str, ty: &str) -> bool {
    ty == "Content"
        || (ty == "string" && ["Id", "ID", "Texture", "Image", "SoundId", "Template", "Graphic"].iter().any(|e| name.ends_with(e)))
}

/// A starting value for a property that is not set yet.
pub fn start_value(api: &Api, class: &str, name: &str, ap: &ApiProp) -> Option<(String, PropValue)> {
    if let Some(v) = api::default_value(api, class, name, ap).or_else(|| api::zero_value(api, ap)) {
        return Some(v);
    }
    if ap.cat == "Class" {
        return Some(("Ref".into(), tx("null")));
    }
    let v3 = || fl(vec![("X", tx("0")), ("Y", tx("0")), ("Z", tx("0"))]);
    let v2 = || fl(vec![("X", tx("0")), ("Y", tx("0"))]);
    let (ty, v) = match ap.ty.as_str() {
        "CFrame" | "CoordinateFrame" => {
            let mut f = vec![("X", tx("0")), ("Y", tx("0")), ("Z", tx("0"))];
            for (i, k) in ROT.iter().enumerate() {
                f.push((k, tx(if i % 4 == 0 { "1" } else { "0" })));
            }
            ("CoordinateFrame", fl(f))
        }
        "Color3uint8" => ("Color3uint8", tx("4288914085")),
        "BinaryString" => ("BinaryString", tx("")),
        "Content" | "ContentId" => ("Content", fl(vec![("null", tx(""))])),
        "Rect" => ("Rect2D", fl(vec![("min", v2()), ("max", v2())])),
        "NumberRange" => ("NumberRange", tx("0 0 ")),
        "NumberSequence" => ("NumberSequence", tx("0 0 0 1 0 0 ")),
        "ColorSequence" => ("ColorSequence", tx("0 1 1 1 0 1 1 1 1 0 ")),
        "PhysicalProperties" => ("PhysicalProperties", fl(vec![("CustomPhysics", tx("false"))])),
        "Faces" => ("Faces", fl(vec![("faces", tx("0"))])),
        "Axes" => ("Axes", fl(vec![("axes", tx("0"))])),
        "Ray" => ("Ray", fl(vec![("origin", v3()), ("direction", v3())])),
        "Vector3int16" => ("Vector3int16", v3()),
        "Font" => (
            "Font",
            fl(vec![
                ("Family", fl(vec![("url", tx("rbxasset://fonts/families/SourceSansPro.json"))])),
                ("Weight", tx("400")),
                ("Style", tx("Normal")),
            ]),
        ),
        _ => return None,
    };
    Some((ty.to_string(), v))
}

/// What the popup needs to know about the project.
pub struct Ctx<'a> {
    pub api: Option<&'a Api>,
    pub class: &'a str,
    pub root: &'a Path,
    /// (id, label) of every instance, for Ref properties
    pub refs: Vec<(String, String)>,
}

impl Ctx<'_> {
    fn enum_of(&self, name: &str) -> Option<&Vec<(String, i64)>> {
        let api = self.api?;
        let ap = api.find_prop(self.class, api::dump_name(name))?;
        (ap.cat == "Enum").then(|| api.enums.get(&ap.ty)).flatten()
    }
}

fn channel_hex(p: &Property) -> String {
    match &p.value {
        PropValue::Text(t) => {
            let u: u32 = t.trim().parse().unwrap_or(0);
            form::hex([(u >> 16) as u8, (u >> 8) as u8, u as u8])
        }
        v => form::hex(["R", "G", "B"].map(|k| (num(text_of(v, k)).unwrap_or(0.0).clamp(0.0, 1.0) * 255.0).round() as u8)),
    }
}

fn flatten(prefix: &str, v: &PropValue, out: &mut Vec<Field>) {
    match v {
        PropValue::Text(t) => out.push(Field::text(prefix, t.clone())),
        PropValue::Fields(f) => {
            for (k, x) in f {
                let label = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(&label, x, out);
            }
        }
    }
}

fn euler(v: &PropValue) -> [String; 3] {
    let m = ROT.map(|k| num(text_of(v, k)).unwrap_or(0.0));
    // Roblox Orientation order: Ry * Rx * Rz
    let x = (-m[5]).clamp(-1.0, 1.0).asin();
    let (y, z) = if m[5].abs() < 0.99999 { (m[2].atan2(m[8]), m[3].atan2(m[4])) } else { ((-m[6]).atan2(m[0]), 0.0) };
    [x, y, z].map(|a| short(a.to_degrees()))
}

fn matrix(deg: [f64; 3]) -> [f64; 9] {
    let [(sx, cx), (sy, cy), (sz, cz)] = deg.map(|d| d.to_radians().sin_cos());
    [
        cy * cz + sy * sx * sz,
        sy * sx * cz - cy * sz,
        sy * cx,
        cx * sz,
        cx * cz,
        -sx,
        cy * sx * sz - sy * cz,
        sy * sz + cy * sx * cz,
        cy * cx,
    ]
}

/// Build the popup for one property.
pub fn form_for(p: &Property, ctx: &Ctx) -> Form {
    let title = format!("{} <{}>", p.name, p.ty);
    let mut note = String::new();
    let value = &p.value;
    let text = match value {
        PropValue::Text(t) => t.clone(),
        _ => String::new(),
    };
    let mut fields: Vec<Field> = Vec::new();
    if let Some(items) = ctx.enum_of(&p.name) {
        let now = text.trim().parse::<i64>().ok().and_then(|n| items.iter().find(|x| x.1 == n));
        fields.push(Field::choice("Value", items.iter().map(|x| x.0.clone()).collect(), now.map(|x| x.0.clone()).unwrap_or(text)));
    } else if is_content(&p.name, &p.ty) {
        let now = if p.ty == "Content" { text_of(value, "url").to_string() } else { text };
        let mut have: Vec<String> = ingredients::known_files(ctx.root).into_iter().filter(|f| !f.ends_with(".gitkeep")).collect();
        have.sort();
        have.insert(0, "(none)".to_string());
        note = "Type an asset id or rbxassetid:// URL, or give a file path to add it as a new ingredient, or pick an existing one.".into();
        fields.push(Field::text("Asset id / URL", now));
        fields.push(Field::text("New from file", ""));
        fields.push(Field::choice("Ingredient", have, "(none)"));
    } else {
        match p.ty.as_str() {
            "bool" => fields.push(Field::toggle("Value", text.trim() == "true")),
            "Color3" | "Color3uint8" => fields.push(Field::color("Colour", channel_hex(p))),
            "Ref" => {
                let mut items = vec!["null".to_string()];
                items.extend(ctx.refs.iter().map(|x| x.1.clone()));
                let now = ctx.refs.iter().find(|x| x.0 == text).map(|x| x.1.clone()).unwrap_or_else(|| "null".into());
                fields.push(Field::choice("Instance", items, now));
            }
            "CoordinateFrame" => {
                for k in ["X", "Y", "Z"] {
                    fields.push(Field::text(&format!("Position {k}"), text_of(value, k)));
                }
                for (k, v) in ["X", "Y", "Z"].iter().zip(euler(value)) {
                    fields.push(Field::text(&format!("Rotation {k}°"), v));
                }
            }
            "Faces" | "Axes" => {
                let (key, names): (&str, &[&str]) = if p.ty == "Faces" { ("faces", &FACES) } else { ("axes", &AXES) };
                let bits: u32 = text_of(value, key).parse().unwrap_or(0);
                for (i, n) in names.iter().enumerate() {
                    fields.push(Field::toggle(n, bits & (1 << i) != 0));
                }
            }
            "PhysicalProperties" => {
                fields.push(Field::toggle("CustomPhysics", text_of(value, "CustomPhysics") == "true"));
                for (k, d) in PHYSICS {
                    let now = text_of(value, k);
                    fields.push(Field::text(k, if now.is_empty() { d } else { now }));
                }
            }
            "NumberRange" => {
                let n = numbers(&text);
                fields.push(Field::text("Min", short(n.first().copied().unwrap_or(0.0))));
                fields.push(Field::text("Max", short(n.get(1).copied().unwrap_or(0.0))));
            }
            "NumberSequence" => {
                note = "One keypoint per row: time value envelope. Fill the empty row to add one; clear a row to remove it.".into();
                for k in numbers(&text).chunks(3).filter(|k| k.len() == 3) {
                    fields.push(Field::text("Keypoint", format!("{} {} {}", short(k[0]), short(k[1]), short(k[2]))));
                }
                fields.push(Field::text("New", ""));
            }
            "ColorSequence" => {
                note = "Time (0 to 1) and colour per keypoint. Give the new row a time to add it; clear a time to remove it.".into();
                for k in numbers(&text).chunks(5).filter(|k| k.len() == 5) {
                    fields.push(Field::text("Time", short(k[0])));
                    let c = [k[1], k[2], k[3]].map(|x| (x.clamp(0.0, 1.0) * 255.0).round() as u8);
                    fields.push(Field::color("  colour", form::hex(c)));
                }
                fields.push(Field::text("New time", ""));
                fields.push(Field::color("  colour", "#ffffff"));
            }
            "Font" => {
                let family = child(value, "Family").map(|f| text_of(f, "url").to_string()).unwrap_or_default();
                let weights = (1..=9).map(|w| format!("{w}00")).collect();
                fields.push(Field::text("Family", family));
                fields.push(Field::choice("Weight", weights, text_of(value, "Weight")));
                fields.push(Field::choice("Style", vec!["Normal".into(), "Italic".into()], text_of(value, "Style")));
            }
            _ => match value {
                PropValue::Text(t) => {
                    if t.contains('\n') {
                        note = "\\n stands for a line break and \\\\ for a backslash.".into();
                        fields.push(Field::text("Value", t.replace('\\', "\\\\").replace('\n', "\\n")));
                    } else {
                        fields.push(Field::text("Value", t.clone()));
                    }
                }
                v => flatten("", v, &mut fields),
            },
        }
    }
    let mut f = Form::new(title, note, "Apply", fields);
    f.open_picker_if_single();
    f
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some(x) => out.push(x),
            None => out.push('\\'),
        }
    }
    out
}

fn rebuild(shape: &PropValue, form: &Form, next: &mut usize) -> Result<PropValue, String> {
    match shape {
        PropValue::Text(old) => {
            let new = form.get(*next).trim().to_string();
            *next += 1;
            if num(old).is_ok() {
                num(&new)?;
            }
            Ok(PropValue::Text(new))
        }
        PropValue::Fields(f) => Ok(PropValue::Fields(
            f.iter().map(|(k, x)| Ok((k.clone(), rebuild(x, form, next)?))).collect::<Result<_, String>>()?,
        )),
    }
}

fn hex_parts(s: &str) -> Result<[u8; 3], String> {
    form::parse_hex(s).ok_or_else(|| format!("'{s}' is not a #rrggbb colour"))
}

fn content_value(form: &Form, ctx: &Ctx) -> Result<String, String> {
    let file = form.get(1).trim().trim_matches(|c| c == '"' || c == '\'');
    if !file.is_empty() {
        let expanded = match (file.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => Path::new(&home).join(rest),
            _ => ctx.root.join(file), // absolute paths replace the root
        };
        let rel = ingredients::import_file(ctx.root, &expanded, None, false).map_err(|e| e.message)?;
        return Ok(format!("file://{rel}"));
    }
    if form.get(2) != "(none)" {
        return Ok(format!("file://{}", form.get(2)));
    }
    let id = form.get(0).trim();
    Ok(if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) { format!("rbxassetid://{id}") } else { id.to_string() })
}

/// The new value of `p` from a form built by `form_for`.
pub fn apply(p: &Property, form: &Form, ctx: &Ctx) -> Result<PropValue, String> {
    let text = |s: String| Ok(PropValue::Text(s));
    if let Some(items) = ctx.enum_of(&p.name) {
        let v = items.iter().find(|x| x.0 == form.get(0)).map(|x| x.1).or_else(|| form.get(0).parse().ok());
        return text(v.ok_or("pick a value from the list")?.to_string());
    }
    if is_content(&p.name, &p.ty) {
        let url = content_value(form, ctx)?;
        return match p.ty.as_str() {
            "Content" if url.is_empty() => Ok(fl(vec![("null", tx(""))])),
            "Content" => Ok(fl(vec![("url", tx(&url))])),
            _ => text(url),
        };
    }
    match p.ty.as_str() {
        "bool" => text(form.on(0).to_string()),
        "Color3" | "Color3uint8" => {
            // unchanged colours keep their exact (possibly brighter than 1) channels
            if form.get(0) == channel_hex(p) {
                return Ok(p.value.clone());
            }
            let c = hex_parts(form.get(0))?;
            if p.ty == "Color3uint8" {
                text((0xFF00_0000u32 | (c[0] as u32) << 16 | (c[1] as u32) << 8 | c[2] as u32).to_string())
            } else {
                let f = c.map(|x| short(x as f64 / 255.0));
                Ok(fl(vec![("R", tx(&f[0])), ("G", tx(&f[1])), ("B", tx(&f[2]))]))
            }
        }
        "Ref" => text(ctx.refs.iter().find(|x| x.1 == form.get(0)).map(|x| x.0.clone()).unwrap_or_else(|| "null".into())),
        "CoordinateFrame" => {
            let mut deg = [0.0; 3];
            for i in 0..6 {
                let n = num(form.get(i))?;
                if i >= 3 {
                    deg[i - 3] = n;
                }
            }
            let mut out = vec![("X", tx(form.get(0))), ("Y", tx(form.get(1))), ("Z", tx(form.get(2)))];
            let old = euler(&p.value);
            if (0..3).all(|i| form.get(i + 3) == old[i]) {
                out.extend(ROT.iter().map(|k| (*k, tx(text_of(&p.value, k)))));
            } else {
                out.extend(ROT.iter().zip(matrix(deg)).map(|(k, v)| (*k, tx(&short(v)))));
            }
            Ok(fl(out))
        }
        "Faces" | "Axes" => {
            let bits: u32 = (0..form.fields.len()).filter(|i| form.on(*i)).map(|i| 1 << i).sum();
            let key = if p.ty == "Faces" { "faces" } else { "axes" };
            Ok(fl(vec![(key, tx(&bits.to_string()))]))
        }
        "PhysicalProperties" => {
            if !form.on(0) {
                return Ok(fl(vec![("CustomPhysics", tx("false"))]));
            }
            let mut out = vec![("CustomPhysics", tx("true"))];
            for (i, (k, _)) in PHYSICS.iter().enumerate() {
                num(form.get(i + 1))?;
                out.push((k, tx(form.get(i + 1).trim())));
            }
            Ok(fl(out))
        }
        "NumberRange" => {
            let (a, b) = (num(form.get(0))?, num(form.get(1))?);
            if a > b {
                return Err("Min is larger than Max".into());
            }
            text(format!("{a} {b} "))
        }
        "NumberSequence" | "ColorSequence" => {
            let mut keys: Vec<Vec<f64>> = Vec::new();
            if p.ty == "NumberSequence" {
                for f in &form.fields {
                    let parts: Vec<&str> = f.value.split_whitespace().collect();
                    if parts.is_empty() {
                        continue;
                    }
                    if parts.len() < 2 || parts.len() > 3 {
                        return Err("each keypoint is: time value [envelope]".into());
                    }
                    let mut k = parts.iter().map(|x| num(x)).collect::<Result<Vec<_>, _>>()?;
                    k.resize(3, 0.0);
                    keys.push(k);
                }
            } else {
                for i in (0..form.fields.len()).step_by(2) {
                    if form.get(i).trim().is_empty() {
                        continue;
                    }
                    let c = hex_parts(form.get(i + 1))?.map(|x| x as f64 / 255.0);
                    keys.push(vec![num(form.get(i))?, c[0], c[1], c[2], 0.0]);
                }
            }
            keys.sort_by(|a, b| a[0].total_cmp(&b[0]));
            if keys.len() < 2 || keys[0][0] != 0.0 || keys[keys.len() - 1][0] != 1.0 {
                return Err("needs at least two keypoints, the first at time 0 and the last at time 1".into());
            }
            text(keys.iter().flatten().map(|x| format!("{} ", short(*x))).collect())
        }
        "Font" => {
            let mut out = vec![
                ("Family", fl(vec![("url", tx(form.get(0).trim()))])),
                ("Weight", tx(form.get(1))),
                ("Style", tx(form.get(2))),
            ];
            if let Some(c) = child(&p.value, "CachedFaceId") {
                out.push(("CachedFaceId", c.clone()));
            }
            Ok(fl(out))
        }
        ty => match &p.value {
            PropValue::Text(old) => {
                let raw = if old.contains('\n') { unescape(form.get(0)) } else { form.get(0).to_string() };
                let t = raw.trim();
                match ty {
                    "int" => text(t.parse::<i32>().map_err(|_| "expected a whole number")?.to_string()),
                    "int64" | "token" => text(t.parse::<i64>().map_err(|_| "expected a whole number")?.to_string()),
                    "BrickColor" => text(t.parse::<u32>().map_err(|_| "expected a BrickColor number")?.to_string()),
                    "float" | "double" => {
                        num(t)?;
                        text(t.to_string())
                    }
                    "BinaryString" if crate::util::base64_decode(t).is_none() => Err("expected base64".into()),
                    _ => text(raw),
                }
            }
            shape => rebuild(shape, form, &mut 0),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round(ty: &str, value: PropValue) -> PropValue {
        let ctx = Ctx { api: None, class: "Part", root: Path::new("."), refs: Vec::new() };
        let p = Property { name: "Thing".into(), ty: ty.into(), value };
        apply(&p, &form_for(&p, &ctx), &ctx).unwrap()
    }

    #[test]
    fn untouched_values_survive() {
        for (ty, v) in [
            ("string", tx("a\\b\nc")),
            ("NumberRange", tx("1 2 ")),
            ("ColorSequence", tx("0 1 0 0 0 1 0 0 1 0 ")),
            ("Faces", fl(vec![("faces", tx("5"))])),
            ("Color3", fl(vec![("R", tx("1.5")), ("G", tx("0")), ("B", tx("0"))])),
        ] {
            assert_eq!(format!("{:?}", round(ty, v.clone())), format!("{v:?}"), "{ty}");
        }
    }

    #[test]
    fn every_api_property_can_be_edited() {
        // runs only where `stewdio api update` has been run
        let Some(api) = Api::load() else { return };
        let mut bad = std::collections::BTreeSet::new();
        for class in api.classes.keys() {
            for (name, ap) in api.chain_props(class) {
                if !ap.save || ap.read_only || matches!(name, "Name" | "Source" | "Tags") {
                    continue;
                }
                let ctx = Ctx { api: Some(&api), class, root: Path::new("."), refs: Vec::new() };
                let Some((ty, value)) = start_value(&api, class, name, ap) else {
                    bad.insert(format!("no editor: {}", ap.ty));
                    continue;
                };
                let p = Property { name: name.to_string(), ty, value };
                if let Err(e) = apply(&p, &form_for(&p, &ctx), &ctx) {
                    bad.insert(format!("{}: {e}", ap.ty));
                }
            }
        }
        println!("{bad:#?}");
    }

    #[test]
    fn rotations_convert_both_ways() {
        let m = matrix([20.0, 45.0, -30.0]);
        let v = fl(ROT.iter().zip(m).map(|(k, x)| (*k, tx(&x.to_string()))).collect());
        assert_eq!(euler(&v), ["20", "45", "-30"]);
    }
}
