//! The driver tick of a study that may switch a setting between attempts, and the per-attempt observation of a feature
//! factor.

use super::*;

impl DriverStudyAttempts {
    /// One driver tick. Before a launch is armed, the study's lease fence runs and, for a treatment study, `switch`
    /// is told which side the attempt about to be launched is.
    pub(super) fn tick_switched(
        &mut self,
        now: u64,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
        switch: &mut dyn FnMut(super::super::Treatment) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Step>> {
        let own_fence = &mut self.launch_fence;
        let Some((_, driver)) = self.running.as_mut() else {
            return Ok(None);
        };
        let side = match (
            super::super::treatment::treatments_of(driver.intent())?,
            driver.upcoming_slot()?,
        ) {
            (Some(sides), Some(slot)) => sides.get(slot).copied(),
            _ => None,
        };
        let step = driver.tick_with_launch_fence(self.host.as_mut(), now, || {
            if let Some(side) = side {
                switch(side)?;
            }
            own_fence()?;
            fence()
        })?;
        Ok(Some(step))
    }

    /// During a feature study, once per attempt: does the factor's treatment (on or off) show in the
    /// sighted game process's own environment? Observation only; an unreadable process records nothing.
    pub(super) fn observe_feature(&mut self, study: &ChildStudy, now: u64) {
        let Stage::Feature(factor) = study.stage else {
            return;
        };
        // A game setting shows in no process environment: its proof is the settings file and the game's report.
        if super::super::native_settings::is_native(factor) {
            return;
        }
        let (Some(source), Some(target)) = (self.feature_source, self.host.game_process()) else {
            return;
        };
        let (Some(treatment), Some(index)) =
            (self.host.attempt_treatment(), self.host.attempt_index())
        else {
            return;
        };
        // The backend's modules load after the process appears: the witness is merged over the whole attempt, read at
        // most every few seconds, so a backend that shows at any point counts and one that never shows does not.
        let key = (target.pid, target.start_ticks, target.uid);
        self.merge_witness(factor, index, treatment, key, now);
        if self.feature_observed.contains_key(&index) {
            return;
        }
        let Some(environ) = (self.environ_of)(u32::from(target.pid)) else {
            return;
        };
        let reached = super::super::features::treatment_effective(
            &environ,
            source,
            factor,
            treatment == super::super::Treatment::On,
        );
        self.feature_observed.insert(index, (treatment, reached));
    }
}
