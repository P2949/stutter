use super::*;

#[test]
fn urgent_observations_survive_simultaneous_cancellation_and_deadline() {
    for class in [
        FailureClass::Integrity,
        FailureClass::Health,
        FailureClass::OwnershipUnresolved,
    ] {
        for cancel in [false, true] {
            let (_dir, mut driver, intent) = setup(4);
            let mut host = fake();
            let now = intent.issued_unix_seconds + 1;
            assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
            host.polls.push_back(Progress::Failed {
                class,
                code: "Urgent".into(),
            });
            if cancel {
                driver.cancel();
            }
            let step = driver
                .tick(&mut host, intent.deadline_unix_seconds)
                .unwrap();
            if class == FailureClass::OwnershipUnresolved {
                assert!(matches!(step, Step::OwnershipUnresolved(_)));
            } else {
                assert!(
                    matches!(step, Step::Sealed(ref record) if matches!(record.outcome, AttemptOutcome::ClassifiedFailure { class: found, .. } if found == class))
                );
                assert_eq!(
                    driver
                        .tick(&mut host, intent.deadline_unix_seconds + 1)
                        .unwrap(),
                    if class == FailureClass::Health {
                        Step::Stopped(FailureClass::Health)
                    } else {
                        Step::Stopped(class)
                    }
                );
            }
        }
    }
}

#[test]
fn typed_attempt_failures_stop_or_continue_without_interpreting_their_message() {
    for class in [
        FailureClass::Incompatible,
        FailureClass::Environment,
        FailureClass::Resource,
        FailureClass::Integrity,
        FailureClass::Health,
        FailureClass::OwnershipUnresolved,
    ] {
        let (_dir, mut driver, intent) = setup(4);
        let mut host = fake();
        let now = intent.issued_unix_seconds + 1;
        assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
        host.polls.push_back(Progress::Failed {
            class,
            code: "SameDiagnostic".into(),
        });
        let step = driver.tick(&mut host, now + 1).unwrap();
        if class == FailureClass::OwnershipUnresolved {
            assert!(matches!(step, Step::OwnershipUnresolved(_)));
            assert!(
                driver.records().is_err(),
                "started attempt must stay unsealed"
            );
            assert!(driver.tick(&mut host, now + 2).is_err());
        } else {
            assert!(matches!(step, Step::Sealed(_)));
            let next = driver.tick(&mut host, now + 2).unwrap();
            match class {
                FailureClass::Incompatible => assert_eq!(next, Step::Running(1)),
                FailureClass::Health => assert_eq!(next, Step::Stopped(FailureClass::Health)),
                _ => assert_eq!(next, Step::Stopped(class)),
            }
        }
        assert_eq!(
            host.launches,
            if class == FailureClass::Incompatible {
                2
            } else {
                1
            }
        );
    }
}

#[test]
fn rejected_evidence_is_sealed_then_latches_an_integrity_stop() {
    let (_dir, mut driver, intent) = setup(4);
    let mut host = fake();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    host.polls.push_back(Progress::Finished {
        evidence: Box::new(ev(999)),
    });
    assert!(matches!(
        driver.tick(&mut host, now + 1).unwrap(),
        Step::Sealed(_)
    ));
    assert_eq!(
        driver.tick(&mut host, now + 2).unwrap(),
        Step::Stopped(FailureClass::Integrity)
    );
    assert_eq!(host.launches, 1);
}

#[test]
fn rejected_evidence_is_not_hidden_by_cancellation() {
    let (_dir, mut driver, intent) = setup(4);
    let mut host = fake();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    host.polls.push_back(Progress::Finished {
        evidence: Box::new(ev(999)),
    });
    driver.cancel();
    assert!(
        matches!(driver.tick(&mut host, now + 1).unwrap(), Step::Sealed(ref record) if matches!(record.outcome, AttemptOutcome::ClassifiedFailure { class: FailureClass::Integrity, .. }))
    );
    assert_eq!(
        driver.tick(&mut host, now + 2).unwrap(),
        Step::Stopped(FailureClass::Integrity)
    );
}

