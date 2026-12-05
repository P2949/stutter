use super::*;

#[test]
fn a_typed_prewrite_response_is_exported_with_its_request_hashes() {
    let root = crate::test_support::TestRoot::new("research-refusal-export");
    let uid = crate::syscall::geteuid();
    let service =
        ServiceActionService::new(root.path(), uid, None).with_research_export(root.path(), uid);
    let pid = std::process::id();
    let ticks =
        crate::process_tree::process_starttime_at(std::path::Path::new("/proc"), pid).unwrap();
    let mut candidate =
        crate::autotune::planning::candidate::CandidateAction::cpu_affinity_profile_for(
            crate::profiles::Profile {
                name: "research-refusal".into(),
                rules: vec![],
            },
            pid,
            crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
        );
    if let crate::autotune::planning::candidate::CandidateAction::CpuAffinityProfile { plan } =
        &mut candidate
    {
        plan.tree_starttime_ticks = Some(ticks);
    }
    let candidate = CandidatePlanRequest::from_candidate(candidate, crate::audit::unix_nanos_now());
    let request = PrivilegedWorkerRequest::ApplyPrepared {
        plan: PrivilegedWorkerCandidatePlan::from_plan_request(&candidate),
        policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
            crate::daemon_policy::ActionSource::Test,
        ),
        context: Default::default(),
        max_plan_age_nanos: 1_000_000_000,
    };
    let response = PrivilegedWorkerResponse::Error {
        reason_code: "candidate_plan_descriptor_mismatch".into(),
        message: "candidate plan descriptor does not match action payload".into(),
    };

    service.export_refusal(&request, &response);

    let export =
        std::fs::read_to_string(root.path().join(super::super::research_export::FILE)).unwrap();
    let records: Vec<serde_json::Value> = export
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["event"], "request_refused");
    assert_eq!(
        records[0]["request"],
        serde_json::to_value(request).unwrap()
    );
    assert_eq!(
        records[0]["response"],
        serde_json::to_value(response).unwrap()
    );
    assert_eq!(
        records[0]["request_sha256"],
        stutter_core::hash::sha256_hex(&serde_json::to_vec(&records[0]["request"]).unwrap())
    );
    assert_eq!(
        records[0]["response_sha256"],
        stutter_core::hash::sha256_hex(&serde_json::to_vec(&records[0]["response"]).unwrap())
    );
    assert_eq!(records[0]["process"]["pid"], pid);
    assert_eq!(records[0]["process"]["start_ticks"], ticks);
}

fn request(token: RollbackToken) -> RollbackRequest {
    RollbackRequest {
        candidate: crate::autotune::planning::candidate::CandidateAction::cpu_affinity_profile_for(
            crate::profiles::Profile {
                name: "recovery".into(),
                rules: vec![],
            },
            std::process::id(),
            crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
        ),
        token,
        policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
            crate::daemon_policy::ActionSource::Test,
        ),
        context: Default::default(),
    }
}
#[test]
fn settling_takes_no_input_and_counts_only_its_own_outstanding_tokens() {
    let root = crate::test_support::TestRoot::new("settle-service-token");
    let service = ServiceActionService::new(&root.join("state"), 1000, None);
    let policy = crate::daemon_policy::DaemonPolicy::apply_medium_risk(
        crate::daemon_policy::ActionSource::Test,
    );
    assert_eq!(service.settle_issued_tokens(&policy).unwrap(), 0);
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: root.join("restored-and-unlinked.json"),
        affected_tasks: 1,
    };
    let candidate = request(token.clone()).candidate;
    service
        .record(
            &token,
            &CandidatePlanRequest::from_candidate(candidate, crate::audit::unix_nanos_now()),
        )
        .unwrap();
    // The read-only count sees the issued token without settling it.
    assert_eq!(service.fence_status().unwrap().outstanding_tokens, Some(1));
    assert_eq!(service.fence_status().unwrap().outstanding_tokens, Some(1));
    assert_eq!(service.settle_issued_tokens(&policy).unwrap(), 1);
    assert_eq!(service.fence_status().unwrap().outstanding_tokens, Some(0));
    assert_eq!(service.settle_issued_tokens(&policy).unwrap(), 0);
}

#[test]
fn fabricated_token_is_refused_and_issued_restore_is_idempotent() {
    let root = crate::test_support::TestRoot::new("issued-service-token");
    let service = ServiceActionService::new(&root.join("state"), 1000, None);
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: root.join("restored-and-unlinked.json"),
        affected_tasks: 1,
    };
    let error = service.rollback(request(token.clone())).unwrap_err();
    assert!(format!("{error:#}").contains("service_rollback_token_not_issued"));
    let candidate = request(token.clone()).candidate;
    service
        .record(
            &token,
            &CandidatePlanRequest::from_candidate(candidate, crate::audit::unix_nanos_now()),
        )
        .unwrap();
    assert_eq!(
        service
            .rollback(request(token.clone()))
            .unwrap()
            .affected_tasks,
        0
    );
    assert_eq!(service.rollback(request(token)).unwrap().affected_tasks, 0);
    let forged = RollbackToken::CpuAffinityRestoreFile {
        path: root.join("forged.json"),
        affected_tasks: 1,
    };
    assert!(service.rollback(request(forged)).is_err());
}

#[test]
fn another_accounts_target_is_rejected_before_snapshot_or_commit() {
    use std::os::unix::fs::MetadataExt;
    let root = crate::test_support::TestRoot::new("service-target-denied-before-prepare");
    let actual_uid = fs::metadata("/proc/self").unwrap().uid();
    let service = ServiceActionService::new(root.path(), actual_uid + 1, None);
    let candidate = request(RollbackToken::CpuAffinityRestoreFile {
        path: root.join("never-created.json"),
        affected_tasks: 0,
    })
    .candidate;
    let error = service
        .apply_candidate_prepared(
            CandidateApplyRequest {
                plan: CandidatePlanRequest::from_candidate(
                    candidate,
                    crate::audit::unix_nanos_now(),
                ),
                policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
                    crate::daemon_policy::ActionSource::Test,
                ),
                context: Default::default(),
                max_plan_age_nanos: 1_000_000_000,
            },
            &mut |_| panic!("a denied target must never reach the commit barrier"),
        )
        .unwrap_err();
    assert!(format!("{error:#}").contains("bounded_service_target_uid_denied"));
    assert!(!service.ledger.exists());
    assert!(!root.join("never-created.json").exists());
}
