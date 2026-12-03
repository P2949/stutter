use std::fs::File;

use super::{
    tests::{response, typed_report},
    write_within,
};

#[test]
fn a_bundle_is_not_written_when_the_evidence_cap_has_no_room_for_it_and_its_copy() {
    use std::{cell::Cell, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = File::open(dir.path()).unwrap();
    let refuse = |_: u64| Err(anyhow::anyhow!("evidence cap"));
    assert!(write_within(&handle, &typed_report(), &response(), &refuse).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let asked = Cell::new(0);
    let allow = |bytes: u64| {
        asked.set(bytes);
        Ok(())
    };
    write_within(&handle, &typed_report(), &response(), &allow).unwrap();
    assert!(asked.get() > 0, "a new bundle asks for room");
    write_within(&handle, &typed_report(), &response(), &allow).unwrap();
    assert_eq!(asked.get(), 0, "a bundle already there costs nothing more");
}

/// The room asked for is what the bundle and its redacted copy will occupy, to the byte, and an existing bundle whose
/// copy is missing is charged for the copy alone.
#[test]
fn the_room_asked_for_is_the_exact_size_of_what_will_be_written() {
    use std::{cell::Cell, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = File::open(dir.path()).unwrap();
    let asked = Cell::new(u64::MAX);
    let allow = |bytes: u64| {
        asked.set(bytes);
        Ok(())
    };
    let size_of = |prefix: &str| -> u64 {
        std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            .flat_map(|entry| std::fs::read_dir(entry.path()).unwrap().flatten())
            .map(|file| file.metadata().unwrap().len())
            .sum()
    };
    let first = asked_for(&handle, &allow, &asked);
    let (bundle, export) = (size_of("bundle-"), size_of("export-"));
    assert!(bundle > 0 && export > 0);
    assert_eq!(first, bundle + export);
    // The copy goes missing: only it is asked for again, and exactly.
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        if entry.file_name().to_string_lossy().starts_with("export-") {
            std::fs::remove_dir_all(entry.path()).unwrap();
        }
    }
    assert_eq!(asked_for(&handle, &allow, &asked), export);
}

fn asked_for(
    handle: &File,
    allow: &dyn Fn(u64) -> anyhow::Result<()>,
    asked: &std::cell::Cell<u64>,
) -> u64 {
    write_within(handle, &typed_report(), &response(), allow).unwrap();
    asked.get()
}
