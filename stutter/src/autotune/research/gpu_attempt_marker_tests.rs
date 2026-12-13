use std::os::unix::fs::PermissionsExt;

use super::*;

fn marker(id: &str) -> Marker {
    Marker::new(id.to_owned(), boot(), 1_000, Some("fp".into()))
}

#[test]
fn a_published_marker_is_active_and_a_second_attempt_cannot_be_published() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_state(dir.path()), State::Clear);
    publish(dir.path(), &marker("a1")).unwrap();
    let State::Active { marker: found, .. } = read_state(dir.path()) else {
        panic!("not active");
    };
    assert_eq!(
        (found.attempt_id.as_str(), found.phase),
        ("a1", Phase::PreDispatch)
    );
    assert!(
        publish(dir.path(), &marker("a2")).is_err(),
        "one unresolved attempt blocks the next"
    );
    assert!(
        !dir.path().join(TMP_FILE).exists(),
        "no temporary file is left behind"
    );
}

#[test]
fn sealing_requires_the_same_attempt_and_retires_the_marker() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    assert!(seal(dir.path(), "other").is_err());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    seal(dir.path(), "a1").unwrap();
    assert_eq!(read_state(dir.path()), State::Clear);
    assert!(dir.path().join("gpu-attempt-sealed-a1.json").is_file());
}

#[test]
fn only_a_same_boot_pre_dispatch_marker_is_released_on_evidence() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    // Another boot: a clean boot alone never clears it.
    assert!(!cancel_before_dispatch(dir.path(), "a1", "boot-b").unwrap());
    // Another attempt's id.
    assert!(!cancel_before_dispatch(dir.path(), "zz", &boot()).unwrap());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    // Dispatched work is ambiguous.
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    assert!(!cancel_before_dispatch(dir.path(), "a1", &boot()).unwrap());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    // Positive evidence: same boot, never dispatched.
    let other = tempfile::tempdir().unwrap();
    publish(other.path(), &marker("b1")).unwrap();
    assert!(cancel_before_dispatch(other.path(), "b1", &boot()).unwrap());
    assert_eq!(read_state(other.path()), State::Clear);
}

#[test]
fn damaged_foreign_or_oversized_markers_are_never_clear() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ACTIVE_FILE);
    for body in [&b"{\"schema\":1"[..], b"not json", b"{}"] {
        std::fs::write(&path, body).unwrap();
        assert_eq!(read_state(dir.path()), State::Unreadable);
    }
    std::fs::write(&path, vec![b' '; (MAX_BYTES + 1) as usize]).unwrap();
    assert_eq!(read_state(dir.path()), State::Unreadable);
    // World-writable: not trusted.
    std::fs::write(&path, serde_json::to_vec(&marker("a1")).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(read_state(dir.path()), State::Unreadable);
    // A symlink is never followed.
    std::fs::remove_file(&path).unwrap();
    let target = dir.path().join("target.json");
    std::fs::write(&target, serde_json::to_vec(&marker("a1")).unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert_eq!(read_state(dir.path()), State::Unreadable);
}

fn boot() -> String {
    current_boot_id().expect("a boot id")
}

fn earlier_boot_marker(id: &str) -> Marker {
    Marker::new(id.to_owned(), "an-earlier-boot".into(), 900, None)
}

#[test]
fn attempt_ids_do_not_collide_and_are_safe_file_names() {
    let ids: std::collections::BTreeSet<String> =
        (0..64).map(|_| new_attempt_id(1_000).unwrap()).collect();
    assert_eq!(ids.len(), 64, "same second, same pid, still distinct");
    assert!(ids.iter().all(|id| safe_id(id)));
}

#[test]
fn the_phase_only_moves_forward_once_and_only_in_the_boot_that_wrote_it() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    assert!(set_phase(dir.path(), "a1", Phase::PreDispatch).is_err());
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    assert!(set_phase(dir.path(), "a1", Phase::Dispatched).is_err());
    assert!(set_phase(dir.path(), "a1", Phase::PreDispatch).is_err());
    // A marker of another boot is never advanced or sealed by this one.
    let other = tempfile::tempdir().unwrap();
    publish(other.path(), &earlier_boot_marker("b1")).unwrap();
    assert!(set_phase(other.path(), "b1", Phase::Dispatched).is_err());
}

#[test]
fn only_a_dispatched_attempt_of_this_boot_is_sealed() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    assert!(seal(dir.path(), "a1").is_err(), "never dispatched");
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    seal(dir.path(), "a1").unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut dispatched = earlier_boot_marker("b1");
    dispatched.phase = Phase::Dispatched;
    publish(other.path(), &dispatched).unwrap();
    assert!(seal(other.path(), "b1").is_err(), "another boot");
}

