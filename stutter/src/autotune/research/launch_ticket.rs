//! Bounded, one-use Steam launch tickets. A ticket names a source identity, never a path, command,
//! or environment. It is only useful inside the authenticated resident campaign/Steam adapter.

use std::{
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
};

use serde::{Deserialize, Serialize};

use super::{AttemptSlot, ResearchIntentV1, ResearchTool, SteamProcessIdentity};

const REVOKED_MARKER: &[u8] = b"revoked-v1";
const MAX_TICKET_BYTES: u64 = 8 * 1024;
const MAX_TICKET_LIFETIME_SECONDS: u64 = 5 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteamVerb {
    Run,
    WaitForExitAndRun,
}

impl SteamVerb {
    /// Steam passes these exact Proton arguments; setup is not a standalone launch verb.
    pub fn from_steam_argument(value: &str) -> Option<Self> {
        match value {
            "run" => Some(Self::Run),
            "waitforexitandrun" => Some(Self::WaitForExitAndRun),
            _ => None,
        }
    }

    pub fn as_steam_argument(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::WaitForExitAndRun => "waitforexitandrun",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResearchLaunchTicketV1 {
    pub schema_version: u32,
    pub ticket_id: String,
    pub uid: u32,
    pub steam_app_id: u32,
    pub game_build_id: u64,
    pub tool: ResearchTool,
    pub steam_client_identity_sha256: String,
    pub steam_process: SteamProcessIdentity,
    pub boot_id: String,
    pub session_id: String,
    pub verb: SteamVerb,
    pub intent_sha256: String,
    pub attempt_sha256: String,
    pub issued_unix_seconds: u64,
    pub expires_unix_seconds: u64,
}

#[derive(Clone, Debug)]
pub struct LaunchTicketBinding {
    pub uid: u32,
    pub steam_app_id: u32,
    pub game_build_id: u64,
    pub tool: ResearchTool,
    pub steam_client_identity_sha256: String,
    pub steam_process: SteamProcessIdentity,
    pub boot_id: String,
    pub session_id: String,
    pub verb: SteamVerb,
    pub intent_sha256: String,
    pub attempt_sha256: String,
}

fn digest_ok(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn valid_component(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        value.push(DIGITS[usize::from(byte >> 4)] as char);
        value.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    value
}

fn random_ticket_id() -> anyhow::Result<String> {
    let dev = crate::syscall::open_dir_no_symlinks(std::path::Path::new("/dev"))?;
    let mut random = crate::syscall::openat_nofollow(dev.as_fd(), "urandom")?;
    let metadata = random.metadata()?;
    anyhow::ensure!(
        metadata.file_type().is_char_device() && metadata.uid() == 0,
        "untrusted random source"
    );
    let mut bytes = [0u8; 32];
    random.read_exact(&mut bytes)?;
    Ok(hex(&bytes))
}

fn private_directory(dir: OwnedFd, uid: u32) -> anyhow::Result<File> {
    anyhow::ensure!(uid != 0, "ticket owner must be unprivileged");
    let file = File::from(dir);
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0,
        "untrusted launch ticket directory"
    );
    Ok(file)
}

fn attempt_digest(slot: &AttemptSlot) -> anyhow::Result<String> {
    anyhow::ensure!(
        digest_ok(&slot.study_sha256) && digest_ok(&slot.context_sha256) && slot.index < 1_000,
        "invalid launch ticket attempt slot"
    );
    Ok(stutter_core::hash::sha256_hex(&serde_json::to_vec(slot)?))
}

pub(super) fn binding(
    intent: &ResearchIntentV1,
    slot: &AttemptSlot,
    verb: SteamVerb,
) -> anyhow::Result<LaunchTicketBinding> {
    intent.validate()?;
    anyhow::ensure!(intent.build_id != 0, "missing game build identity");
    let tool = intent
        .tools
        .iter()
        .find(|tool| tool.source == slot.arm)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("attempt source is absent from intent"))?;
    let steam_process = intent
        .steam_client
        .process
        .clone()
        .ok_or_else(|| anyhow::anyhow!("Steam Experimental process is not verified"))?;
    Ok(LaunchTicketBinding {
        uid: intent.uid,
        steam_app_id: intent.app_id,
        game_build_id: intent.build_id,
        tool,
        steam_client_identity_sha256: intent.steam_client.identity_sha256.clone(),
        steam_process,
        boot_id: intent.boot_id.clone(),
        session_id: intent.session_id.clone(),
        verb,
        intent_sha256: intent.digest()?,
        attempt_sha256: attempt_digest(slot)?,
    })
}

fn validate_ticket(ticket: &ResearchLaunchTicketV1, now: u64) -> anyhow::Result<()> {
    anyhow::ensure!(
        ticket.schema_version == 1,
        "unsupported launch ticket schema"
    );
    anyhow::ensure!(
        ticket.ticket_id.len() == 64 && digest_ok(&ticket.ticket_id),
        "invalid launch ticket ID"
    );
    anyhow::ensure!(
        ticket.uid != 0 && ticket.steam_app_id == 1_091_500 && ticket.game_build_id != 0,
        "invalid Steam launch target"
    );
    anyhow::ensure!(
        ticket.tool.identity_sha256.len() == 64 && digest_ok(&ticket.tool.identity_sha256),
        "invalid Proton tool identity"
    );
    anyhow::ensure!(
        digest_ok(&ticket.steam_client_identity_sha256),
        "invalid Steam client identity"
    );
    anyhow::ensure!(
        ticket.steam_process.steam_pid != 0
            && ticket.steam_process.steam_start_ticks != 0
            && ticket.steam_process.webhelper_pid != 0
            && ticket.steam_process.webhelper_start_ticks != 0
            && ticket.steam_process.steam_pid != ticket.steam_process.webhelper_pid
            && ticket.steam_process.logged_in,
        "invalid Steam process identity"
    );
    anyhow::ensure!(
        valid_component(&ticket.boot_id) && valid_component(&ticket.session_id),
        "invalid launch ticket session binding"
    );
    anyhow::ensure!(
        digest_ok(&ticket.intent_sha256) && digest_ok(&ticket.attempt_sha256),
        "invalid launch ticket campaign binding"
    );
    anyhow::ensure!(
        ticket.issued_unix_seconds <= now
            && now < ticket.expires_unix_seconds
            && ticket.expires_unix_seconds - ticket.issued_unix_seconds
                <= MAX_TICKET_LIFETIME_SECONDS,
        "expired or not-yet-valid launch ticket"
    );
    Ok(())
}

/// Validate a consumed ticket against the frozen attempt without treating current expiry as a
/// reason to discard historical evidence. The dispatcher receipt and settlement remain separate.
pub(super) fn verify_consumed_binding(
    ticket: &ResearchLaunchTicketV1,
    context: &super::dispatch_context::DispatchContextV1,
) -> anyhow::Result<()> {
    validate_ticket(ticket, ticket.issued_unix_seconds)?;
    let expected = binding(&context.intent, &context.slot, ticket.verb)?;
    anyhow::ensure!(
        context.tickets.get(ticket.verb.as_steam_argument()) == Some(&ticket.ticket_id)
            && ticket.uid == expected.uid
            && ticket.steam_app_id == expected.steam_app_id
            && ticket.game_build_id == expected.game_build_id
            && ticket.tool == expected.tool
            && ticket.steam_client_identity_sha256 == expected.steam_client_identity_sha256
            && ticket.steam_process == expected.steam_process
            && ticket.boot_id == expected.boot_id
            && ticket.session_id == expected.session_id
            && ticket.intent_sha256 == expected.intent_sha256
            && ticket.attempt_sha256 == expected.attempt_sha256
            && ticket.issued_unix_seconds >= context.intent.issued_unix_seconds
            && ticket.expires_unix_seconds <= context.intent.deadline_unix_seconds,
        "consumed ticket differs from frozen attempt"
    );
    Ok(())
}

/// Persist a fresh ticket. The resident caller must already have admitted the campaign, checked
/// the safe desktop window, and bound `intent` and `slot` to its immutable schedule.
pub fn issue_launch_ticket(
    dir: OwnedFd,
    intent: &ResearchIntentV1,
    slot: &AttemptSlot,
    verb: SteamVerb,
    now: u64,
    lifetime_seconds: u64,
) -> anyhow::Result<ResearchLaunchTicketV1> {
    anyhow::ensure!(
        lifetime_seconds > 0 && lifetime_seconds <= MAX_TICKET_LIFETIME_SECONDS,
        "invalid launch ticket lifetime"
    );
    let binding = binding(intent, slot, verb)?;
    anyhow::ensure!(
        now >= intent.issued_unix_seconds && now < intent.deadline_unix_seconds,
        "intent is outside its authorized window"
    );
    let expires = now
        .checked_add(lifetime_seconds)
        .filter(|expiry| *expiry <= intent.deadline_unix_seconds)
        .ok_or_else(|| anyhow::anyhow!("ticket outlives campaign authorization"))?;
    let ticket = ResearchLaunchTicketV1 {
        schema_version: 1,
        ticket_id: random_ticket_id()?,
        uid: binding.uid,
        steam_app_id: binding.steam_app_id,
        game_build_id: binding.game_build_id,
        tool: binding.tool,
        steam_client_identity_sha256: binding.steam_client_identity_sha256,
        steam_process: binding.steam_process,
        boot_id: binding.boot_id,
        session_id: binding.session_id,
        verb: binding.verb,
        intent_sha256: binding.intent_sha256,
        attempt_sha256: binding.attempt_sha256,
        issued_unix_seconds: now,
        expires_unix_seconds: expires,
    };
    validate_ticket(&ticket, now)?;
    let dir = private_directory(dir, ticket.uid)?;
    let name = format!("ticket-{}.json", ticket.ticket_id);
    let bytes = serde_json::to_vec(&ticket)?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_TICKET_BYTES,
        "launch ticket exceeds size limit"
    );
    let tmp = format!(".{name}.tmp");
    super::atomic_recovery::publish_exclusive(&dir, &tmp, &name, &bytes)?;
    Ok(ticket)
}

