//! Runs one integration test in a child process with a home of its own, so the runtime's default state files are never
//! those of the person running the tests.

const MARKER: &str = "STUTTER_TEST_ISOLATED_HOME";

/// `true` when this call ran the test in an isolated child, which passed: the caller then returns. `false` inside that
/// child, where the caller goes on.
pub fn ran_isolated(test: &str) -> bool {
    if std::env::var_os(MARKER).is_some() {
        return false;
    }
    let home = tempfile::tempdir().expect("a temporary home");
    let output = std::process::Command::new(std::env::current_exe().expect("this test binary"))
        .args([test, "--exact", "--nocapture"])
        .env("HOME", home.path())
        .env(MARKER, "1")
        .output()
        .expect("the isolated test starts");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "isolated {test} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    true
}
