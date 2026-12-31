//! Typed admission checks immediately before the authenticated Steam launch.
use super::{
    super::driver_failure::{FailureClass as Class, LaunchFailure},
    *,
};
use crate::autotune::research::{
    SteamUpdateStatus, discover_cyberpunk_installation, discover_steam_libraries, entitlement,
};

impl<R: ResultProbe> ProductionSteamPort<R> {
    pub(super) fn launch_checked(
        &mut self,
        slot: &AttemptSlot,
        context: &DispatchContextV1,
    ) -> anyhow::Result<()> {
        let result = self.admit_and_dispatch(slot, context);
        // Failed before anything external started: release the marker (only a proven pre-dispatch
        // cancellation is released; a dispatched or ambiguous attempt stays unresolved).
        if let (Err(error), Some(guard)) = (&result, self.gpu.as_mut()) {
            // A refusal the manager gave before accepting anything (settled, and not an unresolved transmission) is positive
            // proof that nothing was requested; anything else keeps a dispatched marker unresolved.
            if !self.unsettled
                && error
                    .downcast_ref::<crate::autotune::research::driver::LaunchUnresolved>()
                    .is_none()
            {
                guard.cancel_proven_undispatched();
            } else {
                guard.cancel_attempt();
            }
        }
        result
    }

    fn admit_and_dispatch(
        &mut self,
        slot: &AttemptSlot,
        context: &DispatchContextV1,
    ) -> anyhow::Result<()> {
        LaunchFailure::require(
            self.transient.is_some(),
            Class::Environment,
            "BlockedTransientLauncherRequired",
        )?;
        LaunchFailure::require(
            !self.unsettled,
            Class::OwnershipUnresolved,
            "SettlementUnproven",
        )?;
        LaunchFailure::require(
            launcher_is_unprivileged(),
            Class::Integrity,
            "BlockedPrivilegedSteamLauncher",
        )?;
        LaunchFailure::require(
            launch_window_open(&context.intent, (self.wall_clock)()),
            Class::Resource,
            "AuthorizationExpiredBeforeLaunch",
        )?;
        LaunchFailure::require(self.idle_is_fresh(), Class::Environment, "SafeWindowClosed")?;
        self.require_frozen_installation(context)?;
        LaunchFailure::require(
            self.steam_and_prefilter_clear(),
            Class::Environment,
            "SafeWindowClosed",
        )?;
        let dispatch = self
            .open_dispatch(slot, context)
            .map_err(|_| LaunchFailure {
                class: Class::Integrity,
                code: "DispatchIdentityUnverified",
            })?;
        self.ensure_arm_cache_tree(slot, context)
            .map_err(|_| LaunchFailure {
                class: Class::Integrity,
                code: "StudyCacheIdentityUnverified",
            })?;
        let wanted = gpu_envelope(context);
        self.health_unresolved = false;
        if let Some(guard) = self.gpu.as_mut() {
            // Named so a restart can prove this launch settled; an unnameable one keeps the boot rule.
            if let Ok(unit) = context.intent.digest().and_then(|digest| {
                crate::autotune::research::user_launcher::launch_unit_name(
                    &digest,
                    slot.index,
                    slot.attempt,
                )
            }) {
                guard.name_launch(unit);
            }
            LaunchFailure::require(
                guard.begin_attempt(),
                Class::Health,
                "GpuAttemptMarkerNotDurable",
            )?;
        }
        let begun = if context.intent.initialization {
            self.probe.begin_initialization(slot.arm)
        } else {
            self.probe.begin(slot.arm)
        };
        begun.map_err(|_| LaunchFailure {
            class: Class::Integrity,
            code: "NativeProbeAdmissionUnverified",
        })?;
        LaunchFailure::require(
            self.idle_is_fresh(),
            Class::Environment,
            "DesktopIdleExpired",
        )?;
        LaunchFailure::require(
            self.steam_session_paths_verified(),
            Class::Integrity,
            "BlockedSteamSessionEnvironment",
        )?;
        LaunchFailure::require(
            self.idle_is_fresh(),
            Class::Environment,
            "DesktopIdleExpired",
        )?;
        LaunchFailure::require(
            self.disk_reserve_ok(),
            Class::Resource,
            "BlockedDiskReserve",
        )?;
        LaunchFailure::require(
            self.gpu
                .as_mut()
                .map_or(!self.gpu_required, |guard| guard.admit_now(&wanted)),
            Class::Health,
            "BlockedGpuStability",
        )?;
        // The request is built here, before the last reads: preparation can be slow, and nothing it takes may sit between
        // the final checks and the submit (A47-05). Nothing has been sent, so a failure is a plain refusal.
        let request = self.prepare_request(slot, context)?;
        // The health verification may have taken seconds: every time-sensitive gate is read again, after it and
        // immediately before the marker and the manager request, so a stale safe window never admits a launch.
        LaunchFailure::require(
            self.idle_is_fresh(),
            Class::Environment,
            "DesktopIdleExpired",
        )?;
        LaunchFailure::require(
            self.disk_reserve_ok(),
            Class::Resource,
            "BlockedDiskReserve",
        )?;
        // The authorization is only good until its window closes, and the frozen installation, study prefix and tool are what
        // was authorized: both are read again after the slow health verification, immediately before anything is dispatched.
        LaunchFailure::require(
            launch_window_open(&context.intent, (self.wall_clock)()),
            Class::Resource,
            "AuthorizationExpiredBeforeLaunch",
        )?;
        self.require_frozen_installation(context)?;
        self.final_fence()?;
        LaunchFailure::require(
            self.gpu
                .as_mut()
                .map_or(!self.gpu_required, GpuGuard::mark_dispatched),
            Class::Health,
            "GpuAttemptMarkerNotDurable",
        )?;
        self.after_marker(&context.intent)?;
        self.submit_prepared(dispatch, context, request)
    }

