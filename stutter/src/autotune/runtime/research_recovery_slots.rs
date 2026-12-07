//! Recovery of the dedicated slots a restart interrupted (Audit 32 section 4). A slot's launch tree has a study's layout and its
//! own derived intent, so it is settled exactly as a child study is: its journal reopened for recovery, the adopted try retired
//! only when every independent witness agrees, never relaunched. The slot then ends in its terminal record as interrupted,
//! charged its whole reserved time, so the campaign's replay accounts for it. Nothing is restored before this has happened.
use std::{
    fs::File,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
};

use super::RecoveryFactory;
use crate::autotune::research::{
    ResearchIntentV1, ResearchJournal,
    campaign_budget::tree_bytes,
    driver::{Driver, build_schedule},
    fault_matrix::dedicated_slots::{proof::launched, seal_recovered},
};

/// Settle every launched dedicated slot of the campaign. Returns whether any slot had a launch tree.
pub(in crate::autotune::runtime) fn recover_slots(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    factory: &RecoveryFactory,
    same_boot: bool,
    now: u64,
) -> anyhow::Result<bool> {
    let slots = launched(campaign, uid, parent)?;
    let any = !slots.is_empty();
    for (case, launch, intent) in slots {
        let open = |sub: &str| -> anyhow::Result<File> {
            let dir = File::from(crate::syscall::openat_dir_nofollow(launch.as_fd(), sub)?);
            let meta = dir.metadata()?;
            anyhow::ensure!(
                meta.uid() == uid && meta.mode() & 0o077 == 0,
                "untrusted dedicated slot directory"
            );
            Ok(dir)
        };
        let (journal_dir, dispatch, evidence) =
            (open("journal")?, open("dispatch")?, open("evidence")?);
        let schedule = build_schedule(&intent)?;
        let len = schedule.len();
        let (journal, adopted) =
            ResearchJournal::open_for_recovery(journal_dir.into(), uid, schedule)?;
        let witnesses = factory(&intent)?;
        let mut driver = Driver::new(journal, intent, dispatch, evidence, len);
        if let Some(slot) = adopted {
            driver.recover_interrupted(slot, same_boot, witnesses, now)?;
        }
        // The slot's journal is released before its tree is measured and its record written.
        drop(driver);
        seal_recovered(campaign, uid, parent, &case, tree_bytes(&launch)?)?;
    }
    Ok(any)
}

/// A campaign whose lease never recorded a launch must not hold a dedicated slot that journalled one.
pub(super) fn verify_no_slot_attempts(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<()> {
    for (_, launch, _) in launched(campaign, uid, parent)? {
        let journal = File::from(crate::syscall::openat_dir_nofollow(
            launch.as_fd(),
            "journal",
        )?);
        anyhow::ensure!(
            std::fs::read_dir(format!("/proc/self/fd/{}", journal.as_raw_fd()))?
                .next()
                .is_none(),
            "UnsafeToResume: dedicated slot records require settlement verification"
        );
    }
    Ok(())
}
