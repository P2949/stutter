use super::*;
use crate::{
    autotune::research::{
        evidence_producers::WorkerExport,
        pressure_control::{FILE, attested, status},
    },
    metrics::LatencyHistogram,
};

const NOW: u64 = 9_000_000;
const ACTION: &str = "cpu-affinity-profile:game-main";

fn population(start: u64, end: u64, events: u64, delay_ns: u64) -> Population {
    let mut histogram = LatencyHistogram::new();
    for _ in 0..events {
        histogram.record(delay_ns);
    }
    Population {
        start_unix: start,
        end_unix: end,
        histogram: histogram.snapshot(),
        max_ns: delay_ns,
    }
}

fn export(transaction: (u64, u64, u64)) -> Vec<Value> {
    let mut export = WorkerExport::default();
    export.transaction("tx-control", ACTION, (5_000, 100), transaction);
    export.records().to_vec()
}

const CAMPAIGN: &str = "campaign-a";

/// The qualified controls these tests name.
fn one() -> [String; 1] {
    ["one".to_owned()]
}

/// The study directory of the campaign at `root` that holds the control.
fn control_study(root: &std::path::Path) -> std::path::PathBuf {
    let study = root.join("studies/one");
    std::fs::create_dir_all(&study).unwrap();
    study
}

/// The status of the control recorded in the directory at `path`, for this campaign.
fn status_at(path: &std::path::Path, me: &str, now: u64) -> Result<(), &'static str> {
    status(
        &std::fs::File::open(path).unwrap(),
        &["one".to_owned()],
        (CAMPAIGN, "boot-1"),
        (0, u64::MAX),
        me,
        now,
    )
}

/// What the two workers showed at each of `at`, consuming three ticks a second on their own CPU.
fn samples(
    at: impl Iterator<Item = u64>,
) -> Vec<crate::autotune::research::pressure_control::owned_load::LoadSample> {
    use crate::autotune::research::pressure_control::owned_load::{LoadReading, LoadSample};
    at.map(|unix| LoadSample {
        unix,
        monotonic_ms: unix * 1_000,
        workers: ["0", "2"]
            .map(|cpu| LoadReading {
                cpu_ticks: (unix - 1_000) * 3,
                cpus_allowed: cpu.into(),
                write_bytes: 0,
            })
            .to_vec(),
    })
    .collect()
}

fn good() -> PressureControlEvidence {
    PressureControlEvidence {
        schema: 1,
        campaign_sha256: CAMPAIGN.into(),
        binary_sha256: "aa".repeat(32),
        boot_id: "boot-1".into(),
        captured_unix: NOW - 10,
        load: LoadRecord {
            pid: stutter_core::ids::Pid::new(4_242),
            start_ticks: 99,
            uid: 1_000,
            workers: 2,
            processes: [(4_300u32, 0u32), (4_301, 2)]
                .into_iter()
                .map(|(pid, cpu)| {
                    crate::autotune::research::pressure_control::owned_load::LoadProcess {
                        pid: stutter_core::ids::Pid::new(pid),
                        start_ticks: 100,
                        cpus_allowed: cpu.to_string(),
                        cgroup: "/app.slice/stutter-research-load-1".into(),
                        assigned_cpu: Some(cpu),
                        cpu_ticks: 900,
                    }
                })
                .collect(),
            target_cpus: "0-11".into(),
            parent_cgroup: "/app.slice".into(),
            cgroup_device: 1,
            cgroup_inode: 42,
            parent_device: 7,
            parent_inode: 8,
            started_unix: 1_000,
            stopped_unix: 1_300,
            all_joined: true,
            cleaned: true,
            samples: samples((1_000..=1_300).step_by(20)),
        },
        baseline: population(900, 1_000, 1_500, 2_000_000),
        loaded: population(1_010, 1_290, 1_500, 9_000_000),
        action: ActionRecord {
            receipt: serde_json::json!({
                "action": "CpuAffinityProfile", "pid": 5_000, "start_ticks": 100, "uid": 1_000,
                "permitted_unix": 1_040, "applied_unix": 1_050, "settled_unix": 1_250,
                "transaction": "tx-control", "peak_tokens": 1,
                "original": crate::autotune::research::evidence_producers::kernel_state_json(5_000, 100, 1_000),
                "applied": crate::autotune::research::evidence_producers::kernel_state_applied_json(5_000, 100, 1_000),
                "restored": crate::autotune::research::evidence_producers::kernel_state_json(5_000, 100, 1_000),
            }),
            worker_transactions: export((1_049, 1_050, 1_250)),
        },
    }
}

