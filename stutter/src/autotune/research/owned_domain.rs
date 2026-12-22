//! The study-prefix ownership domain of one attempt: processes of this user whose own environment
//! names the study compatdata *and* that started after the attempt's launch request. Steam never
//! hands that path to anything but the research dispatcher's Proton, and Wine and the Steam Runtime
//! reaper inherit it, so these processes stay attributable when the dispatcher has exited or the
//! game has not started yet.
//!
//! Observation is strict. An unlistable `/proc` is an error. A study-path process that predates the
//! attempt is *unattributed*: never signalled, and it blocks settlement. A same-user process that
//! started during the attempt but whose environment cannot be read is *unknown*: never signalled,
//! and it blocks settlement. Only positively attributed processes are ever signalled.

use std::{
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant, UNIX_EPOCH},
};

use stutter_core::ids::Pid;

use super::owned_cleanup::{OwnedProcess, terminate_exact_group};

const MAX_ENVIRON: u64 = 1 << 20;
const MAX_PROC_ENTRIES: usize = 65_536;
const CLOCK_TICKS_PER_SECOND: u64 = 100;
/// A process may begin marginally before the request file's timestamp is taken.
const WINDOW_SLACK_SECONDS: u64 = 2;

/// What an enumeration of the domain found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct DomainView {
    /// Study-path processes that started during the attempt: the only ones that may be signalled.
    pub owned: Vec<OwnedProcess>,
    /// Study-path processes that predate the attempt, or same-user processes of the attempt window
    /// whose environment could not be read. Ownership is not provable, so they block settlement.
    pub unattributed: usize,
}

impl DomainView {
    pub fn is_clear(&self) -> bool {
        self.owned.is_empty() && self.unattributed == 0
    }
}

fn stat_fields(proc_root: &Path, pid: u32) -> Option<(u64, bool)> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let after = &stat[stat.rfind(')')? + 1..];
    let mut fields = after.split_whitespace();
    let zombie = fields.next()? == "Z";
    Some((fields.nth(18)?.parse().ok()?, zombie))
}

fn boot_unix_seconds(proc_root: &Path) -> Option<u64> {
    std::fs::read_to_string(proc_root.join("stat"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse().ok())
}

fn hidden_candidate(proc_root: &Path, pid: u32, uid: u32, study_compat_data: &Path) -> bool {
    let dir = proc_root.join(pid.to_string());
    let ours = std::fs::read_to_string(dir.join("status")).is_ok_and(|status| {
        status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|line| line.split_whitespace().next()?.parse().ok())
            == Some(uid)
    });
    let wanted = study_compat_data.as_os_str().as_encoded_bytes();
    // An argument that is the study path or lies under it, alone or as the value of an option.
    let under = |argument: &[u8]| {
        argument
            .strip_prefix(wanted)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
    };
    ours && !wanted.is_empty()
        && std::fs::read(dir.join("cmdline")).is_ok_and(|line| {
            line.split(|&byte| byte == 0)
                .any(|argument| under(argument) || argument.split(|&byte| byte == b'=').any(under))
        })
}

enum Environ {
    Carries,
    Absent,
    Unreadable,
}

fn environ_state(proc_root: &Path, pid: u32, study_compat_data: &Path) -> Environ {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(proc_root.join(pid.to_string()).join("environ")) else {
        return Environ::Unreadable;
    };
    let mut bytes = Vec::new();
    // Read one byte past the cap: an environment that fills it may hold the marker beyond what was
    // captured, so its content is unknown rather than absent.
    if file.take(MAX_ENVIRON + 1).read_to_end(&mut bytes).is_err()
        || bytes.len() as u64 > MAX_ENVIRON
    {
        return Environ::Unreadable;
    }
    let wanted = study_compat_data.as_os_str().as_encoded_bytes();
    let carries = bytes.split(|b| *b == 0).any(|entry| {
        entry
            .strip_prefix(b"STEAM_COMPAT_DATA_PATH=")
            .is_some_and(|value| value == wanted)
    });
    if carries {
        Environ::Carries
    } else {
        Environ::Absent
    }
}

