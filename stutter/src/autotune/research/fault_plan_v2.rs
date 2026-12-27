//! Version 2 of the G6 obligation plan, chosen only by a new admission (`ResearchIntentV1::obligation_plan == Some(2)`).
//! Version 1 stays exactly as it was for every old header and frozen plan. Version 2 stops tying the dedicated native launch
//! cancellation to a comparable scene: an authorized native game launch and a bounded cancellation envelope are enough, while the
//! isolated focus interruption keeps its stricter long-session requirements.
use super::{ObligationDisposition, records::CANCEL_BOUND_SECONDS};

/// The plan version a new admission asks for, or a refusal for any version this build does not know.
pub(super) fn is_v2(intent: &crate::autotune::research::ResearchIntentV1) -> anyhow::Result<bool> {
    match intent.obligation_plan {
        None => Ok(false),
        Some(2 | 3) => Ok(true),
        Some(_) => anyhow::bail!("unknown fault obligation plan version"),
    }
}

/// Whether the admission asked for version 3: version 2's two dedicated slots, with every reservation checked together.
pub(super) fn is_v3(intent: &crate::autotune::research::ResearchIntentV1) -> bool {
    intent.obligation_plan == Some(3)
}

/// Version 3 reserves dedicated slots only if the reservations fit the intent *together*: the attempts, active plus settlement
/// seconds and evidence of all of them, leaving the scientific work at least two attempts, some active time and its own evidence.
/// The later slot is deferred first, then the earlier; nothing is trimmed and no subtraction saturates into a pass.
pub(super) fn fit_cumulative(
    intent: &crate::autotune::research::ResearchIntentV1,
    obligations: &mut [super::ObligationV1],
) {
    let fits = |obligations: &[super::ObligationV1]| -> bool {
        let sum = |value: fn(&super::ObligationV1) -> u64| {
            obligations
                .iter()
                .try_fold(0u64, |total, one| total.checked_add(value(one)))
        };
        let (attempts, active, evidence) = (
            sum(|one| u64::from(one.reserved_attempts)),
            sum(|one| {
                one.reserved_active_seconds
                    .saturating_add(one.reserved_settlement_seconds)
            }),
            sum(|one| one.reserved_evidence_bytes),
        );
        matches!((attempts, active, evidence), (Some(a), Some(s), Some(e))
            if a.checked_add(2).is_some_and(|need| need <= u64::from(intent.max_attempts))
                && s < u64::from(intent.max_active_seconds)
                && e < intent.max_evidence_bytes)
    };
    for case_id in [
        "focus_interruption_cancels_and_restores",
        "launch_cancellation_bounded",
    ] {
        if fits(obligations) {
            return;
        }
        if let Some(one) = obligations.iter_mut().find(|one| one.case_id == case_id) {
            one.disposition = ObligationDisposition::DeferredBudget;
            (one.reserved_attempts, one.reserved_active_seconds) = (0, 0);
            (one.reserved_evidence_bytes, one.reserved_settlement_seconds) = (0, 0);
        }
    }
}

impl super::ObligationPlanV1 {
    pub fn scientific_attempt_limit(&self, intent: &super::super::ResearchIntentV1) -> u32 {
        intent.max_attempts.saturating_sub(self.reserved_attempts)
    }

    pub fn scientific_active_seconds(&self, intent: &super::super::ResearchIntentV1) -> u32 {
        u64::from(intent.max_active_seconds)
            .saturating_sub(
                self.reserved_active_seconds
                    .saturating_add(self.reserved_settlement_seconds),
            )
            .min(u64::from(u32::MAX)) as u32
    }

    pub fn scientific_evidence_bytes(&self, intent: &super::super::ResearchIntentV1) -> u64 {
        intent
            .max_evidence_bytes
            .saturating_sub(self.reserved_evidence_bytes)
    }
}

