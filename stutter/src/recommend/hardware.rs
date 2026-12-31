//! Whether the baselines and the tuned runs were recorded on one machine and kernel.

use std::path::Path;

use crate::{metadata::SystemMetadata, session_io};

fn host(metadata: &SystemMetadata) -> (Option<&str>, Option<&str>, Vec<u32>) {
    (
        metadata.kernel_osrelease.as_deref(),
        metadata.cpu_possible.as_deref(),
        metadata.cpu_topology.iter().map(|cpu| cpu.cpu).collect(),
    )
}

/// Warns for each baseline whose kernel or CPUs differ from the tuned runs', and says whether any did. A run
/// that can no longer be read is said so: it proves neither.
pub(super) fn differing_host(
    warnings: &mut Vec<String>,
    baselines: &[&Path],
    tuned: &[&Path],
) -> bool {
    let load = |path: &Path| session_io::load_session(path).map(|session| session.core.metadata);
    let Some(reference) = tuned.iter().find_map(|path| load(path).ok()) else {
        warnings.push(
            "no tuned run can be read, so its kernel and CPUs are not compared with the baseline's"
                .to_owned(),
        );
        return false;
    };
    let mut differs = false;
    for path in baselines {
        if load(path).is_ok_and(|metadata| host(&metadata) != host(&reference)) {
            warnings.push(format!(
                "baseline {} was recorded on another kernel or other CPUs than the tuned runs",
                path.display()
            ));
            differs = true;
        }
    }
    differs
}
