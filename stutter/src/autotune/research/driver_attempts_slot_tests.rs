//! The dedicated cancellation slot over the campaign's own host (Audit 32 section 4), with the fixture host: it proves the
//! orchestration (launch through the ordinary driver, cancel on attestation, settled seal, record), never a physical pass.
use super::*;
use crate::autotune::research::{
    action_child::ChildTarget,
    driver_attempts::slot::CANCELLATION,
    fault_matrix::dedicated_slots::{SlotBackend, SlotBudget, SlotPoll, SlotRun},
};

const BUDGET: SlotBudget = SlotBudget {
    active_seconds: 30,
    settlement_seconds: 150,
    evidence_bytes: 1 << 20,
};

fn running_host(process: Option<ChildTarget>) -> Host {
    let mut host = Host::finishing();
    host.polls = std::iter::repeat_with(|| Progress::Running)
        .take(400)
        .collect();
    host.process = process;
    host
}

fn target() -> ChildTarget {
    ChildTarget {
        pid: 4242.into(),
        start_ticks: 7,
        uid: crate::syscall::geteuid(),
    }
}

/// Tick the slot as the funnel does, one bounded poll per tick, until it finishes.
fn run(root: &tempfile::TempDir, runner: &mut DriverStudyAttempts, case: &str) -> SlotRun {
    let _ = std::fs::create_dir(root.path().join("dedicated-slots"));
    for _ in 0..500 {
        if let SlotPoll::Finished(run) =
            SlotBackend::poll(runner, case, BUDGET, &mut || Ok(())).unwrap()
        {
            return run;
        }
    }
    panic!("the slot never finished");
}

#[test]
fn an_attested_native_launch_is_cancelled_and_sealed_settled_within_the_bound_with_its_own_record()
{
    let (root, mut runner, _, parent) = attempts(running_host(Some(target())));
    assert_eq!(runner.blocked(CANCELLATION), None);
    let run = run(&root, &mut runner, CANCELLATION);
    let SlotRun::Executed {
        evidence_sha256,
        spent,
    } = run
    else {
        panic!("not executed: {run:?}");
    };
    assert!(spent.active_seconds <= BUDGET.active_seconds && spent.evidence_bytes > 0);
    let dir = root
        .path()
        .join("dedicated-slots")
        .join(format!("{CANCELLATION}.launch"));
    let record = std::fs::read(dir.join("cancellation.json")).unwrap();
    assert_eq!(stutter_core::hash::sha256_hex(&record), evidence_sha256);
    let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
    assert_eq!(record["pid"], 4242);
    assert!(
        record["settle_seconds"].as_u64().unwrap() <= record["bound_seconds"].as_u64().unwrap()
    );
    // Its own one-attempt, action-free intent: never a scientific arm, and no authority beyond the slot.
    let intent: ResearchIntentV1 =
        serde_json::from_slice(&std::fs::read(dir.join("intent.json")).unwrap()).unwrap();
    assert_eq!((intent.max_attempts, intent.tools.len()), (1, 1));
    assert!(intent.actions.is_empty() && intent.factors.is_empty());
    assert_ne!(intent.digest().unwrap(), parent.digest().unwrap());
    assert!(
        !root.path().join("studies").exists(),
        "no scientific study was touched"
    );
}

#[test]
fn a_launch_never_attested_is_cancelled_at_its_reservation_and_fails_truthfully() {
    let (root, mut runner, _, _) = attempts(running_host(None));
    let run = run(&root, &mut runner, CANCELLATION);
    assert!(
        matches!(
            run,
            SlotRun::Failed {
                code: "NativeGameNotAttested",
                ..
            }
        ),
        "{run:?}"
    );
}

