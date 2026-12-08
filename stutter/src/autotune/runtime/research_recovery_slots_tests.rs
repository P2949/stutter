//! A dedicated slot the controller died in (Audit 32 section 4): the real slot backend launches through the ordinary driver, the
//! process dies before the slot settles, and the restart's recovery retires the slot's own try only through the independent
//! witnesses, writes its terminal record, and the campaign's replay then accounts for it. Retirement counts the slot's try.
use super::*;
use crate::autotune::research::{
    ResearchIntentV1,
    driver::{ClaimSettlementGuard, ClaimSettlementVerifier},
    driver_attempts::DriverStudyAttempts,
    fault_matrix::dedicated_slots::{
        Settled, SlotProgress, read_record, read_started, replay, settle_pending,
    },
    launch_record::{record_outcome_with_invocation, record_phase},
    launch_txn::{LaunchOutcome, LaunchPhase, UnitState},
    recovery_gather::RecoveryWitnesses,
    user_launcher::launch_unit_name,
};

const CASE: &str = "launch_cancellation_bounded";

struct NoClaims;
impl ClaimSettlementVerifier for NoClaims {
    fn verify_process(
        &mut self,
        _: &File,
        _: &DispatchContextV1,
        _: &crate::autotune::research::launch_ticket::ResearchLaunchTicketV1,
    ) -> anyhow::Result<Box<dyn ClaimSettlementGuard>> {
        anyhow::bail!("no claim was expected")
    }
    fn verify_worker(
        &mut self,
        _: &DispatchContextV1,
    ) -> anyhow::Result<Box<dyn ClaimSettlementGuard>> {
        anyhow::bail!("no claim was expected")
    }
}

