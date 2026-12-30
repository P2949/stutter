//! The host facts a new admission rests on, and what status says of them (Audit 36 sections 6.2 and 6.3). Facts are only ever
//! the current inventory's: retirement discards whatever was collected before the campaign it ends, so only a fresh observation
//! can make the controller ready again, and each change of blocker is logged once rather than every repeated inventory.
use super::{CampaignFacts, ResearchCoordinator};

/// When the host facts were last looked for and last found, and whether the refresh is running.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AdmissionStatus {
    pub(super) last_attempt_unix: Option<u64>,
    pub(super) last_success_unix: Option<u64>,
    pub(super) refresh_active: bool,
}

/// The blocker shown between a retirement and the first fresh inventory after it.
pub(super) const REFRESH_PENDING: &str = "BlockedHostRefreshPending";

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl ResearchCoordinator {
    pub(in crate::autotune::runtime) fn set_host_context(
        &mut self,
        result: Result<CampaignFacts, crate::autotune::research::host::HostFactsError>,
    ) {
        if self.submitted {
            return;
        }
        let now = now_unix();
        self.admission.last_attempt_unix = Some(now);
        let before = self.context_blocker;
        match result {
            Ok(mut facts) => {
                facts.mutable_action_present = self.mutable_action_present;
                self.facts = Some(facts);
                self.context_blocker = "Ready";
                self.admission.last_success_unix = Some(now);
            }
            Err(error) => {
                self.facts = None;
                self.context_blocker = error.code;
            }
        }
        if self.context_blocker != before {
            log::warn!(
                "research admission context {before} -> {}",
                self.context_blocker
            );
        }
    }

    /// A campaign that is not commissioning starts only on a qualified deployment (G8, PLAN P11): refusing it here
    /// means no lease is written and no launch is ever requested. Anything that cannot be judged is not qualified.
    pub(super) fn deployment_refusal(
        &self,
        intent: &crate::autotune::research::ResearchIntentV1,
        digest: &str,
    ) -> Option<&'static str> {
        use crate::autotune::research::deploy_receipt;
        // Commissioning runs before the deployment is qualified, so it is not given the long real sessions.
        if intent.commissioning
            && (intent.long_work_unit.is_some() || intent.long_attempt_seconds.is_some())
        {
            return Some("BlockedCommissioningScope");
        }
        if intent.commissioning || !self.launch_gate_enforced {
            return None;
        }
        let qualified = self
            .judged_receipts(digest, intent.uid)
            .ok()
            .zip(deploy_receipt::own_binary_sha256())
            .is_some_and(|(judged, own)| {
                deploy_receipt::deployment(
                    &judged.root,
                    &own,
                    judged.boot_id.as_deref(),
                    judged.now_unix,
                    Some(deploy_receipt::CampaignBinding::for_this_build(
                        &intent.source_sha256,
                    )),
                )
                .blockers()
                .is_empty()
            });
        (!qualified).then_some("BlockedDeploymentUnqualified")
    }

    /// Discard every host fact collected before now: the next admission waits for a fresh inventory.
    pub(super) fn invalidate_host_context(&mut self) {
        self.facts = None;
        if self.context_blocker != REFRESH_PENDING {
            log::warn!(
                "research admission context {} -> {REFRESH_PENDING}",
                self.context_blocker
            );
        }
        self.context_blocker = REFRESH_PENDING;
        self.admission.last_success_unix = None;
    }

    pub(in crate::autotune::runtime) fn set_refresh_active(&mut self, active: bool) {
        self.admission.refresh_active = active;
    }

    /// The private status of admission: the current blocker, the inventory's times and whether it is refreshing.
    pub(super) fn admission_json(&self) -> serde_json::Value {
        serde_json::json!({
            "blocker": self.context_blocker,
            "last_attempt_unix": self.admission.last_attempt_unix,
            "last_success_unix": self.admission.last_success_unix,
            "refresh_active": self.admission.refresh_active,
        })
    }
}
