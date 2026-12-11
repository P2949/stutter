use std::{fs::File, os::fd::AsFd};

use super::{
    ResearchIntentV1, action_coverage, child_ledger, child_study, child_verify,
    child_verify::{AttemptProcess, ChildVerification},
    driver_attempts, report,
    report_store::read_private,
    worker_provenance,
};

#[path = "child_verify_evidence.rs"]
mod evidence;
use evidence::frames_in_window;
#[cfg(test)]
use evidence::unsealed_covered;
pub(super) use evidence::{processes_of, settlement_of};

pub(super) fn valid_study_dir_name(name: &str) -> bool {
    name.len() == 16
        && name
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Compare the ledger's claimed consumption with the independently rebuilt child report.
pub(super) fn attempt_count_matches(
    counts: &std::collections::BTreeMap<String, u32>,
    dispositions: &[super::child_ledger::Disposition],
    name: &str,
    report: &serde_json::Value,
) -> anyhow::Result<()> {
    use super::child_study::StudyResult;
    let study = dispositions
        .iter()
        .find(|study| study.study_sha256.starts_with(name))
        .ok_or_else(|| anyhow::anyhow!("child is outside the frozen plan"))?;
    anyhow::ensure!(
        matches!(
            study.result,
            Some(StudyResult::Qualified | StudyResult::Unqualified | StudyResult::Failed)
        ),
        "child has no recorded executed disposition"
    );
    let claimed = counts
        .get(&study.study_sha256)
        .ok_or_else(|| anyhow::anyhow!("child attempt count is absent from the ledger"))?;
    anyhow::ensure!(
        report["attempts_sealed"].as_u64() == Some(u64::from(*claimed)),
        "child attempt count disagrees with its verified journal"
    );
    Ok(())
}

/// Every planned holdout must have its own independently reconstructed replication judgement.
pub(super) fn holdout_replication(
    children: &[super::child_verify::ChildVerification],
    planned: &[super::child_ledger::Disposition],
) -> Option<bool> {
    use super::child_study::{Stage, StudyResult};
    let holdouts: Vec<_> = planned
        .iter()
        .filter(|study| study.stage == Stage::Holdout)
        .collect();
    if holdouts.is_empty() {
        return None;
    }
    let mut replicates = true;
    for study in holdouts {
        if study.result != Some(StudyResult::Qualified) {
            return None;
        }
        let matching: Vec<_> = children
            .iter()
            .filter(|child| study.study_sha256.get(..16) == Some(child.study.as_str()))
            .collect();
        let [child] = matching.as_slice() else {
            return None;
        };
        if !child.reconstruction {
            return None;
        }
        let judgement = child.replication.as_deref()?;
        replicates &= super::replication::Replication::name_supports(judgement);
    }
    Some(replicates)
}

/// Every receipt names the permitted action, the frozen process (start time and owner), its
/// experiment, and shows the same placement before and after: the same cgroup and leader CPUs, the
/// same process identity, and every thread the original saw (that still exists) back where it was.
pub(super) fn receipts_valid(
    receipts: &serde_json::Value,
    action: super::ResearchAction,
    uid: u32,
) -> anyhow::Result<()> {
    let items = receipts
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| anyhow::anyhow!("the receipts are empty"))?;
    for item in items {
        anyhow::ensure!(
            item["action"] == format!("{action:?}"),
            "a receipt names another action"
        );
        let pid = item["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .filter(|pid| *pid > 0)
            .ok_or_else(|| anyhow::anyhow!("a receipt does not identify the frozen process"))?;
        let start_ticks = item["start_ticks"]
            .as_u64()
            .filter(|ticks| *ticks > 0)
            .ok_or_else(|| anyhow::anyhow!("a receipt does not identify the frozen process"))?;
        anyhow::ensure!(
            item["uid"].as_u64() == Some(u64::from(uid)),
            "a receipt does not identify the frozen process"
        );
        anyhow::ensure!(
            item["transaction"]
                .as_str()
                .is_some_and(|id| !id.is_empty()),
            "a receipt names no experiment"
        );
        // The worker transaction's timeline: permitted, then shown applied, then restored, in order; and the root
        // worker held at least one token while the action was applied. A receipt without them is only a summary.
        let time = |key: &str| item[key].as_u64().filter(|value| *value > 0);
        let (Some(permitted), Some(applied), Some(settled)) = (
            time("permitted_unix"),
            time("applied_unix"),
            time("settled_unix"),
        ) else {
            anyhow::bail!("a receipt has no worker-transaction timeline");
        };
        anyhow::ensure!(
            permitted <= applied && applied <= settled,
            "a receipt's timeline is out of order"
        );
        anyhow::ensure!(
            item["peak_tokens"]
                .as_u64()
                .is_some_and(|tokens| tokens >= 1),
            "the root worker held no token while the action was applied"
        );
        let before: super::action_gate::KernelState =
            serde_json::from_value(item["original"].clone())?;
        let applied: super::action_gate::KernelState =
            serde_json::from_value(item["applied"].clone())?;
        let after: super::action_gate::KernelState =
            serde_json::from_value(item["restored"].clone())?;
        let expected_identity = (start_ticks, uid);
        anyhow::ensure!(
            !before.cgroup.is_empty()
                && !before.cpus_allowed.is_empty()
                && before.root_pid == Some(pid)
                && applied.root_pid == Some(pid)
                && after.root_pid == Some(pid)
                && before.cgroup == after.cgroup
                && before.cpus_allowed == after.cpus_allowed
                && applied.identity == Some(expected_identity)
                && before.identity == Some(expected_identity)
                && after.identity == Some(expected_identity)
                && before.processes.contains_key(&pid)
                && applied.processes.contains_key(&pid)
                && after.processes.contains_key(&pid)
                && before
                    .processes
                    .get(&pid)
                    .is_some_and(|state| { state.start_ticks == start_ticks && state.uid == uid })
                && applied
                    .processes
                    .get(&pid)
                    .is_some_and(|state| { state.start_ticks == start_ticks && state.uid == uid })
                && after
                    .processes
                    .get(&pid)
                    .is_some_and(|state| { state.start_ticks == start_ticks && state.uid == uid })
                && !before.tasks.is_empty()
                && before.tasks.contains_key(&pid)
                && applied.tasks.contains_key(&pid)
                && before.tasks.values().all(|cpus| !cpus.is_empty())
                && applied.tasks.values().all(|cpus| !cpus.is_empty())
                && after.tasks.values().all(|cpus| !cpus.is_empty()),
            "a receipt shows a different placement or process after the restore"
        );
        let effect_observed = match action {
            super::ResearchAction::CpuAffinityProfile => {
                applied.cpus_allowed != before.cpus_allowed
                    || before
                        .tasks
                        .iter()
                        .any(|(tid, cpus)| applied.tasks.get(tid).is_some_and(|now| now != cpus))
            }
            super::ResearchAction::CgroupPlacement => {
                applied.cgroup != before.cgroup
                    || before.processes.iter().any(|(process_id, state)| {
                        applied
                            .processes
                            .get(process_id)
                            .is_some_and(|now| now.cgroup != state.cgroup)
                    })
            }
        };
        anyhow::ensure!(effect_observed, "a no-op is not a treatment receipt");
        anyhow::ensure!(
            after.restored_to(&before),
            "a process or thread placement was not restored"
        );
        // A thread missing afterwards is a difference unless the receipt names it as exited: the post-restore
        // listing was complete and read from the same process identity (checked above), so a thread absent
        // from it and named here is a witnessed exit. An unnamed absence is unknown, never an exit; a named
        // exit that is still listed, that was never seen, or that is the leader itself is a contradiction.
        let exited: std::collections::BTreeSet<u32> = item["exited"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|tid| tid.as_u64().and_then(|tid| u32::try_from(tid).ok()))
                    .collect::<Option<_>>()
            })
            .unwrap_or(Some(Default::default()))
            .ok_or_else(|| anyhow::anyhow!("a receipt's exited threads are malformed"))?;
        anyhow::ensure!(
            exited.iter().all(|tid| {
                before.tasks.contains_key(tid) && !after.tasks.contains_key(tid) && *tid != pid
            }),
            "a receipt names an exit its own listings contradict"
        );
        let exited_processes: std::collections::BTreeSet<u32> = item["exited_processes"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|pid| pid.as_u64().and_then(|pid| u32::try_from(pid).ok()))
                    .collect::<Option<_>>()
            })
            .unwrap_or(Some(Default::default()))
            .ok_or_else(|| anyhow::anyhow!("a receipt's exited processes are malformed"))?;
        anyhow::ensure!(
            exited_processes
                .iter()
                .all(|process_id| before.processes.contains_key(process_id)
                    && !after.processes.contains_key(process_id)
                    && *process_id != pid),
            "a receipt names a process exit its own listings contradict"
        );
        anyhow::ensure!(
            before.processes.keys().all(|process_id| {
                after.processes.contains_key(process_id) || exited_processes.contains(process_id)
            }),
            "a receipt omits a descendant process exit"
        );
        let moved = before
            .tasks
            .iter()
            .any(|(tid, cpus)| match after.tasks.get(tid) {
                Some(now) => now != cpus,
                None => !exited.contains(tid),
            });
        anyhow::ensure!(!moved, "a thread was not restored");
    }
    Ok(())
}

