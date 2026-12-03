//! Stopping an attempt without blocking the controller. A failure, timeout, budget stop or cancellation used to call
//! the host's blocking `abort` (for Steam, up to the whole settlement window) from inside the tick, stalling the
//! resident event loop. The host is now asked one bounded step per tick: while its settlement window is open the tick
//! reports the attempt still running and the attempt stays active (its time still accrues); the outcome is sealed only
//! when the independent witness proves the launched tree gone, exactly as before. An unproven settlement is still an
//! error and never a seal. A host with nothing to wait for keeps the blocking behaviour through the default step.

use std::fs::File;

use super::{
    super::{
        journal::{AttemptOutcome, AttemptSlot},
        steam_host::StopStep,
    },
    AttemptHost, Driver, FailureClass, Step,
};

/// An attempt whose stop is in progress, with the outcome it will be sealed with once it is proven settled.
#[derive(Debug)]
pub(super) struct PendingAbort {
    slot: AttemptSlot,
    outcome: AttemptOutcome,
    terminal: Option<FailureClass>,
}

impl Driver {
    /// The interruptions recorded by every study of this campaign, this one included: journals sit beside each other
    /// under the campaign's studies directory. A journal that cannot be read is an error, never a zero.
    pub(super) fn campaign_interruptions(&self) -> anyhow::Result<usize> {
        use std::os::fd::{AsFd, AsRawFd};
        let study = self
            .study_dir()
            .ok_or_else(|| anyhow::anyhow!("no study directory"))?;
        // Only a study inside a campaign shares an allowance; a bare driver has only its own journal.
        let under_studies = std::fs::read_link(format!("/proc/self/fd/{}", study.as_raw_fd()))
            .ok()
            .and_then(|path| {
                path.parent()
                    .and_then(|parent| parent.file_name().map(|name| name == "studies"))
            })
            == Some(true);
        if !under_studies {
            return Ok(0);
        }
        let studies = File::from(crate::syscall::openat_dir_nofollow(study.as_fd(), "..")?);
        let path = format!("/proc/self/fd/{}", studies.as_raw_fd());
        let mut total = 0usize;
        for entry in std::fs::read_dir(path)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else {
                anyhow::bail!("non-UTF8 study entry");
            };
            let journal = crate::syscall::openat_dir_nofollow(studies.as_fd(), name)
                .and_then(|dir| crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal"));
            match journal {
                Ok(journal) => {
                    total += super::super::journal::interruptions_in(&File::from(journal))?
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(total)
    }

    /// An interruption past the study's bound is recorded as the terminal environmental failure it then is.
    pub(super) fn bounded_interruption(
        &self,
        outcome: AttemptOutcome,
    ) -> anyhow::Result<AttemptOutcome> {
        if !outcome.is_interruption() {
            return Ok(outcome);
        }
        let earlier = self.journal.interruptions()?;
        // Every study of the campaign draws on one allowance; a journal that cannot be read leaves none.
        let campaign = self.campaign_interruptions().unwrap_or(usize::MAX);
        Ok(match outcome {
            AttemptOutcome::ClassifiedFailure { code, .. }
                if earlier >= super::super::driver_failure::MAX_INTERRUPTIONS
                    || campaign >= super::super::driver_failure::MAX_CAMPAIGN_INTERRUPTIONS =>
            {
                AttemptOutcome::ClassifiedFailure {
                    class: super::super::driver_failure::FailureClass::Environment,
                    code,
                }
            }
            within => within,
        })
    }

    /// Cancel-time ticks to proven settlement: an explicit shutdown or cancellation may wait for the settlement window
    /// (bounded), unlike an ordinary tick, so the settlement is proven or reported unproven before it returns.
    pub fn tick_cancelled_to_settlement(
        &mut self,
        host: &mut dyn AttemptHost,
        now: u64,
    ) -> anyhow::Result<Step> {
        const LONGEST: std::time::Duration = std::time::Duration::from_secs(
            crate::autotune::research::fault_matrix::records::CANCEL_BOUND_SECONDS,
        );
        let began = std::time::Instant::now();
        let mut result = self.tick_with_launch_fence(host, now, || {
            anyhow::bail!("cancellation must not launch an attempt")
        });
        while matches!(result, Ok(Step::Running(_)))
            && self.abort_pending()
            && began.elapsed() < LONGEST
        {
            std::thread::sleep(std::time::Duration::from_secs(1));
            result = self.tick_with_launch_fence(host, now, || {
                anyhow::bail!("cancellation must not launch an attempt")
            });
        }
        result
    }

    /// Whether an attempt is being stopped (its settlement is not yet proven).
    pub fn abort_pending(&self) -> bool {
        self.pending_abort.is_some()
    }

    /// Stop the attempt and seal `outcome` once it is proven settled; while the settlement window is open the tick
    /// reports the attempt running and a later tick continues.
    pub(super) fn abort_then_seal(
        &mut self,
        host: &mut dyn AttemptHost,
        slot: AttemptSlot,
        outcome: AttemptOutcome,
        terminal: Option<FailureClass>,
        now: u64,
    ) -> anyhow::Result<Step> {
        match host.abort_step() {
            StopStep::Settled => self.seal_settled(slot, outcome, terminal, now),
            StopStep::Pending => {
                let index = slot.index;
                self.pending_abort = Some(PendingAbort {
                    slot,
                    outcome,
                    terminal,
                });
                Ok(Step::Running(index))
            }
            StopStep::Unsettled => anyhow::bail!("settlement unproven"),
        }
    }

    /// Continue a stop begun on an earlier tick, if one is in progress.
    pub(super) fn continue_abort(
        &mut self,
        host: &mut dyn AttemptHost,
        now: u64,
    ) -> Option<anyhow::Result<Step>> {
        let pending = self.pending_abort.take()?;
        Some(match host.abort_step() {
            StopStep::Settled => {
                self.seal_settled(pending.slot, pending.outcome, pending.terminal, now)
            }
            StopStep::Pending => {
                let index = pending.slot.index;
                self.pending_abort = Some(pending);
                Ok(Step::Running(index))
            }
            StopStep::Unsettled => {
                // Still owned: it stays pending so nothing seals over a possibly running game.
                self.pending_abort = Some(pending);
                Err(anyhow::anyhow!("settlement unproven"))
            }
        })
    }

    /// A launched attempt that was cancelled and is now proven settled is the "launch cancellation is bounded" fault, as
    /// it happened: the record shows how long the cancellation took to settle and what bound it had.
    fn record_cancelled_launch(&self, slot: &AttemptSlot, outcome: &AttemptOutcome) {
        use std::os::fd::AsFd;

        use crate::autotune::research::fault_matrix::records::{
            CANCEL_BOUND_SECONDS, FOCUS_INTERRUPTION_FILE, LAUNCH_CANCELLATION_FILE, put,
        };
        let (asked, code, class, file) = match outcome {
            AttemptOutcome::Failed { code } if code == "Cancelled" => (
                self.cancel_asked,
                code.as_str(),
                "launch_cancellation_bounded",
                LAUNCH_CANCELLATION_FILE,
            ),
            AttemptOutcome::ClassifiedFailure { code, .. } if code == "DesktopInterrupted" => (
                self.interrupt_asked,
                code.as_str(),
                "focus_interruption_cancels_and_restores",
                FOCUS_INTERRUPTION_FILE,
            ),
            _ => return,
        };
        let Some(asked) = asked else {
            return;
        };
        let launched = crate::syscall::openat_dir_nofollow(self.root.as_fd(), &slot.dir_name())
            .map(File::from)
            .and_then(|dir| {
                crate::autotune::research::dispatch_context::launch_marker_present(
                    &dir,
                    self.intent.uid,
                )
                .map_err(|error| std::io::Error::other(error.to_string()))
            });
        if !launched.unwrap_or(false) {
            return;
        }
        let took = asked.elapsed().as_secs();
        let settled_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        let Some(study) = self.study_dir() else {
            return;
        };
        put(
            &study,
            file,
            class,
            took <= CANCEL_BOUND_SECONDS,
            serde_json::json!({ "slot": slot.index, "attempt": slot.attempt, "settled": true, "code": code,
                "asked_unix": settled_unix.saturating_sub(took), "settled_unix": settled_unix,
                "elapsed_seconds": took }),
        );
    }

    /// The refusal to launch again while a launch is unresolved is itself the fault, as it happened: this driver still
    /// owns the unresolved launch.
    pub(super) fn record_unresolved_refusal(&self) {
        use crate::autotune::research::fault_matrix::records::{UNRESOLVED_OWNERSHIP_FILE, put};
        let (Some(index), Some(study)) = (self.unresolved_launch, self.study_dir()) else {
            return;
        };
        put(
            &study,
            UNRESOLVED_OWNERSHIP_FILE,
            "unresolved_launch_retains_ownership",
            self.has_owned_attempt(),
            serde_json::json!({ "slot": index, "ownership_retained": self.has_owned_attempt(),
                "relaunch_refused": true }),
        );
    }

    /// The study directory that holds the dispatch root; fault records go beside the dispatch root, never in it, because
    /// the dispatcher refuses a dispatch root that holds anything but attempt directories.
    pub(super) fn study_dir(&self) -> Option<File> {
        use std::os::fd::AsFd;
        crate::syscall::openat_dir_nofollow(self.root.as_fd(), "..")
            .ok()
            .map(File::from)
    }

    fn seal_settled(
        &mut self,
        slot: AttemptSlot,
        outcome: AttemptOutcome,
        terminal: Option<FailureClass>,
        now: u64,
    ) -> anyhow::Result<Step> {
        self.record_cancelled_launch(&slot, &outcome);
        self.interrupt_asked = None;
        let sealed = self.seal(slot, outcome, now)?;
        if let Some(class) = terminal {
            self.terminal_failure = Some(class);
        }
        Ok(sealed)
    }
}
