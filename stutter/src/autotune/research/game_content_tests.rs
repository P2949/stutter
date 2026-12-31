use super::*;
use crate::autotune::research::vdf::VdfDocument;

fn manifest(depots: &str) -> VdfDocument {
    VdfDocument::parse(format!(r#""AppState" {{ "InstalledDepots" {{ {depots} }} }}"#).as_bytes())
        .unwrap()
}

#[test]
fn a_mod_a_changed_file_or_a_new_dlc_changes_the_fingerprint_and_a_runtime_cache_does_not() {
    let game = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(game.path().join("archive/pc/content")).unwrap();
    std::fs::write(game.path().join("archive/pc/content/base.archive"), b"base").unwrap();
    let one = manifest(r#""1091501" { "manifest" "8" }"#);
    let take =
        |document: &VdfDocument| fingerprint(game.path(), document.root_object().unwrap()).unwrap();
    let frozen = take(&one);
    assert_eq!(take(&one), frozen);

    std::fs::write(game.path().join("vkd3d-proton.cache"), b"shaders").unwrap();
    assert_eq!(take(&one), frozen);

    let dlc = manifest(r#""1091501" { "manifest" "8" } "2138330" { "manifest" "3" }"#);
    assert_ne!(take(&dlc), frozen);

    std::fs::create_dir_all(game.path().join("archive/pc/mod")).unwrap();
    std::fs::write(game.path().join("archive/pc/mod/extra.archive"), b"mod").unwrap();
    let modded = take(&one);
    assert_ne!(modded, frozen);

    std::fs::remove_file(game.path().join("archive/pc/mod/extra.archive")).unwrap();
    assert_eq!(take(&one), frozen);
    std::fs::write(
        game.path().join("archive/pc/content/base.archive"),
        b"edited",
    )
    .unwrap();
    assert_ne!(take(&one), frozen);
}

#[test]
fn a_link_that_could_change_unseen_is_refused() {
    let game = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/etc", game.path().join("mods")).unwrap();
    let empty = manifest("");
    assert!(fingerprint(game.path(), empty.root_object().unwrap()).is_err());
}
