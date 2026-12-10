use std::os::unix::fs::PermissionsExt;

use super::*;

struct Scripted(Vec<SlotRun>, Vec<String>);

impl SlotBackend for Scripted {
    fn blocked(&mut self, _case_id: &str) -> Option<&'static str> {
        None
    }

    fn poll(
        &mut self,
        case_id: &str,
        _budget: SlotBudget,
        _fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<SlotPoll> {
        self.1.push(case_id.to_owned());
        Ok(SlotPoll::Finished(self.0.remove(0)))
    }
}

fn settle(
    campaign: &File,
    intent: &crate::autotune::research::ResearchIntentV1,
    backend: &mut dyn SlotBackend,
) -> Settled {
    settle_pending(
        campaign,
        crate::syscall::geteuid(),
        intent,
        backend,
        &mut SlotProgress::default(),
        &mut || Ok(()),
    )
    .unwrap()
}

fn intent() -> crate::autotune::research::ResearchIntentV1 {
    let mut intent = crate::autotune::research::tests::intent();
    intent.max_attempts = 12;
    // A campaign starts its slots only in the boot it was admitted in (Audit 35 section 6.3).
    intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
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
    assert_eq!(settle(&campaign, &intent, &mut backend), Settled::Terminal);
    assert_eq!(backend.1, [NATIVE]);
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    assert_eq!(record.outcome, "executed");
    assert_eq!(record.spent, spent(90));
    // A restart finds the terminal record and runs nothing again.
    assert_eq!(settle(&campaign, &intent, &mut backend), Settled::Terminal);
    assert_eq!(backend.1, [NATIVE]);
    // A scripted backend leaves no launch tree: an execution claimed by digest alone is never accepted.
    assert_eq!(
        replay(&campaign, uid, &intent),
        Some(format!("DedicatedSlotEvidenceMissing:{NATIVE}"))
    );
}

#[test]
fn an_unavailable_backend_blocks_only_its_case_and_spends_nothing() {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    settle(&campaign, &intent, &mut UnavailableBackend);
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
    settle(&campaign, &intent, &mut backend);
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
        settle(&campaign, &intent, &mut backend),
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
    settle(&campaign, &original, &mut backend);
    assert!(backend.1.is_empty());
    // A record written for another intent is foreign to this campaign.
    let intent = intent();
    settle(&campaign, &intent, &mut UnavailableBackend);
    let mut other = intent.clone();
    other.build_id += 1;
    assert_eq!(
        replay(&campaign, uid, &other),
        Some(format!("DedicatedSlotRecordForeign:{NATIVE}"))
    );
}

#[test]
fn a_slot_that_failed_is_a_terminal_failure_with_its_spend_and_one_that_charged_evidence_keeps_its_tree()
 {
    let uid = crate::syscall::geteuid();
    let intent = intent();
    // Audit 36 section 9.4: a failure before the tree held an intent charges no bytes and stands on its record alone; one that
    // charged bytes had a tree, and that tree missing now is evidence removed, never a prelaunch failure.
    for (bytes, expected) in [
        (0, None),
        (1, Some(format!("DedicatedSlotEvidenceMissing:{NATIVE}"))),
    ] {
        let (_dir, campaign) = campaign();
        let charged = Spent {
            evidence_bytes: bytes,
            ..spent(120)
        };
        let mut backend = Scripted(
            vec![SlotRun::Failed {
                code: "LaunchNotCancelledInTime",
                spent: charged,
            }],
            vec![],
        );
        settle(&campaign, &intent, &mut backend);
        let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
        assert_eq!(
            (record.outcome.as_str(), record.code.as_str()),
            ("failed", "LaunchNotCancelledInTime")
        );
        assert_eq!(record.spent, charged);
        assert_eq!(replay(&campaign, uid, &intent), expected, "{bytes} bytes");
        // Reconciliation before retirement agrees with replay: the charged failure without its tree is contradictory.
        assert_eq!(
            population(&campaign, uid, &intent).is_ok(),
            bytes == 0,
            "{bytes} bytes"
        );
    }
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
    settle(&campaign, &intent, &mut UnavailableBackend);
    std::fs::write(dir.path().join(DIR).join("extra.json"), b"{}").unwrap();
    assert_eq!(
        replay(&campaign, uid, &intent),
        Some("DedicatedSlotRecordUnexpected:extra.json".to_owned())
    );
}

