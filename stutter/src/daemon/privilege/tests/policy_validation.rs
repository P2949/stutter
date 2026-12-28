use super::*;

#[test]
fn privileged_worker_rejects_non_executable_candidate_plan() {
    let request = PrivilegedWorkerRequest::Apply {
        plan: PrivilegedWorkerCandidatePlan::from_plan_request(&fake_apply_request().plan),
        policy: DaemonPolicy::apply_low_risk(crate::daemon_policy::ActionSource::Test),
        context: DaemonPolicyContext::default(),
        max_plan_age_nanos: 1_000_000_000,
    };

    let response = execute_privileged_worker_request(request, &FakeWorkerService::default());

    let PrivilegedWorkerResponse::Error { reason_code, .. } = response else {
        panic!("expected worker error");
    };
    assert_eq!(
        reason_code,
        "privileged_worker_candidate_plan_not_executable"
    );
}

#[test]
fn privileged_action_service_rejects_stale_candidate_plan_before_execution() {
    let service = InProcessPrivilegedActionService::default();
    let mut request = fake_apply_request();
    request.plan.created_unix_nanos = 1;
    request.max_plan_age_nanos = 1;

    let err = service.apply_candidate(request).unwrap_err().to_string();

    assert!(err.contains("stale_candidate_plan"));
}

#[test]
fn caller_cannot_disable_candidate_plan_freshness_check() {
    let service = InProcessPrivilegedActionService::default();
    let mut request = fake_apply_request();
    request.plan.created_unix_nanos = 1;
    request.max_plan_age_nanos = 0;

    let err = service.apply_candidate(request).unwrap_err().to_string();

    assert!(err.contains("stale_candidate_plan"));
}

#[test]
fn privileged_action_service_rechecks_descriptor_integrity() {
    let service = InProcessPrivilegedActionService::default();
    let mut request = fake_apply_request();
    request.plan.descriptor.action_kind = "nice".to_owned();

    let err = service.apply_candidate(request).unwrap_err().to_string();

    assert!(err.contains("candidate_plan_descriptor_mismatch"));
}

#[test]
fn privileged_action_service_rejects_payload_without_evidence() {
    let service = InProcessPrivilegedActionService::default();
    let mut request = fake_apply_request();
    request.plan.evidence_count = 0;

    let err = service.apply_candidate(request).unwrap_err().to_string();

    assert!(err.contains("candidate_plan_missing_evidence"));
}

