use std::{
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
};

use super::{super::gpu_journal_probe::MAX_LINE_HASHES, marker, *};

fn script(body: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journalctl");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    (dir, path)
}

/// A journal whose qualification queries succeed; `search` handles the `-g` query.
fn journal(search: &str) -> (tempfile::TempDir, PathBuf) {
    script(&format!(
        "case \"$*\" in\n*--list-boots*) echo '0 0123456789abcdef Mon 2026-11-16'; exit 0;;\n*'-n 1'*) echo '1700000000.123456 host kernel: boot'; exit 0;;\nesac\n{search}"
    ))
}

/// Run the probe on a script this test just wrote. Executing a file another thread may still hold open
/// for writing (a concurrent fork inherits the descriptor) fails once with `ETXTBSY` ("Text file
/// busy"); that is the test harness racing itself, not the probe, so only that error is retried.
fn scan_of(path: PathBuf) -> anyhow::Result<ResetScan> {
    let mut probe = JournalGpuResetProbe::new(path).unwrap();
    let mut result = probe.resets_since(0);
    for _ in 0..50 {
        let busy = result
            .as_ref()
            .err()
            .is_some_and(|error| format!("{error:#}").contains("Text file busy"));
        if !busy {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        result = probe.resets_since(0);
    }
    result
}

#[test]
fn matching_kernel_lines_are_counted_with_time_and_identity() {
    let (_dir, path) = journal(
        "echo '1700000100.500000 host kernel: amdgpu: GPU reset begin!'; echo '1700000200.100000 host kernel: amdgpu: MODE1 reset'",
    );
    let scan = scan_of(path).unwrap();
    assert_eq!(scan.count, 2);
    assert_eq!(scan.latest_unix, Some(1_700_000_200));
    assert_eq!(scan.line_hashes.len(), 2);
    assert_ne!(scan.line_hashes[0], scan.line_hashes[1]);
}

#[test]
fn a_genuinely_empty_search_of_a_readable_journal_is_quiet() {
    let (_dir, none) = journal("exit 1");
    assert_eq!(scan_of(none).unwrap(), ResetScan::quiet());
    let (_dir2, noted) = journal("echo '-- No entries --'; exit 1");
    assert_eq!(scan_of(noted).unwrap(), ResetScan::quiet());
}

#[test]
fn exit_one_is_not_proof_of_a_healthy_gpu_when_the_journal_is_unreadable() {
    // No journal files: every query, qualification included, exits 1 with an explanation.
    let (_dir, missing) = script("echo 'No journal files were found.' >&2; exit 1");
    assert!(scan_of(missing).is_err());
    // Permission denied for everything.
    let (_dir, denied) = script("echo 'Permission denied' >&2; exit 1");
    assert!(scan_of(denied).is_err());
    // Qualification passes but the search itself failed with a message.
    let (_dir, failed) = journal("echo 'Failed to open journal' >&2; exit 1");
    assert!(scan_of(failed).is_err());
    // The search exits 1 but printed something that is not an empty result.
    let (_dir, odd) = journal("echo 'surprise'; exit 1");
    assert!(scan_of(odd).is_err());
    // No readable kernel log or boot list: empty search proves nothing.
    let (_dir, no_boots) = script(
        "case \"$*\" in *--list-boots*) exit 1;; *'-n 1'*) echo '1700000000.1 h kernel: x'; exit 0;; *) exit 1;; esac",
    );
    assert!(scan_of(no_boots).is_err());
    let (_dir, no_kernel) = script(
        "case \"$*\" in *--list-boots*) echo '0 x'; exit 0;; *'-n 1'*) exit 0;; *) exit 1;; esac",
    );
    assert!(scan_of(no_kernel).is_err(), "no kernel line at all");
}

#[test]
fn a_journal_that_disappears_during_the_query_is_unknown() {
    // The first three calls (two qualifications and the search) succeed; the journal is gone for
    // the confirming qualification that follows.
    let (_dir, vanishing) = script(
        "d=$(dirname \"$0\"); c=$(cat \"$d/n\" 2>/dev/null || echo 0); echo $((c+1)) > \"$d/n\"\nif [ \"$c\" -ge 3 ]; then echo 'No journal files were found.' >&2; exit 1; fi\ncase \"$*\" in *--list-boots*) echo '0 x'; exit 0;; *'-n 1'*) echo '1700000000.1 h kernel: x'; exit 0;; *) exit 1;; esac",
    );
    assert!(scan_of(vanishing).is_err());
}

#[test]
fn malformed_empty_and_truncated_output_are_handled_without_fail_open() {
    let (_dir, garbage) = journal("echo 'not a journal line'; exit 0");
    assert!(scan_of(garbage).is_err());
    let (_dir, foreign) = journal("echo '1700000100.5 host kernel: nvidia: reset'; exit 0");
    assert!(scan_of(foreign).is_err(), "not an amdgpu event");
    let (_dir, silent) = journal("exit 0");
    assert!(scan_of(silent).is_err());
    let (_dir, other) = journal("echo oops >&2; exit 2");
    assert!(scan_of(other).is_err());
    // Output beyond the capture limit is still events (the cut-off tail is not malformed).
    let (_dir, big) = journal(
        "yes '1700000100.500000 host kernel: amdgpu: MODE1 reset' | head -c 200000; exit 0",
    );
    let scan = scan_of(big).unwrap();
    assert!(scan.count > 100);
    assert!(scan.line_hashes.len() <= MAX_LINE_HASHES);
}

#[test]
fn a_hung_query_times_out_as_unknown_and_a_relative_path_is_refused() {
    let (_dir, hung) = script("sleep 30");
    let started = Instant::now();
    assert!(scan_of(hung).is_err());
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(JournalGpuResetProbe::new(PathBuf::from("journalctl")).is_err());
}

#[test]
fn the_production_probe_refuses_a_user_owned_or_writable_journalctl() {
    // A script in a temporary directory is owned by this user, not root.
    let (_dir, path) = script("exit 1");
    assert!(JournalGpuResetProbe::trusted(path).is_err());
    assert!(JournalGpuResetProbe::trusted(PathBuf::from("/nonexistent/journalctl")).is_err());
}

struct Fake(Arc<Mutex<anyhow::Result<ResetScan>>>);

impl GpuResetProbe for Fake {
    fn resets_since(&mut self, _: u64) -> anyhow::Result<ResetScan> {
        match &*self.0.lock().unwrap() {
            Ok(scan) => Ok(scan.clone()),
            Err(error) => Err(anyhow::anyhow!("{error}")),
        }
    }
}

type Answer = Arc<Mutex<anyhow::Result<ResetScan>>>;

fn guard(dir: &Path, answer: &Answer) -> GpuGuard {
    GpuGuard::new(Box::new(Fake(answer.clone())), dir.to_path_buf())
}

fn answer(count: u32) -> Answer {
    Arc::new(Mutex::new(Ok(ResetScan::events(count, None))))
}

fn incidents(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| incident_name(&path.file_name().unwrap().to_string_lossy()))
        .collect();
    found.sort();
    found
}

