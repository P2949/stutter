use std::path::PathBuf;

use crate::scorer::StutterScore;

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