#[test]
fn target_revalidation_accepts_valid_task_identity() {
    let proc_root = temp_proc_root("valid");
    write_expected_task(&proc_root, 100, 200, "worker", 12345);
    let candidate = nice_candidate(target(200, 100, "worker", 12345));

    revalidate_candidate_targets(&candidate, &proc_root).unwrap();

    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn target_revalidation_rejects_missing_tid() {
    let proc_root = temp_proc_root("missing");
    let candidate = nice_candidate(target(200, 100, "worker", 12345));

    let err = revalidate_candidate_targets(&candidate, &proc_root)
        .unwrap_err()
        .to_string();

    assert!(err.contains("target_revalidation_missing_tid"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn target_revalidation_rejects_reused_tid_starttime() {
    let proc_root = temp_proc_root("reused");
    write_expected_task(&proc_root, 100, 200, "worker", 99999);
    let candidate = nice_candidate(target(200, 100, "worker", 12345));

    let err = revalidate_candidate_targets(&candidate, &proc_root)
        .unwrap_err()
        .to_string();

    assert!(err.contains("target_revalidation_starttime_mismatch"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn target_revalidation_rejects_process_pid_mismatch() {
    let proc_root = temp_proc_root("pid-mismatch");
    write_top_level_task(&proc_root, 201, 200, "worker", 12345);
    let candidate = nice_candidate(target(200, 100, "worker", 12345));

    let err = revalidate_candidate_targets(&candidate, &proc_root)
        .unwrap_err()
        .to_string();

    assert!(err.contains("target_revalidation_process_pid_mismatch"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn target_revalidation_rejects_comm_mismatch() {
    let proc_root = temp_proc_root("comm-mismatch");
    write_expected_task(&proc_root, 100, 200, "other", 12345);
    let candidate = nice_candidate(target(200, 100, "worker", 12345));

    let err = revalidate_candidate_targets(&candidate, &proc_root)
        .unwrap_err()
        .to_string();

    assert!(err.contains("target_revalidation_comm_mismatch"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn privileged_apply_revalidates_targets_before_execution() {
    let proc_root = temp_proc_root("service-comm-mismatch");
    write_expected_task(&proc_root, 100, 200, "other", 12345);
    let service = InProcessPrivilegedActionService::with_proc_root(&proc_root);
    let request = nice_apply_request(nice_candidate(target(200, 100, "worker", 12345)));

    let err = service.apply_candidate(request).unwrap_err().to_string();

    assert!(err.contains("target_revalidation_comm_mismatch"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn privileged_worker_plan_rejects_empty_action_id() {
    let request = fake_apply_request();
    let mut wire = PrivilegedWorkerCandidatePlan::from_plan_request(&request.plan);

    wire.descriptor.action_id = crate::actions::ActionId::new("");
    wire.plan_file.descriptor.action_id = crate::actions::ActionId::new("");

    let err = wire
        .into_plan_request()
        .expect_err("empty action id should be rejected");

    let typed = err
        .downcast_ref::<crate::daemon::privilege::PrivilegedWorkerError>()
        .expect("expected typed privileged worker error");

    assert_eq!(
        typed.reason_code(),
        "privileged_worker_invalid_action_descriptor"
    );
    assert!(err.to_string().contains("ActionId cannot be empty"));
}

#[test]
fn affinity_wire_preserves_root_starttime_and_worker_refuses_replacement() {
    let proc_root = temp_proc_root("affinity-root-replaced");
    write_expected_task(&proc_root, 100, 100, "Game.exe", 12345);
    let mut candidate = CandidateAction::cpu_affinity_profile_for(
        crate::profiles::Profile {
            name: "identity".into(),
            rules: vec![],
        },
        100,
        crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
    );
    if let CandidateAction::CpuAffinityProfile { plan } = &mut candidate {
        plan.tree_starttime_ticks = Some(12345);
    }
    let request = CandidatePlanRequest::from_candidate(candidate, crate::audit::unix_nanos_now());
    let wire = PrivilegedWorkerCandidatePlan::from_plan_request(&request);
    let wire: PrivilegedWorkerCandidatePlan =
        serde_json::from_slice(&serde_json::to_vec(&wire).unwrap()).unwrap();
    let candidate = wire.into_plan_request().unwrap().candidate;
    revalidate_candidate_targets(&candidate, &proc_root).unwrap();
    write_expected_task(&proc_root, 100, 100, "Game.exe", 12346);
    let error = revalidate_candidate_targets(&candidate, &proc_root).unwrap_err();
    assert!(format!("{error:#}").contains("target_revalidation_starttime_mismatch"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn a_vanished_or_replaced_target_is_a_typed_pre_write_abort() {
    use crate::actions::precommit::{AbortReason, AbortedBeforeMutation};
    let gone_root = temp_proc_root("typed-missing");
    let candidate = nice_candidate(target(200, 100, "worker", 12345));
    let gone = revalidate_candidate_targets(&candidate, &gone_root).unwrap_err();
    assert_eq!(
        AbortedBeforeMutation::in_chain(&gone).unwrap().reason,
        AbortReason::TargetGone
    );
    let reused_root = temp_proc_root("typed-reused");
    write_expected_task(&reused_root, 100, 200, "worker", 99999);
    let reused = revalidate_candidate_targets(&candidate, &reused_root).unwrap_err();
    assert_eq!(
        AbortedBeforeMutation::in_chain(&reused).unwrap().reason,
        AbortReason::TargetReplaced
    );
    fs::remove_dir_all(gone_root).ok();
    fs::remove_dir_all(reused_root).ok();
}

#[test]
fn an_unreadable_target_is_unknown_not_gone_and_never_a_stale_candidate() {
    use crate::actions::precommit::AbortedBeforeMutation;
    let proc_root = temp_proc_root("typed-unreadable");
    // `/proc/100/task/200/stat` exists but cannot be read as a file: its state is unknown.
    fs::create_dir_all(proc_root.join("100/task/200/stat")).unwrap();
    let candidate = nice_candidate(target(200, 100, "worker", 12345));
    let error = revalidate_candidate_targets(&candidate, &proc_root).unwrap_err();
    assert!(
        AbortedBeforeMutation::in_chain(&error).is_none(),
        "{error:#}"
    );
    assert!(format!("{error:#}").contains("target_revalidation_unreadable"));
    fs::remove_dir_all(proc_root).ok();
}

#[test]
fn caller_cannot_extend_the_candidate_plan_age_limit() {
    let service = InProcessPrivilegedActionService::default();
    let mut request = fake_apply_request();
    request.plan.created_unix_nanos = crate::audit::unix_nanos_now() - 31_000_000_000;
    request.max_plan_age_nanos = u128::MAX;

    let err = service.apply_candidate(request).unwrap_err().to_string();

    assert!(err.contains("stale_candidate_plan"), "{err}");
    assert!(err.contains("30000000000"), "{err}");
}

#[test]
fn a_future_dated_candidate_plan_is_refused_on_both_paths() {
    let service = InProcessPrivilegedActionService::default();
    for created in [crate::audit::unix_nanos_now() + 60_000_000_000, u128::MAX] {
        let mut request = fake_apply_request();
        request.plan.created_unix_nanos = created;

        let dry_run = service.dry_run_candidate(request.clone()).unwrap_err();
        let apply = service.apply_candidate(request).unwrap_err();

        for err in [dry_run.to_string(), apply.to_string()] {
            assert!(err.contains("future_dated_candidate_plan"), "{err}");
        }
    }
}

#[test]
fn a_session_critical_process_and_its_helpers_are_refused_at_the_worker() {
    let proc_root = temp_proc_root("session-critical");
    let compositor = proc_root.join("compositor-binary");
    let game = proc_root.join("game-binary");
    fs::write(&compositor, "").unwrap();
    fs::write(&game, "").unwrap();
    for (pid, ppid, comm, executable) in [
        (300, 1, "gamescope", &compositor),
        (301, 300, "helper", &compositor),
        (302, 300, "game", &game),
    ] {
        write_expected_task(&proc_root, pid, pid, comm, 12345);
        let dir = proc_root.join(pid.to_string());
        fs::write(
            dir.join("status"),
            format!("Name:\t{comm}\nTgid:\t{pid}\nPPid:\t{ppid}\n"),
        )
        .unwrap();
        std::os::unix::fs::symlink(executable, dir.join("exe")).unwrap();
    }

    for (pid, comm) in [(300, "gamescope"), (301, "helper")] {
        let candidate = nice_candidate(target(pid, pid, comm, 12345));
        let error = revalidate_candidate_targets(&candidate, &proc_root).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("target_revalidation_session_critical"),
            "{pid}: {error}"
        );
    }
    let launched = nice_candidate(target(302, 302, "game", 12345));
    revalidate_candidate_targets(&launched, &proc_root).unwrap();

    fs::remove_dir_all(proc_root).ok();
}
