use stutter_core::ids::Pid;

use super::{tests_support::install, *};
use crate::autotune::research::{
    child_study::{Profile, plan},
    long_session::{LongWorkUnit, scene_witness_blocker},
};

const SESSION_MS: u64 = 25 * 60 * 1_000;

fn contract() -> SceneContract {
    SceneContract {
        provider: "fixture".into(),
        scene_sha256: "cd".repeat(32),
        route_markers: vec!["district".into(), "dock".into(), "tower".into()],
        load_deadline_seconds: 120,
        max_silence_seconds: 60,
        max_progress_gap_seconds: 600,
    }
}

fn process() -> SessionProcess {
    SessionProcess {
        pid: Pid::new(4_000),
        start_ticks: 77,
        uid: 1_000,
    }
}

fn seen(at_ms: u64, event: SceneEvent) -> SceneObservation {
    SceneObservation {
        at_ms,
        pid: Pid::new(4_000),
        start_ticks: 77,
        event,
    }
}

fn receipt() -> SceneReceipt {
    let contract = contract();
    let marker = |at_ms, name: &str| seen(at_ms, SceneEvent::Marker { name: name.into() });
    SceneReceipt {
        provider: contract.provider.clone(),
        contract_sha256: contract.sha256(),
        observations: vec![
            seen(
                30_000,
                SceneEvent::Loaded {
                    scene_sha256: contract.scene_sha256.clone(),
                },
            ),
            marker(300_000, "district"),
            marker(700_000, "dock"),
            marker(1_200_000, "tower"),
        ],
    }
}

/// The receipt with the heartbeats a witness sends between the observations it was given, up to `end_ms`.
fn filled(receipt: &SceneReceipt, end_ms: u64) -> SceneReceipt {
    let mut out = receipt.clone();
    out.observations.clear();
    let present = |at_ms| {
        seen(
            at_ms,
            SceneEvent::Present {
                scene_sha256: contract().scene_sha256,
            },
        )
    };
    let mut last: Option<u64> = None;
    for observation in &receipt.observations {
        while let Some(at) = last.filter(|at| observation.at_ms > at + 50_000) {
            out.observations.push(present(at + 50_000));
            last = Some(at + 50_000);
        }
        out.observations.push(observation.clone());
        last = Some(observation.at_ms);
    }
    while let Some(at) = last.filter(|at| end_ms > at + 50_000) {
        out.observations.push(present(at + 50_000));
        last = Some(at + 50_000);
    }
    out
}

fn verify_window(
    receipt: &SceneReceipt,
    contract: &SceneContract,
    end_ms: u64,
) -> Result<(), &'static str> {
    let start_ms = receipt
        .observations
        .first()
        .map_or(0, |observation| observation.at_ms);
    verify(
        &filled(receipt, end_ms),
        contract,
        process(),
        start_ms,
        end_ms,
    )
}

fn refused(receipt: &SceneReceipt) -> &'static str {
    verify_window(receipt, &contract(), SESSION_MS).unwrap_err()
}

#[test]
fn a_scene_the_provider_saw_loaded_and_progressed_in_the_game_process_stands() {
    assert_eq!(verify_window(&receipt(), &contract(), SESSION_MS), Ok(()));
}

#[test]
fn every_way_the_witness_can_fail_is_refused_with_its_own_reason() {
    let edit = |change: &dyn Fn(&mut SceneReceipt)| {
        let mut changed = receipt();
        change(&mut changed);
        refused(&changed)
    };
    assert_eq!(
        edit(&|r| r.observations[2].pid = Pid::new(4_001)),
        "LongSceneWrongTarget"
    );
    assert_eq!(
        edit(&|r| r.observations[2].start_ticks = 78),
        "LongSceneWrongTarget"
    );
    assert_eq!(
        edit(&|r| r.observations[3].at_ms = 699_999),
        "LongSceneObservationsReordered"
    );
    assert_eq!(
        edit(&|r| r.observations[3].at_ms = SESSION_MS + 1),
        "LongSceneObservationOutsideSession"
    );
    assert_eq!(
        edit(&|r| r.observations.push(seen(1_300_000, SceneEvent::Lost))),
        "LongSceneLost"
    );
    assert_eq!(
        edit(&|r| r.observations.push(seen(
            1_300_000,
            SceneEvent::Changed {
                scene_sha256: "ee".repeat(32)
            }
        ))),
        "LongSceneDrifted"
    );
    assert_eq!(
        edit(&|r| r.observations[0].at_ms = 121_000),
        "LongSceneLoadedTooLate"
    );
    assert_eq!(
        edit(&|r| r.observations[0].event = SceneEvent::Loaded {
            scene_sha256: "ee".repeat(32)
        }),
        "LongSceneNotTheFrozenScene"
    );
    assert_eq!(
        edit(&|r| {
            r.observations.remove(0);
        }),
        "LongSceneMarkerBeforeLoad"
    );
    assert_eq!(edit(&|r| r.observations.clear()), "LongSceneNeverWitnessed");
    assert_eq!(
        edit(&|r| {
            r.observations[3].event = SceneEvent::Present {
                scene_sha256: contract().scene_sha256,
            };
        }),
        "LongSceneRouteNotProgressed"
    );
    let mut doubled = receipt();
    doubled.observations.insert(
        2,
        seen(
            400_000,
            SceneEvent::Marker {
                name: "district".into(),
            },
        ),
    );
    assert_eq!(refused(&doubled), "LongSceneRouteNotProgressed");
}

