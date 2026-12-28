//! Target TIDs retained by rollback tokens for active configuration observation.

pub(super) fn rollback_token_config_tids(token: &crate::actions::RollbackToken) -> Vec<u32> {
    use crate::actions::RollbackToken as Token;
    match token {
        Token::CpuAffinityRestoreFile { path, applied, .. } => if applied.is_empty() {
            crate::actions::AppliedAffinity::recorded_at(path)
        } else {
            applied.clone()
        }
        .iter()
        .map(|record| record.tid.as_u32())
        .collect(),
        Token::NiceRestore { records } => records.iter().map(|record| record.tid()).collect(),
        Token::IoPrioRestore { records } => records.iter().map(|record| record.tid()).collect(),
        Token::UclampRestore { records } => records.iter().map(|record| record.tid()).collect(),
        Token::CgroupRestore { records, .. } => records.iter().map(|record| record.tid()).collect(),
        Token::IrqAffinityRestore { .. }
        | Token::CpuPowerRestore { .. }
        | Token::VmKnobRestore { .. }
        | Token::GpuPowerRestore { .. }
        | Token::SysfsRestore { .. }
        | Token::PmQosRelease { .. }
        | Token::ResctrlGroupRemove { .. }
        | Token::DamosTeardown { .. }
        | Token::CgroupControlRestore { .. }
        | Token::BlockSchedulerRestore { .. }
        | Token::ScxSchedulerRestore { .. }
        | Token::NumaMigration { .. }
        | Token::NetSysctlRestore { .. } => Vec::new(),
    }
}