/// Enumerate the domain. `window_start_unix` is when the attempt's launch request was recorded.
pub fn observe_domain(
    proc_root: &Path,
    uid: u32,
    study_compat_data: &Path,
    except_pid: u32,
    window_start_unix: u64,
) -> anyhow::Result<DomainView> {
    let boot = boot_unix_seconds(proc_root)
        .ok_or_else(|| anyhow::anyhow!("the boot time is unreadable; the domain is unknown"))?;
    let entries = std::fs::read_dir(proc_root)
        .map_err(|error| anyhow::anyhow!("/proc is unlistable; the domain is unknown: {error}"))?;
    let mut view = DomainView::default();
    let mut scanned = 0usize;
    for entry in entries {
        let name = entry?.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        scanned += 1;
        anyhow::ensure!(scanned <= MAX_PROC_ENTRIES, "too many processes to scan");
        if pid == except_pid || pid <= 1 {
            continue;
        }
        let dir = proc_root.join(pid.to_string());
        let Ok(meta) = std::fs::metadata(&dir) else {
            continue; // vanished mid-scan
        };
        if meta.uid() != uid {
            // A process of this user that made itself non-dumpable is owned by root in `/proc`:
            // it cannot be attributed, and one naming the study path must not vanish from the count.
            if hidden_candidate(proc_root, pid, uid, study_compat_data) {
                view.unattributed += 1;
            }
            continue;
        }
        let Some((ticks, zombie)) = stat_fields(proc_root, pid) else {
            // A process that cannot be fully inspected is not silently dropped: if it carries the
            // study path it is unattributed and blocks settlement. One that vanished does not.
            if dir.exists()
                && matches!(
                    environ_state(proc_root, pid, study_compat_data),
                    Environ::Carries
                )
            {
                view.unattributed += 1;
            }
            continue;
        };
        if zombie {
            continue;
        }
        let started = boot.saturating_add(ticks / CLOCK_TICKS_PER_SECOND);
        let in_window = started.saturating_add(WINDOW_SLACK_SECONDS) >= window_start_unix;
        match environ_state(proc_root, pid, study_compat_data) {
            Environ::Carries if in_window => view.owned.push(OwnedProcess {
                pid: Pid::new(pid),
                start_ticks: ticks,
            }),
            Environ::Carries => view.unattributed += 1,
            Environ::Unreadable if in_window => view.unattributed += 1,
            Environ::Absent | Environ::Unreadable => {}
        }
    }
    Ok(view)
}

/// Terminate every attributed member under ONE monotonic deadline: SIGTERM to all at once, a shared
/// grace period, then SIGKILL to what remains. Unattributed or unknown processes are never signalled
/// and make the result an error, so settlement stays unverified.
pub fn terminate_domain(
    proc_root: &Path,
    uid: u32,
    study_compat_data: &Path,
    except_pid: u32,
    window_start_unix: u64,
    grace: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + grace + Duration::from_secs(3);
    let mut attempts = 0;
    loop {
        let view = observe_domain(
            proc_root,
            uid,
            study_compat_data,
            except_pid,
            window_start_unix,
        )?;
        if view.owned.is_empty() {
            anyhow::ensure!(
                view.unattributed == 0,
                "{} study-prefix processes cannot be attributed to this attempt",
                view.unattributed
            );
            return Ok(());
        }
        attempts += 1;
        anyhow::ensure!(
            attempts <= 3 && Instant::now() < deadline,
            "{} attributed study-prefix processes remain at the cleanup deadline",
            view.owned.len()
        );
        let remaining = deadline.saturating_duration_since(Instant::now());
        let term_grace = remaining.min(grace);
        let kill_wait = Duration::from_secs(2).min(remaining.saturating_sub(term_grace));
        terminate_exact_group(proc_root, &view.owned, term_grace, kill_wait)?;
    }
}

/// The attempt window: the launch request's recorded time, from the authenticated dispatch dir.
pub fn window_start_unix(dispatch: &std::fs::File) -> anyhow::Result<u64> {
    use std::os::fd::AsRawFd;
    let path = format!("/proc/self/fd/{}/launch-requested", dispatch.as_raw_fd());
    let modified = std::fs::metadata(path)?.modified()?;
    Ok(modified.duration_since(UNIX_EPOCH)?.as_secs())
}

