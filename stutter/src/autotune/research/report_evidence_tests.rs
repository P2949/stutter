use super::*;

#[test]
fn evidence_written_before_a_failed_seal_is_classified_and_budgeted() {
    let (intent, schedule) = super::study(2);
    let slot = schedule[0].clone();
    let item = AttemptEvidenceV1 {
        identity: None,
        thermal: None,
        long_session: None,
        schema_version: 1,
        slot_index: slot.index,
        average_fps: 60.0,
        native_completion: None,
    };
    let charged_bytes = super::super::super::report_store::evidence_cost(&item).unwrap();
    let records = vec![AttemptRecord {
        slot,
        outcome: AttemptOutcome::Failed {
            code: "EvidencePersistenceFailed".into(),
        },
    }];
    let evidence = BTreeMap::from([(0, item.clone())]);
    let report = build_report(&intent, &records, &evidence).unwrap();
    assert_eq!(report.unqualified_evidence[0].slot_index, 0);
    assert_eq!(
        report.unqualified_evidence[0].evidence_sha256,
        item.digest().unwrap()
    );
    assert_eq!(report.unqualified_evidence[0].charged_bytes, charged_bytes);
    assert_eq!(
        report.unqualified_evidence[0].disposition,
        "UnsealedAfterNonCompletedAttempt"
    );
}

#[test]
fn tampered_evidence_and_schedule_drift_are_rejected() {
    let (intent, schedule) = super::study(6);
    let (records, mut evidence) = super::run(&schedule, |_| Some(60.0));
    evidence.get_mut(&0).unwrap().average_fps = 99.0;
    assert!(build_report(&intent, &records, &evidence).is_err());
    let (mut records, evidence) = super::run(&schedule, |_| Some(60.0));
    records.swap(0, 1);
    assert!(build_report(&intent, &records, &evidence).is_err());
    let (records, mut evidence) = super::run(&schedule, |_| None);
    evidence.insert(
        0,
        AttemptEvidenceV1 {
            identity: None,
            thermal: None,
            long_session: None,
            schema_version: 1,
            slot_index: 0,
            average_fps: 60.0,
            native_completion: None,
        },
    );
    let report = build_report(&intent, &records, &evidence).unwrap();
    assert_eq!(report.attempts_completed, 0);
    assert_eq!(report.unqualified_evidence.len(), 1);
}
