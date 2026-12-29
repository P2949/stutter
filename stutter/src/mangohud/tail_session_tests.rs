use std::{
    fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    time::{Duration, Instant},
};

use super::*;

const HEADER: &str = "os,cpu\nlinux,x\nfps,frametime,elapsed\n";

fn dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stutter-tail-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn session(dir: &std::path::Path, config: TailConfig) -> (MangoHudTailSession, Instant) {
    let now = Instant::now();
    let confined = ConfinedDir::open(dir, crate::syscall::geteuid()).unwrap();
    (
        MangoHudTailSession::new(confined, "log.csv", config, now),
        now,
    )
}

fn row(ms: u64) -> String {
    format!("60,16.6,{}\n", ms * 1_000_000)
}

fn drain(session: &mut MangoHudTailSession, now: Instant) -> Vec<TailedFrame> {
    let mut out = Vec::new();
    session.poll(now, usize::MAX, &mut out);
    out
}

#[test]
fn rows_read_again_after_a_rewrite_are_counted_as_replayed_and_not_delivered_twice() {
    let dir = dir("replayed");
    let path = dir.join("log.csv");
    fs::write(
        &path,
        format!("{HEADER}{}{}{}", row(100), row(200), row(300)),
    )
    .unwrap();
    let (mut session, now) = session(&dir, TailConfig::default());
    assert_eq!(drain(&mut session, now).len(), 3);
    // Shorter than what was read, so a truncation: two old rows and one new one.
    fs::write(&path, format!("{HEADER}{}{}", row(100), row(200))).unwrap();
    assert!(drain(&mut session, now).is_empty());
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    write!(file, "{}", row(400)).unwrap();
    assert_eq!(drain(&mut session, now).len(), 1);
    let counters = session.counters();
    assert_eq!(
        (
            counters.frames,
            counters.replayed_lines,
            counters.rejected_lines
        ),
        (4, 2, 0)
    );
}

#[test]
fn a_file_that_never_appears_fails_at_the_deadline() {
    let dir = dir("deadline");
    let (mut session, now) = session(&dir, TailConfig::default());
    assert_eq!(
        session.poll(now, 10, &mut Vec::new()),
        TailState::WaitingForFile
    );
    let late = now + Duration::from_secs(31);
    assert_eq!(
        session.poll(late, 10, &mut Vec::new()),
        TailState::Failed(TailFailure::NeverCreated)
    );
}

#[test]
fn header_metadata_partial_lines_and_crlf_are_handled_incrementally() {
    let dir = dir("incremental");
    fs::write(dir.join("log.csv"), HEADER).unwrap();
    let (mut session, now) = session(&dir, TailConfig::default());
    assert!(drain(&mut session, now).is_empty());
    assert_eq!(session.state(), TailState::Streaming);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("log.csv"))
        .unwrap();
    write!(file, "60,16.6,1000").unwrap(); // partial: no newline yet
    assert!(drain(&mut session, now).is_empty());
    write!(file, "000\r\n{}", row(2)).unwrap();
    let frames = drain(&mut session, now);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0].event.elapsed_ms, 1);
    assert_eq!(session.counters().frames, 2);
}

#[test]
fn a_full_downstream_leaves_frames_in_the_file_instead_of_dropping_them() {
    let dir = dir("backpressure");
    let mut text = HEADER.to_owned();
    for ms in 1..=50 {
        text.push_str(&row(ms * 20));
    }
    fs::write(dir.join("log.csv"), text).unwrap();
    let (mut session, now) = session(&dir, TailConfig::default());
    let mut all = Vec::new();
    for _ in 0..30 {
        let mut out = Vec::new();
        session.poll(now, 7, &mut out);
        assert!(out.len() <= 7);
        all.extend(out);
    }
    assert_eq!(all.len(), 50);
    assert!(
        all.windows(2)
            .all(|pair| pair[0].event.elapsed_ms < pair[1].event.elapsed_ms)
    );
}

#[test]
fn an_oversize_line_is_discarded_to_its_newline_and_counted() {
    let dir = dir("oversize");
    let config = TailConfig {
        max_line_bytes: 64,
        ..TailConfig::default()
    };
    fs::write(
        dir.join("log.csv"),
        format!("{HEADER}{}\n{}", "x".repeat(500), row(40)),
    )
    .unwrap();
    let (mut session, now) = session(&dir, config);
    let frames = drain(&mut session, now);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].event.elapsed_ms, 40);
    assert_eq!(session.counters().oversize_lines_discarded, 1);
}

#[test]
fn truncation_starts_a_new_epoch_with_a_fresh_header() {
    let dir = dir("truncate");
    fs::write(
        dir.join("log.csv"),
        format!("{HEADER}{}{}", row(20), row(40)),
    )
    .unwrap();
    let (mut session, now) = session(&dir, TailConfig::default());
    assert_eq!(drain(&mut session, now).len(), 2);
    // Truncate and write a different layout: the schema is detected again.
    fs::write(dir.join("log.csv"), "frametime,elapsed_ms\n16.6,5\n").unwrap();
    let frames = drain(&mut session, now);
    assert_eq!(session.counters().truncations, 1);
    assert_eq!(frames.len(), 1);
    assert_eq!(frames[0].epoch, 1);
    assert_eq!(frames[0].event.elapsed_ms, 5);
}

