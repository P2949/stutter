//! Host-safety inspection for the study: Safe, Busy or Incomplete, and it fails closed.
//!
//! A game or launcher means Busy. Anything this process cannot inspect (an unreadable `/proc`, an
//! entry it may not read, an over-large process table) means Incomplete, never "no game". A process
//! that vanishes while being read, or whose PID is reused between two reads, is skipped.
use std::{
    fs, io,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const MAX_ENTRIES: usize = 200_000;
const MARKERS: [&str; 10] = [
    "bin/lutris",
    "SteamLaunch AppId",
    "steamapps/common",
    "gamescope",
    "pressure-vessel",
    "wineserver",
    "wine-preloader",
    "wine64-preloader",
    "lutris-wrapper",
    "heroic",
];
/// Processes whose command line merely MENTIONS a game (a shell, a grep) are not games.
const MENTIONERS: [&str; 6] = ["zsh", "bash", "sh", "grep", "pgrep", "xtask"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostState {
    Safe,
    Busy(String),
    Incomplete(String),
}

fn start_ticks(stat: &str) -> Option<&str> {
    // Field 22; the command name (field 2) may contain spaces and parentheses.
    stat.rsplit_once(") ")?.1.split_whitespace().nth(19)
}

enum Seen {
    Vanished,
    Game(String),
    Plain,
}

fn inspect_process(dir: &Path) -> io::Result<Seen> {
    let read = |name: &str| fs::read(dir.join(name));
    let before = match read("stat") {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Seen::Vanished),
        other => other?,
    };
    let (comm, cmdline) = match (read("comm"), read("cmdline")) {
        (Err(a), _) | (_, Err(a)) if a.kind() == io::ErrorKind::NotFound => {
            return Ok(Seen::Vanished);
        }
        (Err(a), _) | (_, Err(a)) => return Err(a),
        (Ok(comm), Ok(cmdline)) => (comm, cmdline),
    };
    match read("stat") {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Seen::Vanished),
        Err(error) => return Err(error),
        Ok(after) => {
            let (a, b) = (
                String::from_utf8_lossy(&before),
                String::from_utf8_lossy(&after),
            );
            // A stat that cannot be parsed identifies nothing: that is not the same as gone.
            let (Some(a), Some(b)) = (start_ticks(&a), start_ticks(&b)) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unreadable stat",
                ));
            };
            if a != b {
                return Ok(Seen::Vanished);
            }
        }
    }
    let comm = String::from_utf8_lossy(&comm).trim().to_owned();
    let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
    let mentions = MARKERS
        .iter()
        .any(|marker| cmdline.contains(marker) || comm.contains(marker));
    Ok(if mentions && !MENTIONERS.contains(&comm.as_str()) {
        Seen::Game(format!(
            "{comm}: {}",
            cmdline.chars().take(80).collect::<String>()
        ))
    } else {
        Seen::Plain
    })
}

/// Refuses to start load or live work unless this host is verifiably free of games.
pub fn require_idle_host() -> anyhow::Result<()> {
    idle_verdict(inspect(Path::new("/proc"), std::process::id()))
}

/// The same for a part of a suite run as a child of it: what the suite itself started is not a game.
pub fn require_idle_host_beside(suite_pid: u32) -> anyhow::Result<()> {
    idle_verdict(inspect(Path::new("/proc"), suite_pid))
}

/// Looks at the host while a stage's load runs, until dropped. A busy or unreadable host sets the flag that cancels
/// the running stage.
pub(crate) struct HostWatch {
    busy: Arc<AtomicBool>,
    finding: Arc<Mutex<Option<HostState>>>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl HostWatch {
    pub(crate) fn beside(suite_pid: u32) -> Self {
        Self::with(Duration::from_secs(1), move || {
            inspect(Path::new("/proc"), suite_pid)
        })
    }

    pub(crate) fn with(every: Duration, look: impl Fn() -> HostState + Send + 'static) -> Self {
        let busy = Arc::new(AtomicBool::new(false));
        let finding = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, found, stopped) = (busy.clone(), finding.clone(), stop.clone());
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let state = look();
                if state != HostState::Safe {
                    *found.lock().unwrap_or_else(PoisonError::into_inner) = Some(state);
                    flag.store(true, Ordering::SeqCst);
                    return;
                }
                thread::park_timeout(every);
            }
        });
        Self {
            busy,
            finding,
            stop,
            thread: Some(thread),
        }
    }

    pub(crate) fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.busy.clone()
    }

    /// The policy of a stage that this watch cancels.
    pub(crate) fn stage_policy(&self) -> crate::process::supervisor::ExecutionPolicy {
        let mut policy = crate::process::stage_policy();
        policy.cancel = Some(self.cancel_flag());
        policy
    }

    /// The stages' result, unless the host became busy while they ran: that is BLOCKED, whatever they reported.
    pub(crate) fn verdict(&self, stages: anyhow::Result<()>) -> anyhow::Result<()> {
        let finding = self
            .finding
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match finding {
            Some(state) => idle_verdict(state),
            None => stages,
        }
    }
}

impl Drop for HostWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Whether `pid` was started, directly or not, by `ancestor`. Unreadable parentage is not.
fn descends(proc_root: &Path, mut pid: u32, ancestor: u32) -> bool {
    // Everything descends from init, which starts no suite.
    if ancestor <= 1 {
        return false;
    }
    for _ in 0..64 {
        let parent = fs::read_to_string(proc_root.join(pid.to_string()).join("stat"))
            .ok()
            .and_then(|stat| {
                stat.rsplit_once(") ")?
                    .1
                    .split_whitespace()
                    .nth(1)?
                    .parse::<u32>()
                    .ok()
            });
        match parent {
            Some(parent) if parent == ancestor => return true,
            Some(parent) if parent > 1 => pid = parent,
            _ => return false,
        }
    }
    false
}

/// A busy or unreadable host is BLOCKED (not a failure of the thing under test, and never a pass).
pub(super) fn idle_verdict(state: HostState) -> anyhow::Result<()> {
    match state {
        HostState::Safe => Ok(()),
        HostState::Busy(what) => {
            anyhow::bail!("BLOCKED: a game or launcher is running ({what})")
        }
        HostState::Incomplete(what) => {
            anyhow::bail!("BLOCKED: host inspection is incomplete ({what})")
        }
    }
}

pub fn inspect(proc_root: &Path, own_pid: u32) -> HostState {
    let entries = match fs::read_dir(proc_root) {
        Ok(entries) => entries,
        Err(error) => {
            return HostState::Incomplete(format!("cannot list the process table: {error}"));
        }
    };
    let mut incomplete = None;
    for (count, entry) in entries.enumerate() {
        if count >= MAX_ENTRIES {
            return HostState::Incomplete(
                "the process table is larger than the inspection bound".into(),
            );
        }
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                incomplete
                    .get_or_insert(format!("a process table entry could not be read: {error}"));
                continue;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == own_pid {
            continue;
        }
        match inspect_process(&entry.path()) {
            // A study's own disposable workload is named like a game.
            Ok(Seen::Game(_)) if descends(proc_root, pid, own_pid) => {}
            Ok(Seen::Game(what)) => return HostState::Busy(format!("pid {pid} {what}")),
            Ok(Seen::Vanished | Seen::Plain) => {}
            Err(error) => {
                incomplete.get_or_insert(format!("pid {pid} could not be inspected: {error}"));
            }
        }
    }
    incomplete.map_or(HostState::Safe, HostState::Incomplete)
}