/// Atomically claim a ticket for exactly one launch. The `used-*` marker is durable before this
/// returns, so concurrent or subsequent adapter processes cannot replay it.
pub fn consume_launch_ticket(
    dir: OwnedFd,
    ticket_id: &str,
    expected: &LaunchTicketBinding,
    now: u64,
) -> anyhow::Result<ResearchLaunchTicketV1> {
    anyhow::ensure!(digest_ok(ticket_id), "invalid launch ticket ID");
    let dir = private_directory(dir, expected.uid)?;
    let name = format!("ticket-{ticket_id}.json");
    let file = crate::syscall::openat_nofollow(dir.as_fd(), &name)?;
    let before = file.metadata()?;
    anyhow::ensure!(
        before.is_file()
            && before.uid() == expected.uid
            && before.nlink() == 1
            && before.mode() & 0o077 == 0
            && before.len() <= MAX_TICKET_BYTES,
        "untrusted launch ticket record"
    );
    let mut bytes = Vec::new();
    (&file).take(MAX_TICKET_BYTES + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    anyhow::ensure!(
        bytes.len() as u64 == before.len()
            && before.dev() == after.dev()
            && before.ino() == after.ino()
            && before.len() == after.len()
            && before.mtime() == after.mtime()
            && before.mtime_nsec() == after.mtime_nsec(),
        "launch ticket exceeds size limit"
    );
    let ticket: ResearchLaunchTicketV1 = serde_json::from_slice(&bytes)?;
    validate_ticket(&ticket, now)?;
    anyhow::ensure!(
        ticket.ticket_id == ticket_id,
        "launch ticket filename mismatch"
    );
    anyhow::ensure!(
        ticket.uid == expected.uid
            && ticket.steam_app_id == expected.steam_app_id
            && ticket.game_build_id == expected.game_build_id
            && ticket.tool == expected.tool
            && ticket.steam_client_identity_sha256 == expected.steam_client_identity_sha256
            && ticket.steam_process == expected.steam_process
            && ticket.boot_id == expected.boot_id
            && ticket.session_id == expected.session_id
            && ticket.verb == expected.verb
            && ticket.intent_sha256 == expected.intent_sha256
            && ticket.attempt_sha256 == expected.attempt_sha256,
        "launch ticket context mismatch"
    );

    let marker = format!("used-{ticket_id}");
    super::atomic_recovery::publish_exclusive(
        &dir,
        &format!(".claim-{ticket_id}.tmp"),
        &marker,
        stutter_core::hash::sha256_hex(&bytes).as_bytes(),
    )?;
    Ok(ticket)
}

/// Whether any dispatcher claim that is not a revocation exists in the attempt directory. An
/// unreadable or empty marker is ambiguous and is an error, never "no claim".
pub(crate) fn has_live_claim(dir: &File, uid: u32) -> anyhow::Result<bool> {
    let mut entries = 0usize;
    let mut live = false;
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        entries += 1;
        anyhow::ensure!(entries <= 64, "too many attempt entries");
        let name = entry?.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid attempt entry name"))?;
        if name.starts_with("used-") {
            let marker = super::report_store::read_private(dir, name, uid)?;
            anyhow::ensure!(!marker.is_empty(), "ambiguous empty ticket claim marker");
            if !REVOKED_MARKER.starts_with(&marker) {
                live = true;
            }
        }
    }
    Ok(live)
}

