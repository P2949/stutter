use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

use super::{Scratch, authorization, me};
use crate::{
    model::{Authorization, SCHEMA_VERSION},
    resume::{plan_resume, resume_all},
    state::{RunnerState, StateDir},
};

#[test]
fn the_resume_plan_is_exactly_one_pinned_command() {
    let auth = authorization("/work/stutter");
    let plan = plan_resume(&auth);
    assert_eq!(
        plan.program,
        std::path::Path::new("/work/stutter/target/debug/xtask")
    );
    assert_eq!(
        plan.args,
        [
            "validation-campaign",
            "continue",
            "--campaign",
            "/work/stutter/.llm-runs/validation/core-abc1234-1",
            "--resume",
        ]
    );
    assert_eq!(plan.cwd, std::path::Path::new("/work/stutter"));
}

fn campaign(
    scratch: &Scratch,
    body: &str,
    resume_pending: bool,
    cancelled: bool,
) -> (std::path::PathBuf, std::path::PathBuf) {
    let repo = scratch.path().join("repo");
    fs::create_dir_all(repo.join("target/debug")).unwrap();
    let xtask = repo.join("target/debug/xtask");
    fs::write(&xtask, body).unwrap();
    fs::set_permissions(&xtask, fs::Permissions::from_mode(0o755)).unwrap();
    let mut auth: Authorization = authorization(&repo.to_string_lossy());
    auth.xtask_sha256 = stutter_core::hash::sha256_hex(body.as_bytes());
    let state_root = scratch.path().join("state");
    let dir = state_root.join(&auth.campaign_id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("authorization.json"),
        serde_json::to_vec(&auth).unwrap(),
    )
    .unwrap();
    let state = StateDir(dir);
    state
        .save(&RunnerState {
            schema_version: SCHEMA_VERSION,
            campaign_id: auth.campaign_id.clone(),
            resume_pending,
            cancelled,
            ..RunnerState::default()
        })
        .unwrap();
    // The host selects its one authoritative campaign through this link.
    std::os::unix::fs::symlink(&auth.campaign_id, state_root.join("current")).unwrap();
    (state_root, repo)
}

#[test]
fn a_pending_campaign_is_resumed_by_exec_of_the_pinned_controller_only() {
    if crate::sys::effective_uid() == 0 {
        eprintln!("skipped: the non-root resume path is exercised by the unprivileged run");
        return;
    }
    let scratch = Scratch::new("resume-run");
    let marker = scratch.path().join("marker");
    let script = format!("#!/bin/sh\necho \"$@\" > {}\n", marker.display());
    let (state_root, repo) = campaign(&scratch, &script, true, false);
    let report = resume_all(&state_root, false);
    assert!(report[0].contains("controller resumed"), "{report:?}");
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let args = fs::read_to_string(&marker).unwrap();
    assert!(
        args.starts_with("validation-campaign continue --campaign"),
        "{args}"
    );
    assert!(args.trim_end().ends_with("--resume"), "{args}");
    assert!(args.contains(&repo.to_string_lossy().into_owned()));
    let _ = me();
}

#[test]
fn cancelled_idle_corrupt_or_tampered_campaigns_are_never_resumed() {
    let scratch = Scratch::new("resume-skip");
    let marker = scratch.path().join("marker");
    let script = format!("#!/bin/sh\necho ran > {}\n", marker.display());
    // Cancelled.
    let (root, _) = campaign(&scratch, &script, true, true);
    assert!(resume_all(&root, false)[0].contains("nothing to resume"));
    // No reboot in flight.
    let idle = Scratch::new("resume-idle");
    let (root, _) = campaign(&idle, &script, false, false);
    assert!(resume_all(&root, false)[0].contains("nothing to resume"));
    // Corrupt runner state.
    let corrupt = Scratch::new("resume-corrupt");
    let (root, _) = campaign(&corrupt, &script, true, false);
    let dir = root.join("core-abc1234-1");
    fs::write(dir.join("boot-state.json"), b"{ not json").unwrap();
    assert!(resume_all(&root, false)[0].contains("corrupt"));
    // A controller whose digest no longer matches the pin is refused before it can run.
    let tampered = Scratch::new("resume-tampered");
    let (root, repo) = campaign(&tampered, &script, true, false);
    fs::write(repo.join("target/debug/xtask"), "#!/bin/sh\necho evil\n").unwrap();
    let report = resume_all(&root, false);
    assert!(report[0].contains("pinned digest"), "{report:?}");
    std::thread::sleep(Duration::from_millis(200));
    assert!(!marker.exists(), "no controller ran in any skipped case");
}

