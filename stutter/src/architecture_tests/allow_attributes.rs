//! Architecture guard against allow attributes.

use std::fs;

use super::{crate_src_root, relative_to_crate_root, scanners::rust_files_under};

#[test]
fn allow_attributes_are_forbidden() {
    let workspace_root = crate_src_root()
        .parent()
        .and_then(|p| p.parent())
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    let mut files = Vec::new();
    for krate in [
        "stutter",
        "stutter-common",
        "stutter-config",
        "stutter-core",
        "stutter-ebpf",
        "stutter-report",
        "stutter-validation-runner",
        "xtask",
    ] {
        files.extend(rust_files_under(&workspace_root.join(krate).join("src")));
    }
    assert!(
        files.len() > 500,
        "the workspace scan found only {} files",
        files.len()
    );
    let mut violations = Vec::new();

    for file in files {
        let relative_path = relative_to_crate_root(&file);
        let source = fs::read_to_string(&file).unwrap_or_default();

        for (zero_based_line, line) in source.lines().enumerate() {
            let trimmed = line.trim_start();
            if trimmed.starts_with("//") {
                continue;
            }

            let allow_bang = format!("{}allow(", "#![");
            let allow_hash = format!("{}allow(", "#[");
            let expect_hash = format!("{}expect(", "#[");
            let reviewed = relative_path.ends_with("src/autotune/research.rs")
                || relative_path.ends_with("src/integrations/dbus/client.rs");
            if trimmed.contains(&expect_hash) && !reviewed {
                violations.push(format!(
                    "{}:{}: expect attributes are limited to the two reviewed, reasoned exceptions",
                    relative_path,
                    zero_based_line + 1
                ));
            }
            if trimmed.contains(&allow_bang) || trimmed.contains(&allow_hash) {
                violations.push(format!(
                    "{}:{}: allow attributes are architecture debt; fix the warning or add a narrowly reviewed architecture exception",
                    relative_path,
                    zero_based_line + 1
                ));
            }
        }
    }

    assert!(
        violations.is_empty(),
        "allow attribute architecture guard failed:\n{}",
        violations.join("\n")
    );
}
