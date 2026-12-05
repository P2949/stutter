use super::*;

fn binding(slot_index: u32, attempt: u8) -> AttemptBinding {
    AttemptBinding {
        study_sha256: "1".repeat(64),
        context_sha256: "2".repeat(64),
        slot_index,
        attempt,
        work_unit_id: "retire-fixture".into(),
        work_unit_definition_sha256: "3".repeat(64),
        session_id: "isolated-fixture-session".into(),
    }
}

fn session(dir: &std::path::Path) -> CommandSession {
    let command = OwnedProcess {
        argv: vec![super::script(dir, "retire-child", "exec sleep 30")],
        wait_for: None,
    };
    CommandSession::new(vec![command], crate::syscall::geteuid())
        .unwrap()
        .defer_record(dir.join("session.json"))
}

#[test]
fn a_retired_attempt_releases_the_provider_for_the_next_slot_and_for_a_retry() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path());
    // The initial start's own cleanup stop does not clear the binding it just took.
    session.bind_attempt(binding(0, 0)).unwrap();
    session.start().unwrap();
    assert_eq!(session.binding, Some(binding(0, 0)));
    // While the attempt's resources are live no other attempt may bind.
    assert!(session.bind_attempt(binding(1, 0)).is_err());
    assert!(session.bind_attempt(binding(0, 1)).is_err());
    assert_eq!(session.retire(), Ok(()));
    assert_eq!(session.binding, None);
    assert!(session.children.is_empty());
    // The next distinct slot, then a retry of the same slot, bind and run in turn.
    session.bind_attempt(binding(1, 0)).unwrap();
    session.start().unwrap();
    assert_eq!(session.retire(), Ok(()));
    session.bind_attempt(binding(1, 1)).unwrap();
    session.start().unwrap();
    assert_eq!(session.binding, Some(binding(1, 1)));
    assert_eq!(session.retire(), Ok(()));
}

#[test]
fn a_stop_that_is_not_a_retirement_keeps_the_binding() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path());
    session.bind_attempt(binding(4, 0)).unwrap();
    session.start().unwrap();
    assert_eq!(session.stop(), Ok(()));
    assert_eq!(session.binding, Some(binding(4, 0)));
    assert!(session.bind_attempt(binding(5, 0)).is_err());
    // The same attempt starts again over its own binding.
    session.start().unwrap();
    assert_eq!(session.retire(), Ok(()));
}

#[test]
fn a_retirement_that_cannot_be_made_durable_keeps_the_binding() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = session(dir.path());
    session.bind_attempt(binding(2, 0)).unwrap();
    session.start().unwrap();
    // Make the durable record unwritable before the retirement tries to clear it.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let retired = session.retire();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        retired.is_err(),
        "an unwritten retirement is not a retirement"
    );
    assert_eq!(session.binding, Some(binding(2, 0)));
    assert!(session.bind_attempt(binding(3, 0)).is_err());
    // Once the record can be written the same retirement succeeds and releases the provider.
    assert_eq!(session.retire(), Ok(()));
    session.bind_attempt(binding(3, 0)).unwrap();
}
