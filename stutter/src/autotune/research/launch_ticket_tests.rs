use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;

fn fixture() -> (tempfile::TempDir, ResearchIntentV1, AttemptSlot) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut intent = super::super::tests::intent();
    intent.uid = crate::syscall::geteuid();
    let slot = AttemptSlot {
        study_sha256: "e".repeat(64),
        context_sha256: "f".repeat(64),
        index: 0,
        arm: intent.tools[0].source,
        attempt: 0,
    };
    (dir, intent, slot)
}

fn fd(dir: &tempfile::TempDir) -> OwnedFd {
    crate::syscall::open_dir_no_symlinks(dir.path()).unwrap()
}

#[test]
fn ticket_binds_exact_game_tool_session_attempt_and_steam_verb_then_cannot_replay() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(
        fd(&dir),
        &intent,
        &slot,
        SteamVerb::WaitForExitAndRun,
        11,
        60,
    )
    .unwrap();
    assert_eq!(ticket.uid, intent.uid);
    assert_eq!(ticket.steam_app_id, 1_091_500);
    assert_eq!(ticket.game_build_id, intent.build_id);
    assert_eq!(ticket.tool, intent.tools[0]);
    assert_eq!(
        ticket.steam_client_identity_sha256,
        intent.steam_client.identity_sha256
    );
    assert_eq!(
        ticket.steam_process,
        intent.steam_client.process.clone().unwrap()
    );
    assert_eq!(ticket.verb, SteamVerb::WaitForExitAndRun);
    assert_eq!(ticket.boot_id, intent.boot_id);
    assert_eq!(ticket.session_id, intent.session_id);

    let expected = binding(&intent, &slot, SteamVerb::WaitForExitAndRun).unwrap();
    let consumed = consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).unwrap();
    assert_eq!(consumed, ticket);
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).is_err());
    // The campaign's own replay probe: refused as already used, nothing changed. An expired ticket proves nothing.
    let attempt = std::fs::File::open(dir.path()).unwrap();
    let replayed = replay_consumed(&attempt, expected.uid, 12).expect("a consumed ticket");
    assert!(replayed.refused_as_used && replayed.entries_unchanged);
    assert!(replay_consumed(&attempt, expected.uid, 10_000).is_none());
    assert!(
        dir.path()
            .join(format!("used-{}", ticket.ticket_id))
            .is_file()
    );
}

#[test]
fn retirement_blocks_unclaimed_tickets_and_refuses_an_existing_claim() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    retire_unclaimed_tickets(
        fd(&dir),
        intent.uid,
        std::slice::from_ref(&ticket.ticket_id),
    )
    .unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).is_err());

    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).unwrap();
    assert!(
        retire_unclaimed_tickets(
            fd(&dir),
            intent.uid,
            std::slice::from_ref(&ticket.ticket_id)
        )
        .is_err()
    );
}

#[test]
fn claimed_ticket_requires_verified_process_and_worker_settlement() {
    let (dir, intent, slot) = fixture();
    let used = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let unused = issue_launch_ticket(
        fd(&dir),
        &intent,
        &slot,
        SteamVerb::WaitForExitAndRun,
        11,
        60,
    )
    .unwrap();
    let binding = binding(&intent, &slot, SteamVerb::Run).unwrap();
    consume_launch_ticket(fd(&dir), &used.ticket_id, &binding, 12).unwrap();
    let ids = [used.ticket_id.clone(), unused.ticket_id.clone()];
    for (process_settled, worker_settled) in [(false, true), (true, false)] {
        let result = retire_tickets(fd(&dir), intent.uid, &ids, &mut |_, ticket| {
            anyhow::ensure!(ticket == &used, "ticket differs from frozen claim");
            anyhow::ensure!(process_settled && worker_settled, "settlement not verified");
            Ok(())
        });
        assert!(result.is_err());
        assert!(
            !dir.path()
                .join(format!("used-{}", unused.ticket_id))
                .exists()
        );
    }
    let guards = retire_tickets(fd(&dir), intent.uid, &ids, &mut |_, ticket| {
        anyhow::ensure!(ticket == &used, "ticket differs from frozen claim");
        Ok("independent-settlement-fixture")
    })
    .unwrap();
    assert_eq!(guards, ["independent-settlement-fixture"]);
    assert_eq!(
        std::fs::read(dir.path().join(format!("used-{}", unused.ticket_id))).unwrap(),
        b"revoked-v1"
    );
}

