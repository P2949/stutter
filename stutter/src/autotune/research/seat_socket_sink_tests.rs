use std::{
    io::{Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixListener},
};

use super::*;
use crate::autotune::research::{
    route_driver::RouteInput,
    scripted_input::{
        Key, KeyStep, PhaseScript, ScriptedInput,
        isolated_seat::{IsolatedSink, LiveSession, attest},
    },
};

fn socket(dir: &tempfile::TempDir, mode: u32) -> (std::path::PathBuf, UnixListener) {
    let path = dir.path().join("seat.sock");
    let listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    (path, listener)
}

#[test]
fn only_the_expected_users_private_socket_is_connected_to() {
    let dir = tempfile::tempdir().unwrap();
    let uid = crate::syscall::geteuid();
    let (path, _listener) = socket(&dir, 0o600);
    assert!(SeatSocketSink::connect(&path, uid, "wayland-77").is_ok());
    // Another user's socket, a socket anyone can write, a path that is not a socket, a missing one, a link to one.
    assert_eq!(
        SeatSocketSink::connect(&path, uid + 1, "wayland-77").err(),
        Some("SinkSocketNotPrivate")
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(
        SeatSocketSink::connect(&path, uid, "wayland-77").err(),
        Some("SinkSocketNotPrivate")
    );
    let plain = dir.path().join("plain");
    std::fs::write(&plain, b"x").unwrap();
    assert_eq!(
        SeatSocketSink::connect(&plain, uid, "wayland-77").err(),
        Some("SinkSocketNotASocket")
    );
    assert_eq!(
        SeatSocketSink::connect(&dir.path().join("absent"), uid, "wayland-77").err(),
        Some("SinkSocketMissing")
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = dir.path().join("link.sock");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert_eq!(
        SeatSocketSink::connect(&link, uid, "wayland-77").err(),
        Some("SinkSocketNotASocket")
    );
    // A sink that names no display is never bound to a seat.
    assert_eq!(
        SeatSocketSink::connect(&path, uid, "").err(),
        Some("SinkDisplayUnnamed")
    );
}

#[test]
fn a_route_reaches_the_helper_only_through_an_attested_seat_whole_and_a_dead_helper_fails_the_write()
 {
    let dir = tempfile::tempdir().unwrap();
    let uid = crate::syscall::geteuid();
    let (path, listener) = socket(&dir, 0o600);
    let live = LiveSession {
        wayland_display: "wayland-1".into(),
        x_display: ":0".into(),
        session_id: "11".into(),
    };
    let game =
        b"WAYLAND_DISPLAY=wayland-77\0DISPLAY=:77\0XDG_SESSION_ID=42\0XDG_SEAT=seat7\0".to_vec();
    let seat = attest(&game, &live).unwrap();
    // A helper bound to the live display is refused by the seat gate before any event is written.
    let on_live = SeatSocketSink::connect(&path, uid, "wayland-1").unwrap();
    assert_eq!(
        IsolatedSink::new(on_live, &seat).err(),
        Some("SinkNotOnTheIsolatedSeat")
    );
    // Bound to the attested seat, the scripted route's events arrive whole at the helper, and every key is released.
    let sink = IsolatedSink::new(
        SeatSocketSink::connect(&path, uid, "wayland-77").unwrap(),
        &seat,
    )
    .unwrap();
    // The first connection was the refused sink's; the helper of the real one is the second.
    let (_refused, _) = listener.accept().unwrap();
    let (mut helper, _) = listener.accept().unwrap();
    // The helper reads each key transition and acknowledges it, as the real one does after injecting it.
    let helper = std::thread::spawn(move || {
        let mut received = Vec::new();
        let mut record = [0u8; 2 * EVENT_BYTES];
        let mut count = 0;
        while helper.read_exact(&mut record).is_ok() {
            received.extend_from_slice(&record);
            count += 1;
            if helper.write_all(&ack_of(count, &record)).is_err() {
                break;
            }
        }
        received
    });
    let script = vec![PhaseScript {
        phase: "travel".into(),
        steps: vec![
            KeyStep {
                at_ms: 0,
                key: Key::W,
                down: true,
            },
            KeyStep {
                at_ms: 100,
                key: Key::W,
                down: false,
            },
        ],
    }];
    let mut input = ScriptedInput::new(sink, script);
    assert!(input.available());
    input.begin_phase("travel").unwrap();
    input.tick(200).unwrap();
    input.stop();
    assert!(input.released());
    drop(input);
    let received = helper.join().unwrap();
    assert!(!received.is_empty() && received.len().is_multiple_of(EVENT_BYTES));
    // A helper that went away is a failed write, reported, never silently dropped.
    let dir2 = tempfile::tempdir().unwrap();
    let (path2, listener2) = socket(&dir2, 0o600);
    let mut sink = SeatSocketSink::connect(&path2, uid, "wayland-77").unwrap();
    let (helper2, _) = listener2.accept().unwrap();
    drop(helper2);
    let events = [0u8; EVENT_BYTES];
    let mut failed = false;
    for _ in 0..64 {
        if sink.write(&events).is_err() {
            failed = true;
            break;
        }
    }
    assert!(failed, "writes to a closed helper fail");
    // A helper that reads the events and goes away without acknowledging them did not deliver them: the write fails.
    let dir4 = tempfile::tempdir().unwrap();
    let (path4, listener4) = socket(&dir4, 0o600);
    let mut sink = SeatSocketSink::connect(&path4, uid, "wayland-77").unwrap();
    let (mut silent, _) = listener4.accept().unwrap();
    let reader = std::thread::spawn(move || {
        let mut record = [0u8; 2 * EVENT_BYTES];
        let _ = silent.read_exact(&mut record);
    });
    assert_eq!(
        sink.write(&crate::autotune::research::scripted_input::encode_key(
            Key::W,
            true
        )),
        Err("SinkDeliveryUnacknowledged")
    );
    reader.join().unwrap();
    // Torn or empty writes are refused before they are sent.
    let dir3 = tempfile::tempdir().unwrap();
    let (path3, _listener3) = socket(&dir3, 0o600);
    let mut sink = SeatSocketSink::connect(&path3, uid, "wayland-77").unwrap();
    assert_eq!(sink.write(&[]), Err("SinkEventsNotWhole"));
    assert_eq!(
        sink.write(&[0u8; EVENT_BYTES - 1]),
        Err("SinkEventsNotWhole")
    );
}

#[test]
fn the_helper_decodes_exactly_what_a_route_may_send_and_refuses_everything_else() {
    use crate::autotune::research::scripted_input::{Key, encode_key};
    let mut stream = Vec::new();
    stream.extend_from_slice(&encode_key(Key::W, true));
    stream.extend_from_slice(&encode_key(Key::W, false));
    assert_eq!(
        decode(&stream).unwrap(),
        vec![(Key::W, true), (Key::W, false)]
    );
    assert_eq!(decode(&[]).unwrap(), Vec::new());
    // A torn stream, a key a route never uses, a relative-motion event, and a value that is not press or release.
    assert_eq!(decode(&stream[..stream.len() - 1]), Err("SinkStreamTorn"));
    let mut other_key = encode_key(Key::W, true);
    other_key[18..20].copy_from_slice(&200u16.to_le_bytes());
    assert_eq!(decode(&other_key), Err("SinkEventRefused"));
    let mut motion = encode_key(Key::W, true);
    motion[16..18].copy_from_slice(&2u16.to_le_bytes());
    assert_eq!(decode(&motion), Err("SinkEventRefused"));
    let mut repeat = encode_key(Key::W, true);
    repeat[20..24].copy_from_slice(&2i32.to_le_bytes());
    assert_eq!(decode(&repeat), Err("SinkEventRefused"));
    let mut no_sync = encode_key(Key::W, true);
    no_sync[16 + EVENT_BYTES..18 + EVENT_BYTES].copy_from_slice(&1u16.to_le_bytes());
    assert_eq!(decode(&no_sync), Err("SinkEventRefused"));
}

/// An acknowledgement for another transition means the two sides disagree about the stream: the connection ends, the
/// helper sees it end, and nothing more is sent.
#[test]
fn a_wrong_or_stale_acknowledgement_terminates_the_connection() {
    use crate::autotune::research::scripted_input::encode_key;
    let dir = tempfile::tempdir().unwrap();
    let (path, listener) = socket(&dir, 0o600);
    let mut sink = SeatSocketSink::connect(&path, crate::syscall::geteuid(), "wayland-77").unwrap();
    let (mut helper, _) = listener.accept().unwrap();
    let helper = std::thread::spawn(move || {
        let mut record = [0u8; 2 * EVENT_BYTES];
        helper.read_exact(&mut record).unwrap();
        helper.write_all(&ack_of(1, &record)).unwrap();
        helper.read_exact(&mut record).unwrap();
        // The first acknowledgement again, as a stale one would read.
        helper.write_all(&ack_of(1, &record)).unwrap();
        let mut rest = Vec::new();
        let _ = helper.read_to_end(&mut rest);
        rest
    });
    let press = encode_key(Key::W, true);
    assert_eq!(sink.write(&press), Ok(()));
    assert_eq!(
        sink.write(&encode_key(Key::W, false)),
        Err("SinkDeliveryUnacknowledged")
    );
    assert_eq!(sink.write(&press), Err("SinkTransactionTerminated"));
    assert!(helper.join().unwrap().is_empty(), "nothing more was sent");
}

/// The wire must stay untouched when the evidence cannot hold the next transition.
#[test]
fn an_ack_bound_overrun_never_writes_its_transition() {
    use crate::autotune::research::scripted_input::encode_key;

    let dir = tempfile::tempdir().unwrap();
    let (path, listener) = socket(&dir, 0o600);
    let mut sink = SeatSocketSink::connect(&path, crate::syscall::geteuid(), "wayland-77").unwrap();
    sink.acknowledged_at_ms = vec![0; crate::autotune::research::long_receipt::MAX_ACK_TIMES];
    let (mut helper, _) = listener.accept().unwrap();
    assert_eq!(
        sink.write(&encode_key(Key::W, true)),
        Err("LongInputAckLimitExceeded")
    );
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut helper, &mut bytes).unwrap();
    assert!(bytes.is_empty());
    assert!(sink.receipt().is_err());
}

/// The same user is not enough: the process behind the socket must be the named helper executable.
#[test]
fn only_the_named_helper_executable_is_accepted_at_the_other_end() {
    let dir = tempfile::tempdir().unwrap();
    let uid = crate::syscall::geteuid();
    let (path, _listener) = socket(&dir, 0o600);
    let mut sink = SeatSocketSink::connect(&path, uid, "wayland-77").unwrap();
    // The listener here is this test process, so its own executable is the helper.
    let own = std::fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
    assert_eq!(sink.require_helper(&own, uid), Ok(()));
    let other = dir.path().join("other-helper");
    std::fs::write(&other, b"#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        sink.require_helper(&other, uid),
        Err("SinkPeerIsNotTheHelper")
    );
    // A helper anyone may write, or one that is not there, is not trusted at all.
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o722)).unwrap();
    assert_eq!(
        sink.require_helper(&other, uid),
        Err("SinkHelperNotTrusted")
    );
    assert_eq!(
        sink.require_helper(&dir.path().join("absent"), uid),
        Err("SinkHelperUnknown")
    );
}