#[test]
fn a_restarted_driver_reconstructs_a_terminal_class_from_the_sealed_journal() {
    for class in [
        FailureClass::Integrity,
        FailureClass::Environment,
        FailureClass::Resource,
        FailureClass::Health,
    ] {
        let (dir, mut driver, intent) = setup(4);
        let mut host = fake();
        let now = intent.issued_unix_seconds + 1;
        assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
        host.polls.push_back(Progress::Failed {
            class,
            code: "SameDiagnostic".into(),
        });
        assert!(matches!(
            driver.tick(&mut host, now + 1).unwrap(),
            Step::Sealed(_)
        ));
        drop(driver);
        let schedule = build_schedule(&intent).unwrap();
        let len = schedule.len();
        let journal = ResearchJournal::open(
            crate::syscall::open_dir_no_symlinks(&dir.path().join("journal")).unwrap(),
            intent.uid,
            schedule,
        )
        .unwrap();
        let root =
            File::from(crate::syscall::open_dir_no_symlinks(&dir.path().join("dispatch")).unwrap());
        let evidence =
            File::from(crate::syscall::open_dir_no_symlinks(&dir.path().join("evidence")).unwrap());
        let mut recovered = Driver::new(journal, intent, root, evidence, len);
        let expected = if class == FailureClass::Health {
            Step::Stopped(FailureClass::Health)
        } else {
            Step::Stopped(class)
        };
        assert_eq!(recovered.tick(&mut host, now + 2).unwrap(), expected);
        assert_eq!(host.launches, 1);
    }
}
#[test]
fn typed_launch_failures_stop_after_settlement_and_unresolved_ownership_is_retained() {
    for class in [
        FailureClass::Environment,
        FailureClass::Resource,
        FailureClass::Integrity,
        FailureClass::Health,
        FailureClass::OwnershipUnresolved,
    ] {
        let (_dir, mut driver, intent) = setup(4);
        let mut host = fake();
        host.launch_class = Some(class);
        let now = intent.issued_unix_seconds + 1;
        let first = driver.tick(&mut host, now).unwrap();
        if class == FailureClass::OwnershipUnresolved {
            assert_eq!(first, Step::OwnershipUnresolved("SettlementUnproven"));
            assert_eq!(host.aborts, 0);
            assert!(driver.tick(&mut host, now + 1).is_err());
        } else {
            assert!(
                matches!(first, Step::Sealed(ref record) if matches!(record.outcome, AttemptOutcome::ClassifiedFailure { class: found, .. } if found == class))
            );
            let next = driver.tick(&mut host, now + 1).unwrap();
            assert_eq!(
                next,
                if class == FailureClass::Health {
                    Step::Stopped(FailureClass::Health)
                } else {
                    Step::Stopped(class)
                }
            );
            assert_eq!(host.aborts, 1);
        }
        assert_eq!(host.launches, 1);
    }
}
#[test]
fn launch_refusal_timeout_and_cancel_seal_failed_without_replay() {
    let (_dir, mut driver, intent) = setup(4);
    let mut host = fake();
    host.launch_fails = true;
    let now = intent.issued_unix_seconds + 1;
    let Step::Sealed(record) = driver.tick(&mut host, now).unwrap() else {
        panic!("launch refusal must seal")
    };
    assert_eq!(
        record.outcome,
        AttemptOutcome::ClassifiedFailure {
            class: FailureClass::Environment,
            code: "LaunchRefused".into()
        }
    );
    assert_eq!(host.aborts, 1);
    host.launch_fails = false;
    assert_eq!(
        driver.tick(&mut host, now + 1).unwrap(),
        Step::Stopped(FailureClass::Environment)
    );
    let (_other_dir, mut driver, _) = setup(4);
    assert_eq!(driver.tick(&mut host, now + 1).unwrap(), Step::Running(0));
    let Step::Sealed(record) = driver.tick(&mut host, now + 1 + 100).unwrap() else {
        panic!("timeout must seal")
    };
    assert_eq!(
        record.outcome,
        AttemptOutcome::Failed {
            code: "AttemptTimeout".into()
        }
    );
    assert_eq!(driver.tick(&mut host, now + 200).unwrap(), Step::Running(1));
    driver.cancel();
    let Step::Sealed(record) = driver.tick(&mut host, now + 201).unwrap() else {
        panic!("cancel must seal")
    };
    assert_eq!(
        record.outcome,
        AttemptOutcome::Failed {
            code: "Cancelled".into()
        }
    );
    assert_eq!(driver.tick(&mut host, now + 202).unwrap(), Step::Cancelled);
    assert_eq!(host.launches, 3);
}

