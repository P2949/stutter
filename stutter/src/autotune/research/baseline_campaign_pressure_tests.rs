//! The owned-pressure control driven through the whole funnel: the action study abstains, so the control runs; its
//! loaded attempt stays running while the campaign's session passes through baseline and load, the game's intervals
//! reach the real resident observer, and the stand-in controller acts when the gate lets it.

use std::{
    cell::RefCell,
    process::Command,
    sync::{Arc, Mutex, atomic::Ordering::SeqCst},
};

use super::{super::Route, *};
use crate::{
    autotune::research::{
        driver_attempts::tests::baseline_campaign::PRESSURE_FIXTURE,
        resident_observer::{ResidentObserver, SharedResident},
    },
    metrics::{IntervalRecord, LatencyHistogram},
    process_tree::TaskClass,
};

thread_local! {
    pub(super) static OBSERVER: RefCell<Option<SharedResident>> = const { RefCell::new(None) };
}

fn enabled() -> bool {
    PRESSURE_FIXTURE.with(std::cell::Cell::get)
}

/// Give a pressure campaign its resident observer, busy workers and a CPU list to place them on.
pub(in super::super) fn wire(mut attempts: DriverStudyAttempts) -> DriverStudyAttempts {
    if !enabled() {
        return attempts;
    }
    let observer: SharedResident = Arc::new(Mutex::new(ResidentObserver::default()));
    OBSERVER.with(|slot| *slot.borrow_mut() = Some(observer.clone()));
    attempts.pressure.worker = Some(|| {
        let mut command = Command::new("sh");
        command.args(["-c", "while :; do :; done"]);
        command
    });
    // The I/O writer: one process that creates the file it is given and writes it durably until the attempt ends.
    attempts.pressure.io_worker = Some(|file| {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "exec dd if=/dev/zero of=\"$0\" bs=64k count=100000 oflag=dsync status=none",
        ]);
        command.arg(file);
        command
    });
    attempts.pressure.game_shares_device = Some(true);
    // The game may use one physical core, so the separated control has cores of its own.
    attempts.pressure.target_cpus =
        std::fs::read_to_string("/sys/devices/system/cpu/cpu0/topology/thread_siblings_list")
            .ok()
            .map(|list| list.trim().to_owned());
    attempts.with_resident(observer)
}

/// While a control's attempt is inside the stretch its session needs, one poll of it: the game's interval, and the
/// controller asking to act once the load should be running.
pub(in super::super) fn loaded_attempt_continues(route: &mut Route) -> bool {
    let (true, Some(process), Some(acting)) = (enabled(), route.sighted, route.acting.as_mut())
    else {
        return false;
    };
    let now = route.clock.load(SeqCst);
    let elapsed = now.saturating_sub(route.started);
    let unit_seconds = u64::from(unit().duration_seconds);
    if elapsed >= unit_seconds {
        // The route completes on this poll, which the controller reached at the route's own end.
        route.polls = 1;
        return false;
    }
    if elapsed >= 340 {
        // Past the session: the rest of the route passes before the controller looks again.
        route.clock.store(route.started + unit_seconds, SeqCst);
        return true;
    }
    let delay = if elapsed > 70 { 9_000_000 } else { 2_000_000 };
    let mut histogram = LatencyHistogram::new();
    for _ in 0..200 {
        histogram.record(delay);
    }
    let record = IntervalRecord {
        elapsed_ms: now * 1_000,
        process_pid: Some(process.pid.as_u32()),
        process_start_ticks: Some(process.start_ticks),
        class: TaskClass::Game,
        samples: 200,
        max_ns: delay,
        histogram: histogram.snapshot(),
        psi_read: true,
        scheduler_timing: Some(crate::autotune::research::action_epochs::fixture_timing(
            now * 1_000,
        )),
        ..Default::default()
    };
    OBSERVER.with(|slot| {
        if let Some(observer) = slot.borrow().as_ref() {
            observer
                .lock()
                .unwrap()
                .observe_intervals_at(&[record], 0, now);
            // As the resident's sampler thread does: the observer's own reading of the load it was told to watch.
            observer.lock().unwrap().observe_load_at(now);
            for _ in 0..12 {
                observer.lock().unwrap().observe_gpu_at(
                    &crate::recorder::GpuSample {
                        render_node: Some("renderD128".into()),
                        gpu_busy_percent: Some(30),
                        ..Default::default()
                    },
                    now,
                    Some(crate::autotune::research::resident_observer::guard_events::origin::fixture_origin()),
                );
            }
        }
    });
    if elapsed >= 75 {
        acting.applies = true;
        acting.act(process, now);
        acting.applies = false;
    }
    // Long enough for the load's workers to be charged CPU time.
    std::thread::sleep(std::time::Duration::from_millis(5));
    route.clock.fetch_add(5, SeqCst);
    true
}

