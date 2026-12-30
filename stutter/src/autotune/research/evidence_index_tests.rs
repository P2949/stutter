use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::autotune::research::fault_matrix::{FaultCase, Mode, Outcome, read_latest};

fn private(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

fn put(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

fn intent() -> crate::autotune::research::ResearchIntentV1 {
    let mut intent = crate::autotune::research::tests::intent();
    intent.uid = crate::syscall::geteuid();
    intent
}

fn binding() -> fault_matrix::CampaignBinding {
    fault_matrix::CampaignBinding::of(&intent()).unwrap()
}

fn matrix(captured_unix: u64) -> (Vec<u8>, String) {
    let record = b"{\"raw\":true}".to_vec();
    let digest = stutter_core::hash::sha256_hex(&record);
    let receipt = FaultMatrixReceipt {
        schema: 2,
        binary_sha256: "a".repeat(64),
        campaign: Some(binding()),
        captured_unix,
        cases: vec![FaultCase {
            class: "wrong_target_refused".into(),
            mode: Mode::Physical,
            outcome: Outcome::Passed,
            evidence_sha256: digest.clone(),
            observed_unix: captured_unix,
            attempt: Some(fault_matrix::AttemptRef {
                funnel_study_sha256: "3".repeat(64),
                slot_index: Some(0),
                attempt: Some(0),
                launch_request_sha256: None,
            }),
        }],
    };
    (serde_json::to_vec(&receipt).unwrap(), digest)
}

#[test]
fn a_finalized_campaign_reads_the_receipts_it_was_judged_from_not_newer_ones() {
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let intent = intent().digest().unwrap();
    let uid = crate::syscall::geteuid();
    let campaign_path = root.path().join(&intent[..16]);
    private(&campaign_path);
    put(
        &campaign_path.join("intent.json"),
        &serde_json::to_vec(&self::intent()).unwrap(),
    );
    let campaign = File::open(&campaign_path).unwrap();
    let (first, digest) = matrix(100);
    put(
        &root
            .path()
            .join(format!("{}1.json", binding().file_prefix())),
        &first,
    );
    private(&root.path().join(fault_matrix::EVIDENCE_DIR));
    put(
        &root
            .path()
            .join(fault_matrix::EVIDENCE_DIR)
            .join(format!("{digest}.json")),
        b"{\"raw\":true}",
    );
    let at = |now| judged(root.path(), &intent, uid, now, Some("boot-now".into()));
    // Not finalized: the study root, as of now.
    assert_eq!(at(500).unwrap().root, root.path());
    assert_eq!(at(500).unwrap().now_unix, 500);

    record(root.path(), &campaign, uid, 600, Some("boot-then".into())).unwrap();
    let (newer, _) = matrix(900);
    put(
        &root
            .path()
            .join(format!("{}2.json", binding().file_prefix())),
        &newer,
    );
    // A second take changes nothing.
    record(root.path(), &campaign, uid, 950, None).unwrap();
    let view = at(99_999).unwrap();
    assert_eq!(
        (view.now_unix, view.boot_id.as_deref()),
        (600, Some("boot-then"))
    );
    let Newest::Found(read) = read_latest(&view.root, &binding()) else {
        panic!("the indexed receipt");
    };
    assert_eq!(read.captured_unix, 100);

    // An altered, added or removed copy leaves nothing to read.
    let copy = view
        .root
        .join(fault_matrix::EVIDENCE_DIR)
        .join(format!("{digest}.json"));
    put(&copy, b"{\"raw\":false}");
    assert_eq!(at(700), Err("EvidenceIndexMismatch"));
    put(&copy, b"{\"raw\":true}");
    assert!(at(700).is_ok());
    put(&view.root.join("fault-matrix-3.json"), &newer);
    assert_eq!(at(700), Err("EvidenceIndexMismatch"));
    std::fs::remove_file(view.root.join("fault-matrix-3.json")).unwrap();
    std::fs::remove_file(&copy).unwrap();
    assert_eq!(at(700), Err("EvidenceIndexMismatch"));
}

/// A raw record the receipt names but that cannot be read safely is a refusal to finalize; one that is simply not there is
/// the only absence (P-03).
#[test]
fn an_unreadable_raw_record_refuses_finalization_and_only_a_missing_one_is_absent() {
    let setup = |raw: Option<&dyn Fn(&Path)>| {
        let root = tempfile::tempdir().unwrap();
        private(root.path());
        let intent = intent().digest().unwrap();
        let campaign_path = root.path().join(&intent[..16]);
        private(&campaign_path);
        put(
            &campaign_path.join("intent.json"),
            &serde_json::to_vec(&self::intent()).unwrap(),
        );
        let (receipt, digest) = matrix(100);
        put(
            &root
                .path()
                .join(format!("{}1.json", binding().file_prefix())),
            &receipt,
        );
        private(&root.path().join(fault_matrix::EVIDENCE_DIR));
        if let Some(make) = raw {
            make(
                &root
                    .path()
                    .join(fault_matrix::EVIDENCE_DIR)
                    .join(format!("{digest}.json")),
            );
        }
        let campaign = File::open(&campaign_path).unwrap();
        let result = record(root.path(), &campaign, crate::syscall::geteuid(), 600, None);
        (root, result)
    };
    let (_keep, missing) = setup(None);
    assert!(missing.is_ok(), "{missing:?}");
    let (_keep, oversize) = setup(Some(&|path| {
        put(path, &vec![b'x'; (MAX_BYTES + 1) as usize]);
    }));
    assert!(oversize.is_err());
    let (_keep, not_a_file) = setup(Some(&|path| {
        std::fs::create_dir(path).unwrap();
    }));
    assert!(not_a_file.is_err());
}

/// The final gate is judged from the campaign's copies, so what G8 reads has to be among them.
#[test]
fn a_finalized_campaign_keeps_the_owners_review_and_the_validation_log_it_names() {
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let digest = intent().digest().unwrap();
    let uid = crate::syscall::geteuid();
    let campaign_path = root.path().join(&digest[..16]);
    private(&campaign_path);
    put(
        &campaign_path.join("intent.json"),
        &serde_json::to_vec(&intent()).unwrap(),
    );
    let log = vec![b'v'; 512 * 1024];
    let named = stutter_core::hash::sha256_hex(&log);
    let log_name = format!("nix-validation-{named}.log");
    put(&root.path().join(&log_name), &log);
    let review = serde_json::json!({
        "reviewed_unix": 5, "toplevel": "/nix/store/new", "nix_validation_receipt_sha256": named,
        "nix_validation_exit_status": 0, "activation_scope_accepted": true,
    });
    put(
        &root.path().join("deploy-review-5.json"),
        &serde_json::to_vec(&review).unwrap(),
    );
    let campaign = File::from(crate::syscall::open_dir_no_symlinks(&campaign_path).unwrap());
    record(root.path(), &campaign, uid, 10, None).unwrap();

    let judged = judged(root.path(), &digest, uid, 20, None).unwrap();
    assert_eq!(std::fs::read(judged.root.join(&log_name)).unwrap(), log);
    assert!(judged.root.join(REVIEW_NAME).is_file());
}
