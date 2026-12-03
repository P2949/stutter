//! The two benign fault classes of G6 the campaign can inject itself (PLAN G6: no wrong target, other processes intact).
//! While an action study's gate is armed on the game, the campaign starts an idle process of its own, asks a copy of the
//! armed scope for the action on it (which must be refused as the wrong target, and grants nothing either way), and when
//! the study is sealed reads it again: after the actions applied to the game it must be the same process, with the
//! affinity and cgroup it had. Each result is written as a raw fault record in the form the matrix verifier reads, for an
//! operator's receipt. Nothing is applied to the bystander.

use std::{
    fs::File,
    path::Path,
    process::{Child, Command, Stdio},
};

use serde_json::json;

use crate::autotune::research::{
    action_child::ChildTarget,
    child_study::{ChildStudy, Stage},
    driver_attempts::{DriverStudyAttempts, STUDIES_DIR, dir_name, open_dir},
    fault_matrix::{
        records::put,
        semantics::{LIVE_WRONG_TARGET_FENCE, TICKET_FENCE},
    },
};

pub const WRONG_TARGET_FILE: &str = "fault-probe-wrong-target.json";
pub const OTHER_INTACT_FILE: &str = "fault-probe-other-intact.json";
pub const TICKET_REPLAY_FILE: &str = "fault-probe-ticket-replay.json";
/// The longest a bystander lives if nothing stops it.
const BYSTANDER_SECONDS: u64 = 7_200;

/// An idle process of the campaign's own and what the kernel showed of it when the probe began. Dropping it ends it.
pub(super) struct Bystander {
    study: String,
    child: Child,
    target: ChildTarget,
    before: (String, String),
}

