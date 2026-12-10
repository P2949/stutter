use super::*;
use crate::{autotune::research::evidence_producers::WorkerExport, metrics::LatencyHistogram};

const ACTION: &str = "cpu-affinity-profile:game-main";
const PLAN: Plan = Plan {
    workers: 1,
    baseline_seconds: 20,
    loaded_seconds: 20,
};

/// A worker that really consumes CPU, as the load worker does.
fn busy() -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", "while :; do :; done"]);
    command
}

/// This process's own allowed list, and `count` CPUs of it (repeating the first where the plan asks for more).
fn here(count: usize) -> (String, Vec<u32>) {
    let allowed = std::fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .unwrap()
        .trim()
        .to_owned();
    let first = crate::topology::parse_cpu_list(&allowed).unwrap()[0];
    (allowed, vec![first; count])
}

fn session(plan: Plan) -> PressureSession {
    PressureSession::new(plan, here(plan.workers.min(8)))
        .unwrap()
        .with_worker(Box::new(|_, _| busy()))
}

fn finished() -> Schedule {
    let mut session = session(PLAN);
    for now in [1_000, 1_010] {
        assert_eq!(session.tick(now, false), Ok(None));
        assert!(!session.loading(), "no load during the baseline");
    }
    assert_eq!(session.tick(1_020, false), Ok(None));
    assert!(session.loading());
    assert_eq!(session.tick(1_039, false), Ok(None));
    // Long enough for the worker to be charged CPU time.
    std::thread::sleep(std::time::Duration::from_millis(200));
    let schedule = session.tick(1_040, false).unwrap().unwrap();
    assert_eq!(session.tick(1_041, false), Err("PressureSessionOver"));
    schedule
}

/// One interval per second, 100 events each, slower while loaded.
fn epochs() -> Vec<Epoch> {
    (999..=1_041)
        .map(|unix| {
            let delay = if unix > 1_020 { 9_000_000 } else { 2_000_000 };
            let mut histogram = LatencyHistogram::new();
            for _ in 0..100 {
                histogram.record(delay);
            }
            Epoch {
                unix,
                source_ms: unix.saturating_sub(1) * 1_000,
                scheduler_timing: Some(super::super::super::action_epochs::fixture_timing(
                    unix.saturating_sub(1) * 1_000,
                )),
                events: 100,
                max_ns: delay,
                counts: histogram.snapshot().iter().map(|b| b.count).collect(),
            }
        })
        .collect()
}

fn action(applied: u64, settled: u64) -> (Value, Vec<Value>) {
    let mut export = WorkerExport::default();
    export.transaction("tx", ACTION, (5_000, 100), (applied - 1, applied, settled));
    (
        serde_json::json!({
            "action": "CpuAffinityProfile", "pid": 5_000, "start_ticks": 100, "uid": 1_000,
            "permitted_unix": applied - 1, "applied_unix": applied, "settled_unix": settled,
            "transaction": "tx-control", "peak_tokens": 1,
                "original": crate::autotune::research::evidence_producers::kernel_state_json(5_000, 100, 1_000),
                "applied": crate::autotune::research::evidence_producers::kernel_state_applied_json(5_000, 100, 1_000),
                "restored": crate::autotune::research::evidence_producers::kernel_state_json(5_000, 100, 1_000),
        }),
        export.records().to_vec(),
    )
}

#[test]
fn a_session_is_baseline_then_load_then_joined_and_its_record_attests() {
    let schedule = finished();
    assert_eq!(schedule.baseline, (1_000, 1_020));
    assert_eq!(schedule.loaded, (1_020, 1_040));
    assert!(schedule.load.all_joined);
    let (receipt, worker) = action(1_022, 1_038);
    let binary = "aa".repeat(32);
    let evidence = assemble(
        &schedule,
        &epochs(),
        std::slice::from_ref(&receipt),
        worker,
        ("campaign-a", "boot-1"),
        &binary,
        1_041,
    )
    .unwrap();
    let derived = reconstruct(&evidence).unwrap();
    assert!(derived.loaded_runnable_p95_ms > derived.baseline_runnable_p95_ms);

    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let study = dir.path().join("studies/one");
    std::fs::create_dir_all(&study).unwrap();
    std::fs::set_permissions(&study, std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = std::fs::File::open(&study).unwrap();
    record(&handle, &evidence).unwrap();
    assert!(record(&handle, &evidence).is_err(), "never over a record");
    assert_eq!(
        crate::autotune::research::pressure_control::status(
            &std::fs::File::open(dir.path()).unwrap(),
            &["one".to_owned()],
            ("campaign-a", "boot-1"),
            (0, 2_000),
            &binary,
            1_041
        ),
        Ok(())
    );
}

#[test]
fn an_action_outside_the_loaded_stretch_or_too_few_events_is_no_control() {
    let schedule = finished();
    let assemble_with = |receipts: &[Value], worker: Vec<Value>, epochs: &[Epoch]| {
        assemble(
            &schedule,
            epochs,
            receipts,
            worker,
            ("campaign-a", "boot-1"),
            &"aa".repeat(32),
            1_041,
        )
        .err()
    };
    let (early, worker) = action(1_005, 1_038);
    assert_eq!(
        assemble_with(&[early], worker, &epochs()),
        Some("PressureControlActionNotApplied")
    );
    let (receipt, worker) = action(1_022, 1_038);
    let sparse: Vec<Epoch> = epochs().into_iter().step_by(4).collect();
    assert!(assemble_with(&[receipt], worker, &sparse).is_some());
}

#[test]
fn a_halt_a_backward_clock_or_a_dead_worker_ends_the_session_without_a_schedule() {
    for halt_at in [1_000, 1_020, 1_030] {
        let mut session = session(PLAN);
        let outcome = [1_000, 1_020, 1_030]
            .into_iter()
            .find_map(|now| session.tick(now, now == halt_at).err());
        assert_eq!(outcome, Some("PressureControlHalted"));
        assert!(!session.loading(), "the load was stopped");
    }
    let mut back = session(PLAN);
    back.tick(1_000, false).unwrap();
    assert_eq!(back.tick(999, false), Err("PressureClockWentBack"));

    let mut dead = PressureSession::new(PLAN, here(1))
        .unwrap()
        .with_worker(Box::new(|_, _| Command::new("true")));
    dead.tick(1_000, false).unwrap();
    dead.tick(1_020, false).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(300));
    assert_eq!(dead.tick(1_021, false), Err("PressureLoadEndedEarly"));
}

#[test]
fn an_unbounded_stretch_or_an_oversized_load_is_refused() {
    assert!(
        PressureSession::new(
            Plan {
                loaded_seconds: MAX_SECONDS,
                ..PLAN
            },
            here(1)
        )
        .is_err()
    );
    let mut large = session(Plan {
        workers: 1_000,
        ..PLAN
    });
    large.tick(1_000, false).unwrap();
    assert_eq!(large.tick(1_020, false), Err("OwnedLoadSizeRefused"));
}
