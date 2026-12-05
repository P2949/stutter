//! The diagnosis cases through the whole funnel: the stand-in game's readings reach the real resident observer while the
//! campaign's own load runs, and each case's record is derived from them by the production path. With readings that
//! show the condition the cases are scored; with readings that do not, the same campaign refuses them for that reason.

use std::{cell::Cell, collections::BTreeMap, os::unix::fs::PermissionsExt};

use super::*;
use crate::{
    autotune::research::{
        Treatment,
        child_study::{Stage, plan},
        driver_attempts::tests::baseline_campaign::six::{self, POLL_FEED},
        oracle_cases::{diagnosis_campaign::CaseRecord, diagnosis_case::DiagnosisCase},
    },
    metrics::{IntervalRecord, LatencyHistogram},
    process_tree::TaskClass,
};

/// How many polls an attempt of a case stays running, so the load is charged CPU time and the readings accumulate.
const POLLS: u32 = 3;

fn feed(
    parent: &ResearchIntentV1,
    shows: bool,
    lost: u64,
) -> impl FnMut(&AttemptSlot, Option<Treatment>) -> bool + use<> {
    let cases: BTreeMap<String, DiagnosisCase> = plan(parent)
        .unwrap()
        .into_iter()
        .filter_map(|study| match study.stage {
            Stage::Diagnosis(case) => Some((study.study_sha256, case)),
            _ => None,
        })
        .collect();
    // The control that runs its own loaded session is fed by that session, not here.
    let controls: std::collections::BTreeSet<String> = plan(parent)
        .unwrap()
        .into_iter()
        .filter(|study| matches!(study.stage, Stage::PressureControl(_)))
        .map(|study| study.study_sha256)
        .collect();
    let polls = Cell::new(0u32);
    move |_, treatment| {
        let Some(study) = six::child() else {
            return false;
        };
        if controls.contains(&study) {
            return false;
        }
        // Every other child is observed too, with readings that show nothing: G3 needs the resident observer to have watched
        // every measuring attempt, not only the diagnosis cases.
        let case = cases
            .get(&study)
            .copied()
            .unwrap_or(DiagnosisCase::Separated);
        let Some(observer) = OBSERVER.with(|slot| slot.borrow().clone()) else {
            return false;
        };
        let seen = polls.get();
        if seen >= POLLS {
            polls.set(0);
            return false;
        }
        polls.set(seen + 1);
        let treated = treatment == Some(Treatment::On);
        let mut observer = observer.lock().unwrap();
        let (Some(started), Some(target)) = (observer.started_unix(), observer.target()) else {
            return false;
        };
        let at = started + 1 + u64::from(seen);
        let delay = if shows && treated && case == DiagnosisCase::Contention {
            9_000_000
        } else {
            1_000_000
        };
        let mut histogram = LatencyHistogram::new();
        for _ in 0..400 {
            histogram.record(delay);
        }
        let record = IntervalRecord {
            elapsed_ms: at * 1_000,
            process_pid: Some(target.pid.as_u32()),
            class: TaskClass::Game,
            samples: 400,
            max_ns: delay,
            histogram: histogram.snapshot(),
            psi_read: true,
            ..Default::default()
        };
        // Every attempt is watched for as many readings as the verifier needs of any measured attempt.
        for repeat in 0..12 {
            observer.observe_intervals_at(
                std::slice::from_ref(&record),
                if repeat == 0 && treated && case == DiagnosisCase::Contention {
                    lost
                } else {
                    0
                },
                at,
            );
        }
        let busy = if shows && treated && case == DiagnosisCase::GpuSaturated {
            99
        } else {
            30
        };
        for _ in 0..12 {
            observer.observe_gpu_at(
                &crate::recorder::GpuSample {
                    render_node: Some("renderD128".into()),
                    gpu_busy_percent: Some(busy),
                    ..Default::default()
                },
                at,
            );
        }
        // The writer shares the game's device, and the game's own I/O overlaps appear only beside it.
        if shows && treated && case == DiagnosisCase::BlockIo {
            observer.observe_block_io(&crate::recorder::BlockIoRecord {
                elapsed_ms: at * 1_000,
                tid: stutter_core::ids::Tid::new(target.pid.as_u32()),
                correlation_basis: std::borrow::Cow::Borrowed("tid"),
                dev: 0x0801_0000,
                nr_sector: 128,
                sector: 4_096 + u64::from(seen) * 128,
                duration_ns: 4_000_000,
                timestamp_ns: at * 1_000_000_000,
                rwbs: "R".to_owned(),
            });
        }
        // The controller looks at the game each poll, and says what the case's truth is when the readings show it.
        observer.observe_decision(Some(target.pid.as_u32()), Some(&Default::default()));
        if shows && treated {
            match case {
                DiagnosisCase::Contention => observer
                    .observe_diagnosis(&[crate::diagnosis::StutterCause::GameThreadSchedulerDelay]),
                DiagnosisCase::GpuSaturated => {
                    observer.observe_diagnosis(&[crate::diagnosis::StutterCause::GpuBoundCandidate])
                }
                DiagnosisCase::BlockIo => {
                    observer.observe_diagnosis(&[crate::diagnosis::StutterCause::BlockIoCandidate])
                }
                _ => {}
            }
        }
        for _ in 0..12 {
            observer.observe_load_at(at);
        }
        drop(observer);
        // Long enough for the load's workers to be charged CPU time.
        std::thread::sleep(std::time::Duration::from_millis(60));
        true
    }
}

