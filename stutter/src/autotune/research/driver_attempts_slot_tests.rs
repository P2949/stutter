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
        if let SlotPoll::Finished(run) = SlotBackend::poll(runner, case, BUDGET) {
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
