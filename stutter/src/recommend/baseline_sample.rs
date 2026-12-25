use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::Context;

use crate::{
    recorder::{SESSION_SCHEMA_VERSION, SessionMetadataCore},
    scorer::StutterScore,
    tune::TuneSummary,
};

const TUNE_SUMMARY_SCHEMA_VERSION: u32 = 1;

/// One recorded baseline run as the recommendation compares it.
pub(super) struct BaselineSample {
    pub(super) run_dir: PathBuf,
    pub(super) scenario_name: Option<String>,
    pub(super) scenario_hash: Option<String>,
    pub(super) workload_label: Option<String>,
    pub(super) route_label: Option<String>,
    pub(super) score: StutterScore,
    pub(super) frame_count: usize,
    pub(super) scored_samples: u64,
    pub(super) intervals_empty: bool,
    pub(super) valid: bool,
}

/// A baseline's score as it reads against one measured tuning epoch: only the scheduler part, as a candidate's score
/// holds, with its counts scaled from the run's length to the epoch's. `false` when either length is unknown, since
/// raw counts over different lengths do not compare (PLAN CX-02).
pub(super) fn per_epoch(
    mut score: StutterScore,
    summary: &TuneSummary,
    run: &SessionMetadataCore,
    run_dir: &std::path::Path,
    warnings: &mut Vec<String>,
) -> (StutterScore, bool) {
    let epoch_ms = summary
        .candidates
        .iter()
        .find(|candidate| candidate.valid)
        .map_or(0, |candidate| {
            candidate.measure_seconds.saturating_mul(1000)
        });
    let run_ms = run.duration_ms;
    let newer = run.schema_version.is_newer_than(SESSION_SCHEMA_VERSION);
    if newer {
        warnings.push(format!(
            "baseline {} was written by a newer stutter; it is not compared",
            run_dir.display()
        ));
    }
    let timed = epoch_ms > 0 && run_ms > 0;
    if timed {
        let scale = |count: u64| {
            let rounded = u128::from(count) * u128::from(epoch_ms) + u128::from(run_ms / 2);
            u64::try_from(rounded / u128::from(run_ms)).unwrap_or(u64::MAX)
        };
        score.over_1ms = scale(score.over_1ms);
        score.over_2ms = scale(score.over_2ms);
        score.over_5ms = scale(score.over_5ms);
    } else {
        warnings.push(format!(
            "baseline {} or the tuning epoch records no duration; its counts cannot be compared",
            run_dir.display()
        ));
    }
    score.total = score.scheduler_total();
    (score, timed && !newer)
}

/// The tuning summary of `tune_dir`. One written by a newer stutter is refused rather than read by this one's rules.
pub(super) fn read_tune_summary(tune_dir: &Path) -> anyhow::Result<TuneSummary> {
    let path = tune_dir.join("tuning_summary.json");
    if !path.exists() {
        anyhow::bail!("missing tuning summary: expected {}", path.display());
    }
    let bytes = fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    let summary: TuneSummary = serde_json::from_slice(&bytes)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    anyhow::ensure!(
        summary.schema_version <= TUNE_SUMMARY_SCHEMA_VERSION,
        "tuning summary {} was written by a newer stutter",
        path.display()
    );
    Ok(summary)
}

/// The same run listed again is not another measurement, and would narrow the baseline's spread (PLAN CX-02).
pub(super) fn ensure_distinct_runs(runs: &[PathBuf]) -> anyhow::Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for run in runs {
        let resolved =
            fs::canonicalize(run).with_context(|| format!("failed to find {}", run.display()))?;
        anyhow::ensure!(
            seen.insert(resolved),
            "baseline run {} is given more than once",
            run.display()
        );
    }
    Ok(())
}