/// A timeout, budget stop or cancellation no longer blocks the tick for the settlement window: the host is asked one
/// bounded step per tick, the attempt stays active and the tick reports it running, and the outcome is sealed only
/// when settlement is proven. An unproven settlement is an error, never a seal over a possibly running game.
#[test]
fn a_stop_waits_for_proven_settlement_one_step_per_tick_and_never_seals_over_an_unsettled_game() {
    use crate::autotune::research::steam_host::StopStep::{Pending, Settled, Unsettled};
    let (_dir, mut driver, intent) = setup(4);
    let mut host = fake();
    host.abort_steps = [Pending, Pending, Settled].into();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    // The attempt timed out: the stop begins and is still settling; nothing is sealed yet.
    assert_eq!(driver.tick(&mut host, now + 101).unwrap(), Step::Running(0));
    assert!(driver.abort_pending());
    assert_eq!(driver.tick(&mut host, now + 102).unwrap(), Step::Running(0));
    assert!(driver.abort_pending());
    // Proven settled: the outcome the stop began with is sealed.
    let Step::Sealed(record) = driver.tick(&mut host, now + 103).unwrap() else {
        panic!("a settled stop seals")
    };
    assert_eq!(
        record.outcome,
        AttemptOutcome::Failed {
            code: "AttemptTimeout".into()
        }
    );
    assert!(!driver.abort_pending());
    assert_eq!(
        host.launches, 1,
        "a stop in progress never starts another launch"
    );
    // Never proven: an error on that tick, nothing sealed, and the stop is still owed.
    let (_other, mut driver, intent) = setup(4);
    let mut host = fake();
    host.abort_steps = [Pending, Unsettled].into();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    assert_eq!(driver.tick(&mut host, now + 101).unwrap(), Step::Running(0));
    assert!(driver.tick(&mut host, now + 102).is_err());
    assert!(
        driver.abort_pending(),
        "an unsettled game keeps the stop pending"
    );
    // A cancellation that waits for settlement (an explicit shutdown) ticks through the window to the seal.
    let (_third, mut driver, intent) = setup(4);
    let mut host = fake();
    host.abort_steps = [Pending, Settled].into();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    driver.cancel();
    let Step::Sealed(record) = driver
        .tick_cancelled_to_settlement(&mut host, now + 1)
        .unwrap()
    else {
        panic!("a cancelled attempt seals once settled")
    };
    assert_eq!(
        record.outcome,
        AttemptOutcome::Failed {
            code: "Cancelled".into()
        }
    );
}

/// Using the desktop pauses a study, it does not end it: the interrupted attempt stays a failure and the next safe
/// window continues the schedule. The third interruption is terminal, and the journal reopens with what was recorded.
#[test]
fn two_interruptions_are_survived_and_the_third_ends_the_study() {
    let (_dir, mut driver, intent) = setup(8);
    let mut host = fake();
    let mut now = intent.issued_unix_seconds + 1;
    let mut classes = Vec::new();
    for _ in 0..3 {
        let step = driver.tick(&mut host, now).unwrap();
        assert!(
            matches!(step, Step::Running(_)),
            "after {classes:?}: {step:?}"
        );
        host.polls.push_back(Progress::Failed {
            class: FailureClass::Interrupted,
            code: "DesktopInterrupted".into(),
        });
        let Step::Sealed(record) = driver.tick(&mut host, now + 1).unwrap() else {
            panic!("the interruption must seal")
        };
        let AttemptOutcome::ClassifiedFailure { class, .. } = record.outcome else {
            panic!("a classified failure")
        };
        classes.push(class);
        now += 2;
    }
    assert_eq!(
        classes,
        [
            FailureClass::Interrupted,
            FailureClass::Interrupted,
            FailureClass::Environment
        ]
    );
    assert_eq!(
        driver.tick(&mut host, now).unwrap(),
        Step::Stopped(FailureClass::Environment)
    );
    // The two interrupted tries are kept beside slot 0 and only its last try, the terminal one, is its result.
    let records = driver.records().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!((records[0].slot.index, records[0].slot.attempt), (0, 2));
}

/// A cancelled launch that settles, and a launch left unresolved that refuses another, are the benign faults G6 names;
/// each leaves its raw record beside the study (never inside the dispatch root), in the form the matrix verifier reads.
#[test]
fn a_cancelled_launch_and_an_unresolved_one_leave_their_fault_records() {
    use crate::autotune::research::fault_matrix::{records, semantics};
    let read = |dir: &tempfile::TempDir, name: &str| -> Option<serde_json::Value> {
        serde_json::from_slice(&std::fs::read(dir.path().join(name)).ok()?).ok()
    };

    let (dir, mut driver, intent) = setup(4);
    driver.intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    let mut host = fake();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    driver.cancel();
    assert!(matches!(
        driver
            .tick_cancelled_to_settlement(&mut host, now + 1)
            .unwrap(),
        Step::Sealed(_)
    ));
    let record =
        read(&dir, records::LAUNCH_CANCELLATION_FILE).expect("a cancelled launch is recorded");
    assert_eq!(record["outcome"], "passed");
    assert_eq!(
        semantics::reconstructed("launch_cancellation_bounded", &record),
        Ok(()),
        "{record}"
    );
    // Nothing but attempt directories may sit in the dispatch root.
    assert!(
        std::fs::read_dir(dir.path().join("dispatch"))
            .unwrap()
            .all(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("0000")
            })
    );

    let (dir, mut driver, intent) = setup(4);
    driver.intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    let mut host = fake();
    host.launch_class = Some(FailureClass::OwnershipUnresolved);
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(
        driver.tick(&mut host, now).unwrap(),
        Step::OwnershipUnresolved("SettlementUnproven")
    );
    assert!(read(&dir, records::UNRESOLVED_OWNERSHIP_FILE).is_none());
    assert!(driver.tick(&mut host, now + 1).is_err());
    let record = read(&dir, records::UNRESOLVED_OWNERSHIP_FILE).expect("the refusal is recorded");
    assert_eq!(
        semantics::reconstructed("unresolved_launch_retains_ownership", &record),
        Ok(())
    );
}

