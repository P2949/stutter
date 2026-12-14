use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::autotune::research::{
    ProtonSource, ResearchAction, ResearchTool,
    child_study::{Profile, Stage, StudyResult, plan},
    tests::intent as base_intent,
};

fn studies() -> Vec<ChildStudy> {
    let mut intent = base_intent();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.actions = vec![ResearchAction::CpuAffinityProfile];
    plan(&intent).unwrap()
}

fn dir() -> (tempfile::TempDir, File) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("child-studies");
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = File::open(&path).unwrap();
    (root, file)
}

fn reopen(root: &tempfile::TempDir, plan: Vec<ChildStudy>) -> anyhow::Result<ChildLedger> {
    ChildLedger::open(
        File::open(root.path().join("child-studies"))?,
        crate::syscall::geteuid(),
        plan,
    )
}

#[test]
fn the_funnel_resumes_after_a_restart_and_never_repeats_or_reorders_a_decision() {
    let (root, handle) = dir();
    let plan = studies();
    let uid = crate::syscall::geteuid();
    let mut ledger = ChildLedger::open(handle, uid, plan.clone()).unwrap();
    let first = ledger.next_runnable(100, &|_| None).unwrap().unwrap();
    assert_eq!((first.profile, first.stage), (Profile::Cpu, Stage::Screen));
    ledger
        .record_run(&first, StudyResult::Qualified, "", first.min_attempts)
        .unwrap();
    // A restarted controller sees the same state and picks the next study in funnel order.
    let mut restarted = reopen(&root, plan.clone()).unwrap();
    assert!(
        restarted
            .record(&first, StudyResult::Failed, "again")
            .is_err()
    );
    let second = restarted.next_runnable(100, &|_| None).unwrap().unwrap();
    assert_eq!(
        (second.profile, second.stage),
        (Profile::Gpu, Stage::Screen)
    );
}

#[test]
fn blocked_budget_and_unqualified_predecessors_are_recorded_not_dropped() {
    let (root, handle) = dir();
    let plan = studies();
    let mut ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    // Nothing can apply a graphics profile: every study that needs one is blocked with that
    // reason, and the dependents of a blocked screen are blocked by their predecessor.
    let none = ledger
        .next_runnable(100, &|_| Some("BlockedProfileApplier"))
        .unwrap();
    assert!(none.is_none());
    let all = ledger.dispositions();
    assert_eq!(all.len(), plan.len());
    assert!(all.iter().all(|d| d.result == Some(StudyResult::Blocked)));
    assert_eq!(all[0].reason, "BlockedProfileApplier");
    assert!(
        all.iter()
            .skip(2)
            .any(|d| d.reason == "PredecessorNotQualified")
    );
    // The decisions are durable.
    assert!(
        reopen(&root, plan)
            .unwrap()
            .dispositions()
            .iter()
            .all(|d| d.result.is_some())
    );
}

#[test]
fn an_insufficient_budget_defers_a_study_and_everything_after_it_is_still_accounted_for() {
    let (_root, handle) = dir();
    let plan = studies();
    let mut ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    // The screens need two attempts each (two tools); one attempt fits none of them.
    assert!(ledger.next_runnable(1, &|_| None).unwrap().is_none());
    let all = ledger.dispositions();
    assert_eq!(all[0].result, Some(StudyResult::DeferredBudget));
    assert!(all.iter().all(|d| d.result.is_some()));
}

#[test]
fn a_tampered_gapped_foreign_or_duplicated_ledger_is_refused() {
    let (root, handle) = dir();
    let plan = studies();
    let uid = crate::syscall::geteuid();
    let mut ledger = ChildLedger::open(handle, uid, plan.clone()).unwrap();
    ledger
        .record_run(&plan[0], StudyResult::Qualified, "", plan[0].min_attempts)
        .unwrap();
    ledger
        .record_run(&plan[1], StudyResult::Qualified, "", plan[1].min_attempts)
        .unwrap();
    let base = root.path().join("child-studies");
    assert!(reopen(&root, plan.clone()).is_ok());
    // Editing a record breaks the next record's chain.
    let first = base.join("0000.json");
    let text = std::fs::read_to_string(&first).unwrap();
    std::fs::write(&first, text.replace("qualified", "failed")).unwrap();
    assert!(reopen(&root, plan.clone()).is_err());
    std::fs::write(&first, text).unwrap();
    assert!(reopen(&root, plan.clone()).is_ok());
    // A gap, a stray file, and a study outside the plan are refused.
    std::fs::rename(base.join("0001.json"), base.join("0002.json")).unwrap();
    assert!(reopen(&root, plan.clone()).is_err());
    std::fs::rename(base.join("0002.json"), base.join("0001.json")).unwrap();
    std::fs::write(base.join("notes.txt"), b"x").unwrap();
    assert!(reopen(&root, plan.clone()).is_err());
    std::fs::remove_file(base.join("notes.txt")).unwrap();
    assert!(
        reopen(&root, plan[1..].to_vec()).is_err(),
        "plan no longer contains record 0"
    );
}

