//! What a dedicated slot's own launch tree proves (Audit 32 section 4): the replay never trusts a terminal record's account. The
//! tree under `dedicated-slots/<case>.launch` holds the slot's child intent (re-derived here from the parent, never read as
//! given), its journal and dispatch (charged through the same `AttemptTiming` accounting as a study), and, for an executed
//! cancellation, the sealed report and the cancellation record the terminal record's digest names. A record that claims less
//! than its own sources show, or an executed claim without them, is refused.
use std::{fs::File, os::fd::AsFd};

use super::{DIR, SlotBudget, SlotRecordV1, budget_of};
use crate::autotune::research::{
    ResearchIntentV1, campaign_budget,
    fault_matrix::{
        ObligationV1,
        records::{
            CANCEL_BOUND_SECONDS, FOCUS_INTERRUPTION_FILE, LAUNCH_CANCELLATION_FILE,
            UNRESOLVED_OWNERSHIP_FILE,
        },
    },
    report_store::read_private,
};

/// The cancellation record an executed slot leaves beside its sealed report.
pub(crate) const CANCELLATION_RECORD: &str = "dedicated-cancellation/v1";
/// What a slot's launch tree may hold, and nothing else: its own files and the fault probes its driver writes itself.
const LAUNCH_ENTRIES: [&str; 9] = [
    "intent.json",
    "journal",
    "dispatch",
    "evidence",
    "report.json",
    "cancellation.json",
    LAUNCH_CANCELLATION_FILE,
    UNRESOLVED_OWNERSHIP_FILE,
    FOCUS_INTERRUPTION_FILE,
];

pub(crate) fn launch_dir_name(case_id: &str) -> String {
    format!("{case_id}.launch")
}

/// The slot's own child intent: the campaign's first authorized arm launched once, supervised and non-measuring, with no
/// action or factor, bounded by the slot's reservation and bound to the case.
pub(crate) fn slot_intent(
    parent: &ResearchIntentV1,
    case: &str,
    budget: SlotBudget,
) -> anyhow::Result<ResearchIntentV1> {
    let tool = parent
        .tools
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no authorized native arm"))?;
    let active = u32::try_from(budget.active_seconds)?;
    anyhow::ensure!(active > 0, "the slot reserved no active time");
    let mut intent = parent.clone();
    // One supervised, non-measuring native launch of that arm: the initialization schedule, not a comparison.
    intent.prefix_init_arms = vec![tool.source];
    intent.tools = vec![tool];
    intent.factors.clear();
    intent.actions.clear();
    intent.native_values.clear();
    intent.max_attempts = 1;
    intent.max_owned_pressure_seconds_per_study = 0;
    intent.max_active_seconds = active;
    intent.max_attempt_seconds = parent.max_attempt_seconds.min(active);
    intent.max_evidence_bytes = budget.evidence_bytes;
    intent.long_attempt_seconds = None;
    intent.long_work_unit = None;
    intent.confirmation_rule = None;
    intent.treatment = None;
    intent.initialization = true;
    intent.diagnosis_cases = false;
    intent.compile_case = None;
    intent.child_study_sha256 = Some(stutter_core::hash::sha256_hex(
        format!("{}:{case}", parent.digest()?).as_bytes(),
    ));
    intent.validate()?;
    Ok(intent)
}

/// The derived intent of the parent's reserved dedicated slot `case`, or `None` when its plan reserves no such slot: what a
/// launch tree's own intent must equal for its records to be this campaign's (fault assembly and its final verification).
pub(crate) fn slot_study(parent: &ResearchIntentV1, case: &str) -> Option<ResearchIntentV1> {
    let plan = super::ObligationPlanV1::for_intent(parent).ok()?;
    let slot = plan.obligations.iter().find(|slot| {
        slot.case_id == case && slot.disposition == super::ObligationDisposition::DedicatedLongSlot
    })?;
    slot_intent(parent, case, budget_of(slot)).ok()
}

pub(super) fn open_launch(campaign: &File, case_id: &str) -> anyhow::Result<Option<File>> {
    let slots = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match crate::syscall::openat_dir_nofollow(slots.as_fd(), &launch_dir_name(case_id)) {
        Ok(dir) => Ok(Some(File::from(dir))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn names_of(dir: &File) -> anyhow::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(dir)
    ))? {
        names.push(entry?.file_name().to_string_lossy().into_owned());
        anyhow::ensure!(names.len() <= 64, "too many entries");
    }
    Ok(names)
}