#[test]
fn the_resume_service_waits_for_the_runner_socket_and_gives_up_after_its_budget() {
    use std::cell::Cell;

    use crate::resume::wait_for_runner;
    let scratch = Scratch::new("resume-wait");
    let socket = scratch.path().join("runner.sock");
    let slept = Cell::new(0_u32);
    // The socket appears during the third wait.
    let appeared = scratch.path().join("runner.sock");
    let sleep = |_: std::time::Duration| {
        slept.set(slept.get() + 1);
        if slept.get() == 3 {
            std::fs::write(&appeared, b"").unwrap();
        }
    };
    assert!(wait_for_runner(&socket, 10, &sleep));
    assert_eq!(slept.get(), 3);
    std::fs::remove_file(&socket).unwrap();
    let never = std::cell::Cell::new(0_u32);
    assert!(!wait_for_runner(&socket, 4, &|_| never.set(never.get() + 1)));
    assert_eq!(never.get(), 3, "one sleep fewer than the attempts");
    assert!(!wait_for_runner(&scratch.path().join("absent"), 0, &|_| {}));
}

#[test]
fn the_resumed_controller_gets_the_owners_home_not_the_repository() {
    use std::path::Path;

    use crate::resume::controller_home;
    let passwd = "root:x:0:0::/root:/bin/sh\nme:x:1000:100::/home/me:/bin/sh\n";
    assert_eq!(
        controller_home(passwd, 1000, Path::new("/home/me/Development/stutter")),
        Path::new("/home/me")
    );
    assert_eq!(
        controller_home(passwd, 4242, Path::new("/work/stutter")),
        Path::new("/work/stutter"),
        "an owner without a passwd entry falls back to the repository"
    );
}

#[test]
fn the_controller_kind_alone_selects_the_campaign_root_and_resume_command() {
    use crate::model::ControllerKind;
    let mut auth = authorization("/work/stutter");
    auth.campaign_id = "mut-cpu-affinity-profile-abc1234-1".to_owned();
    auth.controller = ControllerKind::MutationGraduation;
    let plan = plan_resume(&auth);
    assert_eq!(
        plan.program,
        std::path::Path::new("/work/stutter/target/debug/xtask")
    );
    assert_eq!(
        plan.args,
        [
            "mutation-campaign",
            "continue",
            "--campaign",
            "/work/stutter/.llm-runs/mutation-validation/mut-cpu-affinity-profile-abc1234-1",
            "--resume",
        ]
    );
    auth.controller = ControllerKind::CoreValidation;
    assert_eq!(plan_resume(&auth).args[0], "validation-campaign");
}

#[test]
fn live_suite_attempts_live_under_the_controllers_own_campaign_root() {
    use crate::{model::ControllerKind, process::plan_live_suite};
    let mut auth = authorization("/work/stutter");
    auth.controller = ControllerKind::MutationGraduation;
    let envelope = super::envelope(
        "mechanical_apply_verify_rollback",
        crate::model::Request::ExecuteLiveSuite {
            suite: crate::model::LiveSuite::Affinity,
            attempt: 1,
            seconds: None,
            rounds: None,
            benefit: None,
            mutation: None,
        },
    );
    let plan = plan_live_suite(&auth, &envelope).unwrap();
    assert!(
        plan.raw.starts_with("/work/stutter/.llm-runs/mutation-validation/core-abc1234-1/attempts/mechanical_apply_verify_rollback/0001"),
        "{:?}",
        plan.raw
    );
}