#[test]
fn a_receipt_for_another_contract_or_a_short_exposure_is_not_comparable() {
    let mut foreign = receipt();
    foreign.contract_sha256 = "00".repeat(32);
    assert_eq!(refused(&foreign), "LongSceneNotTheFrozenContract");
    let mut other = receipt();
    other.provider = "other".into();
    assert_eq!(refused(&other), "LongSceneNotTheFrozenContract");
    // Loaded in time but only for a small part of the session the unit authorized.
    let mut late = contract();
    late.load_deadline_seconds = 1_400;
    let mut slow = receipt();
    slow.contract_sha256 = late.sha256();
    slow.observations[0].at_ms = 1_300_000;
    for marker in 1..4 {
        slow.observations[marker].at_ms = 1_310_000 + marker as u64;
    }
    assert_eq!(
        verify(
            &filled(&slow, SESSION_MS),
            &late,
            process(),
            30_000,
            SESSION_MS
        ),
        Err("LongSceneLoadedAfterMeasurementStarted")
    );
    let mut huge = receipt();
    let again = huge.observations[1].clone();
    huge.observations
        .extend(std::iter::repeat_n(again, MAX_OBSERVATIONS));
    assert_eq!(refused(&huge), "LongSceneObservationsOverflow");
}

#[test]
fn departure_and_a_missed_load_are_seen_while_the_session_runs() {
    let contract = contract();
    let mut start = receipt();
    start.observations.truncate(2);
    let mut so_far = filled(&start, 300_000).observations;
    assert_eq!(
        validate_prefix(&contract, &so_far, process(), 300_000),
        Ok(Some((30_000, 1)))
    );
    so_far.push(seen(340_000, SceneEvent::Lost));
    assert_eq!(
        validate_prefix(&contract, &so_far, process(), 340_000),
        Err("LongSceneLost")
    );
    assert_eq!(
        validate_prefix(&contract, &[], process(), 121_000),
        Err("LongSceneLoadTimeout")
    );
    assert_eq!(
        validate_prefix(&contract, &[], process(), 119_000),
        Ok(None)
    );
}