#[test]
fn retirement_covers_partial_ticket_files_and_rejects_orphan_claims() {
    let (dir, intent, _) = fixture();
    let id = "a".repeat(64);
    std::fs::write(dir.path().join(format!("ticket-{id}.json")), b"partial").unwrap();
    retire_unclaimed_tickets(fd(&dir), intent.uid, std::slice::from_ref(&id)).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join(format!("used-{id}"))).unwrap(),
        b"revoked-v1"
    );

    let (dir, intent, _) = fixture();
    std::fs::write(dir.path().join(format!("used-{id}")), b"claimed").unwrap();
    assert!(retire_unclaimed_tickets(fd(&dir), intent.uid, std::slice::from_ref(&id)).is_err());
}

#[test]
fn retirement_refuses_a_missing_issued_ticket_without_claiming_the_other() {
    let (dir, intent, slot) = fixture();
    let first = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let second = issue_launch_ticket(
        fd(&dir),
        &intent,
        &slot,
        SteamVerb::WaitForExitAndRun,
        11,
        60,
    )
    .unwrap();
    std::fs::remove_file(dir.path().join(format!("ticket-{}.json", second.ticket_id))).unwrap();
    assert!(
        retire_unclaimed_tickets(
            fd(&dir),
            intent.uid,
            &[first.ticket_id.clone(), second.ticket_id],
        )
        .is_err()
    );
    assert!(
        !dir.path()
            .join(format!("used-{}", first.ticket_id))
            .exists()
    );
}

#[test]
fn concurrent_retirement_and_dispatch_cannot_both_win() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    let retire_dir = fd(&dir);
    let consume_dir = fd(&dir);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let other = barrier.clone();
    let uid = intent.uid;
    let retire_id = ticket.ticket_id.clone();
    let thread = std::thread::spawn(move || {
        other.wait();
        retire_unclaimed_tickets(retire_dir, uid, &[retire_id]).is_ok()
    });
    barrier.wait();
    let consumed = consume_launch_ticket(consume_dir, &ticket.ticket_id, &expected, 12).is_ok();
    let retired = thread.join().unwrap();
    assert_ne!(retired, consumed);
}

#[test]
fn wrong_user_app_build_tool_boot_session_verb_and_attempt_are_rejected_without_claiming() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    let mut variants = Vec::new();
    let mut wrong = expected.clone();
    wrong.uid += 1;
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.steam_app_id = 1;
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.game_build_id += 1;
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.tool.identity_sha256 = "a".repeat(64);
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.steam_client_identity_sha256 = "b".repeat(64);
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.steam_process.steam_start_ticks += 1;
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.steam_process.logged_in = false;
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.boot_id = "other-boot".into();
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.session_id = "other-session".into();
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.verb = SteamVerb::WaitForExitAndRun;
    variants.push(wrong);
    let mut wrong = expected.clone();
    wrong.attempt_sha256 = "b".repeat(64);
    variants.push(wrong);
    for wrong in variants {
        assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &wrong, 12).is_err());
    }
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).is_ok());
}

#[test]
fn expired_ticket_cannot_be_used_and_bad_ids_cannot_escape_the_ticket_directory() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 71).is_err());
    assert!(consume_launch_ticket(fd(&dir), "../outside", &expected, 12).is_err());
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).is_ok());
}

#[test]
fn symlink_ticket_and_excessive_lifetime_fail_closed() {
    let (dir, intent, slot) = fixture();
    assert!(issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 301).is_err());
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let name = format!("ticket-{}.json", ticket.ticket_id);
    let target = dir.path().join("target");
    std::fs::write(&target, serde_json::to_vec(&ticket).unwrap()).unwrap();
    std::fs::remove_file(dir.path().join(&name)).unwrap();
    symlink(target, dir.path().join(&name)).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).is_err());
}

#[test]
fn ticket_wire_contains_only_closed_authority_bindings() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let text = serde_json::to_string(&ticket).unwrap();
    for forbidden in ["path", "command", "environment", "prefix", "executable"] {
        assert!(!text.contains(forbidden));
    }
    let wrong_app: ResearchLaunchTicketV1 =
        serde_json::from_str(&text.replace("\"steam_app_id\":1091500", "\"steam_app_id\":1"))
            .unwrap();
    assert!(validate_ticket(&wrong_app, 12).is_err());
    let mut unknown = serde_json::to_value(ticket).unwrap();
    unknown["command"] = "arbitrary".into();
    assert!(serde_json::from_value::<ResearchLaunchTicketV1>(unknown).is_err());
}

#[test]
fn unqualified_or_destructive_proton_verbs_are_rejected() {
    for verb in [
        "setup",
        "destroyprefix",
        "runinprefix",
        "getnativepath",
        "getcompatpath",
    ] {
        assert!(serde_json::from_value::<SteamVerb>(serde_json::json!(verb)).is_err());
        assert!(SteamVerb::from_steam_argument(verb).is_none());
    }
    for verb in [SteamVerb::Run, SteamVerb::WaitForExitAndRun] {
        assert_eq!(
            SteamVerb::from_steam_argument(verb.as_steam_argument()),
            Some(verb)
        );
    }
    assert!(SteamVerb::from_steam_argument("wait_for_exit_and_run").is_none());
}