#[test]
fn an_unproven_stop_keeps_the_ownership_and_other_cases_and_a_health_halt_are_blocked() {
    let mut host = running_host(Some(target()));
    host.abort_fails = true;
    let (root, mut runner, _, _) = attempts(host);
    let run = run(&root, &mut runner, CANCELLATION);
    assert!(
        matches!(run, SlotRun::OwnershipUnresolved { .. }),
        "{run:?}"
    );
    let (_root, mut runner, _, _) = attempts(Host::finishing());
    assert_eq!(
        runner.blocked("focus_interruption_cancels_and_restores"),
        Some("BlockedNoIsolatedLongSessionProvider")
    );
    let mut halted = Host::finishing();
    halted.health = true;
    let (_root, mut runner, _, _) = attempts(halted);
    assert_eq!(runner.blocked(CANCELLATION), Some("BlockedHealthHalt"));
}

/// The funnel's own composition: a version-2 parent, the campaign's attempts as the backend, a wall clock as production has.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn slot_parent() -> ResearchIntentV1 {
    let mut parent = parent();
    parent.max_attempts = 12;
    parent.max_attempt_seconds = 600;
    parent.max_active_seconds = 3_500;
    parent.max_evidence_bytes = 1 << 30;
    parent.obligation_plan = Some(2);
    // A real campaign carries the running boot; its fault records name it.
    parent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    let wall = parent.deadline_unix_seconds - parent.issued_unix_seconds;
    parent.issued_unix_seconds = unix_now();
    parent.deadline_unix_seconds = parent.issued_unix_seconds + wall;
    parent
}

fn runner_in(dir: &std::path::Path, parent: &ResearchIntentV1, host: Host) -> DriverStudyAttempts {
    let mut now = unix_now();
    DriverStudyAttempts::new(
        File::open(dir).unwrap(),
        parent.clone(),
        Box::new(host),
        Box::new(move || {
            // Production's clock is wall time, never behind it; a slow test must not let it fall behind.
            now = (now + 1).max(unix_now());
            now
        }),
        Box::new(|| Ok(())),
        Box::new(|_| std::path::PathBuf::from("/nonexistent")),
        Box::new(|study| Ok(inputs_for(study))),
    )
}

fn production(host: Host) -> (tempfile::TempDir, DriverStudyAttempts, ResearchIntentV1) {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let parent = slot_parent();
    let runner = runner_in(root.path(), &parent, host);
    (root, runner, parent)
}

