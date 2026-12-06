//! Historical, settlement-only handling of a campaign an earlier boot left in flight (Audit 30 section 1).
//!
//! A schema-1 lease (written before fault obligations existed) cannot be recovered by the current reader, and an unsealed attempt
//! from another boot is refused by the normal recovery decision, because in-flight timing and process identity are not comparable
//! across a reboot. Neither refusal means the campaign owns anything today. This module separates the two questions: what the
//! old boot recorded is validated against that boot's own identity (the original intent and facts digests, the raw header and
//! event chain, the launch records, the journal), and whether anything it started still exists is answered only by witnesses taken
//! now. It never resumes, replays, rewrites or deletes anything. A campaign settles only into a sealed receipt beside the study's
//! own records, bound to the exact original chain; every unknown or unreadable obligation keeps the fence and names what is missing.

use std::{
    fs::File,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

use serde::{Deserialize, Serialize};

use crate::autotune::research::{
    CampaignFacts, ResearchIntentV1, ResearchPhase,
    dispatch_context::{launch_marker_present, read_context},
    driver::build_schedule,
    launch_record::{read_launch_record_of_boot, request_settled},
    launch_ticket::{ClaimEvidence, verify_claims_readonly},
    lease::Event,
    recovery_gather::RecoveryWitnesses,
    recovery_plan::{AttemptState, Observations, RecoveryDecision, decide_historical, facts_from},
    report_store::{read_private, write_new},
    user_launcher::launch_unit_name,
};

/// The sealed receipt, beside the study's own campaign records.
pub const RECEIPT: &str = "historical-settlement-v2.json";
const MAX_EVENTS: usize = 4_096;

/// The header an earlier build wrote: no `fault_obligations`. A version this reader does not know is refused, never decoded as
/// the nearest one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyHeaderV1 {
    schema_version: u32,
    intent: ResearchIntentV1,
    intent_sha256: String,
    facts: CampaignFacts,
    facts_sha256: String,
    peer_pid: u32,
    peer_start_ticks: u64,
    admitted_unix_seconds: u64,
}

/// What the raw chain proved about the original campaign.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyChain {
    pub intent: ResearchIntentV1,
    pub header_sha256: String,
    pub chain_head_sha256: String,
    pub events: u32,
    pub final_phase: ResearchPhase,
    pub launched: bool,
}

fn schema_of(bytes: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()?
        .get("schema_version")?
        .as_u64()
}

/// Whether the lease header is the schema-1 record this route exists for. A current (schema 2) or unknown header is not.
pub fn is_legacy(lease_dir: &File, uid: u32) -> bool {
    read_private(lease_dir, "intent.json", uid)
        .ok()
        .and_then(|bytes| schema_of(&bytes))
        == Some(1)
}