/// A pilot's recorded rule is recomputed from its sealed whole-run results; any difference is refused.
pub(super) fn rule_matches_pilot(
    rules: &std::collections::BTreeMap<String, super::pilot_rule::FrozenConfirmationRule>,
    name: &str,
    studies: std::os::fd::BorrowedFd<'_>,
    uid: u32,
) -> anyhow::Result<()> {
    let Some(recorded) = rules
        .iter()
        .find(|(digest, _)| digest.get(..16) == Some(name))
        .map(|(_, rule)| rule)
    else {
        return Ok(());
    };
    let dir = File::from(crate::syscall::openat_dir_nofollow(studies, name)?);
    let evidence = File::from(crate::syscall::openat_dir_nofollow(
        dir.as_fd(),
        "evidence",
    )?);
    let items = super::report_store::read_evidence(&evidence, uid)?;
    let (tail, runs) = super::metric_plan::run_values(
        items
            .values()
            .filter_map(|item| item.native_completion.as_deref()),
    );
    anyhow::ensure!(
        !runs.is_empty(),
        "the pilot's runs do not support a rule: PilotTooThin"
    );
    let child: ResearchIntentV1 = serde_json::from_slice(&read_private(&dir, "intent.json", uid)?)?;
    let sources: Vec<_> = child.tools.iter().map(|tool| tool.source).collect();
    let recomputed = super::pilot_rule::rule_from_all_pilots(&sources, &runs)
        .map(|rule| {
            let band = super::thermal::band(items.values().map(|item| item.thermal));
            rule.with_tail_metric(tail).with_thermal_band(band)
        })
        .map_err(|code| anyhow::anyhow!("the pilot's runs do not support a rule: {code}"))?;
    anyhow::ensure!(
        recomputed == *recorded,
        "the recorded confirmation rule is not what the pilot's sealed runs freeze"
    );
    Ok(())
}

