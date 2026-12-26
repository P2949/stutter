//! The installed units under test (Audit 37 section 2): declared by the host, as the intended accounts and capabilities,
//! and executing the pinned immutable build. The configured `ExecStart` executable and the executable the main process is
//! actually running are separate witnesses; both are checked, the latter bound to the process's exact start time and read
//! through the same `sudo -n` the smoke already uses for the root ledger (no new privilege).
use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, ensure};

use super::Check;

/// `key=value` lines of `systemctl show`.
pub(super) fn parse_show(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The binary a unit executes, from the `ExecStart` property (`{ path=/x ; argv[]=... }`).
pub(super) fn exec_start_path(property: &str) -> Option<String> {
    let rest = property.split("path=").nth(1)?;
    let path = rest.split(" ;").next()?.trim();
    (!path.is_empty()).then(|| path.to_owned())
}

/// A field of `/proc/<pid>/status`, as written.
pub(super) fn status_field(status: &str, name: &str) -> Option<String> {
    status
        .lines()
        .find_map(|line| line.strip_prefix(&format!("{name}:")))
        .map(|value| value.trim().to_owned())
}

/// The executable and every directory above it belong to root and nobody else can write them,
/// so no writable path can ever become root code.
pub(super) fn immutable_chain(path: &Path) -> anyhow::Result<()> {
    for ancestor in path.ancestors() {
        let metadata =
            fs::metadata(ancestor).with_context(|| format!("inspect {}", ancestor.display()))?;
        // Nobody else may write the entry. A directory may be group-writable only when it is
        // sticky, which is how the Nix store lets builders add entries without being able to
        // alter or replace an existing one.
        let mode = metadata.mode();
        let group_write_is_sticky = mode & 0o020 == 0 || mode & 0o1000 != 0;
        ensure!(
            metadata.uid() == 0 && mode & 0o002 == 0 && group_write_is_sticky,
            "{} is not root-owned and protected",
            ancestor.display()
        );
    }
    Ok(())
}

pub(super) fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let output = Command::new("sha256sum").arg("--").arg(path).output()?;
    ensure!(output.status.success(), "sha256sum failed");
    Ok(String::from_utf8(output.stdout)?
        .split_whitespace()
        .next()
        .context("no digest")?
        .to_owned())
}