#[test]
fn every_field_of_the_receipt_is_derived_from_the_raw_record_and_it_attests() {
    let receipt = reconstruct(&good()).unwrap();
    assert!(receipt.load_owned_by_campaign);
    assert_eq!(receipt.scoped_events, 1_500);
    assert!(receipt.baseline_runnable_p95_ms > 0.0);
    assert!(receipt.loaded_runnable_p95_ms > receipt.baseline_runnable_p95_ms);
    assert!(receipt.action_applied && receipt.restored_independently);
    assert_eq!(attested(&receipt, &"aa".repeat(32), NOW), Ok(()));
}

#[test]
fn a_load_that_never_ended_or_was_not_joined_or_a_window_outside_it_cannot_stand() {
    let derived = |edit: &dyn Fn(&mut PressureControlEvidence)| {
        let mut bad = good();
        edit(&mut bad);
        reconstruct(&bad)
    };
    let attests = |edit: &dyn Fn(&mut PressureControlEvidence)| {
        derived(edit).map(|receipt| attested(&receipt, &"aa".repeat(32), NOW))
    };
    // A load whose workers were not all joined, or that has no end, is not one the campaign owned.
    assert_eq!(
        attests(&|e| e.load.all_joined = false),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    // Nor is one whose cgroup was made somewhere else than under the campaign's own, or that does not say where.
    for parent in ["/other.slice", ""] {
        assert_eq!(
            attests(&|e| e.load.parent_cgroup = parent.into()),
            Ok(Err("PressureNotOwnedByCampaign"))
        );
    }
    // A named directory with no recorded kernel generation is not an identified one.
    assert_eq!(
        attests(&|e| e.load.cgroup_inode = 0),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    // A load with no end cannot contain the window counted under it.
    assert_eq!(
        derived(&|e| e.load.stopped_unix = e.load.started_unix).err(),
        Some("PressureWindowsNotOrderedAroundTheLoad")
    );
    // The populations must sit before the load and inside it.
    assert_eq!(
        derived(&|e| e.baseline.end_unix = 1_100).err(),
        Some("PressureWindowsNotOrderedAroundTheLoad")
    );
    assert_eq!(
        derived(&|e| e.loaded.end_unix = 1_400).err(),
        Some("PressureWindowsNotOrderedAroundTheLoad")
    );
    // A population that is not a valid canonical one, or an empty interval, is refused.
    assert_eq!(
        derived(&|e| e.loaded.histogram.pop().map(|_| ()).unwrap_or(())).err(),
        Some("PressurePopulationInvalid")
    );
    assert_eq!(
        derived(&|e| e.loaded.start_unix = e.loaded.end_unix).err(),
        Some("PressurePopulationInvalid")
    );
    // Too few events, and a load that did not press, are named by the receipt's own checks.
    assert_eq!(
        attests(&|e| {
            e.baseline = population(900, 1_000, 100, 2_000_000);
            e.loaded = population(1_010, 1_290, 100, 9_000_000);
        }),
        Ok(Err("PressureControlTooFewEvents"))
    );
    assert_eq!(
        attests(&|e| e.loaded = population(1_010, 1_290, 1_500, 1_000_000)),
        Ok(Err("PressureNotObserved"))
    );
}

#[test]
fn the_action_counts_only_when_the_gate_and_the_worker_agree_it_was_held_and_restored_on_that_process()
 {
    let attests = |edit: &dyn Fn(&mut PressureControlEvidence)| {
        let mut bad = good();
        edit(&mut bad);
        attested(&reconstruct(&bad).unwrap(), &"aa".repeat(32), NOW)
    };
    // Held outside the loaded window: not applied under the load.
    assert_eq!(
        attests(&|e| e.action.receipt["settled_unix"] = 1_500.into()),
        Err("PressureControlActionNotApplied")
    );
    assert_eq!(
        attests(&|e| e.action.receipt["applied_unix"] = 1_005.into()),
        Err("PressureControlActionNotApplied")
    );
    // The worker never shows it restored, or shows another process's transaction, or nothing at all.
    assert_eq!(
        attests(&|e| {
            e.action.worker_transactions.pop();
        }),
        Err("PressureControlActionNotApplied")
    );
    assert_eq!(
        attests(&|e| e.action.receipt["pid"] = 6_000.into()),
        Err("PressureControlActionNotApplied")
    );
    assert_eq!(
        attests(&|e| e.action.worker_transactions.clear()),
        Err("PressureControlActionNotApplied")
    );
    // Applied and worker-confirmed, but the kernel state after is not the state before: not restored.
    assert_eq!(
        attests(&|e| e.action.receipt["restored"] = serde_json::json!({ "cpus_allowed": "0-3" })),
        Err("PressureControlNotRestored")
    );
    assert_eq!(
        attests(&|e| e.action.receipt["original"] = Value::Null),
        Err("PressureControlNotRestored")
    );
}

#[test]
fn the_status_is_derived_from_the_raw_record_and_a_receipt_beside_it_must_say_the_same() {
    let me = "aa".repeat(32);
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(status_at(dir.path(), &me, NOW), Err("NoPressureControl"));
    let study = control_study(dir.path());
    let write = |name: &str, bytes: Vec<u8>| std::fs::write(study.join(name), bytes).unwrap();
    write(EVIDENCE_FILE, b"{".to_vec());
    assert_eq!(
        status_at(dir.path(), &me, NOW),
        Err("PressureControlUnusable")
    );
    write(EVIDENCE_FILE, serde_json::to_vec(&good()).unwrap());
    assert_eq!(status_at(dir.path(), &me, NOW), Ok(()));
    // A receipt that states what the record supports is accepted; one that claims more is not.
    let derived = reconstruct(&good()).unwrap();
    write(FILE, serde_json::to_vec(&derived).unwrap());
    assert_eq!(status_at(dir.path(), &me, NOW), Ok(()));
    let mut inflated = derived;
    inflated.scoped_events += 1;
    write(FILE, serde_json::to_vec(&inflated).unwrap());
    assert_eq!(
        status_at(dir.path(), &me, NOW),
        Err("PressureControlNotFromEvidence")
    );
    // A receipt with no raw record behind it is nothing.
    std::fs::remove_file(study.join(EVIDENCE_FILE)).unwrap();
    assert_eq!(status_at(dir.path(), &me, NOW), Err("NoPressureControl"));
}

#[test]
fn a_control_recorded_for_another_campaign_proves_nothing_here() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        control_study(dir.path()).join(EVIDENCE_FILE),
        serde_json::to_vec(&good()).unwrap(),
    )
    .unwrap();
    let folder = std::fs::File::open(dir.path()).unwrap();
    let me = "aa".repeat(32);
    assert_eq!(
        status(
            &folder,
            &one(),
            (CAMPAIGN, "boot-1"),
            (0, u64::MAX),
            &me,
            NOW
        ),
        Ok(())
    );
    assert_eq!(
        status(
            &folder,
            &one(),
            (CAMPAIGN, "another-boot"),
            (0, u64::MAX),
            &me,
            NOW
        ),
        Err("PressureControlForAnotherCampaign")
    );
    // Measured outside the campaign's own authorization, it is not this campaign's control.
    for window in [(NOW, u64::MAX), (0, 1)] {
        assert_eq!(
            status(&folder, &one(), (CAMPAIGN, "boot-1"), window, &me, NOW),
            Err("PressureControlOutsideTheCampaign")
        );
    }
    assert_eq!(
        status(
            &folder,
            &one(),
            ("campaign-b", "boot-1"),
            (0, u64::MAX),
            &me,
            NOW
        ),
        Err("PressureControlForAnotherCampaign")
    );
}