#[test]
fn an_executed_slot_is_g6_evidence_that_assembly_and_the_final_join_accept_and_a_foreign_claim_is_not()
 {
    use crate::autotune::research::fault_matrix::{
        AttemptRef, EVIDENCE_DIR, FaultCase, FaultMatrixReceipt, Mode, Outcome, Roots,
        assembly::assemble_from_campaign,
        campaign_join_verified,
        dedicated_slots::{Settled, SlotProgress, proof::slot_study, settle_pending},
    };
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let parent = slot_parent();
    let dir = root.path().join(&parent.digest().unwrap()[..16]);
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let campaign = File::open(&dir).unwrap();
    crate::autotune::research::report_store::write_new(
        &campaign,
        "intent.json",
        &serde_json::to_vec(&parent).unwrap(),
    )
    .unwrap();
    let mut runner = runner_in(&dir, &parent, running_host(Some(target())));
    let mut progress = SlotProgress::default();
    let settled = (0..500)
        .map(|_| {
            settle_pending(
                &campaign,
                parent.uid,
                &parent,
                &mut runner,
                &mut progress,
                &mut || Ok(()),
            )
            .unwrap()
        })
        .find(|settled| *settled != Settled::Pending);
    assert_eq!(settled, Some(Settled::Terminal));

    // Assembly finds the slot's own probe and holds it to the same join as a study's: the obligation is executed by it.
    let binary = crate::autotune::research::deploy_receipt::own_binary_sha256().unwrap();
    assert!(!assemble_from_campaign(root.path(), &dir, &binary, unix_now()).unwrap());
    let outcomes: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("fault-obligation-outcomes.json")).unwrap())
            .unwrap();
    let obligation = outcomes["obligations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["case_id"] == CANCELLATION)
        .unwrap();
    assert_eq!(obligation["outcome"], "executed", "{outcomes}");

    // The final verifier repeats the join from the receipt's own evidence, resolving the slot's derived study to its tree.
    let launch = dir
        .join("dedicated-slots")
        .join(format!("{CANCELLATION}.launch"));
    let probe: serde_json::Value = serde_json::from_slice(
        &std::fs::read(launch.join("fault-probe-launch-cancellation.json")).unwrap(),
    )
    .unwrap();
    let bytes = serde_json::to_vec_pretty(&probe).unwrap();
    let digest = stutter_core::hash::sha256_hex(&bytes);
    assert_eq!(obligation["evidence_sha256"], digest.as_str());
    std::fs::create_dir(root.path().join(EVIDENCE_DIR)).unwrap();
    std::fs::write(
        root.path()
            .join(EVIDENCE_DIR)
            .join(format!("{digest}.json")),
        &bytes,
    )
    .unwrap();
    let planned = &probe["detail"]["planned"];
    let mut receipt = FaultMatrixReceipt {
        schema: 2,
        binary_sha256: binary,
        campaign: None,
        captured_unix: 0,
        cases: vec![FaultCase {
            class: CANCELLATION.into(),
            mode: Mode::Physical,
            outcome: Outcome::Passed,
            evidence_sha256: digest,
            observed_unix: 0,
            attempt: Some(AttemptRef {
                funnel_study_sha256: slot_study(&parent, CANCELLATION)
                    .unwrap()
                    .child_study_sha256
                    .unwrap(),
                slot_index: planned["slot_index"].as_u64(),
                attempt: planned["try"].as_u64(),
                launch_request_sha256: probe["detail"]["launch_request_sha256"]
                    .as_str()
                    .map(str::to_owned),
            }),
        }],
    };
    let roots = Roots {
        receipt: root.path(),
        original: root.path(),
    };
    assert_eq!(campaign_join_verified(&receipt, roots, &parent), Ok(()));
    receipt.cases[0]
        .attempt
        .as_mut()
        .unwrap()
        .funnel_study_sha256 = "c".repeat(64);
    assert_eq!(
        campaign_join_verified(&receipt, roots, &parent),
        Err("FaultEvidenceNotFromTheCampaign")
    );
}

