//! The processes of an isolated session that the campaign itself runs: the compositor, the input helper, whatever the
//! operator's private session file names. The campaign does not choose them; it owns their lifetime. They are started
//! before the game is launched into the session, stopped only once the game is proven gone, and the input is refused
//! unless the helper it reaches is one of them. The controller unit's own cgroup kill covers the campaign dying.

use std::{
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use crate::autotune::research::scripted_input::seat_socket_sink::trusted_helper;

/// The most processes one session names.
pub const MAX_PROCESSES: usize = 4;
/// How long a process has to create the path it is waited on for.
const READY_WITHIN: Duration = Duration::from_secs(10);

#[path = "session_readiness.rs"]
mod readiness;

/// The device and inode of what is at `path`, without following a link.
fn identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

/// One process of the session: its executable and arguments, and the path whose appearance means it is ready.
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnedProcess {
    pub argv: Vec<String>,
    #[serde(default)]
    pub wait_for: Option<PathBuf>,
}

/// Who runs the session's processes. Tests supply their own.
pub trait SessionProvider: Send {
    /// Bring the session up, if it is not already.
    fn start(&mut self) -> Result<(), &'static str>;
    /// Whether `pid` is a running process of the session this provider started.
    fn owns(&mut self, pid: u32) -> bool;
    /// Take the session down and say whether it is proven down: `Err` when a process group is not shown empty or a ready
    /// path is no longer the one this session made. A session not proven down is never reported as retired.
    fn stop(&mut self) -> Result<(), &'static str>;
}

/// What an unsettled teardown owes, as it is written down.
#[derive(serde::Serialize, serde::Deserialize)]
struct Left {
    escaped: Vec<readiness::Identity>,
    stuck_paths: Vec<PathBuf>,
}

/// The session's processes as owned children.
pub struct CommandSession {
    processes: Vec<OwnedProcess>,
    uid: u32,
    children: Vec<Child>,
    /// Process groups of earlier children that were not shown empty after they were stopped.
    leftover: Vec<u32>,
    /// Descendants that left their group and were still running after the teardown, by identity.
    escaped: Vec<readiness::Identity>,
    /// Ready paths a stop could not take down or found replaced, kept until they are gone: a later stop that finds nothing
    /// left to kill does not erase them.
    stuck_paths: Vec<PathBuf>,
    /// Where an unsettled obligation is written (private, beside the session file) so that a crash does not forget it: the next
    /// start reads it back, by identity, before anything is started.
    record: Option<PathBuf>,
    /// The device and inode of each ready path as it was when this session saw it made ready, by process index, so a
    /// replacement of it is never removed as if it were ours.
    ready_ids: Vec<Option<(u64, u64)>>,
}

impl CommandSession {
    /// Keep unsettled obligations in `path`, and take back the ones an earlier run left there: a descendant still alive by the
    /// identity recorded, a ready path still in the way. A record that cannot be read is an obligation unknown, and refuses.
    pub fn with_record(mut self, path: PathBuf) -> Result<Self, &'static str> {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let left: Left =
                    serde_json::from_slice(&bytes).map_err(|_| "LongSessionTeardownUnproven")?;
                self.escaped = left
                    .escaped
                    .into_iter()
                    .filter(|identity| readiness::alive(*identity))
                    .collect();
                self.stuck_paths = left
                    .stuck_paths
                    .into_iter()
                    .filter(|path| path.exists())
                    .collect();
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("LongSessionTeardownUnproven"),
        }
        self.record = Some(path);
        self.persist();
        Ok(self)
    }

    /// Write what is owed, or take the record away when nothing is.
    fn persist(&self) {
        let Some(path) = &self.record else {
            return;
        };
        if self.escaped.is_empty() && self.stuck_paths.is_empty() {
            let _ = std::fs::remove_file(path);
            return;
        }
        let left = Left {
            escaped: self.escaped.clone(),
            stuck_paths: self.stuck_paths.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&left) {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::write(path, bytes);
        }
    }

    /// `Err` for an empty or oversized list, a command without an absolute executable, or a path that is not absolute.
    pub fn new(processes: Vec<OwnedProcess>, uid: u32) -> Result<Self, &'static str> {
        let valid = |process: &OwnedProcess| {
            process
                .argv
                .first()
                .is_some_and(|program| std::path::Path::new(program).is_absolute())
                && process
                    .wait_for
                    .as_ref()
                    .is_none_or(|path| path.is_absolute())
        };
        if processes.is_empty() || processes.len() > MAX_PROCESSES || !processes.iter().all(valid) {
            return Err("LongSessionConfigInvalid");
        }
        Ok(Self {
            processes,
            uid,
            children: Vec::new(),
            leftover: Vec::new(),
            escaped: Vec::new(),
            stuck_paths: Vec::new(),
            record: None,
            ready_ids: Vec::new(),
        })
    }

    fn all_running(&mut self) -> bool {
        self.children.len() == self.processes.len()
            && self
                .children
                .iter_mut()
                .all(|child| matches!(child.try_wait(), Ok(None)))
    }

    fn bring_up(&mut self) -> Result<(), &'static str> {
        for process in self.processes.clone() {
            const FAILED: &str = "LongSessionOwnedProcessDidNotStart";
            let program = PathBuf::from(process.argv.first().ok_or(FAILED)?);
            trusted_helper(&program, self.uid)?;
            // A ready path left from before would say nothing about this start.
            if process.wait_for.as_ref().is_some_and(|path| path.exists()) {
                return Err("LongSessionReadyPathAlreadyThere");
            }
            if !self.leftover.is_empty()
                && self
                    .leftover
                    .iter()
                    .any(|group| !readiness::members(*group).is_empty())
            {
                return Err("LongSessionTeardownUnproven");
            }
            let mut command = Command::new(&program);
            let child = crate::syscall::without_ambient_capabilities(&mut command)
                .args(&process.argv[1..])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|_| FAILED)?;
            let group = child.id();
            self.children.push(child);
            self.ready_ids.push(None);
            let Some(ready) = &process.wait_for else {
                continue;
            };
            let began = Instant::now();
            // Ready only when this very process group made it so.
            while !readiness::ready(ready, group) {
                let alive = self
                    .children
                    .last_mut()
                    .is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                if !alive || began.elapsed() > READY_WITHIN {
                    return Err(FAILED);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            // Remembered, so that only this very file is removed at the end.
            if let Some(slot) = self.ready_ids.last_mut() {
                *slot = identity(ready);
            }
        }
        Ok(())
    }
}

