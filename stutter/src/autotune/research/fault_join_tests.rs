//! The final verifier repeats the original campaign/attempt/journal join from the evidence it reads back (Audit 29 section 4).
use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::PermissionsExt},
};

use serde_json::json;

use super::*;
use crate::autotune::research::{
    AttemptOutcome, AttemptRecord, ProtonSource, ResearchIntentV1, ResearchJournal, ResearchTool,
};

fn private(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

struct Campaign {
    root: tempfile::TempDir,
    parent: ResearchIntentV1,
    receipt: FaultMatrixReceipt,
    detail: serde_json::Value,
    child: std::path::PathBuf,
}

/// A real campaign: a frozen parent intent, a child study it planned with its private intent, journal and launch request, and a
/// receipt whose one launch-bound physical case names exactly that cancelled attempt.
fn campaign() -> Campaign {
    let root = tempfile::tempdir().unwrap();
    private(root.path());
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = crate::syscall::geteuid();
    parent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    parent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "9".repeat(64),
    });
    let planned = crate::autotune::research::child_study::plan(&parent).unwrap();
    let mut child_intent = parent.clone();
    child_intent.child_study_sha256 = Some(planned[0].study_sha256.clone());
    let studies = root
        .path()
        .join(&parent.digest().unwrap()[..16])
        .join("studies");
    std::fs::create_dir_all(&studies).unwrap();
    private(&studies);
    let child = studies.join(&planned[0].study_sha256[..16]);
    std::fs::create_dir(&child).unwrap();
    private(&child);
    for name in ["journal", "dispatch"] {
        std::fs::create_dir(child.join(name)).unwrap();
        private(&child.join(name));
    }
    let intent_bytes = serde_json::to_vec(&child_intent).unwrap();
    let write = |path: &Path, bytes: &[u8]| {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    write(&child.join("intent.json"), &intent_bytes);
    let schedule = crate::autotune::research::driver::build_schedule(&child_intent).unwrap();
    let journal_dir = crate::syscall::open_dir_no_symlinks(&child.join("journal")).unwrap();
    let mut journal = ResearchJournal::open(journal_dir, parent.uid, schedule).unwrap();
    let slot = journal.start().unwrap();
    let dispatch =
        File::from(crate::syscall::open_dir_no_symlinks(&child.join("dispatch")).unwrap());
    crate::syscall::mkdir_private_at(dispatch.as_fd(), &slot.dir_name()).unwrap();
    let attempt = File::from(
        crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &slot.dir_name()).unwrap(),
    );
    crate::autotune::research::dispatch_context::mark_launch_requested(&attempt).unwrap();
    let marker = crate::autotune::research::report_store::read_private(
        &attempt,
        "launch-requested",
        parent.uid,
    )
    .unwrap();
    journal
        .seal(AttemptRecord {
            slot: slot.clone(),
            outcome: AttemptOutcome::Failed {
                code: "Cancelled".into(),
            },
        })
        .unwrap();
    drop(journal);
    let tool = child_intent
        .tools
        .iter()
        .find(|tool| tool.source == slot.arm)
        .unwrap();
    let detail = json!({
        "planned": {
            "case_id": "launch_cancellation_bounded",
            "study_sha256": child_intent.digest().unwrap(),
            "funnel_study_sha256": child_intent.child_study_sha256,
            "context_sha256": slot.context_sha256,
            "slot_index": slot.index,
            "try": slot.attempt,
            "arm": slot.arm,
            "build_id": child_intent.build_id,
            "tool_identity_sha256": tool.identity_sha256,
            "intent_sha256": stutter_core::hash::sha256_hex(&intent_bytes),
            "boot_id": child_intent.boot_id,
            "source_sha256": child_intent.source_sha256,
            "policy_sha256": child_intent.policy_sha256,
        },
        "launch_request_sha256": stutter_core::hash::sha256_hex(&marker),
    });
    let mut campaign = Campaign {
        root,
        parent,
        receipt: FaultMatrixReceipt {
            schema: 2,
            binary_sha256: "ab".repeat(32),
            campaign: None,
            captured_unix: 1,
            cases: Vec::new(),
        },
        detail,
        child,
    };
    campaign.seal(|_| {});
    campaign
}

