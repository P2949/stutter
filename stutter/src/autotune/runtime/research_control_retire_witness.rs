//! What a retirement must take afresh, not from cached coordinator flags (Audit 30 section 2). The controller's own memory that
//! "nothing is outstanding" is exactly what a crash or a missed event makes wrong, so the worker is asked again now, and a
//! campaign that ever launched has every attempt's launch request, claim, process tree and worker settlement re-proven by the same
//! independent witnesses recovery uses. A campaign with no dispatch record at all is a proven prelaunch terminal and owes nothing.
//! A campaign settled from an earlier boot carries its own sealed, chain-bound receipt instead, which retirement re-verifies.
use std::{fs::File, os::fd::AsFd};

use super::ResearchCoordinator;
use crate::autotune::research::{
    dispatch_context::read_context,
    recovery_gather::{Witnesses, gather},
    recovery_plan::AttemptState,
    user_launcher::launch_unit_name,
};

/// Every attempt directory of the campaign: the flat schedule's and each child study's.
fn attempt_dirs(campaign: &File) -> anyhow::Result<Vec<File>> {
    let mut found = Vec::new();
    let mut roots = Vec::new();
    match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "dispatch") {
        Ok(dir) => roots.push(File::from(dir)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies") {
        Ok(studies) => {
            let studies = File::from(studies);
            for entry in std::fs::read_dir(format!(
                "/proc/self/fd/{}",
                std::os::fd::AsRawFd::as_raw_fd(&studies)
            ))? {
                let name = entry?.file_name();
                let name = name
                    .to_str()
                    .ok_or_else(|| anyhow::anyhow!("a child study has an unreadable name"))?
                    .to_owned();
                let study = crate::syscall::openat_dir_nofollow(studies.as_fd(), &name)?;
                match crate::syscall::openat_dir_nofollow(study.as_fd(), "dispatch") {
                    Ok(dir) => roots.push(File::from(dir)),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    for root in roots {
        for entry in std::fs::read_dir(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(&root)
        ))? {
            let name = entry?.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("an attempt has an unreadable name"))?;
            found.push(File::from(crate::syscall::openat_dir_nofollow(
                root.as_fd(),
                name,
            )?));
            anyhow::ensure!(found.len() <= 4_096, "too many attempts to verify");
        }
    }
    Ok(found)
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

    fn verify_attempts_settled(&self) -> anyhow::Result<()> {
        let Some(campaign) = self.open_campaign_study_dir() else {
            // No study directory is only "nothing to settle" if the lease proves no launch was ever begun; otherwise the attempts
            // the campaign owes are unknown, and unknown is not settled.
            let lease = self
                .campaign_dir
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("no lease directory to derive the attempts from"))?;
            let found = crate::autotune::research::lease_inspect::inspect(
                lease,
                crate::syscall::geteuid(),
            )?;
            anyhow::ensure!(
                found.chain_valid && !found.ever_launched,
                "the campaign launched but its attempt records cannot be found"
            );
            return Ok(());
        };
        let attempts = attempt_dirs(&campaign)?;
        if attempts.is_empty() {
            return Ok(());
        }
        let factory = self.recovery_factory.as_ref().ok_or_else(|| {
            anyhow::anyhow!("no witnesses are configured to settle a launched campaign")
        })?;
        let uid = crate::syscall::geteuid();
        for attempt in attempts {
            let context = read_context(&attempt, uid)?;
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
