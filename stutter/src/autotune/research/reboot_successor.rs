//! The one way a campaign continues another across a recorded reboot (PLAN P-05). The successor is a freshly
//! issued intent that names its predecessor's verified record. It may only narrow: the configuration is the same,
//! and each budget fits what the predecessor's sealed journals left.

use std::{fs::File, os::fd::AsFd};

use serde::{Deserialize, Serialize};

use super::{MAX_RECORD_BYTES, RECORD_DIR, arrival, chain, inventory, names, path_of, unchanged};
use crate::autotune::research::{ResearchIntentV1, report_store::read_private_bounded};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PredecessorV1 {
    pub intent_sha256: String,
    /// Digest of the predecessor's latest reboot record, as written.
    pub record_sha256: String,
}

impl PredecessorV1 {
    pub(crate) fn well_formed(&self) -> bool {
        [&self.intent_sha256, &self.record_sha256]
            .iter()
            .all(|digest| digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
    }
}

fn study(studies: &File, name: &str) -> anyhow::Result<File> {
    Ok(File::from(crate::syscall::openat_dir_nofollow(
        studies.as_fd(),
        name,
    )?))
}

fn intent_in(dir: &File, uid: u32) -> anyhow::Result<(ResearchIntentV1, String)> {
    let bytes = read_private_bounded(dir, "intent.json", uid, MAX_RECORD_BYTES)?;
    let digest = stutter_core::hash::sha256_hex(&bytes);
    Ok((serde_json::from_slice(&bytes)?, digest))
}

/// Refuses a predecessor that is missing, changed, not the latest record, not verified in the boot this intent was
/// issued in, already continued, or whose remaining limits the intent exceeds.
pub(super) fn check(
    studies: &File,
    uid: u32,
    intent: &ResearchIntentV1,
    digest: &str,
    named: &PredecessorV1,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        named.well_formed(),
        "the predecessor reference is malformed"
    );
    let name = &named.intent_sha256[..16];
    let dir = study(studies, name)?;
    let (before, before_digest) = intent_in(&dir, uid)?;
    anyhow::ensure!(
        before_digest == named.intent_sha256,
        "the predecessor study holds another campaign"
    );
    let records = File::from(crate::syscall::openat_dir_nofollow(
        dir.as_fd(),
        RECORD_DIR,
    )?);
    let chain = chain(&records, uid)?;
    let (record, record_sha256) = chain
        .last()
        .ok_or_else(|| anyhow::anyhow!("the predecessor has no reboot record"))?;
    anyhow::ensure!(
        *record_sha256 == named.record_sha256 && record.intent_sha256 == named.intent_sha256,
        "that is not the predecessor's latest reboot record"
    );
    let arrived = arrival(&records, uid, record.sequence)?
        .ok_or_else(|| anyhow::anyhow!("the predecessor's reboot was never verified"))?;
    anyhow::ensure!(
        arrived.checkpoint_sha256 == *record_sha256 && arrived.changed.is_empty(),
        "the build or system changed across the reboot, so the cohort is closed"
    );
    anyhow::ensure!(
        arrived.boot_id == intent.boot_id && intent.issued_unix_seconds >= record.written_unix,
        "a continuation is authorized afresh in the boot that followed the record"
    );

    // Everything but the fresh authorization and the budgets is the predecessor's.
    let mut same = intent.clone();
    same.predecessor = before.predecessor.clone();
    same.boot_id.clone_from(&before.boot_id);
    same.session_id.clone_from(&before.session_id);
    same.issued_unix_seconds = before.issued_unix_seconds;
    same.deadline_unix_seconds = before.deadline_unix_seconds;
    same.max_active_seconds = before.max_active_seconds;
    same.max_attempts = before.max_attempts;
    same.max_evidence_bytes = before.max_evidence_bytes;
    anyhow::ensure!(
        same == before,
        "a continuation cannot change what the predecessor authorized"
    );

    // What was spent. Active time is not journalled, so every try is charged the longest one it could have run.
    let tries = record
        .consumed
        .attempts_completed
        .saturating_add(record.consumed.attempts_failed)
        .saturating_add(record.consumed.tries_interrupted);
    let longest = before
        .max_attempt_seconds
        .max(before.long_attempt_seconds.unwrap_or(0));
    let mut files = std::collections::BTreeMap::new();
    inventory(&dir, "", 0, &mut files)?;
    unchanged(record, &files)?;
    let mut bytes = 0_u64;
    for path in record.files.keys() {
        bytes = bytes.saturating_add(std::fs::symlink_metadata(path_of(&dir).join(path))?.len());
    }
    let fits = |asked: u64, spent: u64, limit: u64| asked.saturating_add(spent) <= limit;
    anyhow::ensure!(
        intent.deadline_unix_seconds <= before.deadline_unix_seconds
            && fits(
                intent.max_attempts.into(),
                tries.into(),
                before.max_attempts.into()
            )
            && fits(
                intent.max_active_seconds.into(),
                u64::from(tries) * u64::from(longest),
                before.max_active_seconds.into()
            )
            && fits(intent.max_evidence_bytes, bytes, before.max_evidence_bytes),
        "the continuation asks for more than the predecessor has left"
    );

    // One successor: a second would spend the same remainder again. Studies that name nothing do not matter.
    for other in names(studies)? {
        if other == name
            || Some(other.as_str()) == digest.get(..16)
            || !std::fs::symlink_metadata(path_of(studies).join(&other))?.is_dir()
        {
            continue;
        }
        let dir = study(studies, &other)?;
        if !names(&dir)?.iter().any(|entry| entry == "intent.json") {
            continue;
        }
        let claimed = intent_in(&dir, uid)?.0.predecessor;
        anyhow::ensure!(
            claimed.is_none_or(|claimed| claimed.record_sha256 != named.record_sha256),
            "another campaign already continues that record"
        );
    }
    Ok(())
}
