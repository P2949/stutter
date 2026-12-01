//! A long action study whose action is applied and reverted by the production runtime on real processes: the study's
//! replay then judges the runtime's own journal, its own objective comparison and the gate's kernel receipts, not
//! fixtures of them. The worker's export is still the test's: this runtime mutates directly.

use std::io::Write;

use super::*;
use crate::autotune::{
    controller_journal::ControllerJournalRecord,
    research::evidence_archive::{JournalArchive, SharedJournalArchive},
    runtime::{event_revert_at, gated_revert_at},
};

type Written = std::sync::Arc<std::sync::Mutex<Vec<ControllerJournalRecord>>>;

/// The rollback token the runtime journaled for `experiment` on `pid`.
fn journaled_token(written: &Written, experiment: &str, pid: u32) -> crate::actions::RollbackToken {
    let identity = format!("pid:{pid}:");
    written
        .lock()
        .unwrap()
        .iter()
        .find_map(|record| {
            (record
                .experiment_id
                .as_ref()
                .is_some_and(|id| id.as_str() == experiment)
                && record
                    .target_identity
                    .as_ref()
                    .is_some_and(|t| t.starts_with(&identity)))
            .then(|| record.rollback_token.clone())
            .flatten()
        })
        .expect("the runtime journaled its rollback token")
}

struct StandIns(Vec<std::process::Child>);

impl Drop for StandIns {
    fn drop(&mut self) {
        STAND_INS.with(|stand_ins| stand_ins.borrow_mut().clear());
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn stand_ins() -> StandIns {
    let children: Vec<_> = (0..8)
        .map(|_| {
            std::process::Command::new("sleep")
                .arg("120")
                .spawn()
                .unwrap()
        })
        .collect();
    let targets = children
        .iter()
        .map(|child| crate::autotune::research::action_gate::process_identity(child.id()).unwrap())
        .collect();
    STAND_INS.with(|stand_ins| *stand_ins.borrow_mut() = targets);
    StandIns(children)
}

/// One whole study. `None` when the runtime's bounded process scan missed a stand-in: nothing was changed and a fresh
/// study is a fresh attempt.
type Act = fn(
    &Shared,
    u32,
    &std::path::Path,
    u64,
    &std::sync::atomic::AtomicU32,
) -> Option<Option<String>>;

fn study_round(act: Act) -> Option<Option<bool>> {
    let _children = stand_ins();
    FIXED_SESSIONS.set(true);
    let (_root, runner, study, gate, _parent) = build(&unit().definition_sha256);
    let archive: SharedJournalArchive =
        std::sync::Arc::new(std::sync::Mutex::new(JournalArchive::default()));
    let written: Written = Default::default();
    let seen_records = written.clone();
    let kept = archive.clone();
    crate::autotune::controller_journal::set_journal_tap(Some(std::sync::Arc::new(
        move |record: &ControllerJournalRecord| {
            if let Ok(mut archive) = kept.lock() {
                archive.record(record);
            }
            seen_records.lock().unwrap().push(record.clone());
        },
    )));
    let scratch = tempfile::tempdir().unwrap();
    let audit = scratch.path().join("actions.jsonl");
    std::fs::File::create(&audit).unwrap();
    let mut runner = runner.with_provenance(archive, audit.clone());
    let (sighted, tokens, _) = RIG.with(|rig| rig.borrow().clone().expect("a built study"));
    let mut export = crate::autotune::research::evidence_producers::WorkerExport::default();
    let mut seen = std::collections::BTreeSet::new();
    let (mut applied, mut missed) = (0, false);
    let mut outcome = None;
    for _ in 0..20_000 {
        if let Some(done) = runner.poll(&study, 100).unwrap() {
            outcome = Some(done);
            break;
        }
        let Some(process) = *sighted.lock().unwrap() else {
            continue;
        };
        let target = ChildTarget {
            pid: process.pid,
            start_ticks: process.start_ticks,
            uid: process.uid,
        };
        // The gate is armed on a new game a tick or two after the host first names it.
        if seen.contains(&process.pid)
            || !gate
                .lock()
                .unwrap()
                .would_permit(ResearchAction::CpuAffinityProfile, target, 5_100)
        {
            continue;
        }
        seen.insert(process.pid);
        let slot = STAND_INS.with(|stand_ins| {
            stand_ins
                .borrow()
                .iter()
                .position(|target| target.pid == process.pid)
        });
        let at = 5_100 + 10 * slot.expect("the host sighted a stand-in") as u64;
        ACTED_AT.set(at);
        GATE_READS.with(|reads| reads.set(0));
        // Each game has its own controller state: candidate memory beside the journal would otherwise refuse a second
        // trial of the candidate the first one reverted.
        let state = scratch.path().join(format!("attempt-{at}"));
        std::fs::create_dir_all(&state).unwrap();
        let journal = state.join("controller-journal.json");
        match act(&gate, process.pid.as_u32(), &journal, at, &tokens) {
            None => {}
            Some(None) => missed = true,
            Some(Some(experiment)) => {
                applied += 1;
                // The privileged worker's export of that very transaction.
                let before = export.records().len();
                export.transaction(
                    &crate::daemon::privilege::rollback_snapshot_digest(&journaled_token(
                        &written,
                        &experiment,
                        process.pid.as_u32(),
                    )),
                    "cpu-affinity-profile:stand-in",
                    (process.pid.as_u32(), process.start_ticks),
                    (at, at + 1, at + 1),
                );
                let mut file = std::fs::OpenOptions::new()
                    .append(true)
                    .open(&audit)
                    .unwrap();
                for record in &export.records()[before..] {
                    writeln!(file, "{record}").unwrap();
                }
            }
        }
    }
    crate::autotune::controller_journal::set_journal_tap(None);
    if missed {
        return None;
    }
    let outcome = outcome.expect("the study ended");
    assert_eq!(applied, 4, "one apply in each treated attempt");
    Some(outcome.stage_evidence)
}

fn composed_study(act: Act) {
    let _turn = crate::autotune::research::evidence_archive::TAP_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let evidence = (0..20)
        .find_map(|_| study_round(act))
        .expect("the scan budget truncated every round");
    assert_eq!(evidence, Some(true));
}

#[test]
fn a_study_the_production_runtime_acts_in_replays_from_the_runtimes_own_accounts() {
    composed_study(gated_revert_at);
}

/// The same study with the runtime reached only through the monitor's events: no test decides or applies anything.
#[test]
fn a_study_driven_by_monitor_events_alone_replays_from_the_runtimes_own_accounts() {
    composed_study(event_revert_at);
}
