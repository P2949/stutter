use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};

use super::{MANIFEST, Scratch, authorization, envelope, me, observation, peer};
use crate::{
    authorization::Denial,
    boot::BootControl,
    client::Client,
    model::{Authorization, Envelope, ErrorCode, Request, ResponseStatus},
    process::ActionExecutor,
    protocol::{read_frame, write_frame},
    server::{RebootTestGate, Server},
    state::StateDir,
};

#[derive(Default)]
pub(super) struct Calls(pub(super) Mutex<Vec<String>>);

pub(super) struct FakeExecutor(pub(super) Arc<Calls>);

impl ActionExecutor for FakeExecutor {
    fn live_suite(&self, _a: &Authorization, e: &Envelope) -> Result<Value, Denial> {
        self.0
            .0
            .lock()
            .unwrap()
            .push(format!("suite:{}", e.task_id));
        Ok(json!({"exit_code": 0}))
    }
    fn scheduler_burst(&self, _a: &Authorization, e: &Envelope) -> Result<Value, Denial> {
        self.0
            .0
            .lock()
            .unwrap()
            .push(format!("burst:{}", e.task_id));
        Ok(json!({"pid": 1}))
    }
}

pub(super) struct FakeBoot {
    pub(super) calls: Arc<Calls>,
    pub(super) state_dir: std::path::PathBuf,
    pub(super) fail_reboot: bool,
    pub(super) fail_restore: bool,
    pub(super) one_shot: Mutex<Option<String>>,
}

impl BootControl for FakeBoot {
    fn set_next_boot(&self, entry: &str) -> Result<(), String> {
        let state = fs::read_to_string(self.state_dir.join("boot-state.json")).unwrap();
        assert!(
            state.contains(&format!("\"pending_boot_entry\": \"{entry}\"")),
            "{state}"
        );
        self.calls.0.lock().unwrap().push(format!("next:{entry}"));
        *self.one_shot.lock().unwrap() = Some(entry.to_owned());
        Ok(())
    }
    fn oneshot_entry(&self) -> Result<Option<String>, String> {
        Ok(self.one_shot.lock().unwrap().clone())
    }
    fn restore_default(&self) -> Result<(), String> {
        self.calls.0.lock().unwrap().push("restore".to_owned());
        if self.fail_restore {
            return Err("clear refused".to_owned());
        }
        *self.one_shot.lock().unwrap() = None;
        Ok(())
    }
    fn reboot(&self) -> Result<(), String> {
        // The durable budget and resume flag must already be on disk when the reboot starts.
        let state = fs::read_to_string(self.state_dir.join("boot-state.json")).unwrap();
        assert!(state.contains("\"resume_pending\": true"), "{state}");
        self.calls.0.lock().unwrap().push("reboot".to_owned());
        if self.fail_reboot {
            Err("reboot refused".to_owned())
        } else {
            Ok(())
        }
    }
}

pub(super) fn server(scratch: &Scratch, fail_reboot: bool) -> (Server, Arc<Calls>) {
    let calls = Arc::new(Calls::default());
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let server = Server::new(
        authorization("/repo"),
        StateDir(state_dir.clone()),
        Arc::new(FakeExecutor(calls.clone())),
        Arc::new(FakeBoot {
            calls: calls.clone(),
            state_dir,
            fail_reboot,
            fail_restore: false,
            one_shot: Mutex::new(None),
        }),
    );
    (server, calls)
}

fn rejected_with(server: &Server, uid: u32, task: &str, body: Request) -> ErrorCode {
    let response = server.handle(peer(uid), envelope(task, body));
    assert_ne!(response.status, ResponseStatus::Ok, "{response:?}");
    response.error.unwrap().code
}

