//! The recovery job's historical branch (Audit 30 section 1): a schema-1 campaign an earlier boot left in flight is settled from
//! the records it wrote and the witnesses of now, or stays fenced with the first thing that could not be proved.
use std::{fs::File, os::fd::AsFd};

use super::{RecoveredCampaign, RecoveryJob};
use crate::autotune::research::lease_inspect::historical;

/// A historical settlement that could not yet be proved. The campaign stays fenced and the reason names the first thing missing.
/// `persistent` is the settlement's own typed verdict (Audit 32 section 2): the records contradict themselves or have a shape the
/// route does not settle, so no later look can change it. Anything else (a locked directory, a silent witness, an unavailable
/// export) may change without anyone touching the campaign.
#[derive(Debug)]
pub(in crate::autotune::runtime) struct HistoricalPending {
    pub(in crate::autotune::runtime) reason: String,
    pub(in crate::autotune::runtime) persistent: bool,
}

impl std::fmt::Display for HistoricalPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "historical settlement pending: {}", self.reason)
    }
}

impl std::error::Error for HistoricalPending {}

impl HistoricalPending {
    fn of(error: anyhow::Error) -> anyhow::Error {
        anyhow::Error::new(Self {
            persistent: historical::is_contradiction(&error),
            reason: format!("{error:#}"),
        })
    }
}

impl RecoveryJob {
    /// Settle a schema-1 campaign an earlier boot left in flight, from the records it wrote and the witnesses of now. Nothing is
    /// resumed, replayed, rewritten or deleted; the only write is the sealed receipt beside the study's own records.
    pub(super) fn run_historical(
        self,
        dir: std::os::fd::OwnedFd,
    ) -> anyhow::Result<RecoveredCampaign> {
        let pending = HistoricalPending::of;
        let uid = crate::syscall::geteuid();
        let lease = File::from(dir);
        // Held for the whole settlement: a live owner of this directory would make every observation below stale.
        if !crate::syscall::flock_exclusive_nonblocking(lease.as_fd()) {
            return Err(pending(anyhow::anyhow!(
                "the campaign directory is locked by a live owner"
            )));
        }
        let study = self
            .study_dir
            .clone()
            .ok_or_else(|| pending(anyhow::anyhow!("no study directory is configured")))?;
        let factory = self.historical.as_ref().ok_or_else(|| {
            pending(anyhow::anyhow!(
                "no historical settlement witnesses are configured"
            ))
        })?;
        let chain = historical::verify_legacy_chain(&lease, uid).map_err(pending)?;
        let witnesses = factory(&chain.intent).map_err(pending)?;
        let receipt =
            historical::settle(&lease, &study, uid, witnesses, self.now).map_err(pending)?;
        Ok(RecoveredCampaign {
            ended_now: false,
            facts: None,
            lease: None,
            historical: Some(receipt),
            study_dir: self.study_dir,
            terminal_code: Some("HistoricalSettled"),
        })
    }
}
