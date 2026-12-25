use super::*;

/// A Sway tree with one workspace holding two windows; `focused` says which of pids 100 and 200 has focus.
fn tree(focused: u32) -> String {
    let window = |pid: u32| {
        serde_json::json!({ "id": pid, "type": "con", "pid": pid, "app_id": "game", "name": "w",
                            "focused": pid == focused, "nodes": [], "floating_nodes": [] })
    };
    serde_json::json!({ "id": 1, "type": "root", "nodes": [
        { "id": 2, "type": "output", "nodes": [
            { "id": 3, "type": "workspace", "name": "1", "nodes": [window(100), window(200)], "floating_nodes": [] }
        ], "floating_nodes": [] }
    ], "floating_nodes": [] })
    .to_string()
}

#[test]
fn only_the_attested_games_own_window_having_focus_passes() {
    assert_eq!(game_is_focused(&tree(100), 100), Ok(()));
    assert_eq!(
        game_is_focused(&tree(200), 100),
        Err("GameNotFocusedInTheIsolatedSession")
    );
    // Nothing focused, or not a tree at all, is unreadable and never a pass.
    assert_eq!(
        game_is_focused(&tree(0), 100),
        Err("IsolatedFocusUnreadable")
    );
    assert_eq!(
        game_is_focused("not json", 100),
        Err("IsolatedFocusUnreadable")
    );
}

#[test]
fn a_focused_window_with_no_process_id_is_unattributed() {
    let tree = serde_json::json!({ "id": 1, "type": "root", "nodes": [
        { "id": 3, "type": "workspace", "name": "1", "nodes": [
            { "id": 9, "type": "con", "app_id": "game", "focused": true, "nodes": [], "floating_nodes": [] }
        ], "floating_nodes": [] }
    ], "floating_nodes": [] })
    .to_string();
    assert_eq!(
        game_is_focused(&tree, 100),
        Err("IsolatedFocusUnattributed")
    );
}

/// Wait until a freshly written script can be executed. Another test's `fork` can inherit this script's write descriptor
/// before its own `exec`, and until that child execs the kernel refuses to run the file (`ETXTBSY`). The race ends by
/// itself, so the fixture waits for it rather than letting the code under test see a spurious failure.
fn wait_until_executable(path: &std::path::Path) {
    use std::process::{Command, Stdio};
    for _ in 0..500 {
        match Command::new(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            Err(error) if error.raw_os_error() == Some(26) => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(_) => return,
        }
    }
}

/// The query runs the named program with only the isolated socket in its environment, and a slow or failing one is refused.
#[test]
fn the_query_passes_only_the_isolated_socket_and_refuses_a_slow_or_failing_compositor() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        wait_until_executable(&path);
        path
    };
    let socket = dir.path().join("sway.sock");
    let echo = script("echo-env", "echo \"$SWAYSOCK|$WAYLAND_DISPLAY|$HOME|$*\"");
    let answer = query_tree(&echo, &socket).unwrap();
    let expected = format!("{}|||-t get_tree\n", socket.display());
    assert_eq!(answer, expected);
    assert_eq!(
        query_tree(&script("fails", "exit 3"), &socket),
        Err("IsolatedFocusUnreadable")
    );
    assert_eq!(
        query_tree(&script("hangs", "sleep 30"), &socket),
        Err("IsolatedFocusUnreadable")
    );
    assert_eq!(
        query_tree(Path::new("relative"), &socket),
        Err("IsolatedFocusProbeUnusable")
    );
}

/// A Hyprland session is asked with its own instance signature and runtime directory, and only its active window's own pid passes.
#[test]
fn a_hyprland_session_is_asked_through_its_own_instance_and_only_the_games_pid_passes() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let script = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        wait_until_executable(&path);
        path
    };
    let probe = |hyprctl: std::path::PathBuf| Probe::Hyprland {
        hyprctl,
        instance_signature: "sig-77".to_owned(),
        runtime_dir: dir.path().join("run"),
    };
    // The program answers only when it was given exactly the isolated session's instance and arguments.
    let active = script(
        "hyprctl",
        &format!(
            "[ \"$*\" = '-j version' ] && {{ echo '{{\"tag\":\"v0.57.2\"}}'; exit; }}\n\
             [ \"$HYPRLAND_INSTANCE_SIGNATURE\" = sig-77 ] && [ \"$XDG_RUNTIME_DIR\" = '{}' ] && [ \"$*\" = '-j activewindow' ] \
             && echo '{{\"address\":\"0x1\",\"class\":\"game\",\"pid\":100,\"title\":\"t\"}}'",
            dir.path().join("run").display()
        ),
    );
    assert_eq!(probe(active.clone()).game_is_focused(100), Ok(()));
    assert_eq!(
        probe(active.clone()).game_is_focused(200),
        Err("GameNotFocusedInTheIsolatedSession")
    );
    // No active window ({} / empty), or a program that fails, never passes.
    let none = script("none", "echo '{}'");
    assert!(probe(none).game_is_focused(100).is_err());
    assert_eq!(
        probe(script("fails", "exit 1")).game_is_focused(100),
        Err("IsolatedFocusUnreadable")
    );
}

