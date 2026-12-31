//! Arguments of `stutter report --check`.

use std::path::PathBuf;

use clap::Args;

#[derive(Args, Debug, Clone)]
pub(super) struct CheckArgs {
    #[arg(long = "baseline", value_name = "PATH")]
    pub(super) baseline: PathBuf,

    /// Must be the same workload on the same CPU hardware as the baseline, and no more than twice as long or short.
    #[arg(long = "current", value_name = "PATH")]
    pub(super) current: PathBuf,

    #[arg(long = "max-regression-p99-ms", value_name = "MS")]
    pub(super) max_regression_p99_ms: Option<f64>,

    #[arg(long = "max-max-regression-ms", value_name = "MS")]
    pub(super) max_max_regression_ms: Option<f64>,

    #[arg(long)]
    pub(super) json: bool,

    #[arg(long, default_value_t = 10, value_name = "N")]
    pub(super) top: usize,

    #[arg(long, value_name = "CLASS")]
    pub(super) filter_class: Option<String>,

    /// Pass although some scored baseline tasks were not measured in the current run.
    #[arg(long)]
    pub(super) allow_removed_tasks: bool,

    /// Compare runs that name no workload, scenario or route.
    #[arg(long)]
    pub(super) allow_unlabeled: bool,

    /// More baseline (and --repeat-current) runs. With four or more a side, a task regressed only if its median passed the threshold and
    /// every current run is worse than every baseline run; an overlap is inconclusive and fails too.
    #[arg(long = "repeat-baseline", value_name = "PATH")]
    pub(super) repeat_baseline: Vec<PathBuf>,

    #[arg(long = "repeat-current", value_name = "PATH")]
    pub(super) repeat_current: Vec<PathBuf>,
}