    /// The installation and process scans and the marker's fsync took time, so the deadline and the idle reading are taken
    /// once more with nothing slow after them (A48-04). Nothing has been sent, so a refusal releases the marker.
    pub(super) fn after_marker(
        &mut self,
        intent: &crate::autotune::research::ResearchIntentV1,
    ) -> anyhow::Result<()> {
        let checked = LaunchFailure::require(
            self.idle_is_fresh(),
            Class::Environment,
            "DesktopIdleExpired",
        )
        .and_then(|()| {
            LaunchFailure::require(
                launch_window_open(intent, (self.wall_clock)()),
                Class::Resource,
                "AuthorizationExpiredBeforeLaunch",
            )
        });
        if checked.is_err()
            && let Some(guard) = self.gpu.as_mut()
        {
            guard.cancel_proven_undispatched();
        }
        checked
    }

    /// The last observations before the marker and the manager request, cheapest and most time-sensitive last (A47-05).
    pub(super) fn final_fence(&mut self) -> anyhow::Result<()> {
        LaunchFailure::require(
            self.gpu
                .as_ref()
                .is_none_or(|guard| !guard.configuration_drifted()),
            Class::Health,
            "BlockedGpuConfigurationDrifted",
        )?;
        LaunchFailure::require(
            self.steam_and_prefilter_clear(),
            Class::Environment,
            "SafeWindowClosed",
        )?;
        if let Some(code) = self.dispatch_recheck.as_ref().and_then(|read| read()) {
            return Err(LaunchFailure {
                class: Class::Interrupted,
                code,
            }
            .into());
        }
        Ok(())
    }

    /// Refuses with what moved, so an attempt stopped by an update is named for it (PLAN.md 10).
    fn require_frozen_installation(&self, context: &DispatchContextV1) -> anyhow::Result<()> {
        self.frozen_installation(context).map_err(|code| {
            LaunchFailure {
                class: Class::Environment,
                code,
            }
            .into()
        })
    }