#[test]
fn an_abstained_action_is_followed_by_a_control_that_qualifies_through_the_whole_funnel() {
    PRESSURE_FIXTURE.with(|flag| flag.set(true));
    let mut run_of = campaign_with_an_action();
    run(&mut run_of);
    PRESSURE_FIXTURE.with(|flag| flag.set(false));
    let dispositions = run_of.driver.dispositions();
    let of = |stage: fn(&Stage) -> bool| {
        let found = dispositions.iter().find(|d| stage(&d.stage)).unwrap();
        (found.result, found.reason.clone())
    };
    assert_eq!(
        of(|s| matches!(s, Stage::Action(_))),
        (Some(StudyResult::Unqualified), "ActionNotIndicated".into()),
        "{dispositions:#?}"
    );
    assert_eq!(
        of(|s| matches!(s, Stage::PressureControl(_))),
        (Some(StudyResult::Qualified), String::new()),
        "{dispositions:#?}"
    );
    let verified = verify_all(&run_of);
    assert!(
        verified.children.iter().all(|c| c.problem.is_none()),
        "{:#?}",
        verified.children
    );
    assert!(verified.all_verified(), "{:?}", verified.budget_problem);
    assert!(verified.actions_restored(&dispositions));
    // A control whose action cannot be shown settled leaves restoration unproven, whatever the action study says.
    let control = dispositions
        .iter()
        .find(|d| matches!(d.stage, Stage::PressureControl(_)))
        .unwrap();
    let mut unsettled = verify_all(&run_of);
    for child in &mut unsettled.children {
        if control.study_sha256.starts_with(&child.study) {
            child.settlement = crate::autotune::research::action_coverage::Settlement::Unknown;
        }
    }
    assert!(!unsettled.actions_restored(&dispositions));
}

#[test]
fn an_action_the_controller_never_applied_is_a_justified_abstention_through_the_whole_campaign() {
    let mut run_of = campaign_with_an_action();
    run(&mut run_of);
    let dispositions = run_of.driver.dispositions();
    let action = dispositions
        .iter()
        .find(|d| matches!(d.stage, Stage::Action(_)))
        .expect("the action study is planned");
    assert_eq!(
        (action.result, action.reason.as_str()),
        (Some(StudyResult::Unqualified), "ActionNotIndicated"),
        "{dispositions:?}"
    );
    // The abstention needs its control, which ran; this controller never acts, so it proves nothing.
    let control = dispositions
        .iter()
        .find(|d| matches!(d.stage, Stage::PressureControl(_)))
        .expect("the control is planned");
    assert_eq!(
        (control.result, control.reason.as_str()),
        (Some(StudyResult::Unqualified), "PressureControlUnproven"),
    );
    // Everything else the funnel planned qualified.
    assert!(
        dispositions
            .iter()
            .filter(|d| !matches!(d.stage, Stage::Action(_) | Stage::PressureControl(_)))
            .all(|d| d.result == Some(StudyResult::Qualified)),
        "{dispositions:?}"
    );
    // The independent verification replays every child, including the abstention (its own record, no receipts).
    let results = run_of.results.path().to_path_buf();
    let verified = crate::autotune::research::child_verify::verify_children(
        &run_of.campaign,
        crate::syscall::geteuid(),
        &run_of.parent,
        &move |source| results.join(source.dir_name()),
    )
    .unwrap();
    assert!(
        verified.children.iter().all(|c| c.problem.is_none()),
        "{:?}",
        verified.children
    );
    assert!(
        verified.all_verified(),
        "missing {:?} budget {:?} {:?}",
        verified.missing,
        verified.budget_problem,
        verified
            .children
            .iter()
            .map(|c| (c.study.clone(), c.reconstruction, c.raw_files_verified))
            .collect::<Vec<_>>()
    );
    // A justified abstention applied nothing, so nothing is left to restore: the restoration check accepts it.
    assert!(verified.actions_restored(&dispositions));
    // And a campaign without the abstention record is refused at replay.
    let path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run_of.campaign)
    ))
    .unwrap();
    let study = std::fs::read_dir(path.join("studies"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.join(crate::autotune::research::action_coverage::ABSTENTION_RECORD)
                .is_file()
        })
        .expect("the abstention record");
    std::fs::remove_file(study.join(crate::autotune::research::action_coverage::ABSTENTION_RECORD))
        .unwrap();
    let results = run_of.results.path().to_path_buf();
    let tampered = crate::autotune::research::child_verify::verify_children(
        &run_of.campaign,
        crate::syscall::geteuid(),
        &run_of.parent,
        &move |source| results.join(source.dir_name()),
    )
    .unwrap();
    assert!(tampered.children.iter().any(|c| c.problem.is_some()));
}

