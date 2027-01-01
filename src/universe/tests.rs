use super::*;

fn node(id: &str, class: &str, name: &str, children: Vec<Instance>) -> Instance {
    let mut i = Instance::new(id, class, name);
    i.children = children;
    i
}

fn reference(target: &str) -> crate::model::Property {
    crate::model::Property { name: "Value".into(), ty: "Ref".into(), value: PropValue::Text(target.into()) }
}

#[test]
fn replacing_packages_keeps_everything_else_and_repairs_references() {
    let old = node("p", "Folder", PACKAGES, vec![node("m", "ModuleScript", "A", vec![]), node("g", "ModuleScript", "Gone", vec![])]);
    let mut keeps = node("o", "ObjectValue", "Keeps", vec![]);
    keeps.properties.push(reference("m"));
    let mut loses = node("o2", "ObjectValue", "Loses", vec![]);
    loses.properties.push(reference("g"));
    let mut roots = vec![node("rs", "ReplicatedStorage", "ReplicatedStorage", vec![old, keeps, loses])];
    let new = node("np", "Folder", PACKAGES, vec![node("nm", "ModuleScript", "A", vec![])]);
    replace_packages(&mut roots, &[("ReplicatedStorage", new)]);

    let names: Vec<&str> = roots[0].children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Keeps", "Loses", PACKAGES]);
    let value = |i: usize| match &roots[0].children[i].properties[0].value {
        PropValue::Text(t) => t.clone(),
        _ => panic!(),
    };
    assert_eq!(value(0), "nm");
    assert_eq!(value(1), "null");
}

#[test]
fn packages_mount_into_places_and_save_back() {
    let dir = util::temp_dir("universe").unwrap();
    fs::write(dir.join("Project.toml"), "[universe]\nname = \"G\"\n[places.G]\n[character]\nCharacterWalkSpeed = 24\n").unwrap();
    let shared = dir.join(PACKAGES).join("Shared");
    fs::create_dir_all(&shared).unwrap();
    fs::write(shared.join("Util.module.lua"), "return 1\n").unwrap();
    fs::create_dir_all(dir.join("G/ReplicatedStorage")).unwrap();
    fs::write(dir.join("G/ReplicatedStorage/Instance.data.hjson"), "{ $className: ReplicatedStorage }").unwrap();

    let mut roots = fsproj::load(&dir.join("G"), false).roots;
    assert_eq!(roots[0].children[0].name, PACKAGES);
    assert_eq!(roots[0].children[0].children[0].name, "Util");

    roots[0].children[0].children[0].source = Some("return 2\n".into());
    fsproj::save_project(&dir.join("G"), false, &roots).unwrap();
    assert_eq!(fs::read_to_string(shared.join("Util.module.lua")).unwrap(), "return 2\n");
    assert!(!dir.join("G/ReplicatedStorage/StewdioPackages").exists());

    let file = read(&dir).unwrap().unwrap();
    apply_character(&file.character, &mut roots);
    let player = roots.iter().find(|r| r.class == "StarterPlayer").unwrap();
    assert_eq!(player.properties[0].name, "CharacterWalkSpeed");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn bad_names_and_character_values_are_rejected() {
    for n in ["", "..", "a/b", "build", "stewdiopackages"] {
        assert!(check_name(n).is_err(), "{n}");
    }
    let dir = util::temp_dir("universe-bad").unwrap();
    fs::write(dir.join("Project.toml"), "[universe]\nname = \"G\"\n[character]\nCharacterWalkSpeed = \"fast\"\n").unwrap();
    assert!(read(&dir).is_err());
    fs::remove_dir_all(dir).unwrap();
}
