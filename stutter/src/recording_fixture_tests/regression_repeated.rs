use super::*;
use crate::report::{ComparisonScope, compare_repeated};

/// Runs of the minimal fixture with the given p99 values, one directory each.
fn runs(root: &Path, name: &str, p99: &[u64]) -> Vec<PathBuf> {
    p99.iter()
        .enumerate()
        .map(|(index, p99)| {
            let dir = root.join(format!("{name}-{index}"));
            write_minimal_recording_fixture(&dir);
            let path = dir.join("session.json");
            let mut session: serde_json::Value =
                serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            session["tasks"][0]["latency"]["p99_ns"] = (*p99).into();
            session["workload_label"] = "fixture".into();
            fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
            dir
        })
        .collect()
}

#[test]
fn runs_that_name_no_workload_are_not_compared() {
    let root = tempfile::tempdir().unwrap();
    let base = runs(root.path(), "base", &[2_000_000; 4]);
    let current = runs(root.path(), "current", &[2_000_000; 4]);
    for dir in base.iter().chain(&current) {
        let path = dir.join("session.json");
        let mut session: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        session["workload_label"] = serde_json::Value::Null;
        fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
    }
    let compare = |allow_unlabeled| {
        let scope = ComparisonScope {
            allow_unlabeled,
            ..Default::default()
        };
        compare_repeated(&base, &current, Some(1.0), None, scope)
    };
    let why = compare(false).unwrap_err().to_string();
    assert!(why.contains("--allow-unlabeled"), "{why}");
    assert!(compare(true).unwrap().passed);
}

#[test]
fn repeated_runs_tell_a_regression_from_overlapping_noise() {
    let root = tempfile::tempdir().unwrap();
    let ms = 1_000_000;
    let base = runs(root.path(), "base", &[2 * ms, 3 * ms, 2 * ms, 3 * ms]);
    let check = |name: &str, p99: [u64; 4]| {
        let current = runs(root.path(), name, &p99);
        compare_repeated(&base, &current, Some(1.0), None, ComparisonScope::default()).unwrap()
    };
    let same = check("same", [3 * ms, 2 * ms, 3 * ms, 2 * ms]);
    assert!(same.passed && same.violations.is_empty() && same.inconclusive.is_empty());
    assert!((same.separation_probability - 1.0 / 70.0).abs() < 1e-12);
    let worse = check("worse", [8 * ms, 9 * ms, 8 * ms, 9 * ms]);
    assert!(!worse.passed);
    assert_eq!((worse.violations.len(), worse.inconclusive.len()), (1, 0));
    // The median moved past the threshold, but one current run is as good as the baseline.
    let noisy = check("noisy", [2 * ms, 9 * ms, 9 * ms, 9 * ms]);
    assert!(!noisy.passed);
    assert_eq!((noisy.violations.len(), noisy.inconclusive.len()), (0, 1));

    let refused = |base: &[PathBuf], current: &[PathBuf]| {
        compare_repeated(base, current, Some(1.0), None, ComparisonScope::default())
            .unwrap_err()
            .to_string()
    };
    assert!(refused(&base, &base[..3]).contains("at least 4 runs"));
    assert!(refused(&base, &base).contains("named twice"));
}

/// A task the baseline never had has no delta, so its own latency is held against the threshold (PLAN R2-08).
#[test]
fn a_task_new_in_the_current_runs_is_judged_by_the_threshold_itself() {
    let root = tempfile::tempdir().unwrap();
    let ms = 1_000_000;
    let base = runs(root.path(), "base", &[2 * ms; 4]);
    let current = runs(root.path(), "new", &[2 * ms; 4]);
    for dir in &current {
        let path = dir.join("session.json");
        let mut session: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut task = session["tasks"][0].clone();
        task["comm"] = "newcomer".into();
        task["tid"] = 999_999.into();
        task["latency"]["p99_ns"] = (8 * ms).into();
        session["tasks"].as_array_mut().unwrap().push(task);
        fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
    }

    let repeated = |p99_ms| {
        compare_repeated(
            &base,
            &current,
            Some(p99_ms),
            None,
            ComparisonScope::default(),
        )
        .unwrap()
    };
    let over = repeated(7.0);
    assert_eq!(over.violations.len(), 1);
    assert_eq!(over.violations[0].comm, "newcomer");
    assert!(repeated(9.0).passed);
    let single = |p99_ms| crate::report::check_percentile_regression(&base[0], &current[0], p99_ms);
    assert!(single(7.0).is_err());
    single(9.0).unwrap();
}

