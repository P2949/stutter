use std::{
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
};

use crate::{secure_output, tests::Scratch};

#[test]
fn refuses_symlinked_directory_without_touching_outside_target() {
    let scratch = Scratch::new("secure-output-dir");
    let base = scratch.path().join("campaign");
    let outside = scratch.path().join("outside");
    fs::create_dir(&base).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), b"unchanged").unwrap();
    symlink(&outside, base.join("attempt")).unwrap();

    let metadata = fs::metadata(&base).unwrap();
    let result = secure_output::prepare_directory(
        &base,
        Path::new("attempt/logs"),
        Some((metadata.uid(), metadata.gid())),
    );

    assert!(result.is_err());
    assert!(!outside.join("attempt/logs").exists());
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"unchanged");
}

#[test]
fn creates_new_directories_with_owner_permissions() {
    let scratch = Scratch::new("secure-output-mode");
    let base = scratch.path().join("campaign");
    fs::create_dir(&base).unwrap();
    let metadata = fs::metadata(&base).unwrap();

    secure_output::prepare_directory(
        &base,
        Path::new("attempt/logs"),
        Some((metadata.uid(), metadata.gid())),
    )
    .unwrap();

    let logs = fs::metadata(base.join("attempt/logs")).unwrap();
    assert_eq!(logs.permissions().mode() & 0o777, 0o750);
    assert_eq!(logs.uid(), metadata.uid());
    assert_eq!(logs.gid(), metadata.gid());
}

#[test]
fn log_creation_refuses_existing_symlink_without_truncating_target() {
    let scratch = Scratch::new("secure-output-log");
    let base = scratch.path().join("campaign");
    let outside = scratch.path().join("outside.log");
    fs::create_dir_all(base.join("attempt/logs")).unwrap();
    fs::write(&outside, b"unchanged").unwrap();
    symlink(&outside, base.join("attempt/logs/suite.log")).unwrap();

    let error =
        secure_output::create_exclusive_file(&base, Path::new("attempt/logs/suite.log"), None)
            .unwrap_err();

    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(outside).unwrap(), b"unchanged");
}

#[test]
fn rejects_parent_traversal_for_directories_and_files() {
    let scratch = Scratch::new("secure-output-traversal");
    let base = scratch.path().join("campaign");
    fs::create_dir(&base).unwrap();

    assert!(secure_output::prepare_directory(&base, Path::new("../escape"), None).is_err());
    assert!(
        secure_output::create_exclusive_file(&base, Path::new("../escape.log"), None,).is_err()
    );
    assert!(!scratch.path().join("escape").exists());
    assert!(!scratch.path().join("escape.log").exists());
}