#[test]
fn unexecuted_studies_are_settled_once_with_their_reason_and_a_missing_ledger_reads_undecided() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let campaign = File::open(root.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let mut intent = base_intent();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.actions = vec![ResearchAction::CpuAffinityProfile];
    // No ledger yet: everything planned is reported, nothing decided.
    let before = read_dispositions(&campaign, uid, &intent).unwrap();
    assert_eq!(before.len(), plan(&intent).unwrap().len());
    assert!(before.iter().all(|d| d.result.is_none()));
    settle_unexecuted(&campaign, uid, &intent).unwrap();
    // Repeating it (a restart at the end of the campaign) changes nothing and does not fail.
    settle_unexecuted(&campaign, uid, &intent).unwrap();
    let after = read_dispositions(&campaign, uid, &intent).unwrap();
    assert!(after.iter().all(|d| d.result == Some(StudyResult::Blocked)));
    assert!(
        after
            .iter()
            .any(|d| d.profile == Profile::Cpu && d.reason == "BlockedProfileApplier")
    );
    assert!(
        after
            .iter()
            .any(|d| d.profile == Profile::Long && !d.reason.is_empty())
    );
}

#[test]
fn the_campaign_ledger_persists_and_verifies_its_frozen_fault_obligation_schedule() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let campaign = File::open(root.path()).unwrap();
    let mut intent = base_intent();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.long_attempt_seconds = Some(1_200);
    intent.max_attempts = intent.max_attempts.max(2);
    intent.max_active_seconds = intent.max_active_seconds.max(2_700);
    intent.max_evidence_bytes = intent.max_evidence_bytes.max(10_485_760);
    let uid = crate::syscall::geteuid();

    open_for_campaign(&campaign, uid, &intent).unwrap();
    let ledger_path = root.path().join("child-studies/fault-obligations.json");
    let initial = std::fs::read(&ledger_path).unwrap();
    let decoded: super::super::fault_matrix::ObligationPlanV1 =
        serde_json::from_slice(&initial).unwrap();
    assert_eq!(
        decoded,
        super::super::fault_matrix::ObligationPlanV1::for_intent(&intent).unwrap()
    );

    let mut changed = decoded;
    changed.obligations[0].execution_point.push_str(" changed");
    std::fs::write(&ledger_path, serde_json::to_vec(&changed).unwrap()).unwrap();
    assert!(open_for_campaign(&campaign, uid, &intent).is_err());
}

#[test]
fn a_self_consistent_chain_cannot_reorder_decisions_or_bypass_prerequisites() {
    let plan = studies();
    let uid = crate::syscall::geteuid();
    // A validly hashed first record for the second planned study is still out of order.
    let (root, handle) = dir();
    let out_of_order = Record {
        seq: 0,
        study_sha256: plan[1].study_sha256.clone(),
        result: StudyResult::Qualified,
        reason: String::new(),
        attempts_used: plan[1].min_attempts,
        rule: None,
        facts: None,
        budget: None,
        version: 0,
        prev_sha256: GENESIS.into(),
    };
    write_new(
        &handle,
        &name(0),
        &serde_json::to_vec(&out_of_order).unwrap(),
    )
    .unwrap();
    assert!(reopen(&root, plan.clone()).is_err());
    drop(handle);

    // Even with a valid chain and order, a qualified pilot cannot follow a blocked screen.
    let (root, handle) = dir();
    let mut previous = GENESIS.to_owned();
    for (seq, result) in [
        StudyResult::Blocked,
        StudyResult::Qualified,
        StudyResult::Qualified,
    ]
    .into_iter()
    .enumerate()
    {
        let record = Record {
            seq: seq as u32,
            study_sha256: plan[seq].study_sha256.clone(),
            result,
            reason: if result == StudyResult::Blocked {
                "BlockedProfileApplier".into()
            } else {
                String::new()
            },
            attempts_used: if result == StudyResult::Qualified {
                plan[seq].min_attempts
            } else {
                0
            },
            rule: if result == StudyResult::Qualified && plan[seq].stage == Stage::Pilot {
                Some(super::super::pilot_rule::freeze(&[70.0, 73.0, 67.0]).unwrap())
            } else {
                None
            },
            facts: None,
            budget: None,
            version: 0,
            prev_sha256: previous,
        };
        let bytes = serde_json::to_vec(&record).unwrap();
        write_new(&handle, &name(seq as u32), &bytes).unwrap();
        previous = stutter_core::hash::sha256_hex(&bytes);
    }
    assert!(ChildLedger::open(handle, uid, plan).is_err());
    drop(root);
}

