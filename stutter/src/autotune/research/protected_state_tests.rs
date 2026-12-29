use std::os::unix::fs::PermissionsExt;

use super::*;

pub(in crate::autotune::research) struct Steam {
    _root: tempfile::TempDir,
    pub(in crate::autotune::research) steamapps: PathBuf,
    saves: PathBuf,
    cloud: PathBuf,
}

pub(in crate::autotune::research) fn steam() -> Steam {
    let root = tempfile::tempdir().unwrap();
    let base = std::fs::canonicalize(root.path()).unwrap().join("Steam");
    let steamapps = base.join("steamapps");
    let saves = steamapps.join(
        "compatdata/1091500/pfx/drive_c/users/steamuser/Saved Games/CD Projekt Red/Cyberpunk 2077",
    );
    let cloud = base.join("userdata/42/1091500/remote");
    let settings = steamapps.join(
        "compatdata/1091500/pfx/drive_c/users/steamuser/AppData/Local/CD Projekt Red/Cyberpunk 2077",
    );
    for dir in [saves.join("ManualSave-1"), cloud.clone(), settings.clone()] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(settings.join("UserSettings.json"), b"{}").unwrap();
    std::fs::write(steamapps.join("compatdata/1091500/version"), b"10.0-1\n").unwrap();
    let game = steamapps.join("common/Cyberpunk 2077/bin/x64");
    std::fs::create_dir_all(&game).unwrap();
    std::fs::write(game.join("Cyberpunk2077.exe"), b"MZfixture").unwrap();
    std::fs::write(steamapps.join("appmanifest_1091500.acf"),
        "\"AppState\" { \"appid\" \"1091500\" \"buildid\" \"42\" \"installdir\" \"Cyberpunk 2077\" \"StateFlags\" \"4\" }").unwrap();
    std::fs::write(
        steamapps.join("libraryfolders.vdf"),
        format!(
            "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} }}",
            base.display()
        ),
    )
    .unwrap();
    std::fs::write(saves.join("ManualSave-1/sav.dat"), b"the player's save").unwrap();
    std::fs::write(cloud.join("cloud.sav"), b"cloud copy").unwrap();
    std::fs::write(cloud.with_file_name("remotecache.vdf"), b"cloud record").unwrap();
    Steam {
        _root: root,
        steamapps,
        saves,
        cloud,
    }
}

#[test]
fn the_clients_cloud_record_changing_or_disappearing_is_a_change() {
    let steam = steam();
    let record = steam.cloud.with_file_name("remotecache.vdf");
    let rewritten = changed(&steam, |_| std::fs::write(&record, b"two").unwrap());
    assert_eq!(rewritten, Err("ProtectedStateChanged"));
    let removed = changed(&steam, |_| std::fs::remove_file(&record).unwrap());
    assert_eq!(removed, Err("ProtectedStateChanged"));
    assert_eq!(changed(&steam, |_| {}), Ok(()));
}

fn changed(steam: &Steam, edit: impl FnOnce(&Steam)) -> Result<(), &'static str> {
    let before = capture(&steam.steamapps).unwrap();
    edit(steam);
    compare(&before, &capture(&steam.steamapps).unwrap())
}

#[test]
fn an_untouched_tree_has_the_same_fingerprint_and_covers_the_saves_and_each_cloud_account() {
    let steam = steam();
    let first = capture(&steam.steamapps).unwrap();
    assert_eq!(compare(&first, &capture(&steam.steamapps).unwrap()), Ok(()));
    let labels: Vec<_> = first.roots.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(
        labels,
        ["saves", "settings", "cloud-0", "cloud-cache-0", "prefix"]
    );
    assert!(
        first
            .roots
            .iter()
            .all(|root| root.present && root.entries > 0)
    );
    // The fingerprint carries no private path.
    let text = serde_json::to_string(&first).unwrap();
    assert!(
        !text.contains("Cyberpunk 2077") && !text.contains("Steam"),
        "{text}"
    );
}