/// Acknowledge an incident the way a human does: its name and the hash of its bytes.
fn acknowledge(dir: &Path, incident: &Path) {
    let stem = incident.file_stem().unwrap().to_string_lossy().into_owned();
    let hash = stutter_core::hash::sha256_hex(&std::fs::read(incident).unwrap())[..16].to_string();
    let ack = dir.join(ACK_FILE);
    let mut text = std::fs::read_to_string(&ack).unwrap_or_default();
    text.push_str(&format!("{stem} {hash}\n"));
    std::fs::write(&ack, text).unwrap();
    std::fs::set_permissions(&ack, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_reset_is_a_durable_incident_that_time_and_restarts_never_clear() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(2);
    let mut first = guard(dir.path(), &ans);
    assert!(!first.quiet_for_admission());
    assert_eq!(incidents(dir.path()).len(), 1);
    *ans.lock().unwrap() = Ok(ResetScan::quiet());
    first.admission = None;
    assert!(!first.quiet_for_admission());
    // A restarted controller over the same directory is blocked too.
    assert!(!guard(dir.path(), &ans).quiet_for_admission());
    assert!(guard(dir.path(), &ans).blocked());
}

#[test]
fn a_later_reset_after_an_acknowledgement_is_a_new_blocking_incident() {
    let dir = tempfile::tempdir().unwrap();
    let ans = Arc::new(Mutex::new(Ok(ResetScan::events(1, Some(100)))));
    let mut guard1 = guard(dir.path(), &ans);
    assert!(!guard1.quiet_for_admission());
    acknowledge(dir.path(), &incidents(dir.path())[0]);
    // Reviewed: the journal still holds the old event but it is not counted again.
    *ans.lock().unwrap() = Ok(ResetScan::quiet());
    let mut guard2 = guard(dir.path(), &ans);
    assert!(!guard2.blocked());
    assert!(guard2.quiet_for_admission());
    // A new reset is persisted as its own incident despite the earlier record and ack.
    *ans.lock().unwrap() = Ok(ResetScan::events(1, Some(5_000_000_000)));
    guard2.admission = None;
    assert!(!guard2.quiet_for_admission());
    assert_eq!(incidents(dir.path()).len(), 2);
    // Restart: still blocked; the first incident's ack does not cover the second.
    assert!(guard(dir.path(), &ans).blocked());
    // The newest incident's own acknowledgement clears exactly it.
    acknowledge(dir.path(), &incidents(dir.path())[1]);
    assert!(!guard(dir.path(), &ans).blocked());
}

#[test]
fn only_an_exact_owned_private_acknowledgement_of_that_incident_counts() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(1);
    let mut g = guard(dir.path(), &ans);
    assert!(!g.quiet_for_admission());
    let incident = incidents(dir.path())[0].clone();
    // The old plain timestamp acknowledgement, whatever its value, proves nothing.
    std::fs::write(
        dir.path().join("gpu-stability-ack"),
        format!("{}\n", u64::MAX / 2),
    )
    .unwrap();
    std::fs::write(dir.path().join(ACK_FILE), format!("{}\n", u64::MAX / 2)).unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    // The right line from a group-writable file is refused.
    let stem = incident.file_stem().unwrap().to_string_lossy().into_owned();
    let hash = stutter_core::hash::sha256_hex(&std::fs::read(&incident).unwrap())[..16].to_string();
    let ack = dir.path().join(ACK_FILE);
    std::fs::write(&ack, format!("{stem} {hash}\n")).unwrap();
    std::fs::set_permissions(&ack, std::fs::Permissions::from_mode(0o664)).unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    // A wrong hash (an edited record) or another incident's name does not match.
    std::fs::set_permissions(&ack, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&ack, format!("{stem} {}\n", "0".repeat(16))).unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    std::fs::write(&ack, format!("other {hash}\n")).unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    // A symlink to a correct file is not an acknowledgement.
    let real = dir.path().join("real");
    std::fs::write(&real, format!("{stem} {hash}\n")).unwrap();
    std::fs::remove_file(&ack).unwrap();
    std::os::unix::fs::symlink(&real, &ack).unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    std::fs::remove_file(&ack).unwrap();
    std::fs::write(&ack, format!("{stem} {hash}\n")).unwrap();
    std::fs::set_permissions(&ack, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!guard(dir.path(), &ans).blocked());
}