#[test]
fn qualification_requires_attempts_and_a_valid_pilot_rule() {
    let (root, handle) = dir();
    let plan = studies();
    let mut ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    assert!(ledger.record(&plan[0], StudyResult::Qualified, "").is_err());
    for study in &plan[..2] {
        ledger
            .record_run_with_rule(
                study,
                StudyResult::Qualified,
                "",
                study.min_attempts,
                (study.stage == Stage::Pilot)
                    .then(|| super::super::pilot_rule::freeze(&[70.0, 73.0, 67.0]).unwrap()),
            )
            .unwrap();
    }
    let pilot = &plan[2];
    assert_eq!(pilot.stage, Stage::Pilot);
    assert!(
        ledger
            .record_run(pilot, StudyResult::Qualified, "", pilot.min_attempts)
            .is_err()
    );
    let rule = super::super::pilot_rule::freeze(&[70.0, 73.0, 67.0]).unwrap();
    let mut forged = rule.clone();
    forged.equivalence_margin_bp += 1;
    assert!(
        ledger
            .record_run_with_rule(
                pilot,
                StudyResult::Qualified,
                "",
                pilot.min_attempts,
                Some(forged),
            )
            .is_err()
    );
    ledger
        .record_run_with_rule(
            pilot,
            StudyResult::Qualified,
            "",
            pilot.min_attempts,
            Some(rule),
        )
        .unwrap();
    assert!(reopen(&root, plan).is_ok());
}

#[test]
fn decisions_without_execution_cannot_claim_attempts() {
    for result in [StudyResult::Blocked, StudyResult::DeferredBudget] {
        let (_root, handle) = dir();
        let plan = studies();
        let mut ledger =
            ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
        assert!(ledger.record_run(&plan[0], result, "test", 1).is_err());
        ledger.record(&plan[0], result, "test").unwrap();
    }
}

#[test]
fn blocked_reason_must_agree_with_prerequisite_state() {
    let (_root, handle) = dir();
    let plan = studies();
    let mut ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    assert!(
        ledger
            .record(&plan[0], StudyResult::Blocked, "PredecessorNotQualified")
            .is_err()
    );
    ledger
        .record(&plan[0], StudyResult::Blocked, "BlockedProfileApplier")
        .unwrap();
    ledger
        .record_run(&plan[1], StudyResult::Qualified, "", plan[1].min_attempts)
        .unwrap();
    assert!(
        ledger
            .record(&plan[2], StudyResult::Blocked, "BlockedProfileApplier")
            .is_err()
    );
    ledger
        .record(&plan[2], StudyResult::Blocked, "PredecessorNotQualified")
        .unwrap();
}

#[test]
fn authorized_attempt_limit_is_enforced_on_write_and_replay() {
    let (root, handle) = dir();
    let plan = studies();
    let uid = crate::syscall::geteuid();
    let limit = plan[0].min_attempts;
    let mut ledger = ChildLedger::open_with_limit(handle, uid, plan.clone(), Some(limit)).unwrap();
    ledger
        .record_run(&plan[0], StudyResult::Qualified, "", limit)
        .unwrap();
    assert_eq!(ledger.attempts.get(&plan[0].study_sha256), Some(&limit));
    assert!(
        ledger
            .record_run(&plan[1], StudyResult::Qualified, "", plan[1].min_attempts)
            .is_err()
    );
    drop(ledger);
    let restarted = reopen(&root, plan.clone()).unwrap();
    assert_eq!(restarted.attempts.get(&plan[0].study_sha256), Some(&limit));
    drop(restarted);
    let handle = File::open(root.path().join("child-studies")).unwrap();
    assert!(ChildLedger::open_with_limit(handle, uid, plan, Some(limit - 1)).is_err());
}