#[test]
fn cloud_accounts_are_numbered_and_nothing_derived_from_the_account_number_is_recorded() {
    let steam = steam();
    let userdata = steam.steamapps.parent().unwrap().join("userdata");
    let one = capture(&steam.steamapps).unwrap();
    std::fs::create_dir_all(userdata.join("7/1091500/remote")).unwrap();
    let two = capture(&steam.steamapps).unwrap();
    let labels: Vec<_> = two.roots.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "saves",
            "settings",
            "cloud-0",
            "cloud-cache-0",
            "cloud-1",
            "cloud-cache-1",
            "prefix"
        ]
    );
    let text = serde_json::to_string(&two).unwrap();
    for id in ["42", "7"] {
        let digest = stutter_core::hash::sha256_hex(id.as_bytes());
        assert!(!text.contains(&digest), "{text}");
    }
    // An account that appears or disappears is still a change.
    assert_eq!(compare(&one, &two), Err("ProtectedStateChanged"));
    assert_eq!(compare(&two, &one), Err("ProtectedStateChanged"));
}

#[test]
fn secondary_game_library_uses_primary_userdata_and_rejects_unreadable_accounts() {
    let steam = steam();
    let primary = steam.steamapps.parent().unwrap();
    let secondary = steam._root.path().join("secondary");
    std::fs::create_dir_all(secondary.join("steamapps")).unwrap();
    let secondary_apps = secondary.join("steamapps");
    std::fs::rename(
        steam.steamapps.join("common"),
        secondary_apps.join("common"),
    )
    .unwrap();
    std::fs::rename(
        steam.steamapps.join("appmanifest_1091500.acf"),
        secondary_apps.join("appmanifest_1091500.acf"),
    )
    .unwrap();
    std::fs::rename(
        steam.steamapps.join("compatdata"),
        secondary_apps.join("compatdata"),
    )
    .unwrap();
    std::fs::write(
        steam.steamapps.join("libraryfolders.vdf"),
        format!(
            "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{}\" }} }}",
            primary.display(),
            secondary.display()
        ),
    )
    .unwrap();
    let before = capture(&steam.steamapps).unwrap();
    assert!(before.roots.iter().all(|root| root.present));
    let relocated_save = secondary_apps.join("compatdata/1091500/pfx/drive_c/users/steamuser/Saved Games/CD Projekt Red/Cyberpunk 2077/ManualSave-1/sav.dat");
    std::fs::write(relocated_save, b"changed").unwrap();
    assert_eq!(
        compare(&before, &capture(&steam.steamapps).unwrap()),
        Err("ProtectedStateChanged")
    );
    let userdata = primary.join("userdata");
    std::fs::remove_dir_all(&userdata).unwrap();
    assert_eq!(capture(&steam.steamapps), Err("ProtectedStateUnreadable"));
}

#[test]
fn save_root_with_a_symlinked_ancestor_is_not_followed() {
    let steam = steam();
    let saved_games = steam.saves.ancestors().nth(2).unwrap();
    let moved = saved_games.with_file_name("moved-saved-games");
    std::fs::rename(saved_games, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, saved_games).unwrap();
    assert_eq!(capture(&steam.steamapps), Err("ProtectedStateUnreadable"));
}

#[test]
fn the_players_settings_and_prefix_identity_are_protected() {
    let steam = steam();
    let prefix = steam.steamapps.join("compatdata/1091500");
    let settings = prefix.join(
        "pfx/drive_c/users/steamuser/AppData/Local/CD Projekt Red/Cyberpunk 2077/UserSettings.json",
    );
    assert_eq!(
        changed(&steam, |_| std::fs::write(&settings, b"{\"a\":1}").unwrap()),
        Err("ProtectedStateChanged")
    );
    assert_eq!(
        changed(&steam, |_| std::fs::write(
            prefix.join("version"),
            b"11.0-1\n"
        )
        .unwrap()),
        Err("ProtectedStateChanged")
    );
    // A stamp replaced by a link is never read through.
    std::fs::remove_file(prefix.join("version")).unwrap();
    std::os::unix::fs::symlink(&settings, prefix.join("version")).unwrap();
    assert_eq!(capture(&steam.steamapps), Err("ProtectedStateUnreadable"));
}

#[test]
fn any_change_to_the_players_data_is_a_change_and_a_mere_touch_is_not() {
    // Rewritten with the same size: a content change, not a size change.
    assert_eq!(
        changed(&steam(), |s| std::fs::write(
            s.saves.join("ManualSave-1/sav.dat"),
            b"the player's SAVE"
        )
        .unwrap()),
        Err("ProtectedStateChanged")
    );
    // A new file, a deleted file, a new directory, and a changed cloud copy.
    assert!(
        changed(&steam(), |s| std::fs::write(s.saves.join("new.dat"), b"x")
            .unwrap())
        .is_err()
    );
    assert!(
        changed(&steam(), |s| std::fs::remove_file(
            s.saves.join("ManualSave-1/sav.dat")
        )
        .unwrap())
        .is_err()
    );
    assert!(
        changed(&steam(), |s| std::fs::create_dir(
            s.saves.join("AutoSave-1")
        )
        .unwrap())
        .is_err()
    );
    assert!(
        changed(&steam(), |s| std::fs::write(
            s.cloud.join("cloud.sav"),
            b"other"
        )
        .unwrap())
        .is_err()
    );
    // Rewriting a file with identical bytes (a touch) is not a change.
    assert_eq!(
        changed(&steam(), |s| std::fs::write(
            s.saves.join("ManualSave-1/sav.dat"),
            b"the player's save"
        )
        .unwrap()),
        Ok(())
    );
}

