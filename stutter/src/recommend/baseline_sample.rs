use std::path::PathBuf;

use crate::{scorer::StutterScore, tune::TuneSummary};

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
    run_ms: u64,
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
    (score, timed)
}
