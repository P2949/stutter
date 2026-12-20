//! The pre-push hook's refusals, run against a throwaway repository so no real push is ever made (W18 B-13). Both
//! refusals happen before the hook starts the CI, so nothing here builds.

use std::{
    fs,
    path::Path,
    process::{Command, Stdio},
};

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository with two commits and the real hook installed; returns its path.
fn repo_with_hook(name: &str) -> std::path::PathBuf {
    let repo = std::env::temp_dir().join(format!("stutter-hook-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    fs::write(repo.join("a"), "1").unwrap();
    git(&repo, &["add", "a"]);
    git(&repo, &["commit", "-q", "-m", "first"]);
    fs::write(repo.join("a"), "2").unwrap();
    git(&repo, &["commit", "-q", "-am", "second"]);
    fs::create_dir_all(repo.join(".githooks")).unwrap();
    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.githooks/pre-push");
    fs::copy(hook, repo.join(".githooks/pre-push")).unwrap();
    repo
}

fn run_hook(repo: &Path, stdin: &str) -> (bool, String) {
    use std::io::Write;
    let mut child = Command::new("bash")
        .arg(".githooks/pre-push")
        .current_dir(repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bash runs");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn an_unclean_tree_is_refused_before_any_ci_runs() {
    let repo = repo_with_hook("dirty");
    // the hook itself is untracked here, which is exactly an unclean tree
    let (passed, stderr) = run_hook(&repo, "");
    assert!(!passed);
    assert!(stderr.contains("uncommitted or untracked"), "{stderr}");
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn a_pushed_commit_that_is_not_the_checked_out_one_is_refused() {
    let repo = repo_with_hook("other-commit");
    git(&repo, &["add", ".githooks"]);
    git(&repo, &["commit", "-q", "-m", "hook"]);
    let earlier = git(&repo, &["rev-parse", "HEAD~2"]);
    let (passed, stderr) = run_hook(
        &repo,
        &format!("refs/heads/main {earlier} refs/heads/main 0\n"),
    );
    assert!(!passed);
    assert!(stderr.contains("is not the checked-out commit"), "{stderr}");
    let _ = fs::remove_dir_all(&repo);
}

/// Run `hook` with a stand-in `cargo` first on the path, so the gate itself is not built: the stand-in records its
/// arguments and exits with `cargo_status`. Returns (hook passed, stdout, stderr, arguments cargo saw).
fn run_with_stub_cargo(
    repo: &Path,
    hook: &str,
    stdin: &str,
    cargo_status: i32,
) -> (bool, String, String, String) {
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let bin = repo.join("stub-bin");
    fs::create_dir_all(&bin).unwrap();
    let log = repo.join("cargo-args");
    fs::write(
        bin.join("cargo"),
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nexit {cargo_status}\n",
            log.display()
        ),
    )
    .unwrap();
    fs::set_permissions(bin.join("cargo"), fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let mut child = Command::new("bash")
        .arg(hook)
        .current_dir(repo)
        .env("PATH", path)
        .env("IN_NIX_SHELL", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("bash runs");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        fs::read_to_string(&log).unwrap_or_default(),
    )
}

/// A repository whose tree is clean once the stub directory is ignored, with both hooks installed.
fn clean_repo_with_hooks(name: &str) -> std::path::PathBuf {
    let repo = repo_with_hook(name);
    let hook = Path::new(env!("CARGO_MANIFEST_DIR")).join("../.githooks/pre-commit");
    fs::copy(hook, repo.join(".githooks/pre-commit")).unwrap();
    fs::write(repo.join(".gitignore"), "stub-bin/\ncargo-args\n").unwrap();
    git(&repo, &["add", ".githooks", ".gitignore"]);
    git(&repo, &["commit", "-q", "-m", "hooks"]);
    repo
}

#[test]
fn every_pushed_ref_is_checked_and_a_deletion_is_not_a_commit_to_test() {
    let repo = clean_repo_with_hooks("multi-ref");
    let head = git(&repo, &["rev-parse", "HEAD"]);
    let earlier = git(&repo, &["rev-parse", "HEAD~1"]);
    let zero = "0".repeat(40);
    // One ref at the checked-out commit and one older: the second is refused before any CI runs.
    let (passed, _, stderr, seen) = run_with_stub_cargo(
        &repo,
        ".githooks/pre-push",
        &format!(
            "refs/heads/main {head} refs/heads/main 0\nrefs/heads/old {earlier} refs/heads/old 0\n"
        ),
        0,
    );
    assert!(!passed && seen.is_empty(), "{stderr} {seen}");
    assert!(stderr.contains("refs/heads/old"), "{stderr}");
    // Two refs at the checked-out commit and a deletion: the gate runs once, and its receipt names this commit and tree.
    let tree = git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let (passed, stdout, stderr, seen) = run_with_stub_cargo(
        &repo,
        ".githooks/pre-push",
        &format!(
            "refs/heads/main {head} refs/heads/main 0\nrefs/tags/v1 {head} refs/tags/v1 0\n(delete) {zero} refs/heads/gone {head}\n"
        ),
        0,
    );
    assert!(passed, "{stderr}");
    assert_eq!(seen.lines().count(), 1, "{seen}");
    assert!(seen.contains("xtask") && seen.contains("ci"), "{seen}");
    assert!(
        stdout.contains(&format!("commit {head} tree {tree}")),
        "{stdout}"
    );
    // A gate that fails stops the push, with no receipt.
    let (passed, stdout, _, _) = run_with_stub_cargo(
        &repo,
        ".githooks/pre-push",
        &format!("refs/heads/main {head} refs/heads/main 0\n"),
        1,
    );
    assert!(!passed && !stdout.contains("ci passed"), "{stdout}");
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn the_pre_commit_hook_runs_only_the_fast_gate_and_its_failure_blocks_the_commit() {
    let repo = clean_repo_with_hooks("pre-commit");
    let (passed, _, stderr, seen) = run_with_stub_cargo(&repo, ".githooks/pre-commit", "", 0);
    assert!(passed, "{stderr}");
    assert!(
        seen.contains("verify-fast") && !seen.contains(" ci"),
        "{seen}"
    );
    let (passed, _, _, _) = run_with_stub_cargo(&repo, ".githooks/pre-commit", "", 1);
    assert!(!passed);
    let _ = fs::remove_dir_all(&repo);
}