#[test]
fn links_are_recorded_not_followed_and_a_root_appearing_or_vanishing_is_a_change() {
    // A link is fingerprinted by where it points; swapping it is a change, and following it never
    // reads outside the root.
    let steam = steam();
    std::os::unix::fs::symlink("/etc/hostname", steam.saves.join("link")).unwrap();
    assert!(
        changed(&steam, |s| {
            std::fs::remove_file(s.saves.join("link")).unwrap();
            std::os::unix::fs::symlink("/etc/passwd", s.saves.join("link")).unwrap();
        })
        .is_err()
    );
    // The whole save directory vanishing, or the cloud directory being created, is a change.
    assert!(
        changed(&self::steam(), |s| std::fs::remove_dir_all(&s.saves)
            .unwrap())
        .is_err()
    );
    let bare = self::steam();
    std::fs::remove_dir_all(&bare.cloud).unwrap();
    assert!(changed(&bare, |s| std::fs::create_dir_all(&s.cloud).unwrap()).is_err());
    // A save root that is a file where a directory belongs cannot be fingerprinted.
    let odd = self::steam();
    std::fs::remove_dir_all(&odd.saves).unwrap();
    std::fs::write(&odd.saves, b"not a dir").unwrap();
    assert_eq!(capture(&odd.steamapps), Err("ProtectedStateUnreadable"));
}

