//! The attested seat is re-read while the route plays.
use super::*;

/// The seat is read again before every delivery: a session logind has since put elsewhere gets no further key.
#[test]
fn a_seat_that_moves_after_the_session_is_bound_releases_held_keys_and_fails_the_session() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let config = rig.config(|_| {});
    let mut driver = driver_on(&config, &clock);
    let (mut child, process) = game(&OWN_SEAT);
    rig.focus(process.pid.as_u32());
    driver.start(&unit_for(&driver)).unwrap();
    driver.observe_process(Some(process));
    assert!(matches!(driver.poll(), LongProgress::Running));
    logind(&config, "seat0");
    clock.store(101, Ordering::SeqCst);
    let lost = driver.poll();
    assert!(
        matches!(lost, LongProgress::Failed("GameSeatNotConfirmedByLogind")),
        "{lost:?}"
    );
    drop(driver);
    assert_eq!(keys(&helper.join().unwrap()), [(17, 1), (17, 0)]);
    let _ = child.kill();
    let _ = child.wait();
}
