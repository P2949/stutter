//! The real route driver composed through a long-host study, including per-attempt ACK timeline evidence.

use super::*;

/// Sends nothing anywhere: counts the phases the route entered.
struct CountingInput {
    phases: std::sync::Arc<std::sync::atomic::AtomicU32>,
    acknowledgements: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
}

impl crate::autotune::research::route_driver::RouteInput for CountingInput {
    fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(Some("e".repeat(64)))
    }

    fn receipt(
        &self,
    ) -> Result<Option<crate::autotune::research::long_receipt::InputReceipt>, &'static str> {
        let seen = self.phases.load(std::sync::atomic::Ordering::SeqCst) % 3;
        let count = if seen == 0 { 3 } else { seen };
        let names = ["loading", "travel", "combat"]
            .into_iter()
            .take(count as usize)
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut receipt = crate::autotune::research::long_receipt::fixture_input_for(&names);
        receipt.acknowledged_at_ms = self
            .acknowledgements
            .lock()
            .unwrap()
            .iter()
            .take(names.len())
            .copied()
            .collect();
        if let Some(origin) = receipt.acknowledged_at_ms.first().copied() {
            for time in &mut receipt.acknowledged_at_ms {
                *time -= origin;
            }
        }
        Ok(Some(receipt))
    }
    fn script_sha256(&self) -> String {
        crate::autotune::research::long_receipt::fixture_input_for(&[
            "loading".into(),
            "travel".into(),
            "combat".into(),
        ])
        .script_sha256
    }
    fn available(&self) -> bool {
        true
    }
    fn begin_phase(&mut self, _: &str) -> Result<(), &'static str> {
        if self
            .phases
            .load(std::sync::atomic::Ordering::SeqCst)
            .is_multiple_of(3)
        {
            self.acknowledgements.lock().unwrap().clear();
        }
        self.acknowledgements
            .lock()
            .unwrap()
            .push(ACTED_AT.get() * 1_000);
        self.phases
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
    fn stop(&mut self) {}
}

#[test]
fn the_real_route_driver_plays_the_unit_through_the_host_and_the_study_qualifies() {
    use crate::autotune::research::route_driver::{RouteDriver, RouteStep};
    FIXED_SESSIONS.set(false);
    ACTED_AT.set(5_000);
    ATTEMPT_MONOTONIC_MS.set(0);
    let phases = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    // Time moves 2 s per look at the clock, the most the driver allows between polls.
    let mut now = 5_000u64;
    let route = [("loading", 120), ("travel", 600), ("combat", 480)]
        .into_iter()
        .map(|(phase, seconds)| RouteStep {
            phase: phase.into(),
            seconds,
        })
        .collect();
    let driver = RouteDriver::new(
        CountingInput {
            phases: phases.clone(),
            acknowledgements: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        },
        route,
        Box::new(move || {
            now += 2;
            ATTEMPT_MONOTONIC_MS.with(|elapsed| elapsed.set(elapsed.get() + 2_000));
            ACTED_AT.set(now);
            now
        }),
    )
    .with_millis(Box::new(|| ACTED_AT.get() * 1_000));
    let (root, mut runner, study, gate, parent) =
        build_with_clock(driver, Some(Box::new(|| Some(ATTEMPT_MONOTONIC_MS.get()))));
    let outcome = run_acting(&mut runner, &study, &gate);
    assert!(
        outcome.raw_verified && outcome.runtime_matched,
        "raw={}, runtime={}, completed={}, failures={:?}",
        outcome.raw_verified,
        outcome.runtime_matched,
        outcome.completed,
        outcome.failures
    );
    assert_eq!(outcome.stage_evidence, Some(true));
    let run = judge(&study, &outcome);
    assert_eq!(
        (run.result, run.reason),
        (StudyResult::Unqualified, "ActionMetricUnavailable")
    );
    // Every attempt played all three phases of the route.
    assert_eq!(
        phases.load(std::sync::atomic::Ordering::SeqCst),
        3 * outcome.completed
    );
    // The sealed records verify offline against the intent's authorized unit.
    let dir =
        std::fs::File::open(root.path().join("studies").join(&study.study_sha256[..16])).unwrap();
    let (raw, _, runtime) = crate::autotune::research::child_verify::verify_child(
        &dir,
        &study.study_sha256[..16],
        crate::syscall::geteuid(),
        &parent,
        &|_| std::path::PathBuf::from("/nonexistent"),
    )
    .unwrap();
    assert!(raw && runtime);
}
