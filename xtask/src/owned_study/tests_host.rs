//! E11: the host preflight is Safe, Busy or Incomplete, and never reads unreadable as "no game".
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

use super::{
    host::{HostState, inspect},
    tests::scratch,
};

fn add(root: &Path, pid: u32, comm: &str, cmdline: &str) {
    let dir = root.join(pid.to_string());
    fs::create_dir_all(&dir).expect("dir");
    fs::write(dir.join("comm"), format!("{comm}\n")).expect("comm");
    fs::write(dir.join("cmdline"), cmdline.replace(' ', "\0")).expect("cmdline");
    // Field 22 (start time) is the 20th after the command name's closing parenthesis.
    fs::write(
        dir.join("stat"),
        format!("{pid} ({comm}) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 424242 0 0"),
    )
    .expect("stat");
}

#[test]
fn an_idle_table_and_a_valid_owned_process_are_safe_and_the_callers_own_pid_is_ignored() {
    let root = scratch("host-safe");
    add(&root, 10, "stress-ng", "stress-ng --cpu 12");
    add(&root, 11, "cargo", "cargo build --offline");
    add(&root, 12, "gamescope", "gamescope -- game");
    assert_eq!(
        inspect(&root, 12),
        HostState::Safe,
        "the caller's own pid is excluded"
    );
    assert_eq!(inspect(&scratch("host-empty"), 1), HostState::Safe);
}

#[test]
fn a_game_or_launcher_is_busy() {
    for (comm, cmdline) in [
        ("gamescope", "gamescope -f -- %command%"),
        ("game.exe", "proton run steamapps/common/Game/game.exe"),
        ("reaper", "reaper SteamLaunch AppId=12345 -- x"),
        ("pv-bwrap", "bwrap pressure-vessel-adverb"),
    ] {
        let root = scratch("host-busy");
        add(&root, 20, "bash", "bash");
        add(&root, 21, comm, cmdline);
        assert!(matches!(inspect(&root, 1), HostState::Busy(_)), "{comm}");
    }
}

#[test]
fn a_shell_that_only_mentions_a_game_is_not_a_game() {
    let root = scratch("host-mention");
    add(&root, 30, "zsh", "zsh -c grep gamescope");
    add(&root, 31, "grep", "grep steamapps/common");
    add(
        &root,
        32,
        "xtask",
        "xtask owned-study run --manifest SteamLaunch AppId",
    );
    assert_eq!(inspect(&root, 1), HostState::Safe);
}

#[test]
fn an_unreadable_process_table_is_incomplete_never_safe() {
    let missing = scratch("host-missing").join("absent");
    assert!(matches!(inspect(&missing, 1), HostState::Incomplete(_)));
    let not_a_directory = scratch("host-file").join("proc");
    fs::write(&not_a_directory, "x").expect("file");
    assert!(matches!(
        inspect(&not_a_directory, 1),
        HostState::Incomplete(_)
    ));
}

#[test]
fn a_denied_or_broken_entry_is_incomplete_not_ignored() {
    let root = scratch("host-denied");
    add(&root, 40, "cargo", "cargo build");
    let cmdline = root.join("40/cmdline");
    fs::set_permissions(&cmdline, fs::Permissions::from_mode(0o000)).expect("chmod");
    if fs::read(&cmdline).is_err() {
        assert!(
            matches!(inspect(&root, 1), HostState::Incomplete(_)),
            "hidden/denied cmdline"
        );
    }
    fs::set_permissions(&cmdline, fs::Permissions::from_mode(0o600)).expect("restore");
    let root = scratch("host-broken");
    add(&root, 41, "cargo", "cargo build");
    fs::remove_file(root.join("41/comm")).expect("rm");
    fs::create_dir(root.join("41/comm"))
        .expect("comm as a directory: a read error that is not NotFound");
    assert!(matches!(inspect(&root, 1), HostState::Incomplete(_)));
}

#[test]
fn a_process_that_disappears_or_is_reused_mid_read_is_skipped() {
    let root = scratch("host-vanish");
    fs::create_dir_all(root.join("50"))
        .expect("a pid directory with nothing in it: exited between listing and reading");
    add(&root, 51, "cargo", "cargo build");
    assert_eq!(inspect(&root, 1), HostState::Safe);
    // A garbled stat identifies no process, so it is not shown to be gone.
    fs::write(root.join("51/stat"), "garbage").expect("stat");
    assert!(matches!(inspect(&root, 1), HostState::Incomplete(_)));
}

#[test]
fn busy_takes_precedence_over_incomplete() {
    let root = scratch("host-both");
    add(&root, 60, "cargo", "cargo build");
    fs::remove_file(root.join("60/comm")).expect("rm");
    fs::create_dir(root.join("60/comm")).expect("broken");
    add(&root, 61, "gamescope", "gamescope");
    assert!(matches!(inspect(&root, 1), HostState::Busy(_)));
}

