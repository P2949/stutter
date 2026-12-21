//! Boot operations that fail halfway: the intent stays durable, nothing is refunded or cleared
//! on an ambiguous outcome, and a failed clear is reported rather than assumed.
use std::{
    fs,
    sync::{Arc, Mutex},
};

use super::{
    Scratch, authorization, envelope, me, peer,
    server::{Calls, FakeBoot, FakeExecutor},
};
use crate::{
    boot::BootControl,
    model::{ErrorCode, Request, ResponseStatus},
    server::Server,
    state::StateDir,
};

/// Selection fails, or reads back as a different entry.
struct Broken {
    set: Result<(), String>,
    readback: Option<String>,
}

impl BootControl for Broken {
    fn set_next_boot(&self, _: &str) -> Result<(), String> {
        self.set.clone()
    }
    fn reboot(&self) -> Result<(), String> {
        Err("not used".into())
    }
    fn oneshot_entry(&self) -> Result<Option<String>, String> {
        Ok(self.readback.clone())
    }
}

fn server_with(scratch: &Scratch, boot: Arc<dyn BootControl>) -> Server {
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    Server::new(
        authorization("/repo"),
        StateDir(state_dir),
        Arc::new(FakeExecutor(Arc::new(Calls::default()))),
        boot,
    )
}

fn pending(server: &Server) -> Option<String> {
    server
        .state
        .load("core-abc1234-1")
        .unwrap()
        .pending_boot_entry
}

#[test]
fn a_selection_that_fails_or_reads_back_wrong_leaves_the_prepared_intent_durable() {
    for (set, readback, code) in [
        (
            Err("grub-reboot failed".to_owned()),
            None,
            ErrorCode::Unsupported,
        ),
        (
            Ok(()),
            Some("kernel-a".to_owned()),
            ErrorCode::ExecutionFailed,
        ),
        (Ok(()), None, ErrorCode::ExecutionFailed),
    ] {
        let scratch = Scratch::new("boot-ops-select");
        let server = server_with(&scratch, Arc::new(Broken { set, readback }));
        let response = server.handle(
            peer(me()),
            envelope(
                "kernel-matrix",
                Request::SetNextBoot {
                    entry_id: "kernel-b".into(),
                },
            ),
        );
        assert_eq!(response.error.unwrap().code, code);
        // The command may have taken effect: the intent stays, so recovery can clear it.
        assert_eq!(pending(&server).as_deref(), Some("kernel-b"));
    }
}

#[test]
fn a_clear_that_fails_keeps_the_intent_and_the_resume_flag_and_is_reported() {
    let scratch = Scratch::new("boot-ops-clear");
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let calls = Arc::new(Calls::default());
    let server = server_with(
        &scratch,
        Arc::new(FakeBoot {
            calls,
            state_dir,
            fail_reboot: false,
            fail_restore: true,
            one_shot: Mutex::new(None),
        }),
    );
    let set = server.handle(
        peer(me()),
        envelope(
            "kernel-matrix",
            Request::SetNextBoot {
                entry_id: "kernel-b".into(),
            },
        ),
    );
    assert_eq!(set.status, ResponseStatus::Ok);
    let resumed = server.handle(
        peer(me()),
        envelope("kernel-matrix", Request::ResumeCampaign),
    );
    assert_eq!(resumed.error.unwrap().code, ErrorCode::Unsupported);
    assert_eq!(
        pending(&server).as_deref(),
        Some("kernel-b"),
        "not cleared on failure"
    );
    // Cancellation is sticky even though the clear failed, and says so instead of claiming it.
    let cancelled = server.handle(
        peer(me()),
        envelope("kernel-matrix", Request::CancelCampaign),
    );
    assert_eq!(cancelled.error.unwrap().code, ErrorCode::Unsupported);
    let state = server.state.load("core-abc1234-1").unwrap();
    assert!(state.cancelled && !state.resume_pending);
    assert_eq!(state.pending_boot_entry.as_deref(), Some("kernel-b"));
    // A runner with no adapter cannot report a clear either.
    let bare = server_with(
        &Scratch::new("boot-ops-bare"),
        Arc::new(crate::boot::UnsupportedBoot),
    );
    let response = bare.handle(
        peer(me()),
        envelope("kernel-matrix", Request::ResumeCampaign),
    );
    assert_ne!(response.status, ResponseStatus::Ok);
}
