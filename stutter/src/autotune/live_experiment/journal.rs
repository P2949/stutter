use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MAX_EXPERIMENT_RESTORE_DIRECTORIES: usize = 128;

use super::*;
use crate::autotune::{
    controller_journal::{
        ControllerJournalActionMetadata, ControllerJournalRecord, ControllerJournalState,
        default_controller_journal_path, journal_process_identity, write_controller_journal_record,
    },
    observation::{ActiveConfigSnapshot, AutotuneObservation},
    planning::candidate::CandidateAction,
    system_context::{SystemContextSnapshotInput, collect_system_context},
};

pub(super) fn controller_journal_record_for_live_experiment(
    input: &LiveExperimentManagerInput<'_>,
    experiment: &LiveExperiment,
    observation: &AutotuneObservation,
    state: ControllerJournalState,
    verify_result: &str,
) -> ControllerJournalRecord {
    let action_id = experiment.action_id();
    ControllerJournalRecord::for_phase(
        state,
        experiment.experiment_id.clone(),
        action_id,
        Some(experiment.rollback.clone()),
    )
    .with_metadata(controller_journal_metadata_for_candidate(
        input,
        &experiment.candidate,
        observation,
        Some(experiment.rollback.affected_tasks()),
        verify_result,
    ))
    .with_mode(experiment.mode)
    .with_safety_class(experiment.safety_class.clone())
}
pub(super) fn write_controller_journal_phase_for_live_experiment(
    input: &LiveExperimentManagerInput<'_>,
    experiment: &LiveExperiment,
    observation: &AutotuneObservation,
    state: ControllerJournalState,
    verify_result: &str,
) -> anyhow::Result<()> {
    if input.simulate_action_effects && input.controller_journal_path.is_none() {
        return Ok(());
    }

    let record = controller_journal_record_for_live_experiment(
        input,
        experiment,
        observation,
        state,
        verify_result,
    );
    write_controller_journal_record(&controller_journal_path(input), &record)
}
pub(super) fn controller_journal_metadata_for_candidate(
    input: &LiveExperimentManagerInput<'_>,
    candidate: &CandidateAction,
    observation: &AutotuneObservation,
    affected_tasks: Option<usize>,
    verify_result: &str,
) -> ControllerJournalActionMetadata {
    let pid = observation
        .target_root_pid
        .filter(|pid| *pid != 0)
        .unwrap_or_else(|| candidate.tree_pid());
    let starttime_ticks = (pid != 0)
        .then(|| crate::process_tree::process_starttime_at(Path::new("/proc"), pid))
        .flatten();
    let active_task_count = affected_tasks.or(Some(observation.active_target_count));
    let worker_managed = !input.simulate_action_effects
        && (input.worker_only_mutation
            || (input.mode == crate::daemon::policy::DaemonMode::ApplyMediumRisk
                && candidate.safety_class() > crate::actions::SafetyClass::ReversibleLowRisk));
    let worker_plan_json = worker_managed
        .then(|| {
            let request = crate::daemon::privilege::CandidatePlanRequest::from_candidate(
                candidate.clone(),
                crate::audit::unix_nanos_now(),
            );
            crate::daemon::privilege::PrivilegedWorkerCandidatePlan::from_plan_request(&request)
        })
        .and_then(|plan| serde_json::to_string(&plan).ok());

    ControllerJournalActionMetadata::default()
        .with_candidate(candidate.profile_name().to_owned())
        .with_workload_identity(journal_process_identity(pid, starttime_ticks, None))
        .with_target_identity(journal_process_identity(
            pid,
            starttime_ticks,
            active_task_count,
        ))
        .with_restore_command(input.manual_restore_command)
        .with_verify_result(verify_result)
        .with_mode(input.mode)
        .with_safety_class(candidate.safety_class())
        .with_worker_restore(worker_managed, worker_plan_json)
}
pub(super) fn controller_journal_path(input: &LiveExperimentManagerInput<'_>) -> PathBuf {
    input
        .controller_journal_path
        .clone()
        .unwrap_or_else(default_controller_journal_path)
}