fn witnesses(process: bool) -> crate::autotune::runtime::research_recovery::RecoveryFactory {
    std::sync::Arc::new(move |_| {
        Ok(RecoveryWitnesses {
            unit_state: Box::new(|_| Ok(UnitState::Finished)),
            unit_invocation: Box::new(|_| Ok(Some("0123456789abcdef0123456789abcdef".into()))),
            process_tree_settled: Box::new(move |_, _| Ok(process)),
            outstanding_worker_tokens: Box::new(|| Ok(0)),
            transactions_restored: Box::new(|| Ok(true)),
            claim_verifier: Box::new(NoClaims),
            worker_history: None,
        })
    })
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn parent() -> ResearchIntentV1 {
    let (mut intent, _) = fixture();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.max_attempts = 12;
    intent.max_attempt_seconds = 600;
    intent.max_active_seconds = 3_500;
    intent.max_evidence_bytes = 1 << 30;
    intent.obligation_plan = Some(2);
    intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    let wall = intent.deadline_unix_seconds - intent.issued_unix_seconds;
    intent.issued_unix_seconds = unix_now();
    intent.deadline_unix_seconds = intent.issued_unix_seconds + wall;
    intent
}

#[test]
fn a_dedicated_slot_interrupted_by_a_crash_is_settled_by_recovery_and_then_accounted_by_replay() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let campaign = File::open(root.path()).unwrap();
    let parent = parent();
    let uid = parent.uid;
    // The campaign's own frozen intent, as every production campaign directory holds it.
    crate::autotune::research::report_store::write_new(
        &campaign,
        "intent.json",
        &serde_json::to_vec(&parent).unwrap(),
    )
    .unwrap();
    let script = Arc::new(Mutex::new(Script {
        safe: true,
        ..Default::default()
    }));
    let mut now = unix_now();
    let mut runner = DriverStudyAttempts::new(
        campaign.try_clone().unwrap(),
        parent.clone(),
        Box::new(Fake(script.clone())),
        Box::new(move || {
            now += 1;
            now
        }),
        Box::new(|| Ok(())),
        Box::new(|_| std::path::PathBuf::from("/nonexistent")),
        Box::new(|_| anyhow::bail!("no scientific study runs here")),
    );
    // The slot launches through the ordinary driver and is still running (the game is never attested) when the process dies.
    let mut progress = SlotProgress::default();
    for _ in 0..20 {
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
        if script.lock().unwrap().launches == 1 {
            break;
        }
    }
    assert_eq!(script.lock().unwrap().launches, 1);
    let launch = root
        .path()
        .join("dedicated-slots")
        .join(format!("{CASE}.launch"));
    let intent: ResearchIntentV1 =
        serde_json::from_slice(&std::fs::read(launch.join("intent.json")).unwrap()).unwrap();
    let unit = launch_unit_name(&intent.digest().unwrap(), 0, 0).unwrap();
    let attempt =
        File::from(crate::syscall::open_dir_no_symlinks(&launch.join("dispatch/0000")).unwrap());
    record_phase(&attempt, LaunchPhase::Prepared, &unit).unwrap();
    record_phase(&attempt, LaunchPhase::Sent, &unit).unwrap();
    record_outcome_with_invocation(
        &attempt,
        &unit,
        &LaunchOutcome::Running,
        Some("0123456789abcdef0123456789abcdef"),
    )
    .unwrap();
    drop(runner);

    // Retirement's population is the reserved slots reconciled with their records: a slot that started and has no terminal
    // record is unsettled, so retirement refuses until recovery has settled and recorded it (Audit 34 section 3D).
    assert!(super::super::retire_witness::started_tries(&campaign, uid).is_err());

    // Mid-slot the campaign cannot verify; a process tree that is not provably settled keeps it unsettled.
    assert_eq!(
        replay(&campaign, uid, &parent),
        Some(format!("DedicatedSlotUnsettled:{CASE}"))
    );
    let recover = |factory| {
        crate::autotune::runtime::research_recovery::slots::recover_slots(
            &campaign,
            uid,
            &parent,
            &factory,
            true,
            unix_now() + 60,
        )
    };
    assert!(recover(witnesses(false)).is_err());
    assert!(read_record(&campaign, uid, CASE).unwrap().is_none());

    // Every witness agreeing retires the slot's try, never relaunching it, and ends the slot failed as interrupted.
    assert!(recover(witnesses(true)).unwrap());
    assert_eq!(script.lock().unwrap().launches, 1, "nothing was relaunched");
    let record = read_record(&campaign, uid, CASE).unwrap().unwrap();
    assert_eq!(
        (record.outcome.as_str(), record.code.as_str()),
        ("failed", "DedicatedSlotInterrupted")
    );
    assert!(read_started(&campaign, uid, CASE).unwrap().is_some());
    assert_eq!(replay(&campaign, uid, &parent), None);
    // Recorded, its own try is in retirement's population, beside any study's.
    let (tries, journaled) = super::super::retire_witness::started_tries(&campaign, uid).unwrap();
    assert!(journaled);
    assert_eq!(tries.len(), 1, "the slot's started try is counted");
    // Recovery is idempotent: the terminal record is kept, never rewritten. Its sealed try is re-proven by the witnesses
    // all the same, so a recorded slot whose process tree is no longer provably settled refuses.
    assert!(recover(witnesses(true)).unwrap());
    assert_eq!(read_record(&campaign, uid, CASE).unwrap().unwrap(), record);
    assert!(recover(witnesses(false)).is_err());
}

