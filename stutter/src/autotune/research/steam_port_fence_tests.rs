use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::*;

/// The final fence runs the competitor and Steam-session observation before the cheapest, most time-sensitive thermal
/// read, so nothing slow sits between that read and the submission (A47-05). On a fixture without a trusted Steam
/// inventory the fence refuses as a closed safe window, and the thermal read is never reached.
#[test]
fn the_final_fence_observes_the_session_before_the_thermal_read_and_refuses_a_closed_window() {
    let mut port = ProductionSteamPort::new(
        "/s".into(),
        "/study".into(),
        "/a".into(),
        "/m".into(),
        crate::autotune::research::tests::intent().steam_client,
        vec![(crate::autotune::research::ProtonSource::Ge, "/t/ge".into())],
        Probe,
    );
    let asked = Arc::new(AtomicBool::new(false));
    let flag = asked.clone();
    port.dispatch_recheck = Some(Box::new(move || {
        flag.store(true, Ordering::SeqCst);
        Some("ThermalNearCriticalLimit")
    }));
    let error = port.final_fence().unwrap_err();
    let failure = error
        .downcast_ref::<crate::autotune::research::driver_failure::LaunchFailure>()
        .expect("a typed launch failure");
    assert_eq!(failure.code, "SafeWindowClosed");
    assert!(
        !asked.load(Ordering::SeqCst),
        "the thermal read is the last observation"
    );
}
