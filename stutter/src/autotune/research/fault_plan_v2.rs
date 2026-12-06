//! Version 2 of the G6 obligation plan, chosen only by a new admission (`ResearchIntentV1::obligation_plan == Some(2)`).
//! Version 1 stays exactly as it was for every old header and frozen plan. Version 2 stops tying the dedicated native launch
//! cancellation to a comparable scene: an authorized native game launch and a bounded cancellation envelope are enough, while the
//! isolated focus interruption keeps its stricter long-session requirements.
use super::{ObligationDisposition, records::CANCEL_BOUND_SECONDS};

/// The plan version a new admission asks for, or a refusal for any version this build does not know.
pub(super) fn is_v2(intent: &crate::autotune::research::ResearchIntentV1) -> anyhow::Result<bool> {
    match intent.obligation_plan {
        None => Ok(false),
        Some(2) => Ok(true),
        Some(_) => anyhow::bail!("unknown fault obligation plan version"),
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
        assert!(ObligationPlanV1::for_intent(&intent(Some(3))).is_err());
        assert!(intent(Some(3)).validate().is_err());
        assert_ne!(
            intent(None).digest().unwrap(),
            intent(Some(2)).digest().unwrap()
        );
    }
}
