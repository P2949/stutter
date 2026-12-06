use std::{os::unix::fs::PermissionsExt, path::PathBuf};

use super::*;
use crate::autotune::research::{
    ProtonSource, ResearchJournal, ResearchTool,
    dispatch_context::{ArmSpec, DispatchContextV1, arm_attempt_in_root},
    driver::{ClaimSettlementGuard, ClaimSettlementVerifier},
    launch_txn::UnitState,
};

const OLD_BOOT: &str = "boot-1";
const INVOCATION: &str = "0123456789abcdef0123456789abcdef";

fn private(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

struct NoClaims;
impl ClaimSettlementVerifier for NoClaims {
    fn verify_process(
        &mut self,
        _: &File,
        _: &DispatchContextV1,
        _: &crate::autotune::research::launch_ticket::ResearchLaunchTicketV1,
    ) -> anyhow::Result<Box<dyn ClaimSettlementGuard>> {
        anyhow::bail!("historical settlement never verifies a claim")
    }
    fn verify_worker(
        &mut self,
        _: &DispatchContextV1,
    ) -> anyhow::Result<Box<dyn ClaimSettlementGuard>> {
        anyhow::bail!("historical settlement never verifies a claim")
    }
}

/// What the present host says about everything the old boot started.
#[derive(Clone, Copy)]
pub(crate) struct Now {
    pub(crate) unit: Option<UnitState>,
    invocation: &'static str,
    pub(crate) process_tree: Option<bool>,
    pub(crate) tokens: Option<usize>,
    restored: Option<bool>,
}

impl Now {
    pub(crate) fn quiet() -> Self {
        Self {
            unit: Some(UnitState::Absent),
            invocation: INVOCATION,
            process_tree: Some(true),
            tokens: Some(0),
            restored: Some(true),
        }
    }

    pub(crate) fn witnesses(self) -> RecoveryWitnesses {
        let unavailable = || anyhow::anyhow!("witness unavailable");
        RecoveryWitnesses {
            unit_state: Box::new(move |_| self.unit.ok_or_else(unavailable)),
            unit_invocation: Box::new(move |_| Ok(Some(self.invocation.into()))),
            process_tree_settled: Box::new(move |_, _| self.process_tree.ok_or_else(unavailable)),
            outstanding_worker_tokens: Box::new(move || self.tokens.ok_or_else(unavailable)),
            transactions_restored: Box::new(move || self.restored.ok_or_else(unavailable)),
            claim_verifier: Box::new(NoClaims),
        }
    }
}

pub(crate) struct Fixture {
    _lease_tmp: tempfile::TempDir,
    _study_tmp: tempfile::TempDir,
    pub(crate) lease_path: PathBuf,
    pub(crate) study: PathBuf,
    pub(crate) campaign: PathBuf,
    uid: u32,
    pub(crate) intent: ResearchIntentV1,
}

fn sha(bytes: &[u8]) -> String {
    stutter_core::hash::sha256_hex(bytes)
}

fn write_private(path: &Path, bytes: &[u8]) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// The phase-by-phase chain exactly as the old build wrote it: a schema-1 header with no `fault_obligations`, then one event per
/// transition naming the hash of the record before it.
fn write_chain(lease: &Path, intent: &ResearchIntentV1, facts: &CampaignFacts, phases: &[&str]) {
    let facts_sha = sha(&serde_json::to_vec(facts).unwrap());
    let header = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "intent": intent,
        "intent_sha256": intent.digest().unwrap(),
        "facts": facts,
        "facts_sha256": facts_sha,
        "peer_pid": 123,
        "peer_start_ticks": 456,
        "admitted_unix_seconds": 11,
    }))
    .unwrap();
    write_private(&lease.join("intent.json"), &header);
    let mut previous = sha(&header);
    let mut from = "requested";
    for (index, to) in phases.iter().enumerate() {
        let event = serde_json::to_vec(&serde_json::json!({
            "sequence": index + 1,
            "from": from,
            "to": to,
            "previous_sha256": previous,
            "at_unix_seconds": 100 + index as u64,
        }))
        .unwrap();
        write_private(&lease.join(format!("event-{:04}.json", index + 1)), &event);
        previous = sha(&event);
        from = to;
    }
}

