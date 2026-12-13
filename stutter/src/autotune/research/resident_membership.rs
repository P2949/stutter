//! How the primary-class interval rows of one resident window split by process membership.

/// Every row is counted in exactly one bucket, so a sealed window states not only that the target changed but which
/// rows said so.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowMembership {
    /// Rows of the target's pid under the target's start time (the rows attributed to the target).
    pub target_rows: u64,
    /// Rows of the target's pid under another start time or none: an earlier holder of the pid.
    pub stale_start_rows: u64,
    /// Rows of another pid.
    pub other_pid_rows: u64,
    /// Rows with no pid at all (never attributed).
    pub unattributed_rows: u64,
}

impl RowMembership {
    /// The raw counters as they are sealed in the window record.
    pub fn record(&self) -> serde_json::Value {
        serde_json::json!({
            "target_rows": self.target_rows,
            "stale_start_rows": self.stale_start_rows,
            "other_pid_rows": self.other_pid_rows,
            "unattributed_rows": self.unattributed_rows,
        })
    }
}
