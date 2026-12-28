//! Every production audit record states the shared schema version, never a literal.

use std::fs;

use super::{
    crate_src_root, relative_to_crate_root,
    scanners::{production_code_lines_outside_cfg_test_modules, rust_files_under},
};

#[test]
fn audit_records_use_the_shared_schema_version() {
    let mut literal = Vec::new();
    let mut records = 0;
    for path in rust_files_under(&crate_src_root()) {
        let relative = relative_to_crate_root(&path);
        if relative.starts_with("src/architecture_tests") {
            continue;
        }
        let source = fs::read_to_string(&path).unwrap();
        let lines = production_code_lines_outside_cfg_test_modules(&source);
        // The version is the first field of every record literal in this crate.
        for pair in lines.windows(2) {
            if !pair[0].1.contains("AuditEvent {")
                || pair[0].1.contains("struct ")
                || !pair[1].1.contains("schema_version:")
            {
                continue;
            }
            records += 1;
            if !pair[1].1.contains("AUDIT_SCHEMA_VERSION") {
                literal.push(format!("{relative}:{}", pair[1].0));
            }
        }
    }
    assert!(records > 0, "the scan found no audit record literal");
    assert!(
        literal.is_empty(),
        "literal audit schema version: {literal:?}"
    );
}
