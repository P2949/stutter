//! The dedicated cancellation slot over the campaign's own host (Audit 32 section 4). After every scientific study is decided,
//! the reserved `launch_cancellation_bounded` slot launches the native game once through the ordinary journalled `Driver` (the
//! same launch fence, idle, health, deadline and ownership checks, and the same claim settlement verifier), cancels it as soon
//! as the host attests the game process, and keeps ticking until the driver seals the cancellation with its own settlement. The
//! slot's attempt is its own one-attempt, action-free child intent with its own journal: never a scientific arm, never a
//! retry, and no authority beyond its reservation. Each call is one bounded tick; the controller's tick is never held.
use std::{fs::File, os::fd::AsFd};

use super::{DriverStudyAttempts, create_dir};
use crate::autotune::research::{
    ResearchJournal,
    action_child::ChildTarget,
    campaign_budget::{launch_charge, tree_bytes},
    driver::{Driver, LaunchUnresolved, Step, build_schedule},
    fault_matrix::{
        dedicated_slots::{
            DIR as SLOTS_DIR, SlotBackend, SlotBudget, SlotPoll, SlotRun, Spent,
            proof::{CANCELLATION_RECORD as RECORD, launch_dir_name, slot_intent},
        },
        records::CANCEL_BOUND_SECONDS,
    },
    report_store::write_new,
};

/// The one dedicated case this backend can run; every other one needs a provider this host does not have.
pub(crate) const CANCELLATION: &str = "launch_cancellation_bounded";

/// The dedicated slot phase of the campaign (`DriverStudyAttempts::slot`): a slot running, or the phase closed by a campaign
/// cancellation or shutdown, holding the settled slot's outcome until its record is written. A closed phase starts nothing.
pub(super) enum SlotLaunch {
    Running(Box<Running>),
    Closed(Option<SlotRun>),
    /// A slot that ended, its outcome held until its terminal record is durable.
    Finished(String, SlotRun),
}

/// The slot running after the scientific studies: its driver and what was observed.
pub(super) struct Running {
    case: String,
    budget: SlotBudget,
    driver: Driver,
    started: u64,
    /// When the cancellation was asked, and the process attested then (`None`: the budget ran out first).
    cancelled: Option<(u64, Option<ChildTarget>)>,
    /// The launch tree outgrew the reserved bytes (or could not be measured) on some tick, before or during the settlement: the
    /// reservation is enforced while the slot runs, not only found on replay (Audit 34 P1.4, Audit 35 section 6.4).
    over_reservation: bool,
}

/// Conservative preventive headroom kept free of the active phase for the writes a settlement still makes, not a proven upper
/// bound (Audit 36 section 9.2). It covers the sealed report and the cancellation record (each bounded at 64 KiB by the report
/// store) and four journal settlement records of 16 KiB each, but the number of journal records a settlement appends is
/// estimated, not derived, and the tree is measured after each driver tick, so the tick that crosses the line may already have
/// written more. The reservation is therefore never what keeps restoration safe: a settlement always runs to its end, and any
/// exceedance is measured and recorded as `DedicatedSlotReservationExceeded`.
pub(super) const SETTLEMENT_RESERVE_BYTES: u64 = 2 * 64 * 1024 + 4 * 16 * 1024;

impl DriverStudyAttempts {
    fn begin_slot(&mut self, case: &str, budget: SlotBudget) -> anyhow::Result<()> {
        let intent = slot_intent(&self.parent, case, budget)?;
        let slots = File::from(crate::syscall::openat_dir_nofollow(
            self.campaign.as_fd(),
            SLOTS_DIR,
        )?);
        // Never adopted: a directory that already exists means an earlier process ran this slot, and creating it fails.
        let dir = create_dir(&slots, &launch_dir_name(case))?;
        // Durable before anything could launch (Audit 35 section 6.2): once the intent exists, so does the tree's entry, so a
        // started slot with no tree after a crash provably never wrote its intent and launched nothing.
        slots.sync_all()?;
        let (journal, dispatch, evidence) = (
            create_dir(&dir, "journal")?,
            create_dir(&dir, "dispatch")?,
            create_dir(&dir, "evidence")?,
        );
        dir.sync_all()?;
        write_new(&dir, "intent.json", &serde_json::to_vec(&intent)?)?;
        self.host.set_enabled_factors(&[]);
        self.host.set_instrumentation(None);
        self.host.set_treatments(None);
        let schedule = build_schedule(&intent)?;
        let len = schedule.len();
        let journal = ResearchJournal::open(journal.into(), intent.uid, schedule)?;
        let mut driver = Driver::new(journal, intent, dispatch, evidence, len).never_retry();
        if let Some(factory) = &self.claim_verifier {
            driver.set_claim_verifier(factory());
        }
        self.slot = Some(SlotLaunch::Running(Box::new(Running {
            case: case.to_owned(),
            budget,
            driver,
            started: (self.clock)(),
            cancelled: None,
            over_reservation: false,
        })));
        Ok(())
    }