#[test]
fn a_torn_or_edited_incident_and_an_unreadable_directory_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    std::fs::write(dir.path().join(LEGACY_BLOCKED_FILE), b"{\"detected_u").unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    // Even a human line for a torn record is refused only if hashes disagree; the intact legacy
    // record format is honoured and acknowledged by its content hash.
    std::fs::write(
        dir.path().join(LEGACY_BLOCKED_FILE),
        b"{\"detected_unix\":100}",
    )
    .unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    acknowledge(dir.path(), &dir.path().join(LEGACY_BLOCKED_FILE));
    assert!(!guard(dir.path(), &ans).blocked());
    // Editing the acknowledged record invalidates its acknowledgement.
    std::fs::write(
        dir.path().join(LEGACY_BLOCKED_FILE),
        b"{\"detected_unix\":101}",
    )
    .unwrap();
    assert!(guard(dir.path(), &ans).blocked());
    // A missing state directory is unknown, so blocked.
    assert!(guard(&dir.path().join("missing"), &ans).blocked());
}

#[test]
fn a_failed_durable_write_latches_the_stop_for_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(1);
    let state = dir.path().join("state");
    std::fs::create_dir(&state).unwrap();
    let mut g = guard(&state, &ans);
    // Make the directory unwritable (the real daemon runs as a user that could be denied).
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
    let writable = std::fs::File::create(state.join("probe")).is_ok();
    if writable {
        // Running as a user the mode does not restrain: the failure cannot be produced here.
        std::fs::remove_file(state.join("probe")).unwrap();
        std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
        return;
    }
    assert!(!g.quiet_for_admission());
    *ans.lock().unwrap() = Ok(ResetScan::quiet());
    g.admission = None;
    assert!(g.blocked(), "the unwritten incident still blocks");
    assert!(!g.quiet_for_admission());
    assert!(g.reset_during_attempt());
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_reset_during_an_attempt_is_sticky_and_recorded_and_unknown_checks_are_fatal() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut g = guard(dir.path(), &ans);
    g.attempt_started_unix = Some(100);
    assert!(!g.reset_during_attempt());
    *ans.lock().unwrap() = Ok(ResetScan::events(3, Some(150)));
    g.last_poll = None;
    assert!(g.reset_during_attempt());
    assert_eq!(incidents(dir.path()).len(), 1);
    *ans.lock().unwrap() = Ok(ResetScan::quiet());
    assert!(g.reset_during_attempt(), "sticky");

    let dir2 = tempfile::tempdir().unwrap();
    let broken: Answer = Arc::new(Mutex::new(Err(anyhow::anyhow!("unreadable"))));
    let mut g2 = guard(dir2.path(), &broken);
    g2.attempt_started_unix = Some(100);
    for _ in 0..2 {
        assert!(!g2.reset_during_attempt());
        g2.last_poll = None;
    }
    assert!(g2.reset_during_attempt());
    assert_eq!(incidents(dir2.path()).len(), 1);
}