#[cfg(test)]
mod attribution_tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn an_unlistable_proc_is_unknown_not_empty() {
        assert!(
            observe_domain(Path::new("/definitely/not/proc"), 0, Path::new("/x"), 0, 0).is_err()
        );
    }

    #[test]
    fn a_study_path_process_older_than_the_attempt_is_unattributed_and_never_signalled() {
        let uid = crate::syscall::geteuid();
        let study = Path::new("/nonexistent/stutter-test-old/compatdata");
        let mut old = Command::new("sleep")
            .arg("60")
            .env("STEAM_COMPAT_DATA_PATH", study)
            .spawn()
            .unwrap();
        // The attempt window opens an hour from now, so the running process predates it.
        let future = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600;
        let view = observe_domain(Path::new("/proc"), uid, study, 0, future).unwrap();
        assert!(view.owned.is_empty());
        assert_eq!(view.unattributed, 1);
        assert!(
            terminate_domain(
                Path::new("/proc"),
                uid,
                study,
                0,
                future,
                Duration::from_secs(1)
            )
            .is_err()
        );
        assert!(
            old.try_wait().unwrap().is_none(),
            "an unattributed process must not be signalled"
        );
        let _ = old.kill();
        let _ = old.wait();
    }

    #[test]
    fn attributed_members_are_terminated_together_under_one_deadline() {
        let uid = crate::syscall::geteuid();
        // A unique marker prevents a concurrent or leftover fixture process from a prior run from
        // joining this process-level ownership domain.
        let directory = tempfile::tempdir().unwrap();
        let study = directory.path().join("compatdata");
        let spawn = || {
            Command::new("sleep")
                .arg("60")
                .env("STEAM_COMPAT_DATA_PATH", &study)
                .spawn()
                .unwrap()
        };
        // The window opens as the members start. Anything this user started inside it whose environment cannot be read
        // counts as unattributable (rightly), so a wider window fails on whatever the desktop happened to start.
        let window = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut members: Vec<_> = (0..6).map(|_| spawn()).collect();
        // This assertion concerns the six fixture members only. A private /proc view prevents
        // unrelated test-harness processes that happen to start concurrently from becoming
        // unattributable members of the real user's domain during the scan.
        let proc = tempfile::tempdir().unwrap();
        std::fs::copy("/proc/stat", proc.path().join("stat")).unwrap();
        for member in &members {
            std::os::unix::fs::symlink(
                format!("/proc/{}", member.id()),
                proc.path().join(member.id().to_string()),
            )
            .unwrap();
        }
        let begun = Instant::now();
        terminate_domain(proc.path(), uid, &study, 0, window, Duration::from_secs(2)).unwrap();
        assert!(begun.elapsed() < Duration::from_secs(5));
        for member in &mut members {
            assert!(member.wait().is_ok());
        }
    }
}

#[cfg(test)]
mod boundary_tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn an_environment_that_fills_the_read_cap_is_unknown_not_absent() {
        let uid = crate::syscall::geteuid();
        let study = Path::new("/nonexistent/stutter-test-cap/compatdata");
        // The marker sits after more than the capped amount of other environment.
        let filler = "x".repeat(60_000);
        let mut command = Command::new("sleep");
        command.arg("60");
        for index in 0..24 {
            command.env(format!("FILL_{index}"), &filler);
        }
        command.env("STEAM_COMPAT_DATA_PATH", study);
        let mut child = command.spawn().unwrap();
        let window = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(60);
        let view = observe_domain(Path::new("/proc"), uid, study, 0, window).unwrap();
        assert!(
            view.owned.is_empty(),
            "a truncated read must not be claimed as owned"
        );
        assert!(
            view.unattributed >= 1,
            "a truncated environment is unknown and blocks settlement"
        );
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(test)]
mod hidden_process_tests {
    use std::path::Path;

    use super::*;

