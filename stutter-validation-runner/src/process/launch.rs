//! The only way a planned command becomes a process. When the runner is root (`drop_to_owner`), the command is first
//! rewritten to the protected snapshot of the authorized binaries, so no launch site can execute the checkout.
use std::{
    ops::Deref,
    os::unix::{fs::MetadataExt, process::CommandExt},
    process::{Command, Stdio},
};

use super::{PlannedCommand, rewrite_privileged_plan};
use crate::{model::Authorization, process::Denial};

/// A plan as it may be launched. Only `LaunchPlan::snapshot` makes one.
#[derive(Debug)]
pub(super) struct LaunchPlan(PlannedCommand);

impl Deref for LaunchPlan {
    type Target = PlannedCommand;

    fn deref(&self) -> &PlannedCommand {
        &self.0
    }
}

impl LaunchPlan {
    /// Pins the authorized bytes and points the plan at them. Failure launches nothing.
    pub(super) fn snapshot(
        drop_to_owner: bool,
        auth: &Authorization,
        plan: &PlannedCommand,
    ) -> Result<Self, Denial> {
        if !drop_to_owner {
            return Ok(Self(plan.clone()));
        }
        crate::service::pin_authorized_binaries(auth)?;
        let mut pinned = rewrite_privileged_plan(auth, plan)?;
        // The capability-bearing process finds its tools by name: only directories the campaign user cannot write.
        pinned.path_env = protected_path(&pinned.path_env, 0);
        Ok(Self(pinned))
    }

    pub(super) fn command(&self) -> Command {
        let plan = &self.0;
        let mut command = Command::new(&plan.program);
        command
            .args(&plan.args)
            .current_dir(&plan.cwd)
            .env_clear()
            .env("PATH", &plan.path_env)
            .env("HOME", &plan.attempt_dir)
            .stdin(Stdio::null())
            // Its own group, so a timeout or the end of the run can end every descendant.
            .process_group(0);
        if let Some(cargo_home) = &plan.cargo_home {
            command.env("CARGO_HOME", cargo_home);
        }
        command
    }
}

/// The entries of `path` that are absolute directories owned by `owner` and writable by nobody else, resolved.
fn protected_path(path: &str, owner: u32) -> String {
    std::env::split_paths(path)
        .filter(|entry| entry.is_absolute())
        .filter_map(|entry| std::fs::canonicalize(entry).ok())
        .filter(|entry| {
            std::fs::metadata(entry).is_ok_and(|metadata| {
                metadata.is_dir() && metadata.uid() == owner && metadata.mode() & 0o022 == 0
            })
        })
        .filter_map(|entry| entry.to_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{process::plan_scheduler_burst, tests::authorization};

    fn plan() -> (Authorization, PlannedCommand) {
        let auth = authorization("/nonexistent/repository");
        let envelope = crate::tests::envelope(
            "burst",
            crate::model::Request::ExecuteSchedulerBurst {
                cpu: 0,
                burst_ms: 1,
                period_ms: 10,
                seconds: 1,
            },
        );
        let plan = plan_scheduler_burst(&auth, &envelope).unwrap();
        (auth, plan)
    }

    #[test]
    fn a_root_launch_whose_snapshot_cannot_be_made_has_nothing_to_launch() {
        let (auth, plan) = plan();
        let (_, message) = LaunchPlan::snapshot(true, &auth, &plan).unwrap_err();
        assert!(message.contains("stutter"), "{message}");
    }

    #[test]
    fn without_privileges_to_drop_the_plan_is_launched_as_planned() {
        let (auth, plan) = plan();
        let launch = LaunchPlan::snapshot(false, &auth, &plan).unwrap();
        assert_eq!(*launch, plan);
        assert_eq!(launch.command().get_program(), plan.program.as_os_str());
    }

    #[test]
    fn a_privileged_path_keeps_only_directories_the_campaign_user_cannot_write() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = crate::tests::Scratch::new("protected-path");
        let owned = root.path().join("owned");
        let shared = root.path().join("shared");
        for (dir, mode) in [(&owned, 0o755), (&shared, 0o777)] {
            std::fs::create_dir(dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let owner = std::fs::metadata(&owned).unwrap().uid();
        let path = format!(
            "relative:{}:{}:{}/missing",
            owned.display(),
            shared.display(),
            owned.display()
        );
        assert_eq!(
            protected_path(&path, owner),
            std::fs::canonicalize(&owned).unwrap().to_str().unwrap()
        );
        // Another owner's directories are not protected from them.
        assert_eq!(protected_path(&path, owner.wrapping_add(1)), "");
    }
}