/// A ticket of a historical attempt as it stands: the exact ticket, whether it was claimed, and the claim marker it carries.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimEvidence {
    pub ticket_id: String,
    pub ticket_sha256: String,
    /// `None` for a ticket nobody claimed; otherwise the claim marker, which is the digest of exactly this ticket.
    pub claim_marker: Option<String>,
}

/// Read-only verification of every ticket an attempt directory holds, for historical evidence that must stay byte-identical (it
/// never revokes, claims or rewrites anything). The set must be exactly the tickets the verified context names for both verbs; each
/// ticket must bind to the frozen attempt; each claim must be the digest of its own ticket. An empty, foreign, ambiguous or
/// unexpected entry is an error, never a settled ticket. A claim that was already revoked is accepted only as the exact revocation.
pub(crate) fn verify_claims_readonly(
    dir: &File,
    uid: u32,
    context: &super::dispatch_context::DispatchContextV1,
) -> anyhow::Result<Vec<ClaimEvidence>> {
    use std::os::fd::AsRawFd;
    let mut expected: Vec<String> = context.tickets.values().cloned().collect();
    expected.sort_unstable();
    anyhow::ensure!(
        context.tickets.len() == 2
            && expected.iter().all(|id| digest_ok(id))
            && expected.windows(2).all(|pair| pair[0] != pair[1]),
        "the frozen context does not name both ticket identities"
    );
    let (mut tickets, mut claims, mut entries) = (Vec::new(), Vec::new(), 0usize);
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        entries += 1;
        anyhow::ensure!(entries <= 64, "too many attempt entries");
        let name = entry?.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid attempt entry name"))?
            .to_owned();
        if let Some(id) = name.strip_prefix("used-") {
            anyhow::ensure!(
                digest_ok(id) && expected.iter().any(|item| item == id),
                "unexpected ticket claim"
            );
            claims.push(id.to_owned());
        } else if let Some(id) = name
            .strip_prefix("ticket-")
            .and_then(|name| name.strip_suffix(".json"))
        {
            anyhow::ensure!(digest_ok(id), "invalid ticket entry");
            tickets.push(id.to_owned());
        }
    }
    tickets.sort_unstable();
    anyhow::ensure!(
        tickets == expected,
        "the attempt's ticket set is not the frozen one"
    );
    let mut evidence = Vec::new();
    for id in &expected {
        let ticket_bytes =
            super::report_store::read_private(dir, &format!("ticket-{id}.json"), uid)?;
        anyhow::ensure!(
            ticket_bytes.len() as u64 <= MAX_TICKET_BYTES,
            "oversized ticket"
        );
        let ticket: ResearchLaunchTicketV1 = serde_json::from_slice(&ticket_bytes)?;
        anyhow::ensure!(ticket.ticket_id == *id, "ticket identity mismatch");
        verify_consumed_binding(&ticket, context)?;
        let ticket_sha256 = stutter_core::hash::sha256_hex(&ticket_bytes);
        let claim_marker = if claims.contains(id) {
            let marker = super::report_store::read_private(dir, &format!("used-{id}"), uid)?;
            anyhow::ensure!(!marker.is_empty(), "ambiguous empty ticket claim marker");
            let text = String::from_utf8(marker)
                .map_err(|_| anyhow::anyhow!("a ticket claim marker is not text"))?;
            // Either the exact digest of this ticket (a real claim) or the exact revocation text: nothing else is a claim.
            anyhow::ensure!(
                text == ticket_sha256 || text.as_bytes() == REVOKED_MARKER,
                "a ticket claim marker is neither this ticket's digest nor its revocation"
            );
            Some(text)
        } else {
            None
        };
        evidence.push(ClaimEvidence {
            ticket_id: id.clone(),
            ticket_sha256,
            claim_marker,
        });
    }
    Ok(evidence)
}