#[test]
fn authorized_requests_are_receipted_and_unauthorized_peers_cannot_overwrite_them() {
    let scratch = Scratch::new("server-ok");
    let (server, calls) = server(&scratch, false);
    let request = envelope("live-observation", observation());
    let ok = server.handle(peer(me()), request.clone());
    assert_eq!(ok.status, ResponseStatus::Ok);
    assert_eq!(
        calls.0.lock().unwrap().as_slice(),
        ["suite:live-observation"]
    );
    let receipt = ok.receipt.expect("receipt id");
    assert!(server.state.receipts().join(&receipt).is_file());
    let original = fs::read(server.state.receipts().join(&receipt)).unwrap();
    let replay = server.handle(peer(me()), request.clone());
    assert_eq!(replay.status, ResponseStatus::Ok);
    assert_eq!(replay.receipt.as_deref(), Some(receipt.as_str()));
    assert_eq!(calls.0.lock().unwrap().len(), 1, "settled replay ran twice");
    let denied = server.handle(peer(me() + 1), request.clone());
    assert_eq!(denied.status, ResponseStatus::Rejected);
    assert!(
        denied.receipt.is_none(),
        "unauthorized peers are not receipted"
    );
    assert_eq!(
        fs::read(server.state.receipts().join(&receipt)).unwrap(),
        original
    );
    let mut conflicting = envelope(
        "overhead-controlled",
        Request::ExecuteLiveSuite {
            suite: crate::model::LiveSuite::Overhead,
            attempt: 1,
            seconds: Some(20),
            rounds: None,
            benefit: None,
            mutation: None,
        },
    );
    conflicting.request_id = request.request_id.clone();
    let conflict = server.handle(peer(me()), conflicting.clone());
    assert_eq!(conflict.status, ResponseStatus::Rejected);
    let again = server.handle(peer(me()), conflicting);
    assert_eq!(again.status, ResponseStatus::Rejected, "rejected replay");
    assert_eq!(
        fs::read(server.state.receipts().join(&receipt)).unwrap(),
        original
    );
    assert_eq!(calls.0.lock().unwrap().len(), 1, "conflicting replay ran");
    assert_eq!(
        calls.0.lock().unwrap().len(),
        1,
        "a rejected request executes nothing"
    );
}

struct DuplicateBarrierExecutor {
    started: Arc<Barrier>,
    release: Arc<Barrier>,
    pub(super) calls: Arc<AtomicUsize>,
}

impl ActionExecutor for DuplicateBarrierExecutor {
    fn live_suite(
        &self,
        _authorization: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.started.wait();
        self.release.wait();
        Ok(json!({"exit_code": 0}))
    }

    fn scheduler_burst(
        &self,
        _authorization: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        Ok(json!({"completed": true}))
    }
}