/// What an optional study must leave untouched is the least time of the mandatory studies still undecided: it shrinks
/// as the funnel decides them, never includes an optional study, and excludes the study being considered.
#[test]
fn the_mandatory_floor_counts_one_required_action_and_shrinks_as_studies_are_decided() {
    use crate::autotune::research::driver_attempts::TimeFacts;
    let facts = TimeFacts {
        pilot_arms: 2,
        remaining: u64::MAX / 2,
        short_min: 60,
        long_min: 1_200,
        short_max: 600,
        long_max: 1_800,
    };
    let (_root, handle) = dir();
    let plan = studies();
    let mut ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    let required = ledger.required_action(facts).map(str::to_owned);
    assert!(required.is_some(), "one action study is required");
    let conditional = plan
        .iter()
        .find_map(|s| match s.stage {
            Stage::Action(action) if Some(&s.study_sha256) == required.as_ref() => Some(action),
            _ => None,
        })
        .expect("the required action");
    let all: u64 = plan
        .iter()
        .filter(|s| {
            s.is_mandatory()
                || Some(&s.study_sha256) == required.as_ref()
                || s.stage == Stage::PressureControl(conditional)
        })
        .map(|s| s.least_seconds(facts))
        .sum();
    assert!(
        plan.iter().any(|s| !s.is_mandatory()),
        "an optional study is planned"
    );
    assert_eq!(ledger.undecided_mandatory_floor("", facts), all);
    // Deciding the first mandatory study removes exactly its own least time from the floor.
    let first = ledger.next_runnable(100, &|_| None).unwrap().unwrap();
    assert!(first.is_mandatory());
    ledger
        .record_run(&first, StudyResult::Qualified, "", first.min_attempts)
        .unwrap();
    assert_eq!(
        ledger.undecided_mandatory_floor("", facts),
        all - first.least_seconds(facts)
    );
    // The study under consideration is never counted against itself.
    let next = plan
        .iter()
        .find(|s| s.is_mandatory() && s.study_sha256 != first.study_sha256)
        .unwrap();
    assert_eq!(
        ledger.undecided_mandatory_floor(&next.study_sha256, facts),
        all - first.least_seconds(facts) - next.least_seconds(facts)
    );
}

/// Evidence bytes are held back the way time is: an optional study is refused when its minimum attempts and the
/// mandatory attempts still to run, priced at what an attempt has cost so far, would not fit under the cap. Mandatory
/// studies are never refused, and with no attempt yet recorded there is no price and nothing is refused.
#[test]
fn an_optional_study_may_not_use_the_evidence_bytes_the_mandatory_studies_still_need() {
    use crate::autotune::research::{
        child_study::{ByteFacts, would_consume_the_evidence_reserve},
        driver_attempts::TimeFacts,
    };
    let facts = TimeFacts {
        pilot_arms: 2,
        remaining: u64::MAX / 2,
        short_min: 60,
        long_min: 1_200,
        short_max: 600,
        long_max: 1_800,
    };
    let (_root, handle) = dir();
    let plan = studies();
    let ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    let mandatory = ledger.undecided_mandatory_attempts("", facts);
    let expected: u64 = plan
        .iter()
        .filter(|s| s.is_mandatory())
        .map(|s| s.least_attempt_count(facts))
        .sum();
    assert!(mandatory >= expected && mandatory > 0);
    let optional = plan.iter().find(|s| !s.is_mandatory()).unwrap();
    let required = plan.iter().find(|s| s.is_mandatory()).unwrap();
    let need = (u64::from(optional.min_attempts) + mandatory) * 1_000;
    let bytes = |used| {
        Some(ByteFacts {
            used,
            cap: need + 5_000,
            per_attempt: 1_000,
        })
    };
    assert!(!would_consume_the_evidence_reserve(
        optional,
        bytes(5_000),
        mandatory,
        false
    ));
    assert!(would_consume_the_evidence_reserve(
        optional,
        bytes(5_001),
        mandatory,
        false
    ));
    // A mandatory study, or the required action, is never refused here; and nothing is priced before an attempt ran.
    assert!(!would_consume_the_evidence_reserve(
        required,
        bytes(u64::MAX / 2),
        mandatory,
        false
    ));
    assert!(!would_consume_the_evidence_reserve(
        optional,
        bytes(u64::MAX / 2),
        mandatory,
        true
    ));
    assert!(!would_consume_the_evidence_reserve(
        optional, None, mandatory, false
    ));
}