pub(super) fn run_text(program: &str, args: &[&str]) -> anyhow::Result<String> {
    let output = Command::new(program).args(args).output()?;
    ensure!(
        output.status.success(),
        "{program} {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

pub(super) fn unit_properties(unit: &str) -> anyhow::Result<BTreeMap<String, String>> {
    Ok(parse_show(&run_text(
        "systemctl",
        &[
            "show",
            "--property=ActiveState,SubState,MainPID,User,FragmentPath,ExecStart,NRestarts",
            unit,
        ],
    )?))
}

/// The unit's state checks: running, declared by the host (not transient), executing the pinned
/// immutable binary, as the intended account, with exactly the intended capabilities.
pub(super) fn unit_checks(
    label: &str,
    properties: &BTreeMap<String, String>,
    expected_sha256: &str,
    expected_user: &str,
    expected_caps: &str,
    expected_uid: u32,
    require_no_new_privs: bool,
) -> Vec<Check> {
    let get = |key: &str| properties.get(key).map_or("", String::as_str);
    let mut checks = vec![Check::new(
        &format!("{label}_running"),
        get("ActiveState") == "active" && get("SubState") == "running",
        format!("{} / {}", get("ActiveState"), get("SubState")),
    )];
    let fragment = get("FragmentPath");
    checks.push(Check::new(
        &format!("{label}_declared_by_the_host"),
        fragment.starts_with("/etc/systemd/system/") || fragment.starts_with("/nix/store/"),
        fragment.to_owned(),
    ));
    let user = if get("User").is_empty() {
        "root"
    } else {
        get("User")
    };
    checks.push(Check::new(
        &format!("{label}_account"),
        user == expected_user,
        format!("runs as {user}, expected {expected_user}"),
    ));
    match exec_start_path(get("ExecStart")) {
        Some(binary) => {
            let path = PathBuf::from(&binary);
            let chain = immutable_chain(&path);
            checks.push(Check::new(
                &format!("{label}_binary_is_immutable"),
                binary.starts_with("/nix/store/") && chain.is_ok(),
                match &chain {
                    Ok(()) => binary.clone(),
                    Err(error) => format!("{binary}: {error:#}"),
                },
            ));
            let digest = sha256_file(&path).unwrap_or_default();
            checks.push(Check::new(
                &format!("{label}_binary_is_the_pinned_build"),
                digest == expected_sha256,
                format!("{digest} (expected {expected_sha256})"),
            ));
        }
        None => checks.push(Check::new(
            &format!("{label}_binary_is_immutable"),
            false,
            "the unit has no ExecStart path",
        )),
    }
    let pid = get("MainPID");
    checks.push(running_executable_check(
        label,
        expected_sha256,
        exec_start_path(get("ExecStart")).as_deref(),
        pid.parse().ok().filter(|pid| *pid != 0),
    ));
    match fs::read_to_string(format!("/proc/{pid}/status")) {
        Ok(status) => {
            let uid = status_field(&status, "Uid")
                .and_then(|value| value.split_whitespace().next().map(str::to_owned));
            checks.push(Check::new(
                &format!("{label}_process_identity"),
                uid.as_deref() == Some(&expected_uid.to_string()),
                format!("real uid {uid:?}, expected {expected_uid}"),
            ));
            let caps = status_field(&status, "CapEff").unwrap_or_default();
            checks.push(Check::new(
                &format!("{label}_capabilities"),
                caps == expected_caps,
                format!("CapEff {caps}, expected {expected_caps}"),
            ));
            if require_no_new_privs {
                let flag = status_field(&status, "NoNewPrivs").unwrap_or_default();
                checks.push(Check::new(
                    &format!("{label}_no_new_privileges"),
                    flag == "1",
                    format!("NoNewPrivs {flag}"),
                ));
            }
        }
        Err(error) => checks.push(Check::new(
            &format!("{label}_process_identity"),
            false,
            format!("/proc/{pid}/status: {error}"),
        )),
    }
    checks
}

/// What was read of a main process's running executable: its start time before and after the read, the executable
/// link and the digest of the executable it maps.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct RunningExecutable {
    pub ticks_before: Option<u64>,
    pub link: Option<String>,
    pub digest: Option<String>,
    pub ticks_after: Option<u64>,
}

/// The verdict on a running executable: the same process throughout (start time read before and after), running the
/// configured immutable path, whose mapped executable hashes to the pinned build.
pub(super) fn running_executable_verdict(
    label: &str,
    expected_sha256: &str,
    exec_path: Option<&str>,
    pid: Option<u32>,
    read: &RunningExecutable,
) -> Check {
    let name = format!("{label}_running_executable_is_the_pinned_build");
    let Some(pid) = pid else {
        return Check::new(&name, false, "the unit names no main process");
    };
    let same_process = read.ticks_before.is_some() && read.ticks_before == read.ticks_after;
    let configured = exec_path.is_some() && read.link.as_deref() == exec_path;
    let pinned = read.digest.as_deref() == Some(expected_sha256);
    Check::new(
        &name,
        same_process && configured && pinned,
        format!(
            "pid {pid} started at {:?} (after the read: {:?}) runs {:?} (configured {exec_path:?}) with SHA-256 {:?} (expected {expected_sha256})",
            read.ticks_before, read.ticks_after, read.link, read.digest
        ),
    )
}

/// Reads the executable a main process is running, as root through `sudo -n` (the service processes are not readable
/// by the invoking user), bracketed by its start time.
fn read_running_executable(pid: u32) -> RunningExecutable {
    let ticks = || {
        stutter::api::telemetry::live_process(Path::new("/proc"), pid).map(|live| live.start_ticks)
    };
    let exe = format!("/proc/{pid}/exe");
    let ticks_before = ticks();
    let link = run_text("sudo", &["-n", "readlink", "--", &exe])
        .ok()
        .map(|text| text.trim().to_owned());
    let digest = run_text("sudo", &["-n", "sha256sum", "--", &exe])
        .ok()
        .and_then(|text| text.split_whitespace().next().map(str::to_owned));
    RunningExecutable {
        ticks_before,
        link,
        digest,
        ticks_after: ticks(),
    }
}

/// The running executable check of a unit's main process.
pub(super) fn running_executable_check(
    label: &str,
    expected_sha256: &str,
    exec_path: Option<&str>,
    pid: Option<u32>,
) -> Check {
    let read = pid.map(read_running_executable).unwrap_or_default();
    running_executable_verdict(label, expected_sha256, exec_path, pid, &read)
}

/// Re-attests both units after the run's restarts: each new main process must again run the pinned build.
pub(super) fn reattest_after_restarts(units: &[(&str, &str)], expected_sha256: &str) -> Vec<Check> {
    units
        .iter()
        .map(|(label, unit)| match unit_properties(unit) {
            Ok(properties) => {
                let get = |key: &str| properties.get(key).map_or("", String::as_str);
                running_executable_check(
                    &format!("{label}_after_restarts"),
                    expected_sha256,
                    exec_start_path(get("ExecStart")).as_deref(),
                    get("MainPID").parse().ok().filter(|pid| *pid != 0),
                )
            }
            Err(error) => Check::new(
                &format!("{label}_after_restarts_running_executable_is_the_pinned_build"),
                false,
                format!("{error:#}"),
            ),
        })
        .collect()
}

/// The research tool Steam has registered for `home`, when it has one, must launch the build under test. A link left
/// pointing at an earlier deployment's tool starts that older build for every dispatched game.
pub(super) fn steam_registration_check(home: &Path, expected_sha256: &str) -> Check {
    const NAME: &str = "steam_registered_dispatcher_runs_the_pinned_build";
    let tool = home.join(".local/share/Steam/compatibilitytools.d/stutter-research-dispatcher");
    match std::fs::symlink_metadata(&tool) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Check::new(
                NAME,
                true,
                "no research dispatcher is registered with Steam",
            );
        }
        Err(error) => return Check::new(NAME, false, format!("{}: {error}", tool.display())),
        Ok(_) => {}
    }
    let launched = std::fs::read_to_string(tool.join("proton"))
        .context("the registered tool's proton script cannot be read")
        .and_then(|script| {
            script
                .lines()
                .find_map(|line| line.strip_prefix("exec ")?.split_whitespace().next())
                .map(PathBuf::from)
                .context("the registered tool's proton script runs nothing")
        })
        .and_then(|binary| Ok((sha256_file(&binary)?, binary)));
    match launched {
        Ok((digest, binary)) => Check::new(
            NAME,
            digest == expected_sha256,
            format!(
                "Steam's tool runs {} with SHA-256 {digest} (expected {expected_sha256})",
                binary.display()
            ),
        ),
        Err(error) => Check::new(NAME, false, format!("{error:#}")),
    }
}

#[cfg(test)]
mod registration_tests {
    use super::*;

    #[test]
    fn a_registered_tool_that_runs_another_build_fails_the_smoke() {
        let root =
            std::env::temp_dir().join(format!("stutter-registration-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let absent = steam_registration_check(&root, "aa");
        assert!(absent.passed, "{}", absent.detail);

        let binary = &root.join("stutter");
        std::fs::write(binary.as_path(), b"build").unwrap();
        let tool = root.join(".local/share/Steam/compatibilitytools.d/stutter-research-dispatcher");
        std::fs::create_dir_all(&tool).unwrap();
        // Registered, but with nothing that shows what it would start.
        assert!(!steam_registration_check(&root, "aa").passed);
        std::fs::write(
            tool.join("proton"),
            format!(
                "#!/bin/sh\nexec {} research dispatch -- \"$0\"\n",
                binary.display()
            ),
        )
        .unwrap();
        let pinned = sha256_file(binary.as_path()).unwrap();
        assert!(steam_registration_check(&root, &pinned).passed);
        assert!(!steam_registration_check(&root, &"0".repeat(64)).passed);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