/// Verify the original campaign from its own bytes: the admission, both digests, the gapless hash chain and every transition.
/// Nothing in the directory but the header and its events is accepted.
pub fn verify_legacy_chain(lease_dir: &File, uid: u32) -> anyhow::Result<LegacyChain> {
    let bytes = read_private(lease_dir, "intent.json", uid)?;
    anyhow::ensure!(schema_of(&bytes) == Some(1), "UnknownCampaignHeaderVersion");
    let header: LegacyHeaderV1 = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(header.schema_version == 1, "UnknownCampaignHeaderVersion");
    let (intent, facts) = (&header.intent, &header.facts);
    let mut canonical = facts.clone();
    canonical.tools.sort_by_key(|tool| tool.source);
    anyhow::ensure!(
        header.intent_sha256 == intent.digest()?
            && header.facts_sha256
                == stutter_core::hash::sha256_hex(&serde_json::to_vec(&canonical)?)
            && *facts == canonical
            && header.peer_pid != 0
            && header.peer_start_ticks != 0
            && header.admitted_unix_seconds >= intent.issued_unix_seconds
            && header.admitted_unix_seconds < intent.deadline_unix_seconds,
        "the historical header is not what it claims to be"
    );
    facts.validate(intent)?;
    let header_sha256 = stutter_core::hash::sha256_hex(&bytes);
    let mut names = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", lease_dir.as_raw_fd()))? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("a campaign entry has an unreadable name"))?;
        anyhow::ensure!(names.len() <= MAX_EVENTS, "too many campaign entries");
        names.insert(name);
    }
    anyhow::ensure!(
        names.remove("intent.json"),
        "the campaign header is missing"
    );
    let (mut previous, mut phase) = (header_sha256.clone(), ResearchPhase::Requested);
    let (mut last, mut sequence, mut launched) = (header.admitted_unix_seconds, 0u32, false);
    while !names.is_empty() {
        sequence += 1;
        anyhow::ensure!(
            sequence as usize <= crate::autotune::research::lease::event_limit(intent),
            "too many campaign events"
        );
        let name = format!("event-{sequence:04}.json");
        anyhow::ensure!(
            names.remove(&name),
            "an unknown or out-of-order campaign entry"
        );
        let bytes = read_private(lease_dir, &name, uid)?;
        let event: Event = serde_json::from_slice(&bytes)?;
        anyhow::ensure!(
            event.sequence == sequence
                && event.previous_sha256 == previous
                && event.semantically_valid(phase, last, intent.deadline_unix_seconds, None),
            "the campaign event chain does not hold"
        );
        phase = event.to;
        launched |= event.to == ResearchPhase::Launching;
        last = event.at_unix_seconds;
        previous = stutter_core::hash::sha256_hex(&bytes);
    }
    Ok(LegacyChain {
        intent: header.intent,
        header_sha256,
        chain_head_sha256: previous,
        events: sequence,
        final_phase: phase,
        launched,
    })
}

/// What the receipt says was found, each as observed now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSettlementV1 {
    pub schema_version: u32,
    /// Always `historical_abort`: the attempt is closed without a result and the campaign is never resumed.
    pub kind: String,
    pub intent_sha256: String,
    pub header_sha256: String,
    pub chain_head_sha256: String,
    pub chain_events: u32,
    pub chain_final_phase: ResearchPhase,
    pub original_boot_id: String,
    pub settled_boot_id: String,
    pub unit_name: String,
    pub invocation_id: Option<String>,
    pub attempt_dir: String,
    pub tickets_claimed: bool,
    /// Every ticket of the attempt exactly as read, with the claim marker it carries: re-derived from the original bytes on every
    /// verification, so a changed, deleted or substituted ticket or claim is caught.
    pub claims: Vec<ClaimEvidence>,
    /// Every file of the attempt directory with its digest: the exact population the settlement was judged on.
    pub population: Vec<(String, String)>,
    /// Every other try of the campaign, by directory name: each was sealed in the journal and its dispatch context is its own.
    pub reconciled: Vec<String>,
    pub decision: String,
    pub settled_unix_seconds: u64,
}

/// The binding every re-run must reproduce; the observation times and boots are the first settlement's own.
fn same_binding(a: &HistoricalSettlementV1, b: &HistoricalSettlementV1) -> bool {
    (
        &a.kind,
        &a.intent_sha256,
        &a.header_sha256,
        &a.chain_head_sha256,
        a.chain_events,
        a.chain_final_phase,
        &a.original_boot_id,
        &a.unit_name,
        &a.invocation_id,
        &a.attempt_dir,
    ) == (
        &b.kind,
        &b.intent_sha256,
        &b.header_sha256,
        &b.chain_head_sha256,
        b.chain_events,
        b.chain_final_phase,
        &b.original_boot_id,
        &b.unit_name,
        &b.invocation_id,
        &b.attempt_dir,
    ) && (
        a.tickets_claimed,
        &a.claims,
        &a.population,
        &a.decision,
        &a.reconciled,
    ) == (
        b.tickets_claimed,
        &b.claims,
        &b.population,
        &b.decision,
        &b.reconciled,
    )
}

/// Every file of an attempt directory with its digest, sorted: the population a settlement is judged on. Bounded, private, plain
/// files only; anything else in it is an error.
fn attempt_population(attempt: &File, uid: u32) -> anyhow::Result<Vec<(String, String)>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", attempt.as_raw_fd()))? {
        anyhow::ensure!(out.len() < 64, "too many attempt entries");
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("an attempt entry has an unreadable name"))?;
        let bytes = read_private(attempt, &name, uid)?;
        out.push((name, stutter_core::hash::sha256_hex(&bytes)));
    }
    out.sort();
    Ok(out)
}

