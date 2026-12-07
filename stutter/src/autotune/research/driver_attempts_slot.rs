//! The dedicated cancellation slot over the campaign's own host (Audit 32 section 4). After every scientific study is decided,
//! the reserved `launch_cancellation_bounded` slot launches the native game once through the ordinary journalled `Driver` (the
//! same launch fence, idle, health, deadline and ownership checks, and the same claim settlement verifier), cancels it as soon
//! as the host attests the game process, and keeps ticking until the driver seals the cancellation with its own settlement. The
//! slot's attempt is its own one-attempt, action-free child intent with its own journal: never a scientific arm, never a
//! retry, and no authority beyond its reservation. Each call is one bounded tick; the controller's tick is never held.
use std::{fs::File, os::fd::AsFd};

use super::{DriverStudyAttempts, create_dir};
use crate::autotune::research::{
    ResearchIntentV1, ResearchJournal,
    action_child::ChildTarget,
    driver::{Driver, LaunchUnresolved, Step, build_schedule},
    fault_matrix::{
        dedicated_slots::{SlotBackend, SlotBudget, SlotPoll, SlotRun, Spent},
        records::CANCEL_BOUND_SECONDS,
    },
    report_store::write_new,
};

/// The one dedicated case this backend can run; every other one needs a provider this host does not have.
pub(crate) const CANCELLATION: &str = "launch_cancellation_bounded";
const SLOTS_DIR: &str = "dedicated-slots";
const RECORD: &str = "dedicated-cancellation/v1";

/// The dedicated slot running after the scientific studies (`DriverStudyAttempts::slot`): its driver and what was observed.
pub(super) struct SlotLaunch {
    case: String,
    driver: Driver,
    started: u64,
    /// When the cancellation was asked, and the process attested then (`None`: the budget ran out first).
    cancelled: Option<(u64, Option<ChildTarget>)>,
}

/// The slot's own child intent: the campaign's first authorized arm launched once, supervised and non-measuring, with no
/// action or factor, bounded by the slot's reservation and bound to the case.
fn slot_intent(
    parent: &ResearchIntentV1,
    case: &str,
    budget: SlotBudget,
) -> anyhow::Result<ResearchIntentV1> {
    let tool = parent
        .tools
        .first()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no authorized native arm"))?;
    let active = u32::try_from(budget.active_seconds)?;
    anyhow::ensure!(active > 0, "the slot reserved no active time");
    let mut intent = parent.clone();
    // One supervised, non-measuring native launch of that arm: the initialization schedule, not a comparison.
    intent.prefix_init_arms = vec![tool.source];
    intent.tools = vec![tool];
    intent.factors.clear();
    intent.actions.clear();
    intent.native_values.clear();
    intent.max_attempts = 1;
    intent.max_owned_pressure_seconds_per_study = 0;
    intent.max_active_seconds = active;
    intent.max_attempt_seconds = parent.max_attempt_seconds.min(active);
    intent.max_evidence_bytes = budget.evidence_bytes;
    intent.long_attempt_seconds = None;
    intent.long_work_unit = None;
    intent.confirmation_rule = None;
    intent.treatment = None;
    intent.initialization = true;
    intent.diagnosis_cases = false;
    intent.compile_case = None;
    intent.child_study_sha256 = Some(stutter_core::hash::sha256_hex(
        format!("{}:{case}", parent.digest()?).as_bytes(),
    ));
    intent.validate()?;
    Ok(intent)
}

impl DriverStudyAttempts {
    fn begin_slot(&mut self, case: &str, budget: SlotBudget) -> anyhow::Result<()> {
        let intent = slot_intent(&self.parent, case, budget)?;
        let slots = File::from(crate::syscall::openat_dir_nofollow(
            self.campaign.as_fd(),
            SLOTS_DIR,
        )?);
        // Never adopted: a directory that already exists means an earlier process ran this slot, and creating it fails.
        let dir = create_dir(&slots, &format!("{case}.launch"))?;
        let (journal, dispatch, evidence) = (
            create_dir(&dir, "journal")?,
            create_dir(&dir, "dispatch")?,
            create_dir(&dir, "evidence")?,
        );
        write_new(&dir, "intent.json", &serde_json::to_vec(&intent)?)?;
        self.host.set_enabled_factors(&[]);
        self.host.set_treatments(None);
        let schedule = build_schedule(&intent)?;
        let len = schedule.len();
        let journal = ResearchJournal::open(journal.into(), intent.uid, schedule)?;
        let mut driver = Driver::new(journal, intent, dispatch, evidence, len);
        if let Some(factory) = &self.claim_verifier {
            driver.set_claim_verifier(factory());
        }
        self.slot = Some(SlotLaunch {
            case: case.to_owned(),
            driver,
            started: (self.clock)(),
            cancelled: None,
        });
        Ok(())
    }