pub(crate) fn reserve_experiment_restore_path(journal_path: &Path) -> anyhow::Result<PathBuf> {
    let parent = journal_path.parent().unwrap_or_else(|| Path::new("."));
    let experiments = parent.join("experiments");
    fs::create_dir_all(&experiments)?;
    prune_settled_experiment_restore_directories(
        &experiments,
        MAX_EXPERIMENT_RESTORE_DIRECTORIES - 1,
    )?;
    let directory = experiments.join(format!(
        "{}-{}",
        crate::audit::unix_nanos_now(),
        std::process::id()
    ));
    // Never merge an experiment into existing manual or experimental state.
    fs::create_dir(&directory)?;
    fs::File::open(&experiments)?.sync_all()?;
    fs::File::open(parent)?.sync_all()?;
    Ok(directory.join("restore.json"))
}

/// Remove the restore file of a transaction that can have nothing left to restore (voided before its first write, or
/// left over from an earlier boot), so that its directory can be pruned. Only a file in a reserved experiment
/// directory is touched.
pub(crate) fn discard_experiment_restore_file(restore_path: &Path) {
    let Some(directory) = restore_path.parent() else {
        return;
    };
    let reserved = directory
        .file_name()
        .and_then(canonical_experiment_directory_timestamp)
        .is_some()
        && directory
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "experiments");
    if !reserved {
        return;
    }
    if let Err(error) = fs::remove_file(restore_path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!(
            "settled restore file {} was not removed: {error}",
            restore_path.display()
        );
        return;
    }
    // Best effort: an empty directory that stays is pruned at a later reservation.
    let _ = fs::remove_dir(directory);
}

fn prune_settled_experiment_restore_directories(
    experiments: &Path,
    maximum_before_reservation: usize,
) -> anyhow::Result<()> {
    let uid = crate::syscall::geteuid();
    let mut owned = Vec::new();
    let mut settled = Vec::new();
    for entry in fs::read_dir(experiments)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(timestamp) = canonical_experiment_directory_timestamp(&entry.file_name()) else {
            continue;
        };
        let metadata = entry.metadata()?;
        if metadata.uid() != uid {
            continue;
        }
        let path = entry.path();
        owned.push((timestamp, path.clone()));
        if fs::read_dir(&path)?.next().is_none() {
            settled.push((timestamp, path));
        }
    }

    owned.sort_by_key(|(timestamp, path)| (*timestamp, path.clone()));
    settled.sort_by_key(|(timestamp, path)| (*timestamp, path.clone()));
    let mut excess = owned.len().saturating_sub(maximum_before_reservation);
    let mut removed = false;
    for (_, path) in settled {
        if excess == 0 {
            break;
        }
        match fs::remove_dir(path) {
            Ok(()) => {
                excess -= 1;
                removed = true;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                excess -= 1;
            }
            Err(error) if error.kind() == std::io::ErrorKind::DirectoryNotEmpty => {}
            Err(error) => return Err(error.into()),
        }
    }
    if removed {
        fs::File::open(experiments)?.sync_all()?;
    }
    anyhow::ensure!(
        excess == 0,
        "too many unsettled experiment restore directories; refusing a new transaction"
    );
    Ok(())
}

fn canonical_experiment_directory_timestamp(name: &std::ffi::OsStr) -> Option<u128> {
    let name = name.to_str()?;
    let (timestamp, pid) = name.split_once('-')?;
    let parsed_timestamp = timestamp.parse::<u128>().ok()?;
    let parsed_pid = pid.parse::<u32>().ok()?;
    if parsed_timestamp.to_string() != timestamp || parsed_pid.to_string() != pid {
        return None;
    }
    (parsed_pid > 0).then_some(parsed_timestamp)
}
pub(super) fn collect_post_rollback_active_config(
    observation: &AutotuneObservation,
) -> Option<ActiveConfigSnapshot> {
    observation.active_config_snapshot.as_ref()?;

    Some(
        collect_system_context(SystemContextSnapshotInput {
            proc_root: Path::new("/proc"),
            sys_root: Path::new("/sys"),
            active_tasks: &observation.active_tasks,
            health: observation.system_health.clone(),
            sampled_at_unix_nanos: crate::audit::unix_nanos_now(),
        })
        .active_config,
    )
}
