//! A qualified action study through the verifier's own `study_checks`: its receipts must be about
//! completed attempts the schedule treated On, and every such attempt must carry one.

use std::os::unix::fs::PermissionsExt;

use serde_json::json;

use super::*;
use crate::autotune::research::{
    child_ledger::Disposition,
    child_study::StudyResult,
    cyberpunk::{
        CyberpunkBenchmarkCompletion, CyberpunkProcessIdentity, CyberpunkScenario,
        NativeBenchmarkMetrics,
    },
    journal::AttemptSlot,
    report::AttemptEvidenceV1,
    report_store::write_evidence,
};

fn completion(slot: u32) -> CyberpunkBenchmarkCompletion {
    CyberpunkBenchmarkCompletion {
        schema_version: 1,
        app_id: 1_091_500,
        build_id: 42,
        scene: CyberpunkScenario::BuiltinBenchmark,
        settings_sha256: "c".repeat(64),
        proton_source: ProtonSource::ValveStable,
        proton_identity_sha256: "d".repeat(64),
        process: CyberpunkProcessIdentity {
            pid: stutter_core::ids::Pid::new(100 + slot),
            start_ticks: 5000 + u64::from(slot),
            uid: crate::syscall::geteuid(),
            app_id: 1_091_500,
            build_id: 42,
            executable_sha256: "b".repeat(64),
        },
        started_unix_nanos: 1,
        completed_unix_nanos: 2,
        result_directory: "result".into(),
        metrics: NativeBenchmarkMetrics {
            average_fps: 60.0,
            minimum_fps: None,
            maximum_fps: None,
        },
        context: None,
        loaded_runtime: None,
        runtime_binding: None,
        managed_capture: None,
        display_sha256: Some("9".repeat(64)),
        files: vec![],
    }
}

fn receipt(slot: u32) -> serde_json::Value {
    let pid = 100 + slot;
    let start = 5000 + slot;
    let uid = crate::syscall::geteuid();
    let state = json!({ "root_pid": pid, "cpus_allowed": "0-15", "cgroup": "/a", "tasks": { pid.to_string(): "0-15" },
                        "processes": { pid.to_string(): { "parent_pid": 1, "start_ticks": start, "uid": uid, "cgroup": "/a" } },
                        "identity": [start, uid] });
    let applied = json!({ "root_pid": pid, "cpus_allowed": "2-3", "cgroup": "/a", "tasks": { pid.to_string(): "2-3" },
                          "processes": { pid.to_string(): { "parent_pid": 1, "start_ticks": start, "uid": uid, "cgroup": "/a" } },
                          "identity": [start, uid] });
    json!({ "action": "CpuAffinityProfile", "transaction": format!("tx-{slot}"),
            "pid": pid, "start_ticks": start, "uid": uid,
            "permitted_unix": 10, "applied_unix": 11, "settled_unix": 12, "peak_tokens": 1,
            "original": state, "applied": applied, "restored": state })
}