#[test]
fn the_funnels_composition_runs_the_cancellation_slot_and_replay_joins_its_own_launch_tree() {
    use crate::autotune::research::fault_matrix::dedicated_slots::{
        Settled, SlotProgress, read_record, replay, settle_pending,
    };
    let (root, mut runner, parent) = production(running_host(Some(target())));
    let campaign = File::open(root.path()).unwrap();
    let uid = parent.uid;
    let mut progress = SlotProgress::default();
    let settled = (0..500)
        .map(|_| {
            settle_pending(
                &campaign,
                uid,
                &parent,
                &mut runner,
                &mut progress,
                &mut || Ok(()),
            )
            .unwrap()
        })
        .find(|settled| *settled != Settled::Pending);
    assert_eq!(settled, Some(Settled::Terminal));
    let record = read_record(&campaign, uid, CANCELLATION).unwrap().unwrap();
    assert_eq!(record.outcome, "executed", "{record:?}");
    assert!(record.spent.evidence_bytes > 0);
    // The same process verifies at once: the slot's journal is released and its sources bear the record out.
    assert_eq!(replay(&campaign, uid, &parent), None);

    let slots = root.path().join("dedicated-slots");
    let launch = slots.join(format!("{CANCELLATION}.launch"));
    let tamper = |path: std::path::PathBuf, bytes: &[u8], expected: &str| {
        let original = std::fs::read(&path).ok();
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            replay(&campaign, uid, &parent),
            Some(format!("{expected}:{CANCELLATION}")),
            "{}",
            path.display()
        );
        match original {
            Some(original) => std::fs::write(&path, original).unwrap(),
            None => std::fs::remove_file(&path).unwrap(),
        }
        assert_eq!(replay(&campaign, uid, &parent), None);
    };
    let mut understated = record.clone();
    understated.spent.evidence_bytes = 1;
    tamper(
        slots.join(format!("{CANCELLATION}.json")),
        &serde_json::to_vec(&understated).unwrap(),
        "DedicatedSlotSpendUnderstated",
    );
    let mut quicker = record.clone();
    quicker.spent.active_seconds = 0;
    quicker.spent.settlement_seconds = 0;
    tamper(
        slots.join(format!("{CANCELLATION}.json")),
        &serde_json::to_vec(&quicker).unwrap(),
        "DedicatedSlotSpendUnderstated",
    );
    let mut cancellation: serde_json::Value =
        serde_json::from_slice(&std::fs::read(launch.join("cancellation.json")).unwrap()).unwrap();
    cancellation["pid"] = 1.into();
    tamper(
        launch.join("cancellation.json"),
        &serde_json::to_vec(&cancellation).unwrap(),
        "DedicatedSlotEvidenceUnbound",
    );
    // Audit 34 §3E: the same contradiction with every digest recomputed (the receipt and the terminal record naming it) is
    // refused on what the driver's own sources say, not on changed bytes.
    let receipt_path = launch.join("cancellation.json");
    let record_path = slots.join(format!("{CANCELLATION}.json"));
    let (original_receipt, original_record) = (
        std::fs::read(&receipt_path).unwrap(),
        std::fs::read(&record_path).unwrap(),
    );
    for (key, value) in [("pid", 4343), ("start_ticks", 8)] {
        let mut forged: serde_json::Value = serde_json::from_slice(&original_receipt).unwrap();
        forged[key] = value.into();
        let forged = serde_json::to_vec(&forged).unwrap();
        let mut rebound = record.clone();
        rebound.evidence_sha256 = Some(stutter_core::hash::sha256_hex(&forged));
        std::fs::write(&receipt_path, &forged).unwrap();
        std::fs::write(&record_path, serde_json::to_vec(&rebound).unwrap()).unwrap();
        let found = replay(&campaign, uid, &parent);
        std::fs::write(&receipt_path, &original_receipt).unwrap();
        std::fs::write(&record_path, &original_record).unwrap();
        assert_eq!(
            found,
            Some(format!("DedicatedSlotEvidenceContradicted:{CANCELLATION}")),
            "{key}"
        );
    }
    assert_eq!(replay(&campaign, uid, &parent), None);
    let mut foreign = parent.clone();
    foreign.build_id += 1;
    tamper(
        launch.join("intent.json"),
        &serde_json::to_vec(&foreign).unwrap(),
        "DedicatedSlotIntentForeign",
    );
    tamper(launch.join("extra"), b"x", "DedicatedSlotLaunchUnexpected");
    // The scientific cap never charges the slots' bytes; the slots' own reservation does.
    let studies = root.path().join("studies");
    std::fs::create_dir(&studies).unwrap();
    std::fs::set_permissions(&studies, std::fs::Permissions::from_mode(0o700)).unwrap();
    let spent = crate::autotune::research::campaign_budget::spent(
        &File::open(&studies).unwrap(),
        uid,
        u64::from(parent.max_active_seconds),
    )
    .unwrap();
    assert_eq!(spent.evidence_bytes, 0);
}