/// A desktop interruption of a launched attempt is the focus fault as it happened: the record carries the code and the
/// times of the interruption and of the proven settlement, and the verifier derives the bound itself.
#[test]
fn a_desktop_interruption_of_a_launched_attempt_leaves_its_focus_record() {
    use crate::autotune::research::fault_matrix::{records, semantics};
    let (dir, mut driver, intent) = setup(4);
    driver.intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    let mut host = fake();
    let now = intent.issued_unix_seconds + 1;
    assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
    host.polls.push_back(Progress::Failed {
        class: FailureClass::Interrupted,
        code: "DesktopInterrupted".into(),
    });
    assert!(matches!(
        driver.tick(&mut host, now + 1).unwrap(),
        Step::Sealed(_)
    ));
    let record: serde_json::Value = serde_json::from_slice(
        &std::fs::read(dir.path().join(records::FOCUS_INTERRUPTION_FILE))
            .expect("an interruption is recorded"),
    )
    .unwrap();
    assert_eq!(record["class"], "focus_interruption_cancels_and_restores");
    assert_eq!(record["detail"]["code"], "DesktopInterrupted");
    // The worker's history arrives at assembly; without it the record cannot stand.
    assert!(semantics::reconstructed("focus_interruption_cancels_and_restores", &record).is_err());
    let mut with_history = record.clone();
    let entry = |event: &str| {
        serde_json::json!({ "event": event, "pid": 5, "start_ticks": 50, "transaction": "t", "success": true,
            "boot_id": "b", "action_id": "a" })
    };
    with_history["detail"]["worker_history"] =
        serde_json::json!([entry("prepared"), entry("applied"), entry("restored")]);
    assert_eq!(
        semantics::reconstructed("focus_interruption_cancels_and_restores", &with_history),
        Ok(()),
        "{with_history}"
    );
}

/// The allowance of interruptions is the campaign's, not each study's: what one study already went on after is spent for
/// every other, and a journal beside it that cannot be read leaves none.
#[test]
fn two_interruptions_in_all_are_allowed_across_the_studies_of_a_campaign() {
    use std::os::unix::fs::PermissionsExt;
    let interrupted_by = |earlier_elsewhere: usize| {
        let root = tempfile::tempdir().unwrap();
        let studies = root.path().join("studies");
        std::fs::create_dir(&studies).unwrap();
        std::fs::set_permissions(&studies, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (here, other) = (studies.join("here"), studies.join("other"));
        for dir in [&here, &other] {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let (mut driver, intent) = setup_at(&here, 4, None);
        let (_, _) = setup_at(&other, 4, None);
        for attempt in 0..earlier_elsewhere {
            std::fs::write(
                other
                    .join("journal")
                    .join(format!("0000.try{attempt}.json")),
                b"{}",
            )
            .unwrap();
        }
        let mut host = fake();
        let now = intent.issued_unix_seconds + 1;
        assert_eq!(driver.tick(&mut host, now).unwrap(), Step::Running(0));
        host.polls.push_back(Progress::Failed {
            class: FailureClass::Interrupted,
            code: "DesktopInterrupted".into(),
        });
        let Step::Sealed(record) = driver.tick(&mut host, now + 1).unwrap() else {
            panic!("an interrupted attempt is sealed");
        };
        record.outcome
    };
    // None, or one, spent elsewhere: still an interruption the study goes on after.
    for spent in [0, 1] {
        assert!(interrupted_by(spent).is_interruption(), "{spent} spent");
    }
    // Two spent elsewhere: this one is the terminal environmental failure it then is.
    assert!(!interrupted_by(2).is_interruption());
    assert!(matches!(
        interrupted_by(2),
        AttemptOutcome::ClassifiedFailure {
            class: FailureClass::Environment,
            ..
        }
    ));
}