#[test]
fn an_unreadable_journal_withholds_admission_without_inventing_an_incident() {
    let dir = tempfile::tempdir().unwrap();
    let broken: Answer = Arc::new(Mutex::new(Err(anyhow::anyhow!("unreadable"))));
    assert!(!guard(dir.path(), &broken).quiet_for_admission());
    assert!(incidents(dir.path()).is_empty());
}

#[test]
fn the_uncached_admission_sees_a_reset_the_cache_would_have_hidden() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut g = guard(dir.path(), &ans);
    assert!(g.quiet_for_admission());
    *ans.lock().unwrap() = Ok(ResetScan::events(1, None));
    assert!(g.quiet_for_admission(), "the cached answer is stale");
    assert!(
        !g.admit_now(&any_workload()),
        "the final pre-launch check is not"
    );
    assert!(g.blocked());
}

fn lines(hashes: &[&str], latest: u64) -> ResetScan {
    ResetScan {
        count: hashes.len() as u32,
        latest_unix: Some(latest),
        event_groups: hashes.len() as u32,
        line_hashes: hashes.iter().map(|hash| (*hash).to_owned()).collect(),
    }
}

#[test]
fn an_event_in_the_same_second_as_a_reviewed_one_is_still_a_new_incident() {
    let dir = tempfile::tempdir().unwrap();
    let ans: Answer = Arc::new(Mutex::new(Ok(lines(&["a"], 5_000_000_000))));
    let mut first = guard(dir.path(), &ans);
    assert!(!first.quiet_for_admission());
    acknowledge(dir.path(), &incidents(dir.path())[0]);
    // The journal still holds the reviewed line "a" (the search is inclusive of its second): it is
    // not counted again.
    let mut second = guard(dir.path(), &ans);
    assert!(second.quiet_for_admission());
    // A different line in the very same second is not lost.
    *ans.lock().unwrap() = Ok(lines(&["a", "b"], 5_000_000_000));
    second.admission = None;
    assert!(!second.quiet_for_admission());
    assert_eq!(incidents(dir.path()).len(), 2);
    // More events than hashes were captured: the surplus counts as new.
    let dir2 = tempfile::tempdir().unwrap();
    let mut over = ResetScan::events(3, Some(1));
    over.line_hashes = vec!["x".into()];
    let ans2: Answer = Arc::new(Mutex::new(Ok(over)));
    assert!(!guard(dir2.path(), &ans2).quiet_for_admission());
}

