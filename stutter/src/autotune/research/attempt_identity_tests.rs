use super::*;
use crate::autotune::research::{AttemptOutcome, AttemptRecord, ProtonSource, report_store};

fn slot(index: u32) -> AttemptSlot {
    AttemptSlot {
        study_sha256: "a".repeat(64),
        context_sha256: "b".repeat(64),
        index,
        arm: ProtonSource::ValveExperimental,
        attempt: 0,
    }
}

fn item(index: u32) -> AttemptEvidenceV1 {
    AttemptEvidenceV1 {
        schema_version: 1,
        slot_index: index,
        average_fps: 100.0,
        native_completion: None,
        long_session: None,
        thermal: None,
        identity: None,
    }
}

#[test]
fn stored_evidence_is_joined_to_its_slot_by_what_it_carries() {
    use std::os::unix::fs::PermissionsExt as _;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = std::fs::File::open(root.path()).unwrap();
    let uid = std::os::unix::fs::MetadataExt::uid(&dir.metadata().unwrap());
    let mut written = item(3);
    written.identity = Some(Box::new(AttemptIdentity::of(
        &slot(3),
        2,
        &written,
        &Recorded::now(),
    )));
    let digest = report_store::write_evidence(&dir, &slot(3), &written).unwrap();
    let stored = report_store::read_evidence(&dir, uid)
        .unwrap()
        .remove(&3)
        .unwrap();
    assert_eq!(stored.digest().unwrap(), digest);
    let identity = stored.identity.clone().unwrap();
    assert!(identity.attempt_id.ends_with(":0003:0"));
    assert!(identity.block_id.ends_with(":b0001"));
    assert_eq!(identity.study_digest, "a".repeat(64));
    identity.check(&slot(3), 2, &stored).unwrap();
    // Evidence moved to another position or another try does not join.
    assert!(identity.check(&slot(4), 2, &stored).is_err());
    let retried = AttemptSlot {
        attempt: 1,
        ..slot(3)
    };
    assert!(identity.check(&retried, 2, &stored).is_err());

    let records = [AttemptRecord {
        slot: retried,
        outcome: AttemptOutcome::Completed {
            evidence_sha256: digest,
        },
    }];
    let mut report = crate::autotune::research::raw_verify::RawVerification {
        completed: 1,
        verified: 1,
        failed_attempts: 0,
        problems: Vec::new(),
    };
    require(&mut report, &dir, uid, &records, 2).unwrap();
    assert!(!report.passed());
}
