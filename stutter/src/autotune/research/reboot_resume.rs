//! The handoff around a necessary human reboot (PLAN §8.3, P-05). Nothing here reboots, launches or signals
//! anything. A campaign is bound to the boot that authorized it, so it never continues afterwards: the record
//! pins what was settled and sealed before the reboot, and the check after it proves that the boot changed, the
//! build and system did not, and every sealed record is still the same. Whatever comes next needs its own
//! authorization and must not run a sealed attempt again.
//!
//! The campaign lease and the study are separate directories. The record is written into the study, and only once
//! the lease the controller locks is closed; nothing is ever written into the lease. The resident reads the records
//! at admission ([`admission`]).

use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::PathBuf,
};

use serde::{Deserialize, Serialize};

use super::{
    AttemptOutcome, ResearchIntentV1, ResearchJournal,
    driver::build_schedule,
    report_store::{load_and_verify, read_private_bounded, write_new_bounded},
};

#[path = "reboot_successor.rs"]
mod successor;
pub use successor::PredecessorV1;

pub const RECORD_DIR: &str = "reboot";
const SCHEMA: u32 = 2;
const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 8;
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_RECORD_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RECORDS: u32 = 64;
const MAX_CONTINUATION: usize = 512;

/// What the host shows now. Every field is read by the caller; an unreadable one is an error there.
#[derive(Clone, Debug)]
pub struct Observed {
    pub boot_id: String,
    pub binary_sha256: String,
    pub system_generation: String,
    pub game_running: bool,
    /// Privileged worker transactions not yet restored.
    pub worker_tokens: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub schema: u32,
    pub sequence: u32,
    /// Digest of the previous checkpoint's bytes (all zeros for the first).
    pub previous_sha256: String,
    pub written_unix: u64,
    pub boot_id: String,
    pub intent_sha256: String,
    pub binary_sha256: String,
    pub system_generation: String,
    /// What the owner intends to do afterwards. A note: it authorizes nothing.
    pub continuation: String,
    /// Every file of the campaign, by path, with its digest.
    pub files: BTreeMap<String, String>,
    pub consumed: Consumed,
}

/// What the sealed journals show was spent of the old authorization. None of it carries over to a later one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Consumed {
    pub studies: u32,
    pub attempts_completed: u32,
    pub attempts_failed: u32,
    /// Interrupted tries, kept beside their slots.
    pub tries_interrupted: u32,
}

/// The boot a checkpoint was first verified in. A later boot than that is a transition nobody recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Arrival {
    pub schema: u32,
    pub checkpoint_sha256: String,
    pub boot_id: String,
    /// What differs from the record, when the owner closed the cohort on it. Nothing sealed under it continues.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Verified {
    pub sequence: u32,
    pub intent_sha256: String,
    pub sealed_files: usize,
    pub consumed: Consumed,
    /// The build or system generation that changed, ending the cohort.
    pub changed: Vec<String>,
    /// Files that appeared since the checkpoint. They are reported, not trusted.
    pub added: Vec<String>,
}

fn record_name(sequence: u32) -> String {
    format!("resume-{sequence:04}.json")
}

fn arrival_name(sequence: u32) -> String {
    format!("resume-{sequence:04}.arrived.json")
}

/// The campaign directory, held under the lock a running controller holds.
fn lock(campaign: &File, uid: u32) -> anyhow::Result<File> {
    let meta = campaign.metadata()?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "the campaign directory must be a private directory owned by this user"
    );
    let held = File::open(format!("/proc/self/fd/{}", campaign.as_raw_fd()))?;
    anyhow::ensure!(
        crate::syscall::flock_exclusive_nonblocking(held.as_fd()),
        "the campaign is in use; settle and stop it first"
    );
    Ok(held)
}

fn path_of(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn names(dir: &File) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(path_of(dir))? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("a campaign entry has no readable name"))?;
        anyhow::ensure!(names.len() < MAX_FILES, "too many campaign entries");
        names.push(name);
    }
    names.sort();
    Ok(names)
}