impl SessionProvider for CommandSession {
    fn start(&mut self) -> Result<(), &'static str> {
        if self.all_running() {
            return Ok(());
        }
        // A session whose earlier teardown is not proven is not started over.
        self.stop()?;
        self.bring_up().inspect_err(|_| {
            let _ = self.stop();
        })
    }

    fn owns(&mut self, pid: u32) -> bool {
        self.children
            .iter_mut()
            .any(|child| child.id() == pid && matches!(child.try_wait(), Ok(None)))
    }

    /// Last started, first stopped. Each process leads its own group, so what it forked ends with it; it is reaped, and
    /// the ready path it made is removed.
    fn stop(&mut self) -> Result<(), &'static str> {
        let mut proven = Ok(());
        while let Some(mut child) = self.children.pop() {
            // The tree as it is before its leader ends, so a descendant that left the group is still named.
            let tree = readiness::descendants(child.id());
            // Before the reap: until then the leader's number cannot name another group.
            let _ = crate::syscall::signal_process_group(child.id(), libc::SIGKILL);
            for identity in &tree {
                readiness::kill(*identity);
            }
            let _ = child.kill();
            let _ = child.wait();
            // What it forked in its group was killed with it; show that nothing of the group still runs.
            let began = Instant::now();
            while !readiness::members(child.id()).is_empty()
                && began.elapsed() < Duration::from_secs(5)
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            if !readiness::members(child.id()).is_empty() {
                log::warn!("session process group {} was not shown empty", child.id());
                self.leftover.push(child.id());
                proven = Err("LongSessionTeardownUnproven");
            }
            // Each descendant named before the stop is shown gone, by identity, whatever group or session it made for itself.
            let began = Instant::now();
            while tree.iter().any(|identity| readiness::alive(*identity))
                && began.elapsed() < Duration::from_secs(5)
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            for identity in tree {
                if readiness::alive(identity) {
                    log::warn!("session descendant {} escaped the teardown", identity.0);
                    self.escaped.push(identity);
                    proven = Err("LongSessionTeardownUnproven");
                }
            }
            let index = self.children.len();
            let made = self.ready_ids.pop().flatten();
            if let Some(ready) = self
                .processes
                .get(index)
                .and_then(|process| process.wait_for.as_ref())
            {
                // Only the file this session saw made ready: a replacement is somebody else's and stays.
                match (identity(ready), made) {
                    (Some(now), Some(made)) if now == made => {
                        if std::fs::remove_file(ready).is_err() {
                            self.stuck_paths.push(ready.clone());
                            proven = Err("LongSessionReadyPathNotRemoved");
                        }
                    }
                    (Some(_), _) => {
                        self.stuck_paths.push(ready.clone());
                        proven = Err("LongSessionReadyPathReplaced");
                    }
                    (None, _) => {}
                }
            }
        }
        // What an earlier stop could not settle is reconciled again now, from what is there, not from this call finding nothing
        // to stop: a group still running, a descendant still alive, a ready path still in the way is still unproven.
        self.leftover
            .retain(|group| !readiness::members(*group).is_empty());
        for identity in &self.escaped {
            readiness::kill(*identity);
        }
        let began = Instant::now();
        while self
            .escaped
            .iter()
            .any(|identity| readiness::alive(*identity))
            && began.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        self.escaped.retain(|identity| readiness::alive(*identity));
        self.stuck_paths.retain(|path| path.exists());
        if proven.is_ok() && !(self.leftover.is_empty() && self.escaped.is_empty()) {
            proven = Err("LongSessionTeardownUnproven");
        }
        if proven.is_ok() && !self.stuck_paths.is_empty() {
            proven = Err("LongSessionReadyPathReplaced");
        }
        self.persist();
        proven
    }
}

