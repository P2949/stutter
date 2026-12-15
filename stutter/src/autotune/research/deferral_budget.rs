//! What a budget deferral was decided from (A45-11): the attempts the study needed and the attempts the campaign had
//! left. A pilot needs only as many attempts as the arms that survived screening, so a verifier that assumes every
//! declared tool survived could not tell a justified deferral from an unjustified one; recording the need makes the
//! decision recomputable without inflating or inventing availability.

use serde::{Deserialize, Serialize};

use super::{
    child_study::{ChildStudy, Stage},
    pilot_rule::pilot_attempts,
};

pub(crate) const REASON: &str = "DeferredBudget";
/// The most arms a pilot schedule is considered over (the research programme has six sources).
const MAX_ARMS: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetFacts {
    /// What the study needed to run: a pilot's balanced schedule over the arms it really had, otherwise its minimum.
    pub needed: u32,
    /// What the campaign had left when the study's turn came.
    pub left: u32,
}

impl BudgetFacts {
    /// The least a plan-level deferral can rest on: a pilot is only deferred without screening when not even two arms fit.
    pub fn from_plan(study: &ChildStudy, left: u32) -> Self {
        let needed = if study.stage == Stage::Pilot {
            pilot_attempts(2)
        } else {
            study.min_attempts
        };
        Self { needed, left }
    }

    /// Whether these facts justify deferring `study`: the need exceeds what was left, and is a need the study could
    /// have (its minimum, or for a pilot anything from two arms up to every declared tool). `available` is what the
    /// ledger's own accounting says was left, when it has a limit: a deferral may not claim less than that.
    pub fn justify(&self, study: &ChildStudy, available: Option<u32>) -> anyhow::Result<()> {
        let possible = if study.stage == Stage::Pilot {
            // Only a balanced schedule over some whole number of arms is a need: every arm runs the same count, so the
            // numbers between two valid schedules (a "9" where two arms need 8) belong to no arm set at all (A46-12).
            (2..=MAX_ARMS).any(|arms| {
                let schedule = pilot_attempts(arms);
                schedule == self.needed && schedule <= study.min_attempts.max(pilot_attempts(2))
            })
        } else {
            self.needed == study.min_attempts
        };
        anyhow::ensure!(
            possible,
            "a budget deferral names a need the study cannot have"
        );
        anyhow::ensure!(
            self.needed > self.left,
            "a budget deferral contradicts the attempts left"
        );
        anyhow::ensure!(
            available.is_none_or(|available| self.left >= available),
            "a budget deferral understates the attempts left"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autotune::research::child_study::Profile;

    fn study(stage: Stage, min: u32) -> ChildStudy {
        ChildStudy {
            profile: Profile::Cpu,
            stage,
            min_attempts: min,
            depends_on: Vec::new(),
            study_sha256: "0".repeat(64),
        }
    }

    #[test]
    fn a_pilot_with_two_viable_arms_is_not_deferred_while_eight_attempts_are_left() {
        let pilot = study(Stage::Pilot, pilot_attempts(6));
        let two = BudgetFacts {
            needed: pilot_attempts(2),
            left: pilot_attempts(2),
        };
        assert!(two.justify(&pilot, Some(pilot_attempts(2))).is_err());
        let short = BudgetFacts {
            needed: pilot_attempts(2),
            left: pilot_attempts(2) - 1,
        };
        assert!(short.justify(&pilot, Some(pilot_attempts(2) - 1)).is_ok());
        // Inflating the need or hiding availability is refused.
        let inflated = BudgetFacts {
            needed: pilot_attempts(6) + 1,
            left: 0,
        };
        assert!(inflated.justify(&pilot, None).is_err());
        assert!(short.justify(&pilot, Some(pilot_attempts(2) + 4)).is_err());
    }

    /// A need must be a balanced schedule of some whole number of arms (8, 9, 16, 25 or 36 for two to six arms), never a
    /// number between them.
    #[test]
    fn only_a_balanced_schedule_over_a_whole_number_of_arms_is_a_possible_need() {
        let pilot = study(Stage::Pilot, pilot_attempts(6));
        let facts = |needed: u32| BudgetFacts { needed, left: 0 };
        assert_eq!(pilot_attempts(2), 8);
        assert_eq!(pilot_attempts(6), 36);
        for arms in 2..=6 {
            assert!(
                facts(pilot_attempts(arms)).justify(&pilot, Some(0)).is_ok(),
                "{arms} arms"
            );
        }
        for impossible in [0, 1, 7, 10, 35, 37] {
            assert!(
                facts(impossible).justify(&pilot, Some(0)).is_err(),
                "{impossible}"
            );
        }
        // More arms than the pilot declared is not a need it could have.
        let small = study(Stage::Pilot, pilot_attempts(3));
        assert!(facts(pilot_attempts(4)).justify(&small, Some(0)).is_err());
    }

    #[test]
    fn a_plain_study_is_deferred_only_at_its_minimum() {
        let plain = study(Stage::Confirm, 10);
        assert!(
            BudgetFacts {
                needed: 10,
                left: 9
            }
            .justify(&plain, Some(9))
            .is_ok()
        );
        assert!(
            BudgetFacts {
                needed: 11,
                left: 9
            }
            .justify(&plain, None)
            .is_err()
        );
        assert!(
            BudgetFacts {
                needed: 10,
                left: 10
            }
            .justify(&plain, None)
            .is_err()
        );
    }
}
