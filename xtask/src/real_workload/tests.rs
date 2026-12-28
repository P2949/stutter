use super::{
    Results, evaluate,
    inventory::{collect, manifest_name, steam_titles},
    manifest::*,
    outcome::*,
};

fn metric(name: &str, direction: Direction) -> Metric {
    Metric {
        name: name.to_owned(),
        unit: "ms".to_owned(),
        direction,
    }
}

fn manifest() -> Manifest {
    Manifest {
        schema_version: 1,
        evidence_kind: EvidenceKind::ControlledReal,
        source_commit: "a".repeat(40),
        binary_sha256: "b".repeat(64),
        workload: "vkcube".into(),
        launch_mode: LaunchMode::Native,
        work_unit: "fixed 60 s scene".into(),
        command: vec!["vkcube".into()],
        time_boxed: true,
        instrumentation: vec!["mangohud".into()],
        context: Default::default(),
        warmup_seconds: 5,
        measure_seconds: 30,
        cooldown_seconds: 5,
        timeout_seconds: 120,
        max_pairs: 8,
        candidate: "cpu_affinity_profile".into(),
        primary: metric("runnable_p99_ms", Direction::LowerIsBetter),
        min_effect_percent: 10.0,
        equivalence_margin_percent: 3.0,
        guardrails: vec![Guardrail {
            metric: metric("frame_p99_ms", Direction::LowerIsBetter),
            max_regression_percent: 5.0,
        }],
        abort_rules: vec![ABORT_ON_GPU_FAULT.into()],
    }
}

fn facts() -> RunFacts {
    RunFacts {
        engineering_correct: true,
        ..RunFacts::default()
    }
}

fn pair(base: f64, treat: f64, guard_base: f64, guard_treat: f64) -> PairResult {
    PairResult {
        baseline_primary: base,
        treatment_primary: treat,
        baseline_guardrails: vec![guard_base],
        treatment_guardrails: vec![guard_treat],
    }
}

fn pairs(count: usize, base: f64, treat: f64, guard_treat: f64) -> Vec<PairResult> {
    // A little deterministic spread so the interval is not degenerate.
    (0..count)
        .map(|index| {
            let jitter = 1.0 + (index as f64 % 3.0 - 1.0) * 0.01;
            pair(base * jitter, treat * jitter, 10.0, guard_treat)
        })
        .collect()
}

#[test]
fn the_manifest_is_validated_before_anything_runs() {
    assert!(manifest().validate().is_ok());
    let mut bad = manifest();
    bad.max_pairs = 100;
    assert!(bad.validate().is_err(), "trials are capped");
    let mut bad = manifest();
    bad.min_effect_percent = 2.0;
    assert!(
        bad.validate().is_err(),
        "effect must exceed the equivalence margin"
    );
    let mut bad = manifest();
    bad.guardrails.clear();
    assert!(bad.validate().is_err());
    let mut bad = manifest();
    bad.binary_sha256 = "zz".into();
    assert!(bad.validate().is_err());
    let mut bad = manifest();
    bad.timeout_seconds = 10;
    assert!(bad.validate().is_err());
    let mut changed = manifest();
    changed.min_effect_percent = 9.0;
    assert_ne!(
        manifest().frozen_digest().unwrap(),
        changed.frozen_digest().unwrap()
    );
}

#[test]
fn arms_are_counterbalanced() {
    let manifest = manifest();
    let order: Vec<Arm> = (0..8).map(|slot| manifest.arm_at(slot)).collect();
    use Arm::{Baseline as A, Treatment as B};
    assert_eq!(order, vec![A, B, B, A, A, B, B, A]);
}

#[test]
fn a_clear_gain_with_held_guardrails_is_a_performance_pass() {
    let verdict = classify(&manifest(), &facts(), &pairs(8, 10.0, 7.0, 10.1));
    assert_eq!(verdict.outcome, Outcome::PerformancePass, "{verdict:?}");
    assert!(verdict.engineering_pass);
    assert!(verdict.ci_low >= 10.0);
}

#[test]
fn a_guardrail_regression_blocks_a_gain() {
    let verdict = classify(&manifest(), &facts(), &pairs(8, 10.0, 7.0, 12.0));
    assert_eq!(verdict.outcome, Outcome::NoBenefit);
    assert!(verdict.reason.contains("frame_p99_ms"));
}

