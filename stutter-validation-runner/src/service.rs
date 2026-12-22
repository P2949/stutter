//! Root execution of a closed set of actions on the pinned bounded Stutter service.
//! Unit names, binary destinations, commands and signals are derived here, never from wire text.
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};
use stutter_core::hash::sha256_hex;

use crate::{
    authorization::{Denial, is_safe_identifier},
    model::{
        Authorization, BoundedServiceAction, ControllerKind, ErrorCode, ServiceComponent,
        ServiceSignal,
    },
    process::{service_bin_dir, stutter_source_path, verify_pinned, xtask_source_path},
};

mod fixture;
mod ownership;

const ROOT_PATH: &str = "/run/current-system/sw/bin:/usr/sbin:/usr/bin:/sbin:/bin";
fn failure(message: impl Into<String>) -> Denial {
    (ErrorCode::ExecutionFailed, message.into())
}

/// Remove what a failed install left behind (the ownership receipt, which only this install could have written) and reload
/// the service manager, then report the original failure. A path that cannot be removed or a reload that fails is reported
/// with the original cause, never swallowed.
fn undo_failed_install(
    paths: &[PathBuf],
    cause: Denial,
    reload: impl FnOnce() -> Result<(), Denial>,
) -> Denial {
    for path in paths {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(missing) if missing.kind() == std::io::ErrorKind::NotFound => {}
            Err(left) => {
                return failure(format!(
                    "install failed and {} could not be removed: {left}: {}",
                    path.display(),
                    cause.1
                ));
            }
        }
    }
    match reload() {
        Ok(()) => cause,
        Err(reload_error) => failure(format!(
            "install failed ({}) and the service manager could not be reloaded: {}",
            cause.1, reload_error.1
        )),
    }
}

/// Install, reload the service manager, then record ownership, stopping at the first failure and undoing what a failed
/// install left behind. The three steps are supplied so the order and the rollback are tested without a real systemd.
fn install_with_rollback(
    paths: &[PathBuf],
    install: impl FnOnce() -> Result<(), Denial>,
    reload: impl Fn() -> Result<(), Denial>,
    record: impl FnOnce() -> Result<(), Denial>,
) -> Result<(), Denial> {
    match install().and_then(|()| reload()).and_then(|()| record()) {
        Ok(()) => Ok(()),
        Err(cause) => Err(undo_failed_install(paths, cause, reload)),
    }
}

pub fn account_name(passwd: &str, uid: u32, gid: u32) -> Result<String, Denial> {
    let matches: Vec<_> = passwd
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split(':').collect();
            (fields.len() >= 7
                && fields[2].parse::<u32>().ok() == Some(uid)
                && fields[3].parse::<u32>().ok() == Some(gid))
            .then(|| fields[0])
        })
        .collect();
    if uid == 0 || matches.len() != 1 || !is_safe_identifier(matches[0]) {
        return Err(failure(
            "campaign owner must resolve to one non-root local desktop account",
        ));
    }
    Ok(matches[0].to_owned())
}

pub fn unit_name(user: &str, component: ServiceComponent) -> Result<String, Denial> {
    if !is_safe_identifier(user) {
        return Err(failure("unsafe desktop account name"));
    }
    Ok(format!(
        "{}@{user}.service",
        match component {
            ServiceComponent::Controller => "stutter-autotune-bounded",
            ServiceComponent::Worker => "stutter-privileged-worker",
        }
    ))
}

