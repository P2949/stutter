//! What a retirement must take afresh, not from cached coordinator flags (Audit 30 section 2). The controller's own memory that
//! "nothing is outstanding" is exactly what a crash or a missed event makes wrong, so the worker is asked again now, and a
//! campaign that ever launched has every attempt's launch request, claim, process tree and worker settlement re-proven by the same
//! independent witnesses recovery uses. A campaign with no dispatch record at all is a proven prelaunch terminal and owes nothing.
//! A campaign settled from an earlier boot carries its own sealed, chain-bound receipt instead, which retirement re-verifies.
use std::{fs::File, os::fd::AsFd};

use super::ResearchCoordinator;
use crate::autotune::research::{
    lease_inspect::historical::{StartedTry, started_population},
    recovery_gather::{Witnesses, gather},
    recovery_plan::AttemptState,
    user_launcher::launch_unit_name,
};

/// Every started try of the campaign (Audit 32 section 3), by the same reconciliation a historical settlement uses: for the flat
/// study and each child study, the journal reopened for recovery names the started tries, and the dispatch root must hold exactly
/// those, each with its own context and verified tickets and claims. A study with no journal may have no dispatch records. The
/// flag says whether any journal was found, since only a journal can say that nothing started.
pub(super) fn started_tries(campaign: &File, uid: u32) -> anyhow::Result<(Vec<StartedTry>, bool)> {
    let open = |dir: &File, name: &str| -> anyhow::Result<Option<File>> {
        match crate::syscall::openat_dir_nofollow(dir.as_fd(), name) {
            Ok(found) => Ok(Some(File::from(found))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    };
    let mut units = vec![campaign.try_clone()?];
    if let Some(studies) = open(campaign, "studies")? {
        for entry in std::fs::read_dir(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(&studies)
        ))? {
            let name = entry?.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("a child study has an unreadable name"))?;
            units.push(File::from(crate::syscall::openat_dir_nofollow(
                studies.as_fd(),
                name,
            )?));
            anyhow::ensure!(units.len() <= 4_096, "too many studies to verify");
        }
    }
    // Each dedicated slot that launched has its own journal and dispatch under its launch tree, re-proven like a study's.
    if open(
        campaign,
        crate::autotune::research::fault_matrix::dedicated_slots::DIR,
    )?
    .is_some()
    {
        let parent: crate::autotune::research::ResearchIntentV1 = serde_json::from_slice(
            &crate::autotune::research::report_store::read_private(campaign, "intent.json", uid)?,
        )?;
        let slots = crate::autotune::research::fault_matrix::dedicated_slots::proof::launched(
            campaign, uid, &parent,
        )?;
        units.extend(slots.into_iter().map(|(_, launch, _)| launch));
    }
    let (mut found, mut journaled) = (Vec::new(), false);
    for unit in units {
        let dispatch = open(&unit, "dispatch")?;
        let Some(journal_dir) = open(&unit, "journal")? else {
            if let Some(dispatch) = &dispatch {
                anyhow::ensure!(
                    std::fs::read_dir(format!(
                        "/proc/self/fd/{}",
                        std::os::fd::AsRawFd::as_raw_fd(dispatch)
                    ))?
                    .next()
                    .is_none(),
                    "a study has dispatch records but no journal to account for them"
                );
            }
            continue;
        };
        journaled = true;
        let intent: crate::autotune::research::ResearchIntentV1 = serde_json::from_slice(
            &crate::autotune::research::report_store::read_private(&unit, "intent.json", uid)?,
        )?;
        let (journal, adopted) = crate::autotune::research::ResearchJournal::open_for_recovery(
            journal_dir.into(),
            uid,
            crate::autotune::research::driver::build_schedule(&intent)?,
        )?;
        found.extend(started_population(
            &journal,
            adopted.as_ref(),
            dispatch.as_ref(),
            &intent,
            uid,
        )?);
    }
    Ok((found, journaled))
}