#[test]
fn concurrent_duplicate_request_cannot_dispatch_effect_twice() {
    let scratch = Scratch::new("server-concurrent-duplicate");
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let server = Arc::new(Server::new(
        authorization("/repo"),
        StateDir(state_dir.clone()),
        Arc::new(DuplicateBarrierExecutor {
            started: started.clone(),
            release: release.clone(),
            calls: calls.clone(),
        }),
        Arc::new(FakeBoot {
            calls: Arc::new(Calls::default()),
            state_dir,
            fail_reboot: false,
            fail_restore: false,
            one_shot: Mutex::new(None),
        }),
    ));
    let request = envelope("live-observation", observation());
    let first_server = server.clone();
    let first_request = request.clone();
    let first = std::thread::spawn(move || first_server.handle(peer(me()), first_request));
    started.wait();

    let duplicate = server.handle(peer(me()), request.clone());

    assert_eq!(duplicate.status, ResponseStatus::Rejected);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    release.wait();
    assert_eq!(first.join().unwrap().status, ResponseStatus::Ok);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let replay = server.handle(peer(me()), request);
    assert_eq!(replay.status, ResponseStatus::Ok);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

struct ReceiptFailureExecutor {
    pub(super) calls: AtomicUsize,
    receipts: std::path::PathBuf,
}

impl ActionExecutor for ReceiptFailureExecutor {
    fn live_suite(
        &self,
        _authorization: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        fs::set_permissions(&self.receipts, fs::Permissions::from_mode(0o500)).unwrap();
        Ok(json!({"exit_code": 0}))
    }

    fn scheduler_burst(
        &self,
        _authorization: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        Ok(json!({"completed": true}))
    }
}

#[test]
fn effect_without_receipt_leaves_unresolved_intent_and_replay_does_not_repeat() {
    let scratch = Scratch::new("server-effect-before-receipt");
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let receipts = state_dir.join("privileged-receipts");
    let calls = Arc::new(ReceiptFailureExecutor {
        calls: AtomicUsize::new(0),
        receipts: receipts.clone(),
    });
    let server = Server::new(
        authorization("/repo"),
        StateDir(state_dir.clone()),
        calls.clone(),
        Arc::new(FakeBoot {
            calls: Arc::new(Calls::default()),
            state_dir,
            fail_reboot: false,
            fail_restore: false,
            one_shot: Mutex::new(None),
        }),
    );
    let request = envelope("live-observation", observation());

    let first = server.handle(peer(me()), request.clone());

    assert_eq!(first.status, ResponseStatus::Ok);
    assert!(first.receipt.is_none(), "receipt persistence should fail");
    assert_eq!(calls.calls.load(Ordering::SeqCst), 1);
    fs::set_permissions(&receipts, fs::Permissions::from_mode(0o700)).unwrap();
    let replay = server.handle(peer(me()), request);
    assert_eq!(replay.status, ResponseStatus::Rejected);
    assert_eq!(calls.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn unresolved_reserved_request_is_refused_without_reexecution() {
    let scratch = Scratch::new("server-unresolved");
    let (server, calls) = server(&scratch, false);
    let request = envelope("live-observation", observation());
    let digest = stutter_core::hash::sha256_hex(&serde_json::to_vec(&request).unwrap());
    assert!(matches!(
        server
            .state
            .reserve_request("core-abc1234-1", &request.request_id, &digest)
            .unwrap(),
        crate::state::RequestReservation::New
    ));

    let response = server.handle(peer(me()), request);

    assert_eq!(response.status, ResponseStatus::Rejected);
    assert_eq!(calls.0.lock().unwrap().len(), 0);
}

struct CancellableExecutor {
    started: Arc<Barrier>,
    cancelled: Arc<AtomicBool>,
}

struct CancelSignalExecutor(std::sync::mpsc::Sender<()>);

impl ActionExecutor for CancelSignalExecutor {
    fn request_cancel(&self) {
        let _ = self.0.send(());
    }

    fn live_suite(&self, _auth: &Authorization, _envelope: &Envelope) -> Result<Value, Denial> {
        Err((
            ErrorCode::ExecutionFailed,
            "unused test executor".to_owned(),
        ))
    }

    fn scheduler_burst(
        &self,
        _auth: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        Err((
            ErrorCode::ExecutionFailed,
            "unused test executor".to_owned(),
        ))
    }
}

impl ActionExecutor for CancellableExecutor {
    fn request_cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    fn live_suite(&self, _auth: &Authorization, _envelope: &Envelope) -> Result<Value, Denial> {
        self.started.wait();
        while !self.cancelled.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        Err((
            ErrorCode::ExecutionFailed,
            "cancelled by request".to_owned(),
        ))
    }

    fn scheduler_burst(
        &self,
        _auth: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        unreachable!("not granted in this cancellation fixture")
    }
}

#[test]
fn cancellation_stops_active_contained_work_and_persists_sticky_state() {
    let scratch = Scratch::new("server-cancel-active");
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let started = Arc::new(Barrier::new(2));
    let cancelled = Arc::new(AtomicBool::new(false));
    let executor = Arc::new(CancellableExecutor {
        started: started.clone(),
        cancelled: cancelled.clone(),
    });
    let server = Arc::new(Server::new(
        authorization("/repo"),
        StateDir(state_dir.clone()),
        executor,
        Arc::new(FakeBoot {
            calls: Arc::new(Calls::default()),
            state_dir,
            fail_reboot: false,
            fail_restore: false,
            one_shot: Mutex::new(None),
        }),
    ));
    let action_server = server.clone();
    let action = std::thread::spawn(move || {
        action_server.handle(peer(me()), envelope("live-observation", observation()))
    });
    started.wait();

    let response = server.handle(
        peer(me()),
        envelope("kernel-matrix", Request::CancelCampaign),
    );

    assert_eq!(response.status, ResponseStatus::Ok, "{response:?}");
    assert_eq!(action.join().unwrap().status, ResponseStatus::Failed);
    assert!(server.state.load("core-abc1234-1").unwrap().cancelled);
    assert!(cancelled.load(Ordering::SeqCst));
}

#[test]
fn cancellation_after_reboot_admission_prevents_the_external_reboot() {
    let scratch = Scratch::new("server-cancel-admitted-reboot");
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let calls = Arc::new(Calls::default());
    let (cancel_tx, cancel_rx) = std::sync::mpsc::channel();
    let server = Arc::new(Server::new(
        authorization("/repo"),
        StateDir(state_dir.clone()),
        Arc::new(CancelSignalExecutor(cancel_tx)),
        Arc::new(FakeBoot {
            calls: calls.clone(),
            state_dir,
            fail_reboot: false,
            fail_restore: false,
            one_shot: Mutex::new(None),
        }),
    ));
    let gate = Arc::new(RebootTestGate {
        entered: std::sync::Barrier::new(2),
        release: std::sync::Barrier::new(2),
    });
    server.set_before_reboot_gate(gate.clone());

    let reboot_server = server.clone();
    let reboot = std::thread::spawn(move || {
        reboot_server.handle(peer(me()), envelope("kernel-matrix", Request::Reboot))
    });
    gate.entered.wait();

    let cancel_server = server.clone();
    let cancel = std::thread::spawn(move || {
        cancel_server.handle(
            peer(me()),
            envelope("kernel-matrix", Request::CancelCampaign),
        )
    });
    cancel_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("cancellation is signalled before it waits on the admitted reboot");
    gate.release.wait();

    assert_eq!(
        reboot.join().unwrap().error.unwrap().code,
        ErrorCode::Cancelled
    );
    assert_eq!(cancel.join().unwrap().status, ResponseStatus::Ok);
    let state = server.state.load("core-abc1234-1").unwrap();
    assert!(state.cancelled);
    assert!(!state.resume_pending);
    assert_eq!(state.reboots_used, 0);
    assert!(!calls.0.lock().unwrap().iter().any(|call| call == "reboot"));
}

#[test]
fn unknown_uid_and_unapproved_requests_never_reach_the_executor() {
    let scratch = Scratch::new("server-deny");
    let (server, calls) = server(&scratch, false);
    assert_eq!(
        rejected_with(&server, me() + 1, "live-observation", observation()),
        ErrorCode::UnauthorizedPeer
    );
    assert_eq!(
        rejected_with(&server, me(), "game-runnable", observation()),
        ErrorCode::TaskNotPermitted
    );
    assert!(calls.0.lock().unwrap().is_empty());
}

#[test]
fn the_reboot_budget_is_enforced_and_state_is_durable_before_each_reboot() {
    let scratch = Scratch::new("server-budget");
    let (server, calls) = server(&scratch, false);
    for expected in 1..=2 {
        let response = server.handle(peer(me()), envelope("kernel-matrix", Request::Reboot));
        assert_eq!(response.status, ResponseStatus::Ok, "{response:?}");
        assert_eq!(response.data.unwrap()["reboots_used"], expected);
    }
    assert_eq!(
        rejected_with(&server, me(), "kernel-matrix", Request::Reboot),
        ErrorCode::RebootBudgetExhausted
    );
    assert_eq!(
        calls
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|c| *c == "reboot")
            .count(),
        2
    );
    let state = server.state.load("core-abc1234-1").unwrap();
    assert_eq!((state.reboots_used, state.resume_pending), (2, true));
}

#[test]
fn an_ambiguous_failed_reboot_keeps_the_budget_reserved_for_recovery() {
    let scratch = Scratch::new("server-reboot-fail");
    let (server, _) = server(&scratch, true);
    let response = server.handle(peer(me()), envelope("kernel-matrix", Request::Reboot));
    assert_eq!(response.status, ResponseStatus::Failed);
    assert!(response.error.unwrap().message.contains("ambiguous"));
    let state = server.state.load("core-abc1234-1").unwrap();
    assert_eq!((state.reboots_used, state.resume_pending), (1, true));
}

#[test]
fn corrupt_state_stops_everything_and_never_reboots() {
    let scratch = Scratch::new("server-corrupt");
    let (server, calls) = server(&scratch, false);
    fs::write(server.state.state_path(), b"{ not json").unwrap();
    for body in [Request::Reboot, observation(), Request::Status] {
        let task = if matches!(body, Request::Reboot) {
            "kernel-matrix"
        } else if matches!(body, Request::Status) {
            "status"
        } else {
            "live-observation"
        };
        assert_eq!(
            rejected_with(&server, me(), task, body),
            ErrorCode::CorruptState
        );
    }
    assert!(
        calls.0.lock().unwrap().is_empty(),
        "nothing ran and no reboot was attempted"
    );
    // A state file for another campaign is equally corrupt.
    fs::write(
        server.state.state_path(),
        br#"{"schema_version":1,"campaign_id":"someone-else"}"#,
    )
    .unwrap();
    assert_eq!(
        rejected_with(&server, me(), "kernel-matrix", Request::Reboot),
        ErrorCode::CorruptState
    );
}

#[test]
fn boot_selection_is_recorded_and_unauthorized_entries_are_refused() {
    let scratch = Scratch::new("server-boot");
    let (server, calls) = server(&scratch, false);
    let ok = server.handle(
        peer(me()),
        envelope(
            "kernel-matrix",
            Request::SetNextBoot {
                entry_id: "kernel-b".into(),
            },
        ),
    );
    assert_eq!(ok.status, ResponseStatus::Ok);
    assert_eq!(
        server
            .state
            .load("core-abc1234-1")
            .unwrap()
            .pending_boot_entry
            .as_deref(),
        Some("kernel-b")
    );
    assert_eq!(
        rejected_with(
            &server,
            me(),
            "kernel-matrix",
            Request::SetNextBoot {
                entry_id: "evil".into()
            }
        ),
        ErrorCode::BootEntryNotAuthorized
    );
    assert_eq!(calls.0.lock().unwrap().as_slice(), ["next:kernel-b"]);
    let resumed = server.handle(
        peer(me()),
        envelope("kernel-matrix", Request::ResumeCampaign),
    );
    assert_eq!(resumed.status, ResponseStatus::Ok);
    assert_eq!(
        server
            .state
            .load("core-abc1234-1")
            .unwrap()
            .pending_boot_entry,
        None
    );
}

#[test]
fn cancellation_blocks_further_work_but_not_status() {
    let scratch = Scratch::new("server-cancel");
    let (server, calls) = server(&scratch, false);
    let cancelled = server.handle(
        peer(me()),
        envelope("kernel-matrix", Request::CancelCampaign),
    );
    assert_eq!(cancelled.status, ResponseStatus::Ok);
    assert_eq!(cancelled.data.unwrap()["boot_restored"], true);
    assert_eq!(
        rejected_with(&server, me(), "live-observation", observation()),
        ErrorCode::Cancelled
    );
    assert_eq!(
        rejected_with(&server, me(), "kernel-matrix", Request::Reboot),
        ErrorCode::Cancelled
    );
    assert_eq!(
        server
            .handle(peer(me()), envelope("status", Request::Status))
            .status,
        ResponseStatus::Ok
    );
    assert_eq!(
        calls.0.lock().unwrap().as_slice(),
        ["restore"],
        "cancelling drops a pending one-shot boot selection and nothing else ran"
    );
}

#[test]
fn the_socket_protocol_authenticates_the_peer_with_kernel_credentials() {
    let scratch = Scratch::new("server-socket");
    let (server, _) = server(&scratch, false);
    let server = Arc::new(server);
    let socket = scratch.path().join("runner.sock");
    let serving = Arc::clone(&server);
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
    let client = Client {
        socket: &socket,
        campaign_id: "core-abc1234-1",
        manifest_sha256: MANIFEST,
    };
    // The test process's own uid is the configured owner, so the kernel-reported peer matches.
    if crate::sys::effective_uid() != 0 {
        let response = client.send("live-observation", observation()).unwrap();
        assert_eq!(response.status, ResponseStatus::Ok, "{response:?}");
        let status = client.send("status", Request::Status).unwrap();
        assert_eq!(status.data.unwrap()["campaign_id"], "core-abc1234-1");
    }
    // A client claiming another campaign is rejected whatever the socket says.
    let stranger = Client {
        socket: &socket,
        campaign_id: "core-other",
        manifest_sha256: MANIFEST,
    };
    let response = stranger.send("live-observation", observation()).unwrap();
    assert_ne!(response.status, ResponseStatus::Ok);
    // Garbage and oversized frames get a structured rejection, not a crash.
    let mut raw = UnixStream::connect(&socket).unwrap();
    std::io::Write::write_all(&mut raw, &(10_000_000_u32).to_be_bytes()).unwrap();
    let response: crate::model::Response = read_frame(&mut raw).unwrap();
    assert_eq!(response.status, ResponseStatus::Rejected);
    let mut malformed = UnixStream::connect(&socket).unwrap();
    write_frame(&mut malformed, &json!({"not": "an envelope"})).unwrap();
    let response: crate::model::Response = read_frame(&mut malformed).unwrap();
    assert_eq!(response.error.unwrap().code, ErrorCode::InvalidArgument);
}
