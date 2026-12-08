use super::*;

fn blocked(code: &'static str) -> HostFacts {
    Err(HostFactsError { code })
}

/// Audit 36 section 6.2: facts queued before a campaign stopped the refresh never reach the admission after its retirement; only
/// the restarted refresh's observations are current.
#[tokio::test(flavor = "current_thread")]
async fn observations_queued_before_a_stop_are_never_current_after_a_restart() {
    let (sender, mut receiver) = mpsc::channel::<Observation>(4);
    let mut refresh = HostRefresh::new(Some(sender));
    // Collect and queue host facts.
    refresh.start(|generation, sender| {
        tokio::spawn(async move {
            let _ = sender
                .send((generation, blocked("BlockedSteamLogin")))
                .await;
            std::future::pending::<()>().await;
        })
    });
    tokio::task::yield_now().await;
    // A campaign is submitted: the refresh stops with its observation still queued.
    refresh.stop();
    assert!(!refresh.active());
    // Retirement restarts it, and the host has changed meanwhile.
    refresh.start(|generation, sender| {
        tokio::spawn(async move {
            let _ = sender
                .send((generation, blocked("BlockedGameUpdate")))
                .await;
            std::future::pending::<()>().await;
        })
    });
    let (stale, observation) = receiver.recv().await.unwrap();
    assert_eq!(observation.unwrap_err().code, "BlockedSteamLogin");
    assert!(
        !refresh.current(stale),
        "the stopped task's observation is dropped"
    );
    let (fresh, observation) = receiver.recv().await.unwrap();
    assert_eq!(observation.unwrap_err().code, "BlockedGameUpdate");
    assert!(
        refresh.current(fresh),
        "only the running task's observation counts"
    );
}

#[test]
fn a_refresh_without_a_sender_never_runs() {
    let mut refresh = HostRefresh::new(None);
    refresh.start(|_, _| unreachable!("no sender, no task"));
    assert!(!refresh.active());
    assert!(!refresh.current(0));
}
