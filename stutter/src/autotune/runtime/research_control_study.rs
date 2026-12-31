//! Recheck the configured study root against the independently frozen host identity.
use std::{fs::File, os::unix::fs::MetadataExt, path::PathBuf};

use super::ResearchCoordinator;
use crate::autotune::research::{CampaignFacts, CampaignLease, ResearchIntentV1};

impl ResearchCoordinator {
    pub(in crate::autotune::runtime) fn set_study_dir(&mut self, path: Option<PathBuf>) {
        use crate::autotune::research::lease_inspect::campaign_retire;
        self.study_dir = path;
        let uid = crate::syscall::geteuid();
        // Retirement records are checked against the receipt beside the study once its root is known. Without a root, a historical
        // record cannot be checked at all, and unchecked is not verified (Audit 32 section 3).
        let verdict = match (self.study_dir.as_deref(), self.campaign_dir.as_deref()) {
            (_, None) => Ok(()),
            (Some(study), Some(campaign)) => {
                campaign_retire::verify_historical_bindings(campaign, study, uid)
            }
            (None, Some(campaign)) => campaign_retire::has_historical_records(campaign, uid)
                .and_then(|found| {
                    anyhow::ensure!(
                        !found,
                        "no study root to verify the historical retirement against"
                    );
                    Ok(())
                }),
        };
        if let Err(error) = verdict {
            log::warn!("historical retirement is not bound to its receipt: {error:#}");
            // Sticky: admission stays refused for this controller's life, whatever later clears the storage blocker.
            self.retirement_blocked = true;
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

    pub(in crate::autotune::runtime) fn confirm_study_filesystem(&mut self, hex: Option<&str>) {
        self.confirmed_study_filesystem = hex.and_then(|hex| {
            u64::from_str_radix(hex, 16)
                .inspect_err(|error| log::warn!("research_study_root_filesystem ignored: {error}"))
                .ok()
        });
    }

    /// The refusal the reboot records below the studies directory call for, if any (PLAN P-05).
    /// Creates the lease, judging the reboot records while its lock is held.
    pub(super) fn admit_lease(
        &self,
        dir: std::os::fd::OwnedFd,
        (intent, facts): (&ResearchIntentV1, &CampaignFacts),
        now: u64,
        peer: (u32, u64),
        digest: &str,
    ) -> Result<CampaignLease, (&'static str, &'static str)> {
        let mut refused = None;
        let admit = || {
            refused = self.reboot_refusal(intent, digest);
            anyhow::ensure!(refused.is_none(), "the reboot records refuse this intent");
            Ok(())
        };
        let created =
            CampaignLease::create_guarded(dir, intent.clone(), facts.clone(), now, peer, admit);
        created.map_err(|error| {
            if let Some(refusal) = refused {
                return refusal;
            }
            let detail = format!("{error:#}");
            // A refusal that names what moved keeps its name; "Blocked…" itself contains "locked".
            let named = crate::autotune::research::final_bundle::leading_code(&error.to_string());
            let code = if let Some(code) = named {
                code
            } else if detail.contains("not empty") {
                "UnsafeToResume"
            } else if detail.contains("campaign directory is locked") {
                "CampaignAlreadyOwned"
            } else {
                "AdmissionRejected"
            };
            ("blocked", code)
        })
    }

    pub(super) fn reboot_refusal(
        &self,
        intent: &ResearchIntentV1,
        digest: &str,
    ) -> Option<(&'static str, &'static str)> {
        use crate::autotune::research::reboot_resume::{Gate, admission};
        let Some(path) = self.study_dir.as_deref() else {
            // Without a studies directory nothing a predecessor left can be read.
            return intent
                .predecessor
                .as_ref()
                .map(|_| ("denied", "PredecessorRefused"));
        };
        let gate = crate::syscall::open_dir_no_symlinks(path)
            .map(|dir| admission(&File::from(dir), crate::syscall::geteuid(), intent, digest))
            .unwrap_or(Gate::Unverified);
        match gate {
            Gate::Clear => None,
            Gate::Unverified => Some(("blocked", "BlockedRebootTransitionUnverified")),
            Gate::Recorded => Some(("denied", "IntentSealedBeforeReboot")),
            Gate::Predecessor => Some(("denied", "PredecessorRefused")),
        }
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