#[test]
fn a_replaced_file_starts_a_new_epoch_and_changes_identity() {
    let dir = dir("replace");
    fs::write(dir.join("log.csv"), format!("{HEADER}{}", row(20))).unwrap();
    let (mut session, now) = session(&dir, TailConfig::default());
    assert_eq!(drain(&mut session, now).len(), 1);
    let first = session.identity().unwrap();
    fs::rename(dir.join("log.csv"), dir.join("old.csv")).unwrap();
    fs::write(dir.join("log.csv"), format!("{HEADER}{}{}", row(1), row(2))).unwrap();
    let frames = drain(&mut session, now);
    assert_eq!(session.counters().replacements, 1);
    assert_eq!(frames.len(), 2);
    assert!(frames.iter().all(|frame| frame.epoch == 1));
    assert_ne!(session.identity().unwrap().ino, first.ino);
}

#[test]
fn a_symlinked_log_is_refused_and_a_headerless_log_fails() {
    let dir = dir("unsafe");
    symlink("/etc/passwd", dir.join("log.csv")).unwrap();
    let (mut linked, now) = session(&dir, TailConfig::default());
    assert_eq!(
        linked.poll(now, 5, &mut Vec::new()),
        TailState::Failed(TailFailure::UnsafeSource)
    );
    fs::remove_file(dir.join("log.csv")).unwrap();
    fs::write(dir.join("log.csv"), "a,b\n".repeat(100)).unwrap();
    let config = TailConfig {
        max_header_lines: 8,
        ..TailConfig::default()
    };
    let (mut headerless, now) = session(&dir, config);
    assert_eq!(
        headerless.poll(now, 5, &mut Vec::new()),
        TailState::Failed(TailFailure::NoHeader)
    );
}

#[test]
fn a_huge_malformed_backlog_is_read_a_bounded_amount_per_poll_and_counted() {
    let dir = dir("backlog");
    let mut log = HEADER.as_bytes().to_vec();
    while log.len() < 10 * 1024 * 1024 {
        log.extend_from_slice(b"not,a,frame\n");
    }
    log.extend_from_slice(row(1).as_bytes());
    fs::write(dir.join("log.csv"), &log).unwrap();
    let config = TailConfig::default();
    let (mut session, now) = session(&dir, config);
    let mut out = Vec::new();
    session.poll(now, usize::MAX, &mut out);
    let read = session.open.as_ref().unwrap().offset;
    assert!(read <= config.max_read_bytes as u64, "{read}");
    assert!(session.counters().rejected_lines > 0);
    // Later polls reach the valid row behind the malformed ones, none of it lost uncounted.
    for _ in 0..(log.len() / config.max_read_bytes + 1) {
        session.poll(now, usize::MAX, &mut out);
    }
    assert_eq!(out.len(), 1);
    assert_eq!(
        session.counters().rejected_lines as usize,
        (log.len() - HEADER.len() - row(1).len()).div_ceil(12)
    );
}

#[test]
fn a_fifo_in_place_of_the_log_is_refused_without_blocking() {
    let dir = dir("fifo");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(dir.join("log.csv"))
            .status()
            .unwrap()
            .success()
    );
    let (mut session, now) = session(&dir, TailConfig::default());
    let (sender, receiver) = std::sync::mpsc::channel();
    // A reader that waited for a writer would never return, so the poll runs on its own thread.
    std::thread::spawn(move || {
        let state = session.poll(now, 5, &mut Vec::new());
        let _ = sender.send(state);
    });
    assert_eq!(
        receiver.recv_timeout(Duration::from_secs(5)).unwrap(),
        TailState::Failed(TailFailure::UnsafeSource)
    );
}

#[test]
fn rejects_and_a_saturated_downstream_together_lose_no_valid_frame_and_count_every_reject() {
    let dir = dir("rejects-and-saturation");
    let mut text = HEADER.to_owned();
    for ms in 1..=40 {
        text.push_str(&row(ms * 20));
        if ms % 4 == 0 {
            text.push_str("not,a,frame\n");
        }
    }
    fs::write(dir.join("log.csv"), text).unwrap();
    let (mut session, now) = session(&dir, TailConfig::default());
    let mut all = Vec::new();
    for _ in 0..60 {
        let mut out = Vec::new();
        // Room of 3: the downstream is full far more often than it is ready.
        session.poll(now, 3, &mut out);
        assert!(out.len() <= 3);
        all.extend(out);
    }
    assert_eq!(
        all.len(),
        40,
        "every valid frame arrives, none dropped for lack of room"
    );
    assert!(
        all.windows(2)
            .all(|pair| pair[0].event.elapsed_ms < pair[1].event.elapsed_ms)
    );
    assert_eq!(session.counters().frames, 40);
    assert_eq!(
        session.counters().rejected_lines,
        10,
        "each malformed row counted exactly once"
    );
}
