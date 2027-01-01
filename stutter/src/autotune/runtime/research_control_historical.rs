//! The coordinator's side of a historical settlement (Audit 30 section 1): what a sealed receipt or a still-unproved obligation
//! means for admission, status and retirement. The campaign itself is never resumed; a receipt only lets it be retired.
use super::{ResearchCoordinator, TerminalCampaign};
use crate::autotune::{
    research::ResearchPhase,
    runtime::research_recovery::{HistoricalPending, RecoveredCampaign},
};

/// How long to wait before asking the witnesses again. Every one of them can become available without anyone touching the
/// campaign (a Steam client starting, the worker answering), so the question is repeated, slowly, a finite number of times.
const RETRY_AFTER_SECONDS: u64 = 300;
/// The longest pause between looks.
const MAX_RETRY_SECONDS: u64 = 6 * 3600;
/// The total looks a transient failure is allowed in this process (Audit 32 section 2): counted across every failure, so a
/// failure that keeps changing cannot reset it. Past it the fence is persistent until the controller restarts.
const TRANSIENT_ALLOWANCE: u32 = 8;

impl ResearchCoordinator {
    /// Take a historical outcome out of a recovery result. A sealed receipt makes the campaign a terminal, retirable record; an
    /// unproved obligation keeps the fence, records the first thing missing and schedules another look. Any other result is
    /// handed back for the normal handling, unchanged.
    pub(super) fn absorb_historical(&mut self, result: &anyhow::Result<RecoveredCampaign>) -> bool {
        match result {
            Err(error) if error.downcast_ref::<HistoricalPending>().is_some() => {
                let persistent = error
                    .downcast_ref::<HistoricalPending>()
                    .is_some_and(|pending| pending.persistent);
                let detail = error.to_string();
                log::warn!("{detail}");
                self.recovery_attempted = false;
                self.terminal_probe_attempted = false;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                // A contradiction is fenced for good at once; a transient failure spends one look of the finite allowance.
                let looks = if persistent {
                    self.historical_transient_looks
                } else {
                    self.historical_transient_looks.saturating_add(1)
                };
                self.historical_transient_looks = looks;
                self.historical_pending = Some(if persistent {
                    (u64::MAX, format!("persistent: {detail}"))
                } else if looks >= TRANSIENT_ALLOWANCE {
                    (
                        u64::MAX,
                        format!("persistent after {looks} transient attempts: {detail}"),
                    )
                } else {
                    let pause = (RETRY_AFTER_SECONDS << (looks - 1).min(6)).min(MAX_RETRY_SECONDS);
                    (now + pause, detail)
                });
                true
            }
            Ok(RecoveredCampaign {
                ended_now: false,
                historical: Some(receipt),
                study_dir,
                ..
            }) if *study_dir == self.study_dir => {
                let receipt = receipt.clone();
                self.submitted = true;
                self.storage_blocker = None;
                self.historical_transient_looks = 0;
                self.historical_pending = None;
                self.terminal = Some(TerminalCampaign {
                    // The lease still reads `launching`: it is never rewritten. The campaign ended without a result.
                    phase: ResearchPhase::Blocked,
                    intent_sha256: receipt.intent_sha256.clone(),
                    code: "HistoricalSettled",
                    report_persisted: None,
                    finalization_verified: None,
                    primary_cause: Some("InterruptedHistoricalAttempt"),
                });
                self.terminal_recheck_pending = false;
                self.historical = Some(receipt);
                self.settle_confinement();
                true
            }
            _ => false,
        }
    }

    /// The unproved obligation that is keeping a historical campaign fenced, for status.
    pub(super) fn historical_detail(&self) -> Option<&str> {
        self.historical_pending
            .as_ref()
            .map(|(_, detail)| detail.as_str())
    }
}
