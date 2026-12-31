//! Passive campaign session identity and observation; this grants no execution authority.
use super::ResearchCoordinator;
use crate::autotune::research::{desktop_idle::DesktopIdleObservation, driver::IdleRecheck};

/// The latest idle reading, and the way to ask again.
pub(in crate::autotune::runtime) struct DesktopIdleState {
    pub observation: (std::time::Instant, DesktopIdleObservation),
    pub recheck: Option<IdleRecheck>,
    /// A compositor loss seen during the campaign. Kept here because a paused campaign is not driven, and a
    /// reconnection would replace the reading before it was.
    pub compositor_lost: bool,
}

impl Default for DesktopIdleState {
    fn default() -> Self {
        Self {
            observation: (std::time::Instant::now(), DesktopIdleObservation::Unknown),
            recheck: None,
            compositor_lost: false,
        }
    }
}

impl ResearchCoordinator {
    pub(in crate::autotune::runtime) fn desktop_idle_target(
        &self,
    ) -> Option<(u32, String, String)> {
        let active = self.active.as_ref()?;
        let facts = self.facts.as_ref()?;
        Some((
            facts.uid,
            facts.session_id.clone(),
            active.intent_sha256.clone(),
        ))
    }

    pub(in crate::autotune::runtime) fn set_desktop_idle(
        &mut self,
        observation: (std::time::Instant, DesktopIdleObservation),
        recheck: IdleRecheck,
    ) {
        let compositor_lost = self.active.is_some()
            && (self.desktop_idle.compositor_lost
                || observation.1 == DesktopIdleObservation::CompositorLost);
        self.desktop_idle = DesktopIdleState {
            observation,
            recheck: Some(recheck),
            compositor_lost,
        };
    }
}
