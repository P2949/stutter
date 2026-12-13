//! The contract of a CP-LONG work unit (PLAN section 7): a repeatable, unattended, game-internal
//! long session in which the normal controller can observe, diagnose, act and settle. The native
//! benchmark is a short fixed scene; its FPS is not a long-session result and is never reported as
//! one. A study on the long profile therefore needs a work unit that satisfies this contract, and
//! when none is installed the study is decided `BlockedNoComparableLongWorkUnit` rather than run on
//! the benchmark. This module is the typed contract and the gate; the physical adapter that drives
//! the game through such a unit does not exist yet.

use super::child_study::{ChildStudy, Profile};

/// A long session shorter than this cannot show controller behaviour across phases.
pub const MIN_LONG_SESSION_SECONDS: u32 = 20 * 60;

/// A longer one exceeds what one attempt may hold the desktop for.
pub const MAX_LONG_SESSION_SECONDS: u32 = 60 * 60;

/// One repeatable long session, identified by what makes two runs of it comparable.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LongWorkUnit {
    /// A stable name for the session (for example a save-and-route label).
    pub id: String,
    /// The planned length of one run, in seconds.
    pub duration_seconds: u32,
    /// SHA-256 (hex) over the session's definition: the save, the route and the in-game conditions
    /// that must be identical across runs for them to be comparable.
    pub definition_sha256: String,
    /// Digest of the exact ordered phase names and durations.
    pub route_sha256: String,
    /// Digest of the canonical phase key script.
    pub script_sha256: String,
    /// Digest of the exact input helper binary, when the route depends on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helper_sha256: Option<String>,
    /// Digest of the frozen socket and isolated-seat destination, when the route depends on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_sha256: Option<String>,
    /// The scene the game must be witnessed in; without one, no provider can admit the unit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<super::scene_witness::SceneContract>,
}

impl LongWorkUnit {
    /// Whether the unit can stand for a comparable long session at all.
    pub fn validate(&self) -> Result<(), &'static str> {
        let hex = self.definition_sha256.len() == 64
            && self
                .definition_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        let route_hex = self.route_sha256.len() == 64
            && self
                .route_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        let script_hex = self.script_sha256.len() == 64
            && self
                .script_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        let binding_hex = |digest: &Option<String>| {
            digest.as_ref().is_none_or(|value| {
                value.len() == 64
                    && value
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
        };
        let named = !self.id.trim().is_empty() && self.id.len() <= 128;
        if let Some(scene) = &self.scene {
            scene.validate()?;
        }
        let sized =
            (MIN_LONG_SESSION_SECONDS..=MAX_LONG_SESSION_SECONDS).contains(&self.duration_seconds);
        if named
            && hex
            && route_hex
            && script_hex
            && binding_hex(&self.helper_sha256)
            && binding_hex(&self.destination_sha256)
            && sized
        {
            Ok(())
        } else {
            Err("BlockedInvalidLongWorkUnit")
        }
    }
}

/// Whether the attempts this intent launches are long sessions: a child study frozen on the long window, whose own
/// attempt limit is that window. The mode follows the frozen child (a short study of a parent that also authorizes
/// a long window keeps the short limit, which a long window can never equal), never the parent's capability field.
pub fn runs_long_attempts(intent: &super::ResearchIntentV1) -> bool {
    intent.child_study_sha256.is_some()
        && intent.long_attempt_seconds == Some(intent.max_attempt_seconds)
}

/// Whether an intent's attempt time limits are a valid closed contract. A long window is authorized
/// on its own: when set it is a bounded long session that fits the active budget, and only a child
/// study (never the whole campaign) may run attempts of that length. Every other attempt keeps the
/// short benchmark limit.
pub fn attempt_limits_valid(intent: &super::ResearchIntentV1) -> bool {
    let window_ok = intent.long_attempt_seconds.is_none_or(|seconds| {
        (MIN_LONG_SESSION_SECONDS..=MAX_LONG_SESSION_SECONDS).contains(&seconds)
            && seconds <= intent.max_active_seconds
    });
    let attempt_ok = (1..=720).contains(&intent.max_attempt_seconds)
        || (intent.child_study_sha256.is_some()
            && intent.long_attempt_seconds == Some(intent.max_attempt_seconds));
    window_ok && attempt_ok && intent.max_attempt_seconds <= intent.max_active_seconds
}

/// Why a study on the long profile cannot run: no work unit is installed, or the installed one is
/// not a valid long session. Every other study is unaffected.
pub fn long_unit_blocker(
    study: &ChildStudy,
    unit: Option<&LongWorkUnit>,
    authorized_seconds: Option<u32>,
) -> Option<&'static str> {
    if study.profile != Profile::Long {
        return None;
    }
    let Some(unit) = unit else {
        return Some("BlockedNoComparableLongWorkUnit");
    };
    if let Err(reason) = unit.validate() {
        return Some(reason);
    }
    // The session must fit the separately authorized long window, which is not the short benchmark limit: a work unit the
    // driver would terminate before it ends cannot run. The window covers the route and its scene load deadline and also the
    // settlement `long_receipt::verify` requires inside it, at the one settlement allowance the driver reserves (never a
    // second constant of this module's own).
    let setup_allowance = unit
        .scene
        .as_ref()
        .map_or(0, |scene| scene.load_deadline_seconds);
    let settlement =
        u32::try_from(super::driver_attempts::SETTLE_WINDOW_SECONDS).unwrap_or(u32::MAX);
    let required = unit
        .duration_seconds
        .saturating_add(setup_allowance)
        .saturating_add(settlement);
    match authorized_seconds {
        Some(window) if required <= window => None,
        Some(_) => Some("BlockedLongWorkUnitExceedsAuthorizedWindow"),
        None => Some("BlockedNoLongAttemptAuthorization"),
    }
}

/// A long work unit is comparable only if something independent of the input can show that the game loaded the named
/// scene and moved along the route (PLAN section 7): a file hash and acknowledged keys show neither. The unit must freeze a
/// scene contract and a provider of that kind must be installed; the real game has no such provider in this build, so the
/// resident controller runs no long study there and the benchmark is never put in its place.
pub fn scene_witness_blocker(
    study: &ChildStudy,
    unit: Option<&LongWorkUnit>,
) -> Option<&'static str> {
    if study.profile != Profile::Long {
        return None;
    }
    let contract = unit.and_then(|unit| unit.scene.as_ref());
    match (contract, super::scene_witness::installed()) {
        (Some(contract), Some(kind)) if contract.provider == kind => None,
        _ => Some("BlockedNoComparableLongWorkUnit"),
    }
}

#[cfg(test)]
#[path = "long_session_tests.rs"]
mod tests;