/// Studies the ledger decided after running them whose directory is absent.
pub(super) fn missing_children(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    present: &[String],
) -> anyhow::Result<Vec<String>> {
    use super::child_study::StudyResult::{Failed, Qualified, Unqualified};
    Ok(
        super::child_ledger::read_dispositions(campaign, uid, parent)?
            .into_iter()
            .filter(|study| matches!(study.result, Some(Qualified | Unqualified | Failed)))
            .map(|study| study.study_sha256[..16].to_owned())
            .filter(|name| !present.contains(name))
            .collect(),
    )
}

/// Studies the ledger decided after running them, whose directory is absent: a subset of valid
/// children must not stand for the whole recorded funnel.
/// A study with no directory stands on the controller's ledger line alone, so "no authorized
/// build was eligible" is decided again from the campaign's own sealed runs and frozen rules.
pub(super) fn unsupported_exclusions(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<Vec<String>> {
    use super::{
        child_study::{Stage, StudyResult},
        funnel_driver::{NoEligibleSource, production_inputs},
    };
    let excluded: Vec<_> = super::child_ledger::read_dispositions(campaign, uid, parent)?
        .into_iter()
        .filter(|study| {
            study.result == Some(StudyResult::Blocked)
                && study.reason == "BlockedNoEligibleSource"
                && !matches!(study.stage, Stage::Init | Stage::Screen)
        })
        .collect();
    if excluded.is_empty() {
        return Ok(Vec::new());
    }
    let rules = super::child_ledger::read_rules(campaign, uid, parent)?;
    let mut select = production_inputs(
        campaign.try_clone()?,
        parent.clone(),
        std::sync::Arc::new(std::sync::Mutex::new(rules)),
    );
    let planned = super::child_study::plan(parent)?;
    Ok(excluded
        .into_iter()
        .filter(|decided| {
            !planned
                .iter()
                .find(|study| study.study_sha256 == decided.study_sha256)
                .is_some_and(|study| {
                    select(study)
                        .is_err_and(|error| error.downcast_ref::<NoEligibleSource>().is_some())
                })
        })
        .map(|study| study.study_sha256[..16].to_owned())
        .collect())
}

/// The builds the child runs are the ones its screen selects: a pure function of the screen's sealed
/// (and reconstructed) results, the campaign's tools and, for a feature, which builds have an
/// environment control for its factor. A merely authorized but wrongly chosen build is refused.
pub(super) fn selection_check(
    rules: &std::collections::BTreeMap<String, super::pilot_rule::FrozenConfirmationRule>,
    dispositions: &[super::child_ledger::Disposition],
    name: &str,
    campaign: &File,
    studies: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<()> {
    use super::child_study::Stage;
    let Some(decided) = dispositions
        .iter()
        .find(|study| study.study_sha256.starts_with(name))
    else {
        return Ok(());
    };
    let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), name)?);
    let child: ResearchIntentV1 = serde_json::from_slice(&read_private(&dir, "intent.json", uid)?)?;
    if !matches!(decided.stage, Stage::Init | Stage::Screen) {
        let planned = super::child_study::plan(parent)?
            .into_iter()
            .find(|study| study.study_sha256 == decided.study_sha256)
            .ok_or_else(|| anyhow::anyhow!("the study is not in the plan"))?;
        let fps = if decided.stage == Stage::Pilot {
            let screen = super::arm_selection::screen_of(parent, &planned)?;
            super::arm_selection::screen_fps(campaign, uid, &screen)?
        } else {
            let pilot = super::arm_selection::pilot_of(parent, &planned)?;
            super::arm_selection::pilot_fps(campaign, uid, &pilot)?
        };
        let rule = planned
            .depends_on
            .iter()
            .find_map(|digest| rules.get(digest))
            .cloned();
        let mut expected =
            super::funnel_driver::inputs_for_study(parent, &planned, &fps, rule)?.arms;
        let mut ran: Vec<_> = child.tools.iter().map(|tool| tool.source).collect();
        expected.sort();
        ran.sort();
        anyhow::ensure!(
            expected == ran,
            "the child does not run the builds its screen selects"
        );
    }
    Ok(())
}