/// Every case's record the campaign wrote, by case.
fn records(run_of: &Campaign) -> BTreeMap<DiagnosisCase, CaseRecord> {
    let studies = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run_of.campaign)
    ))
    .unwrap()
    .join("studies");
    std::fs::read_dir(studies)
        .unwrap()
        .filter_map(|study| {
            let bytes = std::fs::read(study.unwrap().path().join("diagnosis-case.json")).ok()?;
            let record: CaseRecord = serde_json::from_slice(&bytes).ok()?;
            Some((record.case, record))
        })
        .collect()
}

fn campaign(shows: bool, lost: u64) -> Campaign {
    PRESSURE_FIXTURE.with(|flag| flag.set(true));
    DIAGNOSIS_CASES.with(|flag| flag.set(true));
    let mut run_of = build_campaign(None, None);
    DIAGNOSIS_CASES.with(|flag| flag.set(false));
    let mut feeder = feed(&run_of.parent, shows, lost);
    POLL_FEED.with(|slot| *slot.borrow_mut() = Some(Box::new(move |s, t| feeder(s, t))));
    run(&mut run_of);
    POLL_FEED.with(|slot| *slot.borrow_mut() = None);
    PRESSURE_FIXTURE.with(|flag| flag.set(false));
    run_of
}

#[test]
fn readings_that_show_the_conditions_score_the_cases_and_the_same_run_without_them_refuses_them() {
    use DiagnosisCase::{BlockIo, CleanIdle, Contention, GpuSaturated, Separated};
    let run_shown = campaign(true, 0);
    let shown = records(&run_shown);
    let row = |case| shown[&case].row.as_ref().expect("a scored case has a row");
    // The negative control abstains; the contended game is explained by runnable delay, the saturated GPU by the GPU.
    assert!(row(CleanIdle).abstained);
    assert_eq!(row(Contention).reported, ["runnable_delay"]);
    assert!(!row(GpuSaturated).reported.is_empty() && !row(GpuSaturated).abstained);
    // What the host cannot show stays unscored for its own reason (no separate cores here); the writer on the game's device is scored.
    assert_eq!(
        shown[&Separated].refused.as_deref(),
        Some("BlockedNoSeparateCores")
    );
    assert_eq!(row(BlockIo).reported, ["io_pressure"]);
    // Each scored case carries what its two attempts measured, and the independent replay accepts the whole campaign.
    assert!(shown[&Contention].measured.is_some());
    let verified = verify_all(&run_shown);
    assert!(
        verified
            .children
            .iter()
            .all(|child| child.problem.is_none()),
        "{:#?}",
        verified.children
    );

    // A case record whose row is not what its own archived windows give is found by the same replay.
    let studies = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run_shown.campaign)
    ))
    .unwrap()
    .join("studies");
    let case_file = std::fs::read_dir(studies)
        .unwrap()
        .map(|study| study.unwrap().path().join("diagnosis-case.json"))
        .find(|path| {
            std::fs::read_to_string(path).is_ok_and(|text| text.contains("runnable_delay"))
        })
        .expect("the contention case record");
    let text = std::fs::read_to_string(&case_file).unwrap();
    std::fs::set_permissions(&case_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&case_file, text.replace("runnable_delay", "gpu_bound")).unwrap();
    assert!(
        verify_all(&run_shown)
            .children
            .iter()
            .any(|child| child.problem.is_some()),
        "a forged row must not verify"
    );

    // The same campaign with readings that do not show the conditions: the negative control is still scored, the
    // others are refused because the matched attempts did not differ, never scored from the load having started.
    let quiet = records(&campaign(false, 0));
    assert!(quiet[&CleanIdle].row.is_some());
    assert_eq!(
        quiet[&Contention].refused.as_deref(),
        Some("DiagnosisNoRunnableContrast")
    );
    assert_eq!(
        quiet[&GpuSaturated].refused.as_deref(),
        Some("DiagnosisGpuNotSaturated")
    );
    assert_eq!(
        quiet[&BlockIo].refused.as_deref(),
        Some("DiagnosisNoIoContrast")
    );
    assert!(quiet[&Contention].row.is_none() && quiet[&GpuSaturated].row.is_none());
}