#[test]
fn a_historical_marker_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    seal(dir.path(), "a1").unwrap();
    let sealed = dir.path().join("gpu-attempt-sealed-a1.json");
    let original = std::fs::read(&sealed).unwrap();
    // The same id attempted again, as a different record, must fail rather than overwrite the history.
    let mut again = marker("a1");
    again.started_unix = 2_000;
    publish(dir.path(), &again).unwrap();
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    assert!(seal(dir.path(), "a1").is_err());
    assert_eq!(std::fs::read(&sealed).unwrap(), original);
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    // Same for a cancellation and a reviewed retirement.
    let cancelled = tempfile::tempdir().unwrap();
    std::fs::write(
        cancelled.path().join("gpu-attempt-cancelled-c1.json"),
        b"history",
    )
    .unwrap();
    publish(cancelled.path(), &marker("c1")).unwrap();
    assert!(cancel_before_dispatch(cancelled.path(), "c1", &boot()).is_err());
    assert_eq!(
        std::fs::read(cancelled.path().join("gpu-attempt-cancelled-c1.json")).unwrap(),
        b"history"
    );
}

#[test]
fn a_reviewed_marker_is_retired_preserved_and_only_when_settled() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = earlier_boot_marker("old1");
    old.phase = Phase::Dispatched;
    publish(dir.path(), &old).unwrap();
    let State::Active { hash16, .. } = read_state(dir.path()) else {
        panic!("active");
    };
    let before = std::fs::read(dir.path().join(ACTIVE_FILE)).unwrap();
    // Not the marker that was reviewed.
    assert_eq!(
        retire_reviewed(dir.path(), "0000000000000000", &boot(), false).unwrap(),
        Retirement::NotTheReviewedMarker
    );
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    // Settled by the boot change: retired, byte for byte preserved.
    assert_eq!(
        retire_reviewed(dir.path(), &hash16, &boot(), false).unwrap(),
        Retirement::Retired
    );
    assert_eq!(read_state(dir.path()), State::Clear);
    let kept = dir
        .path()
        .join(format!("gpu-attempt-reviewed-old1-{hash16}.json"));
    assert_eq!(std::fs::read(kept).unwrap(), before);
    assert_eq!(
        retire_reviewed(dir.path(), &hash16, &boot(), false).unwrap(),
        Retirement::NoMarker
    );
    // A reviewed attempt of the running boot is not settled by review alone.
    let same = tempfile::tempdir().unwrap();
    publish(same.path(), &marker("s1")).unwrap();
    let State::Active { hash16, .. } = read_state(same.path()) else {
        panic!("active");
    };
    assert_eq!(
        retire_reviewed(same.path(), &hash16, &boot(), false).unwrap(),
        Retirement::NotSettled
    );
    assert!(matches!(read_state(same.path()), State::Active { .. }));
    assert_eq!(
        retire_reviewed(same.path(), &hash16, &boot(), true).unwrap(),
        Retirement::Retired
    );
}

#[test]
fn a_retirement_interrupted_after_the_history_link_completes_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    // The crash: the history name was linked, the active name never removed.
    fs::hard_link(
        dir.path().join(ACTIVE_FILE),
        dir.path().join("gpu-attempt-sealed-a1.json"),
    )
    .unwrap();
    seal(dir.path(), "a1").unwrap();
    assert_eq!(read_state(dir.path()), State::Clear);
    assert!(dir.path().join("gpu-attempt-sealed-a1.json").is_file());
}

#[test]
fn identical_history_bytes_complete_the_retirement_and_a_different_record_is_never_adopted() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("a1")).unwrap();
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    let history = dir.path().join("gpu-attempt-sealed-a1.json");
    // A separate file with the same bytes (a copy, not a link): the same marker.
    fs::copy(dir.path().join(ACTIVE_FILE), &history).unwrap();
    seal(dir.path(), "a1").unwrap();
    assert_eq!(read_state(dir.path()), State::Clear);

    let other = tempfile::tempdir().unwrap();
    publish(other.path(), &marker("a1")).unwrap();
    set_phase(other.path(), "a1", Phase::Dispatched).unwrap();
    let foreign = other.path().join("gpu-attempt-sealed-a1.json");
    fs::write(&foreign, b"another record entirely").unwrap();
    assert!(seal(other.path(), "a1").is_err());
    // Neither the conflicting history nor the active marker was touched.
    assert_eq!(fs::read(&foreign).unwrap(), b"another record entirely");
    assert!(matches!(read_state(other.path()), State::Active { .. }));
}

/// A45-07: a dispatched marker is released only by positive proof the launch was never requested, for the same boot and
/// the exact attempt; the plain pre-dispatch cancellation still refuses it.
#[test]
fn a_dispatched_marker_is_released_only_by_proof_that_nothing_was_requested() {
    let dir = tempfile::tempdir().unwrap();
    publish(dir.path(), &marker("d1")).unwrap();
    set_phase(dir.path(), "d1", Phase::Dispatched).unwrap();
    assert!(!cancel_before_dispatch(dir.path(), "d1", &boot()).unwrap());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    assert!(!cancel_proven_undispatched(dir.path(), "other", &boot()).unwrap());
    assert!(!cancel_proven_undispatched(dir.path(), "d1", "boot-b").unwrap());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    assert!(cancel_proven_undispatched(dir.path(), "d1", &boot()).unwrap());
    assert_eq!(read_state(dir.path()), State::Clear);
}
