//! `scripts/smoke/lib.sh::run_or_skip_live`: a skip is only the program's own privilege error.
use std::process::Command;

fn run(program: &str) -> i32 {
    let guard = crate::evidence_bundle::tests::Dir::new("smoke-lib");
    let lib = std::env::current_dir()
        .expect("cwd")
        .ancestors()
        .map(|dir| dir.join("scripts/smoke/lib.sh"))
        .find(|path| path.is_file())
        .expect("scripts/smoke/lib.sh");
    let script = format!(
        ". '{}'\nrun_or_skip_live sh -c '{program}'\n",
        lib.display()
    );
    Command::new("bash")
        .args(["-c", &script])
        .current_dir(&guard.0)
        .output()
        .expect("bash")
        .status
        .code()
        .expect("exit code")
}

#[test]
fn only_the_programs_own_final_privilege_error_skips_and_anything_else_fails() {
    assert_eq!(run("exit 0"), 0);
    assert_eq!(
        run("echo \"Error: Operation not permitted\" >&2; exit 1"),
        77
    );
    assert_eq!(
        run(
            "echo \"Error: failed to load eBPF object: map create: Operation not permitted\" >&2; exit 1"
        ),
        77
    );
    // A load failure that names no missing privilege is a defect, and so is a verifier rejection.
    assert_eq!(
        run("echo \"Error: failed to load eBPF object: bad relocation\" >&2; exit 1"),
        1
    );
    assert_eq!(
        run(
            "echo \"Error: failed to load eBPF object: Permission denied\" >&2; echo \"Verifier output: R1 invalid\" >&2; exit 1"
        ),
        1
    );
    // A real failure that merely mentions permission denied somewhere in its log is not a skip.
    assert_eq!(
        run("echo \"warn: permission denied reading /x\"; echo \"Error: panicked\" >&2; exit 3"),
        3
    );
    assert_eq!(
        run("echo \"Error: permission denied\" >&2; echo \"Error: schema mismatch\" >&2; exit 4"),
        4
    );
    assert_eq!(run("echo no privilege problem; exit 5"), 5);
    // A time limit that was reached means the program ran.
    assert_eq!(run("echo \"Error: permission denied\" >&2; exit 124"), 124);
}

/// Runs a real autotune smoke script against a stand-in `stutter` that logs `record` for the target it was given.
/// `TREE` in the record becomes that target.
fn autotune_smoke(script: &str, record: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;

    let guard = crate::evidence_bundle::tests::Dir::new("smoke-autotune");
    let fake = guard.0.join("stutter");
    let body = format!(
        "#!/usr/bin/env bash\nwhile [ $# -gt 0 ]; do\n  case $1 in\n    --tree-pid) tree=$2 ;;\n    \
         --decision-log) log=$2 ;;\n  esac\n  shift\ndone\necho 'autotune profiles=x count=1 candidates=c'\n\
         record='{record}'\necho \"${{record//TREE/$tree}}\" >\"$log\"\n"
    );
    std::fs::write(&fake, body).expect("fake");
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).expect("mode");
    let root = std::env::current_dir()
        .expect("cwd")
        .ancestors()
        .find(|dir| dir.join("scripts/smoke/lib.sh").is_file())
        .expect("repo root")
        .to_owned();
    Command::new("bash")
        .arg(root.join("scripts/smoke").join(script))
        .env("STUTTER_BIN", &fake)
        .env("OUT_DIR", guard.0.join("out"))
        .env("SOAK_SECONDS", "1")
        .env_remove("STUTTER_TREE_PID")
        .env_remove("DECISION_LOG")
        .output()
        .expect("bash")
        .status
        .success()
}

/// The runtime's own spelling: debug-format modes and `decision_label` values.
fn record(mode: &str, decision: &str, target: &str, planner: &str) -> String {
    format!(
        "{{\"mode\":\"{mode}\",\"decision\":\"{decision}\",\"target_root_pid\":{target},\
         \"active_target_count\":1,\"planner\":{planner}}}"
    )
}

#[test]
fn the_observe_smoke_needs_an_observation_of_its_own_target_and_no_experiment() {
    let smoke = |record: String| autotune_smoke("autotune_observe.sh", &record);
    assert!(smoke(record("Observe", "observed", "TREE", "null")));
    assert!(!smoke(record("Observe", "observed", "1", "null")));
    assert!(!smoke(record("Suggest", "observed", "TREE", "null")));
    assert!(!smoke(record(
        "Observe",
        "candidate_started",
        "TREE",
        "null"
    )));
    assert!(!smoke(String::new()));
}

#[test]
fn the_suggest_smoke_is_not_satisfied_by_the_banner_without_planning() {
    let smoke = |record: String| autotune_smoke("autotune_suggest.sh", &record);
    assert!(smoke(record("Suggest", "observed", "TREE", "{}")));
    assert!(smoke(record("Suggest", "suggested", "TREE", "{}")));
    assert!(!smoke(record("Suggest", "observed", "TREE", "null")));
    assert!(!smoke(record("Suggest", "candidate_started", "TREE", "{}")));
    assert!(!smoke(record("Observe", "observed", "TREE", "{}")));
}

#[test]
fn an_empty_or_malformed_recording_is_not_a_recording() {
    let accepts = |session: &str| {
        let guard = crate::evidence_bundle::tests::Dir::new("smoke-session");
        std::fs::write(guard.0.join("session.json"), session).expect("session");
        let lib = std::env::current_dir()
            .expect("cwd")
            .ancestors()
            .map(|dir| dir.join("scripts/smoke/lib.sh"))
            .find(|path| path.is_file())
            .expect("scripts/smoke/lib.sh");
        Command::new("bash")
            .arg("-c")
            .arg(format!(
                ". '{}'\nrequire_recorded_tasks session.json",
                lib.display()
            ))
            .current_dir(&guard.0)
            .output()
            .expect("bash")
            .status
            .success()
    };
    assert!(accepts(r#"{"tasks":[{"tid":1}]}"#));
    assert!(!accepts(r#"{"tasks":[]}"#));
    assert!(!accepts(r#"{}"#));
    assert!(!accepts("not json"));
    assert!(!accepts(""));
}