/// A backend whose case runs for a number of bounded ticks before it finishes.
struct Ticking {
    ticks: u32,
    polls: u32,
    finish: SlotRun,
}

impl SlotBackend for Ticking {
    fn blocked(&mut self, _case_id: &str) -> Option<&'static str> {
        None
    }

    fn poll(
        &mut self,
        _case_id: &str,
        _budget: SlotBudget,
        _fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<SlotPoll> {
        self.polls += 1;
        if self.polls < self.ticks {
            Ok(SlotPoll::Pending)
        } else {
            Ok(SlotPoll::Finished(self.finish.clone()))
        }
    }
}

#[test]
fn a_running_slot_is_advanced_by_bounded_ticks_after_its_started_record_is_durable() {
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    let mut backend = Ticking {
        ticks: 3,
        polls: 0,
        finish: SlotRun::Executed {
            evidence_sha256: "ab".repeat(32),
            spent: spent(90),
        },
    };
    let mut progress = SlotProgress::default();
    for tick in 1..3 {
        assert_eq!(
            settle_pending(
                &campaign,
                uid,
                &intent,
                &mut backend,
                &mut progress,
                &mut || Ok(())
            )
            .unwrap(),
            Settled::Pending,
            "tick {tick} returns without holding the controller"
        );
        let started = read_started(&campaign, uid, NATIVE).unwrap().unwrap();
        assert_eq!(started.intent_sha256, intent.digest().unwrap());
        assert!(read_record(&campaign, uid, NATIVE).unwrap().is_none());
        // Mid-run, the slot is unsettled: the campaign cannot verify as terminal.
        assert_eq!(
            replay(&campaign, uid, &intent),
            Some(format!("DedicatedSlotUnsettled:{NATIVE}"))
        );
    }
    assert_eq!(
        settle_pending(
            &campaign,
            uid,
            &intent,
            &mut backend,
            &mut progress,
            &mut || Ok(())
        )
        .unwrap(),
        Settled::Terminal
    );
    assert_eq!(backend.polls, 3);
    assert_eq!(
        read_record(&campaign, uid, NATIVE)
            .unwrap()
            .unwrap()
            .outcome,
        "executed"
    );
    assert_eq!(
        replay(&campaign, uid, &intent),
        Some(format!("DedicatedSlotEvidenceMissing:{NATIVE}"))
    );
}