/// Every dedicated slot that created its launch tree, with that tree and the slot's intent re-derived from the parent and
/// required equal to the one on disk: the population recovery settles and retirement re-proves, alongside the studies. A tree
/// for no reserved slot, a private-mode violation or a foreign intent is never skipped.
pub(crate) fn launched(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<Vec<(String, File, ResearchIntentV1)>> {
    use std::os::unix::fs::MetadataExt;
    let slots = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let plan = super::ObligationPlanV1::for_intent(parent)?;
    let mut found = Vec::new();
    for name in names_of(&slots)? {
        let Some(case) = name.strip_suffix(".launch") else {
            continue;
        };
        let slot = plan
            .obligations
            .iter()
            .find(|slot| {
                slot.case_id == case
                    && slot.disposition == super::ObligationDisposition::DedicatedLongSlot
            })
            .ok_or_else(|| {
                anyhow::anyhow!("UnsafeToResume: a launch tree for no reserved dedicated slot")
            })?;
        let launch = File::from(crate::syscall::openat_dir_nofollow(slots.as_fd(), &name)?);
        let meta = launch.metadata()?;
        anyhow::ensure!(
            meta.uid() == uid && meta.mode() & 0o077 == 0,
            "untrusted dedicated slot directory"
        );
        let intent = slot_intent(parent, case, budget_of(slot))?;
        anyhow::ensure!(
            read_private(&launch, "intent.json", uid)? == serde_json::to_vec(&intent)?,
            "UnsafeToResume: a dedicated slot intent is not derived from the campaign's"
        );
        found.push((case.to_owned(), launch, intent));
    }
    Ok(found)
}

/// Whether an executed slot's receipt says what its driver's own sources say (Audit 34 section 3E), not only what its digests
/// bind: its journal sealed exactly one try, cancelled, and holds no other; the driver's probe of that cancellation names that
/// try and its launch request, the same attested process (pid and start ticks), and a measured settlement no longer than the
/// receipt's; and the sealed report is the slot's one sealed attempt. A receipt whose digests were recomputed over a different
/// process or outcome is contradicted here.
fn joined_to_the_driver(
    launch: &File,
    uid: u32,
    intent: &ResearchIntentV1,
    receipt: &serde_json::Value,
    probe: &serde_json::Value,
    report: &[u8],
) -> anyhow::Result<bool> {
    use crate::autotune::research::{AttemptOutcome, ResearchJournal, driver::build_schedule};
    let journal = File::from(crate::syscall::openat_dir_nofollow(
        launch.as_fd(),
        "journal",
    )?);
    let (journal, adopted) =
        ResearchJournal::open_for_recovery(journal.into(), uid, build_schedule(intent)?)?;
    let records = journal.verify()?;
    let [record] = records.as_slice() else {
        return Ok(false);
    };
    if adopted.is_some()
        || !matches!(&record.outcome, AttemptOutcome::Failed { code } if code == "Cancelled")
    {
        return Ok(false);
    }
    let slot = &record.slot;
    let attempt = File::from(crate::syscall::openat_dir_nofollow(
        File::from(crate::syscall::openat_dir_nofollow(
            launch.as_fd(),
            "dispatch",
        )?)
        .as_fd(),
        &slot.dir_name(),
    )?);
    let request = read_private(&attempt, "launch-requested", uid)?;
    let planned = &probe["planned"];
    let target = &probe["target"];
    let report: crate::autotune::research::report::ResearchReportV1 =
        serde_json::from_slice(report)?;
    Ok(planned["slot_index"] == slot.index
        && planned["try"] == slot.attempt
        && planned["context_sha256"] == slot.context_sha256.as_str()
        && probe["code"] == "Cancelled"
        && probe["settled"] == true
        && probe["launch_request_sha256"] == stutter_core::hash::sha256_hex(&request).as_str()
        && target["pid"].as_u64().is_some_and(|pid| pid > 1)
        && target["pid"] == receipt["pid"]
        && target["start_ticks"]
            .as_u64()
            .is_some_and(|ticks| ticks > 0)
        && target["start_ticks"] == receipt["start_ticks"]
        && probe["elapsed_seconds"]
            .as_u64()
            .zip(receipt["settle_seconds"].as_u64())
            .is_some_and(|(measured, claimed)| measured <= claimed.saturating_add(1))
        && report.attempts_sealed == 1
        && report.attempts_completed == 0
        && report.intent_sha256 == intent.digest()?)
}

/// The first thing the slot's own sources contradict in its terminal record, or `None` when they bear it out.
pub(super) fn launch_problem(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    slot: &ObligationV1,
    record: &SlotRecordV1,
    started_unix: Option<u64>,
) -> anyhow::Result<Option<String>> {
    let case = slot.case_id.as_str();
    let problem = |what: &str| Ok(Some(format!("{what}:{case}")));
    let Some(launch) = open_launch(campaign, case)? else {
        // Without a launch tree nothing was launched: a failure before the launch stands on its own record, an execution does not.
        // A failure that charges evidence bytes had a tree holding at least its intent (every launched outcome charges what its
        // tree measured, or the whole reservation), so its absence now is evidence removed, not a prelaunch failure (Audit 36
        // section 9.4).
        return if record.outcome == "executed"
            || (record.outcome == "failed" && record.spent.evidence_bytes > 0)
        {
            problem("DedicatedSlotEvidenceMissing")
        } else {
            Ok(None)
        };
    };
    if record.outcome == "blocked" {
        return problem("DedicatedSlotStartUnbound");
    }
    if record.code == super::PRELAUNCH_CODE {
        // Recovery found only the empty directories created before the slot's intent (Audit 34 section 3D): that, charged in
        // full, is all such a tree may be.
        let mut prelaunch = record.outcome == "failed";
        for name in names_of(&launch)? {
            prelaunch &= ["journal", "dispatch", "evidence"].contains(&name.as_str())
                && names_of(&File::from(crate::syscall::openat_dir_nofollow(
                    launch.as_fd(),
                    &name,
                )?))?
                .is_empty();
        }
        return if prelaunch && record.spent.evidence_bytes >= campaign_budget::tree_bytes(&launch)?
        {
            Ok(None)
        } else {
            problem("DedicatedSlotPrelaunchContradicted")
        };
    }
    if names_of(&launch)?
        .iter()
        .any(|name| !LAUNCH_ENTRIES.contains(&name.as_str()))
    {
        return problem("DedicatedSlotLaunchUnexpected");
    }
    let budget = budget_of(slot);
    let intent = slot_intent(parent, case, budget)?;
    if read_private(&launch, "intent.json", uid)? != serde_json::to_vec(&intent)? {
        return problem("DedicatedSlotIntentForeign");
    }
    // What is on disk and what the slot's journal and dispatch timing charge: a record may not claim less.
    if record.spent.evidence_bytes < campaign_budget::tree_bytes(&launch)? {
        return problem("DedicatedSlotSpendUnderstated");
    }
    let (seconds, tries) = campaign_budget::launch_charge(&launch, uid, parent, &intent)?;
    if tries > 1 {
        return problem("DedicatedSlotRetried");
    }
    if record
        .spent
        .active_seconds
        .saturating_add(record.spent.settlement_seconds)
        < seconds
    {
        return problem("DedicatedSlotSpendUnderstated");
    }
    if record.outcome != "executed" {
        return Ok(None);
    }
    let bytes = read_private(&launch, "cancellation.json", uid)?;
    if Some(stutter_core::hash::sha256_hex(&bytes)) != record.evidence_sha256 {
        return problem("DedicatedSlotEvidenceUnbound");
    }
    let cancellation: serde_json::Value = serde_json::from_slice(&bytes)?;
    let number = |key: &str| cancellation[key].as_u64();
    let report = read_private(&launch, "report.json", uid)?;
    let (Some(started), Some(asked), Some(settled)) = (
        number("started_at"),
        number("cancel_asked_at"),
        number("settled_at"),
    ) else {
        return problem("DedicatedSlotEvidenceUnbound");
    };
    let bound = cancellation["record"] == CANCELLATION_RECORD
        && cancellation["case_id"] == case
        && cancellation["intent_sha256"] == intent.digest()?.as_str()
        && cancellation["report_sha256"] == stutter_core::hash::sha256_hex(&report).as_str()
        && number("bound_seconds") == Some(CANCEL_BOUND_SECONDS)
        && number("settle_seconds") == Some(settled.saturating_sub(asked));
    // The driver's own observation of the cancellation it settled, beside the slot's record.
    let probe: serde_json::Value =
        serde_json::from_slice(&read_private(&launch, LAUNCH_CANCELLATION_FILE, uid)?)?;
    if !bound || probe["outcome"] != "passed" {
        return problem("DedicatedSlotEvidenceUnbound");
    }
    if !joined_to_the_driver(
        &launch,
        uid,
        &intent,
        &cancellation,
        &probe["detail"],
        &report,
    )? {
        return problem("DedicatedSlotEvidenceContradicted");
    }
    // Its own times: started no earlier than its durable started record, cancelled within its reservation, settled within
    // the bound, and never charged less than that.
    let ordered = started_unix.is_some_and(|first| first <= started)
        && started <= asked
        && asked <= settled
        && asked - started <= budget.active_seconds
        && settled - asked <= CANCEL_BOUND_SECONDS;
    if !ordered {
        return problem("DedicatedSlotTimingContradicted");
    }
    if record.spent.active_seconds < asked - started
        || record.spent.settlement_seconds < settled - asked
    {
        return problem("DedicatedSlotSpendUnderstated");
    }
    Ok(None)
}
