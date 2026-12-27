//! The gate the xtask tools that create GPU load pass first (XT-16, YX-19). GPU incidents and their acknowledgements are
//! the product guard's records, kept in a research study directory these tools cannot find by themselves, so the operator
//! names it; without a name, or when the guard cannot clear it, the load is withheld.
use std::path::{Path, PathBuf};

use anyhow::bail;

pub const GUARD_DIR_ENV: &str = "STUTTER_GPU_GUARD_DIR";

/// Refuse unless the named guard directory shows no unacknowledged GPU incident.
pub fn require_gpu_load_allowed(tool: &str) -> anyhow::Result<()> {
    // Unit tests of the tools' preflights run on whatever host runs them; the decision is tested below.
    if cfg!(test) {
        return Ok(());
    }
    let dir = std::env::var_os(GUARD_DIR_ENV).map(PathBuf::from);
    decide(tool, dir.as_deref())
}

fn decide(tool: &str, dir: Option<&Path>) -> anyhow::Result<()> {
    let Some(dir) = dir else {
        bail!(
            "BLOCKED: {tool} creates GPU load: set {GUARD_DIR_ENV} to the research study directory whose GPU guard records apply"
        );
    };
    if !dir.is_absolute()
        || !dir.is_dir()
        || stutter::api::autotune::research::gpu_state_blocked(dir)
    {
        bail!(
            "BLOCKED: {tool} creates GPU load and is withheld: {} holds an unacknowledged GPU incident or cannot be read",
            dir.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn gpu_load_needs_a_named_guard_directory_without_an_unacknowledged_incident() {
        assert!(decide("t", None).is_err());
        assert!(decide("t", Some(Path::new("relative"))).is_err());
        assert!(decide("t", Some(Path::new("/nonexistent-guard"))).is_err());
        let path = std::env::temp_dir().join(format!("stutter-gpu-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        decide("t", Some(&path)).unwrap();
        let incident = path.join("gpu-stability-incident-1-1-1-0.json");
        std::fs::write(&incident, "{}").unwrap();
        assert!(decide("t", Some(&path)).is_err());
        std::fs::remove_dir_all(&path).unwrap();
    }
}