/// Digest every file below the campaign, except the records of this module. Anything that is neither an
/// ordinary file nor a directory, or cannot be read whole, refuses the whole set.
fn inventory(
    dir: &File,
    prefix: &str,
    depth: usize,
    files: &mut BTreeMap<String, String>,
) -> anyhow::Result<()> {
    anyhow::ensure!(depth <= MAX_DEPTH, "the campaign tree is too deep");
    for name in names(dir)? {
        if depth == 0 && name == RECORD_DIR {
            continue;
        }
        let path = format!("{prefix}{name}");
        let meta = std::fs::symlink_metadata(path_of(dir).join(&name))?;
        if meta.is_dir() {
            let child = File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), &name)?);
            inventory(&child, &format!("{path}/"), depth + 1, files)?;
            continue;
        }
        anyhow::ensure!(meta.is_file(), "{path} is not an ordinary file");
        let mut bytes = Vec::new();
        crate::syscall::openat_nofollow(dir.as_fd(), &name)?
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() as u64 <= MAX_FILE_BYTES, "{path} is too large");
        anyhow::ensure!(files.len() < MAX_FILES, "too many campaign files");
        files.insert(path, stutter_core::hash::sha256_hex(&bytes));
    }
    Ok(())
}

/// Adds what one study's journal holds, which its report has just been checked against.
fn tally(study: &File, uid: u32, consumed: &mut Consumed) -> anyhow::Result<()> {
    let intent: ResearchIntentV1 = serde_json::from_slice(&read_private_bounded(
        study,
        "intent.json",
        uid,
        MAX_RECORD_BYTES,
    )?)?;
    let journal = ResearchJournal::open(
        crate::syscall::openat_dir_nofollow(study.as_fd(), "journal")?,
        uid,
        build_schedule(&intent)?,
    )?;
    let records = journal.verify()?;
    let count = |n: usize| u32::try_from(n);
    let completed = records
        .iter()
        .filter(|r| matches!(r.outcome, AttemptOutcome::Completed { .. }))
        .count();
    consumed.studies += 1;
    consumed.attempts_completed += count(completed)?;
    consumed.attempts_failed += count(records.len() - completed)?;
    consumed.tries_interrupted += count(journal.sealed_tries()?.len() - records.len())?;
    Ok(())
}

/// Every study that started is sealed: its report is the one its journal and evidence give.
fn require_sealed(campaign: &File, uid: u32) -> anyhow::Result<Consumed> {
    let present = names(campaign)?;
    anyhow::ensure!(
        present
            .iter()
            .any(|name| name == "journal" || name == "studies"),
        "this is not a study directory: it has neither a journal nor studies"
    );
    let mut consumed = Consumed::default();
    if present.iter().any(|name| name == "journal") {
        load_and_verify(campaign, uid)
            .map_err(|error| error.context("an attempt is not sealed"))?;
        tally(campaign, uid, &mut consumed)?;
    }
    if present.iter().any(|name| name == "studies") {
        let studies = File::from(crate::syscall::openat_dir_nofollow(
            campaign.as_fd(),
            "studies",
        )?);
        for name in names(&studies)? {
            let study = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)?);
            load_and_verify(&study, uid)
                .map_err(|error| error.context(format!("study {name} is not sealed")))?;
            tally(&study, uid, &mut consumed)?;
        }
    }
    Ok(consumed)
}

/// The controller's lease, held locked and holding no campaign, for as long as the study is read and written.
fn closed_lease(lease: &File, uid: u32) -> anyhow::Result<File> {
    let held = lock(lease, uid).map_err(|error| error.context("the campaign lease"))?;
    anyhow::ensure!(
        !names(&held)?.iter().any(|name| name == "intent.json"),
        "the campaign lease is still open: let the campaign finish and retire it first"
    );
    Ok(held)
}

