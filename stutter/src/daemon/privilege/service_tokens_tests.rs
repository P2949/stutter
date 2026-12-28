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
        applied: Vec::new(),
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
fn an_unreadable_token_ledger_leaves_the_worker_degraded_not_healthy() {
    let root = crate::test_support::TestRoot::new("corrupt-service-token-ledger");
    let service = ServiceActionService::new(&root.join("state"), 1000, None);
    let policy = crate::daemon_policy::DaemonPolicy::apply_medium_risk(
        crate::daemon_policy::ActionSource::Test,
    );
    fs::create_dir_all(root.join("state")).unwrap();
    fs::write(&service.ledger, b"[{\"schema\": ").unwrap();
    assert!(service.settle_issued_tokens(&policy).is_err());
    assert!(service.recovery_degraded());
    assert_eq!(fs::read(&service.ledger).unwrap(), b"[{\"schema\": ");
}

#[test]
fn recovery_attempts_every_issued_token_and_keeps_unresolved_entries_outstanding() {
    let root = crate::test_support::TestRoot::new("settle-all-service-tokens");
    let service = ServiceActionService::new(&root.join("state"), 1000, None);
    let policy = crate::daemon_policy::DaemonPolicy::apply_medium_risk(
        crate::daemon_policy::ActionSource::Test,
    );
    let bad = RollbackToken::CgroupRestore {
        records: vec![crate::actions::CgroupRestoreRecord::new(
            crate::actions::TaskRestoreIdentity::legacy(424_242),
            "/sys/fs/cgroup/original".into(),
        )],
        cpuset: None,
        transaction: None,
    };
    let good = RollbackToken::CpuAffinityRestoreFile {
        path: root.join("already-absent.json"),
        affected_tasks: 1,
        applied: Vec::new(),
    };
    for token in [&bad, &good] {
        service
            .record(
                token,
                &CandidatePlanRequest::from_candidate(
                    request(token.clone()).candidate,
                    crate::audit::unix_nanos_now(),
                ),
            )
            .unwrap();
    }

    let error = service.settle_issued_tokens(&policy).unwrap_err();
    assert!(format!("{error:#}").contains("outstanding worker token(s) remain unresolved"));
    assert!(service.recovery_degraded());
    let tokens: Vec<IssuedToken> =
        serde_json::from_slice(&fs::read(&service.ledger).unwrap()).unwrap();
    assert_eq!(tokens.len(), 2);
    assert!(!tokens[0].restored, "failed token must remain recoverable");
    assert!(tokens[1].restored, "later token must still be settled");
    assert_eq!(service.fence_status().unwrap().outstanding_tokens, Some(1));
}

