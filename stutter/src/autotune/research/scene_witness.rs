//! The witness that a long session is played in the scene it names (PLAN section 7). A save's hash and acknowledged keys
//! show neither that the game loaded that save nor that the route moved: something independent of the input has to
//! observe the game. A `SceneProvider` is that something. The contract the work unit freezes says which scene the game
//! must reach, by when, and which route markers it must pass in which order; the provider's raw observations, bound to
//! the game process, are kept in a receipt; and `verify` replays the observations against the contract without trusting
//! any verdict the provider formed. No provider for the real game exists in this build, so `installed` says so and a long
//! study stays `BlockedNoComparableLongWorkUnit`; fixtures install a provider only in tests.

use serde::{Deserialize, Serialize};

use super::long_receipt::SessionProcess;

/// The most observations one receipt keeps; a provider that reports more is refused, never truncated.
pub const MAX_OBSERVATIONS: usize = 4_096;
const MAX_MARKERS: usize = 64;
/// Share of the session that must lie after the scene was loaded, so the measured exposure is the scene's.
const MIN_EXPOSURE_PERCENT: u64 = 90;
/// The shortest measured stretch, after the scene was confirmed, that stands for a long work unit: what came before the load
/// is setup and navigation, budgeted apart, and never part of the twenty minutes.
const MIN_MEASURED_MS: u64 = 20 * 60 * 1_000;

/// What the work unit freezes about the scene.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneContract {
    /// The provider kind that may witness this scene; a receipt from another provider is refused.
    pub provider: String,
    /// SHA-256 (hex) of the scene identity the game must be in once loaded.
    pub scene_sha256: String,
    /// The route markers the game must pass, in this order and each exactly once.
    pub route_markers: Vec<String>,
    /// The longest the scene may take to be reported loaded, in seconds from the session's start.
    pub load_deadline_seconds: u32,
    /// The longest the provider may stay without reporting anything once the scene has loaded, in seconds; a witness that
    /// falls silent for longer, or is silent at the end of the session, shows nothing about the time it did not see.
    pub max_silence_seconds: u32,
}

impl SceneContract {
    pub fn validate(&self) -> Result<(), &'static str> {
        let hex = self.scene_sha256.len() == 64
            && self
                .scene_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte));
        let markers = !self.route_markers.is_empty()
            && self.route_markers.len() <= MAX_MARKERS
            && self
                .route_markers
                .iter()
                .all(|name| !name.is_empty() && name.len() <= 64);
        let distinct = self
            .route_markers
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == self.route_markers.len();
        let provider = !self.provider.is_empty() && self.provider.len() <= 64;
        if hex
            && markers
            && distinct
            && provider
            && self.load_deadline_seconds > 0
            && self.max_silence_seconds > 0
        {
            Ok(())
        } else {
            Err("BlockedInvalidSceneContract")
        }
    }

    /// The identity of the contract, which a receipt names and the work unit's definition covers.
    pub fn sha256(&self) -> String {
        stutter_core::hash::sha256_hex(&serde_json::to_vec(self).unwrap_or_default())
    }
}

/// One thing a provider saw, with the game process it saw it in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SceneEvent {
    Loaded {
        scene_sha256: String,
    },
    Marker {
        name: String,
    },
    Changed {
        scene_sha256: String,
    },
    /// A heartbeat: the game is still in this scene.
    Present {
        scene_sha256: String,
    },
    Lost,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneObservation {
    /// Milliseconds on the monotonic clock since the session started.
    pub at_ms: u64,
    pub pid: stutter_core::ids::Pid,
    pub start_ticks: u64,
    pub event: SceneEvent,
}

/// What a provider left: raw observations, no verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneReceipt {
    pub provider: String,
    pub contract_sha256: String,
    pub observations: Vec<SceneObservation>,
}

/// Something that can look at the running game and say what scene it is in.
pub trait SceneProvider: Send {
    /// The provider kind, as a contract names it.
    fn kind(&self) -> &str;
    /// What the provider sees of `process` at `now_ms` into the session; observations of any other process are refused by
    /// the verifier, so a provider need not filter.
    fn observe(&mut self, process: SessionProcess, now_ms: u64) -> Vec<SceneObservation>;
}

/// The kind of the provider this build can supply for the real game, or `None`. No witness for the real game has been
/// shown safe, so there is none.
#[cfg(not(test))]
pub fn installed() -> Option<&'static str> {
    None
}

#[cfg(test)]
pub fn installed() -> Option<&'static str> {
    tests_support::installed()
}

/// The provider this build supplies for the real game: none, until a witness for it has been shown safe.
#[cfg(not(test))]
pub fn provider() -> Option<Box<dyn SceneProvider>> {
    None
}

/// Under test, the fixture provider a test installed (kind and provider together, so the capability the contract names and
/// the observations that back it are one coherent thing), else none.
#[cfg(test)]
pub fn provider() -> Option<Box<dyn SceneProvider>> {
    tests_support::made()
}

/// Whether the game is already known to have left the scene: loss or a change to another scene. Used while the session
/// runs, to stop it instead of measuring something else.
pub fn departed(contract: &SceneContract, seen: &[SceneObservation]) -> Option<&'static str> {
    seen.iter()
        .find_map(|observation| match &observation.event {
            SceneEvent::Lost => Some("LongSceneLost"),
            SceneEvent::Changed { scene_sha256 } | SceneEvent::Present { scene_sha256 }
                if *scene_sha256 != contract.scene_sha256 =>
            {
                Some("LongSceneDrifted")
            }
            _ => None,
        })
}