/// The runtime's event source dropping events during the treated attempt is a lost source: the window is incomplete,
/// so the case is refused for that reason even though the readings that did arrive show the condition.
#[test]
fn a_source_that_lost_events_in_the_treated_attempt_leaves_its_case_unscored() {
    use DiagnosisCase::{CleanIdle, Contention};
    let lossy = records(&campaign(true, 7));
    assert_eq!(
        lossy[&Contention].refused.as_deref(),
        Some("DiagnosisWindowIncomplete")
    );
    assert!(lossy[&Contention].row.is_none());
    // The attempts that lost nothing are unaffected.
    assert!(lossy[&CleanIdle].row.is_some());
}

/// Every stage in one campaign: six builds through the comparisons, a feature, an action the controller leaves alone and
/// its control, and the diagnosis cases with readings that show their conditions, with one attempt interrupted by the
/// desktop and retried. Every study is decided, the scored cases are the ones the readings support, and the whole
/// campaign verifies independently inside one budget.
#[test]
fn one_campaign_with_every_stage_scores_its_cases_survives_an_interruption_and_verifies() {
    use crate::autotune::research::child_study::StudyResult;
    crate::autotune::research::driver_attempts::tests::baseline_campaign::coherent::COHERENT_ATTEMPTS
        .with(|flag| flag.set(true));
    crate::autotune::research::resident_observer::cgroup::TEST_CGROUP
        .with(|slot| *slot.borrow_mut() = Some("/user.slice/fixture-game.scope".to_owned()));
    PRESSURE_FIXTURE.with(|flag| flag.set(true));
    SIX_BUILDS.with(|flag| flag.set(true));
    DIAGNOSIS_CASES.with(|flag| flag.set(true));
    let mut run_of = build_campaign(
        None,
        Some(crate::autotune::research::ResearchFactor::NtSync),
    );
    SIX_BUILDS.with(|flag| flag.set(false));
    DIAGNOSIS_CASES.with(|flag| flag.set(false));
    let mut feeder = feed(&run_of.parent, true, 0);
    POLL_FEED.with(|slot| *slot.borrow_mut() = Some(Box::new(move |s, t| feeder(s, t))));
    six::interrupt_after(40);
    run(&mut run_of);
    POLL_FEED.with(|slot| *slot.borrow_mut() = None);
    PRESSURE_FIXTURE.with(|flag| flag.set(false));
    assert!(
        !six::interruption_pending(),
        "the interruption was injected"
    );
    assert_eq!(run_of.parent.tools.len(), 6);
    let dispositions = run_of.driver.dispositions();
    // Two distinct causal positives are scored from the campaign's own sealed records: runnable delay from the contended game
    // and, with the writer on the game's device, device-qualified I/O pressure; the clean and GPU controls are scored too,
    // and only the host's own ruling out of the separated control is left out.
    let scored = records(&run_of);
    let reported = |case| {
        scored[&case]
            .row
            .as_ref()
            .map(|row| row.reported.clone())
            .unwrap_or_default()
    };
    assert_eq!(reported(DiagnosisCase::Contention), ["runnable_delay"]);
    assert_eq!(reported(DiagnosisCase::BlockIo), ["io_pressure"]);
    assert!(scored[&DiagnosisCase::BlockIo].setup.shared_device == Some(true));
    assert!(
        scored[&DiagnosisCase::CleanIdle]
            .row
            .as_ref()
            .unwrap()
            .abstained
    );
    assert!(!reported(DiagnosisCase::GpuSaturated).is_empty());
    assert!(
        dispositions.iter().all(|d| d.result.is_some()),
        "{dispositions:#?}"
    );
    for study in &dispositions {
        let expected = match study.stage {
            Stage::Action(_) => (StudyResult::Unqualified, "ActionNotIndicated"),
            Stage::Diagnosis(DiagnosisCase::Separated) => {
                (StudyResult::Unqualified, "DiagnosisConditionUnproven")
            }
            _ => (StudyResult::Qualified, ""),
        };
        assert_eq!(
            (study.result, study.reason.as_str()),
            (Some(expected.0), expected.1),
            "{study:?}"
        );
    }
    let verified = verify_all(&run_of);
    // Every measuring child is observed by the resident runtime and its observation seals and verifies, the action study
    // included (its stand-in controller seals the observation it derives from the windows it writes).
    assert_eq!(verified.resident_summary(), Ok(()));
    assert_eq!(verified.budget_problem, None);
    assert!(
        verified
            .children
            .iter()
            .all(|child| child.problem.is_none()),
        "{:#?}",
        verified.children
    );
    assert!(verified.actions_restored(&dispositions));
    let campaign_dir = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run_of.campaign)
    ))
    .unwrap();
    // The controller keeps the campaign's frozen intent in its directory; the matrix is bound to it.
    if !campaign_dir.join("intent.json").exists() {
        std::fs::write(
            campaign_dir.join("intent.json"),
            serde_json::to_vec(&run_of.parent).unwrap(),
        )
        .unwrap();
        std::fs::set_permissions(
            campaign_dir.join("intent.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    let frozen_obligations: crate::autotune::research::fault_matrix::ObligationPlanV1 =
        serde_json::from_slice(
            &std::fs::read(campaign_dir.join("child-studies/fault-obligations.json")).unwrap(),
        )
        .unwrap();
    assert_eq!(
        frozen_obligations,
        crate::autotune::research::fault_matrix::ObligationPlanV1::for_intent(&run_of.parent)
            .unwrap(),
        "the interrupted composed campaign retains its intent-derived G6 schedule"
    );
    assert_eq!(frozen_obligations.obligations.len(), 10);
    for class in crate::autotune::research::fault_matrix::DESTRUCTIVE_CLASSES {
        assert_eq!(
            frozen_obligations
                .obligations
                .iter()
                .find(|obligation| obligation.case_id == class)
                .unwrap()
                .disposition,
            crate::autotune::research::fault_matrix::ObligationDisposition::FixtureOnly
        );
    }
    for class in [
        "launch_cancellation_bounded",
        "focus_interruption_cancels_and_restores",
    ] {
        assert_eq!(
            frozen_obligations
                .obligations
                .iter()
                .find(|obligation| obligation.case_id == class)
                .unwrap()
                .disposition,
            crate::autotune::research::fault_matrix::ObligationDisposition::BlockedNoComparableLongWorkUnit
        );
    }
    // The campaign's own raw fixture observations go through the real gate evaluator. Nothing physical was supplied, so no
    // gate that stands on physical evidence is accepted, and the gates that stand on the children' own verified evidence are
    // not blocked by them.
    let children_verified = verified
        .children
        .iter()
        .all(|child| child.problem.is_none());
    // A simulated controller: a real private socket in a private directory held under the controller's flock.
    let controller = crate::autotune::research::control_socket::tests::server();
    let verdicts = crate::autotune::research::gate_verdict::gates(
        &crate::autotune::research::gate_verdict::GateInputs {
            raw_files_verified: true,
            loaded_runtime_qualified: verified.runtime_qualified(),
            child_studies: &dispositions,
            child_reports_verified: children_verified,
            restoration_verified: verified.actions_restored(&dispositions),
            health_blocked: false,
            telemetry: verified.telemetry_summary(),
            replication: verified.holdout_replication(&dispositions),
            fault_matrix: Err("NoFaultMatrixReceipt"),
            pressure_control: {
                let digest = run_of.parent.digest().unwrap();
                crate::autotune::research::pressure_control::status(
                    &run_of.campaign,
                    &verified.qualified_controls(&dispositions),
                    (&digest, &run_of.parent.boot_id),
                    (
                        run_of.parent.issued_unix_seconds,
                        run_of.parent.deadline_unix_seconds,
                    ),
                    &crate::autotune::research::deploy_receipt::own_binary_sha256().unwrap(),
                    run_of.parent.deadline_unix_seconds,
                )
            },
            resident_observation: crate::autotune::research::oracle_cases::resident_gate(
                Some(&verified),
                || {
                    crate::autotune::research::oracle_cases::diagnosis_campaign::evaluate_reconstructed(
                        &run_of.campaign,
                        &run_of.parent,
                    )
                },
            ),
            protected_state: simulated_protected_state_status(),
            hardware: simulated_hardware_status(),
            control_socket: crate::autotune::research::control_socket::inspect(
                controller.dir.path(),
                crate::syscall::geteuid(),
            ),
            deployment_attested: simulated_deployment_attested(),
            lease: Some(simulated_lease_facts(&run_of.parent)),
            host: Some(crate::autotune::research::host_baseline::tests::facts(
                &run_of.parent,
            )),
        },
    );
    let verdict = |gate: &str| verdicts.iter().find(|v| v.gate == gate).expect(gate);
    // What the children's own verified evidence can carry stands: the comparison funnel (G4) and the features (G7).
    for gate in ["G0", "G1", "G2", "G3", "G4", "G5", "G7", "G8", "G9"] {
        assert!(
            verdict(gate).accepted && verdict(gate).blockers.is_empty(),
            "{gate}: {:?}",
            verdict(gate)
        );
    }
    // Every other gate is blocked, and only by what the fixture does not supply (host, hardware, lease, socket, protected
    // state, deployment, fault matrix, owned-pressure control, resident observation, holdout replication, the loaded
    // runtime) or by a gate that is: a fixture never yields a physical acceptance.
    let physical = [
        "HostNotInspected",
        "HardwareNotRecorded",
        "LeaseNotInspected",
        "ControlSocketNotInspected",
        "LoadedRuntimeUnproven",
        "ProtectedStateNotRecorded",
        "ResidentObservationNotCollected",
        "NoPressureControl",
        "NoFaultMatrixReceipt",
        "DeploymentNotAttested",
        "HoldoutReplicationMissing",
        "G2NotAccepted",
        "G5NotAccepted",
    ];
    let found = verdict("G6");
    assert!(!found.accepted && !found.blockers.is_empty(), "{found:?}");
    assert!(
        found.blockers.iter().all(|b| physical.contains(b)),
        "{found:?}"
    );
    destructive_fixtures_are_kept_and_the_matrix_stays_unattested(&campaign_dir);
    // Negative variants of the same campaign: a forged case row, an understated spend and a missing spend record are each
    // found by the independent replay, none of them accepted as the campaign it was.
    let studies = campaign_dir.join("studies");
    let case_file = std::fs::read_dir(&studies)
        .unwrap()
        .map(|study| study.unwrap().path().join("diagnosis-case.json"))
        .find(|path| std::fs::read_to_string(path).is_ok_and(|t| t.contains("runnable_delay")))
        .expect("the contention case record");
    let original = std::fs::read_to_string(&case_file).unwrap();
    std::fs::set_permissions(&case_file, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&case_file, original.replace("runnable_delay", "gpu_bound")).unwrap();
    assert!(
        verify_all(&run_of)
            .children
            .iter()
            .any(|c| c.problem.is_some()),
        "a forged row must not verify"
    );
    std::fs::write(&case_file, &original).unwrap();
    let budget = std::fs::read_dir(&studies)
        .unwrap()
        .map(|study| study.unwrap().path().join("budget.json"))
        .next()
        .unwrap();
    let kept = std::fs::read(&budget).unwrap();
    let mut spent: crate::autotune::research::campaign_budget::Spent =
        serde_json::from_slice(&kept).unwrap();
    spent.evidence_bytes -= 1;
    std::fs::set_permissions(&budget, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&budget, serde_json::to_vec(&spent).unwrap()).unwrap();
    assert!(verify_all(&run_of).budget_problem.is_some());
    std::fs::remove_file(&budget).unwrap();
    assert!(verify_all(&run_of).budget_problem.is_some());
}

/// G0's hardware input from the real producers over a simulated host: the baseline is recorded before the campaign and the
/// status replays it against the host as read afterwards. Nothing here is physical evidence of the real machine.
fn simulated_hardware_status() -> Result<(), &'static str> {
    let host = crate::autotune::research::host_hardware::tests::fake();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "a".repeat(64);
    crate::autotune::research::host_hardware::record_baseline(&host.roots, &study, uid, &campaign)
        .unwrap();
    crate::autotune::research::host_hardware::status(&host.roots, &study, uid, &campaign)
}

/// G2's protected-state input from the real producers over simulated saves: the baseline is fingerprinted before the campaign,
/// the unchanged state is sealed at finalization and the status replays both. Simulated saves, not the player's.
fn simulated_protected_state_status() -> Result<(), &'static str> {
    use crate::autotune::research::protected_state as state;
    let steam = state::tests::steam();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "b".repeat(64);
    state::record_baseline(&steam.steamapps, &study, uid, &campaign).unwrap();
    state::seal_unchanged(&steam.steamapps, &study, uid, &campaign, 1_000)?;
    state::sealed(&study, uid, &campaign)?;
    state::status(&steam.steamapps, &study, uid, &campaign)
}

