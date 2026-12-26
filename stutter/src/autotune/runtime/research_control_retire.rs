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
        // The flags above are what the controller remembers; the worker and the attempts are asked again now.
        if let Err(code) = self.retirement_witnesses() {
            return response("blocked", code);
        }
        let (Some(dir), Some(uid)) = (
            self.campaign_dir.clone(),
            // A historical campaign is settled without host facts; the controller's own user owns its directory.
            self.facts
                .as_ref()
                .map(|facts| facts.uid)
                .or_else(|| self.historical.is_some().then(crate::syscall::geteuid)),
        ) else {
            return response("blocked", "BlockedResearchStorage");
        };
        // A campaign settled from an earlier boot retires on its sealed receipt; every other one on its own terminal lease.
        let retired = match (self.historical.is_some(), self.study_dir.clone()) {
            (true, Some(study)) => campaign_retire::retire_historical(
                &dir,
                &study,
                uid,
                self.confirmed_study_filesystem,
            ),
            (true, None) => return response("blocked", "BlockedResearchStorage"),
            (false, _) => campaign_retire::retire_settled(&dir, uid),
        };
        let kept = match retired {
            Ok(kept) => kept,
            Err(error) => {
                log::warn!("campaign retirement refused: {error:#}");
                return response("blocked", "RetirementRefused");
            }
        };
        // Only after the keep and the release are durable does the in-memory submission state reset.
        self.terminal = None;
        self.terminal_recheck_pending = false;
        self.historical = None;
        self.historical_pending = None;
        self.historical_transient_looks = 0;
        self.submitted = false;
        self.recovery_attempted = false;
        self.terminal_probe_attempted = false;
        self.launch_unresolved = false;
        self.storage_blocker = campaign_storage_blocker(&dir);
        // Facts collected before the retired campaign are not the host's now (Audit 36 section 6.2).
        self.invalidate_host_context();
        log::info!("campaign retired as {kept}");
        serde_json::json!({ "status": "ok", "code": "Retired", "kept_as": kept }).to_string() + "\n"
    }
}