#[test]
fn recovery_degraded_worker_keeps_status_and_settlement_available_but_denies_apply() {
    use std::{os::unix::net::UnixStream, sync::Arc, time::Instant};

    fn exchange(
        service: Arc<ServiceActionService>,
        policy: &crate::daemon_policy::DaemonPolicy,
        request: PrivilegedWorkerRequest,
    ) -> PrivilegedWorkerResponse {
        let (client, server) = UnixStream::pair().unwrap();
        let policy = policy.clone();
        let worker = std::thread::spawn(move || {
            super::super::worker::handle_privileged_worker_connection(
                server,
                service.as_ref(),
                Some(&policy),
            )
            .unwrap();
        });
        super::super::worker_protocol::write_frame(
            &client,
            &request,
            Instant::now() + std::time::Duration::from_secs(2),
        )
        .unwrap();
        let response = super::super::worker_protocol::read_frame(
            &client,
            Instant::now() + std::time::Duration::from_secs(2),
        )
        .unwrap();
        worker.join().unwrap();
        response
    }

    let root = crate::test_support::TestRoot::new("recovery-degraded-worker");
    let service = Arc::new(ServiceActionService::new(&root.join("state"), 1000, None));
    let policy = crate::daemon_policy::DaemonPolicy::apply_medium_risk(
        crate::daemon_policy::ActionSource::Test,
    );
    let token = RollbackToken::CgroupRestore {
        records: vec![crate::actions::CgroupRestoreRecord::new(
            crate::actions::TaskRestoreIdentity::legacy(424_242),
            "/sys/fs/cgroup/original".into(),
        )],
        cpuset: None,
        transaction: None,
    };
    service
        .record(
            &token,
            &CandidatePlanRequest::from_candidate(
                request(token.clone()).candidate,
                crate::audit::unix_nanos_now(),
            ),
        )
        .unwrap();
    assert!(service.recover_issued(&policy).is_err());

    let candidate = request(token).candidate;
    let apply = PrivilegedWorkerRequest::ApplyPrepared {
        plan: PrivilegedWorkerCandidatePlan::from_plan_request(
            &CandidatePlanRequest::from_candidate(candidate, crate::audit::unix_nanos_now()),
        ),
        policy: policy.clone(),
        context: Default::default(),
        max_plan_age_nanos: 1_000_000_000,
    };
    assert!(matches!(
        exchange(Arc::clone(&service), &policy, apply),
        PrivilegedWorkerResponse::Error { ref reason_code, .. }
            if reason_code == "service_recovery_degraded"
    ));
    assert!(matches!(
        exchange(
            Arc::clone(&service),
            &policy,
            PrivilegedWorkerRequest::FenceStatus,
        ),
        PrivilegedWorkerResponse::FenceStatus { report } if report.outstanding_tokens == Some(1)
    ));
    assert!(matches!(
        exchange(
            service,
            &policy,
            PrivilegedWorkerRequest::SettleIssuedTokens,
        ),
        PrivilegedWorkerResponse::Error { ref reason_code, .. }
            if reason_code == "service_rollback_unresolved"
    ));
}

#[test]
fn fabricated_token_is_refused_and_issued_restore_is_idempotent() {
    let root = crate::test_support::TestRoot::new("issued-service-token");
    let service = ServiceActionService::new(&root.join("state"), 1000, None);
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: root.join("restored-and-unlinked.json"),
        affected_tasks: 1,
        applied: Vec::new(),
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
        applied: Vec::new(),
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
        applied: Vec::new(),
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

/// Two applies that found the same original placement issue the same restore data. Only the transaction stamp keeps
/// a replayed rollback of the first from settling, and restoring, the second.
#[test]
fn a_replayed_rollback_of_a_settled_transaction_leaves_an_identical_later_one_outstanding() {
    let root = crate::test_support::TestRoot::new("replayed-service-token");
    let service = ServiceActionService::new(&root.join("state"), 1000, None);
    let unstamped = RollbackToken::CgroupRestore {
        records: Vec::new(),
        cpuset: None,
        transaction: None,
    };
    let issue = |transaction: u64| {
        let token = unstamped
            .clone()
            .for_transaction(std::num::NonZeroU64::new(transaction).unwrap());
        let plan = CandidatePlanRequest::from_candidate(
            request(token.clone()).candidate,
            crate::audit::unix_nanos_now(),
        );
        service.record(&token, &plan).unwrap();
        token
    };
    let outstanding = || service.fence_status().unwrap().outstanding_tokens;
    let settled = |token: &RollbackToken| {
        let mut tokens = service.read().unwrap();
        let digest = rollback_snapshot_digest(token);
        tokens
            .iter_mut()
            .find(|issued| rollback_snapshot_digest(&issued.token) == digest)
            .unwrap()
            .restored = true;
        service.write(&tokens).unwrap();
    };

    let first = issue(1);
    settled(&first);
    let second = issue(2);
    let replay = service.rollback(request(first)).unwrap();

    assert_eq!(replay.affected_tasks, 0);
    assert_eq!(
        outstanding(),
        Some(1),
        "the replay must not settle the later one"
    );
    assert_ne!(
        rollback_snapshot_digest(&second),
        rollback_snapshot_digest(&unstamped)
    );
    // A token issued before the stamp existed keeps the digest it was issued under.
    assert!(
        !serde_json::to_string(&unstamped)
            .unwrap()
            .contains("transaction")
    );
}
