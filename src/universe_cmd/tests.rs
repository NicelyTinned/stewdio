use super::*;

#[test]
fn patching_a_place_replaces_only_packages() {
    let mut part = Instance::new("1", "Part", "StudioWork");
    part.properties.push(crate::model::Property {
        name: "UniqueId".into(),
        ty: "Opaque:1F".into(),
        value: crate::model::PropValue::Text("00".repeat(16)),
    });
    let mut ws = Instance::new("w", "Workspace", "Workspace");
    ws.children.push(part);
    let live = rbxl::encode(&[ws], true, rbxl::Compression::parse("automatic")).unwrap().bytes;
    let mut pack = Instance::new("p", "Folder", PACKAGES);
    pack.children.push(Instance::new("m", "ModuleScript", "Util"));
    let (bytes, binary) = patch(&live, &[("ReplicatedStorage", pack)], rbxl::Compression::parse("automatic"), false).unwrap();
    assert!(binary);
    let out = rbxl::decode_preserving(&bytes).unwrap();
    assert!(out.warnings.is_empty());
    let ws = out.roots.iter().find(|r| r.class == "Workspace").unwrap();
    assert_eq!(ws.children[0].properties.iter().filter(|p| p.ty == "Opaque:1F").count(), 1);
    let rs = out.roots.iter().find(|r| r.class == "ReplicatedStorage").unwrap();
    assert_eq!(rs.children[0].children[0].name, "Util");
}

#[test]
fn a_rewrite_that_would_lose_data_is_refused() {
    let mut data = rbxl::encode(&[Instance::new("w", "Workspace", "Workspace")], true, rbxl::Compression::parse("automatic")).unwrap().bytes;
    // splice an unknown chunk in front of END
    let end = data.windows(4).rposition(|w| w == b"END\0").unwrap();
    let mut chunk = b"WHAT".to_vec();
    chunk.extend([0u8; 4]);
    chunk.extend(1u32.to_le_bytes());
    chunk.extend([0u8; 5]);
    data.splice(end..end, chunk);
    let c = rbxl::Compression::parse("automatic");
    assert!(patch(&data, &[], c, false).unwrap_err().contains("lose data"));
    assert!(patch(&data, &[], c, true).is_ok());
}

#[test]
fn migration_keeps_ids_and_shared_sections() {
    let old = "[project]\nname = \"My Game\"\ntype = \"place\"\n[roblox]\nuniverse_id = 5\nplace_id = 6\n[compiler]\n# keep me\nformat = \"xml\"\noutput = \"build/My Game.rbxl\"\n";
    let new = migrated_toml(old, "My Game", "My Game").unwrap();
    assert!(new.contains("# keep me"), "{new}");
    let u: UniverseFile = toml::from_str(&new).unwrap();
    assert_eq!(u.universe.universe_id, Some(5));
    assert_eq!(u.places["My Game"].place_id, Some(6));
    assert_eq!(u.places["My Game"].output, None);
    assert_eq!(u.compiler.format.as_deref(), Some("xml"));
}

#[test]
fn avatar_settings_become_the_api_body() {
    let t: toml::Table = toml::from_str("type = \"r15\"\n[min_scales]\nheight = 0.9\nbody_type = 0\n").unwrap();
    let body = avatar_json(&t).unwrap();
    assert!(body.contains("\"universeAvatarType\":3"));
    assert!(body.contains("\"bodyType\":0"));
    assert!(avatar_json(&toml::from_str("type = \"r7\"").unwrap()).is_err());
    assert!(avatar_json(&toml::Table::new()).is_err());
}