#[test]
fn the_funnel_admits_a_long_study_only_for_a_frozen_contract_and_a_matching_installed_provider() {
    let mut parent = crate::autotune::research::tests::intent();
    parent.tools.push(crate::autotune::research::ResearchTool {
        source: crate::autotune::research::ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    parent.actions = vec![crate::autotune::research::ResearchAction::CpuAffinityProfile];
    parent.factors = vec![crate::autotune::research::ResearchFactor::NtSync];
    let long = plan(&parent)
        .unwrap()
        .into_iter()
        .find(|study| study.profile == Profile::Long)
        .unwrap();
    let unit = |scene: Option<SceneContract>| LongWorkUnit {
        id: "save-12-route-a".into(),
        duration_seconds: 25 * 60,
        definition_sha256: "ab".repeat(32),
        route_sha256: "cd".repeat(32),
        script_sha256: "ef".repeat(32),
        helper_sha256: None,
        destination_sha256: None,
        scene,
    };
    let blocked = Some("BlockedNoComparableLongWorkUnit");
    // Nothing is installed for the real game: even a frozen contract is refused.
    assert_eq!(
        scene_witness_blocker(&long, Some(&unit(Some(contract())))),
        blocked
    );
    install(Some("fixture"));
    assert_eq!(
        scene_witness_blocker(&long, Some(&unit(Some(contract())))),
        None
    );
    // No contract, no unit, or a provider of another kind: still blocked.
    assert_eq!(scene_witness_blocker(&long, Some(&unit(None))), blocked);
    assert_eq!(scene_witness_blocker(&long, None), blocked);
    install(Some("other"));
    assert_eq!(
        scene_witness_blocker(&long, Some(&unit(Some(contract())))),
        blocked
    );
    install(None);
}

#[test]
fn a_witness_that_falls_silent_or_is_silent_at_the_end_shows_nothing_of_that_time() {
    // Heartbeats to 1_500 s, then nothing for the rest of a session of 1_700 s.
    let whole = filled(&receipt(), SESSION_MS);
    let at_end =
        |receipt: &SceneReceipt, end_ms| verify(receipt, &contract(), process(), 30_000, end_ms);
    assert_eq!(at_end(&whole, SESSION_MS), Ok(()));
    assert_eq!(at_end(&whole, 1_700_000), Err("LongSceneWitnessSilent"));
    // A gap inside the session is as bad as one at its end.
    let mut gap = whole.clone();
    gap.observations
        .retain(|seen| !(400_000..600_000).contains(&seen.at_ms));
    assert_eq!(at_end(&gap, SESSION_MS), Err("LongSceneWitnessSilent"));
    // A heartbeat from another scene is a drift.
    let mut drift = whole.clone();
    drift.observations.push(seen(
        SESSION_MS,
        SceneEvent::Present {
            scene_sha256: "ee".repeat(32),
        },
    ));
    assert_eq!(at_end(&drift, SESSION_MS), Err("LongSceneDrifted"));
    assert_eq!(
        validate_prefix(&contract(), &whole.observations, process(), 1_700_000),
        Err("LongSceneWitnessSilent")
    );
    assert_eq!(
        validate_prefix(&contract(), &whole.observations, process(), 1_500_000),
        Ok(Some((30_000, 3)))
    );
}

#[test]
fn a_contract_or_a_route_that_shows_nothing_sustained_is_refused() {
    for (silence, gap) in [(1_200, 600), (61, 600), (60, 601), (60, 0)] {
        let vacuous = SceneContract {
            max_silence_seconds: silence,
            max_progress_gap_seconds: gap,
            ..contract()
        };
        assert_eq!(vacuous.validate(), Err("BlockedInvalidSceneContract"));
    }
    // The audit's case: loaded and every marker at one instant, then only presence for twenty minutes.
    let at = |times: [u64; 3], start_ms, end_ms| {
        let mut moved = receipt();
        for (marker, time) in times.into_iter().enumerate() {
            moved.observations[marker + 1].at_ms = time;
        }
        verify(
            &filled(&moved, end_ms),
            &contract(),
            process(),
            start_ms,
            end_ms,
        )
    };
    assert_eq!(
        at([30_000; 3], 30_000, SESSION_MS),
        Err("LongSceneRouteNotSustained")
    );
    // Distinct instants, all of them early.
    assert_eq!(
        at([40_000, 50_000, 60_000], 30_000, SESSION_MS),
        Err("LongSceneRouteNotSustained")
    );
    // Passed during setup, before the measurement began.
    assert_eq!(
        at([40_000, 700_000, 1_200_000], 100_000, SESSION_MS),
        Err("LongSceneRouteOutsideMeasurement")
    );
    // A stretch between two markers longer than the contract allows.
    assert_eq!(
        at([100_000, 800_000, 1_200_000], 30_000, SESSION_MS),
        Err("LongSceneRouteNotSustained")
    );
}

#[test]
fn setup_before_the_load_is_not_part_of_the_qualified_measurement() {
    // Loaded 110 s in, of a 1_250 s session: 90 % of it is after the load, yet only 1_140 s were measured in the scene.
    let mut late = receipt();
    late.observations[0].at_ms = 110_000;
    assert_eq!(
        verify_window(&late, &contract(), 1_250_000),
        Err("LongSceneMeasurementShorterThanQualified")
    );
    assert_eq!(verify_window(&receipt(), &contract(), SESSION_MS), Ok(()));
}

#[test]
fn a_measurement_that_ends_before_it_starts_is_inconsistent_not_short() {
    assert_eq!(
        verify(&receipt(), &contract(), process(), 600_000, 599_999),
        Err("LongSceneMeasurementBoundaryInconsistent")
    );
}

#[test]
fn a_replayed_transcript_or_a_second_load_is_refused() {
    let replay = receipt();
    // The same transcript offered for a later launch of the game: the PID was reused, the start time was not.
    let later = SessionProcess {
        start_ticks: 78,
        ..process()
    };
    assert_eq!(
        verify(&replay, &contract(), later, 30_000, SESSION_MS),
        Err("LongSceneWrongTarget")
    );
    // A transcript replayed into itself loads the scene twice.
    let mut doubled = receipt();
    let load = doubled.observations[0].clone();
    doubled.observations.insert(1, load);
    assert_eq!(refused(&doubled), "LongSceneLoadedTwice");
}
