use std::os::unix::fs::PermissionsExt;

use super::*;

fn marker(id: &str) -> Marker {
    Marker::new(id.to_owned(), "boot-a".to_owned(), 1_000, Some("fp".into()))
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
    assert!(!cancel_before_dispatch(dir.path(), "zz", "boot-a").unwrap());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    // Dispatched work is ambiguous.
    set_phase(dir.path(), "a1", Phase::Dispatched).unwrap();
    assert!(!cancel_before_dispatch(dir.path(), "a1", "boot-a").unwrap());
    assert!(matches!(read_state(dir.path()), State::Active { .. }));
    // Positive evidence: same boot, never dispatched.
    let other = tempfile::tempdir().unwrap();
    publish(other.path(), &marker("b1")).unwrap();
    assert!(cancel_before_dispatch(other.path(), "b1", "boot-a").unwrap());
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
