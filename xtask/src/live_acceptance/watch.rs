//! Looks at the host while a live suite's load runs (XT-16). The suite's wait loops pause through here, so a game that
//! starts ends the case with an error and the owned children are dropped, with each case's own cleanup still run.
use std::{
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::bail;

use crate::owned_study::host::{HostState, inspect};

/// Why the suite that is running must stop, once a look at the host has found a reason.
pub(super) type Finding = Mutex<Option<String>>;

static FOUND: Finding = Mutex::new(None);

/// As `thread::sleep`, then refuses when the host became busy. Not for cleanup: that runs whatever the host does.
pub(super) fn pause(duration: Duration) -> anyhow::Result<()> {
    let mut left = duration;
    loop {
        let step = left.min(Duration::from_secs(1));
        thread::sleep(step);
        check(&FOUND)?;
        left -= step;
        if left.is_zero() {
            return Ok(());
        }
    }
}

fn check(found: &Finding) -> anyhow::Result<()> {
    match found
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        None => Ok(()),
        Some(why) => bail!("BLOCKED: stopped while the suite's load was running: {why}"),
    }
}

fn reason(state: HostState) -> Option<String> {
    match state {
        HostState::Safe => None,
        HostState::Busy(what) => Some(format!("a game or launcher is running ({what})")),
        HostState::Incomplete(what) => Some(format!("host inspection is incomplete ({what})")),
    }
}

/// Looks until dropped.
pub(super) struct Watch {
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Watch {
    /// `suite_pid` is the process whose own workload is not a game.
    pub(super) fn start(suite_pid: u32) -> Self {
        Self::with(&FOUND, Duration::from_secs(2), move || {
            inspect(Path::new("/proc"), suite_pid)
        })
    }

    fn with(
        found: &'static Finding,
        every: Duration,
        look: impl Fn() -> HostState + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let thread = thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                if let Some(why) = reason(look()) {
                    *found.lock().unwrap_or_else(PoisonError::into_inner) = Some(why);
                    return;
                }
                thread::park_timeout(every);
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn a_game_that_starts_while_load_runs_is_found_and_stays_found() {
        static HERE: Finding = Mutex::new(None);
        let looks = Arc::new(AtomicUsize::new(0));
        let counted = looks.clone();
        let watch = Watch::with(&HERE, Duration::from_millis(1), move || {
            if counted.fetch_add(1, Ordering::SeqCst) < 3 {
                HostState::Safe
            } else {
                HostState::Busy("steam".to_owned())
            }
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while check(&HERE).is_ok() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        drop(watch);
        let error = check(&HERE).unwrap_err();
        assert!(error.to_string().contains("steam"), "{error:#}");
        assert_eq!(looks.load(Ordering::SeqCst), 4);
    }
}