fn systemctl(args: &[&str]) -> Result<String, Denial> {
    let output = Command::new("systemctl")
        .args(args)
        .env("PATH", ROOT_PATH)
        .output()
        .map_err(|error| failure(error.to_string()))?;
    if !output.status.success() {
        return Err(failure(format!(
            "fixed service systemctl action failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    String::from_utf8(output.stdout).map_err(|error| failure(error.to_string()))
}

fn protected_directory(path: &Path) -> Result<(), Denial> {
    for ancestor in path.ancestors() {
        let metadata = fs::metadata(ancestor).map_err(|error| failure(error.to_string()))?;
        if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(failure(
                "service binary directory must be root-owned and protected",
            ));
        }
    }
    Ok(())
}

pub(crate) fn pin_authorized_binaries(auth: &Authorization) -> Result<PathBuf, Denial> {
    // Read and hash the exact bytes once; a writable checkout cannot race verification and copy.
    let stutter = read_authorized(&stutter_source_path(auth), &auth.stutter_sha256, "stutter")?;
    let xtask = read_authorized(&xtask_source_path(auth), &auth.xtask_sha256, "xtask")?;
    let dir = service_bin_dir(auth);
    crate::secure_output::prepare_absolute_directory(&dir, Some((0, 0)), 0o755)
        .map_err(|error| failure(error.to_string()))?;
    write_protected(&dir, "xtask", &xtask)?;
    write_protected(&dir, "stutter", &stutter)?;
    verify_pinned(&dir.join("xtask"), &auth.xtask_sha256)?;
    verify_pinned(&dir.join("stutter"), &auth.stutter_sha256)?;
    Ok(dir.join("stutter"))
}

fn read_authorized(path: &Path, expected: &str, what: &str) -> Result<Vec<u8>, Denial> {
    let bytes = read_regular_bounded(path)
        .map_err(|error| failure(format!("service source {what}: {error}")))?;
    if sha256_hex(&bytes) != expected {
        return Err(failure(format!(
            "service source {what} differs from root authorization"
        )));
    }
    Ok(bytes)
}

/// The most a service source file may be (a release binary or unit text), so a hostile or wrong path cannot exhaust memory.
const MAX_SOURCE_BYTES: u64 = 512 * 1024 * 1024;

/// Read a regular file without following a FIFO or device into a blocking or unbounded read.
fn read_regular_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "service source is not a regular file within the size bound",
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_SOURCE_BYTES) {
        return Err(std::io::Error::other(
            "service source grew past the size bound",
        ));
    }
    Ok(bytes)
}

/// Writes the already-hashed bytes to a root-owned read-only file, atomically and durably.
fn write_protected(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf, Denial> {
    let binary = dir.join(name);
    crate::secure_output::atomic_write(
        &binary,
        bytes,
        0o555,
        Some((crate::sys::effective_uid(), crate::sys::effective_gid())),
    )
    .map_err(|error| failure(error.to_string()))?;
    Ok(binary)
}

/// Called only after peer/grant checks. It also checks the controller kind defensively.
pub fn execute(auth: &Authorization, action: BoundedServiceAction) -> Result<Value, Denial> {
    if auth.controller != ControllerKind::ServiceGraduation {
        return Err((
            ErrorCode::ActionNotPermitted,
            "not a service campaign".to_owned(),
        ));
    }
    let passwd = fs::read_to_string("/etc/passwd").map_err(|error| failure(error.to_string()))?;
    let user = account_name(&passwd, auth.owner_uid, auth.owner_gid)?;
    let controller = unit_name(&user, ServiceComponent::Controller)?;
    let worker = unit_name(&user, ServiceComponent::Worker)?;
    let mut action_evidence = Value::Null;
    if !matches!(
        action,
        BoundedServiceAction::InstallPinned | BoundedServiceAction::Query
    ) {
        ownership::verify(auth, &user)?;
    }
    match action {
        BoundedServiceAction::InstallPinned => {
            if fixture::config_path(&user).exists()
                || fixture::config_path(&user)
                    .with_extension("profiles.toml")
                    .exists()
            {
                return Err(failure(
                    "existing bounded service configuration belongs to the administrator",
                ));
            }
            // Never replace an existing service owned by another campaign or administrator.
            for unit in [&controller, &worker] {
                let loaded = systemctl(&["show", "--property=LoadState", "--value", unit])?;
                if loaded.trim() != "not-found" {
                    return Err(failure(
                        "bounded service already exists; preserve it instead of overwriting",
                    ));
                }
            }
            let binary = pin_authorized_binaries(auth)?;
            // Nothing above existed, so anything a failed install leaves is ours to remove;
            // without the receipt it could never be uninstalled.
            install_with_rollback(
                &ownership::paths(&user),
                || {
                    let output = Command::new(&binary)
                        .args([
                            "service",
                            "install",
                            "--mode",
                            "system-bounded-autotune",
                            "--controller-user",
                            &user,
                            "--unit-dir",
                            "/run/systemd/system",
                            "--config-dir",
                            "/run/stutter-bounded-service-validation",
                            "--binary",
                        ])
                        .arg(&binary)
                        .env("PATH", ROOT_PATH)
                        .output()
                        .map_err(|error| failure(error.to_string()))?;
                    if !output.status.success() {
                        return Err(failure(format!(
                            "pinned service install failed: {}",
                            String::from_utf8_lossy(&output.stderr)
                        )));
                    }
                    Ok(())
                },
                || systemctl(&["daemon-reload"]).map(drop),
                || ownership::record(auth, &user),
            )?;
        }
        BoundedServiceAction::UninstallPinned => {
            systemctl(&["stop", &controller, &worker])?;
            let tokens = worker_tokens(&user);
            if tokens["readable"] != true || tokens["outstanding"] != 0 {
                return Err(failure(
                    "preserve installed service until its root-issued tokens are settled",
                ));
            }
            // Keep persistent product state, root code and the ownership receipt for audit.
            for path in ownership::paths(&user) {
                fs::remove_file(path).map_err(|error| failure(error.to_string()))?;
            }
            systemctl(&["daemon-reload"])?;
        }
        BoundedServiceAction::Start => {
            systemctl(&["start", &controller])?;
        }
        BoundedServiceAction::Stop => {
            systemctl(&["stop", &controller, &worker])?;
        }
        BoundedServiceAction::StopController => {
            systemctl(&["stop", &controller])?;
        }
        BoundedServiceAction::Restart => {
            systemctl(&["restart", &controller])?;
        }
        BoundedServiceAction::RestartWorker => {
            systemctl(&["restart", &worker])?;
        }
        BoundedServiceAction::Signal { component, signal } => {
            let unit = unit_name(&user, component)?;
            let signal = match signal {
                ServiceSignal::Term => "--signal=SIGTERM",
                ServiceSignal::Int => "--signal=SIGINT",
                ServiceSignal::Kill => "--signal=SIGKILL",
            };
            systemctl(&["kill", "--kill-whom=main", signal, &unit])?;
        }
        BoundedServiceAction::Query => (),
        BoundedServiceAction::SuspendResume => {
            let before = crate::suspend::read_counters().map_err(failure)?;
            // The service manager executes this one fixed hardware action. The validation
            // daemon keeps its bounded capability set and read-only /etc namespace.
            let output = Command::new("systemd-run")
                .arg(format!(
                    "--unit=stutter-validation-suspend-{}",
                    auth.campaign_id
                ))
                .args([
                    "--wait",
                    "--collect",
                    "--property=Type=exec",
                    "--property=RuntimeMaxSec=90",
                    "--property=TimeoutStopSec=10",
                    "--",
                    "/run/current-system/sw/bin/rtcwake",
                    "-m",
                    "mem",
                    "-s",
                    "30",
                ])
                .env("PATH", ROOT_PATH)
                .output()
                .map_err(|error| failure(error.to_string()))?;
            let after = crate::suspend::read_counters().map_err(failure)?;
            match crate::suspend::classify(before, after, output.status.success()) {
                crate::suspend::Outcome::Verified => {}
                crate::suspend::Outcome::NotEntered => {
                    return Err((
                        ErrorCode::SuspendNotEntered,
                        format!(
                            "the kernel did not enter sleep ({before:?} then {after:?}): {}",
                            crate::suspend::last_failure()
                        ),
                    ));
                }
                crate::suspend::Outcome::Ambiguous(why) => {
                    return Err(failure(format!(
                        "fixed suspend/resume is ambiguous: {why}; {}",
                        crate::suspend::last_failure()
                    )));
                }
            }
            action_evidence = json!({"suspend_success_before":before.success,"suspend_success_after":after.success,"suspend_fail_before":before.fail,"suspend_fail_after":after.fail,"rtc_wake_seconds":30});
        }
        BoundedServiceAction::PrepareFixture {
            source_cpu,
            destination_cpu,
            operations,
        } => {
            fixture::prepare(auth, &user, source_cpu, destination_cpu, operations)?;
        }
        BoundedServiceAction::AttachFixture {
            pid,
            starttime_ticks,
        } => {
            fixture::attach(auth, &user, pid, starttime_ticks)?;
        }
    }
    let properties = "--property=ActiveState,SubState,MainPID,User,NoNewPrivileges,AmbientCapabilities,CapabilityBoundingSet,FragmentPath,ExecStart,ExecMainStartTimestampMonotonic,ExecMainStatus,ExecMainCode,Result,NRestarts,ControlGroup";
    let controller_state = systemctl(&["show", properties, &controller])?;
    let worker_state = systemctl(&["show", properties, &worker])?;
    let socket = Path::new("/run").join(format!("stutter-worker-{user}/worker.sock"));
    let socket_metadata = fs::symlink_metadata(&socket).ok().map(|metadata| {
        use std::os::unix::fs::FileTypeExt;
        json!({"uid": metadata.uid(), "mode": metadata.mode() & 0o777, "is_socket": metadata.file_type().is_socket()})
    });
    let tokens = worker_tokens(&user);
    let ownership_verified = ownership::verify(auth, &user).is_ok();
    let pinned = ownership_verified.then(|| ownership::binary(auth));
    Ok(
        json!({"controller_unit": controller, "worker_unit": worker, "action_evidence":action_evidence, "ownership_verified":ownership_verified,
        "controller_process": process_snapshot(&controller_state, pinned.as_deref(), &auth.stutter_sha256), "worker_process": process_snapshot(&worker_state, pinned.as_deref(), &auth.stutter_sha256),
        "controller": controller_state, "worker": worker_state, "socket": socket_metadata,
        "worker_tokens": tokens, "boot_id": stutter_core::boot::current_boot_id().map_err(|error| failure(error.to_string()))?}),
    )
}

fn worker_tokens(user: &str) -> Value {
    let ledger = Path::new("/var/lib/stutter").join(format!("worker-{user}/issued-tokens.json"));
    let mut summary = match fs::read(&ledger) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Array(entries)) => {
                // A token is told apart from every later one by its plan's creation time.
                let ids = |settled: bool| -> Vec<&str> {
                    entries
                        .iter()
                        .filter(|entry| (entry["restored"] == true) == settled)
                        .filter_map(|entry| entry["plan"]["created_unix_nanos"].as_str())
                        .collect()
                };
                json!({"readable": true,
                    "outstanding": entries.iter().filter(|entry| entry["restored"] != true).count(),
                    "outstanding_ids": ids(false), "settled_ids": ids(true)})
            }
            _ => json!({"readable": false, "error": "worker ledger is malformed"}),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            json!({"readable": true, "outstanding": 0})
        }
        Err(error) => json!({"readable": false, "error": error.to_string()}),
    };
    let audit = ledger.with_file_name("token-recovery-audit.jsonl");
    summary["recovery_audit"] = match fs::read_to_string(audit) {
        Ok(text) => {
            let entries = text
                .lines()
                .map(serde_json::from_str::<Value>)
                .collect::<Result<Vec<_>, _>>();
            match entries {
                Ok(entries) => {
                    json!({"readable":true,"completed":entries.iter().filter(|entry| entry["success"] == true).count(),
                        "refused":entries.iter().filter(|entry| entry["success"] == false).count(),
                        "dispositions":disposition_totals(&entries)})
                }
                Err(_) => json!({"readable":false,"error":"malformed root token recovery audit"}),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            json!({"readable":true,"completed":0})
        }
        Err(error) => json!({"readable":false,"error":error.to_string()}),
    };
    summary
}