    /// Whether a dedicated slot owns a driver now: the campaign is not quiescent and may not pause.
    pub(crate) fn slot_running(&self) -> bool {
        matches!(self.slot, Some(SlotLaunch::Running(_)))
    }

    /// The campaign is cancelled or shut down while a slot runs: settle it through its own driver, as an interrupted study is
    /// (never a bare host abort, never a new launch), charge what its tree shows, and close the slot phase. `Ok(false)`: no slot
    /// was running. An unproven settlement keeps the slot and its ownership.
    pub(crate) fn abort_slot(&mut self) -> Result<bool, &'static str> {
        let Some(SlotLaunch::Running(slot)) = self.slot.as_mut() else {
            return Ok(false);
        };
        slot.driver.cancel();
        let now = self
            .override_now
            .take()
            .unwrap_or_else(|| (self.clock)())
            .max(slot.driver.last_tick_seconds().unwrap_or(0));
        match slot
            .driver
            .tick_cancelled_to_settlement(self.host.as_mut(), now)
        {
            Ok(Step::Sealed(_) | Step::Cancelled | Step::Stopped(_) | Step::Halted(_)) => {}
            _ => return Err("SettlementUnproven"),
        }
        let (case, budget, started) = (slot.case.clone(), slot.budget, slot.started);
        let cancelled = slot.cancelled.or(Some((now, None)));
        // The driver and its journal lock are released before the tree is measured.
        self.slot = Some(SlotLaunch::Closed(None));
        let spent = self.charged(&case, budget, started, cancelled, now);
        self.slot = Some(SlotLaunch::Closed(Some(SlotRun::Failed {
            code: "DedicatedSlotCancelled",
            spent,
        })));
        Ok(true)
    }

    fn tick_slot(
        &mut self,
        case: &str,
        budget: SlotBudget,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<SlotPoll> {
        match self.slot.as_mut() {
            None => self.begin_slot(case, budget)?,
            // The slot a cancellation settled: its outcome, once, for its record; the closed phase runs nothing else.
            Some(SlotLaunch::Closed(ended)) => {
                return Ok(SlotPoll::Finished(
                    ended
                        .clone()
                        .unwrap_or(SlotRun::Blocked { code: "Cancelled" }),
                ));
            }
            // Its record was not yet durable: the same outcome again, never a second run.
            Some(SlotLaunch::Finished(held, run)) => {
                anyhow::ensure!(held == case, "another dedicated slot's outcome is held");
                return Ok(SlotPoll::Finished(run.clone()));
            }
            Some(SlotLaunch::Running(_)) => {}
        }
        // The controller's own time for this tick, as a scientific attempt is ticked at.
        let now = self.override_now.take().unwrap_or_else(|| (self.clock)());
        let own_fence = &mut self.launch_fence;
        let Some(SlotLaunch::Running(slot)) = self.slot.as_mut() else {
            anyhow::bail!("no dedicated slot is running");
        };
        anyhow::ensure!(slot.case == case, "another dedicated slot is running");
        // The same fence a scientific attempt is armed behind: the runner's own, then the controller's lease transition.
        let step = slot
            .driver
            .tick_with_launch_fence(self.host.as_mut(), now, || {
                own_fence()
                    .and_then(|()| fence())
                    .map_err(|error| error.context(LaunchFenceRefused))
            })?;
        // The controller moves the lease through the slot attempt's phases as it does a scientific one's.
        self.last_step = matches!(step, Step::Running(_) | Step::Sealed(_)).then(|| step.clone());
        let Some(SlotLaunch::Running(slot)) = self.slot.as_mut() else {
            anyhow::bail!("no dedicated slot is running");
        };
        // The tree is measured on every tick, the settlement's included (Audit 35 section 6.4). A tree that cannot be measured
        // counts as past every limit.
        let bytes = launch_bytes(&self.campaign, case);
        let past = |limit: u64| {
            bytes
                .as_ref()
                .map_or(true, |bytes| bytes.is_some_and(|bytes| bytes > limit))
        };
        // Past the reservation is sticky: the settlement still runs to its end (restoration is never cut short to stay
        // within it), and the slot is recorded with what it really spent.
        slot.over_reservation |= past(budget.evidence_bytes);
        if slot.cancelled.is_none() {
            // Cancel the moment the native game is attested; once the tree leaves less than the settlement's own bounded
            // writes free, or past the reserved time, cancel without it.
            let attested = self.host.game_process();
            if attested.is_some()
                || past(
                    budget
                        .evidence_bytes
                        .saturating_sub(SETTLEMENT_RESERVE_BYTES),
                )
                || now.saturating_sub(slot.started) >= budget.active_seconds
            {
                match attested {
                    Some(target) => slot.driver.cancel_attested(target),
                    None => slot.driver.cancel(),
                }
                slot.cancelled = Some((now, attested));
            }
        }
        let executed = match step {
            Step::Waiting | Step::Running(_) | Step::SettlementPending | Step::Sealed(_) => {
                return Ok(SlotPoll::Pending);
            }
            // The driver keeps ticking toward a settlement next time; the slot keeps its ownership meanwhile.
            Step::OwnershipUnresolved(code) => {
                return Ok(SlotPoll::Finished(SlotRun::OwnershipUnresolved { code }));
            }
            Step::Halted(_) => Err("HealthHaltDuringCancellation"),
            Step::Cancelled => match slot.cancelled {
                Some((asked, Some(target))) if !slot.over_reservation => {
                    let sha256 = seal_cancellation(&self.campaign, slot, now, asked, target)?;
                    if now.saturating_sub(asked) <= CANCEL_BOUND_SECONDS {
                        Ok(sha256)
                    } else {
                        Err("CancellationExceededBound")
                    }
                }
                _ => Err("NativeGameNotAttested"),
            },
            Step::Done | Step::Expired | Step::ActiveBudgetExhausted | Step::Stopped(_) => {
                Err("CancellationNotExercised")
            }
        };
        // Terminal: release the slot's driver (and its journal lock) before charging what its own files show.
        let (started, cancelled, over) = (slot.started, slot.cancelled, slot.over_reservation);
        self.slot = None;
        let spent = self.charged(case, budget, started, cancelled, now);
        // A slot that outgrew its reserved bytes is never an executed cancellation, whatever its driver sealed.
        let executed = if over || spent.evidence_bytes > budget.evidence_bytes {
            Err("DedicatedSlotReservationExceeded")
        } else {
            executed
        };
        let run = match executed {
            Ok(evidence_sha256) => SlotRun::Executed {
                evidence_sha256,
                spent,
            },
            Err(code) => SlotRun::Failed { code, spent },
        };
        self.slot = Some(SlotLaunch::Finished(case.to_owned(), run.clone()));
        Ok(SlotPoll::Finished(run))
    }

    /// What the finished slot spent, from its own launch tree: the active time up to the cancellation, the settlement after it
    /// (never less than its journal's measured try timing shows, charged as a study's tries are), and every byte on disk. A tree
    /// that cannot be read is charged the whole reservation.
    fn charged(
        &self,
        case: &str,
        budget: SlotBudget,
        started: u64,
        cancelled: Option<(u64, Option<ChildTarget>)>,
        now: u64,
    ) -> Spent {
        let asked = cancelled.map_or(now, |(asked, _)| asked);
        let active = asked.saturating_sub(started);
        let measured = || -> anyhow::Result<Spent> {
            let slots = File::from(crate::syscall::openat_dir_nofollow(
                self.campaign.as_fd(),
                SLOTS_DIR,
            )?);
            let launch = File::from(crate::syscall::openat_dir_nofollow(
                slots.as_fd(),
                &launch_dir_name(case),
            )?);
            let intent = slot_intent(&self.parent, case, budget)?;
            let (seconds, _) = launch_charge(&launch, self.parent.uid, &self.parent, &intent)?;
            Ok(Spent {
                active_seconds: active,
                settlement_seconds: now
                    .saturating_sub(asked)
                    .max(seconds.saturating_sub(active)),
                evidence_bytes: tree_bytes(&launch)?,
            })
        };
        measured().unwrap_or(Spent {
            active_seconds: budget.active_seconds.max(active),
            settlement_seconds: budget.settlement_seconds,
            evidence_bytes: budget.evidence_bytes,
        })
    }
}