#[test]
fn a_campaign_cancelled_mid_slot_settles_it_through_its_driver_records_it_and_starts_nothing_more()
{
    use crate::autotune::research::fault_matrix::dedicated_slots::{
        Settled, SlotProgress, read_record, replay, settle_pending,
    };
    // The game is never attested, so the slot is still running when the campaign is cancelled.
    let (root, mut runner, parent) = production(running_host(None));
    let campaign = File::open(root.path()).unwrap();
    let uid = parent.uid;
    let mut progress = SlotProgress::default();
    for _ in 0..5 {
        assert_eq!(
            settle_pending(
                &campaign,
                uid,
                &parent,
                &mut runner,
                &mut progress,
                &mut || Ok(())
            )
            .unwrap(),
            Settled::Pending
        );
    }
    assert!(runner.slot_running(), "a running slot is not quiescent");
    assert_eq!(runner.abort_slot(), Ok(true));
    assert!(!runner.slot_running());
    // The settled slot's own record, then nothing else may start in the closed phase.
    assert_eq!(
        settle_pending(
            &campaign,
            uid,
            &parent,
            &mut runner,
            &mut progress,
            &mut || Ok(())
        )
        .unwrap(),
        Settled::Terminal
    );
    let record = read_record(&campaign, uid, CANCELLATION).unwrap().unwrap();
    assert_eq!(
        (record.outcome.as_str(), record.code.as_str()),
        ("failed", "DedicatedSlotCancelled")
    );
    assert_eq!(runner.blocked(CANCELLATION), Some("Cancelled"));
    assert_eq!(replay(&campaign, uid, &parent), None);

    // A stop the host cannot prove keeps the slot and its ownership.
    let mut host = running_host(None);
    host.abort_fails = true;
    let (root, mut runner, parent) = production(host);
    let campaign = File::open(root.path()).unwrap();
    let mut progress = SlotProgress::default();
    for _ in 0..5 {
        settle_pending(
            &campaign,
            uid,
            &parent,
            &mut runner,
            &mut progress,
            &mut || Ok(()),
        )
        .unwrap();
    }
    assert_eq!(runner.abort_slot(), Err("SettlementUnproven"));
    assert!(runner.slot_running());
}

#[test]
fn a_slot_whose_records_already_exist_is_never_run_again() {
    let (root, mut runner, _, _) = attempts(running_host(Some(target())));
    std::fs::create_dir_all(
        root.path()
            .join("dedicated-slots")
            .join(format!("{CANCELLATION}.launch")),
    )
    .unwrap();
    let run = run(&root, &mut runner, CANCELLATION);
    assert!(
        matches!(
            run,
            SlotRun::Failed {
                code: "DedicatedSlotRefused",
                ..
            }
        ),
        "{run:?}"
    );
}

