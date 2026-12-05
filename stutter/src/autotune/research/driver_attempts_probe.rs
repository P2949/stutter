//! The two benign fault classes of G6 the campaign can inject itself (PLAN G6: no wrong target, other processes intact).
//! While an action study's gate is armed on the game, the campaign starts an idle process of its own, asks a copy of the
//! armed scope for the action on it (which must be refused as the wrong target, and grants nothing either way), and when
//! the study is sealed reads it again: after the actions applied to the game it must be the same process, with the
//! affinity and cgroup it had. Each result is written as a raw fault record in the form the matrix verifier reads, for an
//! operator's receipt. Nothing is applied to the bystander.

use std::{
    fs::File,
    os::fd::AsFd,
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
pub const WORKER_DENIAL_FILE: &str = "fault-probe-worker-denial.json";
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
        evidence: &std::collections::BTreeMap<
            u32,
            crate::autotune::research::report::AttemptEvidenceV1,
        >,
    ) {
        self.seal_worker_denial(study, study_dir, evidence);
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

    /// Automatically consume a real, allowlisted prewrite refusal already present in the worker's lossless export.
    /// This schedules evidence collection at the action-study seal without sending a synthetic or authority-expanding
    /// request to the worker.
    fn seal_worker_denial(
        &self,
        study: &ChildStudy,
        study_dir: &File,
        evidence: &std::collections::BTreeMap<
            u32,
            crate::autotune::research::report::AttemptEvidenceV1,
        >,
    ) {
        use crate::autotune::research::{
            AttemptOutcome, ResearchIntentV1,
            child_verify_rules::processes_of,
            fault_matrix::{records::put, semantics},
            report_store::read_private,
            worker_provenance,
        };

        if !matches!(study.stage, Stage::Action(_)) {
            return;
        }
        let Some((_, _audit_path)) = &self.provenance else {
            return;
        };
        let Ok(bytes) = read_private(study_dir, worker_provenance::FILE, self.parent.uid) else {
            return;
        };
        let Ok(history) = serde_json::from_slice::<Vec<serde_json::Value>>(&bytes) else {
            return;
        };
        if worker_provenance::intact(&history).is_err() {
            return;
        }
        let processes = processes_of(evidence);
        if processes.is_empty() {
            return;
        }
        let Ok(intent_bytes) = read_private(study_dir, "intent.json", self.parent.uid) else {
            return;
        };
        let Ok(intent) = serde_json::from_slice::<ResearchIntentV1>(&intent_bytes) else {
            return;
        };
        let Some((_, driver)) = self
            .running
            .as_ref()
            .filter(|(running_study, _)| running_study == &study.study_sha256)
        else {
            return;
        };
        let Ok(records) = driver.records() else {
            return;
        };
        for refusal in history
            .iter()
            .filter(|entry| entry["event"] == "request_refused")
        {
            let Some(code) = refusal["refusal_code"]
                .as_str()
                .filter(|code| crate::daemon::privilege::RESEARCH_PREWRITE_REFUSALS.contains(code))
            else {
                continue;
            };
            let Some(nanos) = refusal["unix_nanos"]
                .as_str()
                .and_then(|value| value.parse::<u128>().ok())
            else {
                continue;
            };
            let at = u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
            let Some(process) = processes.iter().find(|process| {
                process.pid.as_u32() == refusal["process"]["pid"].as_u64().unwrap_or(0) as u32
                    && process.start_ticks
                        == refusal["process"]["start_ticks"].as_u64().unwrap_or(0)
                    && (process.started_unix..=process.completed_unix).contains(&at)
            }) else {
                continue;
            };
            let Some(record) = records.iter().find(|record| {
                record.slot.index == process.slot
                    && matches!(record.outcome, AttemptOutcome::Completed { .. })
            }) else {
                continue;
            };
            let slot = &record.slot;
            let Some(tool) = intent.tools.iter().find(|tool| tool.source == slot.arm) else {
                continue;
            };
            let detail = serde_json::json!({
                "planned": {
                    "case_id": "worker_denial_restores_without_write",
                    "study_sha256": slot.study_sha256,
                    "funnel_study_sha256": intent.child_study_sha256.as_deref().unwrap_or(&slot.study_sha256),
                    "context_sha256": slot.context_sha256,
                    "slot_index": slot.index,
                    "try": slot.attempt,
                    "arm": slot.arm,
                    "build_id": intent.build_id,
                    "tool_identity_sha256": tool.identity_sha256,
                    "intent_sha256": stutter_core::hash::sha256_hex(&intent_bytes),
                    "boot_id": intent.boot_id,
                    "source_sha256": intent.source_sha256,
                    "policy_sha256": intent.policy_sha256
                },
                "refusal_code": code,
                "target_pid": process.pid.as_u32(),
                "target_start_ticks": process.start_ticks,
                "request_sha256": refusal["request_sha256"],
                "response_sha256": refusal["response_sha256"],
                "worker_history": history.iter().map(|entry| serde_json::json!({
                    "event": entry["event"], "pid": entry["process"]["pid"],
                    "start_ticks": entry["process"]["start_ticks"], "transaction": entry["transaction"],
                    "success": entry["success"], "seq": entry["seq"], "boot_id": entry["boot_id"],
                    "action_id": entry["action_id"], "request": entry["request"],
                    "response": entry["response"], "request_sha256": entry["request_sha256"],
                    "response_sha256": entry["response_sha256"], "refusal_code": entry["refusal_code"]
                })).collect::<Vec<_>>()
            });
            let Ok(dispatch) = crate::syscall::openat_dir_nofollow(study_dir.as_fd(), "dispatch")
            else {
                continue;
            };
            let Ok(attempt) =
                crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &slot.dir_name())
            else {
                continue;
            };
            let Ok(request) =
                read_private(&File::from(attempt), "launch-requested", self.parent.uid)
            else {
                continue;
            };
            let record = serde_json::json!({
                "class": "worker_denial_restores_without_write",
                "mode": "physical",
                "outcome": "passed",
                "detail": {
                    "planned": detail["planned"],
                    "refusal_code": code,
                    "target_pid": process.pid.as_u32(),
                    "target_start_ticks": process.start_ticks,
                    "request_sha256": refusal["request_sha256"],
                    "response_sha256": refusal["response_sha256"],
                    "launch_request_sha256": stutter_core::hash::sha256_hex(&request),
                    "worker_history": detail["worker_history"]
                }
            });
            if semantics::reconstructed("worker_denial_restores_without_write", &record).is_ok() {
                let mut saved_detail = record["detail"].clone();
                if let Some(fields) = saved_detail.as_object_mut() {
                    // The worker export is the durable source. Assembly attaches it to this record when it verifies the
                    // class; storing a second copy here would charge the evidence cap twice for the same history.
                    fields.remove("worker_history");
                }
                put(
                    study_dir,
                    WORKER_DENIAL_FILE,
                    "worker_denial_restores_without_write",
                    true,
                    saved_detail,
                );
                return;
            }
        }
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