#[test]
fn no_change_is_equivalent_and_never_repeated_into_a_pass() {
    let verdict = classify(&manifest(), &facts(), &pairs(8, 10.0, 10.0, 10.0));
    assert_eq!(verdict.outcome, Outcome::NoBenefit);
    assert!(
        verdict.reason.starts_with("equivalent"),
        "{}",
        verdict.reason
    );
}

#[test]
fn a_noisy_small_effect_is_inconclusive_not_a_pass() {
    let noisy: Vec<PairResult> = [5.0, 30.0, -8.0, 22.0, 2.0, 25.0]
        .iter()
        .map(|gain| pair(100.0, 100.0 - gain, 10.0, 10.0))
        .collect();
    assert_eq!(
        classify(&manifest(), &facts(), &noisy).outcome,
        Outcome::Inconclusive
    );
}

#[test]
fn faults_blocks_and_thin_data_come_first() {
    let mut safety = facts();
    safety.safety_fault = Some("amdgpu reset".into());
    assert_eq!(
        classify(&manifest(), &safety, &pairs(8, 10.0, 5.0, 10.0)).outcome,
        Outcome::SafetyAbort
    );
    let mut blocked = facts();
    blocked.blocked = Some("no benchmark".into());
    assert_eq!(
        classify(&manifest(), &blocked, &[]).outcome,
        Outcome::BlockedResource
    );
    assert_eq!(
        classify(&manifest(), &facts(), &pairs(3, 10.0, 5.0, 10.0)).outcome,
        Outcome::Inconclusive
    );
    let damaged = RunFacts {
        engineering_correct: false,
        ..RunFacts::default()
    };
    let verdict = classify(&manifest(), &damaged, &pairs(8, 10.0, 5.0, 10.0));
    assert_eq!(verdict.outcome, Outcome::Inconclusive);
    assert!(!verdict.engineering_pass);
    let invalid = vec![pair(0.0, 1.0, 1.0, 1.0); 5];
    assert_eq!(
        classify(&manifest(), &facts(), &invalid).outcome,
        Outcome::Inconclusive
    );
}

#[test]
fn evaluating_supplied_facts_never_qualifies_them() {
    let results = Results {
        facts: facts(),
        pairs: pairs(6, 100.0, 70.0, 10.0),
    };
    let evaluation = evaluate(&manifest(), &results);
    assert_eq!(evaluation.verdict.outcome, Outcome::PerformancePass);
    assert!(!evaluation.qualified);
    assert!(!evaluation.verdict.engineering_pass);
}

#[test]
fn summaries_report_percentiles_and_refuse_bad_data() {
    let summary = summarize(&(1..=100).map(f64::from).collect::<Vec<_>>()).unwrap();
    assert_eq!(
        (summary.n, summary.p50, summary.p95, summary.p99),
        (100, 50.0, 95.0, 99.0)
    );
    assert!(summarize(&[]).is_none());
    assert!(summarize(&[1.0, f64::NAN]).is_none());
}

