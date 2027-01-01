//! Pause and resume at safe campaign boundaries.
use super::{ResearchCoordinator, response};
use crate::autotune::research::ResearchPhase;

impl ResearchCoordinator {
    pub(super) fn pause(&mut self, now: u64) -> String {
        if self.storage_blocker == Some("UnsafeToResume") {
            return response("blocked", "UnsafeToResume");
        }
        let Some(active) = self.active.as_mut() else {
            return response("denied", "NoCampaign");
        };
        if active.lease.phase() == ResearchPhase::Paused {
            return self.status();
        }
        if active.lease.phase() != ResearchPhase::AwaitSafeWindow {
            return response("blocked", "CannotPauseActiveStage");
        }
        if !self.driver_is_quiescent() {
            return response("blocked", "CannotPauseOwnedResources");
        }
        let Some(active) = self.active.as_mut() else {
            return response("denied", "NoCampaign");
        };
        if active.lease.advance(ResearchPhase::Paused, now).is_err() {
            return response("blocked", "PausePersistenceFailed");
        }
        self.status()
    }

    pub(super) fn resume(&mut self, now: u64) -> String {
        if self.storage_blocker == Some("UnsafeToResume") {
            return response("blocked", "UnsafeToResume");
        }
        let Some(active) = self.active.as_mut() else {
            return response("denied", "NoCampaign");
        };
        if active.lease.phase() == ResearchPhase::AwaitSafeWindow {
            return self.status();
        }
        if active.lease.phase() != ResearchPhase::Paused {
            return response("blocked", "CannotResumeActiveStage");
        }
        if active
            .lease
            .advance(ResearchPhase::AwaitSafeWindow, now)
            .is_err()
        {
            return response("blocked", "ResumePersistenceFailed");
        }
        self.status()
    }
}

impl ResearchCoordinator {
    pub(in crate::autotune::runtime) fn set_controller_cooldown(
        &mut self,
        cooldown: crate::autotune::research::cooldown_record::CooldownSnapshot,
    ) {
        self.cooldown = Some(cooldown);
    }

    /// Only an ending recovery itself made: an already finished campaign's artifacts are not added to.
    pub(super) fn seal_cooldown_if(&self, ended_now: bool) {
        if ended_now {
            self.seal_cooldown();
        }
    }

    /// Seal what the controller held, once, in the campaign's directory. Called where a campaign ends; a campaign with
    /// no directory or no reading leaves none, and its report says unknown.
    pub(in crate::autotune::runtime) fn seal_cooldown(&self) {
        let (Some(cooldown), Some(dir)) = (&self.cooldown, self.open_campaign_study_dir()) else {
            return;
        };
        let mut cooldown = *cooldown;
        cooldown.outstanding_root_tokens = self
            .fresh_worker_tokens()
            .ok()
            .and_then(|count| u64::try_from(count).ok());
        if let Err(error) = crate::autotune::research::cooldown_record::seal(&dir, &cooldown) {
            log::warn!("controller cooldown was not sealed: {error:#}");
        }
    }
}