/// A task only some current runs hold cannot show separation, and is not skipped either (PLAN R2-08).
#[test]
fn a_task_in_only_some_current_runs_is_inconclusive_when_it_is_over_the_threshold() {
    let root = tempfile::tempdir().unwrap();
    let ms = 1_000_000;
    let base = runs(root.path(), "base", &[2 * ms; 4]);
    let current = runs(root.path(), "partial", &[2 * ms; 4]);
    for dir in &current[..2] {
        let path = dir.join("session.json");
        let mut session: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut task = session["tasks"][0].clone();
        task["comm"] = "newcomer".into();
        task["tid"] = 999_999.into();
        task["latency"]["p99_ns"] = (8 * ms).into();
        session["tasks"].as_array_mut().unwrap().push(task);
        fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
    }
    let result =
        compare_repeated(&base, &current, Some(7.0), None, ComparisonScope::default()).unwrap();
    assert!(!result.passed);
    assert_eq!((result.violations.len(), result.inconclusive.len()), (0, 1));
}

/// A busy background task must not carry a run whose scored tasks were hardly measured over the sample floor.
#[test]
fn only_judged_samples_count_towards_the_sample_floor() {
    let root = tempfile::tempdir().unwrap();
    let base = runs(root.path(), "base", &[2_000_000; 4]);
    let current = runs(root.path(), "current", &[2_000_000; 4]);
    let path = current[0].join("session.json");
    let mut session: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let mut noise = session["tasks"][0].clone();
    noise["class"] = "BrowserBackground".into();
    noise["comm"] = "noise".into();
    noise["tid"] = 999_999.into();
    noise["latency"]["samples"] = 100_000.into();
    session["tasks"][0]["latency"]["samples"] = 3.into();
    session["tasks"].as_array_mut().unwrap().push(noise);
    fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();

    let single = crate::report::check_percentile_regression(&base[0], &current[0], 9.0)
        .unwrap_err()
        .to_string();
    let repeated = compare_repeated(&base, &current, Some(9.0), None, ComparisonScope::default())
        .unwrap_err()
        .to_string();
    for why in [single, repeated] {
        assert!(why.contains("judged samples"), "{why}");
    }
}

/// A p99 of three samples is its worst one: it fails the check as inconclusive, not as a regression.
#[test]
fn a_thin_tasks_p99_past_the_threshold_is_inconclusive() {
    let root = tempfile::tempdir().unwrap();
    let ms = 1_000_000;
    let base = runs(root.path(), "base", &[2 * ms]);
    let current = runs(root.path(), "current", &[2 * ms]);
    for (dir, p99) in [(&base[0], 2 * ms), (&current[0], 8 * ms)] {
        let path = dir.join("session.json");
        let mut session: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        session["tasks"][0]["latency"]["samples"] = 1_000.into();
        let mut thin = session["tasks"][0].clone();
        thin["comm"] = "seldom".into();
        thin["tid"] = 999_999.into();
        thin["latency"]["samples"] = 3.into();
        thin["latency"]["p99_ns"] = p99.into();
        session["tasks"].as_array_mut().unwrap().push(thin);
        fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
    }
    let why = crate::report::check_percentile_regression(&base[0], &current[0], 1.0)
        .unwrap_err()
        .to_string();
    assert!(
        why.starts_with("regression_check_inconclusive") && why.contains("seldom"),
        "{why}"
    );
}
