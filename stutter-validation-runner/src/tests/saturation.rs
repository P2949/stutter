//! A saturated runner stays answerable: bounded ordinary workers and queue, one reserved
//! recovery slot that only serves status and cancellation, and a prompt Busy beyond that.
use std::{os::unix::net::UnixStream, sync::Arc, time::Duration};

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