#[test]
fn repeated_retirement_is_idempotent_and_survives_a_torn_revocation_marker() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let ids = [ticket.ticket_id.clone()];
    retire_unclaimed_tickets(fd(&dir), intent.uid, &ids).unwrap();
    retire_unclaimed_tickets(fd(&dir), intent.uid, &ids).unwrap();
    let marker = dir.path().join(format!("used-{}", ticket.ticket_id));
    assert_eq!(std::fs::read(&marker).unwrap(), b"revoked-v1");

    // Crash after the O_EXCL create and a partial write: still ours, still blocking.
    std::fs::write(&marker, b"revok").unwrap();
    retire_unclaimed_tickets(fd(&dir), intent.uid, &ids).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    assert!(consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12).is_err());

    // A created-but-empty marker may belong to a live dispatcher claim: refused, not adopted.
    std::fs::write(&marker, b"").unwrap();
    assert!(retire_unclaimed_tickets(fd(&dir), intent.uid, &ids).is_err());
}

/// What a crash can leave of each write: a ticket cut short is never claimable, and a claim marker cut short still
/// blocks a second claim and is never read as "nobody claimed it".
#[test]
fn every_torn_state_of_publishing_and_claiming_a_ticket_fails_closed() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    let path = dir.path().join(format!("ticket-{}.json", ticket.ticket_id));
    let marker = dir.path().join(format!("used-{}", ticket.ticket_id));
    let whole = std::fs::read(&path).unwrap();
    let claim = || consume_launch_ticket(fd(&dir), &ticket.ticket_id, &expected, 12);
    let live = || has_live_claim(&std::fs::File::from(fd(&dir)), intent.uid);

    for cut in [0, 1, whole.len() / 2, whole.len() - 1] {
        std::fs::write(&path, &whole[..cut]).unwrap();
        assert!(claim().is_err(), "a ticket of {cut} bytes was claimed");
        assert!(!marker.exists(), "a ticket of {cut} bytes left a claim");
    }
    std::fs::write(&path, &whole).unwrap();
    assert!(!live().unwrap());
    assert_eq!(claim().unwrap(), ticket);
    let digest = std::fs::read(&marker).unwrap();
    assert!(live().unwrap());

    for cut in [0, 1, digest.len() / 2, digest.len()] {
        std::fs::write(&marker, &digest[..cut]).unwrap();
        assert!(claim().is_err(), "claimed again over {cut} marker bytes");
        assert_eq!(std::fs::read(&marker).unwrap(), &digest[..cut]);
        match cut {
            0 => assert!(live().is_err(), "an empty marker is ambiguous"),
            _ => assert!(live().unwrap()),
        }
    }
}

/// A writer that stopped before the rename leaves only its temporary: it is no ticket and no claim, a lost claim
/// leaves none behind, and retirement removes its own.
#[test]
fn an_unpublished_temporary_is_neither_a_ticket_nor_a_claim() {
    let (dir, intent, slot) = fixture();
    let ticket = issue_launch_ticket(fd(&dir), &intent, &slot, SteamVerb::Run, 11, 60).unwrap();
    let id = ticket.ticket_id.clone();
    let ids = [id.clone()];
    let expected = binding(&intent, &slot, SteamVerb::Run).unwrap();
    let attempt = std::fs::File::from(fd(&dir));
    let torn = |name: String| {
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.path().join(name))
            .unwrap();
        std::io::Write::write_all(&mut file, b"rev").unwrap();
    };

    torn(format!(".claim-{id}.tmp"));
    assert!(!has_live_claim(&attempt, intent.uid).unwrap());
    // The claim of a crashed dispatcher stays refused, and retirement still seals the ticket.
    assert!(consume_launch_ticket(fd(&dir), &id, &expected, 12).is_err());
    torn(format!(".revoke-{id}.tmp"));
    retire_unclaimed_tickets(fd(&dir), intent.uid, &ids).unwrap();
    let marker = dir.path().join(format!("used-{id}"));
    assert_eq!(std::fs::read(&marker).unwrap(), REVOKED_MARKER);
    assert!(!dir.path().join(format!(".revoke-{id}.tmp")).exists());

    std::fs::remove_file(dir.path().join(format!(".claim-{id}.tmp"))).unwrap();
    assert!(consume_launch_ticket(fd(&dir), &id, &expected, 12).is_err());
    assert!(!dir.path().join(format!(".claim-{id}.tmp")).exists());
}
