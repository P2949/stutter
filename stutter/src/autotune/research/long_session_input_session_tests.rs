//! A campaign-run session: whose helper gets the input, and when the session is brought up and taken down.

use super::*;

/// A provider that owns exactly the processes the test says it does, and records that it was started and stopped.
struct Provided {
    owns_helper: bool,
    calls: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl crate::autotune::research::route_driver::session_provider::SessionProvider for Provided {
    fn start(&mut self) -> Result<(), &'static str> {
        self.calls.lock().unwrap().push("start");
        Ok(())
    }
    fn owns(&mut self, _pid: u32) -> bool {
        self.owns_helper
    }
    fn stop(&mut self) -> Result<(), &'static str> {
        self.calls.lock().unwrap().push("stop");
        Ok(())
    }
    fn retire(&mut self) -> Result<(), &'static str> {
        // Retiring the attempt is its own call, so the next slot's binding is released only here and never by a plain stop.
        self.calls.lock().unwrap().push("retire");
        Ok(())
    }
}

/// With a campaign-run session the input goes only to a helper that session owns, the session is brought up when
/// prepared and taken down only when retired.
#[test]
fn a_campaign_run_session_refuses_a_helper_it_does_not_own_and_ends_only_when_retired() {
    for owns_helper in [false, true] {
        let rig = Rig::new();
        let helper = rig.helper();
        let clock = Arc::new(AtomicU64::new(100));
        let calls: Arc<std::sync::Mutex<Vec<&'static str>>> = Default::default();
        let config = rig.config(|_| {});
        let loaded = load(&config, uid()).unwrap();
        let mut loaded_input = loaded.input;
        loaded_input.helper_environment = own_seat_environment;
        let input = loaded_input
            .with_logind_dir(logind(&config, "seat7"))
            .with_session(Box::new(Provided {
                owns_helper,
                calls: calls.clone(),
            }));
        let ticks = clock.clone();
        let mut driver = RouteDriver::new(
            input,
            loaded.route,
            Box::new(move || ticks.load(Ordering::SeqCst)),
        )
        .with_save_dir(loaded.save_dir);
        let (mut child, process) = game(&OWN_SEAT);
        rig.focus(process.pid.as_u32());
        driver.prepare().unwrap();
        driver.start(&unit_for(&driver)).unwrap();
        driver.observe_process(Some(process));
        let progress = driver.poll();
        if owns_helper {
            assert!(matches!(progress, LongProgress::Running), "{progress:?}");
        } else {
            assert!(
                matches!(progress, LongProgress::Failed("LongSessionHelperNotOwned")),
                "{progress:?}"
            );
        }
        assert!(driver.abort().is_ok());
        assert_eq!(
            *calls.lock().unwrap(),
            ["start"],
            "stopping input ends no session"
        );
        assert_eq!(driver.retire(), Ok(()));
        assert_eq!(*calls.lock().unwrap(), ["start", "retire"]);
        drop(driver);
        let _ = helper.join();
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[test]
fn a_session_file_naming_its_processes_must_name_absolute_programs() {
    let rig = Rig::new();
    let relative = rig.config(|value| {
        value["owned_processes"] = serde_json::json!([{ "argv": ["compositor"] }]);
    });
    assert_eq!(
        load(&relative, uid()).err(),
        Some("LongSessionConfigInvalid")
    );
    let program = rig.dir.path().join("owned-compositor");
    std::fs::write(&program, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let named = rig.config(|value| {
        value["owned_processes"] = serde_json::json!([{ "argv": [program] }]);
    });
    assert!(load(&named, uid()).is_ok(), "loading starts nothing");
}

/// Copied variables are not enough: the kernel's session of the helper and of the game must be the same one.
#[test]
fn a_helper_with_copied_variables_but_another_kernel_session_gets_no_key() {
    let rig = Rig::new();
    let helper = rig.helper();
    let clock = Arc::new(AtomicU64::new(100));
    let mut driver = driver_on(&rig.config(|_| {}), &clock);
    driver.input.helper_environment = own_seat_environment;
    // Every process asked about is in a session of its own.
    driver.input.kernel_session = Some;
    let (mut child, process) = game(&OWN_SEAT);
    rig.focus(process.pid.as_u32());
    driver.start(&unit_for(&driver)).unwrap();
    driver.observe_process(Some(process));
    assert!(matches!(
        driver.poll(),
        LongProgress::Failed("SinkHelperNotInTheGameSession")
    ));
    drop(driver);
    assert_eq!(helper.join().unwrap(), Vec::<u8>::new());
    child.kill().unwrap();
    child.wait().unwrap();
}
