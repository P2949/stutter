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
    /// Cancel, naming the game process the caller attested as it asked (the dedicated cancellation slot). The driver's own
    /// fault record of the settled cancellation then names it, so a replay joins the slot's receipt to the driver's account.
    pub(crate) fn cancel_attested(
        &mut self,
        target: crate::autotune::research::action_child::ChildTarget,
    ) {
        if self.cancel_asked.is_none() {
            self.cancel_target = Some(target);
        }
        self.cancel();
    }

    fn fault_binding(&self, class: &str, slot: &AttemptSlot) -> serde_json::Value {
        let intent = serde_json::to_vec(&self.intent).ok();
        let intent_sha256 = intent
            .as_deref()
            .map(stutter_core::hash::sha256_hex)
            .unwrap_or_default();
        let tool_identity_sha256 = self
            .intent
            .tools
            .iter()
            .find(|tool| tool.source == slot.arm)
            .map(|tool| tool.identity_sha256.as_str())
            .unwrap_or_default();
        serde_json::json!({
            "case_id": class,
            "study_sha256": slot.study_sha256,
            "funnel_study_sha256": self
                .intent
                .child_study_sha256
                .as_deref()
                .unwrap_or(&slot.study_sha256),
            "context_sha256": slot.context_sha256,
            "slot_index": slot.index,
            "try": slot.attempt,
            "arm": slot.arm,
            "build_id": self.intent.build_id,
            "tool_identity_sha256": tool_identity_sha256,
            "intent_sha256": intent_sha256,
            "boot_id": self.intent.boot_id,
            "source_sha256": self.intent.source_sha256,
            "policy_sha256": self.intent.policy_sha256
        })
    }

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
        interruptions_under(&studies)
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
                    || campaign >= super::super::driver_failure::MAX_CAMPAIGN_INTERRUPTIONS
                    || self.never_retry =>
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
        let (asked, asked_unix, code, class, file) = match outcome {
            AttemptOutcome::Failed { code } if code == "Cancelled" => (
                self.cancel_asked,
                self.cancel_asked_unix_ns,
                code.as_str(),
                "launch_cancellation_bounded",
                LAUNCH_CANCELLATION_FILE,
            ),
            AttemptOutcome::ClassifiedFailure { code, .. } if code == "DesktopInterrupted" => (
                self.interrupt_asked,
                self.interrupt_asked_unix_ns,
                code.as_str(),
                "focus_interruption_cancels_and_restores",
                FOCUS_INTERRUPTION_FILE,
            ),
            _ => return,
        };
        let Some(asked) = asked else {
            return;
        };
        let attempt_dir = crate::syscall::openat_dir_nofollow(self.root.as_fd(), &slot.dir_name())
            .map(File::from)
            .and_then(
                |dir| match crate::autotune::research::dispatch_context::launch_marker_present(
                    &dir,
                    self.intent.uid,
                ) {
                    Ok(true) => Ok(dir),
                    Ok(false) => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
                    Err(error) => Err(std::io::Error::other(error.to_string())),
                },
            );
        let Ok(attempt_dir) = attempt_dir else {
            return;
        };
        let (Some(asked_unix), Ok(request_marker)) = (
            asked_unix,
            crate::autotune::research::report_store::read_private(
                &attempt_dir,
                "launch-requested",
                self.intent.uid,
            ),
        ) else {
            return;
        };
        let elapsed_ns = u64::try_from(asked.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let elapsed_seconds = elapsed_ns / 1_000_000_000;
        let Some(settled_unix_ns) = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_nanos()).ok())
        else {
            return;
        };
        let asked_unix_seconds = asked_unix / 1_000_000_000;
        let settled_unix = settled_unix_ns / 1_000_000_000;
        let Some(study) = self.study_dir() else {
            return;
        };
        put(
            &study,
            file,
            class,
            elapsed_seconds <= CANCEL_BOUND_SECONDS
                && settled_unix_ns >= asked_unix
                && settled_unix_ns - asked_unix
                    <= CANCEL_BOUND_SECONDS.saturating_mul(1_000_000_000),
            serde_json::json!({
                "planned": self.fault_binding(class, slot),
                "launch_request_sha256": stutter_core::hash::sha256_hex(&request_marker),
                "settled": true,
                "code": code,
                "asked_unix": asked_unix_seconds,
                "settled_unix": settled_unix,
                "elapsed_seconds": elapsed_seconds,
                "elapsed_ns": elapsed_ns,
                "asked_unix_ns": asked_unix,
                "settled_unix_ns": settled_unix_ns,
                "target": self.cancel_target.filter(|_| class == "launch_cancellation_bounded").map(
                    |target| serde_json::json!({
                        "pid": target.pid.as_u32(),
                        "start_ticks": target.start_ticks,
                    })
                )
            }),
        );
    }

    /// The refusal to launch again while a launch is unresolved is itself the fault, as it happened: this driver still
    /// owns the unresolved launch.
    pub(super) fn record_unresolved_refusal(&self) {
        use std::os::fd::AsFd;

        use crate::autotune::research::fault_matrix::records::{UNRESOLVED_OWNERSHIP_FILE, put};
        let (Some(index), Some(study)) = (self.unresolved_launch, self.study_dir()) else {
            return;
        };
        let Some((slot, ..)) = self.active.as_ref() else {
            return;
        };
        let Ok(attempt) = crate::syscall::openat_dir_nofollow(self.root.as_fd(), &slot.dir_name())
        else {
            return;
        };
        let attempt = File::from(attempt);
        let Ok(request_marker) = crate::autotune::research::report_store::read_private(
            &attempt,
            "launch-requested",
            self.intent.uid,
        ) else {
            return;
        };
        let Some(observed_unix_ns) = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_nanos()).ok())
        else {
            return;
        };
        // The journal's boundary at the refusal: how many tries were sealed while this one stayed the open, owned try. Its later
        // independent settlement must be the one seal added after it (`fault_assembly::launch_binding_in`).
        let Ok(sealed_before) = self.journal.sealed_try_count() else {
            return;
        };
        let ownership_state = self.active.as_ref().is_some_and(|(active, ..)| {
            active.index == index
                && active.attempt == slot.attempt
                && active.study_sha256 == slot.study_sha256
        }) && self.dispatch_may_exist
            && self.unresolved_launch == Some(index);
        put(
            &study,
            UNRESOLVED_OWNERSHIP_FILE,
            "unresolved_launch_retains_ownership",
            ownership_state,
            serde_json::json!({ "planned": self.fault_binding("unresolved_launch_retains_ownership", slot),
                "slot": index,
                "launch_request_sha256": stutter_core::hash::sha256_hex(&request_marker),
                "event": "LaunchUnresolvedRelaunchRefused",
                "refusal_code": "UnsafeToResume",
                "journal_sealed_before": sealed_before,
                "observed_unix_ns": observed_unix_ns }),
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
        self.interrupt_asked_unix_ns = None;
        let sealed = self.seal(slot, outcome, now)?;
        if let Some(class) = terminal {
            self.terminal_failure = Some(class);
        }
        Ok(sealed)
    }
}

/// The interruptions journalled by the studies under `studies`. A stray file is no study and has no journal;
/// anything that could be a study must be readable (RC-8).
fn interruptions_under(studies: &File) -> anyhow::Result<usize> {
    use std::os::fd::AsFd;
    let mut total = 0usize;
    for name in crate::autotune::research::study_entries::study_names(studies)? {
        let journal = crate::syscall::openat_dir_nofollow(studies.as_fd(), name.as_str())
            .and_then(|dir| crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal"));
        match journal {
            Ok(journal) => total += super::super::journal::interruptions_in(&File::from(journal))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(total)
}

#[cfg(test)]
mod stray_entry_tests {
    use super::*;

    #[test]
    fn a_stray_file_beside_the_studies_does_not_stop_the_interruption_count() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("0123456789abcdef")).unwrap();
        std::fs::write(root.path().join(".DS_Store"), b"x").unwrap();
        let open = || File::open(root.path()).unwrap();
        assert_eq!(interruptions_under(&open()).unwrap(), 0);
        // Something that carries a study's name but is no directory is not passed over.
        std::fs::write(root.path().join("fedcba9876543210"), b"x").unwrap();
        assert!(interruptions_under(&open()).is_err());
    }
}
