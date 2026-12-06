//! The coordinator's side of a historical settlement (Audit 30 section 1): what a sealed receipt or a still-unproved obligation
//! means for admission, status and retirement. The campaign itself is never resumed; a receipt only lets it be retired.
use super::{ResearchCoordinator, TerminalCampaign};
use crate::autotune::{
    research::ResearchPhase,
    runtime::research_recovery::{HistoricalPending, RecoveredCampaign},
};

/// How long to wait before asking the witnesses again. Every one of them can become available without anyone touching the
/// campaign (a Steam client starting, the worker answering), so the question is repeated, slowly, rather than never.
const RETRY_AFTER_SECONDS: u64 = 300;
/// The longest pause between looks, and how many identical failures in a row make one persistent.
const MAX_RETRY_SECONDS: u64 = 6 * 3600;
const PERSISTENT_AFTER: u32 = 5;

impl ResearchCoordinator {
    /// Take a historical outcome out of a recovery result. A sealed receipt makes the campaign a terminal, retirable record; an
    /// unproved obligation keeps the fence, records the first thing missing and schedules another look. Any other result is
    /// handed back for the normal handling, unchanged.
    pub(super) fn absorb_historical(&mut self, result: &anyhow::Result<RecoveredCampaign>) -> bool {
        match result {
            Err(error) if error.downcast_ref::<HistoricalPending>().is_some() => {
                let contradiction = error
                    .downcast_ref::<HistoricalPending>()
                    .is_some_and(HistoricalPending::is_contradiction);
                let detail = error.to_string();
                log::warn!("{detail}");
                self.recovery_attempted = false;
                self.terminal_probe_attempted = false;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                // The same failure again and again is a persistent one: the pause doubles up to a ceiling and status says so,
                // while a failure that changes (a witness came back, the next one is missing) starts the schedule over.
                let streak = match &self.historical_streak {
                    Some((last, count)) if *last == detail => count.saturating_add(1),
                    _ => 1,
                };
                // The records contradicting themselves cannot be cured by waiting: persistent now, not after five looks.
                let streak = if contradiction {
                    streak.max(PERSISTENT_AFTER)
                } else {
                    streak
                };
                self.historical_streak = Some((detail.clone(), streak));
                let pause = (RETRY_AFTER_SECONDS << (streak - 1).min(6)).min(MAX_RETRY_SECONDS);
                let detail = if streak >= PERSISTENT_AFTER {
                    format!("persistent after {streak} identical attempts: {detail}")
                } else {
                    detail
                };
                self.historical_pending = Some((now + pause, detail));
                true
            }
            Ok(RecoveredCampaign {
                historical: Some(receipt),
                study_dir,
                ..
            }) if *study_dir == self.study_dir => {
                let receipt = receipt.clone();
                self.submitted = true;
                self.storage_blocker = None;
                self.historical_streak = None;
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
