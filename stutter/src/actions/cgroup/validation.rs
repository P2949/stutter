use std::path::Path;

use super::{
    fs_io::{ensure_path_under_root, ensure_writable_file, normalize_cgroup_path},
    model::{CgroupPlacementAction, CgroupPlacementPolicy},
};
use crate::{actions::ActionBoundaryError, process_tree::TaskClass};

pub(super) fn validate_action_request(
    action: &CgroupPlacementAction,
    policy: &CgroupPlacementPolicy,
) -> anyhow::Result<()> {
    if !policy.allow_cgroup_moves {
        return Err(ActionBoundaryError::PolicyDenied {
            action_kind: "cgroup",
            requirement: "allow_cgroup_moves",
        }
        .into());
    }

    if action.targets.is_empty() {
        return Err(ActionBoundaryError::MissingExplicitTargets {
            action_kind: "cgroup",
        }
        .into());
    }

    let target_rel = normalize_cgroup_path(&action.target_cgroup)?;
    if !policy.allow_nested_cgroups && target_rel.components().count() > 2 {
        return Err(ActionBoundaryError::InvalidPolicy {
            action_kind: "cgroup",
            reason: format!(
                "policy does not allow nested cgroups: {}",
                target_rel.display()
            ),
        }
        .into());
    }

    if (action.cpuset_cpus.is_some() || action.cpuset_mems.is_some())
        && !policy.allow_cpuset_changes
    {
        return Err(ActionBoundaryError::PolicyDenied {
            action_kind: "cgroup",
            requirement: "allow_cpuset_changes",
        }
        .into());
    }

    if let Some(cpuset_cpus) = &action.cpuset_cpus {
        validate_cpuset_value("cpuset.cpus", cpuset_cpus)?;
    }

    if let Some(cpuset_mems) = &action.cpuset_mems {
        validate_cpuset_value("cpuset.mems", cpuset_mems)?;
    }

    Ok(())
}

pub(super) fn validate_target_class(class: TaskClass) -> anyhow::Result<()> {
    if matches!(
        class,
        TaskClass::AudioRealtime
            | TaskClass::Input
            | TaskClass::KernelThread
            | TaskClass::IrqThread
            | TaskClass::Service
            | TaskClass::NetworkDaemon
            | TaskClass::StorageDaemon
            | TaskClass::Unknown
    ) {
        return Err(ActionBoundaryError::InvalidRequest {
            action_kind: "cgroup",
            reason: format!("refusing to move system/critical task class {class}"),
        }
        .into());
    }

    Ok(())
}

/// A move hands a task its new group's CPUs: somebody who restricted the task (a cpuset or an affinity mask) is not
/// overridden. With no effective cpuset anywhere up the tree the cpuset controller is off and a move changes no CPUs.
pub(super) fn refuse_cpu_widening(
    action: &CgroupPlacementAction,
    proc_root: &Path,
    tid: u32,
) -> anyhow::Result<()> {
    let Ok(status) = std::fs::read_to_string(proc_root.join(tid.to_string()).join("status")) else {
        return Ok(());
    };
    let Some(current) = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
    else {
        return Ok(());
    };
    let target = action.target_cgroup_abs()?;
    let allowed = action.cpuset_cpus.clone().or_else(|| {
        target
            .ancestors()
            .take_while(|dir| dir.starts_with(&action.cgroup_root))
            .find_map(|dir| {
                let set = std::fs::read_to_string(dir.join("cpuset.cpus.effective")).ok()?;
                Some(set.trim().to_owned()).filter(|set| !set.is_empty())
            })
    });
    let Some(allowed) = allowed else {
        return Ok(());
    };
    let current = std::collections::BTreeMap::from([(tid, current.trim().to_owned())]);
    anyhow::ensure!(
        crate::integrations::user_intent::affinity_widening_conflict(
            &current,
            [(tid, allowed.as_str())]
        )
        .is_none(),
        "tid={tid} is restricted to CPUs {} and the target cgroup allows {allowed}; a restriction is never widened",
        current[&tid]
    );
    Ok(())
}

pub(super) fn preflight_cgroup_files(
    action: &CgroupPlacementAction,
    policy: &CgroupPlacementPolicy,
) -> anyhow::Result<()> {
    let target_abs = action.target_cgroup_abs()?;

    if !target_abs.is_dir() {
        return Err(ActionBoundaryError::MissingPath {
            action_kind: "cgroup",
            path: target_abs,
        }
        .into());
    }

    ensure_path_under_root(&action.cgroup_root, &target_abs)?;
    ensure_writable_file(&target_abs.join("cgroup.procs"))?;

    if action.cpuset_cpus.is_some() {
        ensure_cpuset_available(&target_abs, "cpuset.cpus", policy)?;
    }

    if action.cpuset_mems.is_some() {
        ensure_cpuset_available(&target_abs, "cpuset.mems", policy)?;
    }

    Ok(())
}

pub(super) fn ensure_cpuset_available(
    target_abs: &Path,
    file_name: &str,
    policy: &CgroupPlacementPolicy,
) -> anyhow::Result<()> {
    if !policy.allow_cpuset_changes {
        return Err(ActionBoundaryError::PolicyDenied {
            action_kind: "cgroup",
            requirement: "allow_cpuset_changes",
        }
        .into());
    }

    ensure_writable_file(&target_abs.join(file_name))
}

pub(super) fn validate_cpuset_value(name: &str, value: &str) -> anyhow::Result<()> {
    if value.trim().is_empty() {
        return Err(ActionBoundaryError::InvalidValue {
            action_kind: "cgroup",
            field: name.to_owned(),
            reason: format!("{name} must not be empty"),
        }
        .into());
    }

    if value.trim() != value {
        return Err(ActionBoundaryError::InvalidValue {
            action_kind: "cgroup",
            field: name.to_owned(),
            reason: format!("{name} must not contain leading or trailing whitespace"),
        }
        .into());
    }

    for ch in value.chars() {
        if !(ch.is_ascii_digit() || ch == ',' || ch == '-') {
            return Err(ActionBoundaryError::InvalidValue {
                action_kind: "cgroup",
                field: name.to_owned(),
                reason: format!("{name} contains invalid character {ch:?}"),
            }
            .into());
        }
    }

    Ok(())
}