/// A population below the floor is not made up for by the other one: each side of the comparison needs it.
#[test]
fn a_sparse_baseline_is_too_few_events_even_when_the_loaded_population_is_large() {
    let mut evidence = good();
    for bucket in &mut evidence.baseline.histogram {
        bucket.count /= 2;
    }
    for bucket in &mut evidence.loaded.histogram {
        bucket.count *= 10;
    }
    let receipt = reconstruct(&evidence).unwrap();
    assert_eq!(receipt.scoped_events, 750);
    let me = "aa".repeat(32);
    assert_eq!(
        crate::autotune::research::pressure_control::attested(&receipt, &me, receipt.captured_unix),
        Err("PressureControlTooFewEvents")
    );
}

/// A load whose workers are not identified processes of their own cannot stand as the campaign's.
#[test]
fn a_load_without_identified_worker_processes_is_not_owned() {
    for edit in [
        (|e: &mut PressureControlEvidence| e.load.processes.clear()) as fn(&mut _),
        |e| e.load.processes[0].pid = e.load.pid,
        |e| e.load.processes[1].start_ticks = 0,
    ] {
        let mut evidence = good();
        edit(&mut evidence);
        let receipt = reconstruct(&evidence).unwrap();
        assert!(!receipt.load_owned_by_campaign);
    }
}