/// The receipts an action child recorded in its study directory, if any.
pub(super) fn action_receipts(studies: &File, name: &str, uid: u32) -> Option<serde_json::Value> {
    study_file(studies, name, uid, "action-receipts.json")
}

/// The journal slots of a child's completed attempts, from its sealed evidence directory.
pub(super) fn completed_attempts(studies: &File, name: &str, uid: u32) -> Vec<u32> {
    let Ok(dir) = crate::syscall::openat_dir_nofollow(studies.as_fd(), name) else {
        return Vec::new();
    };
    let dir = File::from(dir);
    let Ok(evidence) = crate::syscall::openat_dir_nofollow(dir.as_fd(), "evidence") else {
        return Vec::new();
    };
    super::report_store::read_evidence(&File::from(evidence), uid)
        .map(|items| items.into_keys().collect())
        .unwrap_or_default()
}

/// What a study's optional JSON file is: not there, there but unreadable or not JSON, or a document.
pub(super) enum FileState {
    Absent,
    Invalid,
    Present(serde_json::Value),
}

/// As `study_file`, but telling a file that is absent from one that is present and corrupt.
pub(super) fn study_file_state(studies: &File, name: &str, uid: u32, file: &str) -> FileState {
    let Ok(dir) = crate::syscall::openat_dir_nofollow(studies.as_fd(), name) else {
        return FileState::Invalid;
    };
    let dir = File::from(dir);
    match crate::syscall::openat_nofollow(dir.as_fd(), file) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => FileState::Absent,
        Err(_) => FileState::Invalid,
        Ok(_) => read_private(&dir, file, uid)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .map_or(FileState::Invalid, FileState::Present),
    }
}