/// Retire every ticket issued in an attempt, including tickets from a partially written arm.
/// A claim that won the atomic race is ambiguous: its process must be independently settled
/// before this attempt can be sealed, so this conservative path refuses it.
#[cfg(test)]
pub(super) fn retire_unclaimed_tickets(
    dir: OwnedFd,
    uid: u32,
    expected: &[String],
) -> anyhow::Result<()> {
    retire_tickets(dir, uid, expected, &mut |_, _| {
        anyhow::bail!("claimed ticket requires independent settlement")
    })
    .map(|_: Vec<()>| ())
}

/// Settle exact ticket identities. A claimed ticket is accepted only after the caller verifies
/// its frozen binding and independently proves both process and worker settlement. Returned
/// guards must remain alive until the attempt journal is durably sealed.
pub(super) fn retire_tickets<T>(
    dir: OwnedFd,
    uid: u32,
    expected: &[String],
    verify_claim: &mut dyn FnMut(&File, &ResearchLaunchTicketV1) -> anyhow::Result<T>,
) -> anyhow::Result<Vec<T>> {
    use std::os::fd::AsRawFd;
    let mut expected = expected.to_vec();
    expected.sort_unstable();
    anyhow::ensure!(
        !expected.is_empty()
            && expected.len() <= 2
            && expected.iter().all(|id| digest_ok(id))
            && expected.windows(2).all(|pair| pair[0] != pair[1]),
        "invalid expected ticket set"
    );
    let dir = private_directory(dir, uid)?;
    let mut tickets = Vec::new();
    let mut claims = Vec::new();
    let mut entries = 0usize;
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        entries += 1;
        anyhow::ensure!(entries <= 16, "too many attempt entries");
        let name = entry?.file_name();
        let name = name
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("invalid attempt entry name"))?;
        if let Some(id) = name.strip_prefix("used-") {
            anyhow::ensure!(
                digest_ok(id) && expected.iter().any(|item| item == id),
                "unexpected ticket claim"
            );
            claims.push(id.to_owned());
            anyhow::ensure!(claims.len() <= 2, "too many ticket claims");
            continue;
        }
        if let Some(id) = name
            .strip_prefix("ticket-")
            .and_then(|name| name.strip_suffix(".json"))
        {
            anyhow::ensure!(digest_ok(id), "invalid ticket entry");
            tickets.push(id.to_owned());
            anyhow::ensure!(tickets.len() <= 2, "too many attempt tickets");
        } else {
            anyhow::ensure!(!name.starts_with("ticket-"), "invalid ticket entry");
        }
    }
    tickets.sort_unstable();
    anyhow::ensure!(tickets == expected, "attempt ticket set changed");
    let mut guards = Vec::new();
    for id in &claims {
        let ticket_name = format!("ticket-{id}.json");
        let marker_name = format!("used-{id}");
        let ticket_bytes = super::report_store::read_private(&dir, &ticket_name, uid)?;
        let marker = super::report_store::read_private(&dir, &marker_name, uid)?;
        // A previous retirement (possibly torn by a crash) already blocked this ticket. A
        // non-empty prefix of the revocation text cannot be a dispatcher claim, whose marker is
        // a hex digest; an empty marker stays ambiguous and is refused below.
        if !marker.is_empty() && REVOKED_MARKER.starts_with(&marker) {
            continue;
        }
        anyhow::ensure!(
            ticket_bytes.len() as u64 <= MAX_TICKET_BYTES
                && marker == stutter_core::hash::sha256_hex(&ticket_bytes).as_bytes(),
            "ticket claim marker mismatch"
        );
        let ticket: ResearchLaunchTicketV1 = serde_json::from_slice(&ticket_bytes)?;
        anyhow::ensure!(
            ticket.schema_version == 1 && ticket.ticket_id == *id && ticket.uid == uid,
            "ticket claim identity mismatch"
        );
        guards.push(verify_claim(&dir, &ticket)?);
        anyhow::ensure!(
            super::report_store::read_private(&dir, &ticket_name, uid)? == ticket_bytes
                && super::report_store::read_private(&dir, &marker_name, uid)? == marker,
            "ticket claim changed during settlement verification"
        );
    }
    for id in tickets.into_iter().filter(|id| !claims.contains(id)) {
        // The dispatcher publishes the same marker name without replacing. A concurrent claim therefore either
        // loses to revocation or makes this operation fail without sealing the attempt. Only retirement writes
        // this temporary, so one left here was never published.
        let tmp = format!(".revoke-{id}.tmp");
        super::atomic_recovery::remove_uncommitted_replace_temp(&dir, &tmp, uid, 64)?;
        super::atomic_recovery::publish_exclusive(
            &dir,
            &tmp,
            &format!("used-{id}"),
            REVOKED_MARKER,
        )?;
    }
    dir.sync_all()?;
    Ok(guards)
}

