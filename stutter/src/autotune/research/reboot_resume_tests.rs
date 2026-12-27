use std::{fs, fs::File, os::unix::fs::PermissionsExt};

use super::*;

fn private(path: &std::path::Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

/// A closed lease: the controller's campaign directory with no campaign in it.
pub(super) fn empty_lease() -> (tempfile::TempDir, File) {
    let root = tempfile::tempdir().unwrap();
    private(root.path(), 0o700);
    let dir = File::open(root.path()).unwrap();
    (root, dir)
}

/// A campaign that was authorized and has no attempt yet, plus one file standing for its sealed records.
fn campaign() -> (tempfile::TempDir, File) {
    let root = tempfile::tempdir().unwrap();
    private(root.path(), 0o700);
    for (name, body) in [("intent.json", "{}"), ("ledger-record.json", "[1]")] {
        fs::write(root.path().join(name), body).unwrap();
        private(&root.path().join(name), 0o600);
    }
    fs::create_dir(root.path().join("studies")).unwrap();
    private(&root.path().join("studies"), 0o700);
    let dir = File::open(root.path()).unwrap();
    (root, dir)
}

fn boot(id: &str) -> Observed {
    Observed {
        boot_id: id.into(),
        binary_sha256: "b".repeat(64),
        system_generation: "/nix/store/system".into(),
        game_running: false,
        worker_tokens: 0,
    }
}

fn uid() -> u32 {
    crate::syscall::geteuid()
}

#[test]
fn a_record_is_verified_only_after_a_reboot_on_the_same_build_and_only_in_that_boot() {
    let (root, dir) = campaign();
    let record = checkpoint(&dir, uid(), &boot("a"), "new cohort", 10).unwrap();
    assert_eq!((record.sequence, record.files.len()), (1, 2));
    assert!(verify(&dir, uid(), &boot("a")).is_err(), "no reboot yet");
    let mut other = boot("b");
    other.binary_sha256 = "c".repeat(64);
    assert!(verify(&dir, uid(), &other).is_err());
    let mut moved = boot("b");
    moved.system_generation = "/nix/store/other".into();
    assert!(verify(&dir, uid(), &moved).is_err());

    fs::write(root.path().join("later.json"), "x").unwrap();
    let verified = verify(&dir, uid(), &boot("b")).unwrap();
    assert_eq!(
        (verified.sealed_files, verified.added),
        (2, vec!["later.json".to_owned()])
    );
    assert!(
        verify(&dir, uid(), &boot("b")).is_ok(),
        "repeating is harmless"
    );
    assert!(
        verify(&dir, uid(), &boot("c")).is_err(),
        "a second reboot nobody recorded is ambiguous"
    );
}

#[test]
fn several_reboots_chain_one_record_a_boot() {
    let (_root, dir) = campaign();
    checkpoint(&dir, uid(), &boot("a"), "", 10).unwrap();
    assert!(checkpoint(&dir, uid(), &boot("a"), "", 11).is_err());
    verify(&dir, uid(), &boot("b")).unwrap();
    let second = checkpoint(&dir, uid(), &boot("b"), "", 12).unwrap();
    assert_eq!(second.sequence, 2);
    assert_ne!(second.previous_sha256, "0".repeat(64));
    assert_eq!(verify(&dir, uid(), &boot("c")).unwrap().sequence, 2);
}

#[test]
fn a_changed_removed_torn_or_foreign_record_refuses() {
    let (root, dir) = campaign();
    checkpoint(&dir, uid(), &boot("a"), "", 10).unwrap();
    let sealed = root.path().join("ledger-record.json");
    fs::write(&sealed, "[2]").unwrap();
    assert!(verify(&dir, uid(), &boot("b")).is_err());
    fs::remove_file(&sealed).unwrap();
    assert!(verify(&dir, uid(), &boot("b")).is_err());
    fs::write(&sealed, "[1]").unwrap();

    let record = root.path().join(RECORD_DIR).join("resume-0001.json");
    let good = fs::read(&record).unwrap();
    fs::write(&record, &good[..good.len() / 2]).unwrap();
    assert!(verify(&dir, uid(), &boot("b")).is_err(), "torn");
    fs::write(&record, &good).unwrap();

    fs::write(root.path().join("intent.json"), "{ }").unwrap();
    assert!(verify(&dir, uid(), &boot("b")).is_err(), "foreign intent");
    fs::write(root.path().join("intent.json"), "{}").unwrap();
    verify(&dir, uid(), &boot("b")).unwrap();
}

#[test]
fn nothing_is_recorded_while_work_is_outstanding() {
    let (root, dir) = campaign();
    let mut game = boot("a");
    game.game_running = true;
    assert!(checkpoint(&dir, uid(), &game, "", 10).is_err());
    let mut held = boot("a");
    held.worker_tokens = 1;
    assert!(checkpoint(&dir, uid(), &held, "", 10).is_err());

    // A study that started but has no verifiable report.
    let study = root.path().join("studies/0123456789abcdef");
    fs::create_dir_all(&study).unwrap();
    private(&study, 0o700);
    assert!(checkpoint(&dir, uid(), &boot("a"), "", 10).is_err());
    fs::remove_dir_all(&study).unwrap();

    let owner = File::open(root.path()).unwrap();
    assert!(crate::syscall::flock_exclusive_nonblocking(
        std::os::fd::AsFd::as_fd(&owner)
    ));
    assert!(
        checkpoint(&dir, uid(), &boot("a"), "", 10).is_err(),
        "in use"
    );
    drop(owner);
    assert!(!root.path().join(RECORD_DIR).exists());
    checkpoint(&dir, uid(), &boot("a"), "", 10).unwrap();
}

#[test]
fn a_record_written_on_a_boot_that_never_verified_the_previous_one_is_refused() {
    let (_root, dir) = campaign();
    checkpoint(&dir, uid(), &boot("a"), "", 10).unwrap();
    // Boot b arrives and a second record is attempted without verifying the first: the a-to-b transition would go unseen.
    assert!(checkpoint(&dir, uid(), &boot("b"), "", 11).is_err());
    verify(&dir, uid(), &boot("b")).unwrap();
    checkpoint(&dir, uid(), &boot("b"), "", 12).unwrap();
    // Verified in b, but now the machine is on c: a third record needs the second verified in c first.
    assert!(checkpoint(&dir, uid(), &boot("c"), "", 13).is_err());
}

#[test]
fn a_chain_with_an_unverified_or_mismatched_transition_cannot_vouch_for_the_latest_check() {
    let (root, dir) = campaign();
    checkpoint(&dir, uid(), &boot("a"), "", 10).unwrap();
    verify(&dir, uid(), &boot("b")).unwrap();
    checkpoint(&dir, uid(), &boot("b"), "", 11).unwrap();
    let records = root.path().join(RECORD_DIR);
    let arrived = records.join("resume-0001.arrived.json");
    let good = fs::read(&arrived).unwrap();
    // The first transition's arrival is gone: the later boots' check must not stand on it.
    fs::remove_file(&arrived).unwrap();
    assert!(verify(&dir, uid(), &boot("c")).is_err());
    // An arrival naming a different boot than the one the next record was written in is the same break.
    fs::write(
        &arrived,
        String::from_utf8(good.clone())
            .unwrap()
            .replace("\"b\"", "\"z\""),
    )
    .unwrap();
    private(&arrived, 0o600);
    assert!(verify(&dir, uid(), &boot("c")).is_err());
    fs::write(&arrived, good).unwrap();
    private(&arrived, 0o600);
    assert_eq!(verify(&dir, uid(), &boot("c")).unwrap().sequence, 2);
}

/// The host is read only once the campaign is locked: a controller cannot start between the reading and the record.
#[test]
fn the_host_is_observed_only_while_the_campaign_lock_is_held() {
    let (_root, dir) = campaign();
    let seen = std::cell::Cell::new(0);
    let observe = || {
        seen.set(seen.get() + 1);
        assert!(
            lock(&dir, uid()).is_err(),
            "the campaign was not locked while the host was read"
        );
        Ok(boot("a"))
    };
    let (_lease_root, lease) = empty_lease();
    checkpoint_observing(&dir, &lease, uid(), &observe, "", 10).unwrap();
    assert_eq!(seen.get(), 1);
    let observe_b = || {
        seen.set(seen.get() + 1);
        assert!(lock(&dir, uid()).is_err());
        Ok(boot("b"))
    };
    verify_observing(&dir, &lease, uid(), &observe_b, false).unwrap();
    assert_eq!(seen.get(), 2);
    // An unreadable host refuses and records nothing.
    let failing = || Err(anyhow::anyhow!("host unreadable"));
    assert!(checkpoint_observing(&dir, &lease, uid(), &failing, "", 11).is_err());
    assert!(
        lock(&dir, uid()).is_ok(),
        "the lock is released after a refusal"
    );
}

/// A51-04: a changed build or system is not silently continued and does not block for ever. The owner closes the cohort,
/// settlement is still proved, and the record and its evidence stay.
#[test]
fn a_changed_system_closes_the_cohort_only_when_the_owner_says_so() {
    let (root, dir) = campaign();
    checkpoint(&dir, uid(), &boot("a"), "new kernel", 10).unwrap();
    let mut changed = boot("b");
    changed.system_generation = "/nix/store/other".into();
    changed.binary_sha256 = "c".repeat(64);
    let (_lease_root, lease) = empty_lease();
    let run = |observed: &Observed, close| {
        verify_observing(&dir, &lease, uid(), &|| Ok(observed.clone()), close)
    };
    let refused = run(&changed, false).expect_err("not continued on its own");
    assert!(refused.to_string().contains("--close-cohort"), "{refused}");
    let mut unsettled = changed.clone();
    unsettled.worker_tokens = 1;
    assert!(run(&unsettled, true).is_err(), "settlement is still owed");
    let closed = run(&changed, true).unwrap();
    assert_eq!(closed.changed, ["binary", "system generation"]);
    assert!(root.path().join("reboot/resume-0001.json").exists());
    let arrived = fs::read_to_string(root.path().join("reboot/resume-0001.arrived.json")).unwrap();
    assert!(arrived.contains("system generation"), "{arrived}");
}
