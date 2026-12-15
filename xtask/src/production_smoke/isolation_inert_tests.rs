use std::os::unix::fs::symlink;

use super::isolation_inert::is_inert_under;

fn process(root: &std::path::Path, pid: u32, exe_name: &str) {
    let dir = root.join(pid.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let target = root.join(format!("bin-{pid}")).join(exe_name);
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, b"").unwrap();
    symlink(&target, dir.join("exe")).unwrap();
}

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

/// The fixture's own tree stands in for the system locations.
fn inert(root: &std::path::Path, pid: u32, args: &[String]) -> bool {
    is_inert_under(root, pid, args, &[root])
}

/// A shell carrying a marker in its inline command and a grep for one are inert; a script run, a game, and anything whose
/// executable cannot be read are not.
#[test]
fn only_a_shell_running_an_inline_command_or_a_text_tool_is_excused_by_its_executable() {
    let root = std::env::temp_dir().join(format!("stutter-inert-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    process(root.as_path(), 10, "zsh");
    process(root.as_path(), 11, "zsh");
    process(root.as_path(), 12, "grep");
    process(root.as_path(), 13, "Cyberpunk2077.exe");
    process(root.as_path(), 14, "bash");
    std::fs::create_dir_all(root.as_path().join("15")).unwrap();
    let inline = args(&["/bin/zsh", "-c", "pgrep steamapps/common"]);
    assert!(inert(root.as_path(), 10, &inline));
    assert!(inert(root.as_path(), 10, &args(&["zsh", "-lc", "x"])));
    assert!(!inert(
        root.as_path(),
        11,
        &args(&["zsh", "/home/u/.steam/steamapps/common/G/run.sh"])
    ));
    assert!(inert(
        root.as_path(),
        12,
        &args(&["grep", "-r", "proton", "."])
    ));
    assert!(!inert(root.as_path(), 13, &args(&["Cyberpunk2077.exe"])));
    // A program named like a shell but run with a script is not excused, and neither is one with no readable exe.
    assert!(!inert(root.as_path(), 14, &args(&["bash", "launcher.sh"])));
    assert!(!inert(root.as_path(), 15, &inline));
    assert!(!inert(root.as_path(), 99, &inline));
}

/// Tools that signal, write or run other programs are no longer excused, and neither is a program that is merely named
/// like a shell or a text tool but lives outside the system locations (A47-06).
#[test]
fn a_signalling_or_executing_tool_and_a_look_alike_outside_the_system_are_not_excused() {
    let root = std::env::temp_dir().join(format!("stutter-inert-narrow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for (pid, name) in [
        (20, "pkill"),
        (21, "find"),
        (22, "sed"),
        (23, "awk"),
        (24, "less"),
        (25, "cat"),
        (26, "zsh"),
    ] {
        process(root.as_path(), pid, name);
    }
    for pid in 20..=24 {
        assert!(
            !inert(root.as_path(), pid, &args(&["x", "steamapps/common"])),
            "pid {pid}"
        );
    }
    // The read-only tool and the inline shell are excused only under a system location.
    assert!(inert(root.as_path(), 25, &args(&["cat", "x"])));
    assert!(inert(root.as_path(), 26, &args(&["zsh", "-c", "x"])));
    let elsewhere = std::path::Path::new("/nix/store/");
    assert!(!is_inert_under(
        root.as_path(),
        25,
        &args(&["cat", "x"]),
        &[elsewhere]
    ));
    assert!(!is_inert_under(
        root.as_path(),
        26,
        &args(&["zsh", "-c", "x"]),
        &[elsewhere]
    ));
}
