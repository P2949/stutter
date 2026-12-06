//! The recovery job's historical branch (Audit 30 section 1): a schema-1 campaign an earlier boot left in flight is settled from
//! the records it wrote and the witnesses of now, or stays fenced with the first thing that could not be proved.
use std::{fs::File, os::fd::AsFd};

use super::{RecoveredCampaign, RecoveryJob};
use crate::autotune::research::lease_inspect::historical;

/// A historical settlement that could not yet be proved. The campaign stays fenced and the reason names the first thing missing;
/// the coordinator asks again later, because every witness it needs can become available without anyone touching the campaign.
#[derive(Debug)]
pub(in crate::autotune::runtime) struct HistoricalPending(pub(in crate::autotune::runtime) String);

impl std::fmt::Display for HistoricalPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "historical settlement pending: {}", self.0)
    }
}

impl std::error::Error for HistoricalPending {}

/// The failures that are the records contradicting themselves, not a witness that has not answered yet: asking again can only give the
/// same answer, so these are persistent from the first time. Everything else (a locked directory, a missing or silent witness, an
/// unreadable file) may change without anyone touching the campaign and is retried on the usual schedule.
const CONTRADICTIONS: [&str; 7] = [
    "UnknownCampaignHeaderVersion",
    "neither the adopted one nor sealed",
    "not its own",
    "differs from the frozen attempt",
    "child studies",
    "neither this ticket",
    "ticket set is not the frozen one",
];

impl HistoricalPending {
    pub(in crate::autotune::runtime) fn is_contradiction(&self) -> bool {
        CONTRADICTIONS.iter().any(|text| self.0.contains(text))
    }
}

impl RecoveryJob {
    /// Settle a schema-1 campaign an earlier boot left in flight, from the records it wrote and the witnesses of now. Nothing is
    /// resumed, replayed, rewritten or deleted; the only write is the sealed receipt beside the study's own records.
    pub(super) fn run_historical(
        self,
        dir: std::os::fd::OwnedFd,
    ) -> anyhow::Result<RecoveredCampaign> {
        let pending =
            |error: anyhow::Error| anyhow::Error::new(HistoricalPending(format!("{error:#}")));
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
            facts: None,
            lease: None,
            historical: Some(receipt),
            study_dir: self.study_dir,
            terminal_code: Some("HistoricalSettled"),
        })
    }
}