/// Audit 34 §3A: the production Steam dispatcher (`research dispatch --study-root`) selects the attempt the slot's own
/// ordinary driver armed under `<campaign>/dedicated-slots/<case>.launch/dispatch`, and a launch tree for an unreserved
/// obligation or with a foreign intent refuses the selection instead of being guessed around.
#[test]
fn the_steam_dispatcher_selects_the_armed_dedicated_slot_and_refuses_unreserved_or_foreign_trees() {
    use crate::autotune::research::{
        dispatch_context::DispatchContextV1,
        dispatch_select::select_armed_attempt,
        fault_matrix::dedicated_slots::{SlotProgress, proof::slot_study, settle_pending},
        launch_ticket::SteamVerb,
        report_store::read_private,
    };
    let private = |path: &std::path::Path| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let study_root = tempfile::tempdir().unwrap();
    private(study_root.path());
    let campaign_path = study_root.path().join("aaaaaaaaaaaaaaaa");
    std::fs::create_dir(&campaign_path).unwrap();
    private(&campaign_path);
    let parent = slot_parent();
    let uid = parent.uid;
    // The lease's frozen intent, as production's campaign directory holds it.
    let intent_path = campaign_path.join("intent.json");
    std::fs::write(&intent_path, serde_json::to_vec(&parent).unwrap()).unwrap();
    std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    // Never attested: the slot stays armed and running while the dispatcher is consulted.
    let mut runner = runner_in(&campaign_path, &parent, running_host(None));
    let campaign = File::open(&campaign_path).unwrap();
    let root = File::open(study_root.path()).unwrap();
    let verb = SteamVerb::WaitForExitAndRun;
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_err());
    let mut progress = SlotProgress::default();
    let attempt = (0..50)
        .find_map(|_| {
            settle_pending(
                &campaign,
                uid,
                &parent,
                &mut runner,
                &mut progress,
                &mut || Ok(()),
            )
            .unwrap();
            select_armed_attempt(&root, uid, verb, unix_now()).ok()
        })
        .expect("the dispatcher never found the slot's armed attempt");
    let context: DispatchContextV1 =
        serde_json::from_slice(&read_private(&attempt, "context.json", uid).unwrap()).unwrap();
    assert_eq!(Some(context.intent), slot_study(&parent, CANCELLATION));

    let launch = campaign_path
        .join("dedicated-slots")
        .join(format!("{CANCELLATION}.launch"));
    // A foreign intent in the slot's launch tree refuses the selection.
    let stored = std::fs::read(launch.join("intent.json")).unwrap();
    let mut foreign = parent.clone();
    foreign.build_id += 1;
    std::fs::write(
        launch.join("intent.json"),
        serde_json::to_vec(&foreign).unwrap(),
    )
    .unwrap();
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_err());
    std::fs::write(launch.join("intent.json"), &stored).unwrap();
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_ok());
    // A launch tree for no reserved obligation refuses it too, rather than leaving the real slot as "the only one".
    let bogus = campaign_path.join("dedicated-slots").join("bogus.launch");
    std::fs::create_dir(&bogus).unwrap();
    private(&bogus);
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_err());
    std::fs::remove_dir(&bogus).unwrap();
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_ok());
    // An armed context that carries another intent than the derived slot study is never a candidate.
    let context_path = std::path::Path::new(&format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&attempt)
    ))
    .join("context.json");
    let original = std::fs::read(&context_path).unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&original).unwrap();
    changed["intent"]["build_id"] = (parent.build_id + 7).into();
    std::fs::write(&context_path, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_err());
    std::fs::write(&context_path, original).unwrap();
    assert!(select_armed_attempt(&root, uid, verb, unix_now()).is_ok());
}

/// Audit 34 §3B/§3C: the slot driven through the funnel's real `tick` with the controller's fence, as
/// `research_control_drive` drives it. Every scientific study is decided at once so the funnel reaches its slot phase.
mod through_the_funnel {
    use super::*;
    use crate::autotune::research::{
        child_study::Profile,
        driver::FailureClass,
        driver_attempts::slot::LaunchFenceRefused,
        fault_matrix::dedicated_slots::{read_record, replay},
        funnel_driver::FunnelDriver,
        study_executor::{ProfileFailure, ProfileHook},
    };

