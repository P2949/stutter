//! A cancellation refuses new work, never the stopping of what was already started.
use std::{
    fs,
    sync::{Arc, Mutex},
};

use super::{
    Scratch, authorization, envelope, grant, me, observation, peer,
    server::{Calls, FakeBoot, FakeExecutor, server},
};
use crate::{
    model::{ErrorCode, Request, RunnerAction},
    server::Server,
    state::StateDir,
};

#[test]
fn an_unpersisted_cancel_refuses_new_work_but_not_stopping_what_was_started() {
    let scratch = Scratch::new("server-cancel-unpersisted");
    let (server, _) = server(&scratch, false);
    server.request_cancel_without_persisting();
    assert_eq!(
        server
            .handle(peer(me()), envelope("live-observation", observation()))
            .error
            .unwrap()
            .code,
        ErrorCode::Cancelled
    );

    let scratch = Scratch::new("server-cancel-stop");
    let state_dir = scratch.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let mut auth = authorization("/repo");
    auth.grants.insert(grant(
        "kernel-matrix",
        RunnerAction::StopAutotunePrivilegedWorker,
        None,
    ));
    let server = Server::new(
        auth,
        StateDir(state_dir.clone()),
        Arc::new(FakeExecutor(Arc::new(Calls::default()))),
        Arc::new(FakeBoot {
            calls: Arc::new(Calls::default()),
            state_dir,
            fail_reboot: false,
            fail_restore: false,
            one_shot: Mutex::new(None),
        }),
    );
    server.request_cancel_without_persisting();
    let stop = server.handle(
        peer(me()),
        envelope("kernel-matrix", Request::StopAutotunePrivilegedWorker),
    );
    // Whatever the fake executor answers, the cancellation is not what refuses it.
    assert!(
        stop.error
            .as_ref()
            .is_none_or(|error| error.code != ErrorCode::Cancelled),
        "{stop:?}"
    );
}
