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

/// Warns for each baseline whose kernel or CPUs differ from the tuned runs', and says whether any did or could not
/// be shown not to: a run that can no longer be read proves neither, so it counts.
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
        return true;
    };
    let mut differs = false;
    for path in baselines {
        let why = match load(path) {
            Ok(metadata) if host(&metadata) == host(&reference) => continue,
            Ok(_) => "was recorded on another kernel or other CPUs than the tuned runs",
            Err(_) => "cannot be read to compare its kernel and CPUs with the tuned runs'",
        };
        warnings.push(format!("baseline {} {why}", path.display()));
        differs = true;
    }
    differs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_that_cannot_be_read_are_not_taken_as_the_same_machine() {
        let missing = Path::new("/nonexistent/stutter-run");
        let mut warnings = Vec::new();
        assert!(differing_host(&mut warnings, &[missing], &[missing]));
        assert!(
            warnings[0].contains("no tuned run can be read"),
            "{warnings:?}"
        );
    }
}