/// Facts for a study with `remaining` seconds left, every attempt taking `per_attempt` seconds at the least and most.
fn facts_with(
    remaining: u64,
    floor: u64,
    exempt: bool,
) -> super::super::decision_facts::DecisionFactsV1 {
    super::super::decision_facts::DecisionFactsV1 {
        remaining_seconds: remaining,
        pilot_arms: 2,
        short_min: 60,
        long_min: 1_200,
        short_max: 600,
        long_max: 1_800,
        mandatory_floor_seconds: floor,
        exempt,
        bytes: None,
        mandatory_attempts: 0,
    }
}

#[test]
fn a_resource_deferral_is_recorded_with_facts_that_must_replay_it() {
    let plan = studies();
    let optional = plan
        .iter()
        .find(|study| !study.is_mandatory())
        .expect("the fixture plans an optional study")
        .clone();
    let (root, handle) = dir();
    let mut ledger = ChildLedger::open(handle, crate::syscall::geteuid(), plan.clone()).unwrap();
    // Record every study before it so the optional one is next in plan order, as the producer would.
    for study in plan
        .iter()
        .take_while(|s| s.study_sha256 != optional.study_sha256)
    {
        ledger
            .record_run_with_rule(
                study,
                StudyResult::Qualified,
                "",
                study.min_attempts,
                (study.stage == Stage::Pilot)
                    .then(|| super::super::pilot_rule::freeze(&[70.0, 73.0, 67.0]).unwrap()),
            )
            .unwrap();
    }
    // A resource deferral with no recorded facts is not written at all: its reason would be only an assertion.
    assert!(
        ledger
            .record(&optional, StudyResult::Blocked, "DeferredMandatoryReserve")
            .is_err()
    );
    // Facts that do not support the reason are refused, so a false deferral cannot be written.
    ledger.facts_sink().lock().unwrap().insert(
        optional.study_sha256.clone(),
        facts_with(u64::MAX / 2, 0, false),
    );
    assert!(
        ledger
            .record(&optional, StudyResult::Blocked, "DeferredMandatoryReserve")
            .is_err()
    );
    // Facts that do support it are bound into the record and survive a reopen.
    ledger
        .facts_sink()
        .lock()
        .unwrap()
        .insert(optional.study_sha256.clone(), facts_with(0, 10_000, false));
    ledger
        .record(&optional, StudyResult::Blocked, "DeferredMandatoryReserve")
        .unwrap();
    assert!(ledger.facts_of(&optional.study_sha256).is_some());
    drop(ledger);
    let reopened = reopen(&root, plan).unwrap();
    assert!(reopened.facts_of(&optional.study_sha256).is_some());
}

/// A45-11: a current budget deferral is verified against the need and availability recorded with it; a legacy record
/// (version 0, no need) stays readable but proves nothing.
#[test]
fn a_current_budget_deferral_must_carry_a_need_that_exceeds_what_was_left() {
    let plan = studies();
    let first = &plan[0];
    let write_one = |budget: Option<super::super::deferral_budget::BudgetFacts>, version: u8| {
        let (root, handle) = dir();
        let record = Record {
            seq: 0,
            study_sha256: first.study_sha256.clone(),
            result: StudyResult::DeferredBudget,
            reason: "DeferredBudget".into(),
            attempts_used: 0,
            rule: None,
            facts: None,
            budget,
            version,
            prev_sha256: GENESIS.into(),
        };
        write_new(&handle, &name(0), &serde_json::to_vec(&record).unwrap()).unwrap();
        reopen(&root, plan.clone())
    };
    let facts = |needed, left| super::super::deferral_budget::BudgetFacts { needed, left };
    let needed = first.min_attempts;
    assert!(write_one(Some(facts(needed, needed - 1)), 2).is_ok());
    assert!(write_one(Some(facts(needed, needed)), 2).is_err());
    assert!(write_one(Some(facts(needed + 1, 0)), 2).is_err());
    assert!(write_one(None, 2).is_err());
    assert!(write_one(None, 0).is_ok());
}
