use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::actions::model::{
    CgroupCpusetRestoreRecord, CgroupRestoreRecord, CpuPowerRestoreRecord, GpuPowerRestoreRecord,
    IoPrioRestoreRecord, IrqAffinityRestoreRecord, NiceRestoreRecord, UclampRestoreRecord,
    VmKnobRestoreRecord,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RollbackTokenKindError {
    expected: &'static str,
    actual: &'static str,
}

impl RollbackTokenKindError {
    pub fn new(expected: &'static str, actual: &'static str) -> Self {
        Self { expected, actual }
    }

    pub fn expected(self) -> &'static str {
        self.expected
    }

    pub fn actual(self) -> &'static str {
        self.actual
    }
}

impl std::fmt::Display for RollbackTokenKindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid rollback token: expected {}, actual {}",
            self.expected, self.actual
        )
    }
}

impl std::error::Error for RollbackTokenKindError {}

/// One thread's applied CPU mask and the process it belonged to when it was applied.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppliedAffinity {
    pub tid: stutter_core::ids::Tid,
    pub mask: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_pid: Option<stutter_core::ids::Pid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_starttime_ticks: Option<u64>,
    /// When the thread itself started: its id can be given to another thread of the same process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_starttime_ticks: Option<u64>,
}

impl AppliedAffinity {
    /// What the restore file at `path` says was applied. Empty when it cannot be read.
    pub fn recorded_at(path: &Path) -> Vec<Self> {
        crate::profile_restore::load_restore_state(path)
            .map(|state| {
                state
                    .affinity_records
                    .iter()
                    .map(|record| Self {
                        tid: record.tid,
                        mask: record.applied_mask.to_range_string(),
                        process_pid: record.process_pid,
                        process_starttime_ticks: record.process_starttime_ticks,
                        task_starttime_ticks: record.task_starttime_ticks,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind")]
pub enum RollbackToken {
    #[serde(rename = "cpu-affinity-restore-file")]
    CpuAffinityRestoreFile {
        #[serde(rename = "restore_path")]
        path: PathBuf,
        affected_tasks: usize,
        /// The masks applied, so that whoever holds the token can check for drift without the restore file, which
        /// only the applying account can read. Empty in older tokens, which keep their digest.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        applied: Vec<AppliedAffinity>,
    },
    NiceRestore {
        records: Vec<NiceRestoreRecord>,
    },
    IrqAffinityRestore {
        records: Vec<IrqAffinityRestoreRecord>,
    },
    IoPrioRestore {
        records: Vec<IoPrioRestoreRecord>,
    },
    UclampRestore {
        records: Vec<UclampRestoreRecord>,
    },
    CgroupRestore {
        records: Vec<CgroupRestoreRecord>,
        #[serde(default)]
        cpuset: Option<CgroupCpusetRestoreRecord>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        transaction: Option<std::num::NonZeroU64>,
    },
    CpuPowerRestore {
        records: Vec<CpuPowerRestoreRecord>,
    },
    VmKnobRestore {
        records: Vec<VmKnobRestoreRecord>,
    },
    GpuPowerRestore {
        records: Vec<GpuPowerRestoreRecord>,
    },
    SysfsRestore {
        path: PathBuf,
        original_value: String,
    },
    /// A PM QoS CPU-latency lease. There is no value to write back: the request ends when its
    /// descriptor closes, so recovery proves the aggregate target is no longer ours.
    PmQosRelease {
        records: Vec<super::pm_qos_transaction::PmQosReleaseRecord>,
    },
    /// A Stutter-owned resctrl control group: recovery removes exactly the recorded kernel object.
    ResctrlGroupRemove {
        records: Vec<super::resctrl_alloc::ResctrlGroupRecord>,
    },
    /// A Stutter-owned DAMOS configuration on one kdamond: recovery stops and clears it only while
    /// it is still exactly the recorded one. Reclaimed or migrated pages are not restored.
    DamosTeardown {
        records: Vec<super::damos_scheme::DamosRecord>,
    },
    /// Typed cgroup resource-control values (cpu.weight, memory.high, ...): recovery restores each
    /// baseline only while the group is the same kernel object and the file still holds our value.
    CgroupControlRestore {
        records: Vec<super::cgroup::control_transaction::ControlRecord>,
    },
    /// A device-wide block I/O scheduler choice: recovery restores the original only on the same
    /// device (by number) and only while the applied scheduler is still active.
    BlockSchedulerRestore {
        records: Vec<super::block_scheduler::BlockSchedulerRecord>,
    },
    /// A sched_ext scheduler switch made through `org.scx.Loader`: the prior scheduler and mode (or
    /// stop) to put back. Recovery needs the loader bus and an offline campaign authorization, so
    /// it is never automatic.
    ScxSchedulerRestore {
        records: Vec<crate::integrations::scx_loader::ScxRestoreRecord>,
    },
    /// A NUMA page migration: not exactly reversible, so this records the before and after page
    /// counts and recovery is manual.
    NumaMigration {
        records: Vec<super::numa_migration::NumaMigrationRecord>,
    },
    /// A typed network sysctl write, bound to its network namespace: recovery restores the original
    /// only in the same namespace and only while the applied value is still set.
    NetSysctlRestore {
        records: Vec<super::net_sysctl::NetSysctlRecord>,
    },
}

impl RollbackToken {
    /// Makes a cgroup snapshot, and so its digest, belong to one transaction. Two applies that found the same
    /// original placement would otherwise issue identical tokens, and a replayed rollback of the first would restore
    /// the second. The other kind the bounded service issues, affinity, already names a fresh file per transaction.
    pub fn for_transaction(mut self, id: std::num::NonZeroU64) -> Self {
        if let Self::CgroupRestore { transaction, .. } = &mut self {
            *transaction = Some(id);
        }
        self
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::CpuAffinityRestoreFile { .. } => "cpu-affinity-restore-file",
            Self::NiceRestore { .. } => "nice-restore",
            Self::IrqAffinityRestore { .. } => "irq-affinity-restore",
            Self::IoPrioRestore { .. } => "ioprio-restore",
            Self::UclampRestore { .. } => "uclamp-restore",
            Self::CgroupRestore { .. } => "cgroup-restore",
            Self::CpuPowerRestore { .. } => "cpu-power-restore",
            Self::VmKnobRestore { .. } => "vm-knob-restore",
            Self::GpuPowerRestore { .. } => "gpu-power-restore",
            Self::SysfsRestore { .. } => "sysfs-restore",
            Self::PmQosRelease { .. } => "pm-qos-release",
            Self::ResctrlGroupRemove { .. } => "resctrl-group-remove",
            Self::DamosTeardown { .. } => "damos-teardown",
            Self::CgroupControlRestore { .. } => "cgroup-control-restore",
            Self::BlockSchedulerRestore { .. } => "block-scheduler-restore",
            Self::ScxSchedulerRestore { .. } => "scx-scheduler-restore",
            Self::NumaMigration { .. } => "numa-migration",
            Self::NetSysctlRestore { .. } => "net-sysctl-restore",
        }
    }

    pub fn kind_error(&self, expected: &'static str) -> RollbackTokenKindError {
        RollbackTokenKindError::new(expected, self.kind())
    }

    pub fn as_cpu_affinity_restore_file(&self) -> Option<(&Path, usize)> {
        match self {
            Self::CpuAffinityRestoreFile {
                path,
                affected_tasks,
                ..
            } => Some((path.as_path(), *affected_tasks)),
            _ => None,
        }
    }

    pub fn into_cpu_affinity_restore_file(
        self,
    ) -> Result<(PathBuf, usize), RollbackTokenKindError> {
        match self {
            Self::CpuAffinityRestoreFile {
                path,
                affected_tasks,
                ..
            } => Ok((path, affected_tasks)),
            other => Err(other.kind_error("cpu-affinity-restore-file")),
        }
    }

    pub fn as_nice_restore(&self) -> Option<&[NiceRestoreRecord]> {
        match self {
            Self::NiceRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_nice_restore(self) -> Result<Vec<NiceRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::NiceRestore { records } => Ok(records),
            other => Err(other.kind_error("nice-restore")),
        }
    }

    pub fn as_irq_affinity_restore(&self) -> Option<&[IrqAffinityRestoreRecord]> {
        match self {
            Self::IrqAffinityRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_irq_affinity_restore(
        self,
    ) -> Result<Vec<IrqAffinityRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::IrqAffinityRestore { records } => Ok(records),
            other => Err(other.kind_error("irq-affinity-restore")),
        }
    }

    pub fn as_ioprio_restore(&self) -> Option<&[IoPrioRestoreRecord]> {
        match self {
            Self::IoPrioRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_ioprio_restore(self) -> Result<Vec<IoPrioRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::IoPrioRestore { records } => Ok(records),
            other => Err(other.kind_error("ioprio-restore")),
        }
    }

    pub fn into_pm_qos_release(
        self,
    ) -> Result<Vec<super::pm_qos_transaction::PmQosReleaseRecord>, RollbackTokenKindError> {
        match self {
            Self::PmQosRelease { records } => Ok(records),
            other => Err(other.kind_error("pm-qos-release")),
        }
    }

    pub fn as_uclamp_restore(&self) -> Option<&[UclampRestoreRecord]> {
        match self {
            Self::UclampRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_uclamp_restore(self) -> Result<Vec<UclampRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::UclampRestore { records } => Ok(records),
            other => Err(other.kind_error("uclamp-restore")),
        }
    }

    pub fn as_cgroup_restore(
        &self,
    ) -> Option<(&[CgroupRestoreRecord], Option<&CgroupCpusetRestoreRecord>)> {
        match self {
            Self::CgroupRestore {
                records, cpuset, ..
            } => Some((records, cpuset.as_ref())),
            _ => None,
        }
    }

    pub fn into_cgroup_restore(
        self,
    ) -> Result<(Vec<CgroupRestoreRecord>, Option<CgroupCpusetRestoreRecord>), RollbackTokenKindError>
    {
        match self {
            Self::CgroupRestore {
                records, cpuset, ..
            } => Ok((records, cpuset)),
            other => Err(other.kind_error("cgroup-restore")),
        }
    }

    pub fn as_cpu_power_restore(&self) -> Option<&[CpuPowerRestoreRecord]> {
        match self {
            Self::CpuPowerRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_cpu_power_restore(
        self,
    ) -> Result<Vec<CpuPowerRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::CpuPowerRestore { records } => Ok(records),
            other => Err(other.kind_error("cpu-power-restore")),
        }
    }

    pub fn as_vm_knob_restore(&self) -> Option<&[VmKnobRestoreRecord]> {
        match self {
            Self::VmKnobRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_vm_knob_restore(self) -> Result<Vec<VmKnobRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::VmKnobRestore { records } => Ok(records),
            other => Err(other.kind_error("vm-knob-restore")),
        }
    }

    pub fn as_gpu_power_restore(&self) -> Option<&[GpuPowerRestoreRecord]> {
        match self {
            Self::GpuPowerRestore { records } => Some(records),
            _ => None,
        }
    }

    pub fn into_gpu_power_restore(
        self,
    ) -> Result<Vec<GpuPowerRestoreRecord>, RollbackTokenKindError> {
        match self {
            Self::GpuPowerRestore { records } => Ok(records),
            other => Err(other.kind_error("gpu-power-restore")),
        }
    }

    pub fn as_sysfs_restore(&self) -> Option<(&Path, &str)> {
        match self {
            Self::SysfsRestore {
                path,
                original_value,
            } => Some((path.as_path(), original_value)),
            _ => None,
        }
    }

    pub fn into_sysfs_restore(self) -> Result<(PathBuf, String), RollbackTokenKindError> {
        match self {
            Self::SysfsRestore {
                path,
                original_value,
            } => Ok((path, original_value)),
            other => Err(other.kind_error("sysfs-restore")),
        }
    }

    pub fn affected_tasks(&self) -> usize {
        match self {
            Self::CpuAffinityRestoreFile { affected_tasks, .. } => *affected_tasks,
            Self::NiceRestore { records } => records.len(),
            Self::IrqAffinityRestore { records } => records.len(),
            Self::IoPrioRestore { records } => records.len(),
            Self::UclampRestore { records } => records.len(),
            Self::CgroupRestore { records, .. } => records.len(),
            Self::CpuPowerRestore { records } => records.len(),
            Self::VmKnobRestore { records } => records.len(),
            Self::GpuPowerRestore { records } => records.len(),
            Self::SysfsRestore { .. } => 1,
            Self::PmQosRelease { records } => records.len(),
            Self::ResctrlGroupRemove { records } => records.len(),
            Self::DamosTeardown { records } => records.len(),
            Self::CgroupControlRestore { records } => records.len(),
            Self::BlockSchedulerRestore { records } => records.len(),
            Self::ScxSchedulerRestore { records } => records.len(),
            Self::NumaMigration { records } => records.len(),
            Self::NetSysctlRestore { records } => records.len(),
        }
    }

    pub fn restore_path(&self) -> Option<&PathBuf> {
        match self {
            Self::CpuAffinityRestoreFile { path, .. } => Some(path),
            Self::SysfsRestore { path, .. } => Some(path),
            Self::NiceRestore { .. }
            | Self::IrqAffinityRestore { .. }
            | Self::IoPrioRestore { .. }
            | Self::UclampRestore { .. }
            | Self::CgroupRestore { .. }
            | Self::CpuPowerRestore { .. }
            | Self::GpuPowerRestore { .. }
            | Self::PmQosRelease { .. }
            | Self::ResctrlGroupRemove { .. }
            | Self::DamosTeardown { .. }
            | Self::CgroupControlRestore { .. }
            | Self::BlockSchedulerRestore { .. }
            | Self::ScxSchedulerRestore { .. }
            | Self::NumaMigration { .. }
            | Self::NetSysctlRestore { .. }
            | Self::VmKnobRestore { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::actions::TaskRestoreIdentity;

    #[test]
    fn legacy_task_restore_tokens_without_identity_deserialize() {
        let nice: RollbackToken = serde_json::from_value(json!({
            "kind": "NiceRestore",
            "records": [{ "tid": 42, "original_nice": 5 }]
        }))
        .unwrap();
        let RollbackToken::NiceRestore { records } = nice else {
            panic!("unexpected token kind");
        };
        assert_eq!(records[0].tid(), 42);
        assert_eq!(records[0].identity, None);
        assert_eq!(records[0].restore_identity().starttime_ticks, None);

        let ioprio: RollbackToken = serde_json::from_value(json!({
            "kind": "IoPrioRestore",
            "records": [{ "tid": 43, "original_ioprio": 16384 }]
        }))
        .unwrap();
        let RollbackToken::IoPrioRestore { records } = ioprio else {
            panic!("unexpected token kind");
        };
        assert_eq!(records[0].tid(), 43);
        assert_eq!(records[0].identity, None);

        let uclamp: RollbackToken = serde_json::from_value(json!({
            "kind": "UclampRestore",
            "records": [{
                "tid": 44,
                "original_util_min": 0,
                "original_util_max": 1024
            }]
        }))
        .unwrap();
        let RollbackToken::UclampRestore { records } = uclamp else {
            panic!("unexpected token kind");
        };
        assert_eq!(records[0].tid(), 44);
        assert_eq!(records[0].identity, None);

        let cgroup: RollbackToken = serde_json::from_value(json!({
            "kind": "CgroupRestore",
            "records": [{
                "tid": 45,
                "original_cgroup": "/sys/fs/cgroup/game.slice"
            }]
        }))
        .unwrap();
        let RollbackToken::CgroupRestore { records, .. } = cgroup else {
            panic!("unexpected token kind");
        };
        assert_eq!(records[0].tid(), 45);
        assert_eq!(records[0].identity, None);
        assert_eq!(
            records[0].original_cgroup,
            PathBuf::from("/sys/fs/cgroup/game.slice")
        );
    }

    #[test]
    fn identity_bearing_restore_tokens_deserialize_old_and_new_identity_fields() {
        let token: RollbackToken = serde_json::from_value(json!({
            "kind": "NiceRestore",
            "records": [{
                "original_nice": 0,
                "identity": {
                    "tid": 55,
                    "process_pid": 50,
                    "task_starttime_ticks": 9001,
                    "comm": "game-main",
                    "exe": "/usr/bin/game"
                }
            }]
        }))
        .unwrap();

        let RollbackToken::NiceRestore { records } = token else {
            panic!("unexpected token kind");
        };
        assert_eq!(records[0].tid(), 55);
        assert_eq!(records[0].tid, 0);
        assert_eq!(
            records[0].identity,
            Some(TaskRestoreIdentity {
                tid: (55).into(),
                process_pid: Some((50).into()),
                starttime_ticks: Some(9001),
                comm: Some("game-main".to_owned()),
                exe: Some(PathBuf::from("/usr/bin/game")),
                process_starttime_ticks: None,
            })
        );
    }

    #[test]
    fn new_restore_tokens_serialize_top_level_tid_and_identity() {
        let token = RollbackToken::NiceRestore {
            records: vec![NiceRestoreRecord::new(
                TaskRestoreIdentity::observed(
                    66,
                    Some(60),
                    Some("render".to_owned()),
                    Some(1234),
                    Some(PathBuf::from("/usr/bin/render")),
                ),
                10,
            )],
        };

        let value = serde_json::to_value(&token).unwrap();

        assert_eq!(value["records"][0]["tid"], 66);
        assert_eq!(value["records"][0]["identity"]["tid"], 66);
        assert_eq!(value["records"][0]["identity"]["process_pid"], 60);
        assert_eq!(value["records"][0]["identity"]["starttime_ticks"], 1234);
        assert_eq!(value["records"][0]["identity"]["comm"], "render");
        assert_eq!(value["records"][0]["identity"]["exe"], "/usr/bin/render");
    }

    #[test]
    fn typed_restore_accessors_report_expected_and_actual_kind() {
        let token = RollbackToken::IrqAffinityRestore {
            records: vec![IrqAffinityRestoreRecord {
                irq: 44,
                device_hint: "amdgpu".to_owned(),
                original_smp_affinity: "00000001".to_owned(),
            }],
        };

        assert_eq!(token.as_irq_affinity_restore().unwrap()[0].irq, 44);
        assert!(token.as_nice_restore().is_none());

        let error = token.clone().into_nice_restore().unwrap_err();
        assert_eq!(error.expected(), "nice-restore");
        assert_eq!(error.actual(), "irq-affinity-restore");

        let records = token.into_irq_affinity_restore().unwrap();
        assert_eq!(records[0].device_hint, "amdgpu");
    }
}
