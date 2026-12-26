//! The CLI side of the reboot handoff (PLAN §8.3). It reads the host and the campaign; it never reboots.

use std::path::{Path, PathBuf};

use crate::{
    autotune::research::reboot_resume::{self, Observed},
    daemon::privilege::{UnixSocketPrivilegedActionService, default_privileged_worker_socket_path},
};

#[derive(Debug)]
pub enum RebootCommand {
    Record {
        campaign: PathBuf,
        lease: PathBuf,
        continuation: String,
        worker_socket: Option<PathBuf>,
    },
    Verify {
        campaign: PathBuf,
        lease: PathBuf,
        worker_socket: Option<PathBuf>,
    },
}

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
            lease,
            continuation,
            worker_socket,
        } => {
            let dir = std::fs::File::open(campaign)?;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs();
            let record = reboot_resume::checkpoint_observing(
                &dir,
                &std::fs::File::open(lease)?,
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
            lease,
            worker_socket,
        } => {
            let dir = std::fs::File::open(campaign)?;
            serde_json::to_string_pretty(&reboot_resume::verify_observing(
                &dir,
                &std::fs::File::open(lease)?,
                uid,
                &|| observe(uid, worker_socket.as_deref()),
            )?)?
        }
    };
    println!("{text}");
    Ok(())
}
