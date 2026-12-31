use super::{fake::*, *};

/// Two threads per core: 0/4, 1/5, 2/6, 3/7.
fn siblings(cpu: u32) -> Vec<u32> {
    vec![cpu % 4, cpu % 4 + 4]
}

#[test]
fn the_competitors_get_whole_cores_never_more_than_half() {
    let game: Vec<u32> = (0..8).collect();
    assert_eq!(
        split(&game, &siblings, 4),
        Some((vec![0, 1, 4, 5], vec![2, 3, 6, 7]))
    );
    assert_eq!(
        split(&game, &siblings, 1),
        Some((vec![0, 1, 2, 4, 5, 6], vec![3, 7]))
    );
    assert_eq!(split(&[0, 4], &siblings, 4), None);
    assert_eq!(split(&game, &|_| Vec::new(), 4), None);
}

#[test]
fn the_game_is_confined_through_its_scope_and_given_back_without_a_thread_being_written() {
    let rig = Rig::new();
    let held = rig.apply().unwrap();
    assert_eq!(rig.writes(), [(SCOPE.to_owned(), vec![0, 1])]);
    assert_eq!(rig.mask(100), "0,1");
    assert!(rig.record_exists());
    // A second confinement never overwrites the first one's record.
    assert_eq!(rig.apply().err(), Some("ConfinementUnsettled"));
    drop(held);
    assert_eq!(rig.writes().last().unwrap(), &(SCOPE.to_owned(), vec![]));
    assert_eq!(rig.mask(100), "0-3");
    assert!(!rig.record_exists());
    assert_eq!(rig.settle(), Ok(Settled::Nothing));
}

/// Review of A52-01: a thread that cannot be read is not a thread that is gone.
#[test]
fn a_live_thread_whose_stat_cannot_be_read_is_not_taken_for_gone() {
    let rig = Rig::new();
    std::mem::forget(rig.apply().unwrap());
    rig.fake.lock().unwrap().keeps_masks = true;
    rig.make_stat_unreadable(100);
    assert!(rig.settle().is_err());
    assert!(rig.record_exists());
}

#[test]
fn a_killed_drivers_record_alone_settles_the_unit() {
    let rig = Rig::new();
    std::mem::forget(rig.apply().unwrap());
    assert_eq!(rig.settle(), Ok(Settled::Restored));
    assert_eq!(rig.mask(100), "0-3");
    assert!(!rig.record_exists());
}

/// A52-01: the id of a thread or a process may be another's by the time of the settlement; nothing is addressed by one.
#[test]
fn a_reused_process_id_or_a_replaced_unit_is_never_written() {
    for replaced in ["another invocation", "no such unit", "another boot"] {
        let mut rig = Rig::new();
        std::mem::forget(rig.apply().unwrap());
        match replaced {
            "another invocation" => rig.unit(|unit| unit.invocation = "beef".to_owned()),
            "no such unit" => rig.fake.lock().unwrap().unit = None,
            _ => rig.host.boot_id = "a later boot".to_owned(),
        }
        rig.fake.lock().unwrap().writes.clear();
        assert_eq!(rig.settle(), Ok(Settled::UnitGone), "{replaced}");
        assert_eq!(rig.writes(), [], "{replaced}");
        assert!(!rig.record_exists());
    }
}

#[test]
fn an_uncertain_settlement_keeps_the_record_and_blocks_the_next_confinement() {
    type Fault = fn(&mut Fake);
    let cases: [(Fault, &str, bool); 4] = [
        (
            |fake| fake.unit.as_mut().unwrap().allowed = vec![3],
            "ConfinementChangedElsewhere",
            false,
        ),
        (
            |fake| fake.read_fails = true,
            "ConfinementUnitUnreadable",
            false,
        ),
        (
            |fake| fake.clear_fails = true,
            "ConfinementNotRestored",
            true,
        ),
        // The property clears but the threads are still held: the kernel did not give the masks back.
        (
            |fake| fake.keeps_masks = true,
            "ConfinementNotRestored",
            true,
        ),
    ];
    for (fault, code, asked) in cases {
        let rig = Rig::new();
        std::mem::forget(rig.apply().unwrap());
        fault(&mut rig.fake.lock().unwrap());
        rig.fake.lock().unwrap().writes.clear();
        assert_eq!(rig.settle(), Err(code));
        assert_eq!(!rig.writes().is_empty(), asked, "{code}");
        assert!(rig.record_exists(), "{code}");
        assert!(rig.apply().is_err(), "{code}");
    }
}

#[test]
fn a_damaged_record_is_preserved_and_nothing_is_written() {
    for bytes in [&b"{\"schema\":1,\"boot"[..], b"", b"{}"] {
        let rig = Rig::new();
        std::mem::forget(rig.apply().unwrap());
        rig.fake.lock().unwrap().writes.clear();
        rig.damage_record(bytes);
        assert_eq!(rig.settle(), Err("ConfinementRecordCorrupt"));
        assert_eq!(rig.apply().err(), Some("ConfinementRecordCorrupt"));
        assert_eq!(rig.writes(), []);
        assert!(rig.record_exists());
    }
}