    struct KeepProfiles;
    impl ProfileHook for KeepProfiles {
        fn apply(&mut self, _: Profile) -> Result<bool, ProfileFailure> {
            Ok(false)
        }
        fn recover(&mut self) -> Result<(), &'static str> {
            Ok(())
        }
        fn restore(&mut self) -> Result<(), &'static str> {
            Ok(())
        }
    }

    fn every_study_decided(_: &ChildStudy) -> Option<&'static str> {
        Some("BlockedToReachTheSlotPhase")
    }

    fn slot_funnel(host: Host) -> (tempfile::TempDir, FunnelDriver, ResearchIntentV1) {
        let (root, attempts, parent) = production(host);
        let campaign = File::open(root.path()).unwrap();
        let funnel = FunnelDriver::new(
            &campaign,
            &parent,
            Box::new(KeepProfiles),
            attempts,
            every_study_decided,
            Default::default(),
        )
        .unwrap();
        (root, funnel, parent)
    }

    fn launch_dir(root: &tempfile::TempDir) -> std::path::PathBuf {
        root.path()
            .join("dedicated-slots")
            .join(format!("{CANCELLATION}.launch"))
    }

    #[test]
    fn a_refusing_controller_fence_arms_and_launches_nothing_and_never_records_the_slot_as_ended() {
        let (root, mut funnel, parent) = slot_funnel(running_host(Some(target())));
        let mut asked = 0;
        let error = (0..50)
            .find_map(|_| {
                funnel
                    .tick(&mut || {
                        asked += 1;
                        anyhow::bail!("campaign is not ready to launch")
                    })
                    .err()
            })
            .expect("the refusal never reached the controller");
        assert!(
            error.downcast_ref::<LaunchFenceRefused>().is_some(),
            "{error:#}"
        );
        assert_eq!(
            asked, 1,
            "the slot asked the controller's fence before arming"
        );
        // Nothing armed: no attempt directory, so no ticket, under the slot's dispatch directory.
        let dispatch = launch_dir(&root).join("dispatch");
        assert_eq!(std::fs::read_dir(&dispatch).unwrap().count(), 0);
        // A refusal is the controller's to handle, never the slot's terminal record.
        let campaign = File::open(root.path()).unwrap();
        assert!(
            read_record(&campaign, parent.uid, CANCELLATION)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn the_slot_launches_once_behind_the_real_fence_moves_the_lease_and_survives_a_failed_record_write()
     {
        use std::os::unix::fs::PermissionsExt;
        let (root, mut funnel, parent) = slot_funnel(running_host(Some(target())));
        let slots = root.path().join("dedicated-slots");
        let mut asked = 0;
        let mut steps = Vec::new();
        let mut write_failed = false;
        for _ in 0..500 {
            // Once the slot runs, its records directory refuses the terminal record once.
            if funnel.is_quiescent() == false && !write_failed {
                std::fs::set_permissions(&slots, std::fs::Permissions::from_mode(0o500)).unwrap();
            }
            match funnel.tick(&mut || {
                asked += 1;
                Ok(())
            }) {
                Ok(Step::Done) => {
                    steps.push("done");
                    break;
                }
                Ok(Step::Running(_)) => steps.push("running"),
                Ok(Step::Sealed(_)) => steps.push("sealed"),
                Ok(_) => {}
                Err(_) => {
                    assert!(!write_failed, "only the record write fails");
                    write_failed = true;
                    std::fs::set_permissions(&slots, std::fs::Permissions::from_mode(0o700))
                        .unwrap();
                }
            }
        }
        assert!(write_failed, "the record write never failed");
        assert_eq!(asked, 1, "one launch, behind the controller's fence");
        assert!(
            steps.contains(&"running") && steps.contains(&"sealed"),
            "{steps:?}"
        );
        assert_eq!(steps.last(), Some(&"done"));
        let campaign = File::open(root.path()).unwrap();
        let record = read_record(&campaign, parent.uid, CANCELLATION)
            .unwrap()
            .unwrap();
        // The held outcome was recorded after the failure: executed, never "refused" or run again.
        assert_eq!(record.outcome, "executed", "{record:?}");
        assert_eq!(replay(&campaign, parent.uid, &parent), None);
    }

    #[test]
    fn a_health_halt_mid_slot_settles_it_through_its_own_driver_before_the_campaign_stops() {
        let mut host = running_host(None);
        host.halt_after_launch = true;
        let (root, mut funnel, parent) = slot_funnel(host);
        let mut last = None;
        for _ in 0..100 {
            let step = funnel.tick(&mut || Ok(())).unwrap();
            if !matches!(step, Step::Waiting | Step::Running(_) | Step::Sealed(_)) {
                last = Some(step);
                break;
            }
        }
        assert!(
            matches!(last, Some(Step::Stopped(FailureClass::Health))),
            "{last:?}"
        );
        assert!(
            funnel.is_quiescent(),
            "nothing is owned once the campaign stops"
        );
        let campaign = File::open(root.path()).unwrap();
        let record = read_record(&campaign, parent.uid, CANCELLATION)
            .unwrap()
            .unwrap();
        assert_eq!(record.outcome, "failed", "{record:?}");
        assert_eq!(replay(&campaign, parent.uid, &parent), None);
    }
}