/// A JSON file a study recorded in its own directory, if present and private.
pub(super) fn study_file(
    studies: &File,
    name: &str,
    uid: u32,
    file: &str,
) -> Option<serde_json::Value> {
    let dir = File::from(crate::syscall::openat_dir_nofollow(studies.as_fd(), name).ok()?);
    serde_json::from_slice(&read_private(&dir, file, uid).ok()?).ok()
}

/// The processes of a child that the resident runtime had to observe. All of them, except in a monitoring study whose own
/// record proves which attempts ran with the monitor stopped: those had nothing to observe them, and nothing else is
/// exempt. The exemption needs a study that was permitted no action and applied none.
pub(super) fn observable(
    studies: &File,
    name: &str,
    uid: u32,
    processes: &[AttemptProcess],
) -> Vec<AttemptProcess> {
    let all = processes.to_vec();
    let Ok(dir) = crate::syscall::openat_dir_nofollow(studies.as_fd(), name).map(File::from) else {
        return all;
    };
    let intent: Option<ResearchIntentV1> = read_private(&dir, "intent.json", uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let Some(intent) = intent else { return all };
    let monitoring = intent.treatment
        == Some(super::TreatmentSpec::Factor(
            super::ResearchFactor::StutterObservation,
        ));
    let acted = !matches!(
        study_file_state(studies, name, uid, "action-receipts.json"),
        FileState::Absent
    );
    if !monitoring || acted {
        return all;
    }
    let completed = processes.iter().map(|process| process.slot).collect();
    match super::monitor_switch::off_slots_in(&dir, uid, &completed, &intent) {
        Some(off) => all
            .into_iter()
            .filter(|process| !off.contains(&process.slot))
            .collect(),
        None => all,
    }
}

/// One child's mandatory resident observation against its completed attempts' processes.
pub(super) fn resident_status(
    studies: &File,
    name: &str,
    uid: u32,
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    let processes = &observable(studies, name, uid, processes);
    match study_file_state(studies, name, uid, super::resident_observation::FILE) {
        FileState::Absent => Err("ResidentObservationNotCollected"),
        FileState::Invalid => Err("ResidentObservationInvalid"),
        FileState::Present(value) => {
            let bytes = serde_json::to_vec(&value).map_err(|_| "ResidentObservationInvalid")?;
            super::resident_observation::verify(&bytes, processes)?;
            // And it is exactly what the attempts' own raw windows counted.
            let windows = crate::syscall::openat_dir_nofollow(studies.as_fd(), name)
                .ok()
                .and_then(|dir| {
                    super::resident_observer::archive::read_array(
                        &File::from(dir),
                        super::resident_observer::WINDOWS_FILE,
                        uid,
                    )
                    .ok()
                });
            match windows {
                Some(windows) => {
                    super::resident_observation::matches_windows(&bytes, &windows, processes)
                }
                None => Err("ResidentObservationNotFromTheWindows"),
            }
        }
    }
}

/// G3's mandatory input over every child: the first reason any measuring child lacks it, or `Ok`. With no
/// measuring child there is nothing observed, which is not a pass.
pub(super) fn resident_summary(children: &[ChildVerification]) -> Result<(), &'static str> {
    let mut any = false;
    for child in children {
        if let Some(status) = child.resident {
            any = true;
            status?;
        }
    }
    if any {
        Ok(())
    } else {
        Err("ResidentObservationNotCollected")
    }
}