    /// A non-dumpable process of this user shows as another owner in `/proc`; one naming the study
    /// path in its command line still counts against settlement.
    #[test]
    fn a_process_of_ours_that_hides_itself_is_counted_unattributed() {
        let proc = tempfile::tempdir().unwrap();
        std::fs::write(proc.path().join("stat"), "btime 1000\n").unwrap();
        // The directory belongs to the test user, so any other `uid` stands for the study user
        // whose process the kernel shows under a different owner.
        let user = crate::syscall::geteuid() + 1;
        for (pid, uid, line) in [
            ("100", user, "wine\0/studies/prefix-a/pfx/game.exe\0"),
            ("101", user, "editor\0/elsewhere\0"),
            // A name that merely begins like the study path is another directory.
            ("103", user, "editor\0/studies/prefix-abc/notes\0"),
            ("102", user + 1, "wine\0/studies/prefix-a/pfx/game.exe\0"),
        ] {
            let dir = proc.path().join(pid);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("status"),
                format!("Uid:\t{uid}\t{uid}\t{uid}\t{uid}\n"),
            )
            .unwrap();
            std::fs::write(dir.join("cmdline"), line).unwrap();
        }
        let view = observe_domain(proc.path(), user, Path::new("/studies/prefix-a"), 1, 0).unwrap();
        assert!(view.owned.is_empty());
        assert_eq!(view.unattributed, 1);
    }
}

#[cfg(test)]
mod unreadable_candidate_tests {
    use std::path::Path;

    use super::*;

    fn stat_line(state: &str, ticks: u64) -> String {
        format!("1 (x) {state}{} {ticks}\n", " 0".repeat(18))
    }

    /// A process of this user whose environment cannot be read is unknown inside the attempt window
    /// and ignored outside it; one that cannot even be inspected blocks only if it names the study.
    #[test]
    fn unreadable_candidates_are_counted_only_where_ownership_could_matter() {
        let proc = tempfile::tempdir().unwrap();
        std::fs::write(proc.path().join("stat"), "btime 1000\n").unwrap();
        let uid = crate::syscall::geteuid();
        let study = Path::new("/studies/prefix-a");
        let make = |pid: &str, stat: Option<String>, environ: Option<&[u8]>, unreadable: bool| {
            let dir = proc.path().join(pid);
            std::fs::create_dir(&dir).unwrap();
            if let Some(stat) = stat {
                std::fs::write(dir.join("stat"), stat).unwrap();
            }
            if unreadable {
                // Opens, but reading it is an error.
                std::fs::create_dir(dir.join("environ")).unwrap();
            } else if let Some(environ) = environ {
                std::fs::write(dir.join("environ"), environ).unwrap();
            }
        };
        // Started at boot + 600 s; the window opens at 1500.
        let inside = stat_line("S", 100 * 600);
        let before = stat_line("S", 100);
        let carried = b"A=1\0STEAM_COMPAT_DATA_PATH=/studies/prefix-a\0".as_slice();
        let other = b"STEAM_COMPAT_DATA_PATH=/studies/prefix-b\0".as_slice();
        // Window 1500: start 1600 is inside, start 1001 is long before it.
        make("200", Some(inside.clone()), None, true); // unreadable, inside: unknown
        make("201", Some(before.clone()), None, true); // unreadable, before: ignored
        make("202", Some(inside.clone()), Some(carried), false); // carried, inside: owned
        make("203", Some(before.clone()), Some(carried), false); // carried, before: unattributed
        make("204", Some(inside.clone()), Some(other), false); // another study: ignored
        make("205", Some(stat_line("Z", 100 * 600)), Some(carried), false); // zombie: ignored
        make("206", None, Some(carried), false); // cannot be inspected, names the study
        make("207", None, Some(other), false); // cannot be inspected, does not
        let view = observe_domain(proc.path(), uid, study, 0, 1_500).unwrap();
        assert_eq!(
            view.owned
                .iter()
                .map(|p| p.pid.as_u32())
                .collect::<Vec<_>>(),
            [202]
        );
        // 200 (unknown), 203 (predates), 206 (uninspectable but names the study).
        assert_eq!(view.unattributed, 3);
        assert!(!view.is_clear());
    }
}
