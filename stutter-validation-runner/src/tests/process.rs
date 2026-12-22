use std::fs;

use super::{Scratch, authorization, envelope};
use crate::{
    model::{ErrorCode, LiveSuite, Request},
    process::{
        plan_live_suite, plan_scheduler_burst, rewrite_privileged_plan, stutter_path,
        verify_pinned, xtask_path,
    },
};

fn suite(suite: LiveSuite, seconds: Option<u64>, rounds: Option<u32>) -> Request {
    Request::ExecuteLiveSuite {
        suite,
        attempt: 3,
        seconds,
        rounds,
        benefit: None,
        mutation: None,
    }
}

#[test]
fn paths_derive_from_the_authorization_never_from_the_request() {
    let auth = authorization("/work/stutter");
    let plan = plan_live_suite(
        &auth,
        &envelope(
            "live-observation",
            suite(LiveSuite::Observation, Some(20), None),
        ),
    )
    .unwrap();
    assert_eq!(plan.program, xtask_path(&auth));
    assert_eq!(
        plan.program,
        std::path::Path::new("/work/stutter/target/debug/xtask")
    );
    assert_eq!(
        plan.args,
        [
            "live-acceptance",
            "observation",
            "--stutter-bin",
            "/work/stutter/target/debug/stutter",
            "--out",
            "/work/stutter/.llm-runs/validation/core-abc1234-1/attempts/live-observation/0003/raw",
            "--seconds",
            "20",
        ]
    );
    assert_eq!(plan.cwd, std::path::Path::new("/work/stutter"));
    assert_eq!(plan.path_env, "/usr/bin:/bin");
    assert_eq!(
        stutter_path(&auth),
        std::path::Path::new("/work/stutter/target/debug/stutter")
    );
}

#[test]
fn root_execution_rewrites_program_and_embedded_binary_paths_to_campaign_snapshots() {
    let auth = authorization("/work/stutter");
    let plan = plan_live_suite(
        &auth,
        &envelope(
            "live-observation",
            suite(LiveSuite::Observation, Some(20), None),
        ),
    )
    .unwrap();

    let rewritten = rewrite_privileged_plan(&auth, &plan).unwrap();

    assert_eq!(
        rewritten.program,
        std::path::Path::new("/var/lib/stutter/service-bin-1000/core-abc1234-1/xtask")
    );
    let stutter_arg = rewritten
        .args
        .windows(2)
        .find(|pair| pair[0] == "--stutter-bin")
        .unwrap();
    assert_eq!(
        stutter_arg[1],
        "/var/lib/stutter/service-bin-1000/core-abc1234-1/stutter"
    );
    assert!(
        !rewritten
            .args
            .iter()
            .any(|arg| arg.starts_with("/work/stutter/target/debug/"))
    );

    let mut mutation_auth = authorization("/work/stutter");
    mutation_auth.controller = crate::model::ControllerKind::MutationGraduation;
    mutation_auth.campaign_id = "mut-cpu-affinity-profile-abc1234-1".to_owned();
    let mutation_plan = plan_live_suite(
        &mutation_auth,
        &envelope(
            "mutation-observation",
            suite(LiveSuite::Observation, Some(20), None),
        ),
    )
    .unwrap();
    let mutation_rewritten = rewrite_privileged_plan(&mutation_auth, &mutation_plan).unwrap();
    assert_eq!(
        mutation_rewritten.program,
        std::path::Path::new(
            "/var/lib/stutter/service-bin-1000/mut-cpu-affinity-profile-abc1234-1/xtask"
        )
    );
}

#[test]
fn each_suite_gets_only_the_arguments_it_takes() {
    let auth = authorization("/r");
    let args = |s, seconds, rounds| {
        plan_live_suite(&auth, &envelope("t", suite(s, seconds, rounds)))
            .unwrap()
            .args
    };
    assert!(
        args(LiveSuite::Overhead, Some(20), Some(12))
            .windows(2)
            .any(|w| w == ["--rounds", "12"])
    );
    assert!(
        !args(LiveSuite::KernelCompat, None, None)
            .iter()
            .any(|a| a == "--seconds")
    );
    assert!(args(LiveSuite::KernelCompat, None, None).contains(&"kernel-compat".to_owned()));
    assert!(
        LiveSuite::GameRunnable.needs_scheduler_priority()
            && LiveSuite::ScoreDegradation.needs_scheduler_priority()
    );
    assert!(!LiveSuite::Observation.needs_scheduler_priority());
}

#[test]
fn the_burst_plan_is_a_typed_pinned_helper_invocation() {
    let auth = authorization("/r");
    let body = Request::ExecuteSchedulerBurst {
        cpu: 2,
        burst_ms: 4,
        period_ms: 20,
        seconds: 30,
    };
    let plan = plan_scheduler_burst(&auth, &envelope("score-runnable", body)).unwrap();
    assert_eq!(plan.program, xtask_path(&auth));
    assert_eq!(
        plan.args,
        [
            "live-burst",
            "--burst-ms",
            "4",
            "--period-ms",
            "20",
            "--seconds",
            "30"
        ]
    );
    assert!(plan_scheduler_burst(&auth, &envelope("score-runnable", Request::Status)).is_err());
    assert!(plan_live_suite(&auth, &envelope("score-runnable", Request::Status)).is_err());
}