#[test]
fn atomic_replace_does_not_follow_final_symlink_and_sets_mode() {
    let scratch = Scratch::new("secure-output-atomic");
    let base = scratch.path().join("state");
    fs::create_dir(&base).unwrap();
    let target = scratch.path().join("outside");
    fs::write(&target, b"unchanged").unwrap();
    symlink(&target, base.join("receipt.json")).unwrap();

    secure_output::atomic_write(&base.join("receipt.json"), b"new", 0o600, None).unwrap();

    assert_eq!(fs::read(&target).unwrap(), b"unchanged");
    assert_eq!(fs::read(base.join("receipt.json")).unwrap(), b"new");
    assert_eq!(
        fs::metadata(base.join("receipt.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[test]
fn atomic_replace_refuses_symlinked_parent() {
    let scratch = Scratch::new("secure-output-parent");
    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), b"unchanged").unwrap();
    symlink(&outside, scratch.path().join("linked")).unwrap();

    assert!(
        secure_output::atomic_write(
            &scratch.path().join("linked/receipt.json"),
            b"new",
            0o600,
            None
        )
        .is_err()
    );
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"unchanged");
    assert!(!outside.join("receipt.json").exists());
}

#[test]
fn socket_setup_preserves_live_endpoints_and_refuses_non_sockets() {
    use std::os::unix::net::UnixListener;

    let scratch = Scratch::new("socket-setup");
    let live = scratch.path().join("live.sock");
    let listener = UnixListener::bind(&live).unwrap();
    assert_eq!(
        secure_output::prepare_socket_parent(&live, crate::sys::effective_uid())
            .unwrap_err()
            .kind(),
        io::ErrorKind::AddrInUse
    );
    drop(listener);

    let stale = scratch.path().join("stale.sock");
    {
        let listener = UnixListener::bind(&stale).unwrap();
        drop(listener);
    }
    secure_output::prepare_socket_parent(&stale, crate::sys::effective_uid()).unwrap();
    assert!(!stale.exists());

    let sentinel = scratch.path().join("sentinel");
    std::fs::write(&sentinel, b"unchanged").unwrap();
    let linked = scratch.path().join("linked.sock");
    symlink(&sentinel, &linked).unwrap();
    assert_eq!(
        secure_output::prepare_socket_parent(&linked, crate::sys::effective_uid())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(std::fs::read(sentinel).unwrap(), b"unchanged");
}

/// Temporary files left by a crashed earlier write never block a new write, are never mistaken for the result, and are
/// left alone (XT-25).
#[test]
fn stale_temporary_files_do_not_block_or_become_the_result() {
    let scratch = Scratch::new("secure-output-stale-temp");
    let base = scratch.path().join("state");
    fs::create_dir(&base).unwrap();
    for number in 0..16 {
        fs::write(
            base.join(format!(".stutter-tmp-{}-{number}", std::process::id())),
            b"stale",
        )
        .unwrap();
    }
    secure_output::atomic_write(&base.join("receipt.json"), b"fresh", 0o600, None).unwrap();
    assert_eq!(fs::read(base.join("receipt.json")).unwrap(), b"fresh");
    for number in 0..16 {
        let stale = base.join(format!(".stutter-tmp-{}-{number}", std::process::id()));
        if stale.exists() {
            assert_eq!(
                fs::read(&stale).unwrap(),
                b"stale",
                "a stale file was reused"
            );
        }
    }
}

/// The parent is swapped for a link to a directory outside the campaign while the writes run. Each write either lands in
/// the real parent, or is refused; the outside sentinel directory gains nothing and keeps its bytes.
#[test]
fn a_parent_swapped_for_a_symlink_during_writes_never_reaches_the_outside_directory() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let scratch = Scratch::new("secure-output-race");
    let outside = scratch.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), b"unchanged").unwrap();
    let target = scratch.path().join("target");
    fs::create_dir(&target).unwrap();
    let done = AtomicBool::new(false);

    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Acquire) {
                let _ = fs::remove_dir_all(&target);
                let _ = symlink(&outside, &target);
                let _ = fs::remove_file(&target);
                let _ = fs::create_dir(&target);
            }
        });
        for round in 0..400_u32 {
            let _ = secure_output::atomic_write(
                &target.join("receipt.json"),
                format!("round {round}").as_bytes(),
                0o600,
                None,
            );
        }
        done.store(true, Ordering::Release);
    });

    let mut names: Vec<_> = fs::read_dir(&outside)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    assert_eq!(names, vec![std::ffi::OsString::from("sentinel")]);
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"unchanged");
}

#[test]
fn restricting_a_socket_changes_that_socket_and_refuses_a_link_or_a_file_in_its_place() {
    let scratch = Scratch::new("secure-output-socket");
    let socket = scratch.path().join("worker.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    secure_output::restrict_socket(&socket, 0o600, None).unwrap();
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The name now leads to a file elsewhere: neither its mode nor its bytes may change.
    let outside = scratch.path().join("outside");
    fs::write(&outside, b"unchanged").unwrap();
    fs::set_permissions(&outside, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_file(&socket).unwrap();
    symlink(&outside, &socket).unwrap();
    assert!(secure_output::restrict_socket(&socket, 0o600, None).is_err());
    assert_eq!(
        fs::metadata(&outside).unwrap().permissions().mode() & 0o777,
        0o644
    );
    fs::remove_file(&socket).unwrap();
    fs::write(&socket, b"not a socket").unwrap();
    assert!(secure_output::restrict_socket(&socket, 0o600, None).is_err());
}

/// A root-owned snapshot is only as immutable as the directories above it: an existing ancestor another user can
/// write, or that another user owns, refuses the path and nothing is created below it.
#[test]
fn an_absolute_directory_below_a_writable_or_foreign_ancestor_is_refused() {
    let scratch = Scratch::new("secure-output-chain");
    let held = scratch.path().join("held");
    fs::create_dir(&held).unwrap();
    fs::set_permissions(&held, fs::Permissions::from_mode(0o755)).unwrap();
    let metadata = fs::metadata(&held).unwrap();
    let owner = (metadata.uid(), metadata.gid());
    let prepare =
        |path: &Path, owner| secure_output::prepare_absolute_directory(path, Some(owner), 0o755);
    prepare(&held.join("ok/leaf"), owner).unwrap();

    for mode in [0o775, 0o757] {
        fs::set_permissions(&held, fs::Permissions::from_mode(mode)).unwrap();
        let error = prepare(&held.join("leaf"), owner).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{mode:o}");
        assert!(!held.join("leaf").exists(), "{mode:o}");
    }
    fs::set_permissions(&held, fs::Permissions::from_mode(0o755)).unwrap();
    let error = prepare(&held.join("leaf"), (owner.0 + 1, owner.1)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(!held.join("leaf").exists());
}
