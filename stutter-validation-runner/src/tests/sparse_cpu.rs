use super::{Scratch, envelope, me, peer, server::server};
use crate::model::{ErrorCode, Request, ResponseStatus};

fn burst(cpu: u32) -> crate::model::Envelope {
    envelope(
        "score-runnable",
        Request::ExecuteSchedulerBurst {
            cpu,
            burst_ms: 4,
            period_ms: 20,
            seconds: 30,
        },
    )
}

/// The online CPUs may have holes: a CPU below the highest online id that is itself offline is not a valid target, and
/// neither is one above it.
#[test]
fn a_burst_names_an_online_cpu_by_id_not_by_count_or_bound() {
    let scratch = Scratch::new("sparse-cpu");
    let (mut server, calls) = server(&scratch, false);
    server.online_cpus = [0, 2, 3, 6].into_iter().collect();
    for hole in [1, 4, 5] {
        let response = server.handle(peer(me()), burst(hole));
        assert_ne!(response.status, ResponseStatus::Ok, "cpu {hole}");
        let error = response.error.unwrap();
        assert_eq!(error.code, ErrorCode::InvalidArgument, "cpu {hole}");
        assert!(error.message.contains("online"), "{}", error.message);
    }
    let beyond = server.handle(peer(me()), burst(7));
    assert_ne!(beyond.status, ResponseStatus::Ok, "above the highest id");
    assert!(
        calls.0.lock().unwrap().is_empty(),
        "no refused burst reached the executor"
    );
    for online in [0, 2, 3, 6] {
        let response = server.handle(peer(me()), burst(online));
        assert_eq!(response.status, ResponseStatus::Ok, "cpu {online}");
    }
}
