//! Explicit retirement of a settled terminal campaign (Audit 29 section 2).
use super::{ResearchCoordinator, TerminalCampaign, campaign_storage_blocker, response};
use crate::autotune::research::{ResearchPhase, lease_inspect::campaign_retire};

impl ResearchCoordinator {
    /// Keep the settled terminal campaign aside so the single active location is free again. It never starts, resumes or
    /// re-runs anything and grants no authority: a new campaign still needs its own separately authorized intent, and the retired
    /// intent can never be admitted again. The recorded verdict is preserved untouched; a partial or blocked outcome retires
    /// without being turned into a pass.
    pub(super) fn retire(&mut self) -> String {
        if self.active.is_some() {
            return response("blocked", "CampaignActive");
        }
        let Some(TerminalCampaign {
            phase,
            finalization_verified,
            ..
        }) = self.terminal.as_ref()
        else {
            return response("denied", "NoCampaign");
        };
        if let Some(code) = self.storage_blocker {
            return response("blocked", code);
        }
        // Settled means every verification this controller owes the campaign has finished and none failed.
        let settled = !self.terminal_recheck_pending
            && *finalization_verified != Some(false)
            && (*phase != ResearchPhase::Completed || *finalization_verified == Some(true));
        if !settled {
            return response("blocked", "FinalizationPending");
        }
        if self.mutable_action_present
            || self.launch_unresolved
            || self.recovery_pending
            || !self.driver_is_quiescent()
        {
            return response("blocked", "CampaignHoldsResources");
        }
        let (Some(dir), Some(uid)) = (
            self.campaign_dir.clone(),
            self.facts.as_ref().map(|facts| facts.uid),
        ) else {
            return response("blocked", "BlockedResearchStorage");
        };
        let kept = match campaign_retire::retire_settled(&dir, uid) {
            Ok(kept) => kept,
            Err(error) => {
                log::warn!("campaign retirement refused: {error:#}");
                return response("blocked", "RetirementRefused");
            }
        };
        // Only after the keep and the release are durable does the in-memory submission state reset.
        self.terminal = None;
        self.terminal_recheck_pending = false;
        self.submitted = false;
        self.recovery_attempted = false;
        self.terminal_probe_attempted = false;
        self.launch_unresolved = false;
        self.storage_blocker = campaign_storage_blocker(&dir);
        log::info!("campaign retired as {kept}");
        serde_json::json!({ "status": "ok", "code": "Retired", "kept_as": kept }).to_string() + "\n"
    }
}
