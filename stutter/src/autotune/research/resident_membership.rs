//! Which processes the primary-class interval rows of one resident window came from (A43-01, A48-06). A row is the
//! target's only as the attested root process or a process shown to descend from it, each identified by pid and start
//! time. The window seals that list with the samples each contributed, so the population can be checked against it.

use std::{collections::BTreeMap, io::Read, path::Path};

use crate::{autotune::research::action_child::ChildTarget, metrics::IntervalRecord};

/// Deeper than any real process chain; a longer one is not followed.
const MAX_ANCESTORS: usize = 64;

/// Every row is counted in exactly one bucket, so a sealed window states not only that the target changed but which
/// rows said so.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowMembership {
    /// Rows of the target's pid under the target's start time.
    pub target_rows: u64,
    /// Rows of a verified descendant of the target.
    pub descendant_rows: u64,
    /// Rows of the target's pid under another start time or none: an earlier holder of the pid.
    pub stale_start_rows: u64,
    /// Rows of a process not shown to descend from the target.
    pub other_pid_rows: u64,
    /// Rows with no pid at all (never attributed).
    pub unattributed_rows: u64,
    /// Each admitted process, by pid and start time, with the samples it put into the population.
    pub members: BTreeMap<(u32, u64), u64>,
}

/// What one row is to the window.
pub(super) enum Admission {
    Member(u32, u64),
    /// No process named: counted, never attributed.
    Unattributed,
    /// Another process, or one that cannot be authenticated: the window is no longer known to be the target's alone.
    Foreign,
}

impl RowMembership {
    pub(super) fn admit(
        &mut self,
        record: &IntervalRecord,
        target: &ChildTarget,
        proc_root: &Path,
    ) -> Admission {
        let Some(pid) = record.process_pid else {
            self.unattributed_rows += 1;
            return Admission::Unattributed;
        };
        let start = record.process_start_ticks;
        if pid == target.pid.as_u32() {
            // The pid alone is not the process.
            if start != Some(target.start_ticks) {
                self.stale_start_rows += 1;
                return Admission::Foreign;
            }
            self.target_rows += 1;
            return Admission::Member(pid, target.start_ticks);
        }
        // A member once verified stays one: it may have been reparented or have exited since.
        let member = start.filter(|start| {
            self.members.contains_key(&(pid, *start)) || descends(proc_root, (pid, *start), target)
        });
        match member {
            Some(start) => {
                self.descendant_rows += 1;
                self.members.entry((pid, start)).or_default();
                Admission::Member(pid, start)
            }
            None => {
                self.other_pid_rows += 1;
                Admission::Foreign
            }
        }
    }

    /// Samples an admitted process put into the population.
    pub(super) fn count(&mut self, pid: u32, start: u64, samples: u64) {
        let total = self.members.entry((pid, start)).or_default();
        *total = total.saturating_add(samples);
    }

    /// The counters as they are sealed in the window record.
    pub fn record(&self) -> serde_json::Value {
        let members: Vec<_> = self
            .members
            .iter()
            .map(|((pid, start), samples)| serde_json::json!({"pid": pid, "start_ticks": start, "samples": samples}))
            .collect();
        serde_json::json!({
            "target_rows": self.target_rows,
            "descendant_rows": self.descendant_rows,
            "stale_start_rows": self.stale_start_rows,
            "other_pid_rows": self.other_pid_rows,
            "unattributed_rows": self.unattributed_rows,
            "members": members,
        })
    }
}

/// Parent pid and start time, from `<proc_root>/<pid>/stat`.
fn parent_and_start(proc_root: &Path, pid: u32) -> Option<(u32, u64)> {
    let mut text = String::new();
    std::fs::File::open(proc_root.join(pid.to_string()).join("stat"))
        .ok()?
        .take(8192)
        .read_to_string(&mut text)
        .ok()?;
    // The fields after the parenthesised name start at 3 (state): the parent is the 4th, the start time the 22nd.
    let mut fields = text.rsplit_once(')')?.1.split_whitespace();
    let parent = fields.nth(1)?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some((parent, start))
}

/// Whether the live process `(pid, start)` descends from the target. Each step up must be no younger than its child:
/// a parent that started later is a reused pid.
fn descends(proc_root: &Path, process: (u32, u64), target: &ChildTarget) -> bool {
    let Some((mut parent, start)) = parent_and_start(proc_root, process.0) else {
        return false;
    };
    if start != process.1 {
        return false;
    }
    let mut child_start = start;
    for _ in 0..MAX_ANCESTORS {
        if parent <= 1 {
            return false;
        }
        let Some((next, started)) = parent_and_start(proc_root, parent) else {
            return false;
        };
        if started > child_start {
            return false;
        }
        if parent == target.pid.as_u32() {
            return started == target.start_ticks;
        }
        (parent, child_start) = (next, started);
    }
    false
}

#[cfg(test)]
#[path = "resident_membership_tests.rs"]
mod tests;
