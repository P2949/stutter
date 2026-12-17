//! The campaign's cumulative budgets across its child studies. Each child study runs under its own
//! journalled `Driver`, which starts counting active time and evidence bytes from zero; the budgets
//! the operator authorized (`max_active_seconds`, `max_evidence_bytes`) belong to the whole campaign.
//! When a child ends it records what it used beside its study, and the next child starts from the
//! total already spent, so a sequence of children cannot each respect a limit while together
//! exceeding it. A child directory with no record (a crash, or a study still running when the
//! controller stopped) has an unknown cost and is charged the whole active budget: nothing further
//! runs on an unknown spend.

use std::{fs::File, os::fd::AsFd};

use serde::{Deserialize, Serialize};

use super::report_store::{evidence_cost, read_evidence, read_private, write_new};

const FILE: &str = "budget.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    pub active_seconds: u64,
    pub evidence_bytes: u64,
}

fn scientific_limits(parent: &super::ResearchIntentV1) -> anyhow::Result<(u32, u32, u64)> {
    let plan = super::fault_matrix::ObligationPlanV1::for_intent(parent)?;
    Ok((
        plan.scientific_attempt_limit(parent),
        plan.scientific_active_seconds(parent),
        plan.scientific_evidence_bytes(parent),
    ))
}

impl Spent {
    pub fn plus(self, other: Self) -> Self {
        Self {
            active_seconds: self.active_seconds.saturating_add(other.active_seconds),
            evidence_bytes: self.evidence_bytes.saturating_add(other.evidence_bytes),
        }
    }
}

/// Record what one finished child used. An existing record must be identical.
pub fn record(study: &File, evidence: &File, uid: u32, active_seconds: u64) -> anyhow::Result<()> {
    let mut evidence_bytes = 0u64;
    for item in read_evidence(evidence, uid)?.values() {
        evidence_bytes = evidence_bytes.saturating_add(evidence_cost(item)?);
    }
    let spent = Spent {
        active_seconds,
        evidence_bytes,
    };
    let bytes = serde_json::to_vec(&spent)?;
    match write_new(study, FILE, &bytes) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            anyhow::ensure!(
                read_private(study, FILE, uid)? == bytes,
                "the recorded campaign budget differs"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// What the campaign's earlier children have spent: the sum of their records, with an unrecorded
/// child charged the whole `max_active_seconds`.
pub fn spent(studies: &File, uid: u32, max_active_seconds: u64) -> anyhow::Result<Spent> {
    let mut total = Spent::default();
    for entry in std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(studies)
    ))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)?);
        let one = match read_private(&dir, FILE, uid)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Spent>(&bytes).ok())
        {
            Some(spent) => spent,
            None => Spent {
                active_seconds: max_active_seconds,
                // A live or crashed child may have written evidence before its final budget record. Count those bytes
                // directly; an unreadable evidence tree is an unknown cost, never zero.
                evidence_bytes: evidence_bytes_on_disk(&dir).unwrap_or(u64::MAX),
            },
        };
        // The raw archive and receipts beside the records occupy the same cap; admission counts what is on disk now,
        // the same way the final replay does, so a child is never admitted into a cap the archive already used.
        let one = Spent {
            evidence_bytes: one.evidence_bytes.saturating_add(sidecar_bytes(&dir, 0)?),
            ..one
        };
        total = total.plus(one);
    }
    total.evidence_bytes = total
        .evidence_bytes
        .saturating_add(campaign_bytes(studies)?);
    Ok(total)
}

fn evidence_bytes_on_disk(study: &File) -> anyhow::Result<u64> {
    match crate::syscall::openat_dir_nofollow(study.as_fd(), "evidence") {
        Ok(evidence) => sidecar_bytes(&File::from(evidence), 0),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(error) => Err(error.into()),
    }
}

/// Reopen finished children before admitting the next one. The cheap byte accounting used
/// during streaming cannot reopen the running child's exclusively locked journal.
pub(super) fn spent_for_admission(
    studies: &File,
    parent: &super::ResearchIntentV1,
    next_attempts: u32,
) -> anyhow::Result<Spent> {
    let uid = parent.uid;
    let mut total = spent(studies, uid, u64::from(parent.max_active_seconds))?;
    let mut tries = u64::from(next_attempts);
    let mut interruptions = 0usize;
    let base = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(studies));
    for entry in std::fs::read_dir(base)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 child directory"))?;
        let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)?);
        let earlier: Spent = serde_json::from_slice(&read_private(&dir, FILE, uid)?)?;
        let charge = attempts_charge(&dir, uid, parent, &name)?;
        tries = tries.saturating_add(charge.tries as u64);
        interruptions = interruptions.saturating_add(charge.interruptions);
        total.active_seconds = total
            .active_seconds
            .saturating_add(charge.seconds.saturating_sub(earlier.active_seconds));
    }
    let (attempt_limit, active_limit, _) = scientific_limits(parent)?;
    anyhow::ensure!(
        tries <= u64::from(attempt_limit),
        "CampaignAttemptsExceeded"
    );
    anyhow::ensure!(
        interruptions <= super::driver_failure::MAX_INTERRUPTIONS,
        "CampaignInterruptionsExceeded"
    );
    anyhow::ensure!(
        total.active_seconds <= u64::from(active_limit),
        "CampaignActiveSecondsExceeded"
    );
    Ok(total)
}

