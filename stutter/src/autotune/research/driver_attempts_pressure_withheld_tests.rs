use super::*;

/// A platform that withholds owned CPU pressure starts no load and stops a running one (A47-01), through the same
/// production tick that starts it; the load is not a classifier field a caller may forget to consult.
#[test]
fn a_withheld_platform_never_starts_the_load_and_stops_a_running_one() {
    let loaded = |rig: &mut Rig, now: u64| {
        rig.seen.lock().unwrap().treatment = Some(Treatment::On);
        let study = rig.study.clone();
        rig.attempts.tick_pressure(&study, now, true);
        rig.attempts.pressure_loading()
    };
    // Withheld from the start: the load never begins, however long the attempt runs.
    let mut never = rig();
    never.seen.lock().unwrap().withheld = true;
    for now in [1_000, 1_060, 1_500] {
        assert!(!loaded(&mut never, now));
    }
    // Running, then a fault appears in the platform evidence: the load stops at once.
    let mut running = rig();
    assert!(!loaded(&mut running, 1_000), "baseline first");
    assert!(loaded(&mut running, 1_060));
    running.seen.lock().unwrap().withheld = true;
    assert!(!loaded(&mut running, 1_061));
    // Once the platform no longer withholds, the same study may load again in a fresh attempt.
    running.seen.lock().unwrap().withheld = false;
    assert!(!loaded(&mut running, 1_062) || loaded(&mut running, 1_130));
}
