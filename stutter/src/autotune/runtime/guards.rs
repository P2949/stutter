//! Owner probing and the safety stops that restore a running experiment: the cached owner probe,
//! the memory and thermal session guards, and an owner that newly claims the experiment's domain.
use super::AutotuneRuntime;

impl AutotuneRuntime {
    /// The other tuning owners on the host, refreshed for every action-boundary observation.
    pub(super) fn current_external_owners(&self) -> Option<crate::integrations::OwnerReport> {
        let mut report =
            crate::integrations::probe(std::path::Path::new("/proc"), std::path::Path::new("/sys"));
        // GameMode only acts for registered clients: its own interface can say it serves nobody.
        if report.daemon(crate::integrations::KnownOwner::GameMode)
            == crate::integrations::Daemon::Running
        {
            let (clients, _games) = crate::integrations::exact::read_gamemode();
            crate::integrations::exact::refine_gamemode(&mut report, &clients);
        }
        // TuneD only owns what its active profile manages: read the profile to say which.
        if report.daemon(crate::integrations::KnownOwner::Tuned)
            == crate::integrations::Daemon::Running
        {
            crate::integrations::tuned::refine_tuned(
                &mut report,
                crate::integrations::tuned::current_managed_attributes().as_ref(),
            );
        }
        // Tools with no long-running process (TLP) are visible only as an active systemd unit.
        crate::integrations::units::refine_with_units(
            &mut report,
            &crate::integrations::units::read_system_unit_states(),
        );
        Some(report)
    }
}

impl AutotuneRuntime {
    /// Restores and invalidates a running experiment when the session's memory guard fired in
    /// `readings`. Returns whether it did. It never starts or changes anything.
    pub(super) fn abort_on_memory_guard(
        &mut self,
        readings: &[crate::autotune::sensors::SensorReading],
    ) -> anyhow::Result<bool> {
        let Some(event) = crate::autotune::sensors::memory_guard_event(readings)
            .or_else(|| crate::autotune::sensors::thermal_guard_event(readings))
            .or_else(|| crate::autotune::sensors::scheduler_change_event(readings))
        else {
            return Ok(false);
        };
        if self.has_active_experiment() {
            self.rollback_live_experiment(
                crate::audit::unix_nanos_now(),
                &format!("session guard fired: {event}"),
            )?;
        }
        Ok(true)
    }
}

impl AutotuneRuntime {
    /// Restores and invalidates a running experiment when another owner newly claimed the domain
    /// its operation changes, and remembers the current claims for the next probe.
    pub(super) fn abort_on_owner_appearance(
        &mut self,
        report: Option<&crate::integrations::OwnerReport>,
    ) -> anyhow::Result<bool> {
        let Some(report) = report else {
            if self.has_active_experiment() {
                self.rollback_live_experiment(
                    crate::audit::unix_nanos_now(),
                    "external owner state is unknown; restoring active experiment",
                )?;
                return Ok(true);
            }
            return Ok(false);
        };
        let previous = std::mem::replace(
            &mut self.claimed_domains,
            crate::integrations::claimed_domains(report),
        );
        let Some(operation) = self
            .live_experiments
            .current_experiment()
            .map(|experiment| experiment.candidate.operation_kind())
        else {
            return Ok(false);
        };
        if crate::integrations::owner_denial(Some(report), operation).is_none()
            && !crate::integrations::owner_appeared_for(&previous, report, operation)
        {
            return Ok(false);
        }
        self.rollback_live_experiment(
            crate::audit::unix_nanos_now(),
            "another tuning owner claimed the domain this experiment changes",
        )?;
        Ok(true)
    }
}