/// What the campaign directory holds beside its studies (truth and seal files, finalization records, temporary files):
/// it is written to the same disk under the same cap.
fn campaign_bytes(studies: &File) -> anyhow::Result<u64> {
    let campaign = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), "..")?);
    let base = format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&campaign)
    );
    let mine = studies.metadata()?;
    let mut total = 0u64;
    for entry in std::fs::read_dir(&base)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        // The dedicated slots spend their own reservation, replayed against it (`dedicated_slots::replay`), never the
        // scientific cap: counting them here too would charge the same bytes twice.
        if name == super::fault_matrix::dedicated_slots::DIR {
            continue;
        }
        let meta = std::fs::symlink_metadata(format!("{base}/{name}"))?;
        if meta.is_file() {
            total = total.saturating_add(meta.len());
        } else if meta.is_dir()
            && std::os::unix::fs::MetadataExt::ino(&meta)
                != std::os::unix::fs::MetadataExt::ino(&mine)
        {
            let child = File::from(crate::syscall::openat_dir_nofollow(
                campaign.as_fd(),
                &name,
            )?);
            total = total.saturating_add(sidecar_bytes(&child, 1)?);
        }
    }
    Ok(total)
}

/// Independent replay of the campaign's cumulative budgets from what its children sealed: every child
/// has a spend record, its evidence bytes equal what its own sealed evidence costs, and the totals (and
/// the attempts the ledger counted) stay within what the operator authorized. `None` is a clean replay;
/// otherwise the first problem. The active seconds are the child's own record (they cannot be rebuilt
/// from sealed bytes) and are bounded, not recomputed.
pub fn replay(
    studies: &File,
    uid: u32,
    parent: &super::ResearchIntentV1,
    attempts: &std::collections::BTreeMap<String, u32>,
) -> Option<String> {
    let outcome = (|| -> anyhow::Result<Option<String>> {
        let mut total = Spent::default();
        let mut sidecars = 0u64;
        let mut actual_tries = 0usize;
        let mut interruptions = 0usize;
        for entry in std::fs::read_dir(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(studies)
        ))? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)?);
            let Ok(bytes) = read_private(&dir, FILE, uid) else {
                return Ok(Some(format!("BudgetRecordMissing:{name}")));
            };
            let recorded: Spent = serde_json::from_slice(&bytes)?;
            let evidence = File::from(crate::syscall::openat_dir_nofollow(
                dir.as_fd(),
                "evidence",
            )?);
            let mut actual = 0u64;
            for item in read_evidence(&evidence, uid)?.values() {
                actual = actual.saturating_add(evidence_cost(item)?);
            }
            if actual != recorded.evidence_bytes {
                return Ok(Some(format!("BudgetEvidenceBytesMismatch:{name}")));
            }
            // Active time cannot be rebuilt from sealed bytes, but each completed attempt witnessed its own start and
            // end (the native completion's clock or the long session's record): a record that claims less than
            // that was understated.
            let witnessed: u64 =
                super::child_verify_rules::processes_of(&read_evidence(&evidence, uid)?)
                    .iter()
                    .map(|p| p.completed_unix.saturating_sub(p.started_unix))
                    .fold(0u64, u64::saturating_add);
            if recorded.active_seconds < witnessed {
                return Ok(Some(format!("BudgetActiveSecondsUnderstated:{name}")));
            }
            // Every try the study ran, completed or not, interrupted or failed, wrote its own times when it was sealed. What the
            // record charged must cover them all, each as the driver charges it (the longer of the two clocks, and the
            // boundary second); a try whose directory holds no times (sealed by nothing, or lost) is charged the whole attempt
            // window, so a missing record is never a free one.
            let charge = attempts_charge(&dir, uid, parent, &name)?;
            actual_tries = actual_tries.saturating_add(charge.tries);
            interruptions = interruptions.saturating_add(charge.interruptions);
            if recorded.active_seconds < charge.seconds {
                return Ok(Some(format!("BudgetActiveSecondsUnderstated:{name}")));
            }
            // What is on disk beside the sealed records (the raw archive, receipts) counts toward the
            // same cap, measured now rather than read from a record.
            sidecars = sidecars.saturating_add(sidecar_bytes(&dir, 0)?);
            total = total.plus(recorded);
        }
        let (attempt_limit, active_limit, evidence_limit) = scientific_limits(parent)?;
        if total.active_seconds > u64::from(active_limit) {
            return Ok(Some("CampaignActiveSecondsExceeded".into()));
        }
        let outside = campaign_bytes(studies)?;
        if total
            .evidence_bytes
            .saturating_add(sidecars)
            .saturating_add(outside)
            > evidence_limit
        {
            return Ok(Some("CampaignEvidenceBytesExceeded".into()));
        }
        let reserved_attempts = u64::from(parent.max_attempts.saturating_sub(attempt_limit));
        if (actual_tries as u64).saturating_add(reserved_attempts) > u64::from(parent.max_attempts)
            || attempts
                .values()
                .map(|n| u64::from(*n))
                .sum::<u64>()
                .saturating_add(reserved_attempts)
                > u64::from(parent.max_attempts)
        {
            return Ok(Some("CampaignAttemptsExceeded".into()));
        }
        if interruptions > super::driver_failure::MAX_INTERRUPTIONS {
            return Ok(Some("CampaignInterruptionsExceeded".into()));
        }
        Ok(None)
    })();
    outcome.unwrap_or_else(|error| Some(format!("BudgetReplayFailed:{error:#}")))
}