#[test]
fn workers_that_were_not_on_the_games_cpus_or_consumed_nothing_are_no_competition() {
    let owned = |edit: &dyn Fn(&mut LoadRecord)| {
        let mut evidence = good();
        edit(&mut evidence.load);
        reconstruct(&evidence).unwrap().load_owned_by_campaign
    };
    assert!(owned(&|_| {}));
    for edit in [
        (|load: &mut LoadRecord| load.target_cpus.clear()) as fn(&mut LoadRecord),
        |load| load.target_cpus = "4-11".into(),
        |load| load.processes[0].assigned_cpu = None,
        // Moved off its CPU before it was stopped.
        |load| load.processes[0].cpus_allowed = "0-11".into(),
        |load| load.processes[1].cpu_ticks = 0,
    ] {
        assert!(!owned(&edit));
    }
}

/// One reading at the end says nothing about the stretch: the load is read through it, and any reading that shows a
/// worker elsewhere, a hole in the readings or clocks that disagree leaves no owned load.
#[test]
fn a_load_that_was_not_seen_competing_through_the_stretch_is_not_owned() {
    let edits: [&dyn Fn(&mut PressureControlEvidence); 8] = [
        &|e| e.load.processes[0].cgroup = "/app.slice".into(),
        &|e| e.load.samples.clear(),
        &|e| e.load.samples.truncate(2),
        &|e| {
            e.load.samples.remove(7);
            e.load.samples.remove(7);
        },
        &|e| e.load.samples[5].workers[1].cpus_allowed = "0-11".into(),
        &|e| e.load.samples[5].workers[0].cpu_ticks = 0,
        &|e| e.load.samples[15].monotonic_ms += 60_000,
        &|e| {
            for sample in &mut e.load.samples {
                sample.workers[0].cpu_ticks = 900;
            }
        },
    ];
    for (case, edit) in edits.iter().enumerate() {
        let mut bad = good();
        edit(&mut bad);
        let receipt = reconstruct(&bad).unwrap();
        assert_eq!(
            attested(&receipt, &"aa".repeat(32), NOW),
            Err("PressureNotOwnedByCampaign"),
            "case {case}"
        );
    }
}

#[test]
fn a_duplicated_worker_or_a_cgroup_with_no_device_is_not_an_owned_load() {
    let attests = |edit: &dyn Fn(&mut PressureControlEvidence)| {
        let mut bad = good();
        edit(&mut bad);
        reconstruct(&bad).map(|receipt| attested(&receipt, &"aa".repeat(32), NOW))
    };
    // One process counted as two workers: its readings are reused as another's.
    assert_eq!(
        attests(&|e| {
            let copy = e.load.processes[0].clone();
            e.load.processes[1] = copy;
        }),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    // A directory recorded without the device of its kernel generation is not an identified one.
    assert_eq!(
        attests(&|e| e.load.cgroup_device = 0),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    // A load made with no recorded parent generation, or in its own parent, was not created under the campaign.
    assert_eq!(
        attests(&|e| e.load.parent_inode = 0),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    assert_eq!(
        attests(&|e| {
            e.load.parent_device = e.load.cgroup_device;
            e.load.parent_inode = e.load.cgroup_inode;
        }),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
}

#[test]
fn a_same_named_cgroup_elsewhere_or_a_lookalike_parent_is_not_the_owned_load() {
    // Q-07: ownership is the exact directory under the campaign's own cgroup, never a name that merely looks right.
    let attests = |edit: &dyn Fn(&mut PressureControlEvidence)| {
        let mut bad = good();
        edit(&mut bad);
        reconstruct(&bad).map(|receipt| attested(&receipt, &"aa".repeat(32), NOW))
    };
    let own = good().load.processes[0].cgroup.clone();
    let (parent, name) = own.rsplit_once('/').unwrap();
    // The owned-load name, but under an unrelated directory.
    let elsewhere = format!("/unrelated{parent}/{name}");
    assert_eq!(
        attests(&|e| e
            .load
            .processes
            .iter_mut()
            .for_each(|w| w.cgroup = elsewhere.clone())),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    // The right parent but a name that is not an owned-load name.
    let renamed = format!("{parent}/not-a-load");
    assert_eq!(
        attests(&|e| e
            .load
            .processes
            .iter_mut()
            .for_each(|w| w.cgroup = renamed.clone())),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
    // A parent that only starts like the campaign's own is a different directory.
    assert_eq!(
        attests(&|e| e.load.parent_cgroup =
            format!("{}-sibling", e.load.parent_cgroup.trim_end_matches('/'))),
        Ok(Err("PressureNotOwnedByCampaign"))
    );
}