/// The study's campaign directory for this intent, with the study root re-identified exactly as the lease names it.
fn open_study_campaign(
    study_dir: &Path,
    intent: &ResearchIntentV1,
    uid: u32,
) -> anyhow::Result<File> {
    let expected = intent
        .study_root
        .ok_or_else(|| anyhow::anyhow!("the historical campaign names no study root"))?;
    let root = File::from(crate::syscall::open_dir_no_symlinks(study_dir)?);
    let meta = root.metadata()?;
    anyhow::ensure!(
        meta.is_dir()
            && meta.uid() == uid
            && meta.mode() & 0o077 == 0
            && meta.dev() == expected.device
            && meta.ino() == expected.inode,
        "the study root is not the one the campaign named"
    );
    let digest = intent.digest()?;
    let campaign = File::from(crate::syscall::openat_dir_nofollow(
        root.as_fd(),
        digest
            .get(..16)
            .ok_or_else(|| anyhow::anyhow!("invalid digest"))?,
    )?);
    let meta = campaign.metadata()?;
    anyhow::ensure!(
        meta.uid() == uid && meta.mode() & 0o077 == 0,
        "untrusted study campaign"
    );
    let study_intent: ResearchIntentV1 =
        serde_json::from_slice(&read_private(&campaign, "intent.json", uid)?)?;
    anyhow::ensure!(
        study_intent.digest()? == digest,
        "the study intent differs from the lease"
    );
    Ok(campaign)
}

