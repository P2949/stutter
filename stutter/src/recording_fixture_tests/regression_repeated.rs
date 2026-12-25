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
            fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
            dir
        })
        .collect()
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