impl ResearchCoordinator {
    /// The worker's outstanding token count, read now.
    fn fresh_worker_tokens(&self) -> anyhow::Result<usize> {
        if let Some(witness) = &self.retire_tokens {
            return witness();
        }
        let socket = self
            .settlement_socket
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no privileged worker socket is configured"))?;
        crate::daemon::privilege::UnixSocketPrivilegedActionService::new(socket)
            .outstanding_tokens()
    }

    /// Re-prove, now, that the campaign owes the host nothing. The error is the status code to answer with.
    pub(super) fn retirement_witnesses(&self) -> Result<(), &'static str> {
        match self.fresh_worker_tokens() {
            Ok(0) => {}
            Ok(_) => return Err("CampaignHoldsResources"),
            Err(error) => {
                log::warn!("retirement could not read the worker: {error:#}");
                return Err("WorkerWitnessUnavailable");
            }
        }
        // The sealed receipt of a historical settlement is re-verified against its chain by the retirement itself.
        if self.historical.is_some() {
            return Ok(());
        }
        self.verify_attempts_settled().map_err(|error| {
            log::warn!("retirement could not re-prove the attempts settled: {error:#}");
            "CampaignHoldsResources"
        })
    }

    /// No started try is only "nothing to settle" if the lease's own intact chain proves no launch was ever begun; otherwise the
    /// attempts the campaign owes are unknown, and unknown is not settled.
    fn lease_never_launched(&self) -> anyhow::Result<()> {
        let lease = self
            .campaign_dir
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("no lease directory to derive the attempts from"))?;
        let found =
            crate::autotune::research::lease_inspect::inspect(lease, crate::syscall::geteuid())?;
        anyhow::ensure!(
            found.chain_valid && !found.ever_launched,
            "the campaign launched but its attempt records cannot be found"
        );
        Ok(())
    }

    fn verify_attempts_settled(&self) -> anyhow::Result<()> {
        let Some(campaign) = self.open_campaign_study_dir() else {
            return self.lease_never_launched();
        };
        let uid = crate::syscall::geteuid();
        let (attempts, journaled) = started_tries(&campaign, uid)?;
        if attempts.is_empty() {
            // An empty population is only authoritative from a journal; without one, only the lease can say nothing started.
            return if journaled {
                Ok(())
            } else {
                self.lease_never_launched()
            };
        }
        let factory = self.recovery_factory.as_ref().ok_or_else(|| {
            anyhow::anyhow!("no witnesses are configured to settle a launched campaign")
        })?;
        for StartedTry {
            dir: attempt,
            context,
            ..
        } in attempts
        {
            let mut witnesses = factory(&context.intent)?;
            let unit = launch_unit_name(
                &context.intent.digest()?,
                context.slot.index,
                context.slot.attempt,
            )?;
            let observed = gather(
                &attempt,
                uid,
                AttemptState::StartedUnsealed,
                true,
                &unit,
                Witnesses {
                    unit_state: &mut *witnesses.unit_state,
                    unit_invocation: &mut *witnesses.unit_invocation,
                    process_tree_settled: &mut || {
                        (witnesses.process_tree_settled)(&attempt, &context)
                    },
                    outstanding_worker_tokens: &mut *witnesses.outstanding_worker_tokens,
                    transactions_restored: &mut *witnesses.transactions_restored,
                },
            )?;
            anyhow::ensure!(
                observed.settled_for_completion(),
                "an attempt's launch, claim, process tree or worker is not settled"
            );
            if let Some(study) = self.study_dir.as_deref() {
                for tool in &context.intent.tools {
                    anyhow::ensure!(
                        !crate::autotune::research::profile_applier::pending_edit(
                            &crate::autotune::research::session_host::arm_prefix_paths(
                                study,
                                tool.source
                            )
                            .2
                        ),
                        "a graphics profile edit was never put back"
                    );
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
impl ResearchCoordinator {
    pub(super) fn set_retire_token_witness(
        &mut self,
        witness: Option<Box<dyn Fn() -> anyhow::Result<usize> + Send>>,
    ) {
        self.retire_tokens = witness;
    }
}