/// Why the resident refuses an intent because of the reboot records below its studies directory.
#[derive(Debug, PartialEq, Eq)]
pub enum Gate {
    Clear,
    /// A recorded handoff was never verified after its reboot, or its records cannot be read.
    Unverified,
    /// The intent's own study was closed for a reboot: it never runs again.
    Recorded,
    /// The intent names a predecessor it cannot continue.
    Predecessor,
}

/// Looks at every study's records for `intent`, whose digest is `digest`, asking to be admitted.
pub fn admission(studies: &File, uid: u32, intent: &ResearchIntentV1, digest: &str) -> Gate {
    let pending = |name: &str| -> anyhow::Result<Option<(String, bool)>> {
        if !std::fs::symlink_metadata(path_of(studies).join(name))?.is_dir() {
            return Ok(None);
        }
        let study = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), name)?);
        let records = match crate::syscall::openat_dir_nofollow(study.as_fd(), RECORD_DIR) {
            Ok(dir) => File::from(dir),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let chain = chain(&records, uid)?;
        let Some((latest, latest_sha256)) = chain.last() else {
            return Ok(None);
        };
        // A record counts only in the study of the campaign it names: one copied or moved elsewhere vouches for nothing.
        anyhow::ensure!(
            latest.intent_sha256 == intent_digest(&study, uid)?
                && latest.intent_sha256.get(..16) == Some(name),
            "a reboot record is not in its campaign's study"
        );
        let arrived = arrival(&records, uid, latest.sequence)?.is_some_and(|arrived| {
            arrived.schema == SCHEMA
                && arrived.checkpoint_sha256 == *latest_sha256
                && !arrived.boot_id.is_empty()
                && arrived.boot_id != latest.boot_id
        });
        Ok(Some((latest.intent_sha256.clone(), arrived)))
    };
    let Ok(children) = names(studies) else {
        return Gate::Unverified;
    };
    let mut gate = Gate::Clear;
    for name in children {
        match pending(&name) {
            Ok(None) => {}
            Ok(Some((intent, true))) if intent == digest => gate = Gate::Recorded,
            Ok(Some((_, true))) => {}
            Ok(Some((_, false))) | Err(_) => return Gate::Unverified,
        }
    }
    if let Some(named) = &intent.predecessor
        && gate == Gate::Clear
        && let Err(error) = successor::check(studies, uid, intent, digest, named)
    {
        log::warn!("the named predecessor cannot be continued: {error:#}");
        gate = Gate::Predecessor;
    }
    gate
}

fn require_settled(observed: &Observed) -> anyhow::Result<()> {
    anyhow::ensure!(!observed.game_running, "a game or launcher job is running");
    anyhow::ensure!(
        observed.worker_tokens == 0,
        "the privileged worker still holds changes to restore"
    );
    anyhow::ensure!(!observed.boot_id.is_empty(), "the boot identity is unknown");
    Ok(())
}

fn intent_digest(campaign: &File, uid: u32) -> anyhow::Result<String> {
    let bytes = read_private_bounded(campaign, "intent.json", uid, MAX_RECORD_BYTES)?;
    Ok(stutter_core::hash::sha256_hex(&bytes))
}