#[test]
fn the_baseline_is_taken_once_before_any_launch_and_later_state_is_compared_with_it() {
    let steam = steam();
    let study = tempfile::tempdir().unwrap();
    std::fs::set_permissions(study.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = std::fs::File::open(study.path()).unwrap();
    let uid = crate::syscall::geteuid();
    // No baseline yet: nothing can be said to be unchanged.
    assert_eq!(
        status(&steam.steamapps, &dir, uid, &"a".repeat(64)),
        Err("ProtectedStateNotRecorded")
    );
    record_baseline(&steam.steamapps, &dir, uid, &"a".repeat(64)).unwrap();
    assert_eq!(status(&steam.steamapps, &dir, uid, &"a".repeat(64)), Ok(()));
    // The player's data changes after the baseline.
    std::fs::write(steam.saves.join("ManualSave-1/sav.dat"), b"overwritten").unwrap();
    assert_eq!(
        status(&steam.steamapps, &dir, uid, &"a".repeat(64)),
        Err("ProtectedStateChanged")
    );
    assert_eq!(
        status(&steam.steamapps, &dir, uid, &"b".repeat(64)),
        Err("ProtectedStateNotRecorded")
    );
    record_baseline(&steam.steamapps, &dir, uid, &"b".repeat(64)).unwrap();
    assert_eq!(status(&steam.steamapps, &dir, uid, &"b".repeat(64)), Ok(()));
    assert_eq!(
        status(&steam.steamapps, &dir, uid, &"a".repeat(64)),
        Err("ProtectedStateChanged")
    );
    // A restarted campaign keeps the original baseline rather than re-recording the changed state
    // (which would hide the change).
    record_baseline(&steam.steamapps, &dir, uid, &"a".repeat(64)).unwrap();
    assert_eq!(
        status(&steam.steamapps, &dir, uid, &"a".repeat(64)),
        Err("ProtectedStateChanged")
    );
    // A baseline that cannot be made stops the campaign before it starts.
    let broken = self::steam();
    std::fs::remove_dir_all(&broken.saves).unwrap();
    std::fs::write(&broken.saves, b"x").unwrap();
    let other = tempfile::tempdir().unwrap();
    std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let other_dir = std::fs::File::open(other.path()).unwrap();
    assert!(record_baseline(&broken.steamapps, &other_dir, uid, &"a".repeat(64)).is_err());
}

/// Read-only fingerprint of a real Steam library, printing only counts:
/// `STUTTER_REAL_STEAMAPPS=<steamapps> cargo test real_protected_state -- --ignored --nocapture`.
#[test]
#[ignore = "needs a real Steam library"]
fn real_protected_state() {
    let steamapps = std::env::var_os("STUTTER_REAL_STEAMAPPS").expect("set STUTTER_REAL_STEAMAPPS");
    let started = std::time::Instant::now();
    let first = capture(Path::new(&steamapps)).unwrap();
    for root in &first.roots {
        println!(
            "{}: present={} entries={} bytes={}",
            root.label, root.present, root.entries, root.bytes
        );
    }
    println!("fingerprinted in {:?}", started.elapsed());
    assert_eq!(
        compare(&first, &capture(Path::new(&steamapps)).unwrap()),
        Ok(())
    );
}

#[test]
fn the_unchanged_state_is_sealed_once_and_a_later_change_cannot_unseal_it_or_seal_a_changed_one() {
    let world = steam();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "ab".repeat(32);
    assert_eq!(
        sealed(&study, uid, &campaign),
        Err("ProtectedStateNotSealedAtFinalization")
    );
    assert_eq!(
        seal_unchanged(&world.steamapps, &study, uid, &campaign, 10),
        Err("ProtectedStateNotRecorded")
    );
    record_baseline(&world.steamapps, &study, uid, &campaign).unwrap();
    assert_eq!(
        seal_unchanged(&world.steamapps, &study, uid, &campaign, 10),
        Ok(())
    );
    assert_eq!(sealed(&study, uid, &campaign), Ok(()));
    // Sealing again is idempotent; the player later changes a save: the live comparison fails but the seal stands.
    assert_eq!(
        seal_unchanged(&world.steamapps, &study, uid, &campaign, 20),
        Ok(())
    );
    std::fs::write(world.saves.join("ManualSave-1/sav.dat"), b"edited later").unwrap();
    assert!(status(&world.steamapps, &study, uid, &campaign).is_err());
    assert_eq!(sealed(&study, uid, &campaign), Ok(()));
    // A changed state is never sealed as unchanged: a different campaign with the same changed saves cannot seal.
    let other = "cd".repeat(32);
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir2.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study2 = std::fs::File::open(dir2.path()).unwrap();
    let before = steam();
    record_baseline(&before.steamapps, &study2, uid, &other).unwrap();
    std::fs::write(before.saves.join("ManualSave-1/sav.dat"), b"changed").unwrap();
    assert!(seal_unchanged(&before.steamapps, &study2, uid, &other, 30).is_err());
    assert_eq!(
        sealed(&study2, uid, &other),
        Err("ProtectedStateNotSealedAtFinalization")
    );
}

#[test]
fn only_the_preterminal_finalization_step_may_write_the_seal() {
    // Ordinary verification must stay read-only, or a later report could create the fact it then reports.
    let report = include_str!("../runtime/research_control_report.rs");
    assert!(
        !report.contains("seal_unchanged("),
        "report verification must not seal"
    );
    let finalize = include_str!("../runtime/research_control_finalize.rs");
    assert!(
        finalize.contains("seal_unchanged("),
        "the preterminal step seals"
    );
    assert!(
        finalize.contains("protected_state_seal_sha256"),
        "and binds the digest into the decision"
    );
}

#[test]
fn a_seal_that_is_corrupt_or_unwritable_never_stands_in_for_the_unchanged_state() {
    let world = steam();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "ef".repeat(32);
    record_baseline(&world.steamapps, &study, uid, &campaign).unwrap();
    // Something of the seal's own name is already there but is not a seal: sealing again is refused, never
    // accepted because the file exists, and the digest a decision would bind is of that file, not a valid seal.
    let name =
        crate::autotune::research::report_store::baseline_name("protected-state-final", &campaign)
            .unwrap();
    std::fs::write(dir.path().join(&name), b"not json").unwrap();
    std::fs::set_permissions(
        dir.path().join(&name),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(
        seal_unchanged(&world.steamapps, &study, uid, &campaign, 10),
        Err("ProtectedStateSealMalformed")
    );
    assert_eq!(
        sealed(&study, uid, &campaign),
        Err("ProtectedStateNotSealedAtFinalization")
    );
    // A well-formed record that says the state was not unchanged is no seal either.
    std::fs::write(
        dir.path().join(&name),
        br#"{"schema":1,"unchanged":false,"sealed_unix":1}"#,
    )
    .unwrap();
    assert_eq!(
        seal_unchanged(&world.steamapps, &study, uid, &campaign, 10),
        Err("ProtectedStateSealMalformed")
    );
    // A study that cannot be written to cannot be sealed.
    let locked = tempfile::tempdir().unwrap();
    std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let locked_study = std::fs::File::open(locked.path()).unwrap();
    record_baseline(&world.steamapps, &locked_study, uid, &campaign).unwrap();
    std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let outcome = seal_unchanged(&world.steamapps, &locked_study, uid, &campaign, 10);
    std::fs::set_permissions(locked.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // Running as a user that ignores directory modes cannot show this case; everywhere else it must fail.
    if crate::syscall::geteuid() != 0 {
        assert_eq!(outcome, Err("ProtectedStateSealFailed"));
    }
}

#[test]
fn finalization_neither_discards_the_seal_result_nor_completes_without_a_valid_seal() {
    let finalize = include_str!("../runtime/research_control_finalize.rs");
    assert!(
        !finalize.contains("let _ = crate::autotune::research::protected_state::seal_unchanged"),
        "the seal result must be kept"
    );
    assert!(finalize.contains("qualified && seal_valid"));
    assert!(finalize.contains("a completed campaign needs a valid protected-state seal"));
}

#[test]
fn the_seal_carries_both_fingerprints_and_a_replay_refuses_any_substitution() {
    let world = steam();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "ab".repeat(32);
    record_baseline(&world.steamapps, &study, uid, &campaign).unwrap();
    seal_unchanged(&world.steamapps, &study, uid, &campaign, 10).unwrap();
    let seal_name =
        super::super::report_store::baseline_name("protected-state-final", &campaign).unwrap();
    let path = dir.path().join(&seal_name);
    let original: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(original["schema"], 2);
    assert_eq!(original["campaign"], campaign.as_str());
    assert!(original["final"]["roots"].is_array());
    let rewrite = |value: &serde_json::Value| {
        std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    // A different campaign's name, a different baseline digest, a substituted fingerprint, a missing fingerprint and a
    // lone boolean each fail on their own.
    let mut other_campaign = original.clone();
    other_campaign["campaign"] = "cd".repeat(32).into();
    let mut other_baseline = original.clone();
    other_baseline["baseline_sha256"] = "0".repeat(64).into();
    let mut substituted = original.clone();
    substituted["final"]["roots"][0]["sha256"] = "f".repeat(64).into();
    let mut missing = original.clone();
    missing.as_object_mut().unwrap().remove("final");
    let mut bare = original.clone();
    for field in ["final", "baseline_sha256", "campaign"] {
        bare.as_object_mut().unwrap().remove(field);
    }
    for (name, forged) in [
        ("campaign", other_campaign),
        ("baseline", other_baseline),
        ("fingerprint", substituted),
        ("missing", missing),
        ("bare", bare),
    ] {
        rewrite(&forged);
        assert_eq!(
            sealed(&study, uid, &campaign),
            Err("ProtectedStateNotSealedAtFinalization"),
            "{name}"
        );
    }
    // A seal from before the fingerprints were carried stays readable as a historical seal.
    rewrite(&serde_json::json!({ "schema": 1, "unchanged": true, "sealed_unix": 10 }));
    assert_eq!(sealed(&study, uid, &campaign), Ok(()));
    // Restored exactly, it replays; a later legitimate change of the saves does not invalidate it.
    rewrite(&original);
    std::fs::write(world.saves.join("ManualSave-1/sav.dat"), b"edited later").unwrap();
    assert_eq!(sealed(&study, uid, &campaign), Ok(()));
}

#[test]
fn a_walk_stays_with_the_directory_it_opened() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().canonicalize().unwrap();
    std::fs::create_dir(path.join("saves")).unwrap();
    std::fs::write(path.join("saves/mine"), b"1").unwrap();
    let opened = std::fs::File::open(path.join("saves")).unwrap();
    std::fs::rename(path.join("saves"), path.join("moved")).unwrap();
    std::fs::create_dir(path.join("saves")).unwrap();
    std::fs::write(path.join("saves/other"), b"2").unwrap();
    let (mut lines, mut bytes, mut budget) = (BTreeMap::new(), 0, 16);
    walk(&opened, "", 0, &mut lines, &mut bytes, &mut budget).unwrap();
    assert_eq!(lines.keys().collect::<Vec<_>>(), ["mine"]);
}