/// G8's input from the real producer over a simulated deployment: a healthy two-unit receipt for the verifying build,
/// bound to the campaign source that build froze, read from a study directory. Not a deployment of the real machine.
fn simulated_deployment_attested() -> bool {
    use crate::autotune::research::deploy_receipt::{deployment_attested, tests};
    let me = tests::sha(b"verifier");
    let (receipt, _store, _proc) = tests::healthy(b"verifier");
    let study = tempfile::tempdir().unwrap();
    let path = study.path().join("deploy-receipt-1.json");
    std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    deployment_attested(study.path(), &me, Some("b1"), tests::NOW, tests::bound())
}

/// G1's lease input from the real lease over the campaign's own intent: admitted, walked through the product's own API to
/// a terminal phase and inspected read-only afterwards. A simulated lease directory, not the resident service's.
fn simulated_lease_facts(
    intent: &crate::autotune::research::ResearchIntentV1,
) -> crate::autotune::research::gate_verdict::LeaseFacts {
    use crate::autotune::research::{
        ResearchPhase,
        lease::{CampaignFacts, CampaignLease},
        lease_inspect,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let facts = CampaignFacts {
        uid: intent.uid,
        boot_id: intent.boot_id.clone(),
        session_id: intent.session_id.clone(),
        study_root: intent.study_root,
        steam_client: intent.steam_client.clone(),
        source_sha256: intent.source_sha256.clone(),
        policy_sha256: intent.policy_sha256.clone(),
        game_executable_sha256: intent.game_executable_sha256.clone(),
        launcher_executable_sha256: intent.launcher_executable_sha256.clone(),
        build_id: intent.build_id,
        tools: intent.tools.clone(),
        validation_override_present: false,
        mutable_action_present: false,
    };
    let now = intent.issued_unix_seconds + 1;
    let digest = intent.digest().unwrap();
    let mut lease = CampaignLease::create(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
        intent.clone(),
        facts,
        now,
        123,
        456,
    )
    .unwrap();
    for phase in [
        ResearchPhase::Preflight,
        ResearchPhase::Prepared,
        ResearchPhase::AwaitSafeWindow,
        ResearchPhase::Restoring,
        ResearchPhase::Completed,
    ] {
        lease.advance(phase, now).unwrap();
    }
    drop(lease);
    let inspection = lease_inspect::inspect(dir.path(), intent.uid).unwrap();
    crate::autotune::research::gate_verdict::LeaseFacts {
        chain_valid: inspection.chain_valid,
        transitions_valid: inspection.transitions_valid,
        header_matches_intent: inspection.header_matches_intent,
        terminal: inspection.terminal,
        for_this_campaign: inspection.intent_sha256 == digest,
        owner_live: inspection.owner_live,
        admission: inspection.admission,
    }
}

/// G6 in the composed fixture, by the plan's own terms: the destructive classes are fixture-only and their fixture receipts are
/// produced and kept, while the benign classes stand on physical probes the fixture never makes. Assembly therefore writes a
/// note, never a matrix, and G6 stays unattested; a fixture is not a physical PASS.
fn destructive_fixtures_are_kept_and_the_matrix_stays_unattested(campaign: &std::path::Path) {
    use crate::autotune::research::fault_matrix::{
        self, DESTRUCTIVE_CLASSES,
        fault_fixtures::{self, FixtureRun},
    };
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let binary = "ab".repeat(32);
    let cases = fault_fixtures::produce(root.path(), &binary, 1_000, |_| {
        Some(FixtureRun {
            passed: true,
            output: "test ... ok".into(),
        })
    })
    .unwrap();
    assert_eq!(cases.len(), DESTRUCTIVE_CLASSES.len());
    assert!(
        !fault_matrix::assembly::assemble_from_campaign(root.path(), campaign, &binary, 1_001)
            .unwrap(),
        "no physical probe was made, so no matrix is assembled"
    );
    let intent: crate::autotune::research::ResearchIntentV1 =
        serde_json::from_slice(&std::fs::read(campaign.join("intent.json")).unwrap()).unwrap();
    let binding = fault_matrix::CampaignBinding::of(&intent).unwrap();
    assert_eq!(
        fault_matrix::gate_status(root.path(), &binary, 1_002, &binding),
        Err("NoFaultMatrixReceipt")
    );
    // Every frozen obligation has exactly one terminal outcome beside the plan: the destructive classes executed from their fixtures,
    // and each benign class the typed reason it was not, never a gap.
    let outcomes_path = campaign.join(fault_matrix::assembly::OUTCOMES_FILE);
    let first = std::fs::read(&outcomes_path).unwrap();
    let outcomes: serde_json::Value = serde_json::from_slice(&first).unwrap();
    let listed = outcomes["obligations"].as_array().unwrap();
    assert_eq!(listed.len(), fault_matrix::REQUIRED_CLASSES.len());
    for entry in listed {
        let class = entry["case_id"].as_str().unwrap();
        if DESTRUCTIVE_CLASSES.contains(&class) {
            assert_eq!(entry["outcome"], "executed", "{class}");
            assert!(entry["evidence_sha256"].is_string());
        } else {
            assert_ne!(entry["outcome"], "executed", "{class}");
            assert!(entry["evidence_sha256"].is_null());
        }
    }
    // A second assembly settles nothing again: the first record stands.
    fault_matrix::assembly::assemble_from_campaign(root.path(), campaign, &binary, 1_003).unwrap();
    assert_eq!(std::fs::read(&outcomes_path).unwrap(), first);
    let note = std::fs::read_dir(root.path())
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("fault-assembly-")
        })
        .expect("the assembly note");
    let note: serde_json::Value =
        serde_json::from_slice(&std::fs::read(note.path()).unwrap()).unwrap();
    let have: Vec<&str> = note["have"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for class in DESTRUCTIVE_CLASSES {
        assert!(have.contains(&class), "{class} is kept: {have:?}");
        assert!(!note["missing"].to_string().contains(class));
    }
}