fn facts_of(intent: &ResearchIntentV1) -> CampaignFacts {
    let mut tools = intent.tools.clone();
    // The lease canonicalises the tool inventory before it hashes the facts; so does the old build.
    tools.sort_by_key(|tool| tool.source);
    CampaignFacts {
        uid: intent.uid,
        boot_id: intent.boot_id.clone(),
        session_id: intent.session_id.clone(),
        study_root: intent.study_root,
        steam_client: intent.steam_client.clone(),
        source_sha256: intent.source_sha256.clone(),
        policy_sha256: intent.policy_sha256.clone(),
        game_executable_sha256: intent.game_executable_sha256.clone(),
        launcher_executable_sha256: intent.launcher_executable_sha256.clone(),
        build_id: intent.build_id,
        tools,
        validation_override_present: false,
        mutable_action_present: false,
    }
}

const LAUNCHED: [&str; 4] = ["preflight", "prepared", "await_safe_window", "launching"];

fn fixture(boot: &str, record_boot: &str) -> Fixture {
    let (lease_tmp, study_tmp) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    private(lease_tmp.path());
    private(study_tmp.path());
    let study = std::fs::canonicalize(study_tmp.path()).unwrap();
    let meta = std::fs::metadata(&study).unwrap();
    let uid = crate::syscall::geteuid();
    let mut intent = crate::autotune::research::tests::intent();
    intent.uid = uid;
    intent.boot_id = boot.into();
    intent.max_attempts = 4;
    intent.study_root = Some(crate::autotune::research::StudyRootIdentity {
        device: meta.dev(),
        inode: meta.ino(),
    });
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    let facts = facts_of(&intent);
    let lease_path = lease_tmp.path().join("research-campaign");
    std::fs::create_dir(&lease_path).unwrap();
    private(&lease_path);
    write_chain(&lease_path, &intent, &facts, &LAUNCHED);

    let digest = intent.digest().unwrap();
    let campaign = study.join(&digest[..16]);
    std::fs::create_dir(&campaign).unwrap();
    private(&campaign);
    write_private(
        &campaign.join("intent.json"),
        &serde_json::to_vec(&intent).unwrap(),
    );
    for name in ["journal", "dispatch", "evidence"] {
        std::fs::create_dir(campaign.join(name)).unwrap();
        private(&campaign.join(name));
    }
    let schedule = crate::autotune::research::driver::build_schedule(&intent).unwrap();
    let journal_fd = crate::syscall::open_dir_no_symlinks(&campaign.join("journal")).unwrap();
    let mut journal = ResearchJournal::open(journal_fd, uid, schedule).unwrap();
    let slot = journal.start().unwrap();
    drop(journal);
    let dispatch =
        File::from(crate::syscall::open_dir_no_symlinks(&campaign.join("dispatch")).unwrap());
    let spec = ArmSpec {
        tool_dir: "/nix/store/x-proton".into(),
        study_compat_data: study.join("compatdata/ge"),
        arm_env: Default::default(),
        steamapps: "/steamapps".into(),
        proton_manifest: "/nix/store/x-proton-lab.json".into(),
    };
    let context = arm_attempt_in_root(&dispatch, &intent, &slot, spec, (100, 120)).unwrap();
    let attempt = campaign.join("dispatch").join(slot.dir_name());
    let unit = launch_unit_name(&digest, slot.index, slot.attempt).unwrap();
    let phase = |boot: &str| {
        serde_json::to_vec(
            &serde_json::json!({"schema_version": 1, "boot_id": boot, "unit_name": unit}),
        )
        .unwrap()
    };
    write_private(
        &attempt.join("launch-prepared-v1.json"),
        &phase(record_boot),
    );
    write_private(&attempt.join("launch-sent-v1.json"), &phase(record_boot));
    write_private(
        &attempt.join("launch-outcome-v1.json"),
        &serde_json::to_vec(&serde_json::json!({
            "schema_version": 1, "boot_id": record_boot, "unit_name": unit,
            "outcome": "running", "invocation_id": INVOCATION,
        }))
        .unwrap(),
    );
    write_private(
        &attempt.join("launch-requested"),
        &serde_json::to_vec(&serde_json::json!({
            "schema_version": 1, "boot_id": record_boot, "requested_boot_ticks": 5,
        }))
        .unwrap(),
    );
    for ticket in context.tickets.values() {
        let bytes = std::fs::read(attempt.join(format!("ticket-{ticket}.json"))).unwrap();
        write_private(
            &attempt.join(format!("used-{ticket}")),
            stutter_core::hash::sha256_hex(&bytes).as_bytes(),
        );
    }
    Fixture {
        _lease_tmp: lease_tmp,
        _study_tmp: study_tmp,
        lease_path,
        study,
        campaign,
        uid,
        intent,
    }
}

