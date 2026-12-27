//! The CLI side of the reboot handoff (PLAN §8.3). It reads the host and the campaign; it never reboots.

use std::{
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use crate::{
    autotune::research::reboot_resume::{self, Observed},
    daemon::privilege::{UnixSocketPrivilegedActionService, default_privileged_worker_socket_path},
};

#[derive(Debug)]
pub enum RebootCommand {
    Record {
        campaign: PathBuf,
        config: PathBuf,
        continuation: String,
        worker_socket: Option<PathBuf>,
    },
    Verify {
        campaign: PathBuf,
        config: PathBuf,
        close_cohort: bool,
        worker_socket: Option<PathBuf>,
    },
}

/// The study named and the lease, both as the daemon's own configuration fixes them: the study is a directory directly
/// below the configured studies directory, and the lease is the configured one, never a path the caller picks.
fn bound_directories(
    config: &Path,
    campaign: &Path,
    config_owner: u32,
) -> anyhow::Result<(File, File)> {
    let config = std::fs::canonicalize(config)?;
    let meta = std::fs::metadata(&config)?;
    anyhow::ensure!(
        meta.is_file() && meta.uid() == config_owner && meta.mode() & 0o022 == 0,
        "the daemon configuration must be the administrator's own, not writable by others"
    );
    let autotune = crate::config_file::load_user_config_at(&config)?
        .autotune
        .ok_or_else(|| anyhow::anyhow!("the configuration has no [autotune] table"))?;
    let (Some(lease), Some(studies)) =
        (autotune.research_campaign_dir, autotune.research_study_dir)
    else {
        anyhow::bail!("the configuration names no research campaign and study directories");
    };
    anyhow::ensure!(
        campaign.parent() == Some(studies.as_path()),
        "the study is not directly below the configured studies directory {}",
        studies.display()
    );
    let open = |path: &Path| crate::syscall::open_dir_no_symlinks(path).map(File::from);
    Ok((open(campaign)?, open(&lease)?))
}

#[cfg(test)]
#[path = "research_reboot_tests.rs"]
mod tests;

/// What the host shows now; anything that cannot be read refuses.
fn observe(uid: u32, worker_socket: Option<&Path>) -> anyhow::Result<Observed> {
    let socket = match worker_socket {
        Some(path) => path.to_path_buf(),
        None => default_privileged_worker_socket_path()?,
    };
    let worker = UnixSocketPrivilegedActionService::new(socket);
    Ok(Observed {
        boot_id: stutter_core::boot::current_boot_id()?,
        binary_sha256: crate::autotune::research::deploy_receipt::own_binary_sha256()
            .ok_or_else(|| anyhow::anyhow!("this executable cannot be hashed"))?,
        system_generation: std::fs::canonicalize("/run/current-system")?
            .display()
            .to_string(),
        game_running: crate::autotune::research::lease_inspect::historical::host_has_game_now(
            Path::new("/proc"),
            uid,
        )?,
        worker_tokens: worker.outstanding_tokens()?,
    })
}

pub fn run(command: &RebootCommand, uid: u32) -> anyhow::Result<()> {
    let text = match command {
        RebootCommand::Record {
            campaign,
            config,
            continuation,
            worker_socket,
        } => {
            let (dir, lease) = bound_directories(config, campaign, 0)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let record = reboot_resume::checkpoint_observing(
                &dir,
                &lease,
                uid,
                &|| observe(uid, worker_socket.as_deref()),
                continuation,
                now,
            )?;
            serde_json::to_string_pretty(&serde_json::json!({
                "recorded": record.sequence,
                "boot_id": record.boot_id,
                "sealed_files": record.files.len(),
                "consumed": record.consumed,
                "next": "reboot yourself when you choose, then run research reboot-verify",
            }))?
        }
        RebootCommand::Verify {
            campaign,
            config,
            close_cohort,
            worker_socket,
        } => {
            let (dir, lease) = bound_directories(config, campaign, 0)?;
            serde_json::to_string_pretty(&reboot_resume::verify_observing(
                &dir,
                &lease,
                uid,
                &|| observe(uid, worker_socket.as_deref()),
                *close_cohort,
            )?)?
        }
    };
    println!("{text}");
    Ok(())
}
