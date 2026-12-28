use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

#[test]
fn the_lease_and_the_study_are_the_configured_ones_and_nothing_the_caller_picks() {
    let root = tempfile::tempdir().unwrap();
    let path = |name: &str| root.path().join(name);
    for name in ["lease", "studies", "studies/abc", "elsewhere"] {
        std::fs::create_dir(path(name)).unwrap();
    }
    let config = path("daemon.toml");
    std::fs::write(
        &config,
        format!(
            "[autotune]\nresearch_campaign_dir = \"{}\"\nresearch_study_dir = \"{}\"\n\
             research_socket_dir = \"{}\"\nresearch_steamapps_dir = \"{}\"\nresearch_proton_manifest = \"{}\"\n",
            path("lease").display(),
            path("studies").display(),
            path("socket").display(),
            path("steamapps").display(),
            path("proton.json").display()
        ),
    )
    .unwrap();
    let mode = |bits| {
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(bits)).unwrap();
    };
    mode(0o644);
    let uid = crate::syscall::geteuid();
    let bound = |study: &Path, owner| bound_directories(&config, study, owner);
    let (_, lease) = bound(&path("studies/abc"), uid).unwrap();
    assert_eq!(
        lease.metadata().unwrap().ino(),
        std::fs::metadata(path("lease")).unwrap().ino()
    );
    // A study elsewhere, a path that only resembles one, a link, someone else's or a writable configuration.
    assert!(bound(&path("elsewhere"), uid).is_err());
    assert!(bound(&path("studies/abc/../abc"), uid).is_err());
    symlink(path("elsewhere"), path("studies/link")).unwrap();
    assert!(bound(&path("studies/link"), uid).is_err());
    assert!(bound(&path("studies/abc"), uid.wrapping_add(1)).is_err());
    mode(0o666);
    assert!(bound(&path("studies/abc"), uid).is_err());
}
