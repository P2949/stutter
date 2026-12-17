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

/// After the marker, an expired authorization or a stale idle reading still refuses the launch (A48-04).
#[test]
fn the_reading_after_the_marker_refuses_a_stale_idle_time_and_a_closed_window() {
    let mut intent = crate::autotune::research::tests::intent();
    let mut port = ProductionSteamPort::new(
        "/s".into(),
        "/study".into(),
        "/a".into(),
        "/m".into(),
        intent.steam_client.clone(),
        vec![(crate::autotune::research::ProtonSource::Ge, "/t/ge".into())],
        Probe,
    );
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    intent.issued_unix_seconds = now - 10;
    intent.deadline_unix_seconds = now + 600;
    let code = |port: &mut ProductionSteamPort<Probe>, intent: &_| {
        port.after_marker(intent).err().map(|error| {
            error
                .downcast_ref::<crate::autotune::research::driver_failure::LaunchFailure>()
                .expect("a typed launch failure")
                .code
        })
    };
    assert_eq!(code(&mut port, &intent), Some("DesktopIdleExpired"));
    port.idle_at = Some(std::time::Instant::now());
    assert_eq!(code(&mut port, &intent), None);
    intent.deadline_unix_seconds = now;
    assert_eq!(
        code(&mut port, &intent),
        Some("AuthorizationExpiredBeforeLaunch")
    );
}
