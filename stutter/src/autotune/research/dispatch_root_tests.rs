use super::same_directory;

#[test]
fn a_linked_name_of_the_frozen_client_root_is_the_same_directory_and_nothing_else_is() {
    let temp = tempfile::tempdir().unwrap();
    let (frozen, other) = (temp.path().join("Steam"), temp.path().join("Other"));
    std::fs::create_dir(&frozen).unwrap();
    std::fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&frozen, temp.path().join("steam")).unwrap();
    std::fs::write(temp.path().join("file"), b"").unwrap();

    assert!(same_directory(&temp.path().join("steam"), &frozen));
    assert!(!same_directory(&other, &frozen));
    assert!(!same_directory(&temp.path().join("missing"), &frozen));
    let file = temp.path().join("file");
    std::os::unix::fs::symlink(&file, temp.path().join("file-link")).unwrap();
    assert!(!same_directory(&temp.path().join("file-link"), &file));
}
