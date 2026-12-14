use std::os::unix::fs::symlink;

use super::isolation_inert::is_inert;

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
    assert!(is_inert(root.as_path(), 10, &inline));
    assert!(is_inert(root.as_path(), 10, &args(&["zsh", "-lc", "x"])));
    assert!(!is_inert(
        root.as_path(),
        11,
        &args(&["zsh", "/home/u/.steam/steamapps/common/G/run.sh"])
    ));
    assert!(is_inert(
        root.as_path(),
        12,
        &args(&["grep", "-r", "proton", "."])
    ));
    assert!(!is_inert(root.as_path(), 13, &args(&["Cyberpunk2077.exe"])));
    // A program named like a shell but run with a script is not excused, and neither is one with no readable exe.
    assert!(!is_inert(
        root.as_path(),
        14,
        &args(&["bash", "launcher.sh"])
    ));
    assert!(!is_inert(root.as_path(), 15, &inline));
    assert!(!is_inert(root.as_path(), 99, &inline));
}
