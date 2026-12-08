//! Audit 35 section 2: the PID 1 fallback over a fake system bus. Every answer must come from its exact expected sender with its
//! exact shape, and the owner and the unit's main process must not change while it is asked.
use std::{
    os::unix::net::UnixStream,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use super::super::{system::*, *};
use crate::integrations::dbus::fake::{Call, Reply, serve};

const OWNER: &str = ":1.5";
const UNIT: &str = "/org/freedesktop/systemd1/unit/user_401000_2eservice";

fn body(write: impl FnOnce(&mut Writer)) -> Vec<u8> {
    let mut writer = Writer::default();
    write(&mut writer);
    writer.buf
}

fn variant_u32(value: u32) -> Vec<u8> {
    body(|w| {
        w.signature("u");
        w.u32(value);
    })
}

/// `ExecStart` as systemd marshals it: a variant of `a(sasbttttuii)`.
fn exec_start(path: &str, argv: &[&str]) -> Vec<u8> {
    body(|w| {
        w.signature("a(sasbttttuii)");
        w.align(4);
        let at = w.buf.len();
        w.buf.extend([0u8; 4]);
        w.align(8);
        let start = w.buf.len();
        w.string(path);
        w.string_array(&argv.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>());
        w.bool(false);
        for _ in 0..4 {
            w.u64(0);
        }
        w.u32(0);
        w.u32(0);
        w.u32(0);
        let length = (w.buf.len() - start) as u32;
        w.buf[at..at + 4].copy_from_slice(&length.to_le_bytes());
    })
}

/// A faithful system manager on the fake bus, with one deviation chosen by `tamper`.
fn system_bus(tamper: impl Fn(&Call, usize) -> Option<Reply> + Send + 'static) -> DbusClient {
    let (client_end, server_end) = UnixStream::pair().unwrap();
    let seen = Arc::new(AtomicUsize::new(0));
    serve(server_end, move |call| {
        let index = seen.fetch_add(1, Ordering::Relaxed);
        if let Some(reply) = tamper(call, index) {
            return reply;
        }
        match call.member.as_str() {
            "GetNameOwner" => Reply::Body("s".into(), body(|w| w.string(OWNER))),
            "GetConnectionUnixProcessID" => Reply::Body("u".into(), body(|w| w.u32(1))),
            "GetUnit" => Reply::BodyFrom("o".into(), body(|w| w.string(UNIT)), OWNER),
            "Get" if call.body.windows(7).any(|bytes| bytes == b"MainPID") => {
                Reply::BodyFrom("v".into(), variant_u32(2463), OWNER)
            }
            "Get" => Reply::BodyFrom(
                "v".into(),
                exec_start("/run/systemd", &["systemd", "--user"]),
                OWNER,
            ),
            _ => Reply::Error("org.test.Unexpected"),
        }
    });
    DbusClient::from_stream(client_end, 1000).unwrap()
}

#[test]
fn faithful_answers_from_their_exact_senders_are_read_in_full() {
    let mut client = system_bus(|_, _| None);
    let answers = system_manager_answers(&mut client, 1000).expect("faithful answers");
    assert_eq!((answers.owner_pid, answers.main_pid), (1, 2463));
    let Value::Array(commands) = answers.exec_start else {
        panic!("ExecStart is an array");
    };
    assert_eq!(commands.len(), 1);
}

#[test]
fn a_foreign_sender_on_any_answer_is_refused() {
    // The bus identity queries answered by someone other than the bus.
    let mut client = system_bus(|call, _| {
        (call.member == "GetConnectionUnixProcessID")
            .then(|| Reply::BodyFrom("u".into(), body(|w| w.u32(1)), ":1.66"))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
    let mut client = system_bus(|call, _| {
        (call.member == "GetNameOwner")
            .then(|| Reply::BodyFrom("s".into(), body(|w| w.string(OWNER)), ":1.66"))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
    // Otherwise plausible unit answers from a peer other than PID 1's own connection.
    let mut client = system_bus(|call, _| {
        (call.member == "GetUnit")
            .then(|| Reply::BodyFrom("o".into(), body(|w| w.string(UNIT)), ":1.66"))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
    let mut client = system_bus(|call, _| {
        (call.member == "Get").then(|| Reply::Body("v".into(), variant_u32(2463)))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
}

#[test]
fn malformed_answers_are_refused() {
    // The unit named by a string, not an object path.
    let mut client = system_bus(|call, _| {
        (call.member == "GetUnit")
            .then(|| Reply::BodyFrom("s".into(), body(|w| w.string(UNIT)), OWNER))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
    // A main process that is not a u32.
    let mut client = system_bus(|call, _| {
        (call.member == "Get" && call.body.windows(7).any(|bytes| bytes == b"MainPID")).then(|| {
            Reply::BodyFrom(
                "v".into(),
                body(|w| {
                    w.signature("s");
                    w.string("2463");
                }),
                OWNER,
            )
        })
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
    // An owner pid that is not a u32.
    let mut client = system_bus(|call, _| {
        (call.member == "GetConnectionUnixProcessID")
            .then(|| Reply::Body("s".into(), body(|w| w.string("1"))))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
}

#[test]
fn an_owner_or_main_process_that_changes_while_asked_is_refused() {
    let owners = Arc::new(AtomicUsize::new(0));
    let mut client = system_bus(move |call, _| {
        (call.member == "GetNameOwner" && owners.fetch_add(1, Ordering::Relaxed) > 0)
            .then(|| Reply::Body("s".into(), body(|w| w.string(":1.6"))))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
    let mains = Arc::new(AtomicUsize::new(0));
    let mut client = system_bus(move |call, _| {
        (call.member == "Get"
            && call.body.windows(7).any(|bytes| bytes == b"MainPID")
            && mains.fetch_add(1, Ordering::Relaxed) > 0)
            .then(|| Reply::BodyFrom("v".into(), variant_u32(2464), OWNER))
    });
    assert!(system_manager_answers(&mut client, 1000).is_err());
}

#[test]
fn only_a_system_account_other_than_the_caller_is_a_trusted_bus_peer() {
    assert!(system_bus_peer_trusted(0, 1000));
    assert!(system_bus_peer_trusted(4, 1000));
    assert!(!system_bus_peer_trusted(1000, 1000));
    assert!(!system_bus_peer_trusted(1001, 1000));
    assert!(!system_bus_peer_trusted(0, 0));
}

/// Audit 36 section 5.2: the bound is a deadline, not only a final check. A bus that stalls on one answer ends the exchange at
/// the overall deadline, well before the stalled request's own two-second timeout, and nothing is attested.
#[test]
fn a_stalled_bus_ends_the_fallback_at_its_deadline() {
    let mut client = system_bus(|call, _| {
        (call.member == "GetUnit").then(|| {
            std::thread::sleep(std::time::Duration::from_secs(3));
            Reply::Error("org.test.Late")
        })
    });
    let started = Instant::now();
    client.set_deadline(Some(started + std::time::Duration::from_millis(300)));
    let answer = system_manager_answers(&mut client, 401_000);
    let elapsed = started.elapsed();
    assert!(
        matches!(answer, Err(DbusError::TimedOut)),
        "{:?}",
        answer.err()
    );
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "the stalled call outlived the overall deadline: {elapsed:?}"
    );
}

/// Live host only (`--ignored`): the complete fallback against the real system bus stays inside its bound.
#[test]
#[ignore = "reads the live host's system bus"]
fn the_live_system_manager_answers_within_the_bound() {
    let uid = crate::syscall::geteuid();
    let started = Instant::now();
    let mut client = system_bus_client(started + SYSTEM_MANAGER_BOUND).expect("trusted system bus");
    let answers = system_manager_answers(&mut client, uid).expect("live answers");
    let elapsed = started.elapsed();
    eprintln!(
        "LIVE system manager fallback: {elapsed:?}, MainPID {}",
        answers.main_pid
    );
    assert_eq!(answers.owner_pid, 1);
    assert!(elapsed <= SYSTEM_MANAGER_BOUND);
}