/// The dedicated native cancellation slot: one attempt bounded by the intent's own short attempt limit plus the cancellation
/// settlement bound. It never needs a long window or a scene, and gains no authority beyond the one authorized attempt.
pub(super) fn native_slot(
    intent: &crate::autotune::research::ResearchIntentV1,
    evidence_fits: bool,
) -> (ObligationDisposition, u64) {
    let active = u64::from(intent.max_attempt_seconds);
    let fits = intent.max_attempts >= 2
        && active != 0
        && (active + CANCEL_BOUND_SECONDS) <= u64::from(intent.max_active_seconds)
        && evidence_fits;
    if fits {
        (ObligationDisposition::DedicatedLongSlot, active)
    } else {
        (ObligationDisposition::DeferredBudget, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{ObligationPlanV1, REQUIRED_CLASSES},
        *,
    };

    fn intent(version: Option<u32>) -> crate::autotune::research::ResearchIntentV1 {
        let mut intent = crate::autotune::research::tests::intent();
        intent.max_attempts = 12;
        intent.max_attempt_seconds = 600;
        intent.max_active_seconds = 3_500;
        intent.max_evidence_bytes = 20 * 1024 * 1024 * 1024;
        intent.obligation_plan = version;
        intent
    }

    fn slot<'a>(plan: &'a ObligationPlanV1, class: &str) -> &'a super::super::ObligationV1 {
        plan.obligations
            .iter()
            .find(|one| one.case_id == class)
            .unwrap()
    }

    #[test]
    fn a_plan_without_a_version_is_the_original_plan_and_reserves_no_dedicated_slot_without_a_long_window()
     {
        let plan = ObligationPlanV1::for_intent(&intent(None)).unwrap();
        assert_eq!(plan.schema, 1);
        assert_eq!(
            slot(&plan, "launch_cancellation_bounded").disposition,
            ObligationDisposition::BlockedNoLongAttemptAuthorization
        );
        assert_eq!(plan.reserved_attempts, 0);
    }

    #[test]
    fn version_two_reserves_the_native_cancellation_without_a_long_window_or_scene_and_leaves_focus_blocked()
     {
        let plan = ObligationPlanV1::for_intent(&intent(Some(2))).unwrap();
        assert_eq!(plan.schema, 2);
        let native = slot(&plan, "launch_cancellation_bounded");
        assert_eq!(native.disposition, ObligationDisposition::DedicatedLongSlot);
        assert_eq!(native.reserved_attempts, 1);
        assert_eq!(native.reserved_active_seconds, 600);
        assert_eq!(native.reserved_settlement_seconds, CANCEL_BOUND_SECONDS);
        assert_eq!(
            slot(&plan, "focus_interruption_cancels_and_restores").disposition,
            ObligationDisposition::BlockedNoLongAttemptAuthorization
        );
        assert_eq!(plan.reserved_attempts, 1);
        assert_eq!(plan.reserved_active_seconds, 600);
        // No other obligation gained a reservation, so no further fault authority is implied.
        assert!(REQUIRED_CLASSES.iter().all(|class| {
            *class == "launch_cancellation_bounded" || slot(&plan, class).reserved_attempts == 0
        }));
    }

    #[test]
    fn version_two_defers_when_the_budget_cannot_hold_the_slot_and_an_unknown_version_refuses() {
        let mut tight = intent(Some(2));
        tight.max_active_seconds = 700;
        let plan = ObligationPlanV1::for_intent(&tight).unwrap();
        assert_eq!(
            slot(&plan, "launch_cancellation_bounded").disposition,
            ObligationDisposition::DeferredBudget
        );
        assert_eq!(plan.reserved_attempts, 0);
        let mut few = intent(Some(2));
        few.max_attempts = 1;
        assert_eq!(
            slot(
                &ObligationPlanV1::for_intent(&few).unwrap(),
                "launch_cancellation_bounded"
            )
            .disposition,
            ObligationDisposition::DeferredBudget
        );
        assert!(ObligationPlanV1::for_intent(&intent(Some(4))).is_err());
        assert!(intent(Some(4)).validate().is_err());
        assert_ne!(
            intent(None).digest().unwrap(),
            intent(Some(2)).digest().unwrap()
        );
    }
}

#[cfg(test)]
mod v3_tests {
    use super::super::{ObligationDisposition as D, ObligationPlanV1};

    fn intent(active: u32) -> crate::autotune::research::ResearchIntentV1 {
        let mut intent = crate::autotune::research::tests::intent();
        intent.max_attempts = 12;
        intent.max_attempt_seconds = 600;
        intent.max_active_seconds = active;
        intent.max_evidence_bytes = 20 * 1024 * 1024 * 1024;
        intent.long_attempt_seconds = Some(1_200);
        intent.long_work_unit = Some(crate::autotune::research::long_session::LongWorkUnit {
            id: "fixture-route".into(),
            duration_seconds: 1_200,
            definition_sha256: "ab".repeat(32),
            route_sha256: "cd".repeat(32),
            script_sha256: "ef".repeat(32),
            helper_sha256: Some("12".repeat(32)),
            destination_sha256: None,
            scene: Some(crate::autotune::research::scene_witness::SceneContract {
                provider: "fixture".into(),
                scene_sha256: "34".repeat(32),
                route_markers: vec!["marker".into()],
                load_deadline_seconds: 120,
                max_silence_seconds: 60,
                max_progress_gap_seconds: 600,
            }),
        });
        intent.obligation_plan = Some(3);
        intent
    }

    fn disposition(plan: &ObligationPlanV1, class: &str) -> D {
        plan.obligations
            .iter()
            .find(|one| one.case_id == class)
            .unwrap()
            .disposition
    }

    #[test]
    fn version_three_is_its_own_schema_and_keeps_versions_one_and_two_unchanged() {
        let v3 = ObligationPlanV1::for_intent(&intent(3_500)).unwrap();
        assert_eq!(v3.schema, 3);
        let mut two = intent(3_500);
        two.obligation_plan = Some(2);
        assert_eq!(ObligationPlanV1::for_intent(&two).unwrap().schema, 2);
        let mut three = intent(3_500);
        three.obligation_plan = Some(4);
        assert!(three.validate().is_err());
    }

    #[test]
    fn version_three_defers_the_later_slot_when_the_slots_do_not_fit_together() {
        // Each slot fits the active budget alone (1_200+C, 600+C) but together they leave nothing for the science.
        let plan = ObligationPlanV1::for_intent(&intent(3_500)).unwrap();
        assert_eq!(
            disposition(&plan, "launch_cancellation_bounded"),
            D::DedicatedLongSlot
        );
        assert_eq!(
            disposition(&plan, "focus_interruption_cancels_and_restores"),
            D::DedicatedLongSlot
        );
        let both = plan.reserved_active_seconds + plan.reserved_settlement_seconds;
        let tight = ObligationPlanV1::for_intent(&intent(u32::try_from(both).unwrap())).unwrap();
        assert_eq!(
            disposition(&tight, "focus_interruption_cancels_and_restores"),
            D::DeferredBudget
        );
        assert_eq!(
            disposition(&tight, "launch_cancellation_bounded"),
            D::DedicatedLongSlot
        );
        assert!(tight.reserved_active_seconds + tight.reserved_settlement_seconds < both);
    }
}
