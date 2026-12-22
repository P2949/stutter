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
        run("echo \"Error: failed to load eBPF program\" >&2; exit 1"),
        77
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