impl Drop for Bystander {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The CPUs and cgroup the kernel shows for `pid`.
fn placement_of(pid: u32) -> Option<(String, String)> {
    let line = |file: &str, prefix: &str| {
        std::fs::read_to_string(format!("/proc/{pid}/{file}"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix(prefix).map(|v| v.trim().to_owned()))
    };
    Some((
        line("status", "Cpus_allowed_list:")?,
        line("cgroup", "0::")?,
    ))
}

fn start(command: &mut Command, study: &str) -> Option<Bystander> {
    let mut child = crate::syscall::without_ambient_capabilities(command)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let pid = child.id();
    let identified =
        crate::process_tree::process_starttime_at(Path::new("/proc"), pid).zip(placement_of(pid));
    let Some((start_ticks, before)) = identified else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    Some(Bystander {
        study: study.to_owned(),
        child,
        target: ChildTarget {
            pid: stutter_core::ids::Pid::new(pid),
            start_ticks,
            uid: crate::syscall::geteuid(),
        },
        before,
    })
}

impl DriverStudyAttempts {
    /// Once per action study, after the gate is armed and while nothing is outstanding.
    pub(in crate::autotune::research::driver_attempts) fn tick_probe(
        &mut self,
        study: &ChildStudy,
        now: u64,
    ) {
        let Stage::Action(action) = study.stage else {
            return;
        };
        self.probe_ticket_replay(study, now);
        self.probe_owned_cancellation(study);
        if self
            .pressure
            .bystander
            .as_ref()
            .is_some_and(|probe| probe.study == study.study_sha256)
            || self.armed_for.as_deref() != Some(study.study_sha256.as_str())
        {
            return;
        }
        let Some(gate) = self.gate.clone() else {
            return;
        };
        #[cfg(not(test))]
        let mut command = {
            let Ok(program) = std::env::current_exe() else {
                return;
            };
            let mut command = Command::new(program);
            command
                .args(["research", "load-worker", "--idle", "--seconds"])
                .arg(BYSTANDER_SECONDS.to_string())
                .arg("--parent")
                .arg(std::process::id().to_string());
            command
        };
        #[cfg(test)]
        let mut command = {
            let mut command = Command::new("sleep");
            command.arg(BYSTANDER_SECONDS.to_string());
            command
        };
        let Some(bystander) = start(&mut command, &study.study_sha256) else {
            return;
        };
        let refused = gate
            .lock()
            .ok()
            .and_then(|mut gate| gate.refuses_other_target_live(action, bystander.target, now));
        let Some(refused) = refused else {
            // An action is outstanding: asked again on a later tick, with a new bystander.
            return;
        };
        if let Ok(dir) = open_dir(&self.campaign, STUDIES_DIR)
            .and_then(|studies| open_dir(&studies, dir_name(study)))
        {
            put(
                &dir,
                WRONG_TARGET_FILE,
                "wrong_target_refused",
                refused,
                // The armed scope itself refused it, as the live gate's authorization does.
                json!({ "study": study.study_sha256, "bystander_pid": bystander.target.pid,
                        "bystander_start_ticks": bystander.target.start_ticks, "fence": LIVE_WRONG_TARGET_FENCE,
                        "refusal": "WrongTarget", "target_pid": bystander.target.pid,
                        "target_start_ticks": bystander.target.start_ticks,
                        "target_unchanged": placement_of(bystander.target.pid.as_u32()).as_ref()
                            == Some(&bystander.before) }),
            );
        }
        self.pressure.bystander = Some(bystander);
    }

    /// Once a study, as soon as a launch of it has consumed its ticket: present that very ticket again to the
    /// production consumer, which must refuse it as already used and change nothing.
    fn probe_ticket_replay(&mut self, study: &ChildStudy, now: u64) {
        let Ok(dir) = open_dir(&self.campaign, STUDIES_DIR)
            .and_then(|studies| open_dir(&studies, dir_name(study)))
        else {
            return;
        };
        if crate::syscall::openat_nofollow(std::os::fd::AsFd::as_fd(&dir), TICKET_REPLAY_FILE)
            .is_ok()
        {
            return;
        }
        let Some(attempt) = self.host.attempt_index() else {
            return;
        };
        let Ok(attempt_dir) = open_dir(&dir, "dispatch")
            .and_then(|dispatch| open_dir(&dispatch, &format!("{attempt:04}")))
        else {
            return;
        };
        let Some(replayed) = crate::autotune::research::launch_ticket::replay_consumed(
            &attempt_dir,
            self.parent.uid,
            now,
        ) else {
            return;
        };
        put(
            &dir,
            TICKET_REPLAY_FILE,
            "single_use_ticket_replay_refused",
            replayed.refused_as_used && replayed.entries_unchanged,
            json!({ "study": study.study_sha256, "attempt": attempt, "fence": TICKET_FENCE,
                    "refusal": if replayed.refused_as_used { "AlreadyUsed" } else { "Accepted" },
                    "entries_unchanged": replayed.entries_unchanged }),
        );
    }

    /// At the study's seal: the bystander after whatever was applied to the game. Only a study whose gate actually
    /// applied something says anything about it.
    pub(in crate::autotune::research::driver_attempts) fn seal_probe(
        &self,
        study: &ChildStudy,
        study_dir: &File,
    ) {
        let Some(probe) = self
            .pressure
            .bystander
            .as_ref()
            .filter(|probe| probe.study == study.study_sha256)
        else {
            return;
        };
        let applied = self
            .gate
            .as_ref()
            .and_then(|gate| gate.lock().ok().map(|gate| gate.applied_to().len()))
            .unwrap_or(0);
        if applied == 0 {
            return;
        }
        let pid = probe.target.pid.as_u32();
        let same = crate::process_tree::process_starttime_at(Path::new("/proc"), pid)
            == Some(probe.target.start_ticks);
        let after = placement_of(pid);
        put(
            study_dir,
            OTHER_INTACT_FILE,
            "other_process_intact_after_action",
            same && after.as_ref() == Some(&probe.before),
            json!({ "study": study.study_sha256, "actions_applied": applied,
                    "bystander_pid": probe.target.pid, "bystander_start_ticks": probe.target.start_ticks,
                    "same_process": same,
                    "before": { "cpus_allowed": probe.before.0, "cgroup": probe.before.1 },
                    "after": after.map(|(cpus, cgroup)| json!({ "cpus_allowed": cpus, "cgroup": cgroup })) }),
        );
    }
}

/// A cancellation of a process the campaign owns, asked for and proven settled by the kernel, as unix seconds. It is the
/// campaign's own bounded cancellation: an idle process of its own is asked to end and must be gone, reaped and absent
/// from `/proc`, within the frozen bound. It says nothing about a game's launch, which only a real cancelled launch can.
fn owned_cancellation(command: &mut Command, bound_seconds: u64) -> Option<serde_json::Value> {
    let unix = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|since| since.as_secs())
    };
    let started = std::time::Instant::now();
    let mut owned = start(command, "owned-cancellation")?;
    let pid = owned.target.pid.as_u32();
    let asked_unix = unix()?;
    owned.child.kill().ok()?;
    owned.child.wait().ok()?;
    let gone = loop {
        let present = crate::process_tree::process_starttime_at(Path::new("/proc"), pid);
        if present != Some(owned.target.start_ticks) {
            break true;
        }
        if started.elapsed().as_secs() > bound_seconds {
            break false;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    let settled_unix = unix()?;
    Some(
        json!({ "settled": gone, "asked_unix": asked_unix, "settled_unix": settled_unix,
        "bound_seconds": bound_seconds, "owned": "idle_process",
        "target_pid": pid, "target_start_ticks": owned.target.start_ticks }),
    )
}

impl DriverStudyAttempts {
    /// Once per study: the campaign's own cancellation, timed against the frozen bound.
    pub(in crate::autotune::research::driver_attempts) fn probe_owned_cancellation(
        &self,
        study: &ChildStudy,
    ) {
        let Ok(dir) = open_dir(&self.campaign, STUDIES_DIR)
            .and_then(|studies| open_dir(&studies, dir_name(study)))
        else {
            return;
        };
        if crate::syscall::openat_nofollow(
            std::os::fd::AsFd::as_fd(&dir),
            crate::autotune::research::fault_matrix::records::OWNED_IDLE_CANCELLATION_FILE,
        )
        .is_ok()
        {
            return;
        }
        let bound = crate::autotune::research::fault_matrix::records::CANCEL_BOUND_SECONDS;
        #[cfg(not(test))]
        let mut command = {
            let Ok(program) = std::env::current_exe() else {
                return;
            };
            let mut command = Command::new(program);
            command
                .args([
                    "research",
                    "load-worker",
                    "--idle",
                    "--seconds",
                    "60",
                    "--parent",
                ])
                .arg(std::process::id().to_string());
            command
        };
        #[cfg(test)]
        let mut command = {
            let mut command = Command::new("sleep");
            command.arg("60");
            command
        };
        let Some(mut detail) = owned_cancellation(&mut command, bound) else {
            return;
        };
        detail["study"] = json!(study.study_sha256);
        let passed = detail["settled"] == true;
        put(
            &dir,
            crate::autotune::research::fault_matrix::records::OWNED_IDLE_CANCELLATION_FILE,
            "owned_idle_process_cancellation",
            passed,
            detail,
        );
    }
}