use std::os::unix::fs::MetadataExt;

pub(crate) fn historical() -> Fixture {
    fixture(OLD_BOOT, OLD_BOOT)
}

fn open(path: &Path) -> File {
    File::from(crate::syscall::open_dir_no_symlinks(path).unwrap())
}

fn settle_with(fx: &Fixture, now: Now) -> anyhow::Result<HistoricalSettlementV1> {
    settle(
        &open(&fx.lease_path),
        &fx.study,
        fx.uid,
        now.witnesses(),
        200,
    )
}

/// A digest of every file under `dir`, so "nothing original changed" is checked, not asserted.
fn tree(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let name = path.strip_prefix(root).unwrap().display().to_string();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push((name, sha(&std::fs::read(&path).unwrap())));
            }
        }
    }
    walk(dir, dir, &mut out);
    out
}

#[test]
fn a_schema_1_chain_is_verified_from_its_own_bytes_and_other_versions_refuse() {
    let fx = historical();
    let lease = open(&fx.lease_path);
    assert!(is_legacy(&lease, fx.uid));
    let chain = verify_legacy_chain(&lease, fx.uid).unwrap();
    assert_eq!(chain.events, 4);
    assert_eq!(chain.final_phase, ResearchPhase::Launching);
    assert!(chain.launched);
    assert_eq!(chain.intent.digest().unwrap(), fx.intent.digest().unwrap());
    // A current-schema header, and one this reader does not know, are not decoded as the nearest version.
    for version in [2, 3, 0] {
        let path = fx.lease_path.join("intent.json");
        let mut header: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        header["schema_version"] = version.into();
        write_private(&path, &serde_json::to_vec(&header).unwrap());
        assert!(!is_legacy(&lease, fx.uid));
        assert!(verify_legacy_chain(&lease, fx.uid).is_err());
    }
}

#[test]
fn a_forged_gapped_or_extended_chain_never_verifies() {
    type Forge = fn(&Fixture);
    let forges: [(&str, Forge); 6] = [
        ("a gap", |fx| {
            std::fs::remove_file(fx.lease_path.join("event-0002.json")).unwrap();
        }),
        ("an unknown entry", |fx| {
            write_private(&fx.lease_path.join("notes.txt"), b"x");
        }),
        ("an event past a gap", |fx| {
            write_private(&fx.lease_path.join("event-0007.json"), b"{}");
        }),
        ("an edited middle event", |fx| {
            let path = fx.lease_path.join("event-0002.json");
            let text = std::fs::read_to_string(&path)
                .unwrap()
                .replace("\"at_unix_seconds\":101", "\"at_unix_seconds\":105");
            write_private(&path, text.as_bytes());
        }),
        ("a different intent under the same digest", |fx| {
            let path = fx.lease_path.join("intent.json");
            let mut header: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            header["intent"]["max_attempts"] = 9.into();
            write_private(&path, &serde_json::to_vec(&header).unwrap());
        }),
        ("a rehashed facts digest over other facts", |fx| {
            let path = fx.lease_path.join("intent.json");
            let mut header: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            header["facts"]["build_id"] = 99.into();
            header["facts_sha256"] = sha(&serde_json::to_vec(&header["facts"]).unwrap()).into();
            write_private(&path, &serde_json::to_vec(&header).unwrap());
        }),
    ];
    for (what, forge) in forges {
        let fx = historical();
        forge(&fx);
        assert!(
            verify_legacy_chain(&open(&fx.lease_path), fx.uid).is_err(),
            "{what} must not verify"
        );
    }
}

