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
/// The shortest measured stretch, after the scene was confirmed, that stands for a long work unit: what came before the load
/// is setup and navigation, budgeted apart, and never part of the twenty minutes.
const MIN_MEASURED_MS: u64 = 20 * 60 * 1_000;
/// The longest silence a contract may allow. A budget long enough to cover the measurement would let one report stand for it.
const MAX_SILENCE_SECONDS: u32 = 60;
/// The longest stretch without route progress a contract may allow: half the shortest measurement, so neither half of it
/// can pass without any.
const MAX_PROGRESS_GAP_SECONDS: u32 = (MIN_MEASURED_MS / 2_000) as u32;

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
    /// The longest the measurement may go without passing a route marker, in seconds, its start and end included.
    pub max_progress_gap_seconds: u32,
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
            && (1..=MAX_SILENCE_SECONDS).contains(&self.max_silence_seconds)
            && (1..=MAX_PROGRESS_GAP_SECONDS).contains(&self.max_progress_gap_seconds)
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

/// Validate both the live prefix and the final transcript using the same evidence rules.
pub(super) fn validate_prefix(
    contract: &SceneContract,
    seen: &[SceneObservation],
    process: SessionProcess,
    now_ms: u64,
) -> Result<Option<(u64, usize)>, &'static str> {
    contract.validate()?;
    if seen.len() > MAX_OBSERVATIONS {
        return Err("LongSceneObservationsOverflow");
    }
    let bound = u64::from(contract.max_silence_seconds) * 1_000;
    let deadline = u64::from(contract.load_deadline_seconds) * 1_000;
    let mut previous = 0u64;
    let mut loaded_at = None;
    let mut markers = 0usize;
    for observation in seen {
        if observation.pid != process.pid || observation.start_ticks != process.start_ticks {
            return Err("LongSceneWrongTarget");
        }
        let at = observation.at_ms;
        if at < previous {
            return Err("LongSceneObservationsReordered");
        }
        if at > now_ms {
            return Err("LongSceneObservationOutsideSession");
        }
        if loaded_at.is_some() && at - previous > bound {
            return Err("LongSceneWitnessSilent");
        }
        previous = at;
        match &observation.event {
            SceneEvent::Loaded { scene_sha256 } => {
                if scene_sha256 != &contract.scene_sha256 {
                    return Err("LongSceneNotTheFrozenScene");
                }
                if at > deadline {
                    return Err("LongSceneLoadedTooLate");
                }
                if loaded_at.replace(at).is_some() {
                    return Err("LongSceneLoadedTwice");
                }
            }
            SceneEvent::Marker { name } => {
                if loaded_at.is_none() {
                    return Err("LongSceneMarkerBeforeLoad");
                }
                if contract.route_markers.get(markers) != Some(name) {
                    return Err("LongSceneRouteNotProgressed");
                }
                markers += 1;
            }
            SceneEvent::Lost => return Err("LongSceneLost"),
            SceneEvent::Changed { scene_sha256 } | SceneEvent::Present { scene_sha256 }
                if scene_sha256 != &contract.scene_sha256 =>
            {
                return Err("LongSceneDrifted");
            }
            SceneEvent::Changed { .. } | SceneEvent::Present { .. } => {}
        }
    }
    if loaded_at.is_some() && now_ms - previous > bound {
        return Err("LongSceneWitnessSilent");
    }
    if loaded_at.is_none() && now_ms > deadline {
        return Err("LongSceneLoadTimeout");
    }
    Ok(loaded_at.map(|at| (at, markers)))
}

/// Each marker is its own instant inside the measurement, and no stretch of the measurement longer than the contract's
/// gap passes without one: presence alone shows a scene, not that the route moved (Audit 51, A51-07).
fn route_sustained(
    receipt: &SceneReceipt,
    contract: &SceneContract,
    started_ms: u64,
    ended_ms: u64,
) -> Result<(), &'static str> {
    let gap = u64::from(contract.max_progress_gap_seconds) * 1_000;
    let mut previous = started_ms;
    let mut passed = 0usize;
    for observation in &receipt.observations {
        if !matches!(observation.event, SceneEvent::Marker { .. }) {
            continue;
        }
        if observation.at_ms < started_ms {
            return Err("LongSceneRouteOutsideMeasurement");
        }
        if (passed > 0 && observation.at_ms == previous) || observation.at_ms - previous > gap {
            return Err("LongSceneRouteNotSustained");
        }
        previous = observation.at_ms;
        passed += 1;
    }
    if ended_ms - previous > gap {
        return Err("LongSceneRouteNotSustained");
    }
    Ok(())
}

/// Whether a receipt shows the game in `process` loaded the contract's scene before measurement, passed its route in order
/// and stayed there through the measurement window. Both boundaries use the attempt-relative monotonic origin.
pub fn verify(
    receipt: &SceneReceipt,
    contract: &SceneContract,
    process: SessionProcess,
    measurement_started_ms: u64,
    measurement_ended_ms: u64,
) -> Result<(), &'static str> {
    if measurement_ended_ms < measurement_started_ms {
        return Err("LongSceneMeasurementBoundaryInconsistent");
    }
    if receipt.provider != contract.provider || receipt.contract_sha256 != contract.sha256() {
        return Err("LongSceneNotTheFrozenContract");
    }
    let Some((loaded_at, markers)) = validate_prefix(
        contract,
        &receipt.observations,
        process,
        measurement_ended_ms,
    )
    .map_err(|code| {
        if code == "LongSceneLoadTimeout" {
            "LongSceneNeverWitnessed"
        } else {
            code
        }
    })?
    else {
        return Err("LongSceneNeverWitnessed");
    };
    if markers != contract.route_markers.len() {
        return Err("LongSceneRouteNotProgressed");
    }
    if loaded_at > measurement_started_ms {
        return Err("LongSceneLoadedAfterMeasurementStarted");
    }
    let measured_ms = measurement_ended_ms - measurement_started_ms;
    if measured_ms < MIN_MEASURED_MS {
        return Err("LongSceneMeasurementShorterThanQualified");
    }
    route_sustained(
        receipt,
        contract,
        measurement_started_ms,
        measurement_ended_ms,
    )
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