#[test]
fn a_restart_never_reruns_a_started_slot_and_charges_an_unknown_spend_its_whole_reservation() {
    // Without a backend that can settle it, an interrupted slot keeps its ownership and writes no terminal record.
    let (_dir, campaign) = campaign();
    let intent = intent();
    let uid = crate::syscall::geteuid();
    let mut first = Ticking {
        ticks: 5,
        polls: 0,
        finish: SlotRun::Blocked { code: "Never" },
    };
    let mut progress = SlotProgress::default();
    assert_eq!(
        settle_pending(
            &campaign,
            uid,
            &intent,
            &mut first,
            &mut progress,
            &mut || Ok(())
        )
        .unwrap(),
        Settled::Pending
    );
    // The controller restarts: fresh progress and a fresh backend.
    let mut restarted = Ticking {
        ticks: 1,
        polls: 0,
        finish: SlotRun::Executed {
            evidence_sha256: "ab".repeat(32),
            spent: spent(1),
        },
    };
    assert_eq!(
        settle(&campaign, &intent, &mut restarted),
        Settled::OwnershipUnresolved("DedicatedSlotInterrupted")
    );
    assert_eq!(restarted.polls, 0, "a started slot is never run again");
    assert!(read_record(&campaign, uid, NATIVE).unwrap().is_none());

    // A backend that settles the interrupted slot from its own records ends it failed, charged the whole reservation.
    struct Settles;
    impl SlotBackend for Settles {
        fn blocked(&mut self, _: &str) -> Option<&'static str> {
            None
        }
        fn poll(
            &mut self,
            _: &str,
            _: SlotBudget,
            _: &mut dyn FnMut() -> anyhow::Result<()>,
        ) -> anyhow::Result<SlotPoll> {
            unreachable!("an interrupted slot is never polled")
        }
        fn settle_interrupted(&mut self, _: &str) -> SlotRun {
            SlotRun::Executed {
                evidence_sha256: "ab".repeat(32),
                // The backend's execution account cannot reduce the interrupted reservation.
                spent: Spent {
                    evidence_bytes: 0,
                    ..spent(1)
                },
            }
        }
    }
    assert_eq!(settle(&campaign, &intent, &mut Settles), Settled::Terminal);
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    let plan = ObligationPlanV1::for_intent(&intent).unwrap();
    let reserved = plan
        .obligations
        .iter()
        .find(|slot| slot.case_id == NATIVE)
        .unwrap();
    assert_eq!(record.outcome, "failed");
    assert_eq!(record.code, "DedicatedSlotInterrupted");
    assert_eq!(
        record.spent.active_seconds,
        reserved.reserved_active_seconds
    );
    assert_eq!(
        record.spent.settlement_seconds,
        reserved.reserved_settlement_seconds
    );
    assert_eq!(replay(&campaign, uid, &intent), None);
}

#[test]
fn replay_binds_what_ran_to_its_started_record_and_what_was_blocked_to_none() {
    let uid = crate::syscall::geteuid();
    let intent = intent();
    // An executed record with no started record never ran under this controller's account.
    let (dir, unbound) = campaign();
    forged(
        &dir,
        &SlotRecordV1 {
            record: RECORD.into(),
            case_id: NATIVE.into(),
            intent_sha256: intent.digest().unwrap(),
            outcome: "executed".into(),
            code: String::new(),
            evidence_sha256: Some("ab".repeat(32)),
            spent: spent(90),
        },
    );
    assert_eq!(
        replay(&unbound, uid, &intent),
        Some(format!("DedicatedSlotStartUnbound:{NATIVE}"))
    );
    // A slot that started and then reported blocked is a failure charged its reservation, never a free block.
    let (_dir, campaign) = campaign();
    let mut backend = Scripted(
        vec![SlotRun::Blocked {
            code: "LostCapability",
        }],
        vec![],
    );
    settle(&campaign, &intent, &mut backend);
    let record = read_record(&campaign, uid, NATIVE).unwrap().unwrap();
    assert_eq!(
        (record.outcome.as_str(), record.code.as_str()),
        ("failed", "LostCapability")
    );
    assert!(record.spent.active_seconds > 0);
    assert_eq!(replay(&campaign, uid, &intent), None);
    // A started record for another intent is foreign.
    let mut other = intent.clone();
    other.build_id += 1;
    assert_eq!(
        replay(&campaign, uid, &other),
        Some(format!("DedicatedSlotRecordForeign:{NATIVE}"))
    );
}

#[test]
fn a_campaign_never_starts_a_slot_outside_the_boot_it_was_admitted_in() {
    let (_dir, campaign) = campaign();
    let mut intent = intent();
    intent.boot_id = "00000000-0000-4000-8000-000000000000".into();
    let mut backend = Scripted(Vec::new(), Vec::new());
    let error = settle_pending(
        &campaign,
        crate::syscall::geteuid(),
        &intent,
        &mut backend,
        &mut SlotProgress::default(),
        &mut || Ok(()),
    )
    .expect_err("another boot's campaign starts nothing");
    assert!(
        error.to_string().starts_with("DedicatedSlotBootForeign"),
        "{error}"
    );
    assert!(backend.1.is_empty(), "the backend is never polled");
    assert!(
        read_started(&campaign, crate::syscall::geteuid(), NATIVE)
            .unwrap()
            .is_none(),
        "no started record is written"
    );
}