#[test]
fn an_incident_that_is_a_symlink_foreign_writable_or_oversized_is_never_acknowledgeable() {
    let ans = answer(0);
    let forged = |make: &dyn Fn(&Path)| {
        let dir = tempfile::tempdir().unwrap();
        make(dir.path());
        let g = guard(dir.path(), &answer(0));
        assert!(g.blocked(), "an untrusted record blocks");
        // Even a perfectly formed acknowledgement of its bytes cannot clear it.
        let record = incidents(dir.path())[0].clone();
        if let Ok(bytes) = std::fs::read(&record) {
            let stem = record.file_stem().unwrap().to_string_lossy().into_owned();
            let hash = stutter_core::hash::sha256_hex(&bytes)[..16].to_string();
            let ack = dir.path().join(ACK_FILE);
            std::fs::write(&ack, format!("{stem} {hash}\n")).unwrap();
            std::fs::set_permissions(&ack, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(guard(dir.path(), &ans).blocked());
    };
    forged(&|dir| {
        std::fs::write(dir.join("real.json"), br#"{"detected_unix":1}"#).unwrap();
        std::os::unix::fs::symlink(dir.join("real.json"), dir.join(LEGACY_BLOCKED_FILE)).unwrap();
    });
    forged(&|dir| {
        let path = dir.join(LEGACY_BLOCKED_FILE);
        std::fs::write(&path, br#"{"detected_unix":1}"#).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    });
    forged(&|dir| {
        std::fs::write(dir.join(LEGACY_BLOCKED_FILE), vec![b' '; 70_000]).unwrap();
    });
}

#[test]
fn verification_reads_the_incident_state_without_a_journal() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!state_blocked(dir.path()));
    let ans = answer(1);
    assert!(!guard(dir.path(), &ans).quiet_for_admission());
    assert!(state_blocked(dir.path()));
    acknowledge(dir.path(), &incidents(dir.path())[0]);
    assert!(!state_blocked(dir.path()));
    assert!(
        state_blocked(&dir.path().join("missing")),
        "an unreadable state is blocked"
    );
}

#[test]
fn a_standalone_inspection_records_an_existing_incident_without_a_campaign_and_distinguishes_states()
 {
    // A reset in the journal and no incident file yet: the inspection persists it and says blocked.
    let dir = tempfile::tempdir().unwrap();
    let ans = Arc::new(Mutex::new(Ok(ResetScan {
        count: 1,
        latest_unix: Some(100),
        event_groups: 1,
        line_hashes: vec!["h1".into()],
    })));
    let report = guard(dir.path(), &ans).inspect();
    assert_eq!((report.state, report.recorded_now), ("blocked", true));
    assert_eq!(report.incidents.len(), 1);
    assert!(!report.incidents[0].acknowledged);
    // Inspecting again records nothing new while that incident stands.
    let again = guard(dir.path(), &ans).inspect();
    assert_eq!((again.state, again.recorded_now), ("blocked", false));
    // The line it prints is exactly what acknowledges the incident.
    let ack = dir.path().join(ACK_FILE);
    std::fs::write(
        &ack,
        format!("{}\n", report.incidents[0].acknowledgement_line),
    )
    .unwrap();
    std::fs::set_permissions(&ack, std::fs::Permissions::from_mode(0o600)).unwrap();
    let acknowledged = guard(dir.path(), &ans).inspect();
    assert_eq!(acknowledged.state, "clear");
    assert!(acknowledged.incidents[0].acknowledged);
    // A readable, empty journal is clear; an unreadable one is unverified, never clear.
    let clean = tempfile::tempdir().unwrap();
    assert_eq!(guard(clean.path(), &answer(0)).inspect().state, "clear");
    let broken: Answer = Arc::new(Mutex::new(Err(anyhow::anyhow!("no journal files"))));
    let unverified = guard(clean.path(), &broken).inspect();
    assert_eq!(unverified.state, "unverified");
    assert!(unverified.probe_error.is_some());
    assert!(!unverified.recorded_now);
}

fn scan_with_bdf(path: PathBuf, bdf: &str) -> anyhow::Result<ResetScan> {
    let mut probe = JournalGpuResetProbe::new(path).unwrap().with_gpu_bdf(bdf);
    let mut result = probe.resets_since(0);
    for _ in 0..50 {
        if !result
            .as_ref()
            .err()
            .is_some_and(|error| format!("{error:#}").contains("Text file busy"))
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        result = probe.resets_since(0);
    }
    result
}

#[test]
fn a_ring_reset_failure_and_a_gpu_page_fault_are_counted_and_grouped() {
    let (_dir, path) = journal(
        "echo '1700000100.100000 host kernel: amdgpu 0000:03:00.0: amdgpu: Ring gfx_0.0.0 reset failed'; echo '1700000101.200000 host kernel: amdgpu 0000:03:00.0: amdgpu: [gfxhub] page fault (src_id:0 ring:24 vmid:3)'; echo '1700000400.000000 host kernel: amdgpu 0000:03:00.0: amdgpu: device wedged, but recovered through reset'",
    );
    let scan = scan_of(path).unwrap();
    assert_eq!(scan.count, 3);
    assert_eq!(
        scan.event_groups, 2,
        "two lines within seconds are one event"
    );
}

#[test]
fn only_pcie_errors_that_are_uncorrected_and_name_the_gpu_are_counted() {
    let (_dir, path) = journal(
        "echo '1700000101.100000 host kernel: pcieport 0000:00:1c.0: AER: Uncorrected (Fatal) error received: 0000:05:00.0'; echo '1700000102.100000 host kernel: pcieport 0000:00:01.0: AER: Uncorrected (Fatal) error received: 0000:03:00.0'",
    );
    let scan = scan_with_bdf(path, "0000:03:00.0").unwrap();
    assert_eq!(
        scan.count, 1,
        "only the uncorrected error about the GPU, not the other device"
    );
    assert_eq!(scan.latest_unix, Some(1_700_000_102));
}

#[test]
fn a_returned_line_that_is_not_a_gpu_event_line_is_refused_not_trusted() {
    let (_dir, path) = journal(
        "echo '1700000100.100000 host kernel: pcieport 0000:00:01.0: AER: Corrected error received: 0000:03:00.0'",
    );
    // The search never selects a corrected-only line; if one comes back the output is unexpected,
    // and unexpected output is unknown health, never a clean result.
    let result = scan_with_bdf(path, "0000:03:00.0");
    assert!(
        result.is_err(),
        "a corrected-only line is not a GPU event list"
    );
}

fn marker_ack(dir: &Path) {
    let marker::State::Active { hash16, .. } = marker::read_state(dir) else {
        panic!("no active marker");
    };
    std::fs::write(
        dir.join(ACK_FILE),
        format!("{} {hash16}\n", marker::ACK_STEM),
    )
    .unwrap();
    std::fs::set_permissions(dir.join(ACK_FILE), std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn an_unsealed_attempt_marker_survives_a_restart_and_blocks_until_reviewed() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt());
    assert!(first.mark_dispatched());
    assert!(
        !first.blocked(),
        "the running attempt's own marker is expected"
    );
    // Controller death / host lockup / reboot: a new process starts with a clean journal answer.
    let mut next = guard(dir.path(), &ans);
    assert!(
        next.blocked(),
        "a clean boot alone never clears an unsealed marker"
    );
    assert!(!next.quiet_for_admission());
    assert!(
        !next.begin_attempt(),
        "no new launch while one attempt is unresolved"
    );
    let report = next.inspect();
    assert_eq!((report.state, report.attempt_marker), ("blocked", "active"));
    // Review alone does not settle a possibly running attempt of this boot...
    marker_ack(dir.path());
    assert!(guard(dir.path(), &ans).blocked());
    // ...but after a reboot the same attempt, reviewed by the owner, no longer blocks.
    std::fs::remove_file(dir.path().join(ACK_FILE)).unwrap();
    make_earlier_boot(dir.path());
    marker_ack(dir.path());
    assert!(!guard(dir.path(), &ans).blocked());
}

#[test]
fn a_clean_settlement_seals_and_leaves_nothing_unresolved() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut g = guard(dir.path(), &ans);
    assert!(g.begin_attempt() && g.mark_dispatched());
    assert_eq!(g.seal_attempt(), Seal::Sealed);
    assert!(!guard(dir.path(), &ans).blocked());
    assert!(
        g.begin_attempt(),
        "the next attempt may start after a sealed one"
    );
}

#[test]
fn ambiguous_or_faulted_settlement_does_not_seal() {
    for answer_for in [
        Ok(ResetScan::events(1, Some(5))),
        Err(anyhow::anyhow!("journal unreadable")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let ans: Answer = Arc::new(Mutex::new(Ok(ResetScan::events(0, None))));
        let mut g = guard(dir.path(), &ans);
        assert!(g.begin_attempt() && g.mark_dispatched());
        *ans.lock().unwrap() = answer_for;
        assert_eq!(g.seal_attempt(), Seal::Unresolved);
        let clean = answer(0);
        assert!(guard(dir.path(), &clean).blocked());
    }
}

#[test]
fn only_a_pre_dispatch_failure_releases_the_marker() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut early = guard(dir.path(), &ans);
    assert!(early.begin_attempt());
    early.cancel_attempt();
    assert!(!guard(dir.path(), &ans).blocked());
    let mut late = guard(dir.path(), &ans);
    assert!(late.begin_attempt() && late.mark_dispatched());
    late.cancel_attempt();
    assert!(guard(dir.path(), &ans).blocked());
}

fn any_workload() -> super::super::gpu_qualification::Envelope {
    super::super::gpu_qualification::tests::envelope()
}

/// Make the marker look like one a previous boot left behind, the way a reboot would.
fn make_earlier_boot(dir: &Path) {
    let path = dir.join(marker::ACTIVE_FILE);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["boot_id"] = serde_json::json!("an-earlier-boot");
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_reviewed_attempt_of_an_earlier_boot_is_retired_and_the_next_admission_proceeds() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt() && first.mark_dispatched());
    // Interrupted: a power loss, then a new boot.
    make_earlier_boot(dir.path());
    let interrupted = std::fs::read(dir.path().join(marker::ACTIVE_FILE)).unwrap();
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked(), "unreviewed");
    assert!(!next.begin_attempt());
    // Review of exactly that marker.
    marker_ack(dir.path());
    let mut after = guard(dir.path(), &ans);
    assert!(!after.blocked(), "reviewed and settled by the boot change");
    assert!(after.begin_attempt(), "a legitimate subsequent admission");
    // The interrupted attempt's record is preserved byte for byte beside the new active marker.
    let kept: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("gpu-attempt-reviewed-")
        })
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(std::fs::read(kept[0].path()).unwrap(), interrupted);
    assert!(after.mark_dispatched());
    assert_eq!(after.seal_attempt(), Seal::Sealed);
    assert!(!guard(dir.path(), &ans).blocked());
}