#[test]
fn a_modified_binary_is_never_executed() {
    let scratch = Scratch::new("pinned");
    let path = scratch.path().join("xtask");
    fs::write(&path, b"original").unwrap();
    let digest = stutter_core::hash::sha256_hex(b"original");
    verify_pinned(&path, &digest).unwrap();
    fs::write(&path, b"tampered").unwrap();
    let (code, message) = verify_pinned(&path, &digest).unwrap_err();
    assert_eq!(code, ErrorCode::ExecutionFailed);
    assert!(message.contains("pinned digest"), "{message}");
    assert!(verify_pinned(&scratch.path().join("absent"), &digest).is_err());
}

#[test]
fn ending_a_run_ends_its_whole_process_group() {
    use std::{os::unix::process::CommandExt, process::Command, time::Duration};

    use crate::{process::reap_group, sys};

    // A child that ignores TERM and a grandchild that does too, in the child's own group.
    let mut child = Command::new("sh")
        .args(["-c", "trap '' TERM; (trap '' TERM; sleep 600) & sleep 600"])
        .process_group(0)
        .spawn()
        .unwrap();
    let group = child.id();
    let mut sentinel = Command::new("sleep").arg("600").spawn().unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert!(
        sys::signal_group(group, 0).is_ok(),
        "the group should exist"
    );
    reap_group(&mut child, Duration::from_millis(300));
    assert!(
        sys::signal_group(group, 0).is_err(),
        "a group member survived"
    );
    assert!(
        sentinel.try_wait().unwrap().is_none(),
        "an unrelated process was killed"
    );
    sentinel.kill().unwrap();
    sentinel.wait().unwrap();
    assert!(
        sys::signal_group(1, 0).is_err(),
        "pid 1 must never be addressed"
    );
}

#[test]
#[ignore = "live disposable kernel cgroup; requires caller-owned delegation"]
fn live_action_end_kills_a_detached_descendant_and_spares_an_unrelated_process() {
    use std::{process::Command, time::Duration};

    let mut cgroup = crate::containment::OwnedCgroup::prepare()
        .expect("BlockedResource: caller-owned cgroup required");
    // The child starts a new session, ignores TERM and clears nothing it needs: a process group
    // cannot reach it, the owned cgroup can.
    let mut command = Command::new("sh");
    command.args([
        "-c",
        "setsid sh -c 'trap \"\" TERM; exec sleep 600' & sleep 600",
    ]);
    cgroup.attach(&mut command).unwrap();
    let mut child = command.spawn().unwrap();
    let mut sentinel = Command::new("sleep").arg("600").spawn().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    assert!(cgroup.populated().unwrap());
    let started = std::time::Instant::now();
    crate::process::contain_end_for_test(&mut cgroup, &mut child).unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    // `finish` kills, verifies the group empty and removes it: the group being gone is the proof.
    assert!(
        cgroup.populated().is_err(),
        "the owned cgroup was not removed"
    );
    assert!(
        sentinel.try_wait().unwrap().is_none(),
        "an unrelated process was killed"
    );
    sentinel.kill().unwrap();
    sentinel.wait().unwrap();
}

/// Only the two campaign binaries have a protected snapshot; any other program has none and is refused.
#[test]
fn a_privileged_plan_for_a_program_without_a_snapshot_is_refused() {
    let auth = authorization("/work/stutter");
    let mut plan = plan_live_suite(
        &auth,
        &envelope(
            "live-observation",
            suite(LiveSuite::Observation, Some(20), None),
        ),
    )
    .unwrap();
    for program in [
        "/usr/bin/sh",
        "/work/stutter/target/debug/other",
        "/work/stutter/target/release/stutter.old",
        "stutter",
    ] {
        plan.program = program.into();
        assert!(
            rewrite_privileged_plan(&auth, &plan).is_err(),
            "{program} was given a privileged launch"
        );
    }
}

#[test]
fn every_controller_kind_and_capability_route_launches_only_snapshots() {
    use crate::model::ControllerKind;

    for (controller, campaign) in [
        (ControllerKind::CoreValidation, "core-abc1234-1"),
        (
            ControllerKind::MutationGraduation,
            "mut-cpu-affinity-profile-abc1234-1",
        ),
        (ControllerKind::ServiceGraduation, "service-abc1234-1"),
    ] {
        let mut auth = authorization("/work/stutter");
        auth.controller = controller;
        auth.campaign_id = campaign.to_owned();
        let snapshots = format!("/var/lib/stutter/service-bin-1000/{campaign}/");
        let suite_plan = plan_live_suite(
            &auth,
            &envelope(
                "live-observation",
                suite(LiveSuite::Observation, Some(20), None),
            ),
        )
        .unwrap();
        // The profiling routes (suite, scheduler burst) and the privileged worker.
        for plan in [
            suite_plan,
            crate::process::plan_scheduler_burst(
                &auth,
                &envelope(
                    "burst",
                    Request::ExecuteSchedulerBurst {
                        cpu: 0,
                        burst_ms: 1,
                        period_ms: 10,
                        seconds: 1,
                    },
                ),
            )
            .unwrap(),
            crate::process::plan_privileged_worker(&auth, std::path::Path::new("/run/worker")),
        ] {
            let rewritten = rewrite_privileged_plan(&auth, &plan).unwrap();
            assert!(
                rewritten.program.starts_with(&snapshots),
                "{controller:?}: {:?}",
                rewritten.program
            );
            assert!(
                !rewritten
                    .args
                    .iter()
                    .any(|arg| arg.contains("/work/stutter/target/")),
                "{controller:?}: {:?}",
                rewritten.args
            );
        }
    }
}
