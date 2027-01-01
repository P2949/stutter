//! The driver tick of a study that may switch a setting or the monitor between attempts, and the per-attempt observation
//! of a feature factor.

use super::*;
use crate::autotune::research::{
    TreatmentSpec,
    action_gate::TokenProbe,
    journal::AttemptOutcome,
    monitor_probe::{MonitorProbe, ProbeArm},
    monitor_switch::{self, AttemptObservation, Mark},
};

#[derive(Default)]
pub(super) struct ObservationRun {
    switch: Option<monitor_switch::SharedMonitorSwitch>,
    /// Without it nothing proves that the worker holds no token, and the monitor is never asked to stop.
    tokens: Option<TokenProbe>,
    /// The study the launch and rows below belong to.
    study: String,
    launched: Option<(u32, super::super::Treatment, Mark, std::time::Instant)>,
    rows: Vec<AttemptObservation>,
}

impl DriverStudyAttempts {
    /// The switch the resident session loop follows, and the worker's token count that must be zero before the monitor is
    /// asked to stop. Without a switch a monitoring study records nothing and proves nothing.
    pub fn with_monitor_switch(
        mut self,
        switch: monitor_switch::SharedMonitorSwitch,
        tokens: TokenProbe,
    ) -> Self {
        self.observation.switch = Some(switch);
        self.observation.tokens = Some(tokens);
        self
    }

    /// Nothing more is measured: the monitor is wanted running again. A running monitor is restarted back to the
    /// session's own configuration only while the worker is known to hold no token; else it keeps the study's probe.
    pub(super) fn release_monitor(&self) {
        let cleared = self
            .observation
            .tokens
            .as_ref()
            .is_some_and(|tokens| tokens() == Some(0));
        if let Some(Ok(mut switch)) = self.observation.switch.as_ref().map(|s| s.lock()) {
            switch.want_off(false);
            if cleared {
                switch.want_arm(None);
            }
        }
    }

    fn mark(&self) -> Option<Mark> {
        let observed = self.observation.switch.as_ref()?.lock().ok()?.observed();
        Some(Mark::of(observed, monitor_switch::own_cpu_ticks()))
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

    /// Ask for the monitor state the next launch needs and say whether it is there. Only an observation study's off side
    /// runs without the monitor, and a probe study runs it with that side's probe; the monitor is stopped or restarted
    /// only while the worker is known to hold no token.
    fn monitor_ready(&self, off_side: bool, arm: Option<ProbeArm>) -> anyhow::Result<bool> {
        let Some(monitored) = &self.observation.switch else {
            return Ok(true);
        };
        let mut monitored = monitored
            .lock()
            .map_err(|_| anyhow::anyhow!("the monitor switch is poisoned"))?;
        let observed = monitored.observed();
        let cleared = !(off_side || observed.arm != arm)
            || self
                .observation
                .tokens
                .as_ref()
                .is_some_and(|tokens| tokens() == Some(0));
        monitored.want_off(off_side && cleared);
        if cleared {
            monitored.want_arm(arm);
        }
        Ok(cleared && !observed.failed && observed.off == off_side && observed.arm == arm)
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
        let Some((study, driver)) = self.running.as_ref() else {
            return Ok(None);
        };
        let study = study.clone();
        let upcoming = driver.upcoming_slot()?;
        let side = match (
            super::super::treatment::treatments_of(driver.intent())?,
            upcoming,
        ) {
            (Some(sides), Some(slot)) => sides.get(slot).copied(),
            _ => None,
        };
        let expired = now >= driver.intent().deadline_unix_seconds;
        let launching = driver.would_launch()?;
        let before = self.mark();
        // Between attempts nothing is launched until the session loop has brought the monitor to what the next one
        // needs. A tick that would not launch (a health stop, a passed deadline, a cancellation, a spent budget, a finished
        // schedule) asks for the monitor back but does not wait for it.
        if upcoming.is_some() {
            let probe = match driver.intent().treatment {
                Some(TreatmentSpec::Factor(factor)) => MonitorProbe::of(factor),
                _ => None,
            };
            let measured = side.filter(|_| launching && observing);
            let arm = probe.zip(measured).map(|(probe, side)| ProbeArm {
                probe,
                on: side == super::super::Treatment::On,
            });
            let off_side = probe.is_none() && measured == Some(super::super::Treatment::Off);
            if !self.monitor_ready(off_side, arm)?
                && launching
                && !expired
                && !self.host.health_blocked()
            {
                return Ok(Some(Step::Waiting));
            }
        }
        let own_fence = &mut self.launch_fence;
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
        if observing {
            self.record_observation(study, &step, upcoming.zip(side), before)?;
        }
        Ok(Some(step))
    }

    /// The counters at a monitoring attempt's launch, and its row when it is sealed completed: the record is of exactly
    /// the attempts that are data.
    fn record_observation(
        &mut self,
        study: String,
        step: &Step,
        next: Option<(usize, super::super::Treatment)>,
        before: Option<Mark>,
    ) -> anyhow::Result<()> {
        if self.observation.study != study {
            self.observation.study = study;
            self.observation.launched = None;
            self.observation.rows.clear();
        }
        match (step, next, before) {
            (Step::Running(_), Some((slot, side)), Some(before)) => {
                self.observation.launched = Some((
                    u32::try_from(slot)?,
                    side,
                    before,
                    std::time::Instant::now(),
                ));
            }
            (Step::Sealed(record), ..) => {
                let launched = self.observation.launched.take();
                if matches!(record.outcome, AttemptOutcome::Completed { .. })
                    && let (Some((slot, treatment, launch, since)), Some(seal)) =
                        (launched, self.mark())
                {
                    self.observation.rows.push(AttemptObservation {
                        slot,
                        treatment,
                        launch,
                        seal,
                        duration_ms: u64::try_from(since.elapsed().as_millis())
                            .unwrap_or(u64::MAX)
                            .max(1),
                    });
                }
            }
            _ => {}
        }
        Ok(())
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