#[test]
fn an_installed_game_without_a_repeatable_benchmark_is_a_blocked_resource() {
    let dir = std::env::temp_dir().join(format!("stutter-inventory-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("appmanifest_1.acf"),
        "\"AppState\"\n{\n\t\"appid\"\t\"1\"\n\t\"name\"\t\t\"Some Game\"\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("appmanifest_2.acf"),
        "\"AppState\"\n{\n\t\"name\"\t\t\"Proton Experimental\"\n}\n",
    )
    .unwrap();
    assert_eq!(steam_titles(&dir).unwrap(), vec!["Some Game".to_owned()]);
    assert!(
        collect(&dir, &[])
            .unwrap()
            .real_game_disposition
            .starts_with("BlockedResource")
    );
    let allowed = collect(&dir, &["Some Game".to_owned()]).unwrap();
    assert_eq!(allowed.qualifying_titles, vec!["Some Game".to_owned()]);
    assert!(allowed.real_game_disposition.starts_with("eligible"));
    assert_eq!(
        manifest_name("\t\"name\"\t\t\"X Y\""),
        Some("X Y".to_owned())
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_journal_that_shows_nothing_is_unknown_not_clean() {
    use super::health::gpu_faults_with;
    // Without permission journalctl exits zero with an empty log.
    assert_eq!(gpu_faults_with(1, |_| Some(String::new())), None);
    assert_eq!(gpu_faults_with(1, |_| None), None);
    let readable = gpu_faults_with(1, |args| {
        Some(if args.contains(&"short-unix") {
            "1700000000.1 host kernel: line\n".to_owned()
        } else {
            "amdgpu: GPU reset begin\n".to_owned()
        })
    });
    assert_eq!(readable.map(|faults| faults.len()), Some(1));
}

#[test]
fn a_journal_that_exits_zero_but_reports_skipped_files_is_not_a_clean_read() {
    use super::health::stderr_reports_a_problem;
    assert!(!stderr_reports_a_problem(b""));
    assert!(!stderr_reports_a_problem(
        b"Hint: You are currently not seeing messages from other users.\n"
    ));
    assert!(stderr_reports_a_problem(
        b"File /var/log/journal/x/system.journal corrupted or uncleanly shut down, renaming and replacing.\n"
    ));
    assert!(stderr_reports_a_problem(
        b"Journal file x is truncated, ignoring file.\n"
    ));
    assert!(stderr_reports_a_problem(
        b"No journal files were opened due to insufficient permissions.\n"
    ));
    assert!(stderr_reports_a_problem(
        b"Failed to open directory: Permission denied\n"
    ));
}

#[test]
fn an_unreadable_library_or_manifest_is_an_error_not_no_match_and_only_an_absent_one_is_empty() {
    let dir = std::env::temp_dir().join(format!("stutter-inventory-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // An absent library has no titles, and with no titles nothing qualifies.
    assert!(steam_titles(&dir.join("absent")).unwrap().is_empty());
    // A library that is not a directory cannot be read: that is not "no installed game".
    let file = dir.join("not-a-directory");
    std::fs::write(&file, b"x").unwrap();
    assert!(steam_titles(&file).is_err());
    assert!(collect(&file, &[]).is_err());
    // A manifest that cannot be read fails the whole inventory rather than being skipped.
    let library = dir.join("steamapps");
    std::fs::create_dir_all(library.join("appmanifest_9.acf")).unwrap();
    std::fs::write(
        library.join("appmanifest_1.acf"),
        "\"AppState\"\n{\n\t\"name\"\t\t\"Some Game\"\n}\n",
    )
    .unwrap();
    assert!(steam_titles(&library).is_err());
    // Files that are not app manifests are not read at all.
    std::fs::remove_dir(library.join("appmanifest_9.acf")).unwrap();
    std::fs::create_dir_all(library.join("appmanifest_7.txt")).unwrap();
    assert_eq!(
        steam_titles(&library).unwrap(),
        vec!["Some Game".to_owned()]
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A study is run only with the build and on the kernel its frozen manifest names (YX-13).
#[test]
fn a_manifest_binds_the_build_and_the_kernel_it_runs_on() {
    let mut manifest: super::Manifest = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "evidence_kind": "controlled_real", "source_commit": "a".repeat(40),
        "binary_sha256": "b".repeat(64), "workload": "w", "launch_mode": "native", "work_unit": "u",
        "command": ["w"], "time_boxed": false, "instrumentation": [], "context": {"kernel": "6.0"},
        "warmup_seconds": 0, "measure_seconds": 1, "cooldown_seconds": 0, "timeout_seconds": 5,
        "max_pairs": 4, "candidate": "gamemode",
        "primary": {"name": "m", "unit": "ms", "direction": "lower_is_better"},
        "min_effect_percent": 2.0, "equivalence_margin_percent": 1.0, "guardrails": [],
        "abort_rules": []
    }))
    .unwrap();
    super::check_binding(&manifest, "stutter 0.2.0 (git aaaaaaa)", "6.0").unwrap();
    assert!(super::check_binding(&manifest, "stutter 0.2.0 (git ccccccc)", "6.0").is_err());
    assert!(super::check_binding(&manifest, "stutter 0.2.0 (git aaaaaaa)", "6.1").is_err());
    manifest.context.clear();
    assert!(super::check_binding(&manifest, "stutter 0.2.0 (git aaaaaaa)", "6.0").is_err());
}
