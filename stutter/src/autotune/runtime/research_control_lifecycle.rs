//! Cancellation and deadline settlement for the resident research coordinator.

use super::*;

impl ResearchCoordinator {
    pub(super) fn cancel(&mut self, now: u64) -> String {
        if self.storage_blocker == Some("UnsafeToResume") {
            return response("blocked", "UnsafeToResume");
        }
        if self.active.is_none() && self.terminal.is_some() {
            return self.status();
        }
        if self.pending_terminal.is_some() {
            return match self.persist_pending_terminal(now) {
                Ok(()) => self.status(),
                Err(error) => {
                    log::warn!(
                        "research cancellation terminal transition remains pending: {error:#}"
                    );
                    response("blocked", "CancellationPersistenceFailed")
                }
            };
        }
        let Some(current_phase) = self.active.as_ref().map(|active| active.lease.phase()) else {
            return response("denied", "NoCampaign");
        };
        if matches!(
            current_phase,
            ResearchPhase::Completed | ResearchPhase::Blocked | ResearchPhase::Aborted
        ) {
            return self.status();
        }
        if matches!(
            current_phase,
            ResearchPhase::Launching
                | ResearchPhase::Attesting
                | ResearchPhase::Warmup
                | ResearchPhase::Measuring
        ) && self.request_driver_cancel()
        {
            return response("accepted", "CancellationRequested");
        }
        if current_phase == ResearchPhase::Restoring {
            return response("blocked", "UnsafeToResume");
        }
        if !matches!(
            current_phase,
            ResearchPhase::Requested
                | ResearchPhase::Preflight
                | ResearchPhase::Prepared
                | ResearchPhase::AwaitSafeWindow
                | ResearchPhase::Paused
        ) {
            return response("blocked", "CancellationNeedsExecutorSettlement");
        }
        let cause = match self.settle_owned_driver(now) {
            Ok(cause) => cause,
            Err(error) => {
                log::error!("research cancellation could not settle owned resources: {error:#}");
                self.storage_blocker = Some("UnsafeToResume");
                return response("blocked", "UnsafeToResume");
            }
        };
        let report_persisted = self.driver.is_some().then(|| self.persist_report());
        self.seal_cooldown();
        let report_failed = report_persisted == Some(false);
        let phase = if cause.is_some_and(|class| {
            class != crate::autotune::research::driver::FailureClass::Integrity
        }) {
            ResearchPhase::Blocked
        } else {
            ResearchPhase::Aborted
        };
        let Some(active) = self.active.as_mut() else {
            return response("denied", "NoCampaign");
        };
        if active.lease.advance(ResearchPhase::Restoring, now).is_err() {
            return response("blocked", "CancellationPersistenceFailed");
        }
        self.pending_terminal = Some(PendingTerminalSettlement {
            terminal: TerminalCampaign {
                phase,
                intent_sha256: active.intent_sha256.clone(),
                report_persisted,
                finalization_verified: None,
                primary_cause: cause.map(|class| class.terminal_code()),
                code: if let Some(class) = cause {
                    class.terminal_code()
                } else if report_failed {
                    "ReportPersistenceFailed"
                } else {
                    "Cancelled"
                },
            },
            transition: if cause == Some(crate::autotune::research::driver::FailureClass::Health) {
                PendingTerminalTransition::Health
            } else {
                PendingTerminalTransition::Advance(phase)
            },
        });
        self.driver = None;
        match self.persist_pending_terminal(now) {
            Ok(()) => self.status(),
            Err(error) => {
                log::warn!("research cancellation terminal transition remains pending: {error:#}");
                response("blocked", "CancellationPersistenceFailed")
            }
        }
    }

    /// Expire only a quiescent boundary. An active executor must settle its own resources first.
    pub(in crate::autotune::runtime) fn deadline_due(&self, now: u64) -> bool {
        if self.storage_blocker == Some("UnsafeToResume") {
            return false;
        }
        if self.pending_terminal.is_some() {
            return true;
        }
        self.active.as_ref().is_some_and(|active| {
            now >= active.deadline_unix_seconds
                && matches!(
                    active.lease.phase(),
                    ResearchPhase::Requested
                        | ResearchPhase::Preflight
                        | ResearchPhase::Prepared
                        | ResearchPhase::AwaitSafeWindow
                        | ResearchPhase::Paused
                )
        })
    }

    pub(in crate::autotune::runtime) fn on_deadline(&mut self, now: u64) {
        if !self.deadline_due(now) {
            return;
        }
        if self.pending_terminal.is_some() {
            if let Err(error) = self.persist_pending_terminal(now) {
                log::warn!("research terminal transition remains pending: {error:#}");
            }
            return;
        }
        // A campaign still waiting for a safe window at its deadline never got the desktop (PLAN 1): that is what
        // is reported, not merely that time ran out.
        let never_got_the_desktop = self.driver.is_some()
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.lease.phase() == ResearchPhase::AwaitSafeWindow);
        let cause = match self.settle_owned_driver(now) {
            Ok(cause) => cause,
            Err(error) => {
                log::error!("research deadline could not settle owned resources: {error:#}");
                self.storage_blocker = Some("UnsafeToResume");
                return;
            }
        };
        let report_persisted = self.driver.is_some().then(|| self.persist_report());
        self.seal_cooldown();
        let report_failed = report_persisted == Some(false);
        let phase = if cause == Some(crate::autotune::research::driver::FailureClass::Integrity) {
            ResearchPhase::Aborted
        } else {
            ResearchPhase::Blocked
        };
        let Some(active) = self.active.as_mut() else {
            return;
        };
        if active.lease.advance(ResearchPhase::Restoring, now).is_err() {
            log::error!("research deadline settlement could not be persisted");
            return;
        }
        self.pending_terminal = Some(PendingTerminalSettlement {
            terminal: TerminalCampaign {
                phase,
                intent_sha256: active.intent_sha256.clone(),
                report_persisted,
                finalization_verified: None,
                primary_cause: cause.map(|class| class.terminal_code()),
                code: if let Some(class) = cause {
                    class.terminal_code()
                } else if report_failed {
                    "ReportPersistenceFailed"
                } else if never_got_the_desktop {
                    "BlockedOccupiedSession"
                } else {
                    "DeadlineExpired"
                },
            },
            transition: if cause == Some(crate::autotune::research::driver::FailureClass::Health) {
                PendingTerminalTransition::Health
            } else if cause.is_none() {
                PendingTerminalTransition::Deadline
            } else {
                PendingTerminalTransition::Advance(phase)
            },
        });
        self.driver = None;
        if let Err(error) = self.persist_pending_terminal(now) {
            log::warn!("research deadline terminal transition remains pending: {error:#}");
        }
    }

    fn persist_pending_terminal(&mut self, now: u64) -> anyhow::Result<()> {
        let pending = self
            .pending_terminal
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no terminal transition is pending"))?;
        let active = self
            .active
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("active campaign is missing"))?;
        anyhow::ensure!(
            active.lease.phase() == ResearchPhase::Restoring
                && active.intent_sha256 == pending.terminal.intent_sha256,
            "campaign does not match pending terminal transition"
        );
        match pending.transition {
            PendingTerminalTransition::Advance(phase) => active.lease.advance(phase, now)?,
            PendingTerminalTransition::Deadline => active.lease.block_for_deadline(now)?,
            PendingTerminalTransition::Health => active.lease.block_for_health(now)?,
        }
        self.terminal = Some(pending.terminal);
        self.pending_terminal = None;
        self.active = None;
        self.driver = None;
        self.settle_confinement();
        Ok(())
    }
}