#[test]
fn an_interrupted_launch_from_another_boot_settles_through_present_witnesses_into_one_receipt() {
    let fx = historical();
    let (lease_before, study_before) = (tree(&fx.lease_path), tree(&fx.study));
    let receipt = settle_with(&fx, Now::quiet()).unwrap();
    assert_eq!(receipt.kind, "historical_abort");
    assert_eq!(receipt.original_boot_id, OLD_BOOT);
    assert_ne!(receipt.settled_boot_id, OLD_BOOT);
    assert!(receipt.tickets_claimed);
    assert_eq!(receipt.invocation_id.as_deref(), Some(INVOCATION));
    // The lease and every original study record are byte-for-byte what they were; only the receipt is new.
    assert_eq!(tree(&fx.lease_path), lease_before);
    let mut after = tree(&fx.study);
    let sealed = after
        .iter()
        .position(|(name, _)| name.ends_with(RECEIPT))
        .expect("the receipt is sealed beside the study's records");
    after.remove(sealed);
    assert_eq!(after, study_before);
    // It verifies against the original chain without any witness, and a re-run returns the first receipt.
    let (chain, verified) = verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).unwrap();
    assert_eq!(verified, receipt);
    assert_eq!(chain.chain_head_sha256, receipt.chain_head_sha256);
    let mut later = Now::quiet();
    later.tokens = Some(0);
    assert_eq!(settle_with(&fx, later).unwrap(), receipt);
}

#[test]
fn every_unproved_obligation_keeps_the_fence_and_seals_nothing() {
    type Break = fn(&mut Now);
    let cases: [(&str, Break); 9] = [
        ("an outstanding worker token", |now| now.tokens = Some(1)),
        ("an unreadable token witness", |now| now.tokens = None),
        ("unrestored worker transactions", |now| {
            now.restored = Some(false)
        }),
        ("an unreadable restoration witness", |now| {
            now.restored = None
        }),
        ("a surviving process tree", |now| {
            now.process_tree = Some(false)
        }),
        ("an unreadable process witness", |now| {
            now.process_tree = None
        }),
        ("a unit that is still active", |now| {
            now.unit = Some(UnitState::Active)
        }),
        ("an unreadable unit witness", |now| now.unit = None),
        ("a finished unit of another invocation", |now| {
            now.unit = Some(UnitState::Finished);
            now.invocation = "ffffffffffffffffffffffffffffffff";
        }),
    ];
    for (what, break_it) in cases {
        let fx = historical();
        let mut now = Now::quiet();
        break_it(&mut now);
        let error = settle_with(&fx, now).unwrap_err();
        assert!(
            format!("{error:#}").contains("UnsafeToResume"),
            "{what}: {error:#}"
        );
        assert!(
            !fx.campaign.join(RECEIPT).exists(),
            "{what} must not seal a receipt"
        );
    }
}

#[test]
fn the_normal_route_keeps_a_same_boot_campaign_and_foreign_records_are_refused() {
    // The original boot is still running: its identities are comparable, so this route does not apply.
    let current = crate::telemetry::identity::read_boot_id().unwrap();
    let fx = fixture(&current, &current);
    let error = settle_with(&fx, Now::quiet()).unwrap_err();
    assert!(
        format!("{error:#}").contains("normal recovery applies"),
        "{error:#}"
    );
    // Launch records written by some boot other than the campaign's own cannot be attributed to it.
    let fx = fixture(OLD_BOOT, "some-other-boot");
    assert!(settle_with(&fx, Now::quiet()).is_err());
    assert!(!fx.campaign.join(RECEIPT).exists());
}

#[test]
fn a_surviving_profile_edit_or_a_terminal_chain_is_not_settled_by_this_route() {
    let fx = historical();
    let settings =
        crate::autotune::research::session_host::arm_prefix_paths(&fx.study, ProtonSource::Ge).2;
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    write_private(&settings, b"{}");
    let mut snapshot = settings.file_name().unwrap().to_os_string();
    snapshot.push(".stutter-original");
    write_private(&settings.with_file_name(snapshot), b"{}");
    let error = settle_with(&fx, Now::quiet()).unwrap_err();
    assert!(format!("{error:#}").contains("profile edit"), "{error:#}");
    assert!(!fx.campaign.join(RECEIPT).exists());

    // A chain that already ended is a finished record, not an interrupted one.
    let ended = historical();
    let facts = facts_of(&ended.intent);
    let phases = [LAUNCHED.as_slice(), &["restoring", "blocked"]].concat();
    for entry in std::fs::read_dir(&ended.lease_path).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    write_chain(&ended.lease_path, &ended.intent, &facts, &phases);
    assert!(settle_with(&ended, Now::quiet()).is_err());
}