/// The cancellation's own record beside the slot's journal: what was attested, when the stop was asked and when the driver
/// sealed it settled, bound to the sealed report. Returns its digest.
fn seal_cancellation(
    campaign: &File,
    slot: &Running,
    now: u64,
    asked: u64,
    target: ChildTarget,
) -> anyhow::Result<String> {
    let report = serde_json::to_vec(&slot.driver.finalize()?)?;
    let record = serde_json::to_vec(&serde_json::json!({
        "record": RECORD,
        "case_id": slot.case,
        "intent_sha256": slot.driver.intent().digest()?,
        "pid": target.pid.as_u32(),
        "start_ticks": target.start_ticks,
        "started_at": slot.started,
        "cancel_asked_at": asked,
        "settled_at": now,
        "settle_seconds": now.saturating_sub(asked),
        "bound_seconds": CANCEL_BOUND_SECONDS,
        "report_sha256": stutter_core::hash::sha256_hex(&report),
    }))?;
    let slots = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        SLOTS_DIR,
    )?);
    let dir = File::from(crate::syscall::openat_dir_nofollow(
        slots.as_fd(),
        &launch_dir_name(&slot.case),
    )?);
    write_new(&dir, "report.json", &report)?;
    write_new(&dir, "cancellation.json", &record)?;
    Ok(stutter_core::hash::sha256_hex(&record))
}