    fn frozen_installation(&self, context: &DispatchContextV1) -> Result<(), &'static str> {
        let uid = crate::syscall::geteuid();
        if crate::autotune::research::prefix::verify_study_compatdata(
            &self.steamapps,
            &self.study_root,
            &context.spec.study_compat_data,
            uid,
            false,
        )
        .is_err()
        {
            return Err("SafeWindowClosed");
        }
        let Some(tool) = context
            .intent
            .tools
            .iter()
            .find(|tool| tool.source == context.slot.arm)
        else {
            return Err("ScheduledToolUnavailable");
        };
        // Only the tool's own mismatch is a Proton update; a restarted client or an unreadable inventory is not.
        crate::autotune::research::dispatch_context::verify_installed_tool(context, tool, uid)
            .map_err(|error| {
                crate::autotune::research::final_bundle::leading_code(&error.to_string())
                    .unwrap_or("BlockedProtonInventory")
            })?;
        let libraries = discover_steam_libraries(&self.steamapps, uid)
            .map_err(|_| "BlockedGameInstallation")?;
        let (_, installation) = discover_cyberpunk_installation(&libraries, uid)
            .map_err(|_| "BlockedGameInstallation")?;
        let intent = &context.intent;
        if !installation_is_the_frozen_one(&installation, intent) {
            return Err("BlockedGameUpdate");
        }
        if !display_is_the_frozen_one(intent, || super::super::display_state::current(uid)) {
            return Err("BlockedDisplayChanged");
        }
        let played = self.steamapps.parent().is_some_and(|steam_root| {
            entitlement::authenticated_account_has_played(
                &self.proc_root,
                steam_root,
                &self.expected_client,
                intent.app_id,
            )
        });
        played.then_some(()).ok_or("SafeWindowClosed")
    }

    pub(super) fn ensure_arm_cache_tree(
        &self,
        slot: &AttemptSlot,
        context: &DispatchContextV1,
    ) -> anyhow::Result<()> {
        use std::{
            fs::File,
            os::{fd::AsFd, unix::fs::MetadataExt},
        };

        fn child(parent: &File, name: &str, uid: u32) -> anyhow::Result<File> {
            match crate::syscall::mkdir_private_at(parent.as_fd(), name) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
            let dir = File::from(crate::syscall::openat_dir_nofollow(parent.as_fd(), name)?);
            let metadata = dir.metadata()?;
            anyhow::ensure!(
                metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0,
                "untrusted study cache directory"
            );
            Ok(dir)
        }

        anyhow::ensure!(
            context.spec.study_compat_data == self.study_compat_data.join(slot.arm.dir_name()),
            "dispatch prefix does not match the selected study arm"
        );
        super::super::dispatcher::ensure_no_prefix_settings_script(
            &context.spec.study_compat_data,
        )?;
        let expected = context
            .intent
            .study_root
            .ok_or_else(|| anyhow::anyhow!("study root identity is missing"))?;
        let root = File::from(crate::syscall::open_dir_no_symlinks(&self.study_root)?);
        let metadata = root.metadata()?;
        anyhow::ensure!(
            metadata.uid() == crate::syscall::geteuid()
                && metadata.mode() & 0o077 == 0
                && metadata.dev() == expected.device
                && metadata.ino() == expected.inode,
            "study root identity changed before cache preparation"
        );
        let cache = child(&root, "cache", metadata.uid())?;
        let arm = child(&cache, slot.arm.dir_name(), metadata.uid())?;
        for name in super::super::dispatcher::ARM_CACHE_DIRS {
            child(&arm, name, metadata.uid())?;
        }
        arm.sync_all()?;
        cache.sync_all()?;
        root.sync_all()?;
        Ok(())
    }
}

/// The workload this launch would run, in the terms a GPU qualification receipt covers: the game, its build,
/// the Proton tool and how long one attempt may last. Built from the frozen dispatch context, never from
/// anything the qualification supplies.
pub(super) fn gpu_envelope(
    context: &DispatchContextV1,
) -> super::super::gpu_qualification::Envelope {
    let intent = &context.intent;
    let tool = context
        .spec
        .tool_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .into_iter()
        .collect();
    super::super::gpu_qualification::Envelope {
        game_app_id: intent.app_id,
        game_build: intent.build_id.to_string(),
        proton_sources: tool,
        // The hard deadline of this very attempt, and the mode its frozen child study runs in.
        max_attempt_seconds: intent.max_attempt_seconds,
        long_session: super::super::long_session::runs_long_attempts(intent),
    }
}

/// Whether the display is still the one the study froze; a display that cannot be read is not.
/// A study that froze none does not read it.
fn display_is_the_frozen_one(
    intent: &crate::autotune::research::ResearchIntentV1,
    read: impl FnOnce() -> anyhow::Result<super::super::display_state::DisplaySnapshot>,
) -> bool {
    intent.display_sha256.as_ref().is_none_or(|expected| {
        read()
            .and_then(|display| display.sha256())
            .is_ok_and(|observed| &observed == expected)
    })
}

/// Whether the installation read just now is the one the study froze: the same app and build, no pending update, and the
/// recorded game (and, when frozen, launcher) executable hashes. Any drift refuses the launch (DX-06).
fn installation_is_the_frozen_one(
    installation: &crate::autotune::research::CyberpunkInstallation,
    intent: &crate::autotune::research::ResearchIntentV1,
) -> bool {
    installation.app_id == intent.app_id
        && installation.build_id == intent.build_id
        && installation.manifest_update_status == SteamUpdateStatus::NoPendingUpdateIndicated
        && installation.game_executable_sha256.as_deref()
            == Some(intent.game_executable_sha256.as_str())
        && intent
            .launcher_executable_sha256
            .as_ref()
            .is_none_or(|expected| {
                installation.launcher_executable_sha256.as_ref() == Some(expected)
            })
        && intent
            .game_content_sha256
            .as_ref()
            .is_none_or(|expected| installation.content_sha256.as_ref() == Some(expected))
}

#[cfg(test)]
#[path = "steam_port_requalify_tests.rs"]
mod requalify_tests;
