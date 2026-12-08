//! Audit 36 section 9.3: the preventive storage trigger on its own. The fixture clock advances one second per tick, so neither
//! attestation nor the reserved time can cancel the slot here; only its launch tree crossing the settlement headroom does.
use super::*;
use crate::autotune::research::{
    campaign_budget::tree_bytes, driver_attempts::slot::SETTLEMENT_RESERVE_BYTES,
};

fn poll(runner: &mut DriverStudyAttempts) -> SlotPoll {
    SlotBackend::poll(runner, CANCELLATION, BUDGET, &mut || Ok(())).unwrap()
}

fn finish(runner: &mut DriverStudyAttempts) -> SlotRun {
    (0..500)
        .find_map(|_| match poll(runner) {
            SlotPoll::Finished(run) => Some(run),
            SlotPoll::Pending => None,
        })
        .expect("the slot finished")
}

/// Start an unattested slot, optionally grow its tree just past the active phase's limit, and run it to its end.
fn unattested_slot(grow: bool) -> SlotRun {
    let (root, mut runner, _, _) = attempts(running_host(None));
    let _ = std::fs::create_dir(root.path().join("dedicated-slots"));
    assert!(matches!(poll(&mut runner), SlotPoll::Pending));
    if grow {
        let dir = root
            .path()
            .join("dedicated-slots")
            .join(format!("{CANCELLATION}.launch"));
        let held = tree_bytes(&std::fs::File::open(&dir).unwrap()).unwrap();
        let active_limit = BUDGET.evidence_bytes - SETTLEMENT_RESERVE_BYTES;
        let grown = usize::try_from(active_limit + 1 - held).unwrap();
        std::fs::write(dir.join("evidence").join("grown"), vec![0u8; grown]).unwrap();
    }
    finish(&mut runner)
}

#[test]
fn crossing_the_settlement_headroom_cancels_an_unattested_launch_early_and_its_settlement_still_fits()
 {
    let run = unattested_slot(true);
    let SlotRun::Failed {
        code: "NativeGameNotAttested",
        spent,
    } = run
    else {
        panic!(
            "not cancelled for its headroom, or its settlement outgrew the reservation: {run:?}"
        );
    };
    // Cancelled on the very tick that measured the crossing (the slot started one tick earlier), long before its reserved time,
    // and the settlement's own writes fit in the headroom left for them.
    assert!(spent.active_seconds <= 2, "{spent:?}");
    assert!(
        spent.evidence_bytes > BUDGET.evidence_bytes - SETTLEMENT_RESERVE_BYTES
            && spent.evidence_bytes <= BUDGET.evidence_bytes,
        "{spent:?}"
    );
}

/// The control: the same unattested slot without the growth is cancelled only at its reserved time.
#[test]
fn without_the_crossing_an_unattested_launch_runs_to_its_reserved_time() {
    let run = unattested_slot(false);
    let SlotRun::Failed {
        code: "NativeGameNotAttested",
        spent,
    } = run
    else {
        panic!("{run:?}");
    };
    assert!(spent.active_seconds >= BUDGET.active_seconds, "{spent:?}");
}
