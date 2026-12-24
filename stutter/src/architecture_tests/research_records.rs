//! Every record a research campaign writes is named in the artifact schema document, so a new record cannot appear
//! without its place in the documented schema.

use std::{fs, path::Path};

fn record_names(dir: &Path, names: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            record_names(&path, names);
        } else if name.ends_with(".rs") && !name.contains("test") && !name.contains("fixture") {
            let source = fs::read_to_string(&path).unwrap();
            for line in source.lines().map(str::trim_start) {
                if !line.contains("const ") || !line.contains(": &str = \"") {
                    continue;
                }
                let Some(value) = line.split('"').nth(1) else {
                    continue;
                };
                // A path with directories is the game's own file, not a campaign record.
                if !value.contains('/') && (value.ends_with(".json") || value.ends_with(".bin")) {
                    names.push(value.to_owned());
                }
            }
        }
    }
}

#[test]
fn every_research_record_name_is_in_the_artifact_schema() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let schema = fs::read_to_string(root.join("../docs/ARTIFACT_SCHEMA.md")).unwrap();
    let mut names = Vec::new();
    record_names(&root.join("src/autotune/research"), &mut names);
    assert!(
        names.len() > 30,
        "the record names were not found: {names:?}"
    );
    names.retain(|name| !schema.contains(name.as_str()));
    assert_eq!(names, Vec::<String>::new(), "undocumented research records");
}
