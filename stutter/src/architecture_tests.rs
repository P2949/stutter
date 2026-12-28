use std::path::{Path, PathBuf};

mod action_errors;
mod action_rollback_errors;
mod advisor_irq_affinity_overlap;
mod allow_attributes;
mod allowlists;
mod apply_gate;
mod artifact_paths;
mod audit_schema_version;
mod autotune_facades;
mod autotune_focus_policy;
mod autotune_invariant_coverage;
mod autotune_raw_score;
mod cgroup_imports;
mod concurrency;
mod daemon_state;
mod decode_coverage;
mod dependencies;
mod direct_prints;
mod documentation;
mod ebpf_insert_accounting;
mod ebpf_layout;
mod ebpf_switch_accounting;
mod ebpf_wakeup_accounting;
mod file_size;
mod generated_templates;
mod high_risk_apply_cli;
mod integration_ledger;
mod kernel_compatibility;
mod module_layout;
mod mutation_paths;
mod native_controls_only;
mod objectives;
mod panic_paths;
mod privileged_errors;
mod probe_planning;
mod public_api;
mod raw_ids;
mod release_packaging;
mod report_migration_docs;
mod research_records;
mod rolling_window_privacy;
mod root_hygiene;
mod scanners;
mod scratch_dir;
mod sensors_no_decision;
mod string_id_validation;
mod test_layout;
mod transitional;
mod transitional_allowlist;
mod typed_ids;
mod unsafe_safety;
mod unwrap_expect;

const PRODUCTION_RUST_FILE_SIZE_LIMIT_LINES: usize = 700;
// Test files are allowed to be larger than production files, but should still
// remain behavior-focused and navigable. Split large suites into child modules
// rather than raising this gate.
const TEST_RUST_FILE_SIZE_LIMIT_LINES: usize = 700;

const WORKSPACE_SOURCE_ROOTS: &[&str] = &[
    "stutter/src",
    "stutter-ebpf/src",
    "stutter-common/src",
    "stutter-config/src",
    "stutter-core/src",
    "stutter-report/src",
    "xtask/src",
    "stutter-validation-runner/src",
    "shared",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("stutter crate should live under workspace root")
        .to_path_buf()
}

fn workspace_src_roots() -> Vec<PathBuf> {
    let workspace_root = workspace_root();

    WORKSPACE_SOURCE_ROOTS
        .iter()
        .map(|path| workspace_root.join(path))
        .collect()
}

/// The sources held to the panic, unwrap and raw-identity gates: the product crate, and the validation runner,
/// which is a root-run service.
fn gated_rust_files() -> Vec<PathBuf> {
    use scanners::rust_files_under;
    let runner_src = workspace_root().join("stutter-validation-runner/src");
    assert!(runner_src.is_dir(), "the runner sources must be scanned");
    rust_files_under(&crate_src_root())
        .into_iter()
        .chain(rust_files_under(&runner_src))
        .collect()
}

#[test]
fn the_validation_runner_is_among_the_gated_sources() {
    let files = gated_rust_files();
    assert!(
        files
            .iter()
            .any(|file| file.ends_with("stutter-validation-runner/src/process.rs"))
    );
    assert!(
        files
            .iter()
            .any(|file| file.ends_with("stutter/src/lib.rs"))
    );
}

fn relative_to_workspace_root(path: &Path) -> String {
    path.strip_prefix(workspace_root())
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn crate_src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn autotune_src_root() -> PathBuf {
    crate_src_root().join("autotune")
}

fn relative_to_crate_root(path: &Path) -> String {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap();
    path.strip_prefix(manifest_dir)
        .or_else(|_| path.strip_prefix(workspace_root))
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}
