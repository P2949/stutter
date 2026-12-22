//! A saturated runner stays answerable: bounded ordinary workers and queue, one reserved
//! recovery slot that only serves status and cancellation, and a prompt Busy beyond that.
use std::{
    io::Write,
    os::unix::net::UnixStream,
    sync::Arc,
    time::{Duration, Instant},
};

use super::{MANIFEST, Scratch, observation, server::server};
use crate::{
    client::Client,
    model::{ErrorCode, Request, ResponseStatus},
    protocol::read_frame,
};

#[test]
fn a_saturated_runner_still_answers_status_refuses_ordinary_work_and_says_busy_beyond() {
    if crate::sys::effective_uid() == 0 {
        return;
    }
    let scratch = Scratch::new("server-saturated");
    let (server, _) = server(&scratch, false);
    let socket = scratch.path().join("runner.sock");
    let serving = Arc::new(server);
    let path = socket.clone();
    std::thread::spawn(move || {
        let _ = serving.serve(&path);
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // Four workers and eight queue places, all held by connections that never send a byte.
    let idle: Vec<UnixStream> = (0..12)
        .map(|_| {
            let held = UnixStream::connect(&socket).unwrap();
            std::thread::sleep(Duration::from_millis(30));
            held
        })
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    let client = Client {
        socket: &socket,
        campaign_id: "core-abc1234-1",
        manifest_sha256: MANIFEST,
    };
    // Recovery access survives: status is answered, ordinary work is refused as Busy.
    let status = client.send("status", Request::Status).unwrap();
    assert_eq!(status.status, ResponseStatus::Ok, "{status:?}");
    let ordinary = client.send("live-observation", observation()).unwrap();
    assert_eq!(
        ordinary.error.clone().map(|e| e.code),
        Some(ErrorCode::Busy),
        "{ordinary:?}"
    );
    // With the recovery slot held as well, the next connection is told Busy at once.
    // One connection is being read by the recovery thread and one waits in its single place.
    let held: Vec<UnixStream> = (0..2)
        .map(|_| {
            let held = UnixStream::connect(&socket).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            held
        })
        .collect();
    let mut beyond = UnixStream::connect(&socket).unwrap();
    beyond
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let response: crate::model::Response = read_frame(&mut beyond).unwrap();
    assert_eq!(response.error.unwrap().code, ErrorCode::Busy);
    drop((idle, held));
}

/// The recovery thread reads one client at a time, so a client that never finishes its request may hold it only until
/// that request's absolute deadline; a status request queued behind it is still answered.
#[test]
fn a_trickling_client_holds_the_recovery_thread_no_longer_than_its_deadline() {
    if crate::sys::effective_uid() == 0 {
        return;
    }
    let scratch = Scratch::new("server-trickle");
    let (server, _) = server(&scratch, false);
    let socket = scratch.path().join("runner.sock");
    let serving = Arc::new(server);
    let path = socket.clone();
    std::thread::spawn(move || {
        let _ = serving.serve(&path);
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let idle: Vec<UnixStream> = (0..12)
        .map(|_| {
            let held = UnixStream::connect(&socket).unwrap();
            std::thread::sleep(Duration::from_millis(30));
            held
        })
        .collect();
    let mut trickler = UnixStream::connect(&socket).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // A frame announced as 64 bytes, then one byte every half second for longer than any deadline.
    std::thread::spawn(move || {
        let _ = trickler.write_all(&64_u32.to_be_bytes());
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(500));
            if trickler.write_all(b" ").is_err() {
                break;
            }
        }
    });
    let client = Client {
        socket: &socket,
        campaign_id: "core-abc1234-1",
        manifest_sha256: MANIFEST,
    };
    let started = Instant::now();
    let status = client.send("status", Request::Status).unwrap();
    assert_eq!(status.status, ResponseStatus::Ok, "{status:?}");
    let waited = started.elapsed();
    assert!(
        waited > Duration::from_secs(5),
        "answered past the trickler: {waited:?}"
    );
    assert!(waited < Duration::from_secs(12), "held for {waited:?}");
    drop(idle);
}

/// The peer is authenticated as it is accepted: another user is refused before a byte of its request is read, so it
/// never takes a worker or a queue place.
#[test]
fn another_user_is_refused_before_its_request_is_read() {
    if crate::sys::effective_uid() == 0 {
        return;
    }
    let scratch = Scratch::new("server-foreign-peer");
    let (mut serving, _) = server(&scratch, false);
    serving.authorization.owner_uid = super::me() + 1;
    let socket = scratch.path().join("runner.sock");
    let serving = Arc::new(serving);
    let path = socket.clone();
    std::thread::spawn(move || {
        let _ = serving.serve(&path);
    });
    for _ in 0..100 {
        if socket.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let started = Instant::now();
    let mut foreign = UnixStream::connect(&socket).unwrap();
    foreign
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let response: crate::model::Response = read_frame(&mut foreign).unwrap();
    assert_eq!(response.error.unwrap().code, ErrorCode::UnauthorizedPeer);
    assert!(started.elapsed() < Duration::from_secs(2));
}
