//! Which process wrote a daemon state snapshot, so that a reader can tell a running daemon's
//! state from what one left behind.

use std::{fs, io::ErrorKind, path::Path};

use serde::{Deserialize, Serialize};
use stutter_core::ids::Pid;

use super::state::DaemonState;
use crate::process::snapshot::parse_proc_stat_starttime;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotWriterIdentity {
    pub pid: Pid,
    pub start_ticks: u64,
    pub boot_id: String,
}

#[derive(Serialize)]
pub(super) struct WrittenSnapshot<'a> {
    #[serde(flatten)]
    pub(super) state: &'a DaemonState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) writer: Option<SnapshotWriterIdentity>,
}

#[derive(Default, Deserialize)]
struct WriterOnly {
    #[serde(default)]
    writer: Option<SnapshotWriterIdentity>,
}

impl SnapshotWriterIdentity {
    pub fn current(proc_root: &Path) -> Option<Self> {
        let pid = std::process::id();
        let stat = fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
        Some(Self {
            pid: Pid::new(pid),
            start_ticks: parse_proc_stat_starttime(&stat)?,
            boot_id: boot_id(proc_root)?,
        })
    }

    /// True only when the process is positively gone. A `/proc` that hides other users'
    /// processes proves nothing, which pid 1 being unreadable shows.
    pub fn has_exited(&self, proc_root: &Path) -> bool {
        if boot_id(proc_root).is_some_and(|current| current != self.boot_id) {
            return true;
        }
        if fs::read_to_string(proc_root.join("1/stat")).is_err() {
            return false;
        }
        match fs::read_to_string(proc_root.join(self.pid.as_u32().to_string()).join("stat")) {
            Ok(stat) => parse_proc_stat_starttime(&stat).is_some_and(|at| at != self.start_ticks),
            Err(error) => error.kind() == ErrorKind::NotFound,
        }
    }
}

fn boot_id(proc_root: &Path) -> Option<String> {
    let id = fs::read_to_string(proc_root.join("sys/kernel/random/boot_id")).ok()?;
    Some(id.trim().to_owned()).filter(|id| !id.is_empty())
}

/// The writer a snapshot names. Older snapshots name none.
pub fn snapshot_writer(path: &Path) -> Option<SnapshotWriterIdentity> {
    let file = fs::File::open(path).ok()?;
    serde_json::from_reader::<_, WriterOnly>(file)
        .unwrap_or_default()
        .writer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::state::{DaemonStateSnapshotWriter, load_daemon_state};

    fn put(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn stat(pid: u32, start_ticks: u64) -> String {
        let fields = "0 ".repeat(18);
        format!("{pid} (stutter) S {fields}{start_ticks} 0\n")
    }

    #[test]
    fn a_written_snapshot_names_this_process_and_still_loads() {
        let path = std::env::temp_dir().join(format!(
            "stutter-snapshot-writer-{}/daemon_state.json",
            std::process::id()
        ));
        let state = DaemonState::default();
        DaemonStateSnapshotWriter::new(&path)
            .naming_this_process()
            .write(&state)
            .unwrap();

        let writer = snapshot_writer(&path).unwrap();
        assert_eq!(writer.pid, Pid::new(std::process::id()));
        assert!(!writer.has_exited(Path::new("/proc")));
        assert_eq!(load_daemon_state(&path).unwrap(), state);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_writer_is_gone_only_when_proc_shows_it() {
        let proc_root = std::env::temp_dir().join(format!(
            "stutter-snapshot-writer-proc-{}",
            std::process::id()
        ));
        put(&proc_root.join("sys/kernel/random/boot_id"), "boot-a\n");
        let writer = SnapshotWriterIdentity {
            pid: Pid::new(40),
            start_ticks: 900,
            boot_id: "boot-a".into(),
        };
        // Without pid 1 the missing writer may only be hidden.
        assert!(!writer.has_exited(&proc_root));
        put(&proc_root.join("1/stat"), &stat(1, 1));
        assert!(writer.has_exited(&proc_root));
        put(&proc_root.join("40/stat"), &stat(40, 900));
        assert!(!writer.has_exited(&proc_root));
        put(&proc_root.join("40/stat"), &stat(40, 901));
        assert!(writer.has_exited(&proc_root));
        put(&proc_root.join("40/stat"), &stat(40, 900));
        put(&proc_root.join("sys/kernel/random/boot_id"), "boot-b\n");
        assert!(writer.has_exited(&proc_root));
        fs::remove_dir_all(proc_root).unwrap();
    }
}