#[derive(Default)]
struct AttemptCharge {
    seconds: u64,
    tries: usize,
    interruptions: usize,
}

/// The active seconds the tries of a study ran for, as its journal and dispatch timing records show them, charged as the driver charges
/// each: the longer of the wall-clock and the monotonic elapsed time, and one second for the partial boundary one.
fn attempts_charge(
    study: &File,
    uid: u32,
    parent: &super::ResearchIntentV1,
    study_dir_name: &str,
) -> anyhow::Result<AttemptCharge> {
    let child: super::ResearchIntentV1 =
        serde_json::from_slice(&read_private(study, "intent.json", uid)?)?;
    let child_study = child
        .child_study_sha256
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("budget child has no frozen study identity"))?;
    anyhow::ensure!(
        child_study.len() == 64
            && child_study
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && study_dir_name.len() == 16
            && child_study.starts_with(study_dir_name),
        "budget child directory does not match its frozen study identity"
    );
    charge_of(study, uid, parent, &child)
}

/// The seconds and tries a dedicated slot's own launch tree (its intent, journal and dispatch: a study's layout) shows, charged
/// exactly as a study's tries are: measured timing where the try recorded it, the whole window where it did not.
pub(crate) fn launch_charge(
    launch: &File,
    uid: u32,
    parent: &super::ResearchIntentV1,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<(u64, usize)> {
    let charge = charge_of(launch, uid, parent, intent)?;
    Ok((charge.seconds, charge.tries))
}

/// Every regular file under `dir`, its `evidence` included, without following links (a dedicated slot's launch tree).
pub(crate) fn tree_bytes(dir: &File) -> anyhow::Result<u64> {
    sidecar_bytes(dir, 1)
}

fn charge_of(
    study: &File,
    uid: u32,
    parent: &super::ResearchIntentV1,
    child: &super::ResearchIntentV1,
) -> anyhow::Result<AttemptCharge> {
    let maximum =
        u64::from(parent.max_attempt_seconds.max(child.max_attempt_seconds)).saturating_add(1);
    let journal = super::journal::ResearchJournal::open(
        crate::syscall::openat_dir_nofollow(study.as_fd(), "journal")?,
        uid,
        super::driver::build_schedule(child)?,
    )?;
    let mut expected: std::collections::BTreeMap<_, _> = journal
        .sealed_tries()?
        .into_iter()
        .map(|slot| (slot.dir_name(), slot))
        .collect();
    let dispatch = match crate::syscall::openat_dir_nofollow(study.as_fd(), "dispatch") {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && expected.is_empty() => {
            return Ok(AttemptCharge::default());
        }
        Err(error) => return Err(error.into()),
    };
    let mut charge = AttemptCharge {
        tries: expected.len(),
        interruptions: journal.interruptions()?,
        ..Default::default()
    };
    for entry in std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&dispatch)
    ))? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 dispatch entry"))?;
        let slot = expected
            .remove(&name)
            .ok_or_else(|| anyhow::anyhow!("dispatch entry has no sealed try: {name}"))?;
        let attempt = File::from(crate::syscall::openat_dir_nofollow(
            dispatch.as_fd(),
            &name,
        )?);
        let timing = read_private(&attempt, super::driver::attempt_times::FILE, uid);
        let times: Option<super::driver::attempt_times::AttemptTiming> = timing
            .as_ref()
            .ok()
            .and_then(|bytes| serde_json::from_slice(bytes).ok());
        let seconds = match times.as_ref() {
            // Valid exact-try timing: the measured span from the start of its preparation to its seal, which contains the cleanup.
            Some(times) => times.charge(&slot).ok_or_else(|| {
                anyhow::anyhow!("AttemptTimingContradictsItsTry: {name} has a timing that is not its own or runs backwards")
            })?,
            // No readable timing, whether or not a launch can be shown: an all-absent launch record does not prove nothing was
            // prepared or cleaned up, so the whole conservative window is charged and the try still counts as a try.
            None => maximum,
        };
        charge.seconds = charge.seconds.saturating_add(seconds);
    }
    let missing = expected.len() as u64;
    charge.seconds = charge
        .seconds
        .saturating_add(missing.saturating_mul(maximum));
    Ok(charge)
}