#[test]
fn a_service_campaign_resumes_from_its_user_copy_and_runs_privileged_code_from_root_snapshots() {
    let mut auth = authorization("/work/stutter");
    auth.controller = crate::model::ControllerKind::ServiceGraduation;
    auth.campaign_id = "service-abc1234-1".to_owned();
    let plan = plan_resume(&auth);
    let pinned =
        std::path::Path::new("/work/stutter/.llm-runs/service-validation/service-abc1234-1/pinned");
    // Resume drops every privilege before it execs, so it runs the user's own pinned copy; Cargo's
    // working output can be relinked by any build and is never run.
    assert_eq!(plan.program, pinned.join("xtask"));
    assert_ne!(
        plan.program,
        std::path::Path::new("/work/stutter/target/debug/xtask")
    );
    // Everything a privileged launch executes comes from a root-owned directory the campaign user
    // cannot write, whatever happens to the user's copies afterwards.
    let root_copy = std::path::PathBuf::from(format!(
        "/var/lib/stutter/service-bin-{}/service-abc1234-1",
        auth.owner_uid
    ));
    assert_eq!(
        crate::process::stutter_path(&auth),
        root_copy.join("stutter")
    );
    assert_eq!(crate::process::xtask_path(&auth), root_copy.join("xtask"));
    assert!(!crate::process::xtask_path(&auth).starts_with("/work"));
    // The plan uses the authorized source path; a root executor rewrites it to the protected
    // campaign snapshot immediately before execution.
    auth.controller = crate::model::ControllerKind::CoreValidation;
    assert_eq!(
        crate::process::xtask_path(&auth),
        std::path::Path::new("/work/stutter/target/debug/xtask")
    );
}

#[test]
fn a_superseded_campaign_cannot_resume_after_a_reboot() {
    let scratch = Scratch::new("resume-superseded");
    let marker = scratch.path().join("marker");
    let script = format!("#!/bin/sh\necho ran > {}\n", marker.display());
    let (root, _) = campaign(&scratch, &script, true, false);
    // `current` is moved to some other campaign, so this one's pending resume is stale.
    let other = root.join("other-campaign");
    fs::create_dir_all(&other).unwrap();
    fs::remove_file(root.join("current")).unwrap();
    std::os::unix::fs::symlink(&other, root.join("current")).unwrap();
    let report = resume_all(&root, false);
    assert!(
        report.iter().all(|line| !line.contains("resumed")),
        "{report:?}"
    );
    std::thread::sleep(Duration::from_millis(200));
    assert!(!marker.exists());
}

#[test]
fn the_selected_campaign_is_resumed_exactly_once() {
    if crate::sys::effective_uid() == 0 {
        eprintln!("skipped: the non-root resume path is exercised by the unprivileged run");
        return;
    }
    let scratch = Scratch::new("resume-once");
    let marker = scratch.path().join("marker");
    let script = format!("#!/bin/sh\necho ran >> {}\n", marker.display());
    let (root, _) = campaign(&scratch, &script, true, false);
    // The campaign directory and `current` are two names for the same campaign.
    let report = resume_all(&root, false);
    assert_eq!(
        report
            .iter()
            .filter(|line| line.contains("controller resumed"))
            .count(),
        1,
        "{report:?}"
    );
    for _ in 0..100 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(fs::read_to_string(&marker).unwrap().lines().count(), 1);
}

#[test]
fn a_missing_broken_or_escaping_selector_resumes_nothing() {
    let scratch = Scratch::new("resume-selector");
    let marker = scratch.path().join("marker");
    let script = format!("#!/bin/sh\necho ran > {}\n", marker.display());
    let (root, _) = campaign(&scratch, &script, true, false);
    let current = root.join("current");
    // Missing.
    fs::remove_file(&current).unwrap();
    assert!(resume_all(&root, false)[0].contains("no campaign selected"));
    // Broken.
    std::os::unix::fs::symlink("does-not-exist", &current).unwrap();
    assert!(resume_all(&root, false)[0].contains("no campaign selected"));
    fs::remove_file(&current).unwrap();
    // Pointing at the state root itself, or outside it.
    std::os::unix::fs::symlink(".", &current).unwrap();
    assert!(resume_all(&root, false)[0].contains("no campaign selected"));
    fs::remove_file(&current).unwrap();
    std::os::unix::fs::symlink(scratch.path(), &current).unwrap();
    assert!(resume_all(&root, false)[0].contains("no campaign selected"));
    std::thread::sleep(Duration::from_millis(200));
    assert!(!marker.exists());
}