fn process_snapshot(properties: &str, pinned: Option<&Path>, expected_sha256: &str) -> Value {
    let pid = properties
        .lines()
        .find_map(|line| line.strip_prefix("MainPID="))
        .and_then(|pid| pid.parse::<u32>().ok())
        .filter(|pid| *pid > 0);
    let Some(pid) = pid else {
        return Value::Null;
    };
    let proc = Path::new("/proc").join(pid.to_string());
    let ticks = || {
        fs::read_to_string(proc.join("stat")).ok().and_then(|stat| {
            stat.rsplit_once(") ")
                .and_then(|(_, fields)| fields.split_whitespace().nth(19))
                .and_then(|field| field.parse::<u64>().ok())
        })
    };
    let before = ticks();
    let status = fs::read_to_string(proc.join("status")).ok();
    let executable_identity = || {
        fs::metadata(proc.join("exe"))
            .ok()
            .map(|metadata| (metadata.dev(), metadata.ino()))
    };
    let executable_before = executable_identity();
    // The ownership verifier hashed the protected installed file. Match the actual /proc
    // executable to that exact inode, avoiding two more whole-binary hashes per query.
    let pinned_identity = pinned
        .and_then(|path| fs::metadata(path).ok())
        .map(|metadata| (metadata.dev(), metadata.ino()));
    let binary = (executable_before.is_some() && executable_before == pinned_identity)
        .then(|| expected_sha256.to_owned());
    let after = ticks();
    let executable_after = executable_identity();
    let fields: std::collections::BTreeMap<_, _> = status
        .as_deref()
        .unwrap_or("")
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once(':')?;
            ["Uid", "Gid", "CapEff", "CapBnd", "CapAmb", "NoNewPrivs"]
                .contains(&key)
                .then(|| (key.to_owned(), value.trim().to_owned()))
        })
        .collect();
    json!({"pid": pid, "starttime_ticks": before, "consistent": before.is_some() && before == after && executable_before.is_some() && executable_before == executable_after,
        "exe_dev":executable_before.map(|identity| identity.0), "exe_ino":executable_before.map(|identity| identity.1), "binary_sha256": binary, "status": fields})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn the_install_steps_run_in_order_stop_at_the_first_failure_and_roll_back() {
        let dir = std::env::temp_dir().join(format!("stutter-vr-steps-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let receipt = dir.join("receipt");
        let run = |fail_at: &str| {
            std::fs::write(&receipt, b"x").unwrap();
            let calls = std::cell::RefCell::new(Vec::new());
            let step = |name: &'static str| {
                calls.borrow_mut().push(name);
                if name == fail_at {
                    Err(failure(format!("{name} failed")))
                } else {
                    Ok(())
                }
            };
            let result = install_with_rollback(
                std::slice::from_ref(&receipt),
                || step("install"),
                || step("reload"),
                || step("record"),
            );
            (result, calls.into_inner(), receipt.exists())
        };
        let (result, calls, left) = run("none");
        assert!(result.is_ok() && left);
        assert_eq!(calls, ["install", "reload", "record"]);
        let (result, calls, left) = run("install");
        assert!(result.unwrap_err().1.contains("install failed"));
        assert_eq!(
            calls,
            ["install", "reload"],
            "no reload or record after the install failed, one to undo"
        );
        assert!(!left);
        let (result, calls, left) = run("record");
        assert!(result.unwrap_err().1.contains("record failed"));
        assert_eq!(calls, ["install", "reload", "record", "reload"]);
        assert!(!left);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_install_removes_its_receipt_reloads_once_and_reports_the_original_cause() {
        let dir = std::env::temp_dir().join(format!("stutter-vr-undo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let receipt = dir.join("receipt");
        std::fs::write(&receipt, b"x").unwrap();
        let absent = dir.join("never-written");
        let reloads = std::cell::Cell::new(0);
        let cause = failure("unit publish failed");
        let error = undo_failed_install(&[receipt.clone(), absent], cause.clone(), || {
            reloads.set(reloads.get() + 1);
            Ok(())
        });
        assert_eq!(error, cause);
        assert!(!receipt.exists());
        assert_eq!(reloads.get(), 1);

        // A failed reload is reported with the original cause.
        let error = undo_failed_install(&[], cause.clone(), || Err(failure("reload refused")));
        assert!(error.1.contains("unit publish failed") && error.1.contains("reload refused"));

        // A path that cannot be removed stops the undo before any reload.
        let stuck = dir.join("stuck");
        std::fs::create_dir_all(stuck.join("inside")).unwrap();
        let error = undo_failed_install(std::slice::from_ref(&stuck), cause, || {
            reloads.set(reloads.get() + 1);
            Ok(())
        });
        assert!(error.1.contains("could not be removed"), "{error:?}");
        assert_eq!(reloads.get(), 1, "a reload ran after a removal failed");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_source_must_be_a_regular_file_within_the_bound() {
        let dir = std::env::temp_dir().join(format!("stutter-vr-src-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ok");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(read_regular_bounded(&file).unwrap(), b"abc");
        assert!(
            read_regular_bounded(&dir).is_err(),
            "a directory is not a source"
        );
        assert!(
            read_regular_bounded(Path::new("/dev/zero")).is_err(),
            "a device is not a source"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn service_targets_come_only_from_the_authorized_non_root_account() {
        let passwd = "root:x:0:0::/root:/bin/sh\ndesktop:x:1000:100::/home/desktop:/bin/sh\n";
        assert_eq!(account_name(passwd, 1000, 100).unwrap(), "desktop");
        assert!(account_name(passwd, 0, 0).is_err());
        assert!(account_name(passwd, 1000, 101).is_err());
        assert_eq!(
            unit_name("desktop", ServiceComponent::Controller).unwrap(),
            "stutter-autotune-bounded@desktop.service"
        );
        assert!(unit_name("../other", ServiceComponent::Worker).is_err());
        assert!(
            serde_json::from_str::<BoundedServiceAction>(
                r#"{"signal":{"component":"controller","signal":"kill","unit":"sshd.service"}}"#
            )
            .is_err()
        );
    }
}

/// Totals of the per-task rollback dispositions the root worker wrote into its audit
/// (`disposition='restored=7 superseded_externally=1 ...'`), over successful and refused entries.
fn disposition_totals(entries: &[Value]) -> Value {
    let mut totals = std::collections::BTreeMap::<String, u64>::new();
    for entry in entries {
        let Some(message) = entry["message"].as_str() else {
            continue;
        };
        let Some(start) = message.find("disposition='") else {
            continue;
        };
        let rest = &message[start + "disposition='".len()..];
        for pair in rest.split('\'').next().unwrap_or("").split_whitespace() {
            if let Some((key, value)) = pair.split_once('=')
                && let Ok(value) = value.parse::<u64>()
            {
                *totals.entry(key.to_owned()).or_default() += value;
            }
        }
    }
    json!(totals)
}

#[cfg(test)]
mod disposition_tests {
    use super::*;

    #[test]
    fn disposition_totals_sum_across_entries() {
        let entries = vec![
            json!({"message":"worker-issued token settled digest=a disposition='restored=7 superseded_externally=1 unresolved=0'"}),
            json!({"message":"worker-issued token left unresolved digest=b disposition='restored=0 superseded_externally=2 unresolved=3'"}),
            json!({"message":"worker-issued token voided digest=c"}),
        ];
        let totals = disposition_totals(&entries);
        assert_eq!(totals["restored"], 7);
        assert_eq!(totals["superseded_externally"], 3);
        assert_eq!(totals["unresolved"], 3);
    }
}

#[cfg(test)]
mod snapshot_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn a_source_that_differs_from_the_authorized_digest_is_never_snapshotted() {
        let dir = std::env::temp_dir().join(format!("snapshot-source-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("xtask");
        fs::write(&source, b"authorized bytes").unwrap();
        let digest = sha256_hex(b"authorized bytes");
        assert_eq!(
            read_authorized(&source, &digest, "xtask").unwrap(),
            b"authorized bytes"
        );
        // The user swaps the file after authorization: the snapshot is refused outright.
        fs::write(&source, b"swapped bytes").unwrap();
        assert!(read_authorized(&source, &digest, "xtask").is_err());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn source_replacement_after_verification_cannot_change_published_snapshot_bytes() {
        let dir = std::env::temp_dir().join(format!("snapshot-write-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source = dir.join("source");
        fs::write(&source, b"hashed bytes").unwrap();
        let bytes = read_authorized(&source, &sha256_hex(b"hashed bytes"), "x").unwrap();
        // Change the writable source in the gap between hashing and publication.
        fs::write(&source, b"replacement").unwrap();
        let snapshot = write_protected(&dir, "xtask", &bytes).unwrap();
        assert_eq!(fs::read(&snapshot).unwrap(), b"hashed bytes");
        assert_eq!(
            fs::metadata(&snapshot).unwrap().permissions().mode() & 0o777,
            0o555
        );
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn failed_snapshot_publication_preserves_unrelated_destination_and_temp_state() {
        let dir = std::env::temp_dir().join(format!("snapshot-failure-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("xtask");
        fs::create_dir(&destination).unwrap();
        fs::write(destination.join("keep"), b"unrelated").unwrap();

        assert!(write_protected(&dir, "xtask", b"verified bytes").is_err());

        assert_eq!(fs::read(destination.join("keep")).unwrap(), b"unrelated");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).ok();
    }
}