    fn tick_slot(&mut self, case: &str, budget: SlotBudget) -> anyhow::Result<SlotPoll> {
        if self.slot.is_none() {
            self.begin_slot(case, budget)?;
        }
        let now = (self.clock)();
        let fence = &mut self.launch_fence;
        let Some(slot) = self.slot.as_mut().filter(|slot| slot.case == case) else {
            anyhow::bail!("another dedicated slot is running");
        };
        let step = slot
            .driver
            .tick_with_launch_fence(self.host.as_mut(), now, fence)?;
        if slot.cancelled.is_none() {
            // Cancel the moment the native game is attested; past the reservation, cancel without it.
            let attested = self.host.game_process();
            if attested.is_some() || now.saturating_sub(slot.started) >= budget.active_seconds {
                slot.driver.cancel();
                slot.cancelled = Some((now, attested));
            }
        }
        let run = match step {
            Step::Waiting | Step::Running(_) | Step::Sealed(_) => return Ok(SlotPoll::Pending),
            Step::OwnershipUnresolved(code) => SlotRun::OwnershipUnresolved { code },
            Step::Halted(_) => SlotRun::Failed {
                code: "HealthHaltDuringCancellation",
                spent: spent_of(slot, now, 0),
            },
            Step::Cancelled => match slot.cancelled {
                Some((asked, Some(target))) => {
                    let (sha256, bytes) =
                        seal_cancellation(&self.campaign, slot, now, asked, target)?;
                    let spent = spent_of(slot, now, bytes);
                    if now.saturating_sub(asked) <= CANCEL_BOUND_SECONDS {
                        SlotRun::Executed {
                            evidence_sha256: sha256,
                            spent,
                        }
                    } else {
                        SlotRun::Failed {
                            code: "CancellationExceededBound",
                            spent,
                        }
                    }
                }
                _ => SlotRun::Failed {
                    code: "NativeGameNotAttested",
                    spent: spent_of(slot, now, 0),
                },
            },
            Step::Done | Step::Expired | Step::ActiveBudgetExhausted | Step::Stopped(_) => {
                SlotRun::Failed {
                    code: "CancellationNotExercised",
                    spent: spent_of(slot, now, 0),
                }
            }
        };
        Ok(SlotPoll::Finished(run))
    }
}

/// The cancellation's own record beside the slot's journal: what was attested, when the stop was asked and when the driver
/// sealed it settled, bound to the sealed report. Returns its digest and size.
fn seal_cancellation(
    campaign: &File,
    slot: &SlotLaunch,
    now: u64,
    asked: u64,
    target: ChildTarget,
) -> anyhow::Result<(String, u64)> {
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
        &format!("{}.launch", slot.case),
    )?);
    write_new(&dir, "report.json", &report)?;
    write_new(&dir, "cancellation.json", &record)?;
    let bytes = u64::try_from(report.len() + record.len())?;
    Ok((stutter_core::hash::sha256_hex(&record), bytes))
}

fn spent_of(slot: &SlotLaunch, now: u64, evidence_bytes: u64) -> Spent {
    let asked = slot.cancelled.map_or(now, |(asked, _)| asked);
    Spent {
        active_seconds: asked.saturating_sub(slot.started),
        settlement_seconds: now.saturating_sub(asked),
        evidence_bytes,
    }
}

impl SlotBackend for DriverStudyAttempts {
    fn blocked(&mut self, case_id: &str) -> Option<&'static str> {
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

    fn poll(&mut self, case_id: &str, budget: SlotBudget) -> SlotPoll {
        match self.tick_slot(case_id, budget) {
            Ok(poll) => poll,
            Err(error) => {
                log::warn!("dedicated slot {case_id}: {error:#}");
                // An error once a launch may exist leaves the ownership to independent recovery; before that, nothing started.
                let owned = error.downcast_ref::<LaunchUnresolved>().is_some()
                    || self
                        .slot
                        .as_ref()
                        .is_some_and(|slot| slot.driver.has_owned_attempt());
                SlotPoll::Finished(if owned {
                    SlotRun::OwnershipUnresolved {
                        code: "DedicatedSlotUnsettled",
                    }
                } else {
                    SlotRun::Failed {
                        code: "DedicatedSlotRefused",
                        spent: Spent::default(),
                    }
                })
            }
        }
    }
}
