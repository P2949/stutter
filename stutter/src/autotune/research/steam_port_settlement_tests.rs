use super::*;

struct Witness(Option<bool>);
impl SettlementWitness for Witness {
    fn settled(&mut self, _: &File, _: &DispatchContextV1) -> anyhow::Result<bool> {
        self.0.ok_or_else(|| anyhow::anyhow!("witness unavailable"))
    }
}

fn launched_port(witness: Option<Option<bool>>) -> ProductionSteamPort<Probe> {
    let mut port = ProductionSteamPort::new(
        "/s".into(),
        "/study".into(),
        "/a".into(),
        "/m".into(),
        crate::autotune::research::tests::intent().steam_client,
        vec![],
        Probe,
    );
    let tmp = tempfile::tempdir().unwrap();
    let dir = File::from(crate::syscall::open_dir_no_symlinks(tmp.path()).unwrap());
    let intent = crate::autotune::research::tests::intent();
    let slot = test_slot(crate::autotune::research::ProtonSource::Ge);
    let context = DispatchContextV1 {
        schema_version: 1,
        intent,
        slot,
        tickets: Default::default(),
        spec: crate::autotune::research::dispatch_context::ArmSpec {
            tool_dir: "/t".into(),
            study_compat_data: "/s".into(),
            arm_env: Default::default(),
            steamapps: "/a".into(),
            proton_manifest: "/m".into(),
        },
    };
    port.unsettled = true;
    port.dispatch = Some((dir, context));
    if let Some(answer) = witness {
        port = port.with_settlement_witness(Box::new(Witness(answer)));
    }
    port
}

/// Settles on the third look: a launch still in flight when the attempt was aborted.
struct LateWitness(std::sync::atomic::AtomicU32);
impl SettlementWitness for LateWitness {
    fn settled(&mut self, _: &File, _: &DispatchContextV1) -> anyhow::Result<bool> {
        let looks = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        Ok(looks >= 3)
    }
}
#[test]
fn a_settle_window_waits_for_a_launch_that_was_still_in_flight() {
    let mut port = launched_port(None)
        .with_settlement_witness(Box::new(LateWitness(Default::default())))
        .with_settle_window(Duration::from_secs(10));
    let started = std::time::Instant::now();
    assert!(port.stop().is_ok());
    assert!(started.elapsed() < Duration::from_secs(8));
    // With no window the first refusal is final.
    let mut strict =
        launched_port(None).with_settlement_witness(Box::new(LateWitness(Default::default())));
    assert!(strict.stop().is_err());
}

#[test]
fn the_stop_step_returns_at_once_and_settles_over_polls_inside_its_window() {
    use crate::autotune::research::steam_host::StopStep;
    let mut port = launched_port(None)
        .with_settlement_witness(Box::new(LateWitness(Default::default())))
        .with_settle_window(Duration::from_secs(10));
    let started = std::time::Instant::now();
    assert_eq!(port.stop_step(), StopStep::Pending);
    assert_eq!(port.stop_step(), StopStep::Pending);
    assert_eq!(port.stop_step(), StopStep::Settled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "no waiting inside a step"
    );
    // With no window the first refusal is final.
    let mut strict =
        launched_port(None).with_settlement_witness(Box::new(LateWitness(Default::default())));
    assert_eq!(strict.stop_step(), StopStep::Unsettled);
}

#[test]
fn only_an_independent_witness_clears_the_unsettled_state() {
    let mut port = launched_port(Some(Some(true)));
    assert!(port.stop().is_ok());
    assert!(!port.unsettled);
    // Idempotent once settled.
    assert!(port.stop().is_ok());
}

#[test]
fn a_missing_negative_or_failing_witness_never_settles() {
    for witness in [None, Some(Some(false)), Some(None)] {
        let mut port = launched_port(witness);
        assert!(port.stop().is_err());
        assert!(port.unsettled);
    }
    // Without a dispatch record there is nothing to witness.
    let mut port = launched_port(Some(Some(true)));
    port.dispatch = None;
    assert!(port.stop().is_err());
    assert!(port.unsettled);
}

struct Terminator(std::sync::Arc<std::sync::atomic::AtomicU32>, bool);
impl OwnedTerminator for Terminator {
    fn terminate_owned(&mut self, _: &File, _: &DispatchContextV1) -> anyhow::Result<()> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        anyhow::ensure!(self.1, "ownership could not be established");
        Ok(())
    }
}

#[test]
fn stop_runs_exact_owner_cleanup_but_only_a_witness_settles() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
    // Cleanup succeeding does not by itself settle the port.
    let mut port =
        launched_port(None).with_owned_terminator(Box::new(Terminator(calls.clone(), true)));
    assert!(port.stop().is_err());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(port.unsettled);
    // A witness still has to agree afterwards.
    let mut port = launched_port(Some(Some(true)))
        .with_owned_terminator(Box::new(Terminator(calls.clone(), true)));
    assert!(port.stop().is_ok());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    // A refused cleanup is logged and leaves the port unsettled when no witness settles it.
    let mut port = launched_port(Some(Some(false)))
        .with_owned_terminator(Box::new(Terminator(calls.clone(), false)));
    assert!(port.stop().is_err());
    assert!(port.unsettled);
    // Without a terminator nothing is ever signalled.
    let mut port = launched_port(None);
    assert!(port.stop().is_err());
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);
}