#[cfg(test)]
#[path = "launch_ticket_tests.rs"]
mod tests;

/// What presenting an already consumed ticket again did.
pub(super) struct Replayed {
    pub refused_as_used: bool,
    pub entries_unchanged: bool,
}

/// Present a ticket of `attempt` that carries a claim marker to `consume_launch_ticket` once more, binding it exactly as
/// it says itself. `None` when no consumed ticket is there, or when the refusal was for another reason (an expired
/// ticket says nothing about single use). Only a ticket already claimed is ever presented, so nothing can be launched by
/// this.
pub(super) fn replay_consumed(attempt: &File, uid: u32, now: u64) -> Option<Replayed> {
    use std::os::fd::AsRawFd;
    let listing = || -> Option<std::collections::BTreeMap<String, Vec<u8>>> {
        std::fs::read_dir(format!("/proc/self/fd/{}", attempt.as_raw_fd()))
            .ok()?
            .map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name().into_string().ok()?;
                let bytes = if entry.file_type().ok()?.is_file() {
                    std::fs::read(entry.path()).ok()?
                } else {
                    Vec::new()
                };
                Some((name, bytes))
            })
            .collect()
    };
    let before = listing()?;
    let id = before
        .keys()
        .filter_map(|name| name.strip_prefix("used-"))
        .find(|id| before.contains_key(&format!("ticket-{id}.json")))?
        .to_owned();
    let ticket: ResearchLaunchTicketV1 =
        serde_json::from_slice(&before[&format!("ticket-{id}.json")]).ok()?;
    if ticket.uid != uid {
        return None;
    }
    let binding = LaunchTicketBinding {
        uid: ticket.uid,
        steam_app_id: ticket.steam_app_id,
        game_build_id: ticket.game_build_id,
        tool: ticket.tool.clone(),
        steam_client_identity_sha256: ticket.steam_client_identity_sha256.clone(),
        steam_process: ticket.steam_process.clone(),
        boot_id: ticket.boot_id.clone(),
        session_id: ticket.session_id.clone(),
        verb: ticket.verb,
        intent_sha256: ticket.intent_sha256.clone(),
        attempt_sha256: ticket.attempt_sha256.clone(),
    };
    let dir = OwnedFd::from(attempt.try_clone().ok()?);
    let refused_as_used = match consume_launch_ticket(dir, &id, &binding, now) {
        Ok(_) => false,
        Err(error) => {
            let used = error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists);
            if !used {
                return None;
            }
            true
        }
    };
    Some(Replayed {
        refused_as_used,
        entries_unchanged: listing().is_some_and(|after| after == before),
    })
}