#[test]
fn a_receipt_for_another_chain_conflicts_and_is_never_replaced_or_trusted() {
    let fx = historical();
    let first = settle_with(&fx, Now::quiet()).unwrap();
    // A second settlement that would bind a different chain head must be refused, not overwrite the first.
    let mut other = first.clone();
    other.chain_head_sha256 = "0".repeat(64);
    let campaign = open(&fx.campaign);
    let error = seal(&campaign, fx.uid, other.clone()).unwrap_err();
    assert!(format!("{error:#}").contains("ConflictsWithTheFirstSettlement"));
    assert_eq!(read_receipt(&campaign, fx.uid).unwrap().unwrap(), first);
    // A receipt that was rewritten after the fact does not verify against the original chain.
    let forged = serde_json::to_vec(&other).unwrap();
    std::fs::remove_file(fx.campaign.join(RECEIPT)).unwrap();
    write_private(&fx.campaign.join(RECEIPT), &forged);
    assert!(verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_err());
}

struct Seen(crate::autotune::research::native_source::Sighting);
impl crate::autotune::research::native_source::GameFacts for Seen {
    fn sight(&mut self) -> anyhow::Result<crate::autotune::research::native_source::Sighting> {
        Ok(self.0.clone())
    }
    fn settings_sha256(&mut self) -> anyhow::Result<String> {
        Ok("c".repeat(64))
    }
    fn now_unix_nanos(&mut self) -> anyhow::Result<u128> {
        Ok(0)
    }
}

/// A `/proc` of the present host holding exactly these processes, each as `(comm)`.
fn fake_proc(comms: &[&str]) -> tempfile::TempDir {
    let proc = tempfile::tempdir().unwrap();
    std::fs::write(proc.path().join("stat"), "cpu 0\nbtime 1000\n").unwrap();
    for (index, comm) in comms.iter().enumerate() {
        let dir = proc.path().join((100 + index).to_string());
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("comm"), format!("{comm}\n")).unwrap();
    }
    proc
}

fn settled_tree(
    fx: &Fixture,
    proc: &Path,
    seen: crate::autotune::research::native_source::Sighting,
) -> anyhow::Result<bool> {
    let dispatch = open(&fx.campaign.join("dispatch/0000"));
    let context = read_context(&dispatch, fx.uid)?;
    historical_process_tree_settled(&dispatch, &context, proc, &mut Seen(seen))
}

fn dispatcher_record(fx: &Fixture, verb: &str, argument: &str, boot: &str) {
    let dispatch = open(&fx.campaign.join("dispatch/0000"));
    let context = read_context(&dispatch, fx.uid).unwrap();
    write_private(
        &fx.campaign
            .join(format!("dispatch/0000/dispatcher-{argument}.json")),
        &serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "ticket_id": context.tickets[argument],
            "intent_sha256": fx.intent.digest().unwrap(),
            "attempt_sha256": "a".repeat(64),
            "verb": verb,
            "uid": fx.uid,
            "boot_id": boot,
            "observed_unix_seconds": 120,
            "pid": 4242,
            "start_ticks": 77,
            "pid_namespace_device": 4,
            "pid_namespace_inode": 4026531836u64,
        }))
        .unwrap(),
    );
}

#[test]
fn the_cross_boot_tree_witness_asks_the_present_host_and_never_the_old_boots_identities() {
    use crate::autotune::research::native_source::Sighting;
    let fx = historical();
    let quiet = fake_proc(&[
        "systemd",
        "steam",
        "steamwebhelper",
        "a-kernel-worker-thread-name",
    ]);
    // The old boot's dispatchers are read for what they were (this campaign's tickets, that boot), not looked up as processes:
    // their pid and start time are boot-relative and cannot be compared with this boot.
    dispatcher_record(&fx, "run", "run", OLD_BOOT);
    dispatcher_record(&fx, "wait_for_exit_and_run", "waitforexitandrun", OLD_BOOT);
    assert!(settled_tree(&fx, quiet.path(), Sighting::None).unwrap());
    // A running Steam client, logged in or not, is not a game.
    // Anything that is a game, Wine or Proton now keeps the tree unsettled, and so does a sighted or ambiguous game.
    for busy in [
        "wineserver",
        "reaper",
        "pressure-vessel",
        "Cyberpunk2077.e",
        "proton",
        "gamescope",
    ] {
        let proc = fake_proc(&["steam", busy]);
        assert!(
            !settled_tree(&fx, proc.path(), Sighting::None).unwrap(),
            "{busy}"
        );
    }
    assert!(!settled_tree(&fx, quiet.path(), Sighting::Multiple).unwrap());
    // An unlistable host is unknown, never clear.
    assert!(settled_tree(&fx, Path::new("/definitely/not/proc"), Sighting::None).is_err());
}

