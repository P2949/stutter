//! The campaign's study directory, and the settlement of a D2 restriction recorded in it.
use super::*;

impl ResearchCoordinator {
    /// Locate the campaign's private study directory for Report/Verify.
    pub(super) fn open_campaign_study_dir(&self) -> Option<File> {
        self.campaign_study_dir().ok().flatten()
    }

    /// The campaign's study directory: `None` when there is none, an error when it cannot be said.
    pub(super) fn campaign_study_dir(&self) -> std::io::Result<Option<File>> {
        use std::os::fd::AsFd;
        let digest = self
            .active
            .as_ref()
            .map(|active| active.intent_sha256.as_str())
            .or_else(|| self.terminal.as_ref().map(|t| t.intent_sha256.as_str()));
        let (Some(name), Some(root)) = (
            digest.and_then(|digest| digest.get(..16)),
            self.study_dir.as_deref(),
        ) else {
            return Ok(None);
        };
        let opened = crate::syscall::open_dir_no_symlinks(root).and_then(|study| {
            let study = File::from(study);
            crate::syscall::openat_dir_nofollow(study.as_fd(), name).map(File::from)
        });
        match opened {
            Ok(dir) => Ok(Some(dir)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }
    /// Restore a D2 restriction recorded in the campaign's study, which a killed driver or a manager that did not
    /// answer leaves behind, however the campaign ended. False while it stays unsettled, which is said and tried again.
    pub(super) fn settle_confinement(&mut self) -> bool {
        const UNSETTLED: &str = "BlockedConfinementUnsettled";
        // A study that cannot be opened has not been looked at.
        let settled = self
            .campaign_study_dir()
            .map_err(|_| "ConfinementStudyUnreadable")
            .and_then(|dir| {
                dir.map_or(Ok(()), |dir| {
                    crate::autotune::research::diagnosis_confine::settle_recorded(
                        &dir,
                        crate::autotune::research::session_host::unit_cpus_host,
                    )
                })
            });
        match settled {
            Ok(()) => {
                if self.storage_blocker == Some(UNSETTLED) {
                    self.storage_blocker = None;
                }
                true
            }
            Err(code) => {
                log::error!("the game's D2 restriction is not settled: {code}");
                if self.storage_blocker.is_none() {
                    self.storage_blocker = Some(UNSETTLED);
                }
                false
            }
        }
    }
}