#[test]
fn every_wine_and_third_party_launcher_marker_is_busy_by_name() {
    for (comm, cmdline) in [
        ("wineserver", "wineserver -p"),
        ("wine-preloader", "wine-preloader /games/x.exe"),
        ("wine64-preloader", "wine64-preloader /games/x.exe"),
        ("lutris-wrapper", "lutris-wrapper: Some Game"),
        ("heroic", "heroic --no-sandbox"),
        ("python3", "python3 /usr/bin/lutris-wrapper game"),
    ] {
        let root = scratch("host-launchers");
        add(&root, 20, "bash", "bash");
        add(&root, 21, comm, cmdline);
        assert!(matches!(inspect(&root, 1), HostState::Busy(_)), "{comm}");
    }
    // The same words only mentioned by a shell or a grep are not launchers.
    for mention in ["bash", "zsh", "grep", "pgrep"] {
        let root = scratch("host-mention");
        add(
            &root,
            22,
            mention,
            &format!("{mention} lutris-wrapper heroic wineserver"),
        );
        assert_eq!(inspect(&root, 1), HostState::Safe, "{mention}");
    }
}

#[test]
fn a_host_that_turns_busy_cancels_a_long_compile_and_its_pressure_within_a_bound() {
    use std::{
        process::Command,
        sync::atomic::{AtomicBool, Ordering},
        time::{Duration, Instant},
    };

    use super::run::run_watched;
    use crate::process::supervisor::{ExecutionPolicy, Outcome};

    let mut command = Command::new("sleep");
    command.arg("300");
    let pressure = AtomicBool::new(false);
    let started = Instant::now();
    let (compiled, why) = run_watched(
        command,
        ExecutionPolicy::bounded(Duration::from_secs(120)),
        &|| HostState::Busy("steam".to_owned()),
        &pressure,
    );
    let compiled = compiled.expect("the supervised compile is reaped");
    assert!(
        matches!(compiled.outcome, Outcome::Cancelled),
        "{:?}",
        compiled.outcome
    );
    assert!(why.is_some_and(|w| w.contains("steam")));
    assert!(
        pressure.load(Ordering::SeqCst),
        "the pressure beside the compile stops too"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "cancelled promptly, not at the 300 s end"
    );

    // An unreadable host stops it the same way: unknown is not safe.
    let mut command = Command::new("sleep");
    command.arg("300");
    let pressure = AtomicBool::new(false);
    let (compiled, why) = run_watched(
        command,
        ExecutionPolicy::bounded(Duration::from_secs(120)),
        &|| HostState::Incomplete("proc unreadable".to_owned()),
        &pressure,
    );
    assert!(matches!(
        compiled.expect("reaped").outcome,
        Outcome::Cancelled
    ));
    assert!(why.is_some_and(|w| w.contains("incomplete")));
}

#[test]
fn a_busy_or_unreadable_host_is_blocked_never_a_pass_or_a_failure_of_the_work() {
    use super::host::idle_verdict;
    assert!(idle_verdict(HostState::Safe).is_ok());
    for state in [
        HostState::Busy("steam".to_owned()),
        HostState::Incomplete("proc".to_owned()),
    ] {
        let error = idle_verdict(state).expect_err("not idle").to_string();
        assert!(error.starts_with("BLOCKED: "), "{error}");
    }
}

#[test]
fn a_forced_termination_or_an_early_exit_is_recorded_as_why_the_arm_does_not_count() {
    use std::{os::unix::process::ExitStatusExt, process::ExitStatus};

    use super::run::arm_invalidity;
    use crate::process::supervisor::Outcome;

    let exited = |raw| Outcome::Exited(ExitStatus::from_raw(raw));
    let held = Outcome::Cancelled;
    assert_eq!(arm_invalidity(None, &exited(0), &held), None);
    // Killed at its limit, cancelled, a non-zero exit and death by signal.
    for compile in [
        Outcome::TimedOut,
        Outcome::Cancelled,
        exited(1 << 8),
        exited(9),
    ] {
        let why = arm_invalidity(None, &compile, &held).unwrap();
        assert!(why.contains("compile did not succeed"), "{why}");
    }
    for hogs in [exited(0), exited(1 << 8), exited(9), Outcome::TimedOut] {
        let why = arm_invalidity(None, &exited(0), &hogs).unwrap();
        assert!(why.contains("pressure generator"), "{why}");
    }
    let why = arm_invalidity(Some("steam".to_owned()), &exited(0), &held).unwrap();
    assert!(
        why.contains("became unsafe") && why.contains("steam"),
        "{why}"
    );
}

