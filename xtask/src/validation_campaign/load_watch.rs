//! XT-16: the load a capture started is taken down when a game starts beside it.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError, atomic::AtomicBool},
    time::Duration,
};

use crate::owned_study::host::{HostState, HostWatch, inspect};

type Look = Arc<dyn Fn() -> HostState + Send + Sync>;

/// The processes a capture owns, watched from the first one started until they are released.
pub(crate) struct LoadWatch {
    /// The ids still owned, and whether the host has been seen busy.
    owned: Arc<Mutex<(Vec<u32>, bool)>>,
    watch: Option<HostWatch>,
    every: Duration,
    look: Look,
}

impl LoadWatch {
    /// Watches the real host. A test's captures start nothing that loads it.
    pub(super) fn real() -> Self {
        if cfg!(test) {
            return Self::with(Duration::from_secs(1), || HostState::Safe);
        }
        let suite = std::process::id();
        Self::with(Duration::from_secs(1), move || {
            inspect(Path::new("/proc"), suite)
        })
    }

    pub(crate) fn with(
        every: Duration,
        look: impl Fn() -> HostState + Send + Sync + 'static,
    ) -> Self {
        Self {
            owned: Arc::default(),
            watch: None,
            every,
            look: Arc::new(look),
        }
    }

    /// Takes a started process under watch. An error means the host is busy: the process has been killed.
    pub(crate) fn own(&mut self, pid: u32) -> Result<(), String> {
        {
            let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
            if owned.1 {
                crate::ffi::signal_process(pid, libc::SIGKILL);
            } else {
                owned.0.push(pid);
            }
        }
        if self.watch.is_none() {
            let (owned, look) = (self.owned.clone(), self.look.clone());
            self.watch = Some(HostWatch::with(self.every, move || {
                let state = look();
                if state != HostState::Safe {
                    let mut owned = owned.lock().unwrap_or_else(PoisonError::into_inner);
                    owned.1 = true;
                    for pid in &owned.0 {
                        crate::ffi::signal_process(*pid, libc::SIGKILL);
                    }
                }
                state
            }));
        }
        self.check()
    }

    /// An error once the host has been seen busy or unreadable.
    pub(crate) fn check(&self) -> Result<(), String> {
        let busy = self.owned.lock().unwrap_or_else(PoisonError::into_inner).1;
        if !busy {
            return Ok(());
        }
        // The finding is stored just after the processes are killed; wait for it so that it can be named.
        let why = self.watch.as_ref().and_then(|watch| {
            for _ in 0..100 {
                if let Err(error) = watch.verdict(Ok(())) {
                    return Some(format!("{error:#}"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            None
        });
        Err(why.unwrap_or_else(|| "BLOCKED: the host became busy during the capture".to_owned()))
    }

    /// Set once the host is busy, for load that runs in this process.
    pub(crate) fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.watch
            .as_ref()
            .map_or_else(Arc::default, HostWatch::cancel_flag)
    }

    /// Reaps an owned process without its id, then free to be reused, staying owned.
    pub(crate) fn reap<T>(&self, pid: u32, wait: impl FnOnce() -> Option<T>) -> Option<T> {
        let mut owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
        let reaped = wait();
        if reaped.is_some() {
            owned.0.retain(|held| *held != pid);
        }
        reaped
    }

    /// Stops watching: called before the capture's processes are reaped.
    pub(crate) fn release(&mut self) {
        self.watch = None;
        *self.owned.lock().unwrap_or_else(PoisonError::into_inner) = (Vec::new(), false);
    }
}
