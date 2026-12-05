use super::*;

#[test]
fn a_session_that_played_another_unit_cannot_qualify_the_study() {
    let (_root, mut runner, study, gate, _parent) = build(&"b".repeat(64));
    let outcome = run_acting(&mut runner, &study, &gate);
    assert_ne!(
        judge(&study, &outcome).result,
        StudyResult::Qualified,
        "a record for another unit fails the attempt"
    );
}