/// XT-16: a game that starts while a stage runs cancels it, and the run is BLOCKED even if the stage said it passed.
#[test]
fn a_game_that_starts_mid_stage_cancels_it_and_blocks_the_run() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let looks = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = looks.clone();
    let watch = super::host::HostWatch::with(std::time::Duration::from_millis(5), move || {
        if counted.fetch_add(1, Ordering::SeqCst) < 3 {
            HostState::Safe
        } else {
            HostState::Busy("steam".to_owned())
        }
    });
    let policy = watch.stage_policy();
    let started = std::time::Instant::now();
    let stage = crate::process::run_process_with_policy(
        std::path::Path::new("/"),
        "sleep",
        &["60"],
        &[],
        &policy,
    );
    assert!(stage.unwrap_err().to_string().contains("cancelled"));
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    for stages in [Ok(()), Err(anyhow::anyhow!("stage failed"))] {
        let why = watch.verdict(stages).unwrap_err().to_string();
        assert!(
            why.starts_with("BLOCKED:") && why.contains("steam"),
            "{why}"
        );
    }
}

/// XT-16: a game that starts during a diagnosis capture takes the capture's own load down.
#[test]
fn a_game_that_starts_mid_capture_kills_the_captures_load() {
    let mut load = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let mut watch = crate::validation_campaign::load_watch::LoadWatch::with(
        std::time::Duration::from_millis(5),
        || HostState::Busy("steam".to_owned()),
    );
    let started = std::time::Instant::now();
    // The process may be found busy before `own` returns; either way it is taken down and the capture refused.
    let _ = watch.own(load.id());
    assert!(!load.wait().unwrap().success());
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    let why = watch.check().unwrap_err();
    assert!(why.contains("steam"), "{why}");
    // What is started after that is taken down at once.
    let mut late = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    assert!(watch.own(late.id()).is_err());
    assert!(!late.wait().unwrap().success());
}

/// Everything that starts live work asks for an idle host first; a new entry point belongs in this list.
#[test]
fn every_live_entry_point_asks_for_an_idle_host_before_it_starts() {
    let entries = [
        ("local_ci.rs", "pub fn ci_live(", "require_idle_host"),
        (
            "validation_campaign/system_host.rs",
            "fn preflight(&mut self, spec",
            "require_idle_host",
        ),
        (
            "live_acceptance/mod.rs",
            "pub fn run(root: &Path, suite: Suite)",
            "require_idle_host",
        ),
        (
            "diagnosis_study/driver.rs",
            "fn prepare(root: &Path, explicit",
            "require_idle_host",
        ),
        (
            "real_workload/mod.rs",
            "pub fn run(args: &RealWorkloadArgs)",
            "require_idle_host",
        ),
        (
            "owned_study/run.rs",
            "let host = || inspect(",
            "run_with(manifest, out, &context, &host",
        ),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for (file, entry, gate) in entries {
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        let body = text
            .split_once(entry)
            .unwrap_or_else(|| panic!("{file}: {entry}"))
            .1;
        let window: String = body.chars().take(1_200).collect();
        assert!(
            window.contains(gate),
            "{file}: {entry} does not reach {gate}"
        );
    }
}

#[test]
fn evidence_from_a_dirty_or_mismatched_source_is_refused() {
    use crate::evidence_metadata::require_clean;
    let clean = serde_json::json!({
        "source_dirty": false,
        "source_matches_binary": true,
        "source_matches_harness": true,
    });
    require_clean(&clean).unwrap();
    for (field, bad) in [
        ("source_dirty", true),
        ("source_matches_binary", false),
        ("source_matches_harness", false),
    ] {
        let mut record = clean.clone();
        record[field] = bad.into();
        assert!(require_clean(&record).is_err(), "{field}={bad}");
        record.as_object_mut().unwrap().remove(field);
        assert!(require_clean(&record).is_err(), "{field} missing");
    }
}

/// XT-16: a suite's own disposable workload is not a game; anything else that looks like one still is.
#[test]
fn what_the_inspecting_process_started_is_not_a_game() {
    let proc_root = scratch("host-own-tree");
    let process = |pid: u32, parent: u32, command: &str| {
        let dir = proc_root.join(pid.to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(
            dir.join("stat"),
            format!("{pid} (x y) S {parent}{}", " 7".repeat(20)),
        )
        .unwrap();
        std::fs::write(dir.join("comm"), "workload\n").unwrap();
        std::fs::write(dir.join("cmdline"), command).unwrap();
    };
    process(100, 1, "xtask");
    process(101, 100, "helper");
    process(102, 101, "/out/steamapps/common/Disposable/run");
    assert_eq!(super::host::inspect(&proc_root, 100), HostState::Safe);
    assert!(matches!(
        super::host::inspect(&proc_root, 999),
        HostState::Busy(_)
    ));
    process(200, 1, "/library/steamapps/common/Other/game");
    assert!(matches!(
        super::host::inspect(&proc_root, 100),
        HostState::Busy(_)
    ));
}