impl Drop for CommandSession {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn script(dir: &std::path::Path, name: &str, body: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path.to_str().unwrap().to_owned()
    }

    #[test]
    fn the_sessions_processes_start_in_order_are_owned_and_all_end_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let (first, second) = (dir.path().join("compositor"), dir.path().join("socket"));
        let process = |name: &str, ready: &std::path::Path| OwnedProcess {
            argv: vec![script(
                dir.path(),
                name,
                &format!("exec 3> {}\nexec sleep 30", ready.display()),
            )],
            wait_for: Some(ready.to_path_buf()),
        };
        let uid = crate::syscall::geteuid();
        let mut session = CommandSession::new(
            vec![
                process("compositor.sh", &first),
                process("helper.sh", &second),
            ],
            uid,
        )
        .unwrap();
        assert!(!session.owns(std::process::id()));
        session.start().unwrap();
        let pids: Vec<u32> = session.children.iter().map(Child::id).collect();
        assert!(pids.iter().all(|&pid| session.owns(pid)));
        assert!(!session.owns(std::process::id()));
        // Starting a running session starts nothing more.
        session.start().unwrap();
        assert_eq!(session.children.len(), 2);
        assert_eq!(session.stop(), Ok(()), "proven down");
        assert!(!first.exists() && !second.exists());
        assert!(
            pids.iter()
                .all(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists()),
            "reaped"
        );
    }

    #[test]
    fn a_ready_path_that_was_replaced_is_left_alone_and_the_teardown_is_not_proven() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let mut session = CommandSession::new(
            vec![OwnedProcess {
                argv: vec![script(
                    dir.path(),
                    "holds.sh",
                    &format!("exec 3> {}\nexec sleep 30", ready.display()),
                )],
                wait_for: Some(ready.clone()),
            }],
            crate::syscall::geteuid(),
        )
        .unwrap();
        session.start().unwrap();
        // Somebody else put another file where the session's was.
        std::fs::remove_file(&ready).unwrap();
        std::fs::write(&ready, b"theirs").unwrap();
        assert_eq!(session.stop(), Err("LongSessionReadyPathReplaced"));
        assert_eq!(std::fs::read(&ready).unwrap(), b"theirs", "not unlinked");
        assert!(
            session.children.is_empty(),
            "the processes are down all the same"
        );
    }

    #[test]
    fn what_a_session_process_forked_ends_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let (noted, ready) = (dir.path().join("forked"), dir.path().join("ready"));
        let body = format!(
            "sleep 30 &\necho $! > {}\nexec 3> {}\nexec sleep 30",
            noted.display(),
            ready.display()
        );
        let mut session = CommandSession::new(
            vec![OwnedProcess {
                argv: vec![script(dir.path(), "forks.sh", &body)],
                wait_for: Some(ready),
            }],
            crate::syscall::geteuid(),
        )
        .unwrap();
        session.start().unwrap();
        let forked: u32 = std::fs::read_to_string(&noted)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // Gone, or a zombie its new parent has yet to reap.
        let running = || {
            std::fs::read_to_string(format!("/proc/{forked}/stat")).is_ok_and(|stat| {
                stat.rsplit_once(')')
                    .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
            })
        };
        assert!(running());
        assert_eq!(session.stop(), Ok(()));
        let began = Instant::now();
        while running() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!running(), "the forked process outlived the session");
    }

    #[test]
    fn a_ready_path_nobody_of_the_process_holds_is_not_ready() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ready");
        std::fs::write(&path, b"").unwrap();
        // This test process holds nothing at the path, and its group is not the file's maker.
        assert!(!readiness::ready(&path, std::process::id()));
        let held = std::fs::File::open(&path).unwrap();
        let group = own_group();
        assert!(readiness::ready(&path, group), "held by our own group");
        drop(held);
        assert!(!readiness::ready(&path, group));
    }

    fn own_group() -> u32 {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
        stat.rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(2)
            .unwrap()
            .parse()
            .unwrap()
    }

    #[test]
    fn a_process_that_never_gets_ready_leaves_nothing_running() {
        let dir = tempfile::tempdir().unwrap();
        let uid = crate::syscall::geteuid();
        let mut session = CommandSession::new(
            vec![OwnedProcess {
                argv: vec![script(dir.path(), "dies.sh", "exit 1")],
                wait_for: Some(dir.path().join("never")),
            }],
            uid,
        )
        .unwrap();
        assert_eq!(session.start(), Err("LongSessionOwnedProcessDidNotStart"));
        assert!(session.children.is_empty());
        for bad in [
            Vec::new(),
            vec![OwnedProcess {
                argv: vec!["relative".into()],
                wait_for: None,
            }],
        ] {
            assert!(CommandSession::new(bad, uid).is_err());
        }
    }

    /// A descendant that leaves the group by its own `setsid` is still named by its ancestry while the leader runs: it is
    /// ended by identity and shown gone, instead of surviving the teardown unseen.
    #[test]
    fn a_descendant_that_left_the_group_is_ended_and_shown_gone() {
        let dir = tempfile::tempdir().unwrap();
        let pidfile = dir.path().join("escaped.pid");
        let body = format!(
            "setsid sh -c 'echo $$ > {}; exec sleep 60' &\nexec sleep 60",
            pidfile.display()
        );
        let leader = script(dir.path(), "leader", &body);
        let mut session = CommandSession::new(
            vec![OwnedProcess {
                argv: vec![leader],
                wait_for: None,
            }],
            crate::syscall::geteuid(),
        )
        .unwrap();
        session.start().unwrap();
        let began = Instant::now();
        while !pidfile.exists() && began.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        let escaped: u32 = std::fs::read_to_string(&pidfile)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert!(std::path::Path::new(&format!("/proc/{escaped}")).exists());
        assert_eq!(session.stop(), Ok(()));
        let began = Instant::now();
        while std::path::Path::new(&format!("/proc/{escaped}")).exists()
            && began.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!std::path::Path::new(&format!("/proc/{escaped}")).exists());
    }

    /// A stop that could not settle something is not erased by the next stop finding nothing left to stop.
    #[test]
    fn a_repeated_stop_does_not_erase_an_unsettled_obligation() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("replaced-ready-path");
        std::fs::write(&blocker, b"somebody else's").unwrap();
        let mut session = CommandSession::new(
            vec![OwnedProcess {
                argv: vec!["/bin/true".into()],
                wait_for: None,
            }],
            crate::syscall::geteuid(),
        )
        .unwrap();
        session.stuck_paths.push(blocker.clone());
        assert_eq!(session.stop(), Err("LongSessionReadyPathReplaced"));
        assert_eq!(session.stop(), Err("LongSessionReadyPathReplaced"));
        std::fs::remove_file(&blocker).unwrap();
        assert_eq!(session.stop(), Ok(()));
    }
    /// What a crash left behind is read back from its record and settled by identity; an unreadable record refuses.
    #[test]
    fn an_unsettled_descendant_a_crash_left_is_reconciled_from_its_record() {
        let dir = tempfile::tempdir().unwrap();
        let mut orphan = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let identity = *readiness::descendants(std::process::id())
            .iter()
            .find(|(pid, _)| *pid == orphan.id())
            .unwrap();
        let record = dir.path().join("session.cleanup.json");
        let left = Left {
            escaped: vec![identity],
            stuck_paths: vec![],
        };
        std::fs::write(&record, serde_json::to_vec(&left).unwrap()).unwrap();
        let uid = crate::syscall::geteuid();
        let process = || OwnedProcess {
            argv: vec!["/bin/true".into()],
            wait_for: None,
        };
        let mut session = CommandSession::new(vec![process()], uid)
            .unwrap()
            .with_record(record.clone())
            .unwrap();
        assert_eq!(session.escaped, vec![identity], "read back, by identity");
        assert_eq!(session.stop(), Ok(()));
        assert!(orphan.wait().is_ok(), "ended by the reconciliation");
        assert!(!record.exists(), "settled, so nothing is owed any more");
        std::fs::write(&record, b"not json").unwrap();
        assert!(
            CommandSession::new(vec![process()], uid)
                .unwrap()
                .with_record(record)
                .is_err()
        );
    }
}