/// The telemetry summary of `ChildrenVerification::telemetry_summary`.
pub(super) fn telemetry_summary(children: &[ChildVerification]) -> Option<(u32, u32)> {
    let (mut eligible, mut collected) = (0u32, 0u32);
    for child in children {
        if child.completed_attempts.is_empty() {
            continue;
        }
        // Corrupt receipts are collected evidence that cannot qualify: every completed attempt counts against it.
        if child
            .telemetry_receipts
            .as_ref()
            .is_some_and(|value| !value.is_array())
        {
            collected = collected
                .saturating_add(u32::try_from(child.completed_attempts.len()).unwrap_or(u32::MAX));
            continue;
        }
        let receipts: Vec<&serde_json::Value> = child
            .telemetry_receipts
            .as_ref()
            .and_then(serde_json::Value::as_array)
            .map(|items| items.iter().collect())
            .unwrap_or_default();
        for index in &child.completed_attempts {
            // One-to-one: exactly one receipt names this attempt, and it is eligible and bound
            // to the game. Missing, duplicated or conflicting receipts do not count.
            let mine: Vec<_> = receipts
                .iter()
                .filter(|item| item["attempt"].as_u64() == Some(u64::from(*index)))
                .collect();
            // The receipt must be about the very process the sealed native completion names:
            // matching only the attempt number would let another process's receipt stand in.
            // An attempt with no receipt at all had no direct-frame probe (optional) and counts
            // neither way; one with a receipt must be sound, so a duplicate or bad one is
            // collected but not eligible.
            if !mine.is_empty() {
                collected = collected.saturating_add(1);
            }
            let process = child
                .completed_processes
                .iter()
                .find(|process| process.slot == *index);
            if let [only] = mine.as_slice()
                && only["frame_verdict"] == "Eligible"
                && only["source_bound_to_game"] == true
                && process.is_some_and(|process| {
                    only["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                        && only["start_ticks"].as_u64() == Some(process.start_ticks)
                        && only["uid"].as_u64() == Some(u64::from(process.uid))
                        && frames_in_window(only, process) >= super::quality::MIN_DIRECT_FRAMES
                })
            {
                eligible = eligible.saturating_add(1);
            }
        }
    }
    (collected > 0).then_some((eligible, collected))
}

/// A treatment study is judged by its profile pilot's thresholds, frozen in its intent before it ran.
pub(super) fn treatment_rule_matches(
    rules: &std::collections::BTreeMap<String, super::pilot_rule::FrozenConfirmationRule>,
    decided: &super::child_ledger::Disposition,
    child: &super::ResearchIntentV1,
    parent: &super::ResearchIntentV1,
) -> anyhow::Result<()> {
    if child.treatment.is_none() {
        return Ok(());
    }
    let planned = super::child_study::plan(parent)?
        .into_iter()
        .find(|study| study.study_sha256 == decided.study_sha256)
        .ok_or_else(|| anyhow::anyhow!("the treatment study is not in the plan"))?;
    let pilot = super::arm_selection::pilot_of(parent, &planned)?;
    let frozen = rules
        .get(&pilot.study_sha256)
        .map(|rule| rule.clone().with_thermal_band(None));
    anyhow::ensure!(
        child.confirmation_rule == frozen,
        "the treatment study does not run under its pilot's frozen thresholds"
    );
    Ok(())
}

#[cfg(test)]
mod unsealed_tests {
    use serde_json::json;

    use super::*;
    use crate::autotune::research::evidence_producers::WorkerExport;

    const ACTION: &str = "cpu-affinity-profile:game-main";

    /// The unsealed record of one process, with the worker's own account of it when `lifecycle` says it restored.
    fn named(pid: u32, restored: bool) -> FileState {
        let mut worker = WorkerExport::default();
        worker.push("prepared", "tx", ACTION, (pid, 70), 1_100);
        worker.push("applied", "tx", ACTION, (pid, 70), 1_101);
        if restored {
            worker.push("restored", "tx", ACTION, (pid, 70), 1_104);
        }
        FileState::Present(json!({
            "processes": [{ "pid": pid, "start_ticks": 70 }],
            "worker": worker.records(),
        }))
    }

    #[test]
    fn a_game_acted_on_by_a_failed_attempt_needs_its_own_receipt_and_the_workers_restoration() {
        let receipts = json!([{ "pid": 7, "start_ticks": 70 }]);
        assert!(unsealed_covered(&FileState::Absent, None));
        assert!(unsealed_covered(&named(7, true), Some(&receipts)));
        assert!(!unsealed_covered(&named(8, true), Some(&receipts)));
        assert!(!unsealed_covered(&named(7, true), None));
        assert!(!unsealed_covered(&FileState::Invalid, Some(&receipts)));
        assert!(!unsealed_covered(
            &FileState::Present(json!({})),
            Some(&receipts)
        ));
        // A receipt alone is the gate's account: without the worker showing the restoration it is not covered.
        assert!(!unsealed_covered(&named(7, false), Some(&receipts)));
        let without_worker =
            FileState::Present(json!({ "processes": [{ "pid": 7, "start_ticks": 70 }] }));
        assert!(!unsealed_covered(&without_worker, Some(&receipts)));
    }
}
