//! Crash-aware attempt journal. This stores evidence identities, never launch authority.
//!
//! The caller supplies an already opened, private study directory and an immutable schedule.
//! A started marker is durable before launch; an unsealed marker after restart is ambiguous.
use std::{
    collections::BTreeSet,
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
};

use serde::{Deserialize, Serialize};

use super::ProtonSource;

const MAX_RECORD: u64 = 16 * 1024;
const MAX_SLOTS: usize = 1_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptSlot {
    pub study_sha256: String,
    pub context_sha256: String,
    pub index: u32,
    pub arm: ProtonSource,
    /// Which try of the slot this is: zero for the first, and one more for each retry after an interruption. A retry is
    /// the same slot with a new attempt identity; the interrupted try's seal is kept beside it.
    #[serde(default, skip_serializing_if = "is_first")]
    pub attempt: u8,
}

fn is_first(attempt: &u8) -> bool {
    *attempt == 0
}

impl AttemptSlot {
    /// The name of this try's directory under the dispatch root: the slot's number, and the try's when it is a retry.
    pub fn dir_name(&self) -> String {
        match self.attempt {
            0 => format!("{:04}", self.index),
            attempt => format!("{:04}r{attempt}", self.index),
        }
    }

    /// The slot as the frozen schedule has it, whichever try it was run as.
    pub fn planned(&self) -> Self {
        self.tried(0)
    }