impl Campaign {
    /// (Re)write the one raw record, with `edit` applied to its detail, and point the receipt's case at it by its real digest.
    fn seal(&mut self, edit: impl FnOnce(&mut serde_json::Value)) {
        let mut detail = self.detail.clone();
        edit(&mut detail);
        let record = json!({
            "class": "launch_cancellation_bounded", "mode": "physical", "outcome": "passed",
            "binary_sha256": self.receipt.binary_sha256, "detail": detail,
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        let sha = stutter_core::hash::sha256_hex(&bytes);
        let dir = self.root.path().join(EVIDENCE_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{sha}.json")), bytes).unwrap();
        let attempt = assembly::attempt_ref(&self.child.join("probe"), &detail, &self.parent);
        self.receipt.cases = vec![FaultCase {
            class: "launch_cancellation_bounded".into(),
            mode: Mode::Physical,
            outcome: Outcome::Passed,
            evidence_sha256: sha,
            observed_unix: 1,
            attempt,
        }];
    }

    fn join(&self) -> Result<(), &'static str> {
        campaign_join_verified(
            &self.receipt,
            Roots {
                receipt: self.root.path(),
                original: self.root.path(),
            },
            &self.parent,
        )
    }
}

#[test]
fn a_genuine_cancelled_attempt_joins_and_every_rehashed_forgery_does_not() {
    let mut real = campaign();
    assert_eq!(real.join(), Ok(()));

    // The right bytes for the wrong attempt: a rehashed record naming another slot, outcome or launch request.
    let slot_index = real.detail["planned"]["slot_index"].as_u64().unwrap();
    for edit in [
        (|d: &mut serde_json::Value, i: u64| d["planned"]["slot_index"] = json!(i + 1))
            as fn(&mut serde_json::Value, u64),
        |d, _| d["planned"]["try"] = json!(7),
        |d, _| d["launch_request_sha256"] = json!("0".repeat(64)),
        |d, _| d["planned"]["tool_identity_sha256"] = json!("0".repeat(64)),
    ] {
        let mut forged = campaign();
        forged.seal(|detail| edit(detail, slot_index));
        assert_eq!(
            forged.join(),
            Err("FaultEvidenceNotFromTheCampaign"),
            "{}",
            forged.detail
        );
    }

    // A case that claims an attempt other than the one its record proves.
    let mut other = campaign();
    other.receipt.cases[0].attempt.as_mut().unwrap().slot_index = Some(slot_index + 1);
    assert_eq!(other.join(), Err("FaultEvidenceNotFromTheCampaign"));
    other.receipt.cases[0].attempt = None;
    assert_eq!(other.join(), Err("FaultEvidenceNotFromTheCampaign"));

    // The same record presented as a fault the journal did not seal for that try.
    real.receipt.cases[0].class = "focus_interruption_cancels_and_restores".into();
    assert_eq!(real.join(), Err("FaultEvidenceNotFromTheCampaign"));
}

#[test]
fn a_prior_campaigns_or_incomplete_study_never_joins_this_campaign() {
    // Another campaign's frozen intent (a different boot) plans different studies: the same on-disk study is not its own.
    let real = campaign();
    let mut prior = real.parent.clone();
    prior.boot_id = "00000000-0000-0000-0000-0000000000ff".into();
    assert_eq!(
        campaign_join_verified(
            &real.receipt,
            Roots {
                receipt: real.root.path(),
                original: real.root.path(),
            },
            &prior,
        ),
        Err("FaultEvidenceNotFromTheCampaign")
    );
    // A missing source: the child study's launch request, or the whole child study, is gone.
    let attempt = real.child.join("dispatch");
    for victim in [attempt, real.child.clone()] {
        let again = campaign();
        let target = if victim.ends_with("dispatch") {
            again.child.join("dispatch")
        } else {
            again.child.clone()
        };
        std::fs::remove_dir_all(target).unwrap();
        assert_eq!(again.join(), Err("FaultEvidenceNotFromTheCampaign"));
    }
    // Cases that are not physical launch-bound passes have nothing to join.
    let mut none = campaign();
    none.receipt.cases[0].mode = Mode::Fixture;
    assert_eq!(none.join(), Ok(()));
}

#[test]
fn a_restarted_assembly_must_agree_exactly_with_the_first_settled_obligation_outcomes() {
    let real = campaign();
    let dir = tempfile::tempdir().unwrap();
    private(dir.path());
    let campaign_dir = File::from(crate::syscall::open_dir_no_symlinks(dir.path()).unwrap());
    let binding = CampaignBinding::of(&real.parent).unwrap();
    let binary = "ab".repeat(32);
    let settle = |binary: &str, cases: &[FaultCase]| {
        assembly::record_obligation_outcomes(&campaign_dir, &real.parent, &binding, binary, cases)
    };
    settle(&binary, &[]).unwrap();
    // The identical restart is idempotent.
    settle(&binary, &[]).unwrap();
    let before = std::fs::read(dir.path().join(assembly::OUTCOMES_FILE)).unwrap();
    // A conflicting restart (another binary, or a case the first settlement did not have) is refused and rewrites nothing.
    for (other_binary, cases) in [
        ("cd".repeat(32), Vec::new()),
        (binary.clone(), real.receipt.cases.clone()),
    ] {
        let error = settle(&other_binary, &cases).unwrap_err().to_string();
        assert!(error.contains("ObligationOutcomesConflict"), "{error}");
    }
    assert_eq!(
        std::fs::read(dir.path().join(assembly::OUTCOMES_FILE)).unwrap(),
        before
    );
}

#[test]
fn the_receipt_root_and_the_original_campaign_root_are_distinct_and_neither_stands_in_for_the_other()
 {
    let real = campaign();
    // The indexed copy: the evidence folder lives under another root, the planned child studies stay where the campaign made them.
    let indexed = tempfile::tempdir().unwrap();
    std::fs::set_permissions(
        indexed.path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )
    .unwrap();
    let from = real.root.path().join(EVIDENCE_DIR);
    let to = indexed.path().join(EVIDENCE_DIR);
    std::fs::create_dir(&to).unwrap();
    for entry in std::fs::read_dir(&from).unwrap() {
        let entry = entry.unwrap();
        std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
    }
    let join = |receipt: &std::path::Path, original: &std::path::Path| {
        campaign_join_verified(&real.receipt, Roots { receipt, original }, &real.parent)
    };
    assert_eq!(join(indexed.path(), real.root.path()), Ok(()));
    // The indexed root holds no child studies, so using it as the original root cannot join.
    assert_eq!(
        join(indexed.path(), indexed.path()),
        Err("FaultEvidenceNotFromTheCampaign")
    );
    // And a root that holds the studies but not the evidence is no receipt root.
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        join(empty.path(), real.root.path()),
        Err("FaultEvidenceUnusable")
    );
}

/// The production path from the receipt to the join, live and then indexed: the receipt and its raw evidence are copied by
/// `evidence_index::record`, read back through `judged`, and joined again to the child study that stayed at the original root.
#[test]
fn the_join_holds_live_and_through_the_evidence_index_and_the_indexed_root_is_not_the_original() {
    use super::super::newest_record::Newest;
    let mut real = campaign();
    let binding = CampaignBinding::of(&real.parent).unwrap();
    real.receipt.campaign = Some(binding.clone());
    let uid = crate::syscall::geteuid();
    let digest = real.parent.digest().unwrap();
    let campaign_path = real.root.path().join(&digest[..16]);
    let write = |path: &Path, bytes: &[u8]| {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    write(
        &campaign_path.join("intent.json"),
        &serde_json::to_vec(&real.parent).unwrap(),
    );
    write(
        &real
            .root
            .path()
            .join(format!("{}1.json", binding.file_prefix())),
        &serde_json::to_vec(&real.receipt).unwrap(),
    );
    let read = |root: &Path| match read_latest(root, &binding) {
        Newest::Found(receipt) => receipt,
        _ => panic!("no receipt at {root:?}"),
    };
    let join = |receipt: &FaultMatrixReceipt, at: &Path| {
        campaign_join_verified(
            receipt,
            Roots {
                receipt: at,
                original: real.root.path(),
            },
            &real.parent,
        )
    };
    // Live: the receipt and the planned child studies are under the same root.
    let live = evidence_index::judged(real.root.path(), &digest, uid, 10, None).unwrap();
    assert_eq!(live.root, real.root.path());
    assert_eq!(join(&read(&live.root), &live.root), Ok(()));
    // Indexed: the copies live under the campaign; the child studies stay where the campaign made them.
    let campaign = File::open(&campaign_path).unwrap();
    evidence_index::record(real.root.path(), &campaign, uid, 20, None).unwrap();
    let indexed = evidence_index::judged(real.root.path(), &digest, uid, 99, None).unwrap();
    assert_ne!(indexed.root, real.root.path());
    assert_eq!(join(&read(&indexed.root), &indexed.root), Ok(()));
    // The indexed root alone, standing in for the original, joins nothing.
    assert_eq!(
        campaign_join_verified(
            &read(&indexed.root),
            Roots {
                receipt: &indexed.root,
                original: &indexed.root
            },
            &real.parent
        ),
        Err("FaultEvidenceNotFromTheCampaign")
    );
}