impl SlotBackend for DriverStudyAttempts {
    fn blocked(&mut self, case_id: &str) -> Option<&'static str> {
        // A cancellation or shutdown closed the slot phase: nothing further starts.
        if matches!(self.slot, Some(SlotLaunch::Closed(_))) {
            return Some("Cancelled");
        }
        if case_id != CANCELLATION {
            return Some("BlockedNoIsolatedLongSessionProvider");
        }
        if self.running.is_some() || self.pending_end.is_some() {
            return Some("BlockedScientificStudyStillOwned");
        }
        if self.host.health_blocked() {
            return Some("BlockedHealthHalt");
        }
        self.parent.tools.is_empty().then_some("BlockedNoNativeArm")
    }

    fn poll(
        &mut self,
        case_id: &str,
        budget: SlotBudget,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<SlotPoll> {
        Ok(match self.tick_slot(case_id, budget, fence) {
            Ok(poll) => poll,
            // The controller refused the launch: its own error, handled as a refused scientific launch is (the started try
            // is settled by the controller's recovery), never the slot's terminal outcome.
            Err(error) if error.downcast_ref::<LaunchFenceRefused>().is_some() => {
                return Err(error);
            }
            Err(error) => {
                log::warn!("dedicated slot {case_id}: {error:#}");
                // An error once a launch may exist leaves the ownership to independent recovery; before that, nothing started.
                let owned = error.downcast_ref::<LaunchUnresolved>().is_some()
                    || matches!(
                        &self.slot,
                        Some(SlotLaunch::Running(slot)) if slot.driver.has_owned_attempt()
                    );
                SlotPoll::Finished(if owned {
                    SlotRun::OwnershipUnresolved {
                        code: "DedicatedSlotUnsettled",
                    }
                } else {
                    // Nothing is owned: release the driver (and its journal lock) and charge what preparation left.
                    self.slot = None;
                    let run = SlotRun::Failed {
                        code: "DedicatedSlotRefused",
                        spent: refused_spend(&self.campaign, case_id, budget),
                    };
                    self.slot = Some(SlotLaunch::Finished(case_id.to_owned(), run.clone()));
                    run
                })
            }
        })
    }

    fn recorded(&mut self, case_id: &str) {
        match &self.slot {
            Some(SlotLaunch::Finished(held, _)) if held == case_id => self.slot = None,
            Some(SlotLaunch::Closed(Some(_))) => self.slot = Some(SlotLaunch::Closed(None)),
            _ => {}
        }
    }
}

/// The controller refused the slot's launch at its fence.
#[derive(Debug)]
pub(crate) struct LaunchFenceRefused;

impl std::fmt::Display for LaunchFenceRefused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the controller's launch fence refused the dedicated slot")
    }
}

/// The bytes of a slot's launch tree now; `Ok(None)` when no tree was created.
fn launch_bytes(campaign: &File, case: &str) -> anyhow::Result<Option<u64>> {
    let not_found = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    let slots = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), SLOTS_DIR) {
        Ok(dir) => File::from(dir),
        Err(error) if not_found(&error) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match crate::syscall::openat_dir_nofollow(slots.as_fd(), &launch_dir_name(case)) {
        Ok(dir) => Ok(Some(tree_bytes(&File::from(dir))?)),
        Err(error) if not_found(&error) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// What a slot refused before owning anything spent: nothing if it created nothing; otherwise every byte its tree holds and,
/// since its time is not measured, the whole reserved time; an unreadable tree is charged the whole reservation. Never less
/// than replay will find on disk.
fn refused_spend(campaign: &File, case: &str, budget: SlotBudget) -> Spent {
    match launch_bytes(campaign, case) {
        Ok(None) => Spent::default(),
        Ok(Some(evidence_bytes)) => Spent {
            active_seconds: budget.active_seconds,
            settlement_seconds: budget.settlement_seconds,
            evidence_bytes,
        },
        Err(_) => Spent {
            active_seconds: budget.active_seconds,
            settlement_seconds: budget.settlement_seconds,
            evidence_bytes: budget.evidence_bytes,
        },
    }
}
