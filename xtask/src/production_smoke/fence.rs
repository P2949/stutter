//! The validation fence the smoke holds around the installed worker, and its ownership (Audit 37 section 2).
//!
//! The worker reads one root-owned fence file and only ever narrows what it will mutate (see the product's
//! `validation_fence.rs`); its format is fixed and carries no owner. Ownership is therefore the harness's own: a run
//! refuses to begin while any fence exists (another or an unresolved validation session), creates its first fence
//! exclusively, replaces it only while the file is still byte for byte the one it last wrote, and lifts only that
//! fence, and only once every token is proven settled. A run that cannot prove settlement keeps a deny-all fence in
//! place and says so: the worker then refuses new targets until someone settles and removes it, which is the safe
//! direction. No second validation authority is introduced.
use std::{
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};

use stutter::api::telemetry::live_process;

/// Where the worker looks for its validation fence, and the account it is for. Armed once the smoke knows the user;
/// until then no fence is written.
static FENCE: Mutex<Option<(PathBuf, u32)>> = Mutex::new(None);
/// The digest of the fence this run last wrote and still owns; `None` until it has created one.
static OWNED: Mutex<Option<String>> = Mutex::new(None);

/// Whether this run may write its fence now, given the digest of the file that is there (`None`: no file) and the
/// digest of the one it last wrote (`None`: it has written none).
pub(super) fn may_write(current: Option<&str>, owned: Option<&str>) -> Result<(), String> {
    match (current, owned) {
        (None, None) => Ok(()),
        (Some(current), Some(owned)) if current == owned => Ok(()),
        (Some(_), None) => Err(
            "a validation fence this run did not write exists: another or an unresolved validation session holds the worker"
                .to_owned(),
        ),
        (None, Some(_)) => Err(
            "the fence this run wrote has vanished: another authority lifted it, so this run no longer owns the session"
                .to_owned(),
        ),
        (Some(_), Some(_)) => Err(
            "the fence was replaced by another authority: this run no longer owns the session"
                .to_owned(),
        ),
    }
}

/// Whether this run may lift its fence: only its own unchanged fence, and only once every token is proven settled.
/// `Ok(false)` is "nothing of ours to lift".
pub(super) fn may_release(
    current: Option<&str>,
    owned: Option<&str>,
    settled: bool,
) -> Result<bool, String> {
    match (current, owned) {
        (_, None) => Ok(false),
        (Some(current), Some(owned)) if current == owned => {
            if settled {
                Ok(true)
            } else {
                Err(
                    "tokens are not proven settled: the restrictive fence is kept in place. It expires on its own; to lift it sooner, first confirm the root ledger holds no outstanding token, and never delete a fence you did not verify is this run's own"
                        .to_owned(),
                )
            }
        }
        _ => may_write(current, owned).map(|()| false),
    }
}

fn armed() -> anyhow::Result<(PathBuf, u32)> {
    FENCE
        .lock()
        .ok()
        .and_then(|fence| fence.clone())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no validation fence is armed: refusing to run a mutation case unfenced"
            )
        })
}

fn sudo(args: &[&str], path: &Path) -> anyhow::Result<std::process::Output> {
    Ok(Command::new("sudo")
        .arg("-n")
        .args(args)
        .arg(path)
        .stdin(Stdio::null())
        .output()?)
}

/// The digest of the fence file that is there now, or `None` when there is none. Unreadable is an error.
fn current_digest(path: &Path) -> anyhow::Result<Option<String>> {
    let read = sudo(&["cat", "--"], path)?;
    if read.status.success() {
        return Ok(Some(stutter_core::hash::sha256_hex(&read.stdout)));
    }
    let exists = sudo(&["test", "-e"], path)?;
    anyhow::ensure!(
        !exists.status.success(),
        "the validation fence at {} exists but cannot be read",
        path.display()
    );
    Ok(None)
}

/// Arms the fence for `user` and refuses to begin while any fence already exists.
pub(super) fn arm_fence(user: &str, uid: u32) -> anyhow::Result<()> {
    let path = PathBuf::from(format!(
        "/var/lib/stutter/worker-{user}/validation-fence.json"
    ));
    if let Err(reason) = may_write(current_digest(&path)?.as_deref(), None) {
        anyhow::bail!(
            "refusing before anything is mutated: {}: {reason}. A fence an interrupted run left keeps refusing every \
             mutation, expired or not. To recover: confirm no smoke is running and \
             /var/lib/stutter/worker-{user}/issued-tokens.json holds no unrestored token, then remove that file as root",
            path.display()
        );
    }
    *FENCE
        .lock()
        .map_err(|_| anyhow::anyhow!("the validation fence state is poisoned"))? =
        Some((path, uid));
    Ok(())
}

