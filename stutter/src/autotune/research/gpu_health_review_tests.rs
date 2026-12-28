use std::{os::unix::fs::PermissionsExt, path::Path};

use super::{
    marker,
    tests::{Answer, answer, any_workload, guard, make_earlier_boot, marker_ack},
    *,
};

#[test]
fn a_reviewed_attempt_of_an_earlier_boot_is_retired_and_the_next_admission_proceeds() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt() && first.mark_dispatched());
    // Interrupted: a power loss, then a new boot.
    make_earlier_boot(dir.path());
    let interrupted = std::fs::read(dir.path().join(marker::ACTIVE_FILE)).unwrap();
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked(), "unreviewed");
    assert!(!next.begin_attempt());
    // Review of exactly that marker.
    marker_ack(dir.path());
    let mut after = guard(dir.path(), &ans);
    assert!(!after.blocked(), "reviewed and settled by the boot change");
    assert!(after.begin_attempt(), "a legitimate subsequent admission");
    // The interrupted attempt's record is preserved byte for byte beside the new active marker.
    let kept: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("gpu-attempt-reviewed-")
        })
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(std::fs::read(kept[0].path()).unwrap(), interrupted);
    assert!(after.mark_dispatched());
    assert_eq!(after.seal_attempt(), Seal::Sealed);
    assert!(!guard(dir.path(), &ans).blocked());
}

#[test]
fn a_reviewed_attempt_of_this_boot_stays_blocked_until_settlement_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt() && first.mark_dispatched());
    marker_ack(dir.path());
    // Same boot: the work may still be running; review alone does not settle it.
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked());
    assert!(!next.begin_attempt());
    assert!(matches!(
        marker::read_state(dir.path()),
        marker::State::Active { .. }
    ));
}

#[test]
fn an_acknowledgement_of_a_different_marker_retires_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt() && first.mark_dispatched());
    make_earlier_boot(dir.path());
    marker_ack(dir.path());
    // The marker changes after review: the old acknowledgement no longer matches it.
    let path = dir.path().join(marker::ACTIVE_FILE);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["started_unix"] = serde_json::json!(5);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked());
    assert!(!next.begin_attempt());
}

#[test]
fn attempt_ids_are_unique_across_guards_in_one_process_and_second() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let mut g = guard(dir.path(), &ans);
        assert!(g.begin_attempt() && g.mark_dispatched());
        let marker::State::Active { marker: m, .. } = marker::read_state(dir.path()) else {
            panic!("active");
        };
        ids.insert(m.attempt_id);
        assert_eq!(g.seal_attempt(), Seal::Sealed);
    }
    assert_eq!(ids.len(), 8);
}

#[test]
fn sealing_without_an_attempt_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    assert_eq!(guard(dir.path(), &ans).seal_attempt(), Seal::NoAttempt);
}

/// A guard with a real gate over a fake device and a fresh receipt, judged against the real clock.
fn qualified_guard(
    dir: &Path,
    ans: &Answer,
) -> (GpuGuard, super::super::gpu_qualification::tests::Fixture) {
    use super::super::gpu_qualification::{Gate, RECEIPT_FILE, tests as q};
    let fx = q::fixture();
    let now = unix_now();
    let receipt = q::receipt_at(&fx, &q::summary(60.0, 58.0), now);
    std::fs::write(
        fx.root.path().join(RECEIPT_FILE),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    let gate = Gate {
        receipt_path: fx.root.path().join(RECEIPT_FILE),
        evidence_dir: fx.evidence.clone(),
        device: fx.device.clone(),
        software: Some(Default::default()),
    };
    (guard(dir, ans).with_qualification(gate), fx)
}

#[test]
fn configuration_only_qualification_never_authorizes_a_workload_it_does_not_cover() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let (mut g, _fx) = qualified_guard(dir.path(), &ans);
    let covered = any_workload();
    // Readiness (no workload named) and the covered workload pass...
    assert!(g.quiet_for_admission());
    assert!(g.admit_now(&covered));
    // ...a different build, a longer attempt and a soak do not, though the configuration is qualified.
    let mut other_build = covered.clone();
    other_build.game_build = "1".into();
    assert!(!g.admit_now(&other_build));
    let mut longer = covered.clone();
    longer.max_attempt_seconds = 3600;
    assert!(!g.admit_now(&longer));
    let mut soak = covered.clone();
    soak.long_session = true;
    assert!(!g.admit_now(&soak));
    assert!(
        g.admit_now(&covered),
        "the covered workload is still admitted"
    );
}

#[test]
fn a_qualification_is_withdrawn_when_the_journal_later_holds_a_fault() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let (mut g, _fx) = qualified_guard(dir.path(), &ans);
    assert!(g.admit_now(&any_workload()));
    *ans.lock().unwrap() = Ok(ResetScan::events(1, Some(unix_now())));
    assert!(!g.admit_now(&any_workload()));
    assert_eq!(
        g.qualification_status().map(|s| s.code()),
        Some("GpuQualificationInsufficient")
    );
}

#[test]
fn an_attempt_without_a_readable_configuration_identity_is_refused_not_run_unwatched() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let (mut g, fx) = qualified_guard(dir.path(), &ans);
    assert!(g.admit_now(&any_workload()));
    // The identity becomes unreadable between the admission and the marker: there is no baseline to hold the
    // attempt to, so no marker is published and nothing dispatches.
    std::fs::remove_file(fx.device.join("power_dpm_force_performance_level")).unwrap();
    assert!(!g.begin_attempt());
    assert!(!dir.path().join(marker::ACTIVE_FILE).exists());
    // Readable again: the same guard proceeds normally.
    std::fs::write(
        fx.device.join("power_dpm_force_performance_level"),
        "auto\n",
    )
    .unwrap();
    assert!(g.begin_attempt());
}

#[test]
fn a_reviewed_attempt_of_this_boot_is_retired_only_with_proof_of_its_own_launch() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let boot = marker::current_boot_id().unwrap();
    let units = ["unit-a.service".to_owned()];
    let mut first = guard(dir.path(), &ans);
    first.name_launch(units[0].clone());
    assert!(first.begin_attempt() && first.mark_dispatched());

    // No proof for another launch, or for this launch in another boot.
    let other = ["unit-b.service".to_owned()];
    assert!(!marker::record_settled(dir.path(), &other, &boot).unwrap());
    assert!(!marker::record_settled(dir.path(), &units, "another-boot").unwrap());
    assert!(marker::record_settled(dir.path(), &units, &boot).unwrap());

    // Proof without the owner's review releases nothing.
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked());
    assert!(!next.begin_attempt());

    marker_ack(dir.path());
    let mut after = guard(dir.path(), &ans);
    assert!(after.begin_attempt());
}

#[test]
fn a_proof_is_bound_to_one_marker_and_a_marker_that_names_no_launch_gets_none() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let boot = marker::current_boot_id().unwrap();
    let units = ["unit-a.service".to_owned()];
    let mut unnamed = guard(dir.path(), &ans);
    assert!(unnamed.begin_attempt());
    assert!(!marker::record_settled(dir.path(), &units, &boot).unwrap());
    unnamed.cancel_attempt();

    let mut first = guard(dir.path(), &ans);
    first.name_launch(units[0].clone());
    assert!(first.begin_attempt());
    assert!(marker::record_settled(dir.path(), &units, &boot).unwrap());
    // The marker moves on after the proof was written: the proof no longer matches it.
    assert!(first.mark_dispatched());
    marker_ack(dir.path());
    let mut next = guard(dir.path(), &ans);
    assert!(!next.begin_attempt());
}