/// An X11 session is asked for its active window and then that window's own pid, with only its display named.
#[test]
fn an_x11_clients_own_claim_of_the_games_pid_is_not_focus() {
    use std::ffi::OsStr;
    let answering = |active: &str, pid: &str| {
        let mut calls = Vec::new();
        let result = super::x11_game_is_focused(100, ":7", None, |args, env| {
            calls.push(args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
            assert_eq!(env.len(), 1);
            assert_eq!(env[0].0, "DISPLAY");
            assert_eq!(env[0].1, OsStr::new(":7"));
            match args {
                ["-root", "_NET_ACTIVE_WINDOW"] => {
                    Ok(format!("_NET_ACTIVE_WINDOW(WINDOW): window id # {active}"))
                }
                ["-id", "0x2a", "_NET_WM_PID"] => Ok(pid.to_owned()),
                _ => Err("IsolatedFocusProbeUnusable"),
            }
        });
        (result, calls)
    };
    let (good, calls) = answering("0x2a", "_NET_WM_PID(CARDINAL) = 100");
    assert_eq!(good, Err("IsolatedFocusClientAsserted"));
    assert_eq!(
        calls,
        [
            vec!["-root".to_owned(), "_NET_ACTIVE_WINDOW".to_owned()],
            vec![
                "-id".to_owned(),
                "0x2a".to_owned(),
                "_NET_WM_PID".to_owned()
            ]
        ]
    );
    assert_eq!(
        answering("0x2a", "_NET_WM_PID(CARDINAL) = 200").0,
        Err("GameNotFocusedInTheIsolatedSession")
    );
    let anonymous = answering("0x2a", "_NET_WM_PID:  not found.").0;
    assert_eq!(anonymous, Err("IsolatedFocusUnattributed"));
    // No active window, or an answer that is not a window id, is never passed back to the program.
    for active in ["0x0", "-version"] {
        let none = answering(active, "_NET_WM_PID(CARDINAL) = 100");
        assert_eq!(none.0, Err("IsolatedFocusUnreadable"), "{active}");
        assert_eq!(none.1.len(), 1, "invalid id is never sent back to xprop");
    }
}

/// Only a compositor version whose process ids were read from its source is believed.
#[test]
fn a_compositor_of_an_unread_version_proves_no_focus() {
    assert!(sway_version_verified(r#"{"major":1,"minor":12}"#));
    assert!(sway_version_verified(r#"{"major":2,"minor":0}"#));
    for old in [r#"{"major":1,"minor":11}"#, r#"{"major":1}"#, "1.12", ""] {
        assert!(!sway_version_verified(old), "{old}");
    }
    assert!(hyprland_version_verified(r#"{"tag":"v0.57.2"}"#));
    for old in [r#"{"tag":"v0.56.0"}"#, r#"{"tag":"0.57.2"}"#, "{}", ""] {
        assert!(!hyprland_version_verified(old), "{old}");
    }
}

/// Sway and Hyprland state 0 or -1 for a window whose process id they could not learn: neither is the game.
#[test]
fn a_compositor_that_could_not_learn_the_windows_process_id_proves_no_focus() {
    for pid in [0, -1] {
        let tree = serde_json::json!({ "id": 1, "type": "root", "nodes": [
            { "id": 3, "type": "workspace", "name": "1", "nodes": [
                { "id": 9, "type": "con", "pid": pid, "app_id": "game", "focused": true, "nodes": [], "floating_nodes": [] }
            ], "floating_nodes": [] }
        ], "floating_nodes": [] })
        .to_string();
        assert!(game_is_focused(&tree, 100).is_err(), "{pid}");
    }
}