    fn tried(&self, attempt: u8) -> Self {
        Self {
            attempt,
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum AttemptOutcome {
    Completed {
        evidence_sha256: String,
    },
    Failed {
        code: String,
    },
    ClassifiedFailure {
        class: super::driver_failure::FailureClass,
        code: String,
    },
}

impl AttemptOutcome {
    /// Classified failures terminate the attempt schedule, except verified incompatibility and an interruption within
    /// its bound.
    pub(crate) fn terminal_failure(&self) -> Option<super::driver_failure::FailureClass> {
        use super::driver_failure::FailureClass::{Incompatible, Interrupted};
        match self {
            Self::ClassifiedFailure { class, .. }
                if !matches!(class, Incompatible | Interrupted) =>
            {
                Some(*class)
            }
            _ => None,
        }
    }

    pub(crate) fn is_interruption(&self) -> bool {
        matches!(
            self,
            Self::ClassifiedFailure {
                class: super::driver_failure::FailureClass::Interrupted,
                ..
            }
        )
    }

    /// Only typed incompatibility is eligible for a compatibility exclusion. Legacy failures have
    /// no independently recorded class and remain unqualified, regardless of their message.
    pub(super) fn compatibility_failure(&self) -> Option<&str> {
        match self {
            Self::Completed { .. } => None,
            Self::ClassifiedFailure {
                class: super::driver_failure::FailureClass::Incompatible,
                ..
            } => Some("ExitedWithoutNativeResult"),
            Self::Failed { .. } | Self::ClassifiedFailure { .. } => Some("UnqualifiedFailure"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptRecord {
    pub slot: AttemptSlot,
    pub outcome: AttemptOutcome,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seal {
    record: AttemptRecord,
    record_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Started {
    slot: AttemptSlot,
    schedule_sha256: String,
}

/// One exclusive writer to a single study's dedicated directory.
pub struct ResearchJournal {
    dir: File,
    owner_uid: u32,
    schedule: Vec<AttemptSlot>,
    schedule_sha256: String,
    /// The slot index and try being run.
    active: Option<(usize, u8)>,
}

fn digest_ok(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn validate_outcome(outcome: &AttemptOutcome) -> anyhow::Result<()> {
    match outcome {
        AttemptOutcome::Completed { evidence_sha256 } => {
            anyhow::ensure!(digest_ok(evidence_sha256), "invalid evidence digest")
        }
        AttemptOutcome::Failed { code } | AttemptOutcome::ClassifiedFailure { code, .. } => {
            anyhow::ensure!(
                !code.is_empty()
                    && code.len() <= 80
                    && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
                "invalid failure code"
            )
        }
    }
    anyhow::ensure!(
        !matches!(
            outcome,
            AttemptOutcome::ClassifiedFailure {
                class: super::driver_failure::FailureClass::OwnershipUnresolved,
                ..
            }
        ),
        "unresolved ownership cannot be sealed"
    );
    Ok(())
}

impl ResearchJournal {
    /// Adopt a trusted opened directory descriptor. A second writer is refused by the kernel.
    /// The caller must establish the directory's trusted ancestry before opening it.
    pub fn open(dir: OwnedFd, owner_uid: u32, schedule: Vec<AttemptSlot>) -> anyhow::Result<Self> {
        let journal = Self::open_unverified(dir, owner_uid, schedule)?;
        journal.scan(false)?;
        Ok(journal)
    }

    /// Open a journal after a restart. Exactly one trailing attempt may be started but unsealed;
    /// it is adopted as the active attempt so it can be sealed (never replayed), and the whole
    /// schedule prefix is still validated. Anything else out of order is refused.
    pub fn open_for_recovery(
        dir: OwnedFd,
        owner_uid: u32,
        schedule: Vec<AttemptSlot>,
    ) -> anyhow::Result<(Self, Option<AttemptSlot>)> {
        let mut journal = Self::open_unverified(dir, owner_uid, schedule)?;
        let mut unsealed = None;
        for index in 0..journal.schedule.len() {
            let sealed = journal.entry_exists(&format!("{index:04}.json"))?;
            for attempt in 0..=super::driver_failure::MAX_INTERRUPTIONS as u8 {
                let started = journal.entry_exists(&Self::marker(index, attempt))?;
                let kept = journal.entry_exists(&Self::try_name(index, attempt))?;
                if !started {
                    // Nothing launches before the marker has its name, so this temporary stands for no attempt.
                    super::atomic_recovery::remove_uncommitted_temp(
                        &journal.dir,
                        &format!("{}.tmp", Self::marker(index, attempt)),
                        &Self::marker(index, attempt),
                        owner_uid,
                        MAX_RECORD,
                    )?;
                }
                if started && !sealed && !kept {
                    anyhow::ensure!(unsealed.is_none(), "more than one unsealed attempt");
                    unsealed = Some((index, attempt));
                }
            }
        }
        let Some((index, attempt)) = unsealed else {
            journal.scan(false)?;
            return Ok((journal, None));
        };
        let temporary = format!("{index:04}.tmp");
        let canonical = format!("{index:04}.json");
        let dir = journal.dir.try_clone()?;
        let recovered = super::atomic_recovery::remove_uncommitted_temp(
            &dir, &temporary, &canonical, owner_uid, MAX_RECORD,
        )?;
        if !recovered {
            super::atomic_recovery::remove_uncommitted_temp(
                &dir,
                &format!("{index:04}.try.tmp"),
                &Self::try_name(index, attempt),
                owner_uid,
                MAX_RECORD,
            )?;
        }
        journal.active = Some((index, attempt));
        // The prefix, the started record and the frozen schedule are validated with the unsealed
        // attempt allowed; a torn or reordered journal fails here.
        journal.scan(true)?;
        let slot = journal.schedule[index].tried(attempt);
        Ok((journal, Some(slot)))
    }

    fn entry_exists(&self, name: &str) -> anyhow::Result<bool> {
        match crate::syscall::openat_nofollow(self.dir.as_fd(), name) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn open_unverified(
        dir: OwnedFd,
        owner_uid: u32,
        schedule: Vec<AttemptSlot>,
    ) -> anyhow::Result<Self> {
        let supplied = File::from(dir);
        let metadata = supplied.metadata()?;
        anyhow::ensure!(
            metadata.is_dir() && metadata.uid() == owner_uid && metadata.mode() & 0o077 == 0,
            "untrusted journal directory"
        );
        // Reopen the pinned descriptor to obtain a distinct open-file description. A dup of
        // a locked descriptor shares flock state and must not bypass the single-writer check.
        let dir = File::open(format!("/proc/self/fd/{}", supplied.as_raw_fd()))?;
        let reopened = dir.metadata()?;
        anyhow::ensure!(
            metadata.dev() == reopened.dev() && metadata.ino() == reopened.ino(),
            "journal directory changed"
        );
        anyhow::ensure!(
            !schedule.is_empty() && schedule.len() <= MAX_SLOTS,
            "invalid schedule size"
        );
        let first = &schedule[0];
        anyhow::ensure!(
            digest_ok(&first.study_sha256) && digest_ok(&first.context_sha256),
            "invalid schedule identity"
        );
        for (index, slot) in schedule.iter().enumerate() {
            anyhow::ensure!(
                slot.index as usize == index
                    && slot.study_sha256 == first.study_sha256
                    && slot.context_sha256 == first.context_sha256,
                "schedule is not a single ordered study"
            );
        }
        anyhow::ensure!(
            crate::syscall::flock_exclusive_nonblocking(dir.as_fd()),
            "journal already locked or locking unavailable"
        );
        let schedule_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&schedule)?);
        Ok(Self {
            dir,
            owner_uid,
            schedule,
            schedule_sha256,
            active: None,
        })
    }

    /// Validate the whole schedule prefix. An interrupted attempt always fails closed.
    pub fn verify(&self) -> anyhow::Result<Vec<AttemptRecord>> {
        self.scan(false)
    }

    /// Reconstruct every sealed try, including interrupted tries kept beside a slot.
    pub(crate) fn sealed_tries(&self) -> anyhow::Result<Vec<AttemptSlot>> {
        Ok(self
            .sealed_try_records()?
            .into_iter()
            .map(|record| record.slot)
            .collect())
    }

    /// Every sealed try of a journal recovery has just opened: the one active, unsealed try is not among them.
    pub(crate) fn sealed_tries_of_recovery(&self) -> anyhow::Result<Vec<AttemptSlot>> {
        let mut all = Vec::new();
        let (records, _, _) = self.scan_with_tries(true, |record| all.push(record))?;
        all.extend(records);
        Ok(all.into_iter().map(|record| record.slot).collect())
    }

    /// Every sealed try with the outcome it was sealed with: the interrupted tries kept beside their slots, then the slots' own
    /// final records. A fault record is joined to the outcome the journal holds, never to the mere existence of a try.
    pub(crate) fn sealed_try_records(&self) -> anyhow::Result<Vec<AttemptRecord>> {
        let mut all = Vec::new();
        let (records, _, _) = self.scan_with_tries(false, |record| all.push(record))?;
        all.extend(records);
        Ok(all)
    }

    /// How many tries were interrupted, readable while an attempt is still being sealed: those kept beside their slots
    /// and any sealed as a slot's result.
    /// How many tries are sealed (results and interrupted tries kept beside their slots), readable while a try is still open:
    /// the journal boundary a fault record is observed at.
    pub(crate) fn sealed_try_count(&self) -> anyhow::Result<usize> {
        let mut interrupted = 0usize;
        let (records, _, _) = self.scan_with_tries(true, |_| interrupted += 1)?;
        Ok(records.len().saturating_add(interrupted))
    }

    pub(crate) fn interruptions(&self) -> anyhow::Result<usize> {
        Ok(self.scan_all(true)?.1)
    }

    fn marker(index: usize, attempt: u8) -> String {
        match attempt {
            0 => format!("{index:04}.started"),
            attempt => format!("{index:04}.r{attempt}.started"),
        }
    }

    fn try_name(index: usize, attempt: u8) -> String {
        format!("{index:04}.try{attempt}.json")
    }

    /// Durably mark the next attempt before any launcher is started. A slot whose earlier tries were interrupted is run
    /// again as a new try of the same slot.
    pub fn start(&mut self) -> anyhow::Result<AttemptSlot> {
        anyhow::ensure!(self.active.is_none(), "attempt already active");
        let (records, _, tries) = self.scan_all(false)?;
        anyhow::ensure!(
            records
                .last()
                .and_then(|record| record.outcome.terminal_failure())
                .is_none(),
            "terminal failure forbids another attempt"
        );
        let index = records.len();
        let attempt = tries;
        let slot = self
            .schedule
            .get(index)
            .ok_or_else(|| anyhow::anyhow!("schedule exhausted"))?
            .tried(attempt);
        let bytes = serde_json::to_vec(&Started {
            slot: slot.clone(),
            schedule_sha256: self.schedule_sha256.clone(),
        })?;
        anyhow::ensure!(bytes.len() <= MAX_RECORD as usize, "record too large");
        let marker = Self::marker(index, attempt);
        super::atomic_recovery::publish_exclusive(
            &self.dir,
            &format!("{marker}.tmp"),
            &marker,
            &bytes,
        )?;
        self.active = Some((index, attempt));
        Ok(slot)
    }

    /// Atomically seal the active attempt without replacing an existing result.
    pub fn seal(&mut self, record: AttemptRecord) -> anyhow::Result<()> {
        let (index, attempt) = self
            .active
            .ok_or_else(|| anyhow::anyhow!("no in-process active attempt"))?;
        let records = self.scan(true)?;
        anyhow::ensure!(
            records.len() == index && record.slot == self.schedule[index].tried(attempt),
            "wrong active slot"
        );
        validate_outcome(&record.outcome)?;
        self.publish(
            &format!("{index:04}.tmp"),
            &format!("{index:04}.json"),
            &record,
        )?;
        self.active = None;
        Ok(())
    }

    /// Keep an interrupted try beside its slot, sealed and never replaced, so that the slot can be run again as a new
    /// try. Only an interruption within the bound is kept this way; the slot's own seal stays free for its result.
    pub fn seal_try(&mut self, record: AttemptRecord) -> anyhow::Result<()> {
        let (index, attempt) = self
            .active
            .ok_or_else(|| anyhow::anyhow!("no in-process active attempt"))?;
        anyhow::ensure!(
            record.outcome.is_interruption() && record.slot == self.schedule[index].tried(attempt),
            "only an interruption of the active try is kept as a try"
        );
        anyhow::ensure!(
            self.scan_all(true)?.1 < super::driver_failure::MAX_INTERRUPTIONS,
            "more interruptions than a study may go on after"
        );
        validate_outcome(&record.outcome)?;
        let name = Self::try_name(index, attempt);
        self.publish(&format!("{index:04}.try.tmp"), &name, &record)?;
        self.active = None;
        Ok(())
    }

    fn publish(&self, tmp: &str, name: &str, record: &AttemptRecord) -> anyhow::Result<()> {
        let seal = Seal {
            record_sha256: stutter_core::hash::sha256_hex(&serde_json::to_vec(record)?),
            record: record.clone(),
        };
        let bytes = serde_json::to_vec(&seal)?;
        anyhow::ensure!(bytes.len() <= MAX_RECORD as usize, "record too large");
        // The shared publication never overwrites an existing result.
        super::atomic_recovery::publish_new(&self.dir, tmp, name, &bytes)
            .map_err(|error| anyhow::anyhow!("cannot publish attempt seal: {error}"))?;
        Ok(())
    }

    fn read(&self, name: &str) -> anyhow::Result<Vec<u8>> {
        let mut file = crate::syscall::openat_nofollow(self.dir.as_fd(), name)?;
        let meta = file.metadata()?;
        anyhow::ensure!(
            meta.is_file()
                && meta.nlink() == 1
                && meta.uid() == self.owner_uid
                && meta.mode() & 0o077 == 0
                && meta.len() <= MAX_RECORD,
            "untrusted journal file"
        );
        let mut bytes = Vec::new();
        std::io::Read::by_ref(&mut file)
            .take(MAX_RECORD + 1)
            .read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() <= MAX_RECORD as usize, "journal file too large");
        Ok(bytes)
    }

    fn scan(&self, allow_active: bool) -> anyhow::Result<Vec<AttemptRecord>> {
        Ok(self.scan_all(allow_active)?.0)
    }

    /// The sealed results, how many tries were interrupted, and how many tries the next unfinished slot already had.
    fn scan_all(&self, allow_active: bool) -> anyhow::Result<(Vec<AttemptRecord>, usize, u8)> {
        self.scan_with_tries(allow_active, |_| {})
    }

    fn scan_with_tries(
        &self,
        allow_active: bool,
        mut on_interrupted: impl FnMut(AttemptRecord),
    ) -> anyhow::Result<(Vec<AttemptRecord>, usize, u8)> {
        // Listing through procfs names the already opened descriptor; all actual reads use openat.
        let path = format!("/proc/self/fd/{}", self.dir.as_raw_fd());
        let mut entries = BTreeSet::new();
        let allowed = self.schedule.len() * 2 + super::driver_failure::MAX_INTERRUPTIONS * 2;
        for entry in std::fs::read_dir(path)? {
            let name = entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF8 journal entry"))?;
            anyhow::ensure!(
                entries.insert(name) && entries.len() <= allowed,
                "unexpected journal entries"
            );
        }
        let mut records = Vec::new();
        let (mut pending, mut terminal_failure) = (false, false);
        let (mut interrupted, mut next_tries) = (0usize, 0u8);
        for (index, slot) in self.schedule.iter().enumerate() {
            // The tries of this slot that were interrupted and kept.
            let mut tries = 0u8;
            while entries.remove(&Self::try_name(index, tries)) {
                anyhow::ensure!(
                    !terminal_failure && !pending,
                    "journal is not a schedule prefix"
                );
                let marker = Self::marker(index, tries);
                anyhow::ensure!(
                    entries.remove(&marker),
                    "an interrupted try has no start marker"
                );
                let started: Started = serde_json::from_slice(&self.read(&marker)?)?;
                let seal: Seal =
                    serde_json::from_slice(&self.read(&Self::try_name(index, tries))?)?;
                validate_outcome(&seal.record.outcome)?;
                let expected = slot.tried(tries);
                anyhow::ensure!(
                    started.slot == expected
                        && started.schedule_sha256 == self.schedule_sha256
                        && seal.record.slot == expected
                        && seal.record.outcome.is_interruption()
                        && seal.record_sha256
                            == stutter_core::hash::sha256_hex(&serde_json::to_vec(&seal.record)?),
                    "interrupted try seal mismatch"
                );
                on_interrupted(seal.record.clone());
                tries += 1;
                interrupted += 1;
                anyhow::ensure!(
                    usize::from(tries) <= super::driver_failure::MAX_INTERRUPTIONS,
                    "more interruptions than a study may go on after"
                );
            }
            let marker = Self::marker(index, tries);
            let result = format!("{index:04}.json");
            let started = entries.remove(&marker);
            let sealed = entries.remove(&result);
            if !started && !sealed {
                pending = true;
                if tries > 0 {
                    next_tries = tries;
                }
                continue;
            }
            anyhow::ensure!(!terminal_failure, "attempt follows a terminal failure");
            anyhow::ensure!(!pending && started, "journal is not a schedule prefix");
            let started: Started = serde_json::from_slice(&self.read(&marker)?)?;
            anyhow::ensure!(
                started.slot == slot.tried(tries)
                    && started.schedule_sha256 == self.schedule_sha256,
                "started slot or frozen schedule mismatch"
            );
            if !sealed {
                anyhow::ensure!(
                    allow_active && self.active == Some((index, tries)),
                    "UnsafeToResume: started attempt has no seal"
                );
                pending = true;
                next_tries = tries;
                continue;
            }
            let seal: Seal = serde_json::from_slice(&self.read(&result)?)?;
            validate_outcome(&seal.record.outcome)?;
            anyhow::ensure!(
                seal.record.slot == slot.tried(tries)
                    && seal.record_sha256
                        == stutter_core::hash::sha256_hex(&serde_json::to_vec(&seal.record)?),
                "attempt seal mismatch"
            );
            terminal_failure = seal.record.outcome.terminal_failure().is_some();
            records.push(seal.record);
        }
        anyhow::ensure!(
            interrupted
                + records
                    .iter()
                    .filter(|r: &&AttemptRecord| r.outcome.is_interruption())
                    .count()
                <= super::driver_failure::MAX_INTERRUPTIONS,
            "more interruptions than a study may go on after"
        );
        anyhow::ensure!(entries.is_empty(), "unknown or temporary journal entry");
        Ok((records, interrupted, next_tries))
    }
}

/// The interruptions a journal directory records, read without its schedule: the tries kept beside their slots and the
/// results sealed as an interruption. An entry that cannot be read is an error, never a zero.
pub(crate) fn interruptions_in(dir: &File) -> anyhow::Result<usize> {
    let path = format!("/proc/self/fd/{}", dir.as_raw_fd());
    // The journal directory's owner is who may have written its entries.
    let owner = dir.metadata()?.uid();
    let mut total = 0usize;
    for entry in std::fs::read_dir(path)? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("non-UTF8 journal entry"))?;
        if name.contains(".try") && name.ends_with(".json") {
            total += 1;
        } else if name.len() == 9
            && name.ends_with(".json")
            && name[..4].bytes().all(|byte| byte.is_ascii_digit())
        {
            let file = crate::syscall::openat_nofollow(dir.as_fd(), &name)?;
            let meta = file.metadata()?;
            anyhow::ensure!(
                meta.is_file()
                    && meta.nlink() == 1
                    && meta.uid() == owner
                    && meta.mode() & 0o077 == 0,
                "journal entry {name} is not a regular file private to the journal's owner"
            );
            let mut bytes = Vec::new();
            Read::read_to_end(&mut Read::take(file, 1 << 20), &mut bytes)?;
            let seal: Seal = serde_json::from_slice(&bytes)?;
            total += usize::from(seal.record.outcome.is_interruption());
        }
    }
    Ok(total)
}

#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;