/// One campaign holding every stage there is: six builds through the comparisons, the matched comparison, a feature, a
/// long action the controller leaves alone and the control that then qualifies it, and the diagnosis cases. The cases
/// show no condition here and the physical fault cases are the operator's; everything else qualifies and the whole
/// campaign verifies inside one budget.
#[test]
fn one_campaign_holding_every_stage_runs_and_verifies() {
    PRESSURE_FIXTURE.with(|flag| flag.set(true));
    SIX_BUILDS.with(|flag| flag.set(true));
    DIAGNOSIS_CASES.with(|flag| flag.set(true));
    let mut run_of = build_campaign(
        None,
        Some(crate::autotune::research::ResearchFactor::NtSync),
    );
    SIX_BUILDS.with(|flag| flag.set(false));
    DIAGNOSIS_CASES.with(|flag| flag.set(false));
    run(&mut run_of);
    PRESSURE_FIXTURE.with(|flag| flag.set(false));
    assert_eq!(run_of.parent.tools.len(), 6);
    let dispositions = run_of.driver.dispositions();
    let count =
        |wanted: fn(&Stage) -> bool| dispositions.iter().filter(|d| wanted(&d.stage)).count();
    assert!(
        count(|s| matches!(s, Stage::Feature(_))) >= 1,
        "{dispositions:#?}"
    );
    assert_eq!(count(|s| matches!(s, Stage::PressureControl(_))), 1);
    assert_eq!(count(|s| matches!(s, Stage::Diagnosis(_))), 6);
    for study in &dispositions {
        let expected = match study.stage {
            Stage::Action(_) => (Some(StudyResult::Unqualified), "ActionNotIndicated"),
            Stage::Diagnosis(_) => (Some(StudyResult::Unqualified), "DiagnosisConditionUnproven"),
            _ => (Some(StudyResult::Qualified), ""),
        };
        assert_eq!((study.result, study.reason.as_str()), expected, "{study:?}");
    }
    let verified = verify_all(&run_of);
    assert_eq!(verified.budget_problem, None);
    assert!(
        verified.children.iter().all(|c| c.problem.is_none()),
        "{:#?}",
        verified.children
    );
    assert!(verified.actions_restored(&dispositions));
}

#[path = "baseline_campaign_oracle_tests.rs"]
mod oracle;

/// Any file stands for the compiler a diagnosis campaign names: the rig's worker is a spinner, not a compile.
pub(in crate::autotune::research) fn stand_in_compiler(
    root: &std::path::Path,
) -> crate::autotune::research::oracle_cases::diagnosis_case::compile_load::CompileCase {
    let compiler = root.join("cc");
    std::fs::write(&compiler, "stand-in").unwrap();
    crate::autotune::research::oracle_cases::diagnosis_case::compile_load::CompileCase {
        compiler,
        compiler_sha256: stutter_core::hash::sha256_hex(b"stand-in"),
        max_throughput_loss_percent: 25,
    }
}
