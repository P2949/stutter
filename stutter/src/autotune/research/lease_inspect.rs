//! A read-only inspection of a campaign's lease directory (PLAN G1: a finite, digest-bound intent held
//! by one resident lease, with a safe journal). It takes no lock, creates nothing and changes
//! nothing: it re-reads the sealed records and says whether they hold together. The lease writes an
//! `intent.json` header (the intent and its digest) and one `event-NNNN.json` per phase transition,
//! each naming the SHA-256 of the record before it, so a gap, a reordering, an edit or an impossible
//! transition is visible without trusting the controller that wrote them.

use std::{fs::File, path::Path};

use super::{
    ResearchIntentV1, ResearchPhase,
    lease::{CampaignBlockReason, Event, MAX_EVENTS, event_limit},
    report_store::read_private,
};

#[derive(Debug, PartialEq, Eq)]
pub struct LeaseInspection {
    pub events: u32,
    /// Every record names the SHA-256 of the one before it (the header for the first) and the
    /// sequence is gapless from one.
    pub chain_valid: bool,
    /// Every transition is one the state machine permits and each starts where the last ended.
    pub transitions_valid: bool,
    /// The header's digest is the digest of the intent it carries.
    pub header_matches_intent: bool,
    /// The G6 obligations in the admitted header exactly match the deterministic plan for that intent.
    pub fault_obligations_valid: bool,
    /// The intent digest the lease was created for.
    pub intent_sha256: String,
    pub final_phase: ResearchPhase,
    pub block_reason: Option<CampaignBlockReason>,
    /// The campaign ended (completed, blocked or aborted) rather than stopping mid-way.
    pub terminal: bool,
    /// What the header recorded of the campaign's admission over the control socket.
    pub admission: Admission,
    /// Whether a live process holds the lease's own exclusive lock on its directory (the single-owner
    /// property), read from `/proc/locks` without taking any lock. `None` when that cannot be read.
    pub owner_live: Option<bool>,
    /// The lease ever recorded the launching phase: attempt records may exist, so their absence proves nothing.
    pub ever_launched: bool,
}

/// What a lease header records of how the campaign was admitted. The control socket identifies the
/// submitting peer (pid and start time) and the resident service collects the host facts itself, and
/// the lease writes both into its sealed header. This re-checks that record: it shows the admission
/// was recorded for an identified peer with consistent, intact facts inside the intent's validity
/// window. It does not re-run the socket's credential check, which happened in the service at the time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Admission {
    /// A submitting peer with a nonzero pid and start time was recorded.
    pub peer_identified: bool,
    /// The recorded host facts hash to the digest beside them and agree with the intent.
    pub facts_consistent: bool,
    /// The admission was made at or after the intent was issued and before its deadline.
    pub admitted_in_window: bool,
}

#[derive(serde::Deserialize)]
struct AdmissionHeader {
    facts: super::CampaignFacts,
    facts_sha256: String,
    peer_pid: u32,
    peer_start_ticks: u64,
    admitted_unix_seconds: u64,
}

impl Admission {
    fn of(header: &serde_json::Value, intent: &ResearchIntentV1) -> Self {
        let none = Self {
            peer_identified: false,
            facts_consistent: false,
            admitted_in_window: false,
        };
        // A header without these fields (an older lease) records no admission, and says so.
        let Ok(view) = serde_json::from_value::<AdmissionHeader>(header.clone()) else {
            return none;
        };
        let digest = serde_json::to_vec(&view.facts)
            .map(|bytes| stutter_core::hash::sha256_hex(&bytes))
            .ok();
        Self {
            peer_identified: view.peer_pid != 0 && view.peer_start_ticks != 0,
            facts_consistent: digest.as_deref() == Some(view.facts_sha256.as_str())
                && view.facts.validate(intent).is_ok(),
            admitted_in_window: view.admitted_unix_seconds >= intent.issued_unix_seconds
                && view.admitted_unix_seconds < intent.deadline_unix_seconds,
        }
    }
}

/// Whether the text of `/proc/locks` shows a flock on the file with this device and inode. Each line
/// is `<n>: FLOCK ADVISORY WRITE <pid> <major>:<minor>:<inode> <start> <end>`, with the device numbers
/// in hexadecimal and the inode in decimal.
fn locks_show_flock(text: &str, dev: u64, inode: u64) -> bool {
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & !0xfff);
    let minor = (dev & 0xff) | ((dev >> 12) & !0xff);
    let wanted = format!("{major:02x}:{minor:02x}:{inode}");
    text.lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.get(1) != Some(&"FLOCK") {
            return false;
        }
        let Some(file) = fields.get(5) else {
            return false;
        };
        if *file == wanted {
            return true;
        }
        // A filesystem with anonymous device numbers (btrfs subvolumes, overlayfs) is listed under the
        // filesystem's own device while `stat` reports an anonymous one, so the devices differ for the
        // same file. For those (major number 0) the inode alone is matched: a coincidence with another
        // such file can only report a live owner that is not there, which refuses G1, never grants it.
        let mut parts = file.split(':');
        let (listed_major, _minor, listed_inode) = (parts.next(), parts.next(), parts.next());
        major == 0
            && listed_major == Some("00")
            && listed_inode.and_then(|text| text.parse::<u64>().ok()) == Some(inode)
    })
}