/// The records in order, each bound to the one before; a gap, a foreign record or an unknown entry refuses.
fn chain(records: &File, uid: u32) -> anyhow::Result<Vec<(Checkpoint, String)>> {
    let present = names(records)?;
    let mut chain: Vec<(Checkpoint, String)> = Vec::new();
    let mut used = 0;
    for sequence in 1..=MAX_RECORDS {
        if !present.contains(&record_name(sequence)) {
            break;
        }
        let bytes = read_private_bounded(records, &record_name(sequence), uid, MAX_RECORD_BYTES)?;
        let record: Checkpoint = serde_json::from_slice(&bytes)?;
        let previous = chain.last().map_or_else(|| "0".repeat(64), |c| c.1.clone());
        anyhow::ensure!(
            record.schema == SCHEMA
                && record.sequence == sequence
                && record.previous_sha256 == previous,
            "the reboot record chain is broken at {sequence}"
        );
        used += 1 + usize::from(present.contains(&arrival_name(sequence)));
        chain.push((record, stutter_core::hash::sha256_hex(&bytes)));
    }
    anyhow::ensure!(used == present.len(), "unexpected reboot records");
    // Every transition but the last was verified in the boot the next record was written in: a record written on a boot
    // nobody verified would let the latest check vouch for a transition it never saw (P-05).
    for pair in chain.windows(2) {
        let (before, digest) = (&pair[0].0, &pair[0].1);
        anyhow::ensure!(
            arrival(records, uid, before.sequence)?.is_some_and(|arrived| {
                arrived.schema == SCHEMA
                    && arrived.checkpoint_sha256 == *digest
                    && arrived.boot_id == pair[1].0.boot_id
            }),
            "the transition after reboot record {} was never verified in the boot that followed it",
            before.sequence
        );
    }
    Ok(chain)
}

fn arrival(records: &File, uid: u32, sequence: u32) -> anyhow::Result<Option<Arrival>> {
    if !names(records)?.contains(&arrival_name(sequence)) {
        return Ok(None);
    }
    let bytes = read_private_bounded(records, &arrival_name(sequence), uid, MAX_RECORD_BYTES)?;
    Ok(Some(serde_json::from_slice(&bytes)?))
}

fn unchanged(record: &Checkpoint, now: &BTreeMap<String, String>) -> anyhow::Result<()> {
    for (path, digest) in &record.files {
        anyhow::ensure!(
            now.get(path) == Some(digest),
            "sealed record {path} was changed or removed"
        );
    }
    Ok(())
}

/// Record the settled, sealed campaign before a reboot. One record a boot; an earlier one must still hold.
#[cfg(test)]
pub fn checkpoint(
    campaign: &File,
    uid: u32,
    observed: &Observed,
    continuation: &str,
    now: u64,
) -> anyhow::Result<Checkpoint> {
    let lease = tests::empty_lease();
    checkpoint_observing(
        campaign,
        &lease.1,
        uid,
        &|| Ok(observed.clone()),
        continuation,
        now,
    )
}

/// The same, but the host is read only after the campaign lock is held, so what is recorded is what the locked campaign
/// saw at that moment and not a reading taken before a controller could start (Audit 49 P-05).
pub fn checkpoint_observing(
    campaign: &File,
    lease: &File,
    uid: u32,
    observe: &dyn Fn() -> anyhow::Result<Observed>,
    continuation: &str,
    now: u64,
) -> anyhow::Result<Checkpoint> {
    anyhow::ensure!(
        continuation.len() <= MAX_CONTINUATION,
        "the continuation note is too long"
    );
    let _lease = closed_lease(lease, uid)?;
    let campaign = lock(campaign, uid)?;
    let observed = &observe()?;
    require_settled(observed)?;
    let consumed = require_sealed(&campaign, uid)?;
    let mut files = BTreeMap::new();
    inventory(&campaign, "", 0, &mut files)?;
    match crate::syscall::mkdir_private_at(campaign.as_fd(), RECORD_DIR) {
        Ok(()) => campaign.sync_all()?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let records = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        RECORD_DIR,
    )?);
    let chain = chain(&records, uid)?;
    if let Some((latest, _)) = chain.last() {
        anyhow::ensure!(
            latest.boot_id != observed.boot_id,
            "this boot already has a reboot record"
        );
        unchanged(latest, &files)?;
        // The previous record must have been verified in this very boot, or a transition would go unrecorded.
        anyhow::ensure!(
            arrival(&records, uid, latest.sequence)?
                .is_some_and(|arrived| arrived.boot_id == observed.boot_id),
            "the previous reboot record was not verified in this boot"
        );
    }
    let sequence = u32::try_from(chain.len())? + 1;
    anyhow::ensure!(sequence <= MAX_RECORDS, "too many reboot records");
    let record = Checkpoint {
        schema: SCHEMA,
        sequence,
        previous_sha256: chain.last().map_or_else(|| "0".repeat(64), |c| c.1.clone()),
        written_unix: now,
        boot_id: observed.boot_id.clone(),
        intent_sha256: intent_digest(&campaign, uid)?,
        binary_sha256: observed.binary_sha256.clone(),
        system_generation: observed.system_generation.clone(),
        continuation: continuation.to_owned(),
        files,
        consumed,
    };
    let bytes = serde_json::to_vec(&record)?;
    write_new_bounded(&records, &record_name(sequence), &bytes, MAX_RECORD_BYTES)?;
    Ok(record)
}

