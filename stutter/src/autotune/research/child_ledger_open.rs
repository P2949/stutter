//! Opening and reading the child-study ledger of a campaign: the read-only views over a verified ledger.

use std::{collections::BTreeMap, fs::File};

use super::*;

pub(crate) fn open_ledger(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
    create: bool,
) -> anyhow::Result<ChildLedger> {
    use std::os::fd::AsFd;
    if create {
        match crate::syscall::mkdir_private_at(campaign.as_fd(), "child-studies") {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let dir = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        "child-studies",
    )?);
    let obligations = super::super::fault_matrix::ObligationPlanV1::for_intent(intent)?;
    let expected = serde_json::to_vec(&obligations)?;
    match crate::syscall::openat_nofollow(dir.as_fd(), FAULT_OBLIGATIONS_FILE) {
        Ok(_) => anyhow::ensure!(
            read_private(&dir, FAULT_OBLIGATIONS_FILE, uid)? == expected,
            "frozen fault obligation ledger differs from admitted campaign"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            write_new(&dir, FAULT_OBLIGATIONS_FILE, &expected)?;
        }
        Err(error) => return Err(error.into()),
    }
    ChildLedger::open_with_limit(
        dir,
        uid,
        super::super::child_study::plan(intent)?,
        Some(obligations.scientific_attempt_limit(intent)),
    )
}

/// Open (creating it if needed) the campaign's child-study ledger over its frozen funnel plan.
pub fn open_for_campaign(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<ChildLedger> {
    open_ledger(campaign, uid, intent, true)
}

/// At campaign end: every planned child study that the flat schedule did not execute is decided
/// and recorded (restart-safe; already-recorded decisions are kept).
pub fn settle_unexecuted(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<()> {
    let mut ledger = open_ledger(campaign, uid, intent, true)?;
    ledger.next_runnable(intent.max_attempts, &unexecutable_reason)?;
    Ok(())
}

/// Read-only: the rule each qualified pilot froze, by the pilot's study digest (none without a ledger).
pub fn read_rules(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, FrozenConfirmationRule>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.rules),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}

/// The per-study counts asserted by the ledger, to be checked against child journals.
pub(crate) fn read_attempt_counts(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, u32>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.attempts),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}

/// Read-only: the plan with whatever has been decided. A campaign without a ledger reports every
/// study undecided.
pub fn read_dispositions(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<Vec<Disposition>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.dispositions()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(ChildLedger::undecided(super::super::child_study::plan(
                intent,
            )?))
        }
        Err(error) => Err(error),
    }
}

/// The need each recorded budget deferral stated (none without a ledger).
pub(in crate::autotune::research) fn read_recorded_needs(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, u32>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.recorded_needs),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}

/// Attempts each recorded study consumed (none without a ledger).
pub(in crate::autotune::research) fn read_attempts(
    campaign: &File,
    uid: u32,
    intent: &super::super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, u32>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.attempts),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}