#[test]
fn a_reviewed_attempt_of_this_boot_stays_blocked_until_settlement_is_verified() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt() && first.mark_dispatched());
    marker_ack(dir.path());
    // Same boot: the work may still be running; review alone does not settle it.
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked());
    assert!(!next.begin_attempt());
    assert!(matches!(
        marker::read_state(dir.path()),
        marker::State::Active { .. }
    ));
}

#[test]
fn an_acknowledgement_of_a_different_marker_retires_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut first = guard(dir.path(), &ans);
    assert!(first.begin_attempt() && first.mark_dispatched());
    make_earlier_boot(dir.path());
    marker_ack(dir.path());
    // The marker changes after review: the old acknowledgement no longer matches it.
    let path = dir.path().join(marker::ACTIVE_FILE);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["started_unix"] = serde_json::json!(5);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut next = guard(dir.path(), &ans);
    assert!(next.blocked());
    assert!(!next.begin_attempt());
}

#[test]
fn attempt_ids_are_unique_across_guards_in_one_process_and_second() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..8 {
        let mut g = guard(dir.path(), &ans);
        assert!(g.begin_attempt() && g.mark_dispatched());
        let marker::State::Active { marker: m, .. } = marker::read_state(dir.path()) else {
            panic!("active");
        };
        ids.insert(m.attempt_id);
        assert_eq!(g.seal_attempt(), Seal::Sealed);
    }
    assert_eq!(ids.len(), 8);
}

