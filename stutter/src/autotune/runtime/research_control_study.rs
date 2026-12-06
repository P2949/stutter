//! Recheck the configured study root against the independently frozen host identity.
use std::{fs::File, os::unix::fs::MetadataExt, path::PathBuf};

use super::ResearchCoordinator;
use crate::autotune::research::CampaignFacts;

impl ResearchCoordinator {
    pub(in crate::autotune::runtime) fn set_study_dir(&mut self, path: Option<PathBuf>) {
        self.study_dir = path;
        // Retirement records can be checked against the receipt beside the study only once the study root is known.
        if let (Some(study), Some(campaign)) =
            (self.study_dir.as_deref(), self.campaign_dir.as_deref())
            && crate::autotune::research::lease_inspect::campaign_retire::verify_historical_bindings(
                campaign,
                study,
                crate::syscall::geteuid(),
            )
            .inspect_err(|error| log::warn!("historical retirement is not bound to its receipt: {error:#}"))
            .is_err()
        {
            self.storage_blocker = Some("BlockedRetirementUnverified");
        }
    }

    /// The Steam library directory used to re-read the host (read-only) when a campaign is verified.
    pub(in crate::autotune::runtime) fn set_steamapps_dir(&mut self, path: Option<PathBuf>) {
        self.host_sources.0 = path;
    }

    /// The Proton installation manifest used to re-read the frozen Proton and Steam client identities.
    /// The private directory of the resident controller's control socket, inspected read-only for G1.
    pub(in crate::autotune::runtime) fn set_control_socket_dir(&mut self, path: Option<PathBuf>) {
        self.host_sources.2 = path;
    }

    pub(in crate::autotune::runtime) fn set_proton_manifest(&mut self, path: Option<PathBuf>) {
        self.host_sources.1 = path;
    }

    pub(super) fn study_root_matches(&self, facts: &CampaignFacts) -> bool {
        let Some(expected) = facts.study_root else {
            // Historical prelaunch records can be read, but current host facts always include it.
            return self.study_dir.is_none();
        };
        let Some(path) = &self.study_dir else {
            return false;
        };
        let Ok(dir) = crate::syscall::open_dir_no_symlinks(path) else {
            return false;
        };
        let Ok(meta) = File::from(dir).metadata() else {
            return false;
        };
        meta.is_dir()
            && meta.uid() == facts.uid
            && meta.mode() & 0o077 == 0
            && meta.dev() == expected.device
            && meta.ino() == expected.inode
    }
}