#[test]
fn a_dispatcher_record_that_is_not_the_frozen_attempts_is_an_error_not_a_settled_tree() {
    use crate::autotune::research::native_source::Sighting;
    let quiet = fake_proc(&["systemd"]);
    // Written by some other boot than the campaign's own.
    let fx = historical();
    dispatcher_record(&fx, "run", "run", "some-other-boot");
    assert!(settled_tree(&fx, quiet.path(), Sighting::None).is_err());
    // Naming the wrong verb for its ticket.
    let fx = historical();
    dispatcher_record(&fx, "wait_for_exit_and_run", "run", OLD_BOOT);
    assert!(settled_tree(&fx, quiet.path(), Sighting::None).is_err());
    // Unreadable as a record at all.
    let fx = historical();
    write_private(
        &fx.campaign.join("dispatch/0000/dispatcher-run.json"),
        b"not json",
    );
    assert!(settled_tree(&fx, quiet.path(), Sighting::None).is_err());
}

fn attempt_dir(fx: &Fixture) -> std::path::PathBuf {
    std::fs::read_dir(fx.campaign.join("dispatch"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
}

#[test]
fn forged_or_changed_claim_evidence_is_refused_and_a_receipt_that_no_longer_matches_is_not_trusted()
{
    type Forge = Box<dyn Fn(&std::path::Path)>;
    let forges: Vec<(&str, Forge)> = vec![
        (
            "foreign claim marker",
            Box::new(|dir| {
                let used = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("used-")
                    })
                    .unwrap();
                std::fs::remove_file(&used).unwrap();
                write_private(&used, b"claimed-by-dispatcher");
            }),
        ),
        (
            "empty claim marker",
            Box::new(|dir| {
                let used = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("used-")
                    })
                    .unwrap();
                std::fs::remove_file(&used).unwrap();
                write_private(&used, b"");
            }),
        ),
        (
            "missing ticket",
            Box::new(|dir| {
                let ticket = std::fs::read_dir(dir)
                    .unwrap()
                    .map(|e| e.unwrap().path())
                    .find(|p| {
                        p.file_name()
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .starts_with("ticket-")
                    })
                    .unwrap();
                std::fs::remove_file(ticket).unwrap();
            }),
        ),
        (
            "extra ticket",
            Box::new(|dir| {
                write_private(&dir.join(format!("ticket-{}.json", "c".repeat(64))), b"{}");
            }),
        ),
    ];
    for (what, forge) in forges {
        let fx = historical();
        forge(&attempt_dir(&fx));
        assert!(
            settle_with(&fx, Now::quiet()).is_err(),
            "{what} must refuse settlement"
        );
        assert!(
            !tree(&fx.study)
                .iter()
                .any(|(name, _)| name.ends_with(RECEIPT)),
            "{what} must seal nothing"
        );
    }
    // A sealed receipt stops verifying once the evidence it recorded changes.
    let fx = historical();
    settle_with(&fx, Now::quiet()).unwrap();
    write_private(&attempt_dir(&fx).join("stray-file"), b"x");
    assert!(verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_err());
}

#[test]
fn a_try_that_is_neither_the_adopted_one_nor_sealed_is_not_spoken_for() {
    let fx = historical();
    let stray = fx.campaign.join("dispatch").join("0009");
    std::fs::create_dir(&stray).unwrap();
    private(&stray);
    let error = format!("{:#}", settle_with(&fx, Now::quiet()).unwrap_err());
    assert!(
        error.contains("neither the adopted one nor sealed"),
        "{error}"
    );
    assert!(
        !tree(&fx.study)
            .iter()
            .any(|(name, _)| name.ends_with(RECEIPT))
    );
}