#[test]
fn sealing_without_an_attempt_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    assert_eq!(guard(dir.path(), &ans).seal_attempt(), Seal::NoAttempt);
}

/// A guard with a real gate over a fake device and a fresh receipt, judged against the real clock.
fn qualified_guard(
    dir: &Path,
    ans: &Answer,
) -> (GpuGuard, super::super::gpu_qualification::tests::Fixture) {
    use super::super::gpu_qualification::{Gate, RECEIPT_FILE, tests as q};
    let fx = q::fixture();
    let now = unix_now();
    let receipt = q::receipt_at(&fx, &q::summary(60.0, 58.0), now);
    std::fs::write(
        fx.root.path().join(RECEIPT_FILE),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    let gate = Gate {
        receipt_path: fx.root.path().join(RECEIPT_FILE),
        evidence_dir: fx.evidence.clone(),
        device: fx.device.clone(),
        software: Some(Default::default()),
    };
    (guard(dir, ans).with_qualification(gate), fx)
}

#[test]
fn configuration_only_qualification_never_authorizes_a_workload_it_does_not_cover() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let (mut g, _fx) = qualified_guard(dir.path(), &ans);
    let covered = any_workload();
    // Readiness (no workload named) and the covered workload pass...
    assert!(g.quiet_for_admission());
    assert!(g.admit_now(&covered));
    // ...a different build, a longer attempt and a soak do not, though the configuration is qualified.
    let mut other_build = covered.clone();
    other_build.game_build = "1".into();
    assert!(!g.admit_now(&other_build));
    let mut longer = covered.clone();
    longer.max_attempt_seconds = 3600;
    assert!(!g.admit_now(&longer));
    let mut soak = covered.clone();
    soak.long_session = true;
    assert!(!g.admit_now(&soak));
    assert!(
        g.admit_now(&covered),
        "the covered workload is still admitted"
    );
}

#[test]
fn a_qualification_is_withdrawn_when_the_journal_later_holds_a_fault() {
    let dir = tempfile::tempdir().unwrap();
    let ans = answer(0);
    let (mut g, _fx) = qualified_guard(dir.path(), &ans);
    assert!(g.admit_now(&any_workload()));
    *ans.lock().unwrap() = Ok(ResetScan::events(1, Some(unix_now())));
    assert!(!g.admit_now(&any_workload()));
    assert_eq!(
        g.qualification_status().map(|s| s.code()),
        Some("GpuQualificationInsufficient")
    );
}
