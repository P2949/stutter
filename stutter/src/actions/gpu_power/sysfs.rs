//! Reading and writing the GPU power sysfs files, and putting their former values back.

use std::{fs, path::Path};

use anyhow::Context;

use super::{GpuPowerTargetFile, ensure_writable_file, profile_table};
use crate::actions::{ActionBoundaryError, GpuPowerRestoreRecord};

/// The profile is requested by name and written by the table's own index for it.
pub(super) fn read_profile_target(path: &Path, name: &str) -> anyhow::Result<GpuPowerTargetFile> {
    ensure_writable_file(path)?;
    let table = read_trimmed(path)?;
    let unsupported = |value: &str| ActionBoundaryError::UnsupportedValue {
        action_kind: "gpu_power",
        field: "pp_power_profile_mode",
        value: value.to_owned(),
    };
    Ok(GpuPowerTargetFile {
        path: path.to_path_buf(),
        requested_value: profile_table::index_of(&table, name).ok_or_else(|| unsupported(name))?,
        original_value: profile_table::active_index(&table)
            .ok_or_else(|| unsupported("a table without an active profile"))?,
    })
}

/// What a file is set to, in the form that writing it takes.
pub(super) fn read_setting(path: &Path) -> anyhow::Result<String> {
    let content = read_trimmed(path)?;
    if !profile_table::is_profile_file(path) {
        return Ok(content);
    }
    profile_table::active_index(&content)
        .with_context(|| format!("no active profile in {}", path.display()))
}

pub(super) fn rollback_gpu_power_records(records: &[GpuPowerRestoreRecord]) -> anyhow::Result<()> {
    let mut failures = Vec::new();

    for record in records.iter().rev() {
        if let Err(err) = write_trimmed(&record.path, &record.original_value) {
            failures.push(format!(
                "{} restore write failed: {err:#}",
                record.path.display()
            ));
            continue;
        }

        match read_setting(&record.path) {
            Ok(actual) if actual == record.original_value => {}
            Ok(actual) => failures.push(format!(
                "{} restore verification failed: requested={:?} actual={:?}",
                record.path.display(),
                record.original_value,
                actual
            )),
            Err(err) => failures.push(format!(
                "{} restore verification read failed: {err:#}",
                record.path.display()
            )),
        }
    }

    if !failures.is_empty() {
        return Err(ActionBoundaryError::restore_failed(
            "gpu_power",
            format!(
                "failed to rollback GPU power values: {}",
                failures.join("; ")
            ),
        )
        .into());
    }

    Ok(())
}

pub(super) fn read_trimmed(path: &Path) -> anyhow::Result<String> {
    fs::read_to_string(path)
        .map(|value| value.trim().to_owned())
        .with_context(|| format!("failed to read {}", path.display()))
}

pub(super) fn write_trimmed(path: &Path, value: &str) -> anyhow::Result<()> {
    // A plain file does not turn a written index back into a table as the kernel does.
    #[cfg(test)]
    if super::tests::emulate_profile_write(path, value)? {
        return Ok(());
    }
    fs::write(path, value.trim())
        .with_context(|| format!("failed to write {:?} to {}", value.trim(), path.display()))
}