/// Read a sealed receipt, if one exists. It must be private, ours and a known version.
pub fn read_receipt(campaign: &File, uid: u32) -> anyhow::Result<Option<HistoricalSettlementV1>> {
    match read_private(campaign, RECEIPT, uid) {
        Ok(bytes) => {
            let receipt: HistoricalSettlementV1 = serde_json::from_slice(&bytes)?;
            anyhow::ensure!(
                receipt.schema_version == 2 && receipt.kind == "historical_abort",
                "an unknown settlement receipt"
            );
            Ok(Some(receipt))
        }
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// A settings snapshot or marker that survives means a profile edit was never put back. Reading is all this does: a historical
/// settlement restores nothing, so a surviving edit keeps the fence for the normal restoration to deal with.
fn profile_edits_pending(study: &Path, intent: &ResearchIntentV1) -> bool {
    use crate::autotune::research::{
        profile_applier::pending_edit, session_host::arm_prefix_paths,
    };
    intent
        .tools
        .iter()
        .any(|tool| pending_edit(&arm_prefix_paths(study, tool.source).2))
}

/// Settle the interrupted historical campaign at `lease_dir` against the witnesses of now. The caller holds the controller's own
/// directory ownership. Returns the sealed receipt, or an error naming the first thing that could not be proved.
pub fn settle(
    lease_dir: &File,
    study_dir: &Path,
    uid: u32,
    witnesses: RecoveryWitnesses,
    now: u64,
) -> anyhow::Result<HistoricalSettlementV1> {
    let chain = verify_legacy_chain(lease_dir, uid)?;
    anyhow::ensure!(
        chain.launched
            && !matches!(
                chain.final_phase,
                ResearchPhase::Completed | ResearchPhase::Blocked | ResearchPhase::Aborted
            ),
        "UnsafeToResume: not an interrupted launched campaign"
    );
    let intent = &chain.intent;
    let boot = crate::telemetry::identity::read_boot_id()?;
    // Same boot is the normal route's: its own process and unit identities are comparable there and must not be bypassed.
    anyhow::ensure!(
        boot != intent.boot_id,
        "UnsafeToResume: the original boot is still running; normal recovery applies"
    );
    let campaign = open_study_campaign(study_dir, intent, uid)?;
    let sub = |name: &str| -> anyhow::Result<File> {
        let dir = File::from(crate::syscall::openat_dir_nofollow(campaign.as_fd(), name)?);
        let meta = dir.metadata()?;
        anyhow::ensure!(
            meta.uid() == uid && meta.mode() & 0o077 == 0,
            "untrusted study directory"
        );
        Ok(dir)
    };
    let (journal_dir, dispatch, evidence) = (sub("journal")?, sub("dispatch")?, sub("evidence")?);
    anyhow::ensure!(
        std::fs::read_dir(format!("/proc/self/fd/{}", evidence.as_raw_fd()))?
            .next()
            .is_none(),
        "UnsafeToResume: the interrupted campaign left evidence that needs its own verification"
    );
    // A campaign with child studies is outside this route: the original schema-1 runs were flat.
    match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies") {
        Ok(_) => anyhow::bail!(
            "UnsafeToResume: a historical campaign with child studies needs its own settlement"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let schedule = build_schedule(intent)?;
    let (_journal, adopted) = crate::autotune::research::ResearchJournal::open_for_recovery(
        journal_dir.into(),
        uid,
        schedule,
    )?;
    let slot = adopted.ok_or_else(|| anyhow::anyhow!("UnsafeToResume: no unsealed attempt"))?;
    let attempt_name = slot.dir_name();
    let reconciled = reconcile_other_tries(&_journal, &dispatch, &attempt_name, intent, uid)?;
    let attempt = File::from(crate::syscall::openat_dir_nofollow(
        dispatch.as_fd(),
        &attempt_name,
    )?);
    let digest = intent.digest()?;
    let context = read_context(&attempt, uid)?;
    anyhow::ensure!(
        context.slot == slot && context.intent.digest()? == digest,
        "UnsafeToResume: the dispatch context differs from the frozen attempt"
    );
    let unit = launch_unit_name(&digest, slot.index, slot.attempt)?;
    // The records are validated against the boot that wrote them.
    let record = read_launch_record_of_boot(&attempt, uid, &intent.boot_id)?;
    anyhow::ensure!(
        record.unit_name.as_deref().is_none_or(|name| name == unit),
        "UnsafeToResume: the launch record names a different unit"
    );
    let marker = launch_marker_present(&attempt, uid)?;
    let claims = verify_claims_readonly(&attempt, uid, &context)?;
    let population = attempt_population(&attempt, uid)?;
    let ticket_claimed = claims
        .iter()
        .any(|claim| claim.claim_marker.as_deref() == Some(claim.ticket_sha256.as_str()));
    let launch_requested = record.sent || marker || ticket_claimed;
    let RecoveryWitnesses {
        mut unit_state,
        mut unit_invocation,
        mut process_tree_settled,
        mut outstanding_worker_tokens,
        mut transactions_restored,
        claim_verifier: _,
    } = witnesses;
    let launch_request_settled = if marker && !record.sent {
        None
    } else {
        let named = record.unit_name.as_deref().filter(|_| record.sent);
        let current = named.and_then(|name| unit_state(name).ok());
        let invocation = match (named, current) {
            (Some(name), Some(crate::autotune::research::launch_txn::UnitState::Finished)) => {
                unit_invocation(name).ok().flatten()
            }
            _ => None,
        };
        Some(request_settled(&record, current, invocation.as_deref()))
    };
    let observations = Observations {
        attempt: AttemptState::StartedUnsealed,
        // The boot differs, proven above; what an earlier boot started cannot be running in this one, and the facts that remain
        // (unit, process tree, worker, restoration) are asked of the present host below.
        same_boot: false,
        launch_requested,
        ticket_claimed,
        launch_request_settled,
        process_tree_settled: process_tree_settled(&attempt, &context).ok(),
        outstanding_worker_tokens: outstanding_worker_tokens().ok(),
        transactions_restored: transactions_restored().ok(),
    };
    match decide_historical(&facts_from(&observations)) {
        RecoveryDecision::RetireAndSealFailed(code) => {
            anyhow::ensure!(
                !profile_edits_pending(study_dir, intent),
                "UnsafeToResume: a profile edit was never put back"
            );
            let receipt = HistoricalSettlementV1 {
                schema_version: 2,
                kind: "historical_abort".into(),
                intent_sha256: digest,
                header_sha256: chain.header_sha256.clone(),
                chain_head_sha256: chain.chain_head_sha256.clone(),
                chain_events: chain.events,
                chain_final_phase: chain.final_phase,
                original_boot_id: intent.boot_id.clone(),
                settled_boot_id: boot,
                unit_name: unit,
                invocation_id: record.invocation_id,
                attempt_dir: attempt_name,
                tickets_claimed: ticket_claimed,
                claims,
                population,
                reconciled,
                decision: code.to_owned(),
                settled_unix_seconds: now,
            };
            seal(&campaign, uid, receipt)
        }
        RecoveryDecision::ResumeAtBoundary => {
            anyhow::bail!("UnsafeToResume: an unsealed attempt has no resumable boundary")
        }
        RecoveryDecision::UnsafeToResume(reason) => anyhow::bail!("UnsafeToResume: {reason}"),
    }
}

/// Every started try of the campaign must be accounted for: the one adopted as unsealed is settled by the witnesses, and every
/// other directory in the dispatch root must be a try the journal sealed, with a dispatch context that is that try's own. A
/// stray, unsealed or foreign try is not something this settlement can speak for.
fn reconcile_other_tries(
    journal: &crate::autotune::research::ResearchJournal,
    dispatch: &File,
    adopted: &str,
    intent: &ResearchIntentV1,
    uid: u32,
) -> anyhow::Result<Vec<String>> {
    let sealed: std::collections::BTreeMap<String, _> = journal
        .sealed_tries_of_recovery()?
        .into_iter()
        .map(|slot| (slot.dir_name(), slot))
        .collect();
    let digest = intent.digest()?;
    let mut others = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dispatch.as_raw_fd()))? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("a dispatch entry has an unreadable name"))?;
        anyhow::ensure!(others.len() < 64, "too many tries to reconcile");
        if name == adopted {
            continue;
        }
        let slot = sealed.get(&name).ok_or_else(|| {
            anyhow::anyhow!("UnsafeToResume: try {name} is neither the adopted one nor sealed")
        })?;
        let dir = File::from(crate::syscall::openat_dir_nofollow(
            dispatch.as_fd(),
            &name,
        )?);
        let context = read_context(&dir, uid)?;
        anyhow::ensure!(
            context.slot == *slot && context.intent.digest()? == digest,
            "UnsafeToResume: sealed try {name} has a dispatch context that is not its own"
        );
        others.push(name);
    }
    others.sort_unstable();
    Ok(others)
}