/// The bytes every regular file under a study directory occupies besides its sealed evidence records
/// (which the budget already counts): the journal, raw archive and every sidecar receipt. Entries
/// are opened through directory descriptors without following links; a link, a special file or a tree
/// that is too deep is an error rather than a smaller number.
fn sidecar_bytes(dir: &File, depth: u32) -> anyhow::Result<u64> {
    anyhow::ensure!(depth <= 8, "study tree too deep");
    let base = format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(dir));
    let mut total = 0u64;
    for entry in std::fs::read_dir(&base)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if depth == 0 && name == "evidence" {
            continue;
        }
        let kind = std::fs::symlink_metadata(format!("{base}/{name}"))?.file_type();
        if kind.is_file() {
            let file = crate::syscall::openat_nofollow(dir.as_fd(), &name)?;
            total = total.saturating_add(file.metadata()?.len());
        } else if kind.is_dir() {
            let child = File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), &name)?);
            total = total.saturating_add(sidecar_bytes(&child, depth + 1)?);
        } else {
            anyhow::bail!("unexpected file type: {name}");
        }
    }
    Ok(total)
}

#[cfg(test)]
#[path = "campaign_budget_tests.rs"]
mod tests;

/// What the campaign has spent in evidence bytes and the most it may.
pub(super) fn evidence_room(
    studies: &File,
    parent: &super::ResearchIntentV1,
) -> anyhow::Result<(u64, u64)> {
    let (_, _, limit) = scientific_limits(parent)?;
    let used = spent(studies, parent.uid, u64::from(parent.max_active_seconds))?;
    Ok((used.evidence_bytes, limit))
}

/// Refuse `extra` more bytes in the campaign directory `campaign` when what is already spent plus `extra` would exceed
/// the evidence bytes the operator authorized. A flat campaign has no studies to spend and no such cap.
pub fn ensure_extra(
    campaign: &File,
    parent: &super::ResearchIntentV1,
    extra: u64,
) -> anyhow::Result<()> {
    let Ok(studies) =
        crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies").map(File::from)
    else {
        return Ok(());
    };
    let (_, _, evidence_limit) = scientific_limits(parent)?;
    let used = spent(&studies, parent.uid, u64::from(parent.max_active_seconds))?;
    let total = used.evidence_bytes.saturating_add(extra);
    if total > evidence_limit {
        return Err(super::report_store::EvidenceBudgetExceeded {
            total,
            limit: evidence_limit,
        }
        .into());
    }
    Ok(())
}

/// Refuse to write `files` into `study` when what the campaign already spent plus the files not yet there would exceed
/// the evidence bytes the operator authorized. A retry of a partly written archive is not charged twice.
pub fn ensure_room(
    studies: &File,
    study: &File,
    parent: &super::ResearchIntentV1,
    files: &[(String, Vec<u8>)],
) -> anyhow::Result<()> {
    let fresh: u64 = files
        .iter()
        .filter(|(name, _)| crate::syscall::openat_nofollow(study.as_fd(), name).is_err())
        .map(|(_, bytes)| bytes.len() as u64)
        .sum();
    let (_, _, evidence_limit) = scientific_limits(parent)?;
    let used = spent(studies, parent.uid, u64::from(parent.max_active_seconds))?;
    let total = used.evidence_bytes.saturating_add(fresh);
    if total > evidence_limit {
        return Err(super::report_store::EvidenceBudgetExceeded {
            total,
            limit: evidence_limit,
        }
        .into());
    }
    Ok(())
}
