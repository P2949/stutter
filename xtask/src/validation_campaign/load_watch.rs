//! XT-16: the load a capture started is taken down when a game starts beside it.

use std::{path::Path, process::Child, time::Duration};

use crate::owned_study::host::{HostState, HostWatch, inspect};

/// Watches the real host for the processes a capture owns, until dropped.
pub(super) fn guard(children: &[Child]) -> HostWatch {
    // Not waited on before `stop_all`, so none of these ids can be another process's while this watches.
    let owned = children.iter().map(Child::id).collect::<Vec<_>>();
    let suite = std::process::id();
    kill_owned_when_busy(owned, Duration::from_secs(1), move || {
        inspect(Path::new("/proc"), suite)
    })
}

/// Watches the host and, when it becomes busy or unreadable, kills the processes this capture started.
pub(crate) fn kill_owned_when_busy(
    owned: Vec<u32>,
    every: Duration,
    look: impl Fn() -> HostState + Send + 'static,
) -> HostWatch {
    HostWatch::with(every, move || {
        let state = look();
        if state != HostState::Safe {
            for pid in &owned {
                crate::ffi::signal_process(*pid, libc::SIGKILL);
            }
        }
        state
    })
}

/// Refuses the capture if the host became busy while it was watched.
pub(super) fn finish(watch: Option<HostWatch>) -> Result<(), String> {
    let seen = watch.map_or(Ok(()), |watch| watch.verdict(Ok(())));
    seen.map_err(|error| format!("{error:#}"))
}
