use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{
    autotune::observation::AutotuneObservation,
    process::{model::ProcInfo, procfs::read_proc_info_at},
    process_tree::{TaskClass, classify_task_with_context},
};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProtectionDecision {
    Allowed,
    Protected { reason: String },
    RequiresExplicitOptIn { reason: String },
    UnknownDeny { reason: String },
}

impl ProtectionDecision {
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    #[cfg(test)]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allowed => None,
            Self::Protected { reason }
            | Self::RequiresExplicitOptIn { reason }
            | Self::UnknownDeny { reason } => Some(reason),
        }
    }
}

pub fn mutation_allowed_for_pid(
    pid: u32,
    candidate_family: &str,
    observation: &AutotuneObservation,
) -> ProtectionDecision {
    if pid == 0 {
        return ProtectionDecision::UnknownDeny {
            reason: format!("{candidate_family} candidate has no explicit nonzero target"),
        };
    }

    if !observation.focus_confidence.is_finite()
        || observation.focus_confidence < crate::autotune::DEFAULT_MIN_FOCUS_CONFIDENCE
    {
        return ProtectionDecision::UnknownDeny {
            reason: format!(
                "{candidate_family} candidate target denied because focus confidence is low"
            ),
        };
    }

    if let Some(task) = observation
        .protected_tasks
        .iter()
        .find(|task| task.tid.as_u32() == pid || task.process_pid.as_u32() == pid)
    {
        return ProtectionDecision::Protected {
            reason: format!(
                "{candidate_family} candidate target pid={} comm={} is protected: {}",
                task.process_pid.as_u32(),
                task.comm,
                task.reason
            ),
        };
    }

    if observation.focus_has_critical_realtime_warning() {
        return ProtectionDecision::Protected {
            reason: format!(
                "{candidate_family} candidate denied because focus contains critical realtime warning"
            ),
        };
    }

    ProtectionDecision::Allowed
}

/// The classes the desktop session depends on, which no per-task action may touch.
fn is_session_critical(class: TaskClass) -> bool {
    matches!(
        class,
        TaskClass::AudioRealtime | TaskClass::Input | TaskClass::Compositor | TaskClass::GameScope
    )
}

/// Classifies a live task again where it is about to be written: its own class, or that of an
/// ancestor running the same executable.
pub(crate) fn live_session_critical_class(
    proc_root: &Path,
    process_pid: u32,
    task_comm: &str,
) -> Option<TaskClass> {
    let classify = |comm: &str, info: &ProcInfo| {
        let class = classify_task_with_context(
            comm,
            &info.comm,
            &info.cmdline,
            &info.exe_path,
            &info.cgroup_path,
            info.sched_policy,
        );
        is_session_critical(class).then_some(class)
    };
    let Some(info) = read_proc_info_at(proc_root, process_pid) else {
        let class = classify_task_with_context(task_comm, task_comm, "", "", "", None);
        return is_session_critical(class).then_some(class);
    };
    if let Some(class) = classify(task_comm, &info) {
        return Some(class);
    }
    let executable = info.exe_dev.zip(info.exe_ino)?;
    let mut parent = info.ppid;
    for _ in 0..64 {
        let ancestor = read_proc_info_at(proc_root, parent)?;
        if ancestor.exe_dev.zip(ancestor.exe_ino) != Some(executable) {
            return None;
        }
        if let Some(class) = classify(&ancestor.comm, &ancestor) {
            return Some(class);
        }
        parent = ancestor.ppid;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{autotune::observation::ProtectedTask, focus::FocusGroupKind};

    #[test]
    fn protected_pid_is_denied() {
        let observation = AutotuneObservation {
            focus_kind: Some(FocusGroupKind::Game),
            focus_confidence: 0.95,
            protected_tasks: vec![ProtectedTask {
                tid: (55).into(),
                process_pid: (55).into(),
                comm: "pipewire".to_owned(),
                class: TaskClass::AudioRealtime,
                reason: "audio realtime task".to_owned(),
            }],
            ..AutotuneObservation::default()
        };

        let decision = mutation_allowed_for_pid(55, "nice", &observation);

        assert!(!decision.is_allowed());
        assert!(decision.reason().unwrap().contains("protected"));
    }

    #[test]
    fn a_protected_processs_thread_is_denied_by_either_id_and_a_stranger_is_not() {
        let observation = AutotuneObservation {
            focus_kind: Some(FocusGroupKind::Game),
            focus_confidence: 0.95,
            protected_tasks: vec![ProtectedTask {
                tid: (56).into(),
                process_pid: (55).into(),
                comm: "pipewire".to_owned(),
                class: TaskClass::AudioRealtime,
                reason: "audio realtime task".to_owned(),
            }],
            ..AutotuneObservation::default()
        };
        // The thread id and the owning process id are both refused; an unrelated id is not.
        assert!(!mutation_allowed_for_pid(56, "nice", &observation).is_allowed());
        assert!(!mutation_allowed_for_pid(55, "nice", &observation).is_allowed());
        assert!(mutation_allowed_for_pid(57, "nice", &observation).is_allowed());
    }

    #[test]
    fn confident_unprotected_pid_is_allowed() {
        let observation = AutotuneObservation {
            focus_kind: Some(FocusGroupKind::Compile),
            focus_confidence: 0.95,
            ..AutotuneObservation::default()
        };

        assert!(mutation_allowed_for_pid(1234, "uclamp", &observation).is_allowed());
    }
}
