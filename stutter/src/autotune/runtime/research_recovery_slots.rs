//! Recovery of the dedicated slots a restart interrupted (Audit 32 section 4, Audit 34 section 3D). The population is not the
//! launch trees that happen to exist but the campaign's reserved slots reconciled both ways with their started records, terminal
//! records and trees (`dedicated_slots::population`): a slot started before its tree existed is a proven prelaunch interruption,
//! one with its tree is settled exactly as a child study is (its journal reopened for recovery, the adopted try retired only when
//! every independent witness agrees, never relaunched), and anything contradictory stays fenced. Every try a slot's journal
//! holds, sealed or recovered, is then re-proven settled by the same witnesses retirement uses: a sealed journal alone is not
//! that proof. Nothing is restored before this has happened.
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
    dispatch_context::DispatchContextV1,
    driver::{Driver, build_schedule},
    fault_matrix::dedicated_slots::{SlotState, population, seal_recovered},
    lease_inspect::historical::started_population,
    recovery_gather::{Witnesses, gather},
    recovery_plan::AttemptState,
    user_launcher::launch_unit_name,
};

/// Settle every started dedicated slot of the campaign. Returns whether any slot's journal holds an attempt.
pub(in crate::autotune::runtime) fn recover_slots(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    factory: &RecoveryFactory,
    same_boot: bool,
    now: u64,
) -> anyhow::Result<bool> {
    let mut any = false;
    for (case, state) in population(campaign, uid, parent)? {
        match state {
            SlotState::NotStarted => {}
            // Already recorded: its journal may hold no unsealed try, and what it holds is re-proven settled.
            SlotState::Recorded { launch } => {
                if let Some((launch, intent)) = launch {
                    any |= settle_tree(&launch, &intent, uid, factory, same_boot, now, false)?;
                }
            }
            SlotState::Prelaunch { tree_bytes } => {
                seal_recovered(campaign, uid, parent, &case, tree_bytes, false)?;
            }
            SlotState::Interrupted { launch, intent } => {
                any |= settle_tree(&launch, &intent, uid, factory, same_boot, now, true)?;
                seal_recovered(campaign, uid, parent, &case, tree_bytes(&launch)?, true)?;
            }
        }
    }
    Ok(any)
}

fn open_private(launch: &File, uid: u32, sub: &str) -> anyhow::Result<File> {
    let dir = File::from(crate::syscall::openat_dir_nofollow(launch.as_fd(), sub)?);
    let meta = dir.metadata()?;
    anyhow::ensure!(
        meta.uid() == uid && meta.mode() & 0o077 == 0,
        "untrusted dedicated slot directory"
    );
    Ok(dir)
}

/// Settle one slot's launch tree through its own journal and driver, then re-prove every try it started. `interrupted`: the
/// slot has no terminal record, so an unsealed try may be adopted; a recorded slot holding one is contradictory.
fn settle_tree(
    launch: &File,
    intent: &ResearchIntentV1,
    uid: u32,
    factory: &RecoveryFactory,
    same_boot: bool,
    now: u64,
    interrupted: bool,
) -> anyhow::Result<bool> {
    let (journal_dir, dispatch, evidence) = (
        open_private(launch, uid, "journal")?,
        open_private(launch, uid, "dispatch")?,
        open_private(launch, uid, "evidence")?,
    );
    let schedule = build_schedule(intent)?;
    let len = schedule.len();
    let (journal, adopted) = ResearchJournal::open_for_recovery(journal_dir.into(), uid, schedule)?;
    anyhow::ensure!(
        interrupted || adopted.is_none(),
        "UnsafeToResume: a recorded dedicated slot holds an unsealed try"
    );
    let witnesses = factory(intent)?;
    let mut driver = Driver::new(journal, intent.clone(), dispatch, evidence, len);
    if let Some(slot) = adopted {
        driver.recover_interrupted(slot, same_boot, witnesses, now)?;
    }
    // The slot's journal is released before it is reread and its tree measured.
    drop(driver);
    let (journal, adopted) = ResearchJournal::open_for_recovery(
        open_private(launch, uid, "journal")?.into(),
        uid,
        build_schedule(intent)?,
    )?;
    anyhow::ensure!(
        adopted.is_none(),
        "UnsafeToResume: a dedicated slot try is still unsealed after recovery"
    );
    let dispatch = open_private(launch, uid, "dispatch")?;
    let tries = started_population(&journal, None, Some(&dispatch), intent, uid)?;
    for started in &tries {
        prove_try_settled(&started.dir, &started.context, uid, factory)?;
    }
    Ok(!tries.is_empty())
}

/// One started try's launch, claim, process tree and worker settlement, re-proven now by the independent witnesses (Audit 30
/// section 2): what recovery of a sealed slot and retirement both require, never taken from a journal's account.
pub(in crate::autotune::runtime) fn prove_try_settled(
    attempt: &File,
    context: &DispatchContextV1,
    uid: u32,
    factory: &RecoveryFactory,
) -> anyhow::Result<()> {
    let mut witnesses = factory(&context.intent)?;
    let unit = launch_unit_name(
        &context.intent.digest()?,
        context.slot.index,
        context.slot.attempt,
    )?;
    let observed = gather(
        attempt,
        uid,
        AttemptState::StartedUnsealed,
        true,
        &unit,
        Witnesses {
            unit_state: &mut *witnesses.unit_state,
            unit_invocation: &mut *witnesses.unit_invocation,
            process_tree_settled: &mut || (witnesses.process_tree_settled)(attempt, context),
            outstanding_worker_tokens: &mut *witnesses.outstanding_worker_tokens,
            transactions_restored: &mut *witnesses.transactions_restored,
        },
    )?;
    anyhow::ensure!(
        observed.settled_for_completion(),
        "an attempt's launch, claim, process tree or worker is not settled"
    );
    Ok(())
}

/// A campaign whose lease never recorded a launch must not hold a dedicated slot that journalled one, nor one whose records
/// contradict each other.
pub(super) fn verify_no_slot_attempts(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<()> {
    for (_, state) in population(campaign, uid, parent)? {
        let launch = match &state {
            SlotState::Interrupted { launch, .. } => launch,
            SlotState::Recorded {
                launch: Some((launch, _)),
            } => launch,
            _ => continue,
        };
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