/// Audit 34 §3D: the started record is durable before the launch tree exists. A crash in between leaves a started slot with no
/// tree, or with a partial tree of empty directories: provably nothing launched, so recovery records it interrupted before
/// launch (never runs it again), and replay and retirement accept it. A tree without its started record, or a partial tree that
/// holds anything, stays fenced.
#[test]
fn a_slot_interrupted_before_its_launch_tree_could_launch_is_recorded_and_contradictions_stay_fenced()
 {
    use crate::autotune::research::fault_matrix::dedicated_slots::{SlotState, population};
    let private = |path: &std::path::Path| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    for partial in [false, true] {
        let root = tempfile::tempdir().unwrap();
        private(root.path());
        let campaign = File::open(root.path()).unwrap();
        let parent = parent();
        let uid = parent.uid;
        let intent_path = root.path().join("intent.json");
        std::fs::write(&intent_path, serde_json::to_vec(&parent).unwrap()).unwrap();
        std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        // The started record, as settle_pending writes it before the backend's first poll, with a backend that never ran.
        let mut progress = SlotProgress::default();
        struct StopsAtStart;
        impl crate::autotune::research::fault_matrix::dedicated_slots::SlotBackend for StopsAtStart {
            fn blocked(&mut self, _: &str) -> Option<&'static str> {
                None
            }
            fn poll(
                &mut self,
                _: &str,
                _: crate::autotune::research::fault_matrix::dedicated_slots::SlotBudget,
                _: &mut dyn FnMut() -> anyhow::Result<()>,
            ) -> anyhow::Result<crate::autotune::research::fault_matrix::dedicated_slots::SlotPoll>
            {
                anyhow::bail!("the process died here")
            }
        }
        assert!(
            settle_pending(
                &campaign,
                uid,
                &parent,
                &mut StopsAtStart,
                &mut progress,
                &mut || { Ok(()) }
            )
            .is_err()
        );
        assert!(read_started(&campaign, uid, CASE).unwrap().is_some());
        let launch = root
            .path()
            .join("dedicated-slots")
            .join(format!("{CASE}.launch"));
        if partial {
            for dir in [
                launch.clone(),
                launch.join("journal"),
                launch.join("dispatch"),
            ] {
                std::fs::create_dir(&dir).unwrap();
                private(&dir);
            }
        }
        assert!(matches!(
            population(&campaign, uid, &parent).unwrap()[0].1,
            SlotState::Prelaunch { .. }
        ));
        // Unsettled until recovery records it.
        assert!(super::super::retire_witness::started_tries(&campaign, uid).is_err());
        assert!(
            crate::autotune::runtime::research_recovery::slots::recover_slots(
                &campaign,
                uid,
                &parent,
                &witnesses(false),
                true,
                unix_now(),
            )
            .is_ok(),
            "nothing launched, so no witness is asked"
        );
        let record = read_record(&campaign, uid, CASE).unwrap().unwrap();
        assert_eq!(
            (record.outcome.as_str(), record.code.as_str()),
            ("failed", "DedicatedSlotInterruptedBeforeLaunch")
        );
        assert_eq!(replay(&campaign, uid, &parent), None);
        let (tries, _) = super::super::retire_witness::started_tries(&campaign, uid).unwrap();
        assert!(tries.is_empty());
        // Audit 35 sections 6.2 and 6.3: recovery holds the same tree relationship replay does, and a started record binds the
        // campaign's admission boot, not merely a valid one.
        let slots = root.path().join("dedicated-slots");
        let rewrite = |name: &str, edit: &dyn Fn(&mut serde_json::Value)| -> Vec<u8> {
            let path = slots.join(name);
            let before = std::fs::read(&path).unwrap();
            let mut value: serde_json::Value = serde_json::from_slice(&before).unwrap();
            edit(&mut value);
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
            before
        };
        let restore = |name: &str, bytes: &[u8]| {
            let path = slots.join(name);
            std::fs::remove_file(&path).unwrap();
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        };
        let record_name = format!("{CASE}.json");
        let original = if partial {
            // Only a slot sealed as interrupted before its launch may keep a partial tree.
            rewrite(&record_name, &|record| {
                record["code"] = "DedicatedSlotCancelled".into();
            })
        } else {
            // An execution never stands without its launch tree.
            rewrite(&record_name, &|record| {
                record["outcome"] = "executed".into();
                record["code"] = "".into();
                record["evidence_sha256"] = "0".repeat(64).into();
            })
        };
        assert!(population(&campaign, uid, &parent).is_err());
        restore(&record_name, &original);
        assert!(population(&campaign, uid, &parent).is_ok());
        let started_name = format!("{CASE}.started.json");
        let original = rewrite(&started_name, &|started| {
            started["boot_id"] = "00000000-0000-4000-8000-000000000000".into();
        });
        assert!(population(&campaign, uid, &parent).is_err());
        assert!(
            replay(&campaign, uid, &parent)
                .is_some_and(|problem| problem.starts_with("DedicatedSlotRecordForeign"))
        );
        restore(&started_name, &original);
        assert_eq!(replay(&campaign, uid, &parent), None);
        if partial {
            // A partial tree that holds anything is not provably prelaunch.
            std::fs::write(launch.join("journal").join("0000.started"), b"{}").unwrap();
            assert!(population(&campaign, uid, &parent).is_err());
        }
    }
    // A launch tree with no started record is contradictory: fenced, never settled or rerun.
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let campaign = File::open(root.path()).unwrap();
    let parent = parent();
    let slots = root.path().join("dedicated-slots");
    let launch = slots.join(format!("{CASE}.launch"));
    for dir in [&slots, &launch] {
        std::fs::create_dir(dir).unwrap();
        private(dir);
    }
    assert!(population(&campaign, parent.uid, &parent).is_err());
}