/// A decided-qualified action study over eight completed attempts, with `receipts` recorded.
fn check(receipts: &[serde_json::Value], drop_completion_of: Option<u32>) -> anyhow::Result<()> {
    let parent = parent();
    let uid = crate::syscall::geteuid();
    let study = plan(&parent)
        .unwrap()
        .into_iter()
        .find(|study| matches!(study.stage, Stage::Action(_)))
        .unwrap();
    let child = built(&parent, &study);
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(name(&study));
    std::fs::create_dir_all(dir.join("evidence")).unwrap();
    for path in [&dir, &dir.join("evidence")] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let private = |file: &str, bytes: Vec<u8>| {
        let path = dir.join(file);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    private("intent.json", serde_json::to_vec(&child).unwrap());
    private(
        "action-receipts.json",
        serde_json::to_vec(receipts).unwrap(),
    );
    let evidence = File::open(dir.join("evidence")).unwrap();
    for index in 0..study.min_attempts {
        let item = AttemptEvidenceV1 {
            identity: None,
            thermal: None,
            long_session: None,
            schema_version: 1,
            slot_index: index,
            average_fps: 60.0,
            native_completion: (Some(index) != drop_completion_of)
                .then(|| Box::new(completion(index))),
        };
        let slot = AttemptSlot {
            study_sha256: String::new(),
            context_sha256: String::new(),
            index,
            arm: ProtonSource::ValveStable,
            attempt: 0,
        };
        write_evidence(&evidence, &slot, &item).unwrap();
    }
    let dispositions = vec![Disposition {
        study_sha256: study.study_sha256.clone(),
        profile: study.profile,
        stage: study.stage,
        result: Some(StudyResult::Qualified),
        reason: String::new(),
    }];
    let studies = File::open(root.path()).unwrap();
    study_checks(
        &std::collections::BTreeMap::new(),
        &dispositions,
        &name(&study),
        &studies,
        uid,
        &parent,
    )
}

/// The slots the balanced schedule treats On, from the same function the verifier uses.
fn treated() -> Vec<u32> {
    let parent = parent();
    let study = plan(&parent)
        .unwrap()
        .into_iter()
        .find(|study| matches!(study.stage, Stage::Action(_)))
        .unwrap();
    let child = built(&parent, &study);
    crate::autotune::research::treatment::treatments_of(&child)
        .unwrap()
        .unwrap()
        .iter()
        .enumerate()
        .filter(|(_, treatment)| **treatment == crate::autotune::research::Treatment::On)
        .map(|(slot, _)| slot as u32)
        .collect()
}

#[test]
fn a_qualified_action_study_is_verified_only_when_every_treated_attempt_was_acted_on() {
    let on = treated();
    assert_eq!(on.len(), 4, "four treated attempts in eight");
    let every: Vec<_> = on.iter().map(|slot| receipt(*slot)).collect();
    check(&every, None).unwrap();

    // One treated attempt never received the action: eight runs are not four applied pairs.
    let error = check(&every[1..], None).unwrap_err().to_string();
    assert!(
        error.contains("ActionNotAppliedOnEveryTreatedAttempt"),
        "{error}"
    );
    // A receipt on an attempt the schedule treated Off, with every On attempt also covered.
    let off = (0..8).find(|slot| !on.contains(slot)).unwrap();
    let mut extra = every.clone();
    extra.push(receipt(off));
    let error = check(&extra, None).unwrap_err().to_string();
    assert!(error.contains("ReceiptOnAnUntreatedAttempt"), "{error}");
    // A receipt for a process no completed attempt names.
    let mut stray = every.clone();
    stray.push(receipt(50));
    let error = check(&stray, None).unwrap_err().to_string();
    assert!(error.contains("ReceiptForNoCompletedAttempt"), "{error}");
    // A treated attempt whose sealed result names no process cannot be matched: not covered.
    assert!(check(&every, Some(on[0])).is_err());
}

#[test]
fn a_qualified_comparison_over_a_cold_or_unknown_cohort_is_not_comparable_but_a_screen_may_be_cold()
{
    use crate::autotune::research::child_study::Stage;
    let parent = parent();
    let uid = crate::syscall::geteuid();
    let plan = plan(&parent).unwrap();
    let mixed = std::cell::Cell::new(false);
    let verdict = |stage_is: fn(&Stage) -> bool, cohort: Option<&str>| {
        let study = plan.iter().find(|s| stage_is(&s.stage)).unwrap();
        let mut child = built(&parent, study);
        child.prefix_cohort = cohort.map(str::to_owned);
        child.mixed_arm_caches = mixed.get();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(name(study));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.join("intent.json");
        std::fs::write(&file, serde_json::to_vec(&child).unwrap()).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        let dispositions = vec![Disposition {
            study_sha256: study.study_sha256.clone(),
            profile: study.profile,
            stage: study.stage,
            result: Some(StudyResult::Qualified),
            reason: String::new(),
        }];
        let rules = std::collections::BTreeMap::new();
        let studies = File::open(root.path()).unwrap();
        study_checks(&rules, &dispositions, &name(study), &studies, uid, &parent)
            .map_err(|error| error.to_string())
    };
    // A cold screen is not rejected for its cohort; its missing sealed report still prevents
    // the fixture from claiming that a screen actually qualified.
    let screen_error = verdict(|s| matches!(s, Stage::Screen), Some("cold")).unwrap_err();
    assert!(!screen_error.contains("ColdOrUnknownCohortNotComparable"));
    // An initialized prefix alone cannot qualify the pilot without its sealed report.
    let pilot_error = verdict(|s| matches!(s, Stage::Pilot), Some("warm")).unwrap_err();
    assert!(!pilot_error.contains("ColdOrUnknownCohortNotComparable"));
    // Arms whose own caches differed cannot qualify, however warm their prefixes were; a screen is exempt.
    mixed.set(true);
    let error = verdict(|s| matches!(s, Stage::Pilot), Some("warm")).unwrap_err();
    assert!(error.contains("MixedArmCachesNotComparable"), "{error}");
    let screen = verdict(|s| matches!(s, Stage::Screen), Some("warm")).unwrap_err();
    assert!(!screen.contains("MixedArmCachesNotComparable"), "{screen}");
    mixed.set(false);
    for cohort in [Some("cold"), None] {
        let error = verdict(|s| matches!(s, Stage::Pilot), cohort).unwrap_err();
        assert!(
            error.contains("ColdOrUnknownCohortNotComparable"),
            "{error}"
        );
    }
}

#[test]
fn independent_screen_replay_accepts_compatibility_failures_but_not_integrity_failures() {
    use crate::autotune::research::{
        cyberpunk::NativeBenchmarkFile,
        driver::build_schedule,
        journal::{AttemptOutcome, AttemptRecord},
        report_store::{build_from_dirs, write_report},
    };
    let check = |class: Option<crate::autotune::research::driver::FailureClass>, failure: &str| {
        let mut parent = parent();
        parent.uid = crate::syscall::geteuid();
        let study = plan(&parent).unwrap().remove(0);
        let mut child = built(&parent, &study);
        child.prefix_cohort = Some("cold".into());
        let root = tempfile::tempdir().unwrap();
        let studies_path = root.path().join("studies");
        let path = studies_path.join(name(&study));
        for dir in [
            &studies_path,
            &path,
            &path.join("journal"),
            &path.join("evidence"),
        ] {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let dir = File::open(&path).unwrap();
        crate::autotune::research::report_store::write_new(
            &dir,
            "intent.json",
            &serde_json::to_vec(&child).unwrap(),
        )
        .unwrap();
        let schedule = build_schedule(&child).unwrap();
        let mut journal = ResearchJournal::open(
            crate::syscall::open_dir_no_symlinks(&path.join("journal")).unwrap(),
            child.uid,
            schedule,
        )
        .unwrap();
        let evidence = File::open(path.join("evidence")).unwrap();
        for index in 0..study.min_attempts {
            let slot = journal.start().unwrap();
            let outcome = if index < 2 {
                let mut native = completion(index);
                native.build_id = child.build_id;
                native.process.uid = child.uid;
                native.process.build_id = child.build_id;
                native.process.executable_sha256 = child.game_executable_sha256.clone();
                native.proton_source = slot.arm;
                native.proton_identity_sha256 = child
                    .tools
                    .iter()
                    .find(|tool| tool.source == slot.arm)
                    .unwrap()
                    .identity_sha256
                    .clone();
                native.files = vec![NativeBenchmarkFile {
                    path: "result/summary.json".into(),
                    size_bytes: 10,
                    sha256: "d".repeat(64),
                }];
                let item = AttemptEvidenceV1 {
                    identity: None,
                    thermal: None,
                    long_session: None,
                    schema_version: 1,
                    slot_index: slot.index,
                    average_fps: 60.0,
                    native_completion: Some(Box::new(native)),
                };
                AttemptOutcome::Completed {
                    evidence_sha256: write_evidence(&evidence, &slot, &item).unwrap(),
                }
            } else {
                match class {
                    Some(class) => AttemptOutcome::ClassifiedFailure {
                        class,
                        code: failure.into(),
                    },
                    None => AttemptOutcome::Failed {
                        code: failure.into(),
                    },
                }
            };
            journal.seal(AttemptRecord { slot, outcome }).unwrap();
            if class == Some(crate::autotune::research::driver::FailureClass::Integrity)
                && index >= 2
            {
                break;
            }
        }
        let report = build_from_dirs(&child, &journal, &evidence).unwrap();
        write_report(&dir, &report).unwrap();
        drop(journal);
        let dispositions = vec![Disposition {
            study_sha256: study.study_sha256.clone(),
            profile: study.profile,
            stage: study.stage,
            result: Some(StudyResult::Qualified),
            reason: String::new(),
        }];
        let studies = File::open(studies_path).unwrap();
        let checked = study_checks(
            &Default::default(),
            &dispositions,
            &name(&study),
            &studies,
            child.uid,
            &parent,
        )
        .map_err(|error| error.to_string());
        if checked.is_ok() {
            let campaign = File::open(root.path()).unwrap();
            let mut ledger = crate::autotune::research::child_ledger::open_for_campaign(
                &campaign, child.uid, &parent,
            )
            .unwrap();
            ledger
                .record_run(&study, StudyResult::Qualified, "", study.min_attempts + 1)
                .unwrap();
            drop(ledger);
            // The fixture archives nothing; an (empty) archive is what a study with native results must have, so the
            // count check below is what is under test, not the missing-archive refusal.
            std::fs::create_dir(path.join("raw")).unwrap();
            std::fs::set_permissions(path.join("raw"), std::fs::Permissions::from_mode(0o700))
                .unwrap();
            let verification =
                verify_children(&campaign, child.uid, &parent, &|_| "/nonexistent".into()).unwrap();
            assert!(
                verification.children[0]
                    .problem
                    .as_deref()
                    .is_some_and(|reason| reason.contains("attempt count disagrees"))
            );
            let viable =
                crate::autotune::research::arm_selection::screen_fps(&campaign, child.uid, &study)
                    .unwrap();
            assert_eq!(
                viable.len(),
                2,
                "one cold-prefix screen per viable arm establishes feasibility without ranking cache warmth"
            );
            let pilot = plan(&parent)
                .unwrap()
                .into_iter()
                .find(|candidate| {
                    candidate.profile == study.profile && candidate.stage == Stage::Pilot
                })
                .unwrap();
            let inputs = crate::autotune::research::funnel_driver::inputs_for_study(
                &parent, &pilot, &viable, None,
            )
            .unwrap();
            assert_eq!(inputs.arms.len(), 2);
        }
        checked
    };
    use crate::autotune::research::driver::FailureClass;
    assert!(check(Some(FailureClass::Incompatible), "AnyDiagnostic").is_ok());
    for class in [Some(FailureClass::Integrity), None] {
        assert!(
            check(class, "ExitedWithoutNativeResult")
                .unwrap_err()
                .contains("ScreenOrPilotViabilityUnproven")
        );
    }
}