/// A helper that answers each transition just inside the timeout cannot stretch one write over several timeouts.
#[test]
fn one_deadline_covers_every_acknowledgement_of_a_write() {
    use crate::autotune::research::scripted_input::encode_key;
    let dir = tempfile::tempdir().unwrap();
    let (path, listener) = socket(&dir, 0o600);
    let mut sink = SeatSocketSink::connect(&path, crate::syscall::geteuid(), "wayland-77").unwrap();
    let (mut helper, _) = listener.accept().unwrap();
    let helper = std::thread::spawn(move || {
        let mut record = [0u8; 4 * EVENT_BYTES];
        helper.read_exact(&mut record).unwrap();
        for count in 1..=2 {
            std::thread::sleep(std::time::Duration::from_millis(1_400));
            if helper.write_all(&ack_of(count, &record)).is_err() {
                break;
            }
        }
    });
    let mut two = encode_key(Key::W, true).to_vec();
    two.extend_from_slice(&encode_key(Key::W, false));
    let began = std::time::Instant::now();
    assert_eq!(sink.write(&two), Err("SinkDeliveryUnacknowledged"));
    assert!(began.elapsed() < std::time::Duration::from_millis(2_600));
    helper.join().unwrap();
}

/// The helper must answer for the exact transition sent: the right number with another key, or the other state, is a
/// substitution and ends the connection, and what was acknowledged chains to the transcript the receipt carries.
#[test]
fn an_acknowledgement_names_the_exact_key_and_state_and_the_receipt_chains_them() {
    use crate::autotune::research::scripted_input::encode_key;
    for (key, down) in [(Key::E, true), (Key::W, false)] {
        let dir = tempfile::tempdir().unwrap();
        let (path, listener) = socket(&dir, 0o600);
        let mut sink =
            SeatSocketSink::connect(&path, crate::syscall::geteuid(), "wayland-77").unwrap();
        let (mut helper, _) = listener.accept().unwrap();
        let thread = std::thread::spawn(move || {
            let mut record = [0u8; 2 * EVENT_BYTES];
            helper.read_exact(&mut record).unwrap();
            helper.write_all(&ack(1, key, down)).unwrap();
        });
        assert_eq!(
            sink.write(&encode_key(Key::W, true)),
            Err("SinkDeliveryUnacknowledged")
        );
        thread.join().unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let (path, listener) = socket(&dir, 0o600);
    let mut sink = SeatSocketSink::connect(&path, crate::syscall::geteuid(), "wayland-77").unwrap();
    let (mut helper, _) = listener.accept().unwrap();
    let thread = std::thread::spawn(move || {
        let mut record = [0u8; 2 * EVENT_BYTES];
        for count in 1..=2 {
            helper.read_exact(&mut record).unwrap();
            helper.write_all(&ack_of(count, &record)).unwrap();
        }
    });
    assert_eq!(sink.write(&encode_key(Key::W, true)), Ok(()));
    assert_eq!(sink.write(&encode_key(Key::W, false)), Ok(()));
    thread.join().unwrap();
    let expected = chain(&chain("", 1, Key::W, true), 2, Key::W, false);
    assert_eq!(sink.transcript, expected);
}

/// A verified helper that has since been replaced gets no further event: the process at the verified id is no longer
/// the one that was checked.
#[test]
fn a_helper_replaced_after_it_was_verified_gets_no_further_event() {
    use crate::autotune::research::scripted_input::encode_key;
    let dir = tempfile::tempdir().unwrap();
    let uid = crate::syscall::geteuid();
    let (path, listener) = socket(&dir, 0o600);
    let mut sink = SeatSocketSink::connect(&path, uid, "wayland-77").unwrap();
    let (mut helper, _) = listener.accept().unwrap();
    // The test process stands as the helper: it listens on the socket.
    sink.require_helper(&std::env::current_exe().unwrap(), uid)
        .unwrap();
    // Another process under the same id: its start time differs.
    sink.helper.as_mut().unwrap().start_ticks += 1;
    assert_eq!(
        sink.write(&encode_key(Key::W, true)),
        Err("LongInputHelperChanged")
    );
    assert_eq!(sink.receipt(), Err("SinkTransactionTerminated"));
    let mut received = Vec::new();
    helper.read_to_end(&mut received).unwrap();
    assert!(received.is_empty(), "nothing was sent to the replacement");
}
