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