/// After the reboot: the latest record still describes this campaign, this build and a later, quiet boot.
#[cfg(test)]
pub fn verify(campaign: &File, uid: u32, observed: &Observed) -> anyhow::Result<Verified> {
    let lease = tests::empty_lease();
    verify_observing(campaign, &lease.1, uid, &|| Ok(observed.clone()), false)
}

/// The same, reading the host only after the campaign lock is held.
pub fn verify_observing(
    campaign: &File,
    lease: &File,
    uid: u32,
    observe: &dyn Fn() -> anyhow::Result<Observed>,
    close_cohort: bool,
) -> anyhow::Result<Verified> {
    let _lease = closed_lease(lease, uid)?;
    let campaign = lock(campaign, uid)?;
    let observed = &observe()?;
    require_settled(observed)?;
    let records = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        RECORD_DIR,
    )?);
    let chain = chain(&records, uid)?;
    let (record, digest) = chain
        .last()
        .ok_or_else(|| anyhow::anyhow!("there is no reboot record"))?;
    anyhow::ensure!(
        record.boot_id != observed.boot_id,
        "the machine has not rebooted since the record"
    );
    let changed: Vec<String> = [
        ("binary", record.binary_sha256 != observed.binary_sha256),
        (
            "system generation",
            record.system_generation != observed.system_generation,
        ),
    ]
    .into_iter()
    .filter(|(_, differs)| *differs)
    .map(|(what, _)| what.to_owned())
    .collect();
    // A changed build or system cannot continue the cohort. Settlement is still proved, and the owner closes the
    // cohort explicitly rather than by removing the record.
    anyhow::ensure!(
        changed.is_empty() || close_cohort,
        "the {} changed across the reboot; verify with --close-cohort to record that nothing sealed here continues",
        changed.join(" and ")
    );
    anyhow::ensure!(
        record.intent_sha256 == intent_digest(&campaign, uid)?,
        "the record belongs to another campaign"
    );
    let mut files = BTreeMap::new();
    inventory(&campaign, "", 0, &mut files)?;
    unchanged(record, &files)?;
    anyhow::ensure!(
        require_sealed(&campaign, uid)? == record.consumed,
        "the sealed journals no longer show what the record says was consumed"
    );
    let arrived = Arrival {
        schema: SCHEMA,
        checkpoint_sha256: digest.clone(),
        boot_id: observed.boot_id.clone(),
        changed: changed.clone(),
    };
    match arrival(&records, uid, record.sequence)? {
        Some(earlier) => anyhow::ensure!(
            earlier == arrived,
            "another boot followed this record: the transition is ambiguous"
        ),
        None => write_new_bounded(
            &records,
            &arrival_name(record.sequence),
            &serde_json::to_vec(&arrived)?,
            MAX_RECORD_BYTES,
        )?,
    }
    files.retain(|path, _| !record.files.contains_key(path));
    Ok(Verified {
        sequence: record.sequence,
        intent_sha256: record.intent_sha256.clone(),
        sealed_files: record.files.len(),
        consumed: record.consumed.clone(),
        changed,
        added: files.into_keys().collect(),
    })
}

#[cfg(test)]
#[path = "reboot_resume_tests.rs"]
mod tests;