/// Write the receipt once. An existing one must carry the same binding; a different one is a conflict and nothing is replaced.
fn seal(
    campaign: &File,
    uid: u32,
    receipt: HistoricalSettlementV1,
) -> anyhow::Result<HistoricalSettlementV1> {
    let bytes = serde_json::to_vec(&receipt)?;
    match write_new(campaign, RECEIPT, &bytes) {
        Ok(()) => Ok(receipt),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            let first = read_receipt(campaign, uid)?
                .ok_or_else(|| anyhow::anyhow!("the settlement receipt vanished"))?;
            anyhow::ensure!(
                same_binding(&first, &receipt),
                "SettlementReceiptConflictsWithTheFirstSettlement"
            );
            Ok(first)
        }
        Err(error) => Err(error),
    }
}

/// Re-verify an existing receipt against the original chain without any witness: it must be the one sealed for exactly this
/// header and chain head. Retirement relies on this, never on the receipt's own say-so.
pub fn verify_receipt(
    lease_dir: &File,
    study_dir: &Path,
    uid: u32,
) -> anyhow::Result<(LegacyChain, HistoricalSettlementV1)> {
    let chain = verify_legacy_chain(lease_dir, uid)?;
    let campaign = open_study_campaign(study_dir, &chain.intent, uid)?;
    let receipt = read_receipt(&campaign, uid)?
        .ok_or_else(|| anyhow::anyhow!("no historical settlement receipt"))?;
    anyhow::ensure!(
        receipt.intent_sha256 == chain.intent.digest()?
            && receipt.header_sha256 == chain.header_sha256
            && receipt.chain_head_sha256 == chain.chain_head_sha256
            && receipt.chain_events == chain.events
            && receipt.chain_final_phase == chain.final_phase
            && receipt.original_boot_id == chain.intent.boot_id
            && receipt.settled_boot_id != receipt.original_boot_id,
        "the settlement receipt is not for this campaign chain"
    );
    // The evidence the settlement was judged on must still be exactly what it was: nothing changed, deleted or substituted.
    let dispatch = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        "dispatch",
    )?);
    let attempt = File::from(crate::syscall::openat_dir_nofollow(
        dispatch.as_fd(),
        &receipt.attempt_dir,
    )?);
    let context = read_context(&attempt, uid)?;
    anyhow::ensure!(
        context.intent.digest()? == receipt.intent_sha256
            && verify_claims_readonly(&attempt, uid, &context)? == receipt.claims
            && attempt_population(&attempt, uid)? == receipt.population,
        "the evidence the settlement was judged on has changed"
    );
    Ok((chain, receipt))
}