/// Whether no scene was reported loaded within the contract's deadline by `now_ms`.
pub fn load_overdue(contract: &SceneContract, seen: &[SceneObservation], now_ms: u64) -> bool {
    let loaded = seen
        .iter()
        .any(|observation| matches!(observation.event, SceneEvent::Loaded { .. }));
    !loaded && now_ms > u64::from(contract.load_deadline_seconds) * 1_000
}

/// Whether the provider has been silent for longer than the contract allows by `now_ms`, once the scene has loaded.
pub fn silent_overdue(contract: &SceneContract, seen: &[SceneObservation], now_ms: u64) -> bool {
    let loaded = seen
        .iter()
        .any(|observation| matches!(observation.event, SceneEvent::Loaded { .. }));
    let last = seen
        .iter()
        .map(|observation| observation.at_ms)
        .max()
        .unwrap_or(0);
    loaded && now_ms.saturating_sub(last) > u64::from(contract.max_silence_seconds) * 1_000
}

/// Whether a receipt shows the game in `process` loaded the contract's scene, passed its route in order and stayed there
/// for the session of `session_ms`.
pub fn verify(
    receipt: &SceneReceipt,
    contract: &SceneContract,
    process: SessionProcess,
    session_ms: u64,
) -> Result<(), &'static str> {
    contract.validate()?;
    if receipt.provider != contract.provider || receipt.contract_sha256 != contract.sha256() {
        return Err("LongSceneNotTheFrozenContract");
    }
    if receipt.observations.len() > MAX_OBSERVATIONS {
        return Err("LongSceneObservationsOverflow");
    }
    let mut last = 0u64;
    for observation in &receipt.observations {
        if observation.pid != process.pid || observation.start_ticks != process.start_ticks {
            return Err("LongSceneWrongTarget");
        }
        if observation.at_ms < last {
            return Err("LongSceneObservationsReordered");
        }
        if observation.at_ms > session_ms {
            return Err("LongSceneObservationOutsideSession");
        }
        last = observation.at_ms;
    }
    if let Some(reason) = departed(contract, &receipt.observations) {
        return Err(reason);
    }
    let mut loaded_at = None;
    let mut markers = Vec::new();
    for observation in &receipt.observations {
        match &observation.event {
            SceneEvent::Loaded { scene_sha256 } => {
                if scene_sha256 != &contract.scene_sha256 {
                    return Err("LongSceneNotTheFrozenScene");
                }
                if loaded_at.replace(observation.at_ms).is_some() {
                    return Err("LongSceneLoadedTwice");
                }
            }
            SceneEvent::Marker { name } => {
                if loaded_at.is_none() {
                    return Err("LongSceneMarkerBeforeLoad");
                }
                markers.push(name.as_str());
            }
            SceneEvent::Changed { .. } | SceneEvent::Present { .. } | SceneEvent::Lost => {}
        }
    }
    let Some(loaded_at) = loaded_at else {
        return Err("LongSceneNeverWitnessed");
    };
    if loaded_at > u64::from(contract.load_deadline_seconds) * 1_000 {
        return Err("LongSceneLoadedTooLate");
    }
    if markers
        != contract
            .route_markers
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    {
        return Err("LongSceneRouteNotProgressed");
    }
    // Continuity: from the load to the end of the session no stretch longer than the frozen bound passed unobserved,
    // and the witness was still reporting at the end.
    let bound = u64::from(contract.max_silence_seconds) * 1_000;
    let mut previous = loaded_at;
    for observation in receipt
        .observations
        .iter()
        .filter(|seen| seen.at_ms >= loaded_at)
    {
        if observation.at_ms - previous > bound {
            return Err("LongSceneWitnessSilent");
        }
        previous = observation.at_ms;
    }
    if session_ms.saturating_sub(previous) > bound {
        return Err("LongSceneWitnessSilent");
    }
    if session_ms.saturating_sub(loaded_at) * 100 < session_ms * MIN_EXPOSURE_PERCENT {
        return Err("LongSceneExposureNotComparable");
    }
    if session_ms.saturating_sub(loaded_at) < MIN_MEASURED_MS {
        return Err("LongSceneMeasurementShorterThanQualified");
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests_support {
    use std::cell::RefCell;

    thread_local! {
        static KIND: RefCell<Option<&'static str>> = const { RefCell::new(None) };
    }

    pub fn installed() -> Option<&'static str> {
        KIND.with(|kind| *kind.borrow())
    }

    type Make = Box<dyn Fn() -> Box<dyn super::SceneProvider>>;

    thread_local! {
        static MAKE: RefCell<Option<Make>> = const { RefCell::new(None) };
    }

    /// Install a fixture provider for the current test thread: its kind is what `installed` reports and `provider` makes one
    /// of it; `None` removes both.
    pub fn install_provider(make: Option<(&'static str, Make)>) {
        install(make.as_ref().map(|(kind, _)| *kind));
        MAKE.with(|slot| *slot.borrow_mut() = make.map(|(_, make)| make));
    }

    pub fn made() -> Option<Box<dyn super::SceneProvider>> {
        MAKE.with(|slot| slot.borrow().as_ref().map(|make| make()))
    }

    /// Install a fixture provider kind for the current test thread; `None` removes it.
    pub fn install(kind: Option<&'static str>) {
        KIND.with(|slot| *slot.borrow_mut() = kind);
    }
}

#[cfg(test)]
#[path = "scene_witness_tests.rs"]
mod tests;
