//! The driver tick of a study that may switch a setting between attempts, and the per-attempt observation of a feature
//! factor.

use super::*;
use crate::autotune::research::monitor_switch::{self, AttemptObservation, Observed};

#[derive(Default)]
pub(super) struct ObservationRun {
    switch: Option<monitor_switch::SharedMonitorSwitch>,
    /// The study the launch and rows below belong to.
    study: String,
    launched: Option<(u32, super::super::Treatment, Observed)>,
    rows: Vec<AttemptObservation>,
}

impl DriverStudyAttempts {
    /// The switch the resident session loop follows. Without one a monitoring study records nothing and proves nothing.
    pub fn with_monitor_switch(mut self, switch: monitor_switch::SharedMonitorSwitch) -> Self {
        self.observation.switch = Some(switch);
        self
    }

    /// Nothing more is measured: the monitor is wanted running again.
    pub(super) fn release_monitor(&self) {
        if let Some(Ok(mut switch)) = self.observation.switch.as_ref().map(|s| s.lock()) {
            switch.want_off(false);
        }
    }

    fn monitor_state(&self) -> Option<Observed> {
        let switch = self.observation.switch.as_ref()?.lock().ok()?;
        Some(Observed {
            cpu_ticks: monitor_switch::own_cpu_ticks(),
            ..switch.observed()
        })
    }

    /// The monitoring study's record, once.
    pub(super) fn seal_observation(
        &self,
        study: &ChildStudy,
        study_dir: &std::fs::File,
    ) -> anyhow::Result<()> {
        self.release_monitor();
        if !monitor_switch::observes(study) || self.observation.study != study.study_sha256 {
            return Ok(());
        }
        let bytes = monitor_switch::record_bytes(&self.observation.rows)?;
        match write_new(study_dir, monitor_switch::FILE, &bytes) {
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_none_or(|io| io.kind() != std::io::ErrorKind::AlreadyExists) =>
            {
                Err(error)
            }
            _ => Ok(()),
        }
    }

    /// One driver tick. Before a launch is armed, the study's lease fence runs and, for a treatment study, `switch`
    /// is told which side the attempt about to be launched is.
    pub(super) fn tick_switched(
        &mut self,
        now: u64,
        observing: bool,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
        switch: &mut dyn FnMut(super::super::Treatment) -> anyhow::Result<()>,
    ) -> anyhow::Result<Option<Step>> {
        let before = self.monitor_state();
        let monitored = self.observation.switch.clone();
        let own_fence = &mut self.launch_fence;
        let Some((_, driver)) = self.running.as_mut() else {
            return Ok(None);
        };
        let upcoming = driver.upcoming_slot()?;
        let side = match (
            super::super::treatment::treatments_of(driver.intent())?,
            upcoming,
        ) {
            (Some(sides), Some(slot)) => sides.get(slot).copied(),
            _ => None,
        };
        let study = self.running.as_ref().map(|(digest, _)| digest.clone());
        // Between attempts the monitor is brought to what the next one needs, and nothing is ticked until the session
        // loop has done it: only a monitoring study's off side runs without it.
        if let (Some(monitored), Some(_)) = (&monitored, upcoming) {
            let wanted_off = observing && side == Some(super::super::Treatment::Off);
            let mut monitored = monitored
                .lock()
                .map_err(|_| anyhow::anyhow!("the monitor switch is poisoned"))?;
            monitored.want_off(wanted_off);
            if monitored.observed().off != wanted_off {
                return Ok(Some(Step::Waiting));
            }
        }
        let Some((_, driver)) = self.running.as_mut() else {
            return Ok(None);
        };
        let step = driver.tick_with_launch_fence(self.host.as_mut(), now, || {
            if let Some(side) = side {
                switch(side)?;
            }
            own_fence()?;
            fence()
        })?;
        if observing && let Some(study) = study {
            if self.observation.study != study {
                self.observation.study = study;
                self.observation.launched = None;
                self.observation.rows.clear();
            }
            match (&step, upcoming, side, before) {
                (Step::Running(_), Some(slot), Some(side), Some(before)) => {
                    self.observation.launched = Some((u32::try_from(slot)?, side, before));
                }
                (Step::Sealed(_), ..) => {
                    if let (Some((slot, side, launch)), Some(seal)) =
                        (self.observation.launched.take(), self.monitor_state())
                    {
                        self.observation
                            .rows
                            .push(monitor_switch::attempt(slot, side, launch, seal));
                    }
                }
                _ => {}
            }
        }
        Ok(Some(step))
    }

    /// During a feature study, once per attempt: does the factor's treatment (on or off) show in the
    /// sighted game process's own environment? Observation only; an unreadable process records nothing.
    pub(super) fn observe_feature(&mut self, study: &ChildStudy, now: u64) {
        let Stage::Feature(factor) = study.stage else {
            return;
        };
        // A game setting or the monitor shows in no process environment: its proof is the study's own record.
        if monitor_switch::proven_by_record(factor) {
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