#[test]
fn a_request_that_is_refused_or_only_partly_applied_is_taken_back() {
    type Fault = fn(&mut Fake);
    let cases: [(Fault, &str); 3] = [
        (|fake| fake.set_fails = true, "ConfinementRefused"),
        // The unit says it is restricted but a thread of the game did not follow.
        (|fake| fake.moves_nothing = true, "ConfinementNotApplied"),
        (|fake| fake.records_nothing = true, "ConfinementNotApplied"),
    ];
    for (fault, code) in cases {
        let rig = Rig::new();
        fault(&mut rig.fake.lock().unwrap());
        assert_eq!(rig.apply().err(), Some(code));
        assert_eq!(rig.mask(100), "0-3", "{code}");
        assert!(!rig.record_exists(), "{code}");
    }
}

#[test]
fn nothing_is_asked_unless_the_scope_is_the_games_own_and_unrestricted() {
    type Fault = fn(&mut Fake);
    let cases: [(Fault, &str); 4] = [
        (
            |fake| fake.name = "session-3.scope".to_owned(),
            "ConfinementNotTheGamesScope",
        ),
        (
            |fake| fake.name = "app-steam-app999-1.scope".to_owned(),
            "ConfinementNotTheGamesScope",
        ),
        (
            |fake| fake.unit.as_mut().unwrap().cpuset = false,
            "ConfinementCpusetNotDelegated",
        ),
        (
            |fake| fake.unit.as_mut().unwrap().allowed = vec![2],
            "ConfinementAlreadyRestricted",
        ),
    ];
    for (fault, code) in cases {
        let rig = Rig::new();
        fault(&mut rig.fake.lock().unwrap());
        assert_eq!(rig.apply().err(), Some(code));
        assert_eq!(rig.writes(), [], "{code}");
        assert!(!rig.record_exists(), "{code}");
    }
    let rig = Rig::new();
    let mut game = rig.game();
    game.start_ticks += 1;
    assert_eq!(
        Confinement::apply(&rig.host, &rig.dir(), "s", 1, &game, &[0]).err(),
        Some("ConfinementGameChanged")
    );
    assert_eq!(rig.writes(), []);
}

/// A52-01: a thread that started under the restriction and pinned itself keeps its own mask, and so does anything the
/// settlement did not record; the property alone is cleared.
#[test]
fn a_52_01_a_self_pinned_later_thread_is_left_as_it_chose() {
    let rig = Rig::new();
    std::mem::forget(rig.apply().unwrap());
    rig.add_thread(101, "1");
    assert_eq!(rig.settle(), Ok(Settled::Restored));
    assert_eq!(rig.mask(101), "1");
}

#[test]
fn an_unreadable_tree_is_never_confined() {
    let rig = Rig::new();
    rig.make_mask_unreadable(100);
    assert_eq!(rig.apply().err(), Some("ConfinementTreeUnknown"));
    assert_eq!(rig.writes(), []);
    assert!(!rig.record_exists());
}

/// A52-01: a campaign does not finish past a restriction it cannot show to be off.
#[test]
fn a_recorded_restriction_holds_the_campaign_until_it_is_settled() {
    let dir = tempfile::tempdir().unwrap();
    let held = std::fs::File::open(dir.path()).unwrap();
    let unreachable = |_: &crate::autotune::research::ResearchIntentV1| {
        Err::<ConfineHost, _>(anyhow::anyhow!("no manager"))
    };
    assert_eq!(settle_recorded(&held, unreachable), Ok(()));
    std::fs::write(dir.path().join(RECORD_FILE), b"{}").unwrap();
    assert_eq!(
        settle_recorded(&held, unreachable),
        Err("ConfinementIntentUnreadable")
    );
    assert!(dir.path().join(RECORD_FILE).exists());
}

#[test]
fn an_earlier_boots_record_is_cleared_without_a_manager() {
    let dir = tempfile::tempdir().unwrap();
    let held = std::fs::File::open(dir.path()).unwrap();
    let record = serde_json::json!({
        "schema": RECORD_SCHEMA, "boot_id": "an earlier boot", "study_sha256": "s", "attempt": 1,
        "unit": "app-steam-app1091500-1.scope", "invocation": "i", "applied": [0], "before": [],
    });
    use std::os::unix::fs::PermissionsExt;
    let path = dir.path().join(RECORD_FILE);
    std::fs::write(&path, record.to_string()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let settled = settle_recorded(&held, |_| Err(anyhow::anyhow!("no manager")));
    assert_eq!(settled, Ok(()));
    assert!(!path.exists());
}