/// Whether some process holds a flock on the directory, `None` when the lock table cannot be read.
pub(super) fn flock_held(dir: &std::fs::Metadata) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let text = std::fs::read_to_string("/proc/locks").ok()?;
    Some(locks_show_flock(&text, dir.dev(), dir.ino()))
}

fn event_name(sequence: usize) -> String {
    format!("event-{sequence:04}.json")
}

/// Inspect the lease directory of one campaign.
pub fn inspect(dir: &Path, uid: u32) -> anyhow::Result<LeaseInspection> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir)?;
    anyhow::ensure!(
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0,
        "the lease directory must be private and owned by this user"
    );
    let handle = File::open(dir)?;
    let header_bytes = read_private(&handle, "intent.json", uid)?;
    let header: serde_json::Value = serde_json::from_slice(&header_bytes)?;
    let claimed = header["intent_sha256"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("the lease header has no intent digest"))?
        .to_owned();
    let intent: ResearchIntentV1 = serde_json::from_value(header["intent"].clone())?;
    let header_matches_intent = intent.digest()? == claimed;
    let expected_obligations =
        serde_json::to_value(super::fault_matrix::ObligationPlanV1::for_intent(&intent)?)?;
    let fault_obligations_valid = header["schema_version"] == 2
        && header.get("fault_obligations") == Some(&expected_obligations);
    let admission = Admission::of(&header, &intent);

    let mut previous = stutter_core::hash::sha256_hex(&header_bytes);
    let mut phase = ResearchPhase::Requested;
    let (mut chain_valid, mut transitions_valid, mut count) = (true, true, 0u32);
    let mut last = header["admitted_unix_seconds"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("lease admission time missing"))?;
    transitions_valid &= last >= intent.issued_unix_seconds && last < intent.deadline_unix_seconds;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs();
    let (mut block_reason, mut ever_launched) = (None, false);
    // Every event record present, by sequence, read from the directory itself rather than probed one
    // name at a time: a gap, a record past the end or an `event-` entry that is not a well-formed
    // record cannot hide behind a read that happened to fail.
    let mut present = std::collections::BTreeSet::new();
    let mut stray = false;
    for entry in std::fs::read_dir(dir)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if !name.starts_with("event-") {
            continue;
        }
        match name
            .strip_prefix("event-")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|digits| digits.parse::<usize>().ok())
        {
            Some(sequence)
                if (1..=MAX_EVENTS).contains(&sequence) && event_name(sequence) == name =>
            {
                present.insert(sequence);
            }
            _ => stray = true,
        }
    }
    let contiguous = (1..=MAX_EVENTS)
        .take_while(|sequence| present.contains(sequence))
        .count();
    chain_valid &= !stray && present.len() == contiguous && contiguous <= event_limit(&intent);
    for sequence in 1..=contiguous {
        // A record that is present but cannot be read is an error, not the end of the chain.
        let bytes = read_private(&handle, &event_name(sequence), uid)?;
        let event: Event = serde_json::from_slice(&bytes)?;
        chain_valid &= event.sequence as usize == sequence && event.previous_sha256 == previous;
        transitions_valid &=
            event.semantically_valid(phase, last, intent.deadline_unix_seconds, Some(now));
        previous = stutter_core::hash::sha256_hex(&bytes);
        phase = event.to;
        last = event.at_unix_seconds;
        block_reason = event.block_reason;
        ever_launched |= event.to == ResearchPhase::Launching;
        count += 1;
    }
    Ok(LeaseInspection {
        admission,
        owner_live: flock_held(&meta),
        events: count,
        chain_valid,
        transitions_valid,
        header_matches_intent,
        fault_obligations_valid,
        ever_launched,
        intent_sha256: claimed,
        final_phase: phase,
        block_reason,
        terminal: matches!(
            phase,
            ResearchPhase::Completed | ResearchPhase::Blocked | ResearchPhase::Aborted
        ),
    })
}

#[cfg(test)]
#[path = "lease_inspect_tests.rs"]
mod tests;

#[path = "campaign_retire.rs"]
pub(crate) mod campaign_retire;

#[path = "historical.rs"]
pub(crate) mod historical;
