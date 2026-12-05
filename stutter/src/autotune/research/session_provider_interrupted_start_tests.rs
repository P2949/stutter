use super::*;

#[test]
fn an_interrupted_pre_spawn_record_refuses_a_second_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("s.cleanup.json");
    let uid = crate::syscall::geteuid();
    let mut original = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![test_program(dir.path())],
            wait_for: None,
        }],
        uid,
    )
    .unwrap()
    .with_record(path.clone())
    .unwrap();
    original.planned = true;
    original.persist().unwrap();
    drop(original.record.take());
    let before = std::fs::read(&path).unwrap();
    let mut next = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![test_program(dir.path())],
            wait_for: None,
        }],
        uid,
    )
    .unwrap()
    .defer_record(path.clone());
    assert_eq!(next.start(), Err("LongSessionTeardownUnproven"));
    assert!(next.children.is_empty());
    assert_eq!(std::fs::read(path).unwrap(), before);
}
