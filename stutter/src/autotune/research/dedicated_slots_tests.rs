use std::os::unix::fs::PermissionsExt;

use super::*;

struct Scripted(Vec<SlotRun>, Vec<String>);

impl SlotBackend for Scripted {
    fn run(&mut self, case_id: &str, _budget: SlotBudget) -> SlotRun {
        self.1.push(case_id.to_owned());
        self.0.remove(0)
    }
}

fn intent() -> crate::autotune::research::ResearchIntentV1 {
    let mut intent = crate::autotune::research::tests::intent();
    intent.max_attempts = 12;
    intent.max_attempt_seconds = 600;
    intent.max_active_seconds = 3_500;
    intent.max_evidence_bytes = 20 * 1024 * 1024 * 1024;
    intent.obligation_plan = Some(2);
    intent
}

fn campaign() -> (tempfile::TempDir, File) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = File::open(dir.path()).unwrap();
    (dir, file)
}

const NATIVE: &str = "launch_cancellation_bounded";

fn spent(active: u64) -> Spent {
    Spent {
        active_seconds: active,
        settlement_seconds: 10,
        evidence_bytes: 1,
    }
}

#[test]
fn a_reserved_slot_runs_once_and_ends_in_one_terminal_record_that_a_second_pass_never_reruns() {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    let mut backend = Scripted(
        vec![SlotRun::Executed {
            evidence_sha256: "ab".repeat(32),
            spent: spent(90),
        }],
        vec![],
    );
    assert_eq!(
        settle_pending(&campaign, uid, &intent, &mut backend).unwrap(),
        Settled::Terminal
    );
    assert_eq!(backend.1, [NATIVE]);
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    assert_eq!(record.outcome, "executed");
    assert_eq!(record.spent, spent(90));
    // A restart finds the terminal record and runs nothing again.
    assert_eq!(
        settle_pending(&campaign, uid, &intent, &mut backend).unwrap(),
        Settled::Terminal
    );
    assert_eq!(backend.1, [NATIVE]);
    assert_eq!(replay(&campaign, uid, &intent), None);
}

#[test]
fn an_unavailable_backend_blocks_only_its_case_and_spends_nothing() {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    settle_pending(&campaign, uid, &intent, &mut UnavailableBackend).unwrap();
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    assert_eq!(
        (record.outcome.as_str(), record.spent),
        ("blocked", Spent::default())
    );
    assert_eq!(record.code, "BlockedNoDedicatedSlotBackend");
    assert!(
        read_record(&campaign, uid, "wrong_target_refused")
            .unwrap()
            .is_none()
    );
    assert_eq!(replay(&campaign, uid, &intent), None);
}

#[test]
fn a_slot_that_spends_beyond_its_reservation_is_recorded_as_failed_with_the_real_spend_and_replay_names_it()
 {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    let mut backend = Scripted(
        vec![SlotRun::Executed {
            evidence_sha256: "ab".repeat(32),
            spent: spent(601),
        }],
        vec![],
    );
    settle_pending(&campaign, uid, &intent, &mut backend).unwrap();
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    assert_eq!(record.outcome, "failed");
    assert_eq!(record.code, "DedicatedSlotExceededItsReservation");
    assert_eq!(record.spent.active_seconds, 601);
    assert_eq!(
        replay(&campaign, uid, &intent),
        Some(format!("DedicatedSlotExceeded:{NATIVE}"))
    );
}

#[test]
fn unresolved_ownership_writes_no_terminal_record_and_keeps_the_campaign() {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    let mut backend = Scripted(vec![SlotRun::OwnershipUnresolved { code: "Owned" }], vec![]);
    assert_eq!(
        settle_pending(&campaign, uid, &intent, &mut backend).unwrap(),
        Settled::OwnershipUnresolved("Owned")
    );
    assert!(read_record(&campaign, uid, NATIVE).unwrap().is_none());
}

#[test]
fn a_plan_without_dedicated_slots_runs_nothing_and_a_foreign_record_fails_replay() {
    let (_dir, campaign) = campaign();
    let uid = crate::syscall::geteuid();
    let mut original = intent();
    original.obligation_plan = None;
    let mut backend = Scripted(vec![], vec![]);
    settle_pending(&campaign, uid, &original, &mut backend).unwrap();
    assert!(backend.1.is_empty());
    // A record written for another intent is foreign to this campaign.
    let intent = intent();
    settle_pending(&campaign, uid, &intent, &mut UnavailableBackend).unwrap();
    let mut other = intent.clone();
    other.build_id += 1;
    assert_eq!(
        replay(&campaign, uid, &other),
        Some(format!("DedicatedSlotRecordForeign:{NATIVE}"))
    );
}

#[test]
fn a_slot_that_ran_and_did_not_hold_is_a_terminal_failure_with_its_spend() {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    let mut backend = Scripted(
        vec![SlotRun::Failed {
            code: "LaunchNotCancelledInTime",
            spent: spent(120),
        }],
        vec![],
    );
    settle_pending(&campaign, uid, &intent, &mut backend).unwrap();
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    assert_eq!(
        (record.outcome.as_str(), record.code.as_str()),
        ("failed", "LaunchNotCancelledInTime")
    );
    assert_eq!(record.spent, spent(120));
    assert_eq!(replay(&campaign, uid, &intent), None);
}

fn forged(dir: &tempfile::TempDir, record: &SlotRecordV1) {
    let slots = dir.path().join(DIR);
    std::fs::create_dir_all(&slots).unwrap();
    let path = slots.join(format!("{}.json", record.case_id));
    std::fs::write(&path, serde_json::to_vec(record).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
}

#[test]
fn replay_refuses_a_record_whose_outcome_contradicts_what_it_claims_and_any_unknown_file() {
    let uid = crate::syscall::geteuid();
    let intent = intent();
    let base = SlotRecordV1 {
        record: RECORD.into(),
        case_id: NATIVE.into(),
        intent_sha256: intent.digest().unwrap(),
        outcome: "executed".into(),
        code: String::new(),
        evidence_sha256: Some("ab".repeat(32)),
        spent: spent(90),
    };
    type Edit = fn(&mut SlotRecordV1);
    let edits: [(&str, Edit); 6] = [
        ("blocked but spent", |r| {
            r.outcome = "blocked".into();
            r.code = "X".into();
            r.evidence_sha256 = None;
        }),
        ("executed without evidence", |r| r.evidence_sha256 = None),
        ("executed with a failure code", |r| r.code = "Failed".into()),
        ("executed with a malformed digest", |r| {
            r.evidence_sha256 = Some("zz".into())
        }),
        ("failed with evidence", |r| {
            r.outcome = "failed".into();
            r.code = "X".into();
        }),
        ("an unknown outcome", |r| r.outcome = "passed".into()),
    ];
    for (what, edit) in edits {
        let (dir, campaign) = campaign();
        let mut record = base.clone();
        edit(&mut record);
        forged(&dir, &record);
        assert_eq!(
            replay(&campaign, uid, &intent),
            Some(format!("DedicatedSlotOutcomeInconsistent:{NATIVE}")),
            "{what}"
        );
    }
    // A file that is no reserved slot's record is neither ignored nor tolerated.
    let (dir, campaign) = campaign();
    settle_pending(&campaign, uid, &intent, &mut UnavailableBackend).unwrap();
    std::fs::write(dir.path().join(DIR).join("extra.json"), b"{}").unwrap();
    assert_eq!(
        replay(&campaign, uid, &intent),
        Some("DedicatedSlotRecordUnexpected:extra.json".to_owned())
    );
}
