//! Read-only, explicitly incomplete campaign status.
#[cfg(feature = "wayland-probe")]
use std::time::Duration;

use super::{ResearchCoordinator, response};

impl ResearchCoordinator {
    /// Retrying an identical authenticated intent only returns existing state; it cannot create
    /// another lease or broaden authority. This lets a client resolve a lost acknowledgement.
    pub(super) fn retry_submission_status(
        &self,
        intent: &crate::autotune::research::ResearchIntentV1,
        peer_uid: u32,
    ) -> String {
        if intent.uid != peer_uid {
            return response("denied", "WrongUser");
        }
        let Ok(digest) = intent.digest() else {
            return response("denied", "InvalidIntent");
        };
        let existing = self
            .active
            .as_ref()
            .map(|active| active.intent_sha256.as_str())
            .or_else(|| {
                self.terminal
                    .as_ref()
                    .map(|terminal| terminal.intent_sha256.as_str())
            });
        if existing == Some(digest.as_str()) {
            self.status()
        } else {
            response("denied", "SingleCampaignLimit")
        }
    }

    /// The resident's own facts, from which a fresh intent is built (PLAN N-04): the exact values admission compares. Without
    /// them the answer names why they could not be produced.
    pub(super) fn facts_response(&self) -> String {
        match &self.facts {
            Some(facts) => serde_json::json!({ "status": "ok", "facts": facts }).to_string() + "\n",
            None => response("blocked", self.context_blocker),
        }
    }

    pub(super) fn status(&self) -> String {
        if self.pending_terminal.is_some() {
            return response("blocked", "TerminalSettlementPending");
        }
        if let Some(active) = &self.active {
            if let Some(code) = self.storage_blocker {
                return response("blocked", code);
            }
            #[cfg(feature = "wayland-probe")]
            let desktop_idle = serde_json::to_value(
                if self.desktop_idle.observation.0.elapsed() <= Duration::from_secs(3) {
                    self.desktop_idle.observation.1
                } else {
                    crate::autotune::research::desktop_idle::DesktopIdleObservation::Unknown
                },
            )
            .unwrap_or(serde_json::Value::Null);
            #[cfg(not(feature = "wayland-probe"))]
            let desktop_idle = serde_json::json!("unavailable");
            // A driver exists only when the production host was built, which required a logged-in
            // Steam client and the account's own launch record for the game (weaker than a license
            // proof). Without one nothing can launch.
            let (execution, authentication, entitlement) = if self.driver.is_some() {
                ("HostConfigured", "ClientLoggedIn", "AccountLaunchRecord")
            } else {
                ("BlockedSteamAutomation", "Unverified", "Unverified")
            };
            return serde_json::json!({
                "status": "ok",
                "phase": active.lease.phase(),
                "intent_sha256": active.intent_sha256,
                "execution": execution,
                "steam_authentication": authentication,
                "game_entitlement": entitlement,
                "desktop_idle_observation": desktop_idle,
            })
            .to_string()
                + "\n";
        }
        if let Some(terminal) = &self.terminal {
            return serde_json::json!({
                "status": if self.terminal_recheck_pending || terminal.finalization_verified == Some(false) { "blocked" } else { "ok" },
                "phase": terminal.phase,
                "intent_sha256": terminal.intent_sha256,
                "code": terminal.code,
                "report_persisted": terminal.report_persisted,
                "finalization_verified": terminal.finalization_verified,
                "primary_cause": terminal.primary_cause,
                "finalization_pending": self.terminal_recheck_pending,
            })
            .to_string()
                + "\n";
        }
        if self.submitted {
            return response("blocked", "CampaignTerminal");
        }
        if let Some(code) = self.storage_blocker {
            // A historical campaign that is not yet settled says what is missing, so the fence is never a silent one.
            if let Some(detail) = self.historical_detail() {
                return serde_json::json!({ "status": "blocked", "code": code, "detail": detail })
                    .to_string()
                    + "\n";
            }
            return response("blocked", code);
        }
        if let Some(facts) = &self.facts {
            if facts.validation_override_present || facts.mutable_action_present {
                return response("blocked", "BlockedMutationSlot");
            }
            return serde_json::json!({
                "status": "idle",
                "code": "ReadyForIntent",
                "execution": "BlockedSteamAutomation",
                "steam_authentication": "Unverified",
                "game_entitlement": "Unverified",
                "facts": facts,
            })
            .to_string()
                + "\n";
        }
        serde_json::json!({
            "status": "idle",
            "code": self.context_blocker,
            "admission": self.admission_json(),
        })
        .to_string()
            + "\n"
    }
}

impl ResearchCoordinator {
    /// A full reconstruction re-reads every sealed file and holds the coordinator for as long as that takes, so it
    /// waits until no campaign is being driven; the driver's health sampling and settlement never wait behind it.
    pub(super) fn verify_response(&self, uid: u32) -> String {
        if self.driver.is_some() {
            return response("blocked", "VerificationDeferredCampaignLive");
        }
        self.report_response(true, uid)
    }
}

/// A reply no client would read whole is refused here by name, with the sealed file of the campaign directory that
/// holds the evidence: the written bundle, or the stored report.
pub(super) fn bounded(reply: String) -> String {
    if reply.len() <= crate::autotune::research::MAX_RESPONSE_BYTES {
        return reply;
    }
    let body: serde_json::Value = serde_json::from_str(&reply).unwrap_or_default();
    let sealed = body["bundle"]["name"]
        .as_str()
        .or_else(|| (!body["report"].is_null()).then_some("report.json"));
    match sealed {
        Some(name) => {
            serde_json::json!({
                "status": "blocked", "code": "ResponseTooLarge", "sealed_file": name
            })
            .to_string()
                + "\n"
        }
        None => response("blocked", "ResponseTooLarge"),
    }
}

#[cfg(test)]
mod bounded_tests {
    use super::bounded;
    use crate::autotune::research::MAX_RESPONSE_BYTES;

    #[test]
    fn a_reply_over_the_frame_limit_is_refused_by_name_and_a_large_one_under_it_is_sent() {
        let report = "x".repeat(10 * 1024);
        assert_eq!(bounded(report.clone()), report);
        let reply = bounded("x".repeat(MAX_RESPONSE_BYTES + 1));
        assert!(reply.contains("ResponseTooLarge"), "{reply}");
        assert!(!reply.contains("sealed_file"), "{reply}");
        let large = "x".repeat(MAX_RESPONSE_BYTES);
        for (body, name) in [
            (
                serde_json::json!({"report": large, "bundle": {"written": true, "name": "bundle-1"}}),
                "bundle-1",
            ),
            (serde_json::json!({"report": large}), "report.json"),
        ] {
            let reply: serde_json::Value =
                serde_json::from_str(&bounded(body.to_string())).unwrap();
            assert_eq!(reply["code"], "ResponseTooLarge");
            assert_eq!(reply["sealed_file"], name);
        }
    }
}