/// Whether any process of the user's that looks like a game, Wine or Proton is running now, by the same names and tests the live
/// admission uses, except that a Steam client (logged in or not) is not a game. An unreadable `/proc` is unknown, never clear.
fn host_has_game_now(proc_root: &Path, uid: u32) -> anyhow::Result<bool> {
    use crate::autotune::research::steam_port::{BUSY_COMMS, looks_like_foreign_game};
    let mut scanned = 0usize;
    for entry in std::fs::read_dir(proc_root)? {
        let name = entry?.file_name();
        let Some(name) = name
            .to_str()
            .filter(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
        else {
            continue;
        };
        scanned += 1;
        anyhow::ensure!(scanned <= 65_536, "too many processes to scan");
        let path = proc_root.join(name);
        let comm = match std::fs::read(path.join("comm")) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let comm = String::from_utf8_lossy(&comm);
        let comm = comm.trim();
        // A name longer than a user process can set is a kernel thread.
        if comm.len() > 15 || matches!(comm, "steam" | "steamwebhelper") {
            continue;
        }
        if BUSY_COMMS.contains(&comm) || looks_like_foreign_game(&path, uid) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The process-tree witness for an attempt an earlier boot started. The old boot's dispatcher records are checked for what they
/// are (this boot's records, bound to the frozen tickets) but their process identities are not compared with anything: they
/// are boot-relative, so no process of this boot can be them. What can still exist is asked of the present host: no game is
/// sighted, nothing carries the study prefix, and nothing looks like a game, Wine or Proton. Anything unreadable is an error.
pub(crate) fn historical_process_tree_settled(
    dir: &File,
    context: &crate::autotune::research::dispatch_context::DispatchContextV1,
    proc_root: &Path,
    facts: &mut dyn crate::autotune::research::native_source::GameFacts,
) -> anyhow::Result<bool> {
    use crate::autotune::research::{
        dispatch_context::DispatcherStartV1, launch_ticket::SteamVerb, native_source::Sighting,
    };
    let uid = context.intent.uid;
    for verb in [SteamVerb::WaitForExitAndRun, SteamVerb::Run] {
        let name = format!("dispatcher-{}.json", verb.as_steam_argument());
        match read_private(dir, &name, uid) {
            Ok(bytes) => {
                let record: DispatcherStartV1 = serde_json::from_slice(&bytes)?;
                anyhow::ensure!(
                    record.schema_version == 1
                        && record.verb == verb
                        && record.uid == uid
                        && record.boot_id == context.intent.boot_id
                        && context.tickets.get(verb.as_steam_argument()) == Some(&record.ticket_id),
                    "a dispatcher record is not the frozen attempt's"
                );
            }
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    if facts.sight()? != Sighting::None {
        return Ok(false);
    }
    let window = crate::autotune::research::owned_domain::window_start_unix(dir)?;
    if !crate::autotune::research::owned_domain::observe_domain(
        proc_root,
        uid,
        &context.spec.study_compat_data,
        std::process::id(),
        window,
    )?
    .is_clear()
    {
        return Ok(false);
    }
    Ok(!host_has_game_now(proc_root, uid)?)
}

#[cfg(test)]
#[path = "historical_tests.rs"]
pub(crate) mod tests;