/// The fence file's content: one process (pid and start time), the account, the boot and an expiry.
pub(super) fn fence_json(
    uid: u32,
    root_pid: u32,
    start_ticks: u64,
    boot_id: &str,
    expires_unix: u64,
) -> String {
    serde_json::json!({
        "version": 1,
        "uid": uid,
        "root_pid": root_pid,
        "start_ticks": start_ticks,
        "boot_id": boot_id.trim(),
        "expires_unix": expires_unix,
    })
    .to_string()
}

/// Fences the privileged worker to one fixture (pid 0: to nothing), by exact identity, for `seconds` plus a margin.
/// The first fence is created exclusively; a later one replaces only this run's own unchanged fence. Written as root
/// (`sudo -n`, as the smoke already reads the ledger) so no unprivileged caller can write or lift one.
pub(super) fn write_fence(pid: u32, seconds: u64) -> anyhow::Result<String> {
    let (path, uid) = armed()?;
    let ticks = if pid == 0 {
        0
    } else {
        live_process(Path::new("/proc"), pid)
            .ok_or_else(|| anyhow::anyhow!("the fixture's identity cannot be read to fence it"))?
            .start_ticks
    };
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_secs()
        .saturating_add(seconds)
        .saturating_add(120);
    let body = fence_json(uid, pid, ticks, &boot, expires);
    let mut owned = OWNED
        .lock()
        .map_err(|_| anyhow::anyhow!("the fence ownership state is poisoned"))?;
    may_write(current_digest(&path)?.as_deref(), owned.as_deref()).map_err(anyhow::Error::msg)?;
    // The first write may not replace anything: `set -C` makes the shell's redirection an exclusive create.
    let script = if owned.is_none() {
        "set -C; cat > \"$1\""
    } else {
        "cat > \"$1\""
    };
    let mut writer = Command::new("sudo")
        .args(["-n", "sh", "-c", script, "sh"])
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    writer
        .stdin
        .take()
        .ok_or_else(|| anyhow::anyhow!("no stdin for the fence writer"))?
        .write_all(body.as_bytes())?;
    anyhow::ensure!(
        writer.wait()?.success(),
        "the validation fence could not be written (another session may have created one first)"
    );
    claim_written(&mut owned, &body, || {
        Ok(sudo(&["chmod", "0644"], &path)?.status.success())
    })
}

/// Records a written fence as this run's before anything else can fail: a fence nobody owns would
/// be left in place while the release reported nothing to lift.
pub(super) fn claim_written(
    owned: &mut Option<String>,
    body: &str,
    make_readable: impl FnOnce() -> anyhow::Result<bool>,
) -> anyhow::Result<String> {
    let digest = stutter_core::hash::sha256_hex(body.as_bytes());
    *owned = Some(digest.clone());
    anyhow::ensure!(
        make_readable()?,
        "the validation fence could not be made readable"
    );
    Ok(digest)
}

/// The validation session between and around fixtures: the worker refuses every new target, while restoring what it
/// already holds stays possible.
pub(super) fn deny_all(seconds: u64) -> anyhow::Result<String> {
    write_fence(0, seconds)
}

/// Ends this run's hold on the worker. With every token proven settled, its own unchanged fence is removed; otherwise
/// a deny-all fence is kept (re-written if the run still owns it) and the reason is returned. Never touches a fence
/// this run does not own.
pub(super) fn release_fence(settled: bool, seconds: u64) -> Result<(), String> {
    let Ok((path, _)) = armed() else {
        return Ok(());
    };
    let owned = OWNED.lock().ok().and_then(|owned| owned.clone());
    let current = current_digest(&path).map_err(|error| format!("{error:#}"))?;
    match may_release(current.as_deref(), owned.as_deref(), settled) {
        Ok(false) => Ok(()),
        Ok(true) => {
            let removed = sudo(&["rm", "-f", "--"], &path).map_err(|error| error.to_string())?;
            if !removed.status.success() {
                return Err(
                    "the validation fence could not be removed; it stays in place".to_owned(),
                );
            }
            if let Ok(mut owned) = OWNED.lock() {
                *owned = None;
            }
            Ok(())
        }
        Err(reason) => {
            if !settled && owned.is_some() && current == owned {
                // Ours, unchanged, and not proven settled: narrow it back to deny-all rather than leave a fixture fence.
                let _ = deny_all(seconds);
            }
            Err(reason)
        }
    }
}
